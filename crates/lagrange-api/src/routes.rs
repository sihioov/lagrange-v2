//! Axum HTTP API for Lagrange v2.
//!
//! The API process is read-only with respect to market data (`ReadOnlyDataRoot`)
//! and never talks to KIS or the VTS executor. VTS endpoints only read/write
//! PostgreSQL `vts_*` rows; order submission is owned by `kis-vts-executor`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use lagrange_core::domain::{
    DailyBar, FixedPoint, InstrumentId, MAX_ACTIVE_STOCK_V2_INSTRUMENTS, OrderSide, TradingDate,
    UtcTimestamp,
};
use lagrange_core::etf11::Etf11StrategyId;
use lagrange_core::execution::{
    LiveJournalReconciliation, ManualAccountState, ManualExecutionFill, OrderSheet, PlannedOrder,
    SafetyLimitsPolicy, SignalV2Input, VtsBalanceState, VtsBlockReason, VtsHoldingState,
    VtsPriceMode, VtsRebalancePlan, VtsRebalanceState, VtsSafetyLimits, plan_live_journal_with_tax,
    plan_rebalance, reconcile_live_journal, reject_forbidden_credential_keys,
};
use lagrange_core::ledger::{AccountProfile, SimulationResult, TaxMode};
use lagrange_core::registry::{
    RegistryError, StrategyEngineKind, StrategyPanel, TaxClass, builtin_tax_classes,
    check_single_order_cap_consistency, parse_allowed_symbols_json, parse_targets_json,
};
use lagrange_core::walkforward::{
    MAX_COMPARE_STRATEGIES, RISK_FREE_BENCHMARK_SYMBOL, SkippedStrategy, StrategyComparisonReport,
    compare_builtin_strategies, simulate_builtin_strategy,
};
use lagrange_store::db::{
    AuditEventRow, BackupRunRow, CollectorRunRow, DbError, Etf11PublicationRow,
    InstrumentCatalogRow, LiveJournalEntryRow, NewVtsOrderIntent, OwnerAuthStateRow,
    OwnerSessionRow, PgAppRepo, StockSignalSnapshotRow, StockUniverseRow, StrategyRegistryRow,
    VtsAccountSnapshotRow, VtsControlRow, VtsControlUpdate, VtsOrderIntentRow,
    VtsOrderLegPublicRow,
};
use lagrange_store::parquet::{ReadOnlyDataRoot, StoreError};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue, json};
use uuid::Uuid;

use crate::auth::{self, OwnerAuthConfig};

const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_JOURNAL_LIMIT: i64 = 50;
const DEFAULT_STOCK_BAR_LIMIT: usize = 261;

/// Safe static API error. Never carries DB/broker error prose or secrets.
#[derive(Debug, Clone, Copy)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: &'static str,
}

#[derive(Serialize)]
struct ErrorBody {
    code: &'static str,
    message: &'static str,
}

impl ApiError {
    pub const fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
        }
    }

    pub fn bad_request(code: &'static str, message: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }

    pub fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            "authentication required",
        )
    }

    pub fn csrf_invalid() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "CSRF_INVALID",
            "missing or invalid CSRF token",
        )
    }

    pub fn step_up_required() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "STEP_UP_REQUIRED",
            "fresh TOTP verification required",
        )
    }

    pub fn not_found(code: &'static str, message: &'static str) -> Self {
        Self::new(StatusCode::NOT_FOUND, code, message)
    }

    pub fn conflict(code: &'static str, message: &'static str) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }

    pub fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL_ERROR",
            "internal server error",
        )
    }

    pub fn invalid_json() -> Self {
        Self::bad_request("INVALID_REQUEST", "invalid JSON request body")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorBody {
                code: self.code,
                message: self.message,
            }),
        )
            .into_response()
    }
}

/// Storage boundary for the API. Implemented for `PgAppRepo` in production and
/// by an in-memory mock in router tests.
#[async_trait]
pub trait ApiStore: Send + Sync {
    async fn get_auth_state(&self) -> Result<OwnerAuthStateRow, DbError>;
    async fn record_auth_failure(
        &self,
        max_attempts: i32,
        lock_duration_secs: i64,
    ) -> Result<OwnerAuthStateRow, DbError>;
    async fn accept_totp_step(&self, step: i64) -> Result<bool, DbError>;
    async fn create_session(
        &self,
        session_hash: &[u8],
        csrf_hash: &[u8],
        expires_at: DateTime<Utc>,
        totp_stepup_until: Option<DateTime<Utc>>,
        client_ip_hash: Option<&[u8]>,
    ) -> Result<OwnerSessionRow, DbError>;
    async fn get_active_session(
        &self,
        session_hash: &[u8],
    ) -> Result<Option<OwnerSessionRow>, DbError>;
    async fn touch_session(&self, session_hash: &[u8]) -> Result<bool, DbError>;
    async fn revoke_session(&self, session_hash: &[u8]) -> Result<bool, DbError>;
    async fn insert_audit_event(
        &self,
        category: &str,
        action: &str,
        outcome: &str,
        detail_code: Option<&str>,
    ) -> Result<AuditEventRow, DbError>;
    async fn list_recent_audit_events(&self, limit: i64) -> Result<Vec<AuditEventRow>, DbError>;
    async fn latest_calendar_date(&self) -> Result<Option<NaiveDate>, DbError>;
    async fn list_recent_collector_runs(&self, limit: i64)
    -> Result<Vec<CollectorRunRow>, DbError>;
    async fn list_recent_backup_runs(&self, limit: i64) -> Result<Vec<BackupRunRow>, DbError>;
    async fn get_etf11_publication(
        &self,
        strategy_id: &str,
        as_of: Option<NaiveDate>,
    ) -> Result<Option<Etf11PublicationRow>, DbError>;
    async fn get_etf11_publication_by_id(
        &self,
        publication_id: Uuid,
    ) -> Result<Option<Etf11PublicationRow>, DbError>;
    async fn list_etf11_available_dates(
        &self,
        strategy_id: &str,
        limit: i64,
    ) -> Result<Vec<NaiveDate>, DbError>;
    async fn latest_etf11_as_of(&self) -> Result<Option<NaiveDate>, DbError>;
    async fn list_instrument_catalog(&self) -> Result<Vec<InstrumentCatalogRow>, DbError>;
    async fn list_strategy_registry(&self) -> Result<Vec<StrategyRegistryRow>, DbError>;
    async fn get_strategy_registry(
        &self,
        strategy_id: &str,
    ) -> Result<Option<StrategyRegistryRow>, DbError>;
    async fn list_stock_universe(&self) -> Result<Vec<StockUniverseRow>, DbError>;
    async fn register_stock(
        &self,
        instrument_id: &str,
        display_name: &str,
        max_active: i64,
    ) -> Result<StockUniverseRow, DbError>;
    async fn apply_stock_user_action(
        &self,
        instrument_id: &str,
        retry: bool,
    ) -> Result<StockUniverseRow, DbError>;
    async fn get_latest_stock_signal_snapshot(
        &self,
    ) -> Result<Option<StockSignalSnapshotRow>, DbError>;
    async fn insert_live_journal_plan(
        &self,
        publication_id: Option<Uuid>,
        account_type: &str,
        execution_date: NaiveDate,
        order_sheet_json: &JsonValue,
    ) -> Result<LiveJournalEntryRow, DbError>;
    async fn save_live_journal_reconciliation(
        &self,
        journal_id: Uuid,
        reconciliation_json: &JsonValue,
    ) -> Result<LiveJournalEntryRow, DbError>;
    async fn get_live_journal_entry(
        &self,
        journal_id: Uuid,
    ) -> Result<Option<LiveJournalEntryRow>, DbError>;
    async fn list_live_journal_entries(
        &self,
        limit: i64,
    ) -> Result<Vec<LiveJournalEntryRow>, DbError>;
    async fn get_vts_control(&self) -> Result<VtsControlRow, DbError>;
    async fn update_vts_control_atomic(
        &self,
        update: &VtsControlUpdate,
        require_no_active_intent: bool,
    ) -> Result<VtsControlRow, DbError>;
    async fn get_latest_vts_account_snapshot(
        &self,
    ) -> Result<Option<VtsAccountSnapshotRow>, DbError>;
    async fn insert_vts_order_intent(
        &self,
        intent: &NewVtsOrderIntent,
    ) -> Result<VtsOrderIntentRow, DbError>;
    async fn request_vts_intent_cancel(&self, intent_id: Uuid) -> Result<bool, DbError>;
    async fn list_vts_order_intents(&self, limit: i64) -> Result<Vec<VtsOrderIntentRow>, DbError>;
    async fn list_vts_order_legs_for_intent(
        &self,
        intent_id: Uuid,
    ) -> Result<Vec<VtsOrderLegPublicRow>, DbError>;
}

#[async_trait]
impl ApiStore for PgAppRepo {
    async fn get_auth_state(&self) -> Result<OwnerAuthStateRow, DbError> {
        PgAppRepo::get_auth_state(self).await
    }

    async fn record_auth_failure(
        &self,
        max_attempts: i32,
        lock_duration_secs: i64,
    ) -> Result<OwnerAuthStateRow, DbError> {
        PgAppRepo::record_auth_failure(self, max_attempts, lock_duration_secs).await
    }

    async fn accept_totp_step(&self, step: i64) -> Result<bool, DbError> {
        PgAppRepo::accept_totp_step(self, step).await
    }

    async fn create_session(
        &self,
        session_hash: &[u8],
        csrf_hash: &[u8],
        expires_at: DateTime<Utc>,
        totp_stepup_until: Option<DateTime<Utc>>,
        client_ip_hash: Option<&[u8]>,
    ) -> Result<OwnerSessionRow, DbError> {
        PgAppRepo::create_session(
            self,
            session_hash,
            csrf_hash,
            expires_at,
            totp_stepup_until,
            client_ip_hash,
        )
        .await
    }

    async fn get_active_session(
        &self,
        session_hash: &[u8],
    ) -> Result<Option<OwnerSessionRow>, DbError> {
        PgAppRepo::get_active_session(self, session_hash).await
    }

    async fn touch_session(&self, session_hash: &[u8]) -> Result<bool, DbError> {
        PgAppRepo::touch_session(self, session_hash).await
    }

    async fn revoke_session(&self, session_hash: &[u8]) -> Result<bool, DbError> {
        PgAppRepo::revoke_session(self, session_hash).await
    }

    async fn insert_audit_event(
        &self,
        category: &str,
        action: &str,
        outcome: &str,
        detail_code: Option<&str>,
    ) -> Result<AuditEventRow, DbError> {
        PgAppRepo::insert_audit_event(self, category, action, outcome, detail_code).await
    }

    async fn list_recent_audit_events(&self, limit: i64) -> Result<Vec<AuditEventRow>, DbError> {
        PgAppRepo::list_recent_audit_events(self, limit).await
    }

    async fn latest_calendar_date(&self) -> Result<Option<NaiveDate>, DbError> {
        PgAppRepo::latest_calendar_date(self).await
    }

    async fn list_recent_collector_runs(
        &self,
        limit: i64,
    ) -> Result<Vec<CollectorRunRow>, DbError> {
        PgAppRepo::list_recent_collector_runs(self, limit).await
    }

    async fn list_recent_backup_runs(&self, limit: i64) -> Result<Vec<BackupRunRow>, DbError> {
        PgAppRepo::list_recent_backup_runs(self, limit).await
    }

    async fn get_etf11_publication(
        &self,
        strategy_id: &str,
        as_of: Option<NaiveDate>,
    ) -> Result<Option<Etf11PublicationRow>, DbError> {
        PgAppRepo::get_etf11_publication(self, strategy_id, as_of).await
    }

    async fn get_etf11_publication_by_id(
        &self,
        publication_id: Uuid,
    ) -> Result<Option<Etf11PublicationRow>, DbError> {
        PgAppRepo::get_strategy_publication_by_id(self, publication_id).await
    }

    async fn list_etf11_available_dates(
        &self,
        strategy_id: &str,
        limit: i64,
    ) -> Result<Vec<NaiveDate>, DbError> {
        PgAppRepo::list_etf11_available_dates(self, strategy_id, limit).await
    }

    async fn latest_etf11_as_of(&self) -> Result<Option<NaiveDate>, DbError> {
        PgAppRepo::latest_etf11_as_of(self).await
    }

    async fn list_instrument_catalog(&self) -> Result<Vec<InstrumentCatalogRow>, DbError> {
        PgAppRepo::list_instrument_catalog(self).await
    }

    async fn list_strategy_registry(&self) -> Result<Vec<StrategyRegistryRow>, DbError> {
        PgAppRepo::list_strategy_registry(self).await
    }

    async fn get_strategy_registry(
        &self,
        strategy_id: &str,
    ) -> Result<Option<StrategyRegistryRow>, DbError> {
        PgAppRepo::get_strategy_registry(self, strategy_id).await
    }

    async fn list_stock_universe(&self) -> Result<Vec<StockUniverseRow>, DbError> {
        PgAppRepo::list_stock_universe(self).await
    }

    async fn register_stock(
        &self,
        instrument_id: &str,
        display_name: &str,
        max_active: i64,
    ) -> Result<StockUniverseRow, DbError> {
        PgAppRepo::register_stock(self, instrument_id, display_name, max_active).await
    }

    async fn apply_stock_user_action(
        &self,
        instrument_id: &str,
        retry: bool,
    ) -> Result<StockUniverseRow, DbError> {
        PgAppRepo::apply_stock_user_action(self, instrument_id, retry).await
    }

    async fn get_latest_stock_signal_snapshot(
        &self,
    ) -> Result<Option<StockSignalSnapshotRow>, DbError> {
        PgAppRepo::get_latest_stock_signal_snapshot(self).await
    }

    async fn insert_live_journal_plan(
        &self,
        publication_id: Option<Uuid>,
        account_type: &str,
        execution_date: NaiveDate,
        order_sheet_json: &JsonValue,
    ) -> Result<LiveJournalEntryRow, DbError> {
        PgAppRepo::insert_live_journal_plan(
            self,
            publication_id,
            account_type,
            execution_date,
            order_sheet_json,
        )
        .await
    }

    async fn save_live_journal_reconciliation(
        &self,
        journal_id: Uuid,
        reconciliation_json: &JsonValue,
    ) -> Result<LiveJournalEntryRow, DbError> {
        PgAppRepo::save_live_journal_reconciliation(self, journal_id, reconciliation_json).await
    }

    async fn get_live_journal_entry(
        &self,
        journal_id: Uuid,
    ) -> Result<Option<LiveJournalEntryRow>, DbError> {
        PgAppRepo::get_live_journal_entry(self, journal_id).await
    }

    async fn list_live_journal_entries(
        &self,
        limit: i64,
    ) -> Result<Vec<LiveJournalEntryRow>, DbError> {
        PgAppRepo::list_live_journal_entries(self, limit).await
    }

    async fn get_vts_control(&self) -> Result<VtsControlRow, DbError> {
        PgAppRepo::get_vts_control(self).await
    }

    async fn update_vts_control_atomic(
        &self,
        update: &VtsControlUpdate,
        require_no_active_intent: bool,
    ) -> Result<VtsControlRow, DbError> {
        PgAppRepo::update_vts_control_atomic(self, update, require_no_active_intent).await
    }

    async fn get_latest_vts_account_snapshot(
        &self,
    ) -> Result<Option<VtsAccountSnapshotRow>, DbError> {
        PgAppRepo::get_latest_vts_account_snapshot(self).await
    }

    async fn insert_vts_order_intent(
        &self,
        intent: &NewVtsOrderIntent,
    ) -> Result<VtsOrderIntentRow, DbError> {
        PgAppRepo::insert_vts_order_intent(self, intent).await
    }

    async fn request_vts_intent_cancel(&self, intent_id: Uuid) -> Result<bool, DbError> {
        PgAppRepo::request_vts_intent_cancel(self, intent_id).await
    }

    async fn list_vts_order_intents(&self, limit: i64) -> Result<Vec<VtsOrderIntentRow>, DbError> {
        PgAppRepo::list_vts_order_intents(self, limit).await
    }

    async fn list_vts_order_legs_for_intent(
        &self,
        intent_id: Uuid,
    ) -> Result<Vec<VtsOrderLegPublicRow>, DbError> {
        PgAppRepo::list_vts_order_legs_for_intent(self, intent_id).await
    }
}

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<dyn ApiStore>,
    pub data: ReadOnlyDataRoot,
    pub auth: Arc<OwnerAuthConfig>,
    pub vts_enabled: bool,
    pub cookie_secure: bool,
}

struct AuthContext {
    session: OwnerSessionRow,
    session_hash: Vec<u8>,
    csrf_token: String,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/auth/session", get(session_status))
        .route("/api/v1/strategies", get(list_strategies))
        .route("/api/v1/strategies/compare", post(strategy_compare))
        .route("/api/v1/strategies/{strategy_id}", get(get_strategy))
        .route("/api/v1/etf11/recommendations", get(etf11_recommendations))
        .route("/api/v1/etf11/simulations", post(etf11_simulations))
        .route("/api/v1/stocks", get(list_stocks).post(register_stock))
        .route("/api/v1/stocks/{instrument_id}/action", post(stock_action))
        .route("/api/v1/stocks/{instrument_id}/bars", get(stock_bars))
        .route("/api/v1/vts/state", get(vts_state))
        .route("/api/v1/vts/preview", post(vts_preview))
        .route("/api/v1/vts/intents", post(vts_create_intent))
        .route(
            "/api/v1/vts/intents/{intent_id}/cancel",
            post(vts_cancel_intent),
        )
        .route("/api/v1/vts/control", patch(vts_update_control))
        .route("/api/v1/journal/plan", post(journal_plan))
        .route(
            "/api/v1/journal/{journal_id}/reconcile",
            post(journal_reconcile),
        )
        .route("/api/v1/journal", get(list_journal))
        .route("/api/v1/ops/status", get(ops_status))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

fn parse_json_body<T: DeserializeOwned>(
    body: Result<Json<T>, JsonRejection>,
) -> Result<T, ApiError> {
    match body {
        Ok(Json(value)) => Ok(value),
        Err(_) => Err(ApiError::invalid_json()),
    }
}

fn parse_query<T: DeserializeOwned>(
    query: Result<Query<T>, QueryRejection>,
) -> Result<T, ApiError> {
    match query {
        Ok(Query(value)) => Ok(value),
        Err(_) => Err(ApiError::bad_request(
            "INVALID_QUERY",
            "invalid query parameters",
        )),
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn session_token_from_headers(headers: &HeaderMap) -> Option<String> {
    let cookie_header = header_str(headers, COOKIE.as_str())?;
    auth::parse_session_cookie(cookie_header)
}

async fn require_session(state: &AppState, headers: &HeaderMap) -> Result<AuthContext, ApiError> {
    let session_token = session_token_from_headers(headers).ok_or_else(ApiError::unauthorized)?;
    let session_hash = auth::sha256_bytes(&session_token);
    let session = state
        .store
        .get_active_session(&session_hash)
        .await
        .map_err(|_| ApiError::internal())?
        .ok_or_else(ApiError::unauthorized)?;
    let now = Utc::now();
    let idle_deadline = session.last_seen_at + Duration::seconds(auth::SESSION_IDLE_TIMEOUT_SECS);
    if session.revoked_at.is_some() || session.expires_at <= now || idle_deadline <= now {
        return Err(ApiError::unauthorized());
    }
    let touched = state
        .store
        .touch_session(&session_hash)
        .await
        .map_err(|_| ApiError::internal())?;
    if !touched {
        return Err(ApiError::unauthorized());
    }
    let csrf_token = auth::derive_csrf_token(&session_token);
    Ok(AuthContext {
        session,
        session_hash: session_hash.to_vec(),
        csrf_token,
    })
}

fn require_csrf(headers: &HeaderMap, ctx: &AuthContext) -> Result<(), ApiError> {
    let provided = header_str(headers, "x-csrf-token").ok_or_else(ApiError::csrf_invalid)?;
    if auth::verify_csrf_header(provided, &ctx.session.csrf_hash) {
        Ok(())
    } else {
        Err(ApiError::csrf_invalid())
    }
}

async fn audit(
    state: &AppState,
    category: &str,
    action: &str,
    outcome: &str,
    detail_code: Option<&str>,
) {
    let _ = state
        .store
        .insert_audit_event(category, action, outcome, detail_code)
        .await;
}

async fn consume_step_up(state: &AppState, totp_code: Option<&str>) -> Result<(), ApiError> {
    let code = totp_code.ok_or_else(ApiError::step_up_required)?;
    let auth_state = state
        .store
        .get_auth_state()
        .await
        .map_err(|_| ApiError::internal())?;
    let now = Utc::now();
    if let Some(locked_until) = auth_state.locked_until
        && locked_until > now
    {
        audit(state, "AUTH", "STEPUP_FAIL", "DENIED", Some("LOCKED")).await;
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "AUTH_LOCKED",
            "authentication temporarily locked",
        ));
    }

    let Some(step) = auth::verify_totp_code(&state.auth.totp_secret, code, now.timestamp()) else {
        let updated = state
            .store
            .record_auth_failure(auth::MAX_LOGIN_FAILURES, auth::LOCKOUT_DURATION_SECS)
            .await
            .ok();
        audit(state, "AUTH", "STEPUP_FAIL", "DENIED", Some("TOTP")).await;
        if updated
            .and_then(|row| row.locked_until)
            .is_some_and(|until| until > now)
        {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "AUTH_LOCKED",
                "authentication temporarily locked",
            ));
        }
        return Err(ApiError::step_up_required());
    };

    let accepted = state
        .store
        .accept_totp_step(step)
        .await
        .map_err(|_| ApiError::internal())?;
    if accepted {
        audit(state, "AUTH", "STEPUP_OK", "OK", None).await;
        Ok(())
    } else {
        let updated = state
            .store
            .record_auth_failure(auth::MAX_LOGIN_FAILURES, auth::LOCKOUT_DURATION_SECS)
            .await
            .ok();
        audit(state, "AUTH", "STEPUP_FAIL", "DENIED", Some("TOTP_REPLAY")).await;
        if updated
            .and_then(|row| row.locked_until)
            .is_some_and(|until| until > now)
        {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "AUTH_LOCKED",
                "authentication temporarily locked",
            ));
        }
        Err(ApiError::step_up_required())
    }
}

// ---------------------------------------------------------------------
// Health and auth handlers
// ---------------------------------------------------------------------

async fn healthz() -> Response {
    (StatusCode::OK, "ok\n").into_response()
}

#[derive(Deserialize)]
struct LoginRequest {
    password: String,
    totp_code: String,
}

async fn login(
    State(state): State<AppState>,
    body: Result<Json<LoginRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let req = parse_json_body(body)?;
    let auth_state = state
        .store
        .get_auth_state()
        .await
        .map_err(|_| ApiError::internal())?;
    let now = Utc::now();
    if let Some(locked_until) = auth_state.locked_until
        && locked_until > now
    {
        audit(&state, "AUTH", "LOGIN_FAIL", "DENIED", Some("LOCKED")).await;
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "AUTH_LOCKED",
            "authentication temporarily locked",
        ));
    }

    let password_ok = auth::verify_owner_password(&req.password, &state.auth.password_phc);
    let totp_step =
        auth::verify_totp_code(&state.auth.totp_secret, &req.totp_code, now.timestamp());
    if !password_ok || totp_step.is_none() {
        let _ = state
            .store
            .record_auth_failure(auth::MAX_LOGIN_FAILURES, auth::LOCKOUT_DURATION_SECS)
            .await;
        audit(
            &state,
            "AUTH",
            "LOGIN_FAIL",
            "DENIED",
            Some(if password_ok { "TOTP" } else { "PASSWORD" }),
        )
        .await;
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "INVALID_CREDENTIALS",
            "invalid password or TOTP code",
        ));
    }

    let step = totp_step.expect("checked above");
    let accepted = state
        .store
        .accept_totp_step(step)
        .await
        .map_err(|_| ApiError::internal())?;
    if !accepted {
        let _ = state
            .store
            .record_auth_failure(auth::MAX_LOGIN_FAILURES, auth::LOCKOUT_DURATION_SECS)
            .await;
        audit(&state, "AUTH", "LOGIN_FAIL", "DENIED", Some("TOTP_REPLAY")).await;
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "INVALID_CREDENTIALS",
            "invalid password or TOTP code",
        ));
    }

    let session_token = auth::generate_random_hex_token();
    let csrf_token = auth::derive_csrf_token(&session_token);
    let session_hash = auth::sha256_bytes(&session_token);
    let csrf_hash = auth::sha256_bytes(&csrf_token);
    let expires_at = now + Duration::hours(12);
    state
        .store
        .create_session(&session_hash, &csrf_hash, expires_at, None, None)
        .await
        .map_err(|_| ApiError::internal())?;
    audit(&state, "AUTH", "LOGIN_OK", "OK", None).await;

    let mut response = Json(json!({
        "expires_at": expires_at,
        "csrf_token": csrf_token,
    }))
    .into_response();
    if let Ok(value) = HeaderValue::from_str(&auth::build_session_cookie(
        &session_token,
        state.cookie_secure,
    )) {
        response.headers_mut().insert(SET_COOKIE, value);
    }
    Ok(response)
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    let ctx = require_session(&state, &headers).await?;
    require_csrf(&headers, &ctx)?;
    state
        .store
        .revoke_session(&ctx.session_hash)
        .await
        .map_err(|_| ApiError::internal())?;
    audit(&state, "AUTH", "LOGOUT", "OK", None).await;

    let mut response = Json(json!({ "authenticated": false })).into_response();
    if let Ok(value) = HeaderValue::from_str(&auth::clear_session_cookie(state.cookie_secure)) {
        response.headers_mut().insert(SET_COOKIE, value);
    }
    Ok(response)
}

async fn session_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let ctx = require_session(&state, &headers).await?;
    Ok(Json(json!({
        "authenticated": true,
        "expires_at": ctx.session.expires_at,
        "csrf_token": ctx.csrf_token,
        "vts_enabled": state.vts_enabled,
    }))
    .into_response())
}

// ---------------------------------------------------------------------
// Strategy registry handlers
// ---------------------------------------------------------------------

#[derive(Serialize)]
struct StrategyResponse {
    strategy_id: String,
    engine_kind: String,
    strategy_family: String,
    strategy_version: String,
    display_name_ko: String,
    display_name_en: String,
    status: String,
    rebalance_cadence: String,
    allowed_universe: JsonValue,
    allowed_universe_sha256: String,
    max_active_positions: i32,
    max_single_weight_ppm: i32,
    min_recommended_nav_krw: i64,
    return_basis: String,
}

impl From<StrategyRegistryRow> for StrategyResponse {
    fn from(row: StrategyRegistryRow) -> Self {
        Self {
            strategy_id: row.strategy_id,
            engine_kind: row.engine_kind,
            strategy_family: row.strategy_family,
            strategy_version: row.strategy_version,
            display_name_ko: row.display_name_ko,
            display_name_en: row.display_name_en,
            status: row.status,
            rebalance_cadence: row.rebalance_cadence,
            allowed_universe: row.allowed_universe_json,
            allowed_universe_sha256: row.allowed_universe_sha256,
            max_active_positions: row.max_active_positions,
            max_single_weight_ppm: row.max_single_weight_ppm,
            min_recommended_nav_krw: row.min_recommended_nav_krw,
            return_basis: row.return_basis,
        }
    }
}

async fn list_strategies(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let _ctx = require_session(&state, &headers).await?;
    let rows = state
        .store
        .list_strategy_registry()
        .await
        .map_err(|_| ApiError::internal())?;
    let strategies: Vec<StrategyResponse> = rows.into_iter().map(StrategyResponse::from).collect();
    Ok(Json(json!({ "strategies": strategies })).into_response())
}

async fn get_strategy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(strategy_id): Path<String>,
) -> Result<Response, ApiError> {
    let _ctx = require_session(&state, &headers).await?;
    let row = state
        .store
        .get_strategy_registry(&strategy_id)
        .await
        .map_err(|_| ApiError::internal())?
        .ok_or_else(|| ApiError::not_found("STRATEGY_NOT_FOUND", "strategy not found"))?;
    Ok(Json(StrategyResponse::from(row)).into_response())
}

// ---------------------------------------------------------------------
// ETF11 handlers
// ---------------------------------------------------------------------

#[derive(Deserialize)]
struct RecommendationQuery {
    strategy: Option<String>,
    as_of: Option<String>,
}

async fn etf11_recommendations(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<RecommendationQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let _ctx = require_session(&state, &headers).await?;
    let query = parse_query(query)?;
    let requested_strategy = query
        .strategy
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "buy_and_hold".to_owned());
    let strategy = match state
        .store
        .get_strategy_registry(&requested_strategy)
        .await
        .map_err(|_| ApiError::internal())?
    {
        Some(row) => row.strategy_id,
        None => {
            let strategy_id: Etf11StrategyId = requested_strategy
                .parse()
                .map_err(|_| ApiError::bad_request("INVALID_STRATEGY", "unknown ETF11 strategy"))?;
            strategy_id.as_str().to_owned()
        }
    };
    let as_of = match query.as_of.as_deref() {
        Some(raw) if !raw.is_empty() => {
            Some(NaiveDate::parse_from_str(raw, "%Y-%m-%d").map_err(|_| {
                ApiError::bad_request("INVALID_DATE", "invalid date format, expected YYYY-MM-DD")
            })?)
        }
        _ => None,
    };
    let publication = state
        .store
        .get_etf11_publication(&strategy, as_of)
        .await
        .map_err(|_| ApiError::internal())?
        .ok_or_else(|| {
            ApiError::not_found(
                "RECOMMENDATION_NOT_FOUND",
                "no ETF11 recommendation published",
            )
        })?;
    let available_dates = state
        .store
        .list_etf11_available_dates(&strategy, 120)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(Json(json!({
        "publication_id": publication.publication_id,
        "strategy_id": publication.strategy_id,
        "strategy_version": publication.strategy_version,
        "as_of": publication.as_of,
        "cash_weight_ppm": publication.cash_weight_ppm,
        "targets": publication.targets_json,
        "portfolio_reasons": publication.portfolio_reasons_json,
        "target_snapshot_sha256": publication.target_snapshot_sha256,
        "is_current": publication.is_current,
        "published_at": publication.published_at,
        "available_dates": available_dates,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct SimulationRequest {
    strategy_id: String,
    profile_id: String,
    #[serde(default)]
    initial_capital_krw: Option<i64>,
    #[serde(default)]
    monthly_inflow_krw: Option<i64>,
    #[serde(default)]
    start_date: Option<String>,
    #[serde(default)]
    end_date: Option<String>,
}

fn account_profile_from_id(profile_id: &str) -> Option<AccountProfile> {
    match profile_id {
        "isa_15bp_buf200" => Some(AccountProfile::isa_15bp_buf200()),
        "kr_individual_buf200" => Some(AccountProfile::kr_individual_buf200()),
        "illustrative_10bp" => Some(AccountProfile::illustrative_10bp()),
        "zero_cost" => Some(AccountProfile::zero_cost()),
        _ => None,
    }
}

fn tax_classes_for_catalog(catalog: &[InstrumentCatalogRow]) -> BTreeMap<InstrumentId, TaxClass> {
    let mut tax_classes = builtin_tax_classes();
    for row in catalog {
        let Ok(instrument) = InstrumentId::parse(&row.instrument_id) else {
            continue;
        };
        let Ok(tax_class) = row.tax_class.parse::<TaxClass>() else {
            continue;
        };
        tax_classes.insert(instrument, tax_class);
    }
    tax_classes
}

fn parse_request_date(
    raw: Option<String>,
    code: &'static str,
    message: &'static str,
) -> Result<Option<TradingDate>, ApiError> {
    match raw {
        Some(value) if !value.is_empty() => TradingDate::parse(&value)
            .map(Some)
            .map_err(|_| ApiError::bad_request(code, message)),
        _ => Ok(None),
    }
}

fn latest_version_for_year(
    data: &ReadOnlyDataRoot,
    instrument: &InstrumentId,
    year: i32,
) -> Option<u32> {
    let dir = data
        .root()
        .join("curated")
        .join("bars")
        .join("market=kr")
        .join(format!("symbol={}", instrument.canonical()))
        .join(format!("year={year:04}"));
    let entries = fs::read_dir(dir).ok()?;
    let mut best: Option<u32> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(version) = name
            .strip_prefix("version=")
            .and_then(|raw| raw.parse::<u32>().ok())
        {
            best = Some(best.map_or(version, |current| current.max(version)));
        }
    }
    best
}

fn read_instrument_bars(
    data: &ReadOnlyDataRoot,
    instrument: &InstrumentId,
) -> Option<Vec<DailyBar>> {
    let symbol_dir = data
        .root()
        .join("curated")
        .join("bars")
        .join("market=kr")
        .join(format!("symbol={}", instrument.canonical()));
    let entries = fs::read_dir(&symbol_dir).ok()?;
    let mut years: Vec<i32> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(year) = name
            .strip_prefix("year=")
            .and_then(|raw| raw.parse::<i32>().ok())
        {
            years.push(year);
        }
    }
    years.sort_unstable();
    let mut series: Vec<DailyBar> = Vec::new();
    for year in years {
        let Some(version) = latest_version_for_year(data, instrument, year) else {
            continue;
        };
        let rows = data
            .read_curated_symbol_bars("kr", instrument, year, version)
            .ok()?;
        for row in rows {
            let volume = u64::try_from(row.volume).ok()?;
            let trading_value = match row.trading_value {
                Some(value) => Some(u64::try_from(value).ok()?),
                None => None,
            };
            let adj_close = row.close;
            series.push(DailyBar {
                instrument_id: row.instrument_id,
                trading_date: row.trading_date,
                open: row.open,
                high: row.high,
                low: row.low,
                close: row.close,
                adj_close,
                volume,
                trading_value,
            });
        }
    }
    if series.is_empty() {
        return None;
    }
    series.sort_by_key(|bar| bar.trading_date);
    Some(series)
}

fn read_strategy_panel(
    data: &ReadOnlyDataRoot,
    instruments: &BTreeSet<InstrumentId>,
) -> StrategyPanel {
    let mut bars: BTreeMap<InstrumentId, Vec<DailyBar>> = BTreeMap::new();
    for instrument in instruments {
        if let Some(series) = read_instrument_bars(data, instrument) {
            bars.insert(instrument.clone(), series);
        }
    }
    StrategyPanel { bars }
}

fn common_trading_sessions(
    panel: &StrategyPanel,
    instruments: &[InstrumentId],
) -> Vec<TradingDate> {
    let mut intersection: Option<BTreeSet<TradingDate>> = None;
    for instrument in instruments {
        let Some(series) = panel.bars.get(instrument) else {
            return Vec::new();
        };
        let dates: BTreeSet<TradingDate> = series.iter().map(|bar| bar.trading_date).collect();
        intersection = Some(match intersection {
            None => dates,
            Some(previous) => previous.intersection(&dates).copied().collect(),
        });
    }
    intersection
        .map(|dates| dates.into_iter().collect())
        .unwrap_or_default()
}

fn monthly_inflow_dates(
    eval_dates: &[TradingDate],
    monthly_inflow_krw: i64,
) -> BTreeSet<TradingDate> {
    let mut inflow_dates = BTreeSet::new();
    if monthly_inflow_krw <= 0 {
        return inflow_dates;
    }
    let mut seen_months: BTreeSet<(i32, u32)> = BTreeSet::new();
    for date in eval_dates {
        let naive = date.as_naive();
        if seen_months.insert((naive.year(), naive.month())) {
            inflow_dates.insert(*date);
        }
    }
    inflow_dates
}

fn map_simulation_error(error: RegistryError) -> ApiError {
    match error {
        RegistryError::UnknownStrategy(_) | RegistryError::NotRustBuiltin(_) => {
            ApiError::bad_request(
                "STRATEGY_NOT_SIMULATABLE",
                "strategy is not a supported rust builtin",
            )
        }
        _ => ApiError::bad_request(
            "SIMULATION_FAILED",
            "simulation failed for the requested inputs",
        ),
    }
}

fn map_compare_error(error: RegistryError) -> ApiError {
    match error {
        RegistryError::InvalidPanel("missing risk-free benchmark bars") => ApiError::not_found(
            "BENCHMARK_DATA_NOT_FOUND",
            "risk-free benchmark curated data is not available",
        ),
        RegistryError::InvalidPanel("no ready strategies to compare") => ApiError::not_found(
            "STRATEGY_DATA_NOT_FOUND",
            "no strategies have curated data available",
        ),
        RegistryError::InvalidPanel("common date range is empty") => ApiError::bad_request(
            "EMPTY_RANGE",
            "no common trading sessions in requested range",
        ),
        RegistryError::InvalidValue(message)
            if message.contains("strategy comparison supports at most") =>
        {
            ApiError::bad_request(
                "INVALID_COMPARE_REQUEST",
                "too many strategies requested for comparison",
            )
        }
        _ => ApiError::bad_request(
            "COMPARISON_FAILED",
            "strategy comparison failed for the requested inputs",
        ),
    }
}

async fn etf11_simulations(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<SimulationRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let ctx = require_session(&state, &headers).await?;
    require_csrf(&headers, &ctx)?;
    let req = parse_json_body(body)?;

    let row = state
        .store
        .get_strategy_registry(&req.strategy_id)
        .await
        .map_err(|_| ApiError::internal())?
        .ok_or_else(|| ApiError::bad_request("INVALID_STRATEGY", "unknown strategy"))?;
    let definition = row.to_definition().map_err(|_| {
        ApiError::bad_request("INVALID_STRATEGY", "invalid strategy registry definition")
    })?;
    if definition.engine_kind != StrategyEngineKind::RustBuiltin {
        return Err(ApiError::bad_request(
            "STRATEGY_NOT_SIMULATABLE",
            "only rust builtin strategies can be simulated",
        ));
    }

    let mut profile = account_profile_from_id(&req.profile_id)
        .ok_or_else(|| ApiError::bad_request("INVALID_PROFILE", "unknown account profile"))?;
    if let Some(value) = req.initial_capital_krw {
        if value <= 0 {
            return Err(ApiError::bad_request(
                "INVALID_CAPITAL",
                "initial_capital_krw must be positive",
            ));
        }
        profile.initial_capital_krw = value;
    }
    if let Some(value) = req.monthly_inflow_krw {
        if value < 0 {
            return Err(ApiError::bad_request(
                "INVALID_INFLOW",
                "monthly_inflow_krw must be non-negative",
            ));
        }
        profile.monthly_inflow_krw = value;
    }
    let start = parse_request_date(
        req.start_date,
        "INVALID_DATE",
        "invalid date format, expected YYYY-MM-DD",
    )?;
    let end = parse_request_date(
        req.end_date,
        "INVALID_DATE",
        "invalid date format, expected YYYY-MM-DD",
    )?;

    let catalog = state
        .store
        .list_instrument_catalog()
        .await
        .map_err(|_| ApiError::internal())?;
    let tax_classes = tax_classes_for_catalog(&catalog);
    let data = state.data.clone();
    let response_strategy_id = definition.strategy_id.clone();
    let simulation_strategy_id = definition.strategy_id.clone();
    let allowed_universe = definition.allowed_universe.clone();
    let profile_id = profile.id.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<SimulationResult, ApiError> {
        let instruments: BTreeSet<InstrumentId> = allowed_universe.iter().cloned().collect();
        let panel = read_strategy_panel(&data, &instruments);
        if allowed_universe
            .iter()
            .any(|instrument| panel.bars.get(instrument).is_none_or(Vec::is_empty))
        {
            return Err(ApiError::not_found(
                "ETF11_DATA_NOT_FOUND",
                "curated panel data is not available for the strategy universe",
            ));
        }
        let eval_dates: Vec<TradingDate> = common_trading_sessions(&panel, &allowed_universe)
            .into_iter()
            .filter(|date| start.is_none_or(|value| *date >= value))
            .filter(|date| end.is_none_or(|value| *date <= value))
            .collect();
        if eval_dates.is_empty() {
            return Err(ApiError::bad_request(
                "EMPTY_RANGE",
                "no trading sessions in requested range",
            ));
        }
        let inflow_dates = monthly_inflow_dates(&eval_dates, profile.monthly_inflow_krw);
        simulate_builtin_strategy(
            &simulation_strategy_id,
            &panel,
            &eval_dates,
            &inflow_dates,
            &profile,
            &tax_classes,
        )
        .map_err(map_simulation_error)
    })
    .await
    .map_err(|_| ApiError::internal())??;

    Ok(Json(simulation_result_to_json(
        &result,
        &response_strategy_id,
        &profile_id,
    ))
    .into_response())
}

#[derive(Deserialize)]
struct StrategyCompareRequest {
    #[serde(default)]
    strategy_ids: Option<Vec<String>>,
    profile_id: String,
    #[serde(default)]
    initial_capital_krw: Option<i64>,
    #[serde(default)]
    start_date: Option<String>,
    #[serde(default)]
    end_date: Option<String>,
    #[serde(default)]
    include_walk_forward: Option<bool>,
}

fn invalid_compare_request(message: &'static str) -> ApiError {
    ApiError::bad_request("INVALID_COMPARE_REQUEST", message)
}

async fn strategy_compare(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<StrategyCompareRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let ctx = require_session(&state, &headers).await?;
    require_csrf(&headers, &ctx)?;
    let req = parse_json_body(body)?;

    let mut profile = account_profile_from_id(&req.profile_id)
        .ok_or_else(|| invalid_compare_request("unknown account profile"))?;
    if let Some(capital) = req.initial_capital_krw {
        if capital <= 0 {
            return Err(invalid_compare_request(
                "initial_capital_krw must be positive",
            ));
        }
        profile.initial_capital_krw = capital;
    }
    let start = parse_request_date(
        req.start_date,
        "INVALID_COMPARE_REQUEST",
        "invalid start_date, expected YYYY-MM-DD",
    )?;
    let end = parse_request_date(
        req.end_date,
        "INVALID_COMPARE_REQUEST",
        "invalid end_date, expected YYYY-MM-DD",
    )?;
    if let (Some(start_date), Some(end_date)) = (start, end)
        && start_date > end_date
    {
        return Err(invalid_compare_request(
            "start_date must not be after end_date",
        ));
    }
    if let Some(requested) = &req.strategy_ids
        && requested.len() > MAX_COMPARE_STRATEGIES
    {
        return Err(invalid_compare_request(
            "strategy comparison supports at most 12 strategies",
        ));
    }

    let registry_rows = state
        .store
        .list_strategy_registry()
        .await
        .map_err(|_| ApiError::internal())?;
    let catalog = state
        .store
        .list_instrument_catalog()
        .await
        .map_err(|_| ApiError::internal())?;
    let tax_classes = tax_classes_for_catalog(&catalog);

    let requested_ids: Vec<String> = match req.strategy_ids {
        Some(ids) if !ids.is_empty() => {
            let mut seen = BTreeSet::new();
            ids.into_iter()
                .filter(|strategy_id| seen.insert(strategy_id.clone()))
                .collect()
        }
        _ => registry_rows
            .iter()
            .filter(|row| row.engine_kind == StrategyEngineKind::RustBuiltin.as_str())
            .take(MAX_COMPARE_STRATEGIES)
            .map(|row| row.strategy_id.clone())
            .collect(),
    };

    let status_by_id: BTreeMap<String, String> = registry_rows
        .iter()
        .map(|row| (row.strategy_id.clone(), row.status.clone()))
        .collect();
    let mut pre_skipped: Vec<SkippedStrategy> = Vec::new();
    let mut candidate_ids: Vec<String> = Vec::new();
    let mut instruments: BTreeSet<InstrumentId> = BTreeSet::new();
    for strategy_id in &requested_ids {
        let Some(row) = registry_rows
            .iter()
            .find(|row| row.strategy_id == *strategy_id)
        else {
            pre_skipped.push(SkippedStrategy {
                strategy_id: strategy_id.clone(),
                reason: "UNKNOWN_STRATEGY".to_owned(),
            });
            continue;
        };
        let Ok(definition) = row.to_definition() else {
            pre_skipped.push(SkippedStrategy {
                strategy_id: strategy_id.clone(),
                reason: "NOT_RUST_BUILTIN".to_owned(),
            });
            continue;
        };
        if definition.engine_kind != StrategyEngineKind::RustBuiltin {
            pre_skipped.push(SkippedStrategy {
                strategy_id: strategy_id.clone(),
                reason: "NOT_RUST_BUILTIN".to_owned(),
            });
            continue;
        }
        candidate_ids.push(strategy_id.clone());
        instruments.extend(definition.allowed_universe);
    }
    if candidate_ids.is_empty() {
        return Err(ApiError::not_found(
            "STRATEGY_DATA_NOT_FOUND",
            "no runnable rust builtin strategies were requested",
        ));
    }
    let benchmark =
        InstrumentId::parse(RISK_FREE_BENCHMARK_SYMBOL).map_err(|_| ApiError::internal())?;
    instruments.insert(benchmark.clone());

    let data = state.data.clone();
    let include_walk_forward = req.include_walk_forward.unwrap_or(true);
    let candidate_ids_for_task = candidate_ids.clone();
    let profile_for_task = profile.clone();
    let mut report =
        tokio::task::spawn_blocking(move || -> Result<StrategyComparisonReport, ApiError> {
            let panel = read_strategy_panel(&data, &instruments);
            if panel
                .bars
                .get(&benchmark)
                .is_none_or(|bars| bars.is_empty())
            {
                return Err(ApiError::not_found(
                    "BENCHMARK_DATA_NOT_FOUND",
                    "risk-free benchmark curated data is not available",
                ));
            }
            compare_builtin_strategies(
                &candidate_ids_for_task,
                &panel,
                &profile_for_task,
                &tax_classes,
                start,
                end,
                include_walk_forward,
            )
            .map_err(map_compare_error)
        })
        .await
        .map_err(|_| ApiError::internal())??;

    for row in &mut report.rows {
        if let Some(status) = status_by_id.get(&row.strategy_id) {
            row.status = status.clone();
        }
    }
    let mut skipped = pre_skipped;
    skipped.append(&mut report.skipped_strategies);
    report.skipped_strategies = skipped;

    Ok(Json(report).into_response())
}

fn u64_map_to_json(map: &BTreeMap<InstrumentId, u64>) -> JsonValue {
    let mut out = Map::new();
    for (instrument, value) in map {
        out.insert(instrument.canonical(), JsonValue::from(*value));
    }
    JsonValue::Object(out)
}

fn u32_map_to_json(map: &BTreeMap<InstrumentId, u32>) -> JsonValue {
    let mut out = Map::new();
    for (instrument, value) in map {
        out.insert(instrument.canonical(), JsonValue::from(*value));
    }
    JsonValue::Object(out)
}

fn i64_map_to_json(map: &BTreeMap<InstrumentId, i64>) -> JsonValue {
    let mut out = Map::new();
    for (instrument, value) in map {
        out.insert(instrument.canonical(), JsonValue::from(*value));
    }
    JsonValue::Object(out)
}

fn fixed_map_to_json(map: &BTreeMap<InstrumentId, FixedPoint>) -> JsonValue {
    let mut out = Map::new();
    for (instrument, value) in map {
        out.insert(instrument.canonical(), JsonValue::String(value.to_string()));
    }
    JsonValue::Object(out)
}

fn simulation_result_to_json(
    result: &SimulationResult,
    strategy_id: &str,
    profile_id: &str,
) -> JsonValue {
    let metrics = &result.metrics;
    let daily: Vec<JsonValue> = result
        .daily
        .iter()
        .map(|row| {
            json!({
                "session_date": row.session_date,
                "nav": row.nav.to_string(),
                "cash": row.cash.to_string(),
                "daily_return": row.daily_return,
                "cash_inflow": row.cash_inflow,
                "rebalance": row.rebalance,
            })
        })
        .collect();
    let rebalances: Vec<JsonValue> = result
        .rebalances
        .iter()
        .map(|row| {
            let fills: Vec<JsonValue> = row
                .fills
                .iter()
                .map(|fill| {
                    json!({
                        "instrument_id": fill.instrument_id.canonical(),
                        "side": fill.side.as_str(),
                        "quantity": fill.quantity,
                        "fill_price": fill.fill_price.to_string(),
                        "notional": fill.notional.to_string(),
                        "cost": fill.cost.to_string(),
                        "tax": fill.tax.to_string(),
                        "limit_price": fill.limit_price.map(|value| value.to_string()),
                    })
                })
                .collect();
            json!({
                "signal_date": row.signal_date,
                "execution_date": row.execution_date,
                "pretrade_nav": row.pretrade_nav.to_string(),
                "cash_after": row.cash_after.to_string(),
                "target_weights_ppm": u32_map_to_json(&row.target_weights_ppm),
                "target_cash_ppm": row.target_cash_ppm,
                "target_quantities": u64_map_to_json(&row.target_quantities),
                "fills": fills,
                "buy_notional": row.buy_notional.to_string(),
                "sell_notional": row.sell_notional.to_string(),
                "total_costs": row.total_costs.to_string(),
                "total_tax_paid": row.total_tax_paid.to_string(),
                "sell_phase_incomplete": row.sell_phase_incomplete,
                "buy_phase_halted": row.buy_phase_halted,
                "lot_quantization_l1_drag": row.lot_quantization_l1_drag.to_string(),
                "open_nav_after_costs": row.open_nav_after_costs.to_string(),
                "position_count": row.position_count,
            })
        })
        .collect();
    json!({
        "strategy_id": strategy_id,
        "profile_id": profile_id,
        "metrics": {
            "cagr": metrics.cagr,
            "annualized_volatility": metrics.annualized_volatility,
            "sharpe": metrics.sharpe,
            "max_drawdown": metrics.max_drawdown,
            "ending_nav": metrics.ending_nav.to_string(),
            "ending_cash": metrics.ending_cash.to_string(),
            "buy_notional": metrics.buy_notional.to_string(),
            "sell_notional": metrics.sell_notional.to_string(),
            "turnover": metrics.turnover,
            "total_costs": metrics.total_costs.to_string(),
            "total_tax_paid": metrics.total_tax_paid.to_string(),
            "market_pnl": metrics.market_pnl.to_string(),
            "total_contributions": metrics.total_contributions.to_string(),
            "halted_sell_rebalance_count": metrics.halted_sell_rebalance_count,
            "unfilled_buy_order_count": metrics.unfilled_buy_order_count,
            "mean_lot_quantization_l1_drag": metrics.mean_lot_quantization_l1_drag,
            "max_lot_quantization_l1_drag": metrics.max_lot_quantization_l1_drag,
            "decision_count": metrics.decision_count,
            "daily_session_count": metrics.daily_session_count,
            "accounting_conservation_error": metrics.accounting_conservation_error.to_string(),
        },
        "daily_nav": daily,
        "rebalances": rebalances,
    })
}

// ---------------------------------------------------------------------
// Stock V2 handlers
// ---------------------------------------------------------------------

fn stock_price_warning() -> JsonValue {
    json!({
        "fid_org_adj_prc": 1,
        "price_basis": "ORIGINAL_UNADJUSTED",
        "capability": "PRICE_VOLUME_RESEARCH_ONLY",
        "owner_only": true,
        "vendor_snapshot": true,
        "strict_pit": false,
        "message": "Stock V2 uses FID_ORG_ADJ_PRC=1 unadjusted price screening data for reference only.",
    })
}

fn normalize_instrument(raw: &str) -> Result<String, ApiError> {
    let instrument = InstrumentId::parse_flexible_krx(raw.trim()).map_err(|_| {
        ApiError::bad_request(
            "INVALID_INSTRUMENT_ID",
            "instrument_id must be a 6-digit KRX symbol",
        )
    })?;
    Ok(instrument.canonical())
}

async fn list_stocks(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let _ctx = require_session(&state, &headers).await?;
    let universe = state
        .store
        .list_stock_universe()
        .await
        .map_err(|_| ApiError::internal())?;
    let latest_snapshot = state
        .store
        .get_latest_stock_signal_snapshot()
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(Json(json!({
        "universe": universe,
        "latest_snapshot": latest_snapshot,
        "max_active": MAX_ACTIVE_STOCK_V2_INSTRUMENTS,
        "warning": stock_price_warning(),
    }))
    .into_response())
}

#[derive(Deserialize)]
struct RegisterStockRequest {
    instrument_id: String,
    display_name: String,
}

async fn register_stock(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<RegisterStockRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let ctx = require_session(&state, &headers).await?;
    require_csrf(&headers, &ctx)?;
    let req = parse_json_body(body)?;
    let instrument_id = normalize_instrument(&req.instrument_id)?;
    let display_name = req.display_name.trim();
    if display_name.is_empty() || display_name.chars().count() > 120 {
        return Err(ApiError::bad_request(
            "INVALID_DISPLAY_NAME",
            "display_name must be 1..=120 characters",
        ));
    }
    let row = match state
        .store
        .register_stock(
            &instrument_id,
            display_name,
            i64::from(MAX_ACTIVE_STOCK_V2_INSTRUMENTS),
        )
        .await
    {
        Ok(row) => row,
        Err(DbError::UniverseLimitReached { .. }) => {
            return Err(ApiError::conflict(
                "UNIVERSE_LIMIT_REACHED",
                "active stock universe limit reached",
            ));
        }
        Err(DbError::Sqlx(sqlx::Error::Database(db))) if db.is_unique_violation() => {
            return Err(ApiError::conflict(
                "STOCK_ALREADY_EXISTS",
                "stock is already registered",
            ));
        }
        Err(_) => return Err(ApiError::internal()),
    };
    audit(&state, "OPS", "STOCK_REGISTERED", "OK", None).await;
    Ok((StatusCode::CREATED, Json(row)).into_response())
}

#[derive(Deserialize)]
struct StockActionRequest {
    action: String,
}

async fn stock_action(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(instrument_id): Path<String>,
    body: Result<Json<StockActionRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let ctx = require_session(&state, &headers).await?;
    require_csrf(&headers, &ctx)?;
    let instrument_id = normalize_instrument(&instrument_id)?;
    let req = parse_json_body(body)?;
    let retry = match req.action.as_str() {
        "retry" => true,
        "disable" => false,
        _ => {
            return Err(ApiError::bad_request(
                "INVALID_ACTION",
                "action must be retry or disable",
            ));
        }
    };
    let row = match state
        .store
        .apply_stock_user_action(&instrument_id, retry)
        .await
    {
        Ok(row) => row,
        Err(DbError::NotFound) => {
            return Err(ApiError::not_found(
                "STOCK_NOT_FOUND",
                "stock is not registered",
            ));
        }
        Err(DbError::IllegalStockTransition { .. }) => {
            return Err(ApiError::conflict(
                "INVALID_STATE_TRANSITION",
                "stock state does not allow this action",
            ));
        }
        Err(_) => return Err(ApiError::internal()),
    };
    audit(
        &state,
        "OPS",
        "STOCK_ACTION",
        "OK",
        Some(if retry { "RETRY" } else { "DISABLE" }),
    )
    .await;
    Ok(Json(row).into_response())
}

#[derive(Deserialize)]
struct BarsQuery {
    limit: Option<usize>,
}

fn finite_opt(value: Option<f64>) -> Option<f64> {
    value.filter(|item| item.is_finite())
}

fn compute_indicators(bars: &[DailyBar]) -> JsonValue {
    let closes: Vec<f64> = bars.iter().map(|bar| bar.close.to_f64()).collect();
    use lagrange_core::factors::{
        avg_volume, max_drawdown, realized_vol_annualized, return_sessions, sma, volume_ratio,
    };
    json!({
        "sma_20": finite_opt(sma(&closes, 20)),
        "sma_50": finite_opt(sma(&closes, 50)),
        "sma_60": finite_opt(sma(&closes, 60)),
        "sma_200": finite_opt(sma(&closes, 200)),
        "vol_20": finite_opt(realized_vol_annualized(&closes, 20)),
        "vol_60": finite_opt(realized_vol_annualized(&closes, 60)),
        "vol_120": finite_opt(realized_vol_annualized(&closes, 120)),
        "return_20": finite_opt(return_sessions(&closes, 20)),
        "return_60": finite_opt(return_sessions(&closes, 60)),
        "return_120": finite_opt(return_sessions(&closes, 120)),
        "max_drawdown_120": finite_opt(max_drawdown(&closes, 120)),
        "avg_volume_20": finite_opt(avg_volume(bars, 20)),
        "volume_ratio_20_60": finite_opt(volume_ratio(bars, 20, 60)),
    })
}

async fn stock_bars(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(instrument_id): Path<String>,
    query: Result<Query<BarsQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let _ctx = require_session(&state, &headers).await?;
    let query = parse_query(query)?;
    let instrument_id = normalize_instrument(&instrument_id)?;
    let instrument = InstrumentId::parse(&instrument_id)
        .map_err(|_| ApiError::bad_request("INVALID_INSTRUMENT_ID", "invalid instrument_id"))?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_STOCK_BAR_LIMIT)
        .clamp(1, 2_000);
    let universe = state
        .store
        .list_stock_universe()
        .await
        .map_err(|_| ApiError::internal())?;
    let stock = universe
        .into_iter()
        .find(|row| row.instrument_id == instrument_id)
        .ok_or_else(|| ApiError::not_found("STOCK_NOT_FOUND", "stock is not registered"))?;
    let generation = u64::try_from(stock.generation).map_err(|_| ApiError::internal())?;
    let mut bars = state
        .data
        .read_stock_v2_bars(&instrument, generation)
        .map_err(|error| match error {
            StoreError::NotFound { .. } => {
                ApiError::not_found("BARS_NOT_FOUND", "bars not available for this generation")
            }
            _ => ApiError::internal(),
        })?;
    if bars.len() > limit {
        let start = bars.len() - limit;
        bars = bars.split_off(start);
    }
    let indicators = compute_indicators(&bars);
    Ok(Json(json!({
        "instrument_id": instrument_id,
        "generation": generation,
        "limit": limit,
        "count": bars.len(),
        "bars": bars,
        "indicators": indicators,
        "warning": stock_price_warning(),
    }))
    .into_response())
}

// ---------------------------------------------------------------------
// VTS handlers (PostgreSQL boundary only, zero broker calls)
// ---------------------------------------------------------------------

async fn vts_state(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let _ctx = require_session(&state, &headers).await?;
    let control = state
        .store
        .get_vts_control()
        .await
        .map_err(|_| ApiError::internal())?;
    let latest_snapshot = state
        .store
        .get_latest_vts_account_snapshot()
        .await
        .map_err(|_| ApiError::internal())?;
    let intents = state
        .store
        .list_vts_order_intents(20)
        .await
        .map_err(|_| ApiError::internal())?;
    let mut intent_views = Vec::with_capacity(intents.len());
    for intent in &intents {
        let legs = state
            .store
            .list_vts_order_legs_for_intent(intent.intent_id)
            .await
            .unwrap_or_default();
        let mut view = serde_json::to_value(intent).map_err(|_| ApiError::internal())?;
        if let Some(object) = view.as_object_mut() {
            object.insert(
                "legs".to_owned(),
                serde_json::to_value(legs).map_err(|_| ApiError::internal())?,
            );
        }
        intent_views.push(view);
    }
    Ok(Json(json!({
        "control": control,
        "latest_snapshot": latest_snapshot,
        "intents": intent_views,
        "vts_enabled": state.vts_enabled,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct VtsPreviewRequest {
    publication_id: Uuid,
    execution_date: NaiveDate,
}

#[derive(Deserialize)]
struct VtsApproveRequest {
    publication_id: Uuid,
    execution_date: NaiveDate,
    #[serde(default)]
    totp_code: Option<String>,
}

struct VtsPreviewOutcome {
    publication: Etf11PublicationRow,
    control: VtsControlRow,
    plan: Result<VtsRebalancePlan, VtsBlockReason>,
}

fn publication_to_signal(
    publication: &Etf11PublicationRow,
    execution_date: NaiveDate,
) -> Result<SignalV2Input, ApiError> {
    let targets =
        parse_targets_json(&publication.targets_json).map_err(|_| ApiError::internal())?;
    let cash_ppm = u32::try_from(publication.cash_weight_ppm).map_err(|_| ApiError::internal())?;
    Ok(SignalV2Input {
        strategy_config_id: publication.signal_source.clone(),
        published_run_id: publication.publication_id.to_string(),
        strategy_id: publication.strategy_id.clone(),
        strategy_version: publication.strategy_version.clone(),
        target_snapshot_sha256: publication.target_snapshot_sha256.clone(),
        recommendation_as_of: TradingDate::from_naive(publication.as_of),
        execution_date: TradingDate::from_naive(execution_date),
        observed_at: UtcTimestamp::from_datetime(publication.published_at),
        cash_ppm,
        targets,
    })
}

fn vts_snapshot_invalid() -> ApiError {
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "VTS_SNAPSHOT_INVALID",
        "latest VTS account snapshot cannot be used",
    )
}

fn parse_vts_balance(snapshot: &VtsAccountSnapshotRow) -> Result<VtsBalanceState, ApiError> {
    let holdings_array = snapshot
        .holdings_json
        .as_array()
        .ok_or_else(vts_snapshot_invalid)?;
    let mut holdings = Vec::with_capacity(holdings_array.len());
    for item in holdings_array {
        let object = item.as_object().ok_or_else(vts_snapshot_invalid)?;
        let symbol = object
            .get("symbol")
            .and_then(JsonValue::as_str)
            .ok_or_else(vts_snapshot_invalid)?;
        let instrument_id =
            InstrumentId::parse_flexible_krx(symbol).map_err(|_| vts_snapshot_invalid())?;
        let quantity = object
            .get("quantity")
            .and_then(value_as_u64)
            .ok_or_else(vts_snapshot_invalid)?;
        let orderable_quantity = object
            .get("orderable_quantity")
            .and_then(value_as_u64)
            .unwrap_or(quantity);
        let reference_price_krw = object.get("reference_price_krw").and_then(value_as_i64);
        holdings.push(VtsHoldingState {
            instrument_id,
            quantity,
            orderable_quantity,
            reference_price_krw,
        });
    }
    Ok(VtsBalanceState {
        nass_amt: snapshot.net_asset_krw,
        holdings,
    })
}

fn vts_limits_from_control(control: &VtsControlRow) -> Result<VtsSafetyLimits, ApiError> {
    let max_concentrated_positions =
        usize::try_from(control.max_concentrated_positions).map_err(|_| ApiError::internal())?;
    let max_daily_turnover_bps = match control.max_daily_turnover_bps {
        Some(value) => Some(u32::try_from(value).map_err(|_| ApiError::internal())?),
        None => None,
    };
    let max_daily_orders = match control.max_daily_orders {
        Some(value) => Some(usize::try_from(value).map_err(|_| ApiError::internal())?),
        None => None,
    };
    let max_reference_gap_bps = match control.max_reference_gap_bps {
        Some(value) => Some(u32::try_from(value).map_err(|_| ApiError::internal())?),
        None => None,
    };
    Ok(VtsSafetyLimits {
        kill_switch: control.kill_switch,
        min_dispersed_nav_krw: control.min_dispersed_nav_krw,
        max_concentrated_positions,
        max_account_nav_krw: control.max_account_nav_krw,
        max_single_order_krw: control.max_single_order_krw,
        max_daily_turnover_bps,
        max_daily_orders,
        max_reference_gap_bps,
    })
}

fn vts_price_mode(raw: &str) -> Result<VtsPriceMode, ApiError> {
    match raw {
        "prior_close" => Ok(VtsPriceMode::PriorClose),
        "buffer_limit" => Ok(VtsPriceMode::BufferLimit),
        _ => Err(ApiError::internal()),
    }
}

async fn compute_vts_preview(
    state: &AppState,
    publication_id: Uuid,
    execution_date: NaiveDate,
) -> Result<VtsPreviewOutcome, ApiError> {
    let publication = state
        .store
        .get_etf11_publication_by_id(publication_id)
        .await
        .map_err(|_| ApiError::internal())?
        .ok_or_else(|| {
            ApiError::not_found("PUBLICATION_NOT_FOUND", "ETF11 publication not found")
        })?;
    let control = state
        .store
        .get_vts_control()
        .await
        .map_err(|_| ApiError::internal())?;
    if publication.strategy_id != control.active_strategy_id {
        return Ok(VtsPreviewOutcome {
            publication,
            control,
            plan: Err(VtsBlockReason::StrategyMismatch),
        });
    }
    let Ok(allowed_symbols) = parse_allowed_symbols_json(&control.allowed_symbols_json) else {
        return Ok(VtsPreviewOutcome {
            publication,
            control,
            plan: Err(VtsBlockReason::AllowedSymbolsEmpty),
        });
    };
    let snapshot = state
        .store
        .get_latest_vts_account_snapshot()
        .await
        .map_err(|_| ApiError::internal())?;
    let Some(snapshot) = snapshot else {
        return Ok(VtsPreviewOutcome {
            publication,
            control,
            plan: Err(VtsBlockReason::NetAssetUnavailable),
        });
    };
    let signal = publication_to_signal(&publication, execution_date)?;
    let balance = parse_vts_balance(&snapshot)?;
    let limits = vts_limits_from_control(&control)?;
    let price_mode = vts_price_mode(&control.price_mode)?;
    let limit_buffer_bps =
        u16::try_from(control.limit_buffer_bps).map_err(|_| ApiError::internal())?;
    let intents = state
        .store
        .list_vts_order_intents(100)
        .await
        .unwrap_or_default();
    let existing_daily_orders = intents
        .iter()
        .filter(|intent| intent.execution_date == execution_date && intent.status != "CANCELLED")
        .count();
    let plan = plan_rebalance(
        &signal,
        &balance,
        &allowed_symbols,
        &limits,
        SafetyLimitsPolicy::Vts,
        price_mode,
        limit_buffer_bps,
        existing_daily_orders,
    );
    Ok(VtsPreviewOutcome {
        publication,
        control,
        plan,
    })
}

fn vts_preview_to_json(outcome: &VtsPreviewOutcome, execution_date: NaiveDate) -> JsonValue {
    let (allowed, block_reason, account_nav_krw, plan_state, legs) = match &outcome.plan {
        Ok(plan) => {
            let legs: Vec<JsonValue> = plan
                .legs()
                .iter()
                .map(|leg| {
                    json!({
                        "instrument_id": leg.instrument_id.canonical(),
                        "symbol": leg.symbol,
                        "side": leg.side.as_str(),
                        "planned_quantity": leg.planned_quantity,
                        "limit_price_krw": leg.limit_price_krw,
                        "notional_krw": leg.notional_krw,
                    })
                })
                .collect();
            let state = match plan.state {
                VtsRebalanceState::NoTrade => "NO_TRADE",
                VtsRebalanceState::Planned => "PLANNED",
            };
            (
                true,
                JsonValue::Null,
                Some(plan.account_nav_krw),
                Some(state),
                legs,
            )
        }
        Err(reason) => (
            false,
            JsonValue::String(reason.as_str().to_owned()),
            None,
            None,
            Vec::new(),
        ),
    };
    json!({
        "publication_id": outcome.publication.publication_id,
        "strategy_id": outcome.publication.strategy_id,
        "as_of": outcome.publication.as_of,
        "execution_date": execution_date,
        "kill_switch": outcome.control.kill_switch,
        "price_mode": outcome.control.price_mode,
        "limit_buffer_bps": outcome.control.limit_buffer_bps,
        "allowed": allowed,
        "block_reason": block_reason,
        "account_nav_krw": account_nav_krw,
        "state": plan_state,
        "legs": legs,
        "zero_broker_calls": true,
    })
}

async fn vts_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<VtsPreviewRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let ctx = require_session(&state, &headers).await?;
    require_csrf(&headers, &ctx)?;
    let req = parse_json_body(body)?;
    let outcome = compute_vts_preview(&state, req.publication_id, req.execution_date).await?;
    Ok(Json(vts_preview_to_json(&outcome, req.execution_date)).into_response())
}

async fn vts_create_intent(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<VtsApproveRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let ctx = require_session(&state, &headers).await?;
    require_csrf(&headers, &ctx)?;
    let req = parse_json_body(body)?;
    if !state.vts_enabled {
        audit(
            &state,
            "VTS",
            "INTENT_APPROVE",
            "DENIED",
            Some("VTS_DISABLED"),
        )
        .await;
        return Err(ApiError::conflict(
            "VTS_DISABLED",
            "VTS mock execution is disabled on this server",
        ));
    }
    if let Err(error) = consume_step_up(&state, req.totp_code.as_deref()).await {
        audit(&state, "VTS", "INTENT_APPROVE", "DENIED", Some("STEP_UP")).await;
        return Err(error);
    }
    let outcome = compute_vts_preview(&state, req.publication_id, req.execution_date).await?;
    if let Err(reason) = &outcome.plan {
        audit(
            &state,
            "VTS",
            "INTENT_APPROVE",
            "DENIED",
            Some("VTS_BLOCKED"),
        )
        .await;
        return Err(if *reason == VtsBlockReason::KillSwitchActive {
            ApiError::conflict("KILL_SWITCH_ACTIVE", "VTS kill switch is active")
        } else if *reason == VtsBlockReason::StrategyMismatch {
            ApiError::conflict(
                "STRATEGY_MISMATCH",
                "publication strategy does not match the active VTS strategy",
            )
        } else {
            ApiError::conflict("VTS_BLOCKED", "VTS safety guard blocked the order intent")
        });
    }
    let intent = state
        .store
        .insert_vts_order_intent(&NewVtsOrderIntent {
            intent_id: Uuid::new_v4(),
            publication_id: outcome.publication.publication_id,
            strategy_id: outcome.publication.strategy_id.clone(),
            as_of: outcome.publication.as_of,
            execution_date: req.execution_date,
            target_snapshot_sha256: outcome.publication.target_snapshot_sha256.clone(),
            targets_json: outcome.publication.targets_json.clone(),
            price_mode: outcome.control.price_mode.clone(),
            limit_buffer_bps: outcome.control.limit_buffer_bps,
            approved_at: Utc::now(),
            signal_source: outcome.publication.signal_source.clone(),
            approval_mode: "MANUAL_OTP".to_owned(),
            allowed_universe_sha256: outcome.publication.allowed_universe_sha256.clone(),
        })
        .await
        .map_err(|error| match error {
            DbError::Sqlx(sqlx::Error::Database(db)) if db.is_unique_violation() => {
                ApiError::conflict(
                    "INTENT_ALREADY_EXISTS",
                    "an active VTS intent already exists",
                )
            }
            _ => ApiError::internal(),
        })?;
    audit(&state, "VTS", "INTENT_APPROVED", "OK", None).await;
    Ok((StatusCode::CREATED, Json(intent)).into_response())
}

async fn vts_cancel_intent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(intent_id): Path<String>,
) -> Result<Response, ApiError> {
    let ctx = require_session(&state, &headers).await?;
    require_csrf(&headers, &ctx)?;
    let intent_id = Uuid::parse_str(intent_id.trim())
        .map_err(|_| ApiError::bad_request("INVALID_INTENT_ID", "invalid intent_id"))?;
    let updated = state
        .store
        .request_vts_intent_cancel(intent_id)
        .await
        .map_err(|_| ApiError::internal())?;
    if !updated {
        return Err(ApiError::not_found(
            "INTENT_NOT_FOUND",
            "VTS order intent not found",
        ));
    }
    audit(&state, "VTS", "INTENT_CANCEL", "OK", None).await;
    Ok(Json(json!({
        "intent_id": intent_id,
        "cancel_requested": true,
    }))
    .into_response())
}

fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct VtsControlPatch {
    #[serde(default)]
    kill_switch: Option<bool>,
    #[serde(default)]
    price_mode: Option<String>,
    #[serde(default)]
    limit_buffer_bps: Option<i32>,
    #[serde(default)]
    min_dispersed_nav_krw: Option<i64>,
    #[serde(default)]
    max_concentrated_positions: Option<i32>,
    #[serde(default, deserialize_with = "double_option")]
    max_account_nav_krw: Option<Option<i64>>,
    #[serde(default, deserialize_with = "double_option")]
    max_single_order_krw: Option<Option<i64>>,
    #[serde(default, deserialize_with = "double_option")]
    max_daily_turnover_bps: Option<Option<i32>>,
    #[serde(default, deserialize_with = "double_option")]
    max_daily_orders: Option<Option<i32>>,
    #[serde(default, deserialize_with = "double_option")]
    max_reference_gap_bps: Option<Option<i32>>,
    #[serde(default)]
    active_strategy_id: Option<String>,
    #[serde(default)]
    allowed_symbols: Option<Vec<String>>,
    #[serde(default)]
    execution_mode: Option<String>,
    #[serde(default)]
    totp_code: Option<String>,
}

fn invalid_control() -> ApiError {
    ApiError::bad_request("INVALID_CONTROL", "invalid VTS control value")
}

async fn vts_update_control(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<VtsControlPatch>, JsonRejection>,
) -> Result<Response, ApiError> {
    let ctx = require_session(&state, &headers).await?;
    require_csrf(&headers, &ctx)?;
    let req = parse_json_body(body)?;

    let limits_changed = req.price_mode.is_some()
        || req.limit_buffer_bps.is_some()
        || req.min_dispersed_nav_krw.is_some()
        || req.max_concentrated_positions.is_some()
        || req.max_account_nav_krw.is_some()
        || req.max_single_order_krw.is_some()
        || req.max_daily_turnover_bps.is_some()
        || req.max_daily_orders.is_some()
        || req.max_reference_gap_bps.is_some();
    let disabling_kill_switch = req.kill_switch == Some(false);
    let binding_changed_requested = req.active_strategy_id.is_some()
        || req.allowed_symbols.is_some()
        || req.execution_mode.is_some();
    let sensitive = limits_changed || disabling_kill_switch || binding_changed_requested;
    if sensitive && let Err(error) = consume_step_up(&state, req.totp_code.as_deref()).await {
        audit(&state, "VTS", "CONTROL_UPDATE", "DENIED", Some("STEP_UP")).await;
        return Err(error);
    }

    let current = state
        .store
        .get_vts_control()
        .await
        .map_err(|_| ApiError::internal())?;
    let kill_switch = req.kill_switch.unwrap_or(current.kill_switch);
    let price_mode = match req.price_mode {
        Some(mode) if mode == "prior_close" || mode == "buffer_limit" => mode,
        Some(_) => return Err(invalid_control()),
        None => current.price_mode.clone(),
    };
    let limit_buffer_bps = req.limit_buffer_bps.unwrap_or(current.limit_buffer_bps);
    if !(0..=500).contains(&limit_buffer_bps) {
        return Err(invalid_control());
    }
    let min_dispersed_nav_krw = req
        .min_dispersed_nav_krw
        .unwrap_or(current.min_dispersed_nav_krw);
    if min_dispersed_nav_krw <= 0 {
        return Err(invalid_control());
    }
    let max_concentrated_positions = req
        .max_concentrated_positions
        .unwrap_or(current.max_concentrated_positions);
    if !(1..=11).contains(&max_concentrated_positions) {
        return Err(invalid_control());
    }
    let max_account_nav_krw = match req.max_account_nav_krw {
        Some(value) => value,
        None => current.max_account_nav_krw,
    };
    if max_account_nav_krw.is_some_and(|value| value <= 0) {
        return Err(invalid_control());
    }
    let max_single_order_krw = match req.max_single_order_krw {
        Some(value) => value,
        None => current.max_single_order_krw,
    };
    if max_single_order_krw.is_some_and(|value| value <= 0) {
        return Err(invalid_control());
    }
    let max_daily_turnover_bps = match req.max_daily_turnover_bps {
        Some(value) => value,
        None => current.max_daily_turnover_bps,
    };
    if max_daily_turnover_bps.is_some_and(|value| !(1..=100_000).contains(&value)) {
        return Err(invalid_control());
    }
    let max_daily_orders = match req.max_daily_orders {
        Some(value) => value,
        None => current.max_daily_orders,
    };
    if max_daily_orders.is_some_and(|value| value <= 0) {
        return Err(invalid_control());
    }
    let max_reference_gap_bps = match req.max_reference_gap_bps {
        Some(value) => value,
        None => current.max_reference_gap_bps,
    };
    if max_reference_gap_bps.is_some_and(|value| !(1..=10_000).contains(&value)) {
        return Err(invalid_control());
    }

    let binding_locks_active = req.active_strategy_id.is_some() || req.allowed_symbols.is_some();

    let target_strategy_id = req
        .active_strategy_id
        .as_deref()
        .unwrap_or(&current.active_strategy_id);
    let target_strategy = state
        .store
        .get_strategy_registry(target_strategy_id)
        .await
        .map_err(|_| ApiError::internal())?;
    let target_definition = target_strategy
        .as_ref()
        .and_then(|row| row.to_definition().ok());
    if req.active_strategy_id.is_some() {
        let bindable = target_definition
            .as_ref()
            .is_some_and(|definition| definition.status.is_vts_bindable());
        if !bindable {
            return Err(ApiError::bad_request(
                "STRATEGY_NOT_BINDABLE",
                "strategy is not eligible for VTS binding",
            ));
        }
    }

    let cap_inputs_touched = req.active_strategy_id.is_some()
        || req.max_account_nav_krw.is_some()
        || req.max_single_order_krw.is_some();
    if cap_inputs_touched
        && let (Some(definition), Some(nav_cap), Some(order_cap)) = (
            target_definition.as_ref(),
            max_account_nav_krw,
            max_single_order_krw,
        )
        && !check_single_order_cap_consistency(nav_cap, definition.max_single_weight_ppm, order_cap)
    {
        return Err(ApiError::bad_request(
            "SINGLE_ORDER_CAP_INCONSISTENT",
            "max_single_order_krw is too small for the strategy max_single_weight_ppm",
        ));
    }

    let execution_mode = match req.execution_mode.as_deref() {
        Some("MANUAL_OTP") => "MANUAL_OTP".to_owned(),
        Some("SCHEDULED_AUTO") => "SCHEDULED_AUTO".to_owned(),
        Some(_) => return Err(invalid_control()),
        None => current.execution_mode.clone(),
    };

    let catalog = state
        .store
        .list_instrument_catalog()
        .await
        .map_err(|_| ApiError::internal())?;
    let active_catalog: BTreeSet<String> = catalog
        .into_iter()
        .filter(|row| row.is_active)
        .map(|row| row.instrument_id)
        .collect();

    let next_allowed_symbols_json = if let Some(symbols) = &req.allowed_symbols {
        if symbols.is_empty() {
            return Err(invalid_control());
        }
        let mut next = BTreeSet::new();
        for raw in symbols {
            let instrument = InstrumentId::parse(raw).map_err(|_| invalid_control())?;
            let canonical = instrument.canonical();
            if !active_catalog.contains(&canonical) {
                return Err(invalid_control());
            }
            next.insert(canonical);
        }
        if let Some(definition) = target_definition.as_ref() {
            for instrument in &definition.allowed_universe {
                if !next.contains(&instrument.canonical()) {
                    return Err(invalid_control());
                }
            }
        }
        let canonical: Vec<String> = next.into_iter().collect();
        json!(canonical)
    } else if req.active_strategy_id.is_some() {
        let definition = target_definition.as_ref().ok_or_else(invalid_control)?;
        let mut next: BTreeSet<String> = definition
            .allowed_universe
            .iter()
            .map(InstrumentId::canonical)
            .collect();
        if let Some(snapshot) = state
            .store
            .get_latest_vts_account_snapshot()
            .await
            .map_err(|_| ApiError::internal())?
            && let Some(holdings) = snapshot.holdings_json.as_array()
        {
            for holding in holdings {
                let Some(object) = holding.as_object() else {
                    continue;
                };
                let Some(symbol) = object.get("symbol").and_then(JsonValue::as_str) else {
                    continue;
                };
                let quantity = object.get("quantity").and_then(value_as_u64).unwrap_or(0);
                if quantity == 0 {
                    continue;
                }
                let Ok(instrument) = InstrumentId::parse_flexible_krx(symbol) else {
                    continue;
                };
                let canonical = instrument.canonical();
                if active_catalog.contains(&canonical) {
                    next.insert(canonical);
                }
            }
        }
        let canonical: Vec<String> = next.into_iter().collect();
        json!(canonical)
    } else {
        current.allowed_symbols_json.clone()
    };
    let active_strategy_id = req
        .active_strategy_id
        .clone()
        .unwrap_or_else(|| current.active_strategy_id.clone());
    let update = VtsControlUpdate {
        kill_switch,
        price_mode,
        limit_buffer_bps,
        min_dispersed_nav_krw,
        max_concentrated_positions,
        max_account_nav_krw,
        max_single_order_krw,
        max_daily_turnover_bps,
        max_daily_orders,
        max_reference_gap_bps,
        active_strategy_id,
        allowed_symbols_json: next_allowed_symbols_json,
        execution_mode,
    };
    let updated = state
        .store
        .update_vts_control_atomic(&update, binding_locks_active)
        .await
        .map_err(|error| match error {
            DbError::ActiveVtsIntentExists => ApiError::conflict(
                "ACTIVE_INTENT_EXISTS",
                "an active VTS intent prevents changing strategy or allowed symbols",
            ),
            _ => ApiError::internal(),
        })?;
    let action = if req.kill_switch == Some(true) && !sensitive {
        "KILL_SWITCH_ENABLE"
    } else {
        "CONTROL_UPDATE"
    };
    audit(
        &state,
        "VTS",
        action,
        "OK",
        if sensitive { Some("STEP_UP") } else { None },
    )
    .await;
    Ok(Json(updated).into_response())
}

// ---------------------------------------------------------------------
// Manual live journal handlers
// ---------------------------------------------------------------------

fn default_cost_bps() -> u16 {
    15
}

fn default_limit_buffer_bps() -> u16 {
    200
}

#[derive(Deserialize)]
struct JournalPlanRequest {
    publication_id: Uuid,
    account_type: String,
    #[serde(default)]
    execution_date: Option<NaiveDate>,
    cash_krw: JsonValue,
    #[serde(default)]
    holdings: JsonValue,
    #[serde(default)]
    avg_cost_krw: JsonValue,
    #[serde(default = "default_cost_bps")]
    cost_bps: u16,
    #[serde(default = "default_limit_buffer_bps")]
    limit_buffer_bps: u16,
}

fn value_as_i64(value: &JsonValue) -> Option<i64> {
    match value {
        JsonValue::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|item| i64::try_from(item).ok())),
        JsonValue::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn value_as_u64(value: &JsonValue) -> Option<u64> {
    match value {
        JsonValue::Number(number) => number
            .as_u64()
            .or_else(|| number.as_i64().and_then(|item| u64::try_from(item).ok())),
        JsonValue::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn value_as_u32(value: &JsonValue) -> Option<u32> {
    value_as_u64(value).and_then(|item| u32::try_from(item).ok())
}

fn parse_fixed_value(value: &JsonValue) -> Option<FixedPoint> {
    match value {
        JsonValue::String(text) => FixedPoint::parse(text).ok(),
        JsonValue::Number(number) => {
            if let Some(value) = number.as_i64() {
                Some(FixedPoint::from_int(value))
            } else if let Some(value) = number.as_u64() {
                i64::try_from(value).ok().map(FixedPoint::from_int)
            } else {
                FixedPoint::parse(&number.to_string()).ok()
            }
        }
        _ => None,
    }
}

fn parse_holdings_map(value: &JsonValue) -> Result<BTreeMap<InstrumentId, u64>, ApiError> {
    let invalid = || {
        ApiError::bad_request(
            "INVALID_HOLDINGS",
            "holdings must map instrument_id to share quantity",
        )
    };
    let mut out = BTreeMap::new();
    if value.is_null() {
        return Ok(out);
    }
    match value {
        JsonValue::Object(map) => {
            for (symbol, quantity) in map {
                let instrument = InstrumentId::parse_flexible_krx(symbol).map_err(|_| invalid())?;
                let quantity = value_as_u64(quantity).ok_or_else(invalid)?;
                out.insert(instrument, quantity);
            }
        }
        JsonValue::Array(items) => {
            for item in items {
                let object = item.as_object().ok_or_else(invalid)?;
                let symbol = object
                    .get("instrument_id")
                    .or_else(|| object.get("symbol"))
                    .and_then(JsonValue::as_str)
                    .ok_or_else(invalid)?;
                let instrument = InstrumentId::parse_flexible_krx(symbol).map_err(|_| invalid())?;
                let quantity = object
                    .get("quantity")
                    .or_else(|| object.get("shares"))
                    .and_then(value_as_u64)
                    .ok_or_else(invalid)?;
                out.insert(instrument, quantity);
            }
        }
        _ => return Err(invalid()),
    }
    Ok(out)
}

fn parse_fixed_map(value: &JsonValue) -> Result<BTreeMap<InstrumentId, FixedPoint>, ApiError> {
    let invalid = || {
        ApiError::bad_request(
            "INVALID_AVG_COST",
            "avg_cost_krw must map instrument_id to a decimal price",
        )
    };
    let mut out = BTreeMap::new();
    if value.is_null() {
        return Ok(out);
    }
    let object = value.as_object().ok_or_else(invalid)?;
    for (symbol, amount) in object {
        let instrument = InstrumentId::parse_flexible_krx(symbol).map_err(|_| invalid())?;
        let amount = parse_fixed_value(amount).ok_or_else(invalid)?;
        out.insert(instrument, amount);
    }
    Ok(out)
}

async fn journal_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<JsonValue>, JsonRejection>,
) -> Result<Response, ApiError> {
    let ctx = require_session(&state, &headers).await?;
    require_csrf(&headers, &ctx)?;
    let raw = parse_json_body(body)?;
    if reject_forbidden_credential_keys(&raw).is_err() {
        audit(&state, "JOURNAL", "PLAN", "DENIED", Some("FORBIDDEN_KEY")).await;
        return Err(ApiError::bad_request(
            "FORBIDDEN_CREDENTIAL_KEY",
            "request must not contain credential or account keys",
        ));
    }
    let req: JournalPlanRequest =
        serde_json::from_value(raw).map_err(|_| ApiError::invalid_json())?;
    let tax_mode = match req.account_type.as_str() {
        "isa" => TaxMode::Untaxed,
        "kr_individual" => TaxMode::KrIndividual,
        _ => {
            return Err(ApiError::bad_request(
                "INVALID_ACCOUNT_TYPE",
                "account_type must be isa or kr_individual",
            ));
        }
    };
    let publication = state
        .store
        .get_etf11_publication_by_id(req.publication_id)
        .await
        .map_err(|_| ApiError::internal())?
        .ok_or_else(|| {
            ApiError::not_found("PUBLICATION_NOT_FOUND", "ETF11 publication not found")
        })?;
    let execution_date = req.execution_date.unwrap_or(publication.as_of);
    let signal = publication_to_signal(&publication, execution_date)?;
    let cash_krw = parse_fixed_value(&req.cash_krw).ok_or_else(|| {
        ApiError::bad_request(
            "INVALID_CASH",
            "cash_krw must be a number or decimal string",
        )
    })?;
    let holdings = parse_holdings_map(&req.holdings)?;
    let avg_cost_krw = parse_fixed_map(&req.avg_cost_krw)?;
    let account = ManualAccountState {
        cash_krw,
        holdings,
        avg_cost_krw,
    };
    let catalog = state
        .store
        .list_instrument_catalog()
        .await
        .map_err(|_| ApiError::internal())?;
    let mut tax_classes = BTreeMap::new();
    for row in catalog {
        let instrument_id =
            InstrumentId::parse(&row.instrument_id).map_err(|_| ApiError::internal())?;
        let tax_class = row
            .tax_class
            .parse::<TaxClass>()
            .map_err(|_| ApiError::internal())?;
        tax_classes.insert(instrument_id, tax_class);
    }
    let sheet = plan_live_journal_with_tax(
        &signal,
        &account,
        tax_mode,
        &tax_classes,
        req.cost_bps,
        req.limit_buffer_bps,
    )
    .map_err(|_| {
        ApiError::bad_request(
            "JOURNAL_PLAN_FAILED",
            "unable to plan live journal from the provided account state",
        )
    })?;
    let sheet_json = order_sheet_to_json(&sheet);
    let entry = state
        .store
        .insert_live_journal_plan(
            Some(publication.publication_id),
            &req.account_type,
            execution_date,
            &sheet_json,
        )
        .await
        .map_err(|_| ApiError::internal())?;
    audit(&state, "JOURNAL", "PLAN", "OK", None).await;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "journal_id": entry.journal_id,
            "publication_id": entry.publication_id,
            "account_type": entry.account_type,
            "execution_date": entry.execution_date,
            "status": entry.status,
            "order_sheet": sheet_json,
        })),
    )
        .into_response())
}

fn planned_order_to_json(order: &PlannedOrder) -> JsonValue {
    json!({
        "instrument_id": order.instrument_id.canonical(),
        "symbol": order.symbol,
        "side": order.side.as_str(),
        "quantity": order.quantity,
        "requested_quantity": order.requested_quantity,
        "reference_close_krw": order.reference_close_krw,
        "limit_price_krw": order.limit_price_krw.to_string(),
        "estimated_notional_krw": order.estimated_notional_krw.to_string(),
        "estimated_fee_krw": order.estimated_fee_krw.to_string(),
        "estimated_tax_krw": order.estimated_tax_krw.to_string(),
        "estimated_net_cash_krw": order.estimated_net_cash_krw.to_string(),
    })
}

fn order_sheet_to_json(sheet: &OrderSheet) -> JsonValue {
    json!({
        "schema": sheet.schema,
        "account_type": sheet.account_type(),
        "tax_mode": match sheet.tax_mode {
            TaxMode::Untaxed => "untaxed",
            TaxMode::KrIndividual => "kr_individual",
        },
        "buy_gate_rule": sheet.buy_gate_rule,
        "signal": sheet.signal,
        "assumptions": sheet.assumptions,
        "pretrade_nav_krw": sheet.pretrade_nav_krw.to_string(),
        "initial_cash_krw": sheet.initial_cash_krw.to_string(),
        "available_buy_cash_krw": sheet.available_buy_cash_krw.to_string(),
        "remaining_cash_krw": sheet.remaining_cash_krw.to_string(),
        "estimated_sell_notional_krw": sheet.estimated_sell_notional_krw.to_string(),
        "estimated_sell_fee_krw": sheet.estimated_sell_fee_krw.to_string(),
        "estimated_sell_tax_krw": sheet.estimated_sell_tax_krw.to_string(),
        "estimated_sell_net_proceeds_krw": sheet.estimated_sell_net_proceeds_krw.to_string(),
        "estimated_buy_notional_krw": sheet.estimated_buy_notional_krw.to_string(),
        "estimated_buy_fee_krw": sheet.estimated_buy_fee_krw.to_string(),
        "estimated_total_fee_krw": sheet.estimated_total_fee_krw.to_string(),
        "estimated_total_tax_krw": sheet.estimated_total_tax_krw.to_string(),
        "planned_buy_notional_plus_fee_krw": sheet.planned_buy_notional_plus_fee_krw.to_string(),
        "planned_buy_within_available_cash": sheet.planned_buy_within_available_cash,
        "reference_closes_krw": i64_map_to_json(&sheet.reference_closes_krw),
        "target_weights_ppm": u32_map_to_json(&sheet.target_weights_ppm),
        "target_cash_ppm": sheet.target_cash_ppm,
        "current_shares": u64_map_to_json(&sheet.current_shares),
        "target_shares": u64_map_to_json(&sheet.target_shares),
        "projected_shares": u64_map_to_json(&sheet.projected_shares),
        "avg_cost_krw": fixed_map_to_json(&sheet.avg_cost_krw),
        "orders": sheet.orders.iter().map(planned_order_to_json).collect::<Vec<_>>(),
        "lot_quantization_l1_drag": sheet.lot_quantization_l1_drag.to_string(),
        "lot_drag_warning": sheet.lot_drag_warning,
        "warnings": sheet.warnings,
    })
}

fn json_object(value: &JsonValue) -> Result<&Map<String, JsonValue>, ApiError> {
    value.as_object().ok_or_else(ApiError::internal)
}

fn json_str<'a>(object: &'a Map<String, JsonValue>, key: &str) -> Result<&'a str, ApiError> {
    object
        .get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(ApiError::internal)
}

fn json_fp(object: &Map<String, JsonValue>, key: &str) -> Result<FixedPoint, ApiError> {
    object
        .get(key)
        .and_then(parse_fixed_value)
        .ok_or_else(ApiError::internal)
}

fn json_i64(object: &Map<String, JsonValue>, key: &str) -> Result<i64, ApiError> {
    object
        .get(key)
        .and_then(value_as_i64)
        .ok_or_else(ApiError::internal)
}

fn json_u64(object: &Map<String, JsonValue>, key: &str) -> Result<u64, ApiError> {
    object
        .get(key)
        .and_then(value_as_u64)
        .ok_or_else(ApiError::internal)
}

fn parse_string_map(value: &JsonValue) -> BTreeMap<String, String> {
    value
        .as_object()
        .map(|object| {
            object
                .iter()
                .filter_map(|(key, item)| item.as_str().map(|text| (key.clone(), text.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_u64_map(value: &JsonValue) -> Result<BTreeMap<InstrumentId, u64>, ApiError> {
    let object = value.as_object().ok_or_else(ApiError::internal)?;
    let mut out = BTreeMap::new();
    for (symbol, item) in object {
        let instrument =
            InstrumentId::parse_flexible_krx(symbol).map_err(|_| ApiError::internal())?;
        let quantity = value_as_u64(item).ok_or_else(ApiError::internal)?;
        out.insert(instrument, quantity);
    }
    Ok(out)
}

fn parse_u32_map(value: &JsonValue) -> Result<BTreeMap<InstrumentId, u32>, ApiError> {
    let object = value.as_object().ok_or_else(ApiError::internal)?;
    let mut out = BTreeMap::new();
    for (symbol, item) in object {
        let instrument =
            InstrumentId::parse_flexible_krx(symbol).map_err(|_| ApiError::internal())?;
        let weight = value_as_u32(item).ok_or_else(ApiError::internal)?;
        out.insert(instrument, weight);
    }
    Ok(out)
}

fn parse_i64_map(value: &JsonValue) -> Result<BTreeMap<InstrumentId, i64>, ApiError> {
    let object = value.as_object().ok_or_else(ApiError::internal)?;
    let mut out = BTreeMap::new();
    for (symbol, item) in object {
        let instrument =
            InstrumentId::parse_flexible_krx(symbol).map_err(|_| ApiError::internal())?;
        let amount = value_as_i64(item).ok_or_else(ApiError::internal)?;
        out.insert(instrument, amount);
    }
    Ok(out)
}

fn parse_orders(value: &JsonValue) -> Result<Vec<PlannedOrder>, ApiError> {
    let items = value.as_array().ok_or_else(ApiError::internal)?;
    let mut orders = Vec::with_capacity(items.len());
    for item in items {
        let object = json_object(item)?;
        let instrument_id = InstrumentId::parse_flexible_krx(json_str(object, "instrument_id")?)
            .map_err(|_| ApiError::internal())?;
        let side = match json_str(object, "side")? {
            "SELL" | "sell" => OrderSide::Sell,
            "BUY" | "buy" => OrderSide::Buy,
            _ => return Err(ApiError::internal()),
        };
        let symbol = match object.get("symbol").and_then(JsonValue::as_str) {
            Some(value) => value.to_owned(),
            None => instrument_id.symbol().to_owned(),
        };
        orders.push(PlannedOrder {
            instrument_id,
            symbol,
            side,
            quantity: json_u64(object, "quantity")?,
            requested_quantity: json_u64(object, "requested_quantity")?,
            reference_close_krw: json_i64(object, "reference_close_krw")?,
            limit_price_krw: json_fp(object, "limit_price_krw")?,
            estimated_notional_krw: json_fp(object, "estimated_notional_krw")?,
            estimated_fee_krw: json_fp(object, "estimated_fee_krw")?,
            estimated_tax_krw: json_fp(object, "estimated_tax_krw")?,
            estimated_net_cash_krw: json_fp(object, "estimated_net_cash_krw")?,
        });
    }
    Ok(orders)
}

fn order_sheet_from_json(value: &JsonValue) -> Result<OrderSheet, ApiError> {
    let object = json_object(value)?;
    let tax_mode = match json_str(object, "tax_mode")? {
        "untaxed" => TaxMode::Untaxed,
        "kr_individual" => TaxMode::KrIndividual,
        _ => return Err(ApiError::internal()),
    };
    let target_cash_ppm = value_as_u32(
        object
            .get("target_cash_ppm")
            .ok_or_else(ApiError::internal)?,
    )
    .ok_or_else(ApiError::internal)?;
    Ok(OrderSheet {
        schema: json_str(object, "schema")?.to_owned(),
        tax_mode,
        buy_gate_rule: json_str(object, "buy_gate_rule")?.to_owned(),
        signal: parse_string_map(object.get("signal").unwrap_or(&JsonValue::Null)),
        assumptions: parse_string_map(object.get("assumptions").unwrap_or(&JsonValue::Null)),
        pretrade_nav_krw: json_fp(object, "pretrade_nav_krw")?,
        initial_cash_krw: json_fp(object, "initial_cash_krw")?,
        available_buy_cash_krw: json_fp(object, "available_buy_cash_krw")?,
        remaining_cash_krw: json_fp(object, "remaining_cash_krw")?,
        estimated_sell_notional_krw: json_fp(object, "estimated_sell_notional_krw")?,
        estimated_sell_fee_krw: json_fp(object, "estimated_sell_fee_krw")?,
        estimated_sell_tax_krw: json_fp(object, "estimated_sell_tax_krw")?,
        estimated_sell_net_proceeds_krw: json_fp(object, "estimated_sell_net_proceeds_krw")?,
        estimated_buy_notional_krw: json_fp(object, "estimated_buy_notional_krw")?,
        estimated_buy_fee_krw: json_fp(object, "estimated_buy_fee_krw")?,
        estimated_total_fee_krw: json_fp(object, "estimated_total_fee_krw")?,
        estimated_total_tax_krw: json_fp(object, "estimated_total_tax_krw")?,
        planned_buy_notional_plus_fee_krw: json_fp(object, "planned_buy_notional_plus_fee_krw")?,
        planned_buy_within_available_cash: object
            .get("planned_buy_within_available_cash")
            .and_then(JsonValue::as_bool)
            .ok_or_else(ApiError::internal)?,
        reference_closes_krw: parse_i64_map(
            object
                .get("reference_closes_krw")
                .ok_or_else(ApiError::internal)?,
        )?,
        target_weights_ppm: parse_u32_map(
            object
                .get("target_weights_ppm")
                .ok_or_else(ApiError::internal)?,
        )?,
        target_cash_ppm,
        current_shares: parse_u64_map(
            object
                .get("current_shares")
                .ok_or_else(ApiError::internal)?,
        )?,
        target_shares: parse_u64_map(object.get("target_shares").ok_or_else(ApiError::internal)?)?,
        projected_shares: parse_u64_map(
            object
                .get("projected_shares")
                .ok_or_else(ApiError::internal)?,
        )?,
        avg_cost_krw: parse_fixed_map(object.get("avg_cost_krw").ok_or_else(ApiError::internal)?)?,
        orders: parse_orders(object.get("orders").ok_or_else(ApiError::internal)?)?,
        lot_quantization_l1_drag: json_fp(object, "lot_quantization_l1_drag")?,
        lot_drag_warning: object
            .get("lot_drag_warning")
            .and_then(JsonValue::as_bool)
            .ok_or_else(ApiError::internal)?,
        warnings: object
            .get("warnings")
            .and_then(JsonValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    })
}

#[derive(Deserialize)]
struct JournalReconcileRequest {
    #[serde(default)]
    fills: JsonValue,
    #[serde(default)]
    session_opens: JsonValue,
}

fn reconcile_invalid() -> ApiError {
    ApiError::bad_request(
        "INVALID_RECONCILE_INPUT",
        "fills or session_opens are not in a supported format",
    )
}

fn parse_fills(value: &JsonValue) -> Result<Vec<ManualExecutionFill>, ApiError> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let items = value.as_array().ok_or_else(reconcile_invalid)?;
    let mut fills = Vec::with_capacity(items.len());
    for item in items {
        let object = item.as_object().ok_or_else(reconcile_invalid)?;
        let symbol = object
            .get("instrument_id")
            .or_else(|| object.get("symbol"))
            .and_then(JsonValue::as_str)
            .ok_or_else(reconcile_invalid)?;
        let instrument_id =
            InstrumentId::parse_flexible_krx(symbol).map_err(|_| reconcile_invalid())?;
        let side = match object
            .get("side")
            .and_then(JsonValue::as_str)
            .ok_or_else(reconcile_invalid)?
        {
            "SELL" | "sell" | "Sell" => OrderSide::Sell,
            "BUY" | "buy" | "Buy" => OrderSide::Buy,
            _ => return Err(reconcile_invalid()),
        };
        let filled_quantity = object
            .get("filled_quantity")
            .and_then(value_as_u64)
            .ok_or_else(reconcile_invalid)?;
        let avg_fill_price_krw = object
            .get("avg_fill_price_krw")
            .and_then(parse_fixed_value)
            .ok_or_else(reconcile_invalid)?;
        let actual_fee_krw = match object.get("actual_fee_krw") {
            Some(value) => parse_fixed_value(value).ok_or_else(reconcile_invalid)?,
            None => FixedPoint::ZERO,
        };
        let actual_tax_krw = match object.get("actual_tax_krw") {
            Some(value) => parse_fixed_value(value).ok_or_else(reconcile_invalid)?,
            None => FixedPoint::ZERO,
        };
        let session_open_krw = match object.get("session_open_krw") {
            Some(value) if !value.is_null() => {
                Some(parse_fixed_value(value).ok_or_else(reconcile_invalid)?)
            }
            _ => None,
        };
        fills.push(ManualExecutionFill {
            instrument_id,
            side,
            filled_quantity,
            avg_fill_price_krw,
            actual_fee_krw,
            actual_tax_krw,
            session_open_krw,
        });
    }
    Ok(fills)
}

fn parse_session_opens(value: &JsonValue) -> Result<BTreeMap<InstrumentId, i64>, ApiError> {
    if value.is_null() {
        return Ok(BTreeMap::new());
    }
    let object = value.as_object().ok_or_else(reconcile_invalid)?;
    let mut out = BTreeMap::new();
    for (symbol, item) in object {
        let instrument =
            InstrumentId::parse_flexible_krx(symbol).map_err(|_| reconcile_invalid())?;
        let open = value_as_i64(item).ok_or_else(reconcile_invalid)?;
        out.insert(instrument, open);
    }
    Ok(out)
}

fn opt_fp_to_json(value: Option<FixedPoint>) -> JsonValue {
    match value {
        Some(item) => JsonValue::String(item.to_string()),
        None => JsonValue::Null,
    }
}

fn reconciliation_to_json(recon: &LiveJournalReconciliation) -> JsonValue {
    let rows: Vec<JsonValue> = recon
        .fill_reconciliations
        .iter()
        .map(|row| {
            json!({
                "instrument_id": row.instrument_id.canonical(),
                "side": row.side.as_str(),
                "filled_quantity": row.filled_quantity,
                "planned_quantity": row.planned_quantity,
                "avg_fill_price_krw": row.avg_fill_price_krw.to_string(),
                "actual_fee_krw": row.actual_fee_krw.to_string(),
                "actual_tax_krw": row.actual_tax_krw.to_string(),
                "slippage_vs_close_krw": row.slippage_vs_close_krw.to_string(),
                "slippage_vs_close_bps": opt_fp_to_json(row.slippage_vs_close_bps),
                "session_open_krw": opt_fp_to_json(row.session_open_krw),
                "slippage_vs_open_krw": opt_fp_to_json(row.slippage_vs_open_krw),
                "slippage_vs_open_bps": opt_fp_to_json(row.slippage_vs_open_bps),
            })
        })
        .collect();
    json!({
        "schema": recon.schema,
        "account_type": recon.account_type,
        "sell_phase_incomplete": recon.sell_phase_incomplete,
        "unfilled_sell_count": recon.unfilled_sell_count,
        "unfilled_buy_count": recon.unfilled_buy_count,
        "unfilled_order_count": recon.unfilled_order_count,
        "buy_while_sell_incomplete_violation": recon.buy_while_sell_incomplete_violation,
        "assumed_isa_15bp_cost_krw": recon.assumed_isa_15bp_cost_krw.to_string(),
        "actual_fee_krw": recon.actual_fee_krw.to_string(),
        "fee_vs_isa_15bp_diff_krw": recon.fee_vs_isa_15bp_diff_krw.to_string(),
        "fee_vs_isa_15bp_diff_bps": recon.fee_vs_isa_15bp_diff_bps.to_string(),
        "expected_tax_krw": recon.expected_tax_krw.to_string(),
        "actual_tax_krw": recon.actual_tax_krw.to_string(),
        "tax_diff_krw": recon.tax_diff_krw.to_string(),
        "realized_slippage_vs_close_krw": recon.realized_slippage_vs_close_krw.to_string(),
        "realized_slippage_vs_close_bps": recon.realized_slippage_vs_close_bps.to_string(),
        "realized_slippage_vs_open_krw": opt_fp_to_json(recon.realized_slippage_vs_open_krw),
        "realized_slippage_vs_open_bps": opt_fp_to_json(recon.realized_slippage_vs_open_bps),
        "total_actual_drag_krw": recon.total_actual_drag_krw.to_string(),
        "total_vs_isa_15bp_diff_krw": recon.total_vs_isa_15bp_diff_krw.to_string(),
        "pretrade_nav_krw": recon.pretrade_nav_krw.to_string(),
        "ending_cash_krw": recon.ending_cash_krw.to_string(),
        "ending_nav_krw": recon.ending_nav_krw.to_string(),
        "market_pnl_krw": recon.market_pnl_krw.to_string(),
        "accounting_conservation_error_krw": recon.accounting_conservation_error_krw.to_string(),
        "post_fill_holdings": u64_map_to_json(&recon.post_fill_holdings),
        "lot_quantization_l1_drag": recon.lot_quantization_l1_drag.to_string(),
        "planned_lot_quantization_l1_drag": recon.planned_lot_quantization_l1_drag.to_string(),
        "lot_drag_vs_plan_diff": recon.lot_drag_vs_plan_diff.to_string(),
        "fill_reconciliations": rows,
        "warnings": recon.warnings,
    })
}

async fn journal_reconcile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(journal_id): Path<String>,
    body: Result<Json<JsonValue>, JsonRejection>,
) -> Result<Response, ApiError> {
    let ctx = require_session(&state, &headers).await?;
    require_csrf(&headers, &ctx)?;
    let journal_id = Uuid::parse_str(journal_id.trim())
        .map_err(|_| ApiError::bad_request("INVALID_JOURNAL_ID", "invalid journal_id"))?;
    let raw = parse_json_body(body)?;
    if reject_forbidden_credential_keys(&raw).is_err() {
        audit(
            &state,
            "JOURNAL",
            "RECONCILE",
            "DENIED",
            Some("FORBIDDEN_KEY"),
        )
        .await;
        return Err(ApiError::bad_request(
            "FORBIDDEN_CREDENTIAL_KEY",
            "request must not contain credential or account keys",
        ));
    }
    let req: JournalReconcileRequest =
        serde_json::from_value(raw).map_err(|_| ApiError::invalid_json())?;
    let entry = state
        .store
        .get_live_journal_entry(journal_id)
        .await
        .map_err(|_| ApiError::internal())?
        .ok_or_else(|| ApiError::not_found("JOURNAL_NOT_FOUND", "live journal entry not found"))?;
    let sheet = order_sheet_from_json(&entry.order_sheet_json)?;
    let fills = parse_fills(&req.fills)?;
    let session_opens = parse_session_opens(&req.session_opens)?;
    let reconciliation = reconcile_live_journal(&sheet, &fills, &session_opens).map_err(|_| {
        ApiError::bad_request(
            "RECONCILE_FAILED",
            "unable to reconcile live journal with the provided fills",
        )
    })?;
    let reconciliation_json = reconciliation_to_json(&reconciliation);
    let updated = state
        .store
        .save_live_journal_reconciliation(journal_id, &reconciliation_json)
        .await
        .map_err(|error| match error {
            DbError::NotFound => {
                ApiError::not_found("JOURNAL_NOT_FOUND", "live journal entry not found")
            }
            _ => ApiError::internal(),
        })?;
    audit(&state, "JOURNAL", "RECONCILE", "OK", None).await;
    Ok(Json(json!({
        "entry": updated,
        "reconciliation": reconciliation_json,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct LimitQuery {
    limit: Option<i64>,
}

async fn list_journal(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<LimitQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let _ctx = require_session(&state, &headers).await?;
    let query = parse_query(query)?;
    let limit = query.limit.unwrap_or(DEFAULT_JOURNAL_LIMIT).clamp(1, 500);
    let entries = state
        .store
        .list_live_journal_entries(limit)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(Json(json!({
        "entries": entries,
        "count": entries.len(),
    }))
    .into_response())
}

// ---------------------------------------------------------------------
// Ops status
// ---------------------------------------------------------------------

async fn ops_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let _ctx = require_session(&state, &headers).await?;
    let calendar_latest_date = state
        .store
        .latest_calendar_date()
        .await
        .map_err(|_| ApiError::internal())?;
    let etf11_latest_as_of = state
        .store
        .latest_etf11_as_of()
        .await
        .map_err(|_| ApiError::internal())?;
    let stock_snapshot = state
        .store
        .get_latest_stock_signal_snapshot()
        .await
        .map_err(|_| ApiError::internal())?;
    let stock_v2_latest_as_of = stock_snapshot.as_ref().map(|snapshot| snapshot.as_of);
    let collector_runs = state
        .store
        .list_recent_collector_runs(20)
        .await
        .map_err(|_| ApiError::internal())?;
    let backup_runs = state
        .store
        .list_recent_backup_runs(20)
        .await
        .map_err(|_| ApiError::internal())?;
    let audit_events = state
        .store
        .list_recent_audit_events(50)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(Json(json!({
        "calendar_latest_date": calendar_latest_date,
        "etf11_latest_as_of": etf11_latest_as_of,
        "stock_v2_latest_as_of": stock_v2_latest_as_of,
        "latest_stock_signal_snapshot": stock_snapshot,
        "collector_runs": collector_runs,
        "backup_runs": backup_runs,
        "audit_events": audit_events,
    }))
    .into_response())
}

// ---------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use crate::auth;
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::Request;
    use lagrange_core::domain::{KR_ETF_CORE_INSTRUMENTS, Secret, StockMembershipState};
    use lagrange_core::registry::{builtin_instrument_catalog, builtin_strategy_definitions};
    use tempfile::TempDir;
    use tower::ServiceExt;

    const TEST_PASSWORD: &str = "correct horse battery staple";
    const TEST_SECRET: &[u8] = b"12345678901234567890";

    struct MockState {
        auth_state: OwnerAuthStateRow,
        sessions: Vec<OwnerSessionRow>,
        audit_events: Vec<AuditEventRow>,
        publications: Vec<Etf11PublicationRow>,
        universe: Vec<StockUniverseRow>,
        signal_snapshot: Option<StockSignalSnapshotRow>,
        journals: Vec<LiveJournalEntryRow>,
        vts_control: VtsControlRow,
        vts_snapshot: Option<VtsAccountSnapshotRow>,
        vts_intents: Vec<VtsOrderIntentRow>,
        vts_legs: Vec<VtsOrderLegPublicRow>,
        instrument_catalog: Vec<InstrumentCatalogRow>,
        strategy_registry: Vec<StrategyRegistryRow>,
        collector_runs: Vec<CollectorRunRow>,
        backup_runs: Vec<BackupRunRow>,
        calendar_date: Option<NaiveDate>,
        available_dates: Vec<NaiveDate>,
    }

    struct MockStore {
        state: Mutex<MockState>,
    }

    impl MockStore {
        fn new(kill_switch: bool) -> Self {
            let now = Utc::now();
            let instrument_catalog = builtin_instrument_catalog()
                .into_iter()
                .map(|spec| InstrumentCatalogRow {
                    instrument_id: spec.instrument_id.canonical(),
                    display_name: spec.display_name,
                    asset_class: spec.asset_class.as_str().to_owned(),
                    tax_class: spec.tax_class.as_str().to_owned(),
                    return_basis: spec.return_basis.as_str().to_owned(),
                    data_source: spec.data_source.as_str().to_owned(),
                    is_active: spec.is_active,
                    created_at: now,
                    updated_at: now,
                })
                .collect();
            let strategy_registry = builtin_strategy_definitions()
                .into_iter()
                .map(|definition| {
                    let allowed_universe: Vec<String> = definition
                        .allowed_universe
                        .iter()
                        .map(InstrumentId::canonical)
                        .collect();
                    let allowed_universe_sha256 = definition.allowed_universe_sha256().to_string();
                    StrategyRegistryRow {
                        strategy_id: definition.strategy_id,
                        engine_kind: definition.engine_kind.as_str().to_owned(),
                        strategy_family: definition.strategy_family.as_str().to_owned(),
                        strategy_version: definition.strategy_version,
                        display_name_ko: definition.display_name_ko,
                        display_name_en: definition.display_name_en,
                        status: definition.status.as_str().to_owned(),
                        rebalance_cadence: definition.rebalance_cadence.as_str().to_owned(),
                        allowed_universe_json: json!(allowed_universe),
                        allowed_universe_sha256,
                        max_active_positions: i32::from(definition.max_active_positions),
                        max_single_weight_ppm: i32::try_from(definition.max_single_weight_ppm)
                            .expect("max_single_weight_ppm fits in i32"),
                        min_recommended_nav_krw: definition.min_recommended_nav_krw,
                        return_basis: definition.return_basis.as_str().to_owned(),
                        params_json: json!({}),
                        created_at: now,
                        updated_at: now,
                    }
                })
                .collect();
            Self {
                state: Mutex::new(MockState {
                    auth_state: OwnerAuthStateRow {
                        failed_attempts: 0,
                        locked_until: None,
                        last_accepted_totp_step: 0,
                    },
                    sessions: Vec::new(),
                    audit_events: Vec::new(),
                    publications: Vec::new(),
                    universe: Vec::new(),
                    signal_snapshot: None,
                    journals: Vec::new(),
                    vts_control: VtsControlRow {
                        id: 1,
                        kill_switch,
                        account_fingerprint: None,
                        price_mode: "prior_close".to_owned(),
                        limit_buffer_bps: 0,
                        min_dispersed_nav_krw: 5_000_000,
                        max_concentrated_positions: 3,
                        max_account_nav_krw: None,
                        max_single_order_krw: None,
                        max_daily_turnover_bps: None,
                        max_daily_orders: None,
                        max_reference_gap_bps: None,
                        active_strategy_id: "relative_momentum".to_owned(),
                        allowed_symbols_json: json!(KR_ETF_CORE_INSTRUMENTS),
                        execution_mode: "MANUAL_OTP".to_owned(),
                        last_auto_propose_date: None,
                        last_auto_propose_outcome: None,
                        last_auto_propose_at: None,
                        last_auto_propose_notified_at: None,
                        updated_at: now,
                    },
                    vts_snapshot: None,
                    vts_intents: Vec::new(),
                    vts_legs: Vec::new(),
                    instrument_catalog,
                    strategy_registry,
                    collector_runs: Vec::new(),
                    backup_runs: Vec::new(),
                    calendar_date: None,
                    available_dates: Vec::new(),
                }),
            }
        }

        fn audit_actions(&self) -> Vec<(String, String, String)> {
            self.state
                .lock()
                .unwrap()
                .audit_events
                .iter()
                .map(|event| {
                    (
                        event.category.clone(),
                        event.action.clone(),
                        event.outcome.clone(),
                    )
                })
                .collect()
        }

        fn journals(&self) -> Vec<LiveJournalEntryRow> {
            self.state.lock().unwrap().journals.clone()
        }

        fn add_publication(&self, publication: Etf11PublicationRow) {
            self.state.lock().unwrap().publications.push(publication);
        }

        fn add_strategy(&self, strategy: StrategyRegistryRow) {
            let mut state = self.state.lock().unwrap();
            if let Some(existing) = state
                .strategy_registry
                .iter_mut()
                .find(|row| row.strategy_id == strategy.strategy_id)
            {
                *existing = strategy;
            } else {
                state.strategy_registry.push(strategy);
            }
        }

        fn set_vts_snapshot(&self, snapshot: VtsAccountSnapshotRow) {
            self.state.lock().unwrap().vts_snapshot = Some(snapshot);
        }

        fn control_kill_switch(&self) -> bool {
            self.state.lock().unwrap().vts_control.kill_switch
        }
    }

    fn parse_state_name(raw: &str) -> StockMembershipState {
        match raw {
            "REQUESTED" => StockMembershipState::Requested,
            "VALIDATING" => StockMembershipState::Validating,
            "BACKFILLING" => StockMembershipState::Backfilling,
            "MATERIALIZING" => StockMembershipState::Materializing,
            "READY" => StockMembershipState::Ready,
            "INSUFFICIENT_HISTORY" => StockMembershipState::InsufficientHistory,
            "FAILED" => StockMembershipState::Failed,
            "DISABLED" => StockMembershipState::Disabled,
            _ => StockMembershipState::Failed,
        }
    }

    #[async_trait]
    impl ApiStore for MockStore {
        async fn get_auth_state(&self) -> Result<OwnerAuthStateRow, DbError> {
            Ok(self.state.lock().unwrap().auth_state.clone())
        }

        async fn record_auth_failure(
            &self,
            max_attempts: i32,
            lock_duration_secs: i64,
        ) -> Result<OwnerAuthStateRow, DbError> {
            let mut state = self.state.lock().unwrap();
            state.auth_state.failed_attempts += 1;
            if state.auth_state.failed_attempts >= max_attempts {
                state.auth_state.locked_until =
                    Some(Utc::now() + Duration::seconds(lock_duration_secs));
            }
            Ok(state.auth_state.clone())
        }

        async fn accept_totp_step(&self, step: i64) -> Result<bool, DbError> {
            let mut state = self.state.lock().unwrap();
            let now = Utc::now();
            if state
                .auth_state
                .locked_until
                .is_some_and(|until| until > now)
            {
                return Ok(false);
            }
            if state.auth_state.last_accepted_totp_step < step {
                state.auth_state.last_accepted_totp_step = step;
                state.auth_state.failed_attempts = 0;
                state.auth_state.locked_until = None;
                Ok(true)
            } else {
                Ok(false)
            }
        }

        async fn create_session(
            &self,
            session_hash: &[u8],
            csrf_hash: &[u8],
            expires_at: DateTime<Utc>,
            totp_stepup_until: Option<DateTime<Utc>>,
            _client_ip_hash: Option<&[u8]>,
        ) -> Result<OwnerSessionRow, DbError> {
            let now = Utc::now();
            let row = OwnerSessionRow {
                session_hash: session_hash.to_vec(),
                csrf_hash: csrf_hash.to_vec(),
                created_at: now,
                last_seen_at: now,
                expires_at,
                totp_stepup_until,
                revoked_at: None,
            };
            self.state.lock().unwrap().sessions.push(row.clone());
            Ok(row)
        }

        async fn get_active_session(
            &self,
            session_hash: &[u8],
        ) -> Result<Option<OwnerSessionRow>, DbError> {
            let state = self.state.lock().unwrap();
            let now = Utc::now();
            let idle_cutoff = now - Duration::seconds(auth::SESSION_IDLE_TIMEOUT_SECS);
            Ok(state
                .sessions
                .iter()
                .find(|row| {
                    row.session_hash.as_slice() == session_hash
                        && row.revoked_at.is_none()
                        && row.expires_at > now
                        && row.last_seen_at > idle_cutoff
                })
                .cloned())
        }

        async fn touch_session(&self, session_hash: &[u8]) -> Result<bool, DbError> {
            let mut state = self.state.lock().unwrap();
            let now = Utc::now();
            let idle_cutoff = now - Duration::seconds(auth::SESSION_IDLE_TIMEOUT_SECS);
            if let Some(row) = state.sessions.iter_mut().find(|row| {
                row.session_hash.as_slice() == session_hash
                    && row.revoked_at.is_none()
                    && row.expires_at > now
                    && row.last_seen_at > idle_cutoff
            }) {
                row.last_seen_at = now;
                Ok(true)
            } else {
                Ok(false)
            }
        }

        async fn revoke_session(&self, session_hash: &[u8]) -> Result<bool, DbError> {
            let mut state = self.state.lock().unwrap();
            if let Some(row) = state
                .sessions
                .iter_mut()
                .find(|row| row.session_hash.as_slice() == session_hash && row.revoked_at.is_none())
            {
                row.revoked_at = Some(Utc::now());
                Ok(true)
            } else {
                Ok(false)
            }
        }

        async fn insert_audit_event(
            &self,
            category: &str,
            action: &str,
            outcome: &str,
            detail_code: Option<&str>,
        ) -> Result<AuditEventRow, DbError> {
            let mut state = self.state.lock().unwrap();
            let row = AuditEventRow {
                event_id: state.audit_events.len() as i64 + 1,
                category: category.to_owned(),
                action: action.to_owned(),
                outcome: outcome.to_owned(),
                detail_code: detail_code.map(str::to_owned),
                created_at: Utc::now(),
            };
            state.audit_events.push(row.clone());
            Ok(row)
        }

        async fn list_recent_audit_events(
            &self,
            limit: i64,
        ) -> Result<Vec<AuditEventRow>, DbError> {
            let state = self.state.lock().unwrap();
            let mut events = state.audit_events.clone();
            events.reverse();
            events.truncate(limit.max(0) as usize);
            Ok(events)
        }

        async fn latest_calendar_date(&self) -> Result<Option<NaiveDate>, DbError> {
            Ok(self.state.lock().unwrap().calendar_date)
        }

        async fn list_recent_collector_runs(
            &self,
            limit: i64,
        ) -> Result<Vec<CollectorRunRow>, DbError> {
            let state = self.state.lock().unwrap();
            let mut runs = state.collector_runs.clone();
            runs.truncate(limit.max(0) as usize);
            Ok(runs)
        }

        async fn list_recent_backup_runs(&self, limit: i64) -> Result<Vec<BackupRunRow>, DbError> {
            let state = self.state.lock().unwrap();
            let mut runs = state.backup_runs.clone();
            runs.truncate(limit.max(0) as usize);
            Ok(runs)
        }

        async fn get_etf11_publication(
            &self,
            strategy_id: &str,
            as_of: Option<NaiveDate>,
        ) -> Result<Option<Etf11PublicationRow>, DbError> {
            let state = self.state.lock().unwrap();
            let found = match as_of {
                Some(date) => state
                    .publications
                    .iter()
                    .filter(|row| row.strategy_id.as_str() == strategy_id && row.as_of == date)
                    .max_by_key(|row| (row.is_current, row.published_at))
                    .cloned(),
                None => state
                    .publications
                    .iter()
                    .filter(|row| row.strategy_id.as_str() == strategy_id && row.is_current)
                    .max_by_key(|row| (row.as_of, row.published_at))
                    .cloned(),
            };
            Ok(found)
        }

        async fn get_etf11_publication_by_id(
            &self,
            publication_id: Uuid,
        ) -> Result<Option<Etf11PublicationRow>, DbError> {
            let state = self.state.lock().unwrap();
            Ok(state
                .publications
                .iter()
                .find(|row| row.publication_id == publication_id)
                .cloned())
        }

        async fn list_etf11_available_dates(
            &self,
            _strategy_id: &str,
            limit: i64,
        ) -> Result<Vec<NaiveDate>, DbError> {
            let state = self.state.lock().unwrap();
            let mut dates = state.available_dates.clone();
            dates.truncate(limit.max(0) as usize);
            Ok(dates)
        }

        async fn latest_etf11_as_of(&self) -> Result<Option<NaiveDate>, DbError> {
            let state = self.state.lock().unwrap();
            Ok(state.publications.iter().map(|row| row.as_of).max())
        }

        async fn list_instrument_catalog(&self) -> Result<Vec<InstrumentCatalogRow>, DbError> {
            Ok(self.state.lock().unwrap().instrument_catalog.clone())
        }

        async fn list_strategy_registry(&self) -> Result<Vec<StrategyRegistryRow>, DbError> {
            Ok(self.state.lock().unwrap().strategy_registry.clone())
        }

        async fn get_strategy_registry(
            &self,
            strategy_id: &str,
        ) -> Result<Option<StrategyRegistryRow>, DbError> {
            Ok(self
                .state
                .lock()
                .unwrap()
                .strategy_registry
                .iter()
                .find(|row| row.strategy_id == strategy_id)
                .cloned())
        }

        async fn list_stock_universe(&self) -> Result<Vec<StockUniverseRow>, DbError> {
            Ok(self.state.lock().unwrap().universe.clone())
        }

        async fn register_stock(
            &self,
            instrument_id: &str,
            display_name: &str,
            max_active: i64,
        ) -> Result<StockUniverseRow, DbError> {
            let mut state = self.state.lock().unwrap();
            let active = state
                .universe
                .iter()
                .filter(|row| row.state.as_str() != "DISABLED")
                .count() as i64;
            if active >= max_active {
                return Err(DbError::UniverseLimitReached { max_active });
            }
            if state
                .universe
                .iter()
                .any(|row| row.instrument_id.as_str() == instrument_id)
            {
                return Err(DbError::InvalidInput("duplicate instrument"));
            }
            let now = Utc::now();
            let row = StockUniverseRow {
                instrument_id: instrument_id.to_owned(),
                display_name: display_name.to_owned(),
                state: "REQUESTED".to_owned(),
                generation: 1,
                last_observed_date: None,
                observed_sessions: 0,
                isolated_from_signals: false,
                failure_code: None,
                retryable: true,
                raw_manifest_sha256: None,
                parquet_sha256: None,
                created_at: now,
                updated_at: now,
            };
            state.universe.push(row.clone());
            Ok(row)
        }

        async fn apply_stock_user_action(
            &self,
            instrument_id: &str,
            retry: bool,
        ) -> Result<StockUniverseRow, DbError> {
            let mut state = self.state.lock().unwrap();
            let row = state
                .universe
                .iter_mut()
                .find(|row| row.instrument_id.as_str() == instrument_id)
                .ok_or(DbError::NotFound)?;
            let current = parse_state_name(&row.state);
            let next = if retry {
                StockMembershipState::Requested
            } else {
                StockMembershipState::Disabled
            };
            if !current.can_transition_to(next) {
                return Err(DbError::IllegalStockTransition {
                    from: current,
                    to: next,
                });
            }
            row.state = next.as_str().to_owned();
            if retry {
                row.failure_code = None;
                row.isolated_from_signals = false;
                row.retryable = true;
            } else {
                row.retryable = false;
            }
            row.updated_at = Utc::now();
            Ok(row.clone())
        }

        async fn get_latest_stock_signal_snapshot(
            &self,
        ) -> Result<Option<StockSignalSnapshotRow>, DbError> {
            Ok(self.state.lock().unwrap().signal_snapshot.clone())
        }

        async fn insert_live_journal_plan(
            &self,
            publication_id: Option<Uuid>,
            account_type: &str,
            execution_date: NaiveDate,
            order_sheet_json: &JsonValue,
        ) -> Result<LiveJournalEntryRow, DbError> {
            let now = Utc::now();
            let row = LiveJournalEntryRow {
                journal_id: Uuid::new_v4(),
                publication_id,
                account_type: account_type.to_owned(),
                execution_date,
                status: "PLANNED".to_owned(),
                order_sheet_json: order_sheet_json.clone(),
                reconciliation_json: None,
                created_at: now,
                reconciled_at: None,
            };
            self.state.lock().unwrap().journals.push(row.clone());
            Ok(row)
        }

        async fn save_live_journal_reconciliation(
            &self,
            journal_id: Uuid,
            reconciliation_json: &JsonValue,
        ) -> Result<LiveJournalEntryRow, DbError> {
            let mut state = self.state.lock().unwrap();
            let row = state
                .journals
                .iter_mut()
                .find(|row| row.journal_id == journal_id)
                .ok_or(DbError::NotFound)?;
            row.status = "RECONCILED".to_owned();
            row.reconciliation_json = Some(reconciliation_json.clone());
            row.reconciled_at = Some(Utc::now());
            Ok(row.clone())
        }

        async fn get_live_journal_entry(
            &self,
            journal_id: Uuid,
        ) -> Result<Option<LiveJournalEntryRow>, DbError> {
            let state = self.state.lock().unwrap();
            Ok(state
                .journals
                .iter()
                .find(|row| row.journal_id == journal_id)
                .cloned())
        }

        async fn list_live_journal_entries(
            &self,
            limit: i64,
        ) -> Result<Vec<LiveJournalEntryRow>, DbError> {
            let state = self.state.lock().unwrap();
            let mut rows = state.journals.clone();
            rows.truncate(limit.max(0) as usize);
            Ok(rows)
        }

        async fn get_vts_control(&self) -> Result<VtsControlRow, DbError> {
            Ok(self.state.lock().unwrap().vts_control.clone())
        }

        async fn update_vts_control_atomic(
            &self,
            update: &VtsControlUpdate,
            require_no_active_intent: bool,
        ) -> Result<VtsControlRow, DbError> {
            let mut state = self.state.lock().unwrap();
            if require_no_active_intent
                && state.vts_intents.iter().any(|intent| {
                    matches!(
                        intent.status.as_str(),
                        "CLAIMED" | "SELLING" | "BUYING" | "UNKNOWN_LOCKED"
                    )
                })
            {
                return Err(DbError::ActiveVtsIntentExists);
            }
            let row = &mut state.vts_control;
            row.kill_switch = update.kill_switch;
            row.price_mode = update.price_mode.clone();
            row.limit_buffer_bps = update.limit_buffer_bps;
            row.min_dispersed_nav_krw = update.min_dispersed_nav_krw;
            row.max_concentrated_positions = update.max_concentrated_positions;
            row.max_account_nav_krw = update.max_account_nav_krw;
            row.max_single_order_krw = update.max_single_order_krw;
            row.max_daily_turnover_bps = update.max_daily_turnover_bps;
            row.max_daily_orders = update.max_daily_orders;
            row.max_reference_gap_bps = update.max_reference_gap_bps;
            row.active_strategy_id = update.active_strategy_id.clone();
            row.allowed_symbols_json = update.allowed_symbols_json.clone();
            row.execution_mode = update.execution_mode.clone();
            row.updated_at = Utc::now();
            Ok(row.clone())
        }

        async fn get_latest_vts_account_snapshot(
            &self,
        ) -> Result<Option<VtsAccountSnapshotRow>, DbError> {
            Ok(self.state.lock().unwrap().vts_snapshot.clone())
        }

        async fn insert_vts_order_intent(
            &self,
            intent: &NewVtsOrderIntent,
        ) -> Result<VtsOrderIntentRow, DbError> {
            let row = VtsOrderIntentRow {
                intent_id: intent.intent_id,
                publication_id: intent.publication_id,
                strategy_id: intent.strategy_id.clone(),
                signal_source: intent.signal_source.clone(),
                approval_mode: intent.approval_mode.clone(),
                allowed_universe_sha256: intent.allowed_universe_sha256.clone(),
                as_of: intent.as_of,
                execution_date: intent.execution_date,
                target_snapshot_sha256: intent.target_snapshot_sha256.clone(),
                targets_json: intent.targets_json.clone(),
                price_mode: intent.price_mode.clone(),
                limit_buffer_bps: intent.limit_buffer_bps,
                status: "APPROVED".to_owned(),
                cancel_requested: false,
                approved_at: intent.approved_at,
                claimed_at: None,
                completed_at: None,
                error_code: None,
            };
            self.state.lock().unwrap().vts_intents.push(row.clone());
            Ok(row)
        }

        async fn request_vts_intent_cancel(&self, intent_id: Uuid) -> Result<bool, DbError> {
            let mut state = self.state.lock().unwrap();
            if let Some(row) = state
                .vts_intents
                .iter_mut()
                .find(|row| row.intent_id == intent_id)
            {
                row.cancel_requested = true;
                Ok(true)
            } else {
                Ok(false)
            }
        }

        async fn list_vts_order_intents(
            &self,
            limit: i64,
        ) -> Result<Vec<VtsOrderIntentRow>, DbError> {
            let state = self.state.lock().unwrap();
            let mut rows = state.vts_intents.clone();
            rows.truncate(limit.max(0) as usize);
            Ok(rows)
        }

        async fn list_vts_order_legs_for_intent(
            &self,
            intent_id: Uuid,
        ) -> Result<Vec<VtsOrderLegPublicRow>, DbError> {
            let state = self.state.lock().unwrap();
            Ok(state
                .vts_legs
                .iter()
                .filter(|row| row.intent_id == intent_id)
                .cloned()
                .collect())
        }
    }

    fn test_auth_config() -> OwnerAuthConfig {
        OwnerAuthConfig {
            password_phc: Secret::new(auth::hash_owner_password(TEST_PASSWORD).unwrap()),
            totp_secret: Secret::new(TEST_SECRET.to_vec()),
            issuer: auth::DEFAULT_ISSUER.to_owned(),
        }
    }

    fn build_test_state(store: Arc<MockStore>) -> (AppState, TempDir) {
        let dir = TempDir::new().unwrap();
        let state = build_test_state_at(store, dir.path());
        (state, dir)
    }

    fn build_test_state_at(store: Arc<MockStore>, data_root: &std::path::Path) -> AppState {
        let data = ReadOnlyDataRoot::open(data_root).unwrap();
        let store_dyn: Arc<dyn ApiStore> = store;
        AppState {
            store: store_dyn,
            data,
            auth: Arc::new(test_auth_config()),
            vts_enabled: false,
            cookie_secure: false,
        }
    }

    fn fixture_price(symbol_index: usize, day_index: usize) -> i64 {
        let base = 5_000.0 + (symbol_index as f64) * 1_500.0;
        let wave = ((day_index as f64) / 90.0 + symbol_index as f64 * 0.7).sin();
        let drift = if symbol_index % 5 == 0 {
            -0.0001
        } else {
            0.00025
        } + 0.0001 * ((symbol_index as f64 * 0.37).cos());
        let raw = base * (1.0 + drift * day_index as f64 + 0.08 * wave);
        raw.max(1_000.0).round() as i64
    }

    fn write_synthetic_curated_bars(
        root: &std::path::Path,
        symbols: &[&str],
        start: NaiveDate,
        end: NaiveDate,
    ) {
        use lagrange_core::domain::{ContentHash, Currency, Price, UtcTimestamp};
        use lagrange_store::parquet::{CuratedBarRow, WritableDataRoot};

        let writer = WritableDataRoot::open(root).unwrap();
        let mut sessions = Vec::new();
        let mut date = start;
        while date <= end {
            if date.weekday().num_days_from_monday() < 5 {
                sessions.push(date);
            }
            date = date.succ_opt().expect("date successor");
        }
        let market_open_ts = UtcTimestamp::parse_rfc3339("2018-09-11T00:00:00Z").unwrap();
        let market_close_ts = UtcTimestamp::parse_rfc3339("2018-09-11T06:30:00Z").unwrap();
        let ingested_at = UtcTimestamp::parse_rfc3339("2018-09-11T07:00:00Z").unwrap();
        let raw_hash = ContentHash::from_bytes(b"synthetic-fixture");
        for (symbol_index, symbol) in symbols.iter().enumerate() {
            let instrument = InstrumentId::parse(symbol).unwrap();
            let mut by_year: BTreeMap<i32, Vec<CuratedBarRow>> = BTreeMap::new();
            for (day_index, trading_date) in sessions.iter().enumerate() {
                let close_krw = fixture_price(symbol_index, day_index);
                let open = Price::from_krw_int(close_krw).unwrap();
                let high = Price::from_krw_int(close_krw + 10).unwrap();
                let low = Price::from_krw_int((close_krw - 10).max(100)).unwrap();
                let row = CuratedBarRow {
                    instrument_id: instrument.clone(),
                    trading_date: TradingDate::from_naive(*trading_date),
                    market_open_ts,
                    market_close_ts,
                    open,
                    high,
                    low,
                    close: open,
                    volume: 1_000,
                    trading_value: Some(close_krw * 1_000),
                    currency: Currency::Krw,
                    source: "synthetic-fixture".to_owned(),
                    ingested_at,
                    batch_id: "synthetic-batch".to_owned(),
                    raw_hash: raw_hash.clone(),
                };
                by_year.entry(trading_date.year()).or_default().push(row);
            }
            for (year, rows) in by_year {
                writer
                    .write_bars_partition("kr", &instrument, year, 1, &rows)
                    .unwrap();
            }
        }
    }

    fn current_step() -> i64 {
        Utc::now().timestamp() / auth::TOTP_PERIOD_SECS
    }

    fn request(
        method: &str,
        uri: &str,
        cookie: Option<&str>,
        csrf: Option<&str>,
        body: Option<JsonValue>,
    ) -> Request<Body> {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(cookie) = cookie {
            builder = builder.header("cookie", cookie);
        }
        if let Some(csrf) = csrf {
            builder = builder.header("x-csrf-token", csrf);
        }
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        builder.body(body).unwrap()
    }

    async fn response_json(response: Response) -> JsonValue {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap_or(JsonValue::Null)
    }

    async fn login(router: &Router, step: i64) -> (String, String) {
        let code = auth::generate_totp_code(TEST_SECRET, step as u64);
        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/auth/login",
                None,
                None,
                Some(json!({"password": TEST_PASSWORD, "totp_code": code})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let set_cookie = response
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let token = auth::parse_session_cookie(&set_cookie).unwrap();
        let value = response_json(response).await;
        let csrf = value["csrf_token"].as_str().unwrap().to_owned();
        (format!("{}={token}", auth::SESSION_COOKIE_NAME), csrf)
    }

    fn reset_totp_step(store: &MockStore) {
        store
            .state
            .lock()
            .unwrap()
            .auth_state
            .last_accepted_totp_step = 0;
    }

    fn registry_row(
        strategy_id: &str,
        status: &str,
        allowed_universe: &[&str],
        max_single_weight_ppm: i32,
    ) -> StrategyRegistryRow {
        let now = Utc::now();
        let universe: Vec<String> = allowed_universe
            .iter()
            .map(|item| (*item).to_owned())
            .collect();
        StrategyRegistryRow {
            strategy_id: strategy_id.to_owned(),
            engine_kind: "RUST_BUILTIN".to_owned(),
            strategy_family: "GLOBAL_DAA_ETF".to_owned(),
            strategy_version: "1.0.0".to_owned(),
            display_name_ko: "테스트 전략".to_owned(),
            display_name_en: "Test Strategy".to_owned(),
            status: status.to_owned(),
            rebalance_cadence: "MONTHLY_LAST_BDAY".to_owned(),
            allowed_universe_json: json!(universe),
            allowed_universe_sha256: format!("sha256:{}", "a".repeat(64)),
            max_active_positions: 2,
            max_single_weight_ppm,
            min_recommended_nav_krw: 1_000_000,
            return_basis: "PRICE_RETURN_ONLY".to_owned(),
            params_json: json!({}),
            created_at: now,
            updated_at: now,
        }
    }

    fn seed_publication(store: &MockStore) -> Uuid {
        let publication_id = Uuid::new_v4();
        let as_of = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let targets: Vec<JsonValue> = KR_ETF_CORE_INSTRUMENTS
            .iter()
            .map(|symbol| {
                let weight = if *symbol == "069500.KRX" {
                    1_000_000
                } else {
                    0
                };
                json!({
                    "instrument_id": symbol,
                    "target_weight_ppm": weight,
                    "close_krw": 10_000,
                })
            })
            .collect();
        store.add_publication(Etf11PublicationRow {
            publication_id,
            as_of,
            strategy_id: "buy_and_hold".to_owned(),
            strategy_version: "1.0.0".to_owned(),
            cash_weight_ppm: 0,
            targets_json: JsonValue::Array(targets),
            portfolio_reasons_json: json!([]),
            data_manifest_sha256: format!("sha256:{}", "0".repeat(64)),
            target_snapshot_sha256: format!("sha256:{}", "1".repeat(64)),
            signal_source: "RULE_ENGINE".to_owned(),
            allowed_universe_sha256: Some(format!("sha256:{}", "2".repeat(64))),
            is_current: true,
            published_at: Utc::now(),
        });
        publication_id
    }

    #[tokio::test]
    async fn healthz_returns_ok() {
        let store = Arc::new(MockStore::new(false));
        let (state, _dir) = build_test_state(store);
        let router = build_router(state);
        let response = router
            .oneshot(request("GET", "/healthz", None, None, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&bytes[..], b"ok\n");
    }

    #[tokio::test]
    async fn login_session_csrf_and_logout_flow() {
        let store = Arc::new(MockStore::new(false));
        let (state, _dir) = build_test_state(store.clone());
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;
        assert_eq!(csrf.len(), 64);

        let response = router
            .clone()
            .oneshot(request("GET", "/api/v1/stocks", None, None, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = router
            .clone()
            .oneshot(request(
                "GET",
                "/api/v1/auth/session",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["authenticated"], true);
        assert_eq!(value["csrf_token"], csrf);
        assert_eq!(value["vts_enabled"], false);

        let response = router
            .clone()
            .oneshot(request("GET", "/api/v1/stocks", Some(&cookie), None, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = json!({"instrument_id": "005930", "display_name": "Samsung Electronics"});
        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/stocks",
                Some(&cookie),
                None,
                Some(body.clone()),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response_json(response).await["code"], "CSRF_INVALID");

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/stocks",
                Some(&cookie),
                Some("deadbeef"),
                Some(body.clone()),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/stocks",
                Some(&cookie),
                Some(&csrf),
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let value = response_json(response).await;
        assert_eq!(value["instrument_id"], "005930.KRX");
        assert_eq!(value["state"], "REQUESTED");

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/auth/logout",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/auth/logout",
                Some(&cookie),
                Some(&csrf),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let set_cookie = response
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(set_cookie.contains("Max-Age=0"));

        let response = router
            .clone()
            .oneshot(request(
                "GET",
                "/api/v1/auth/session",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let actions = store.audit_actions();
        assert!(
            actions
                .iter()
                .any(|(category, action, outcome)| category.as_str() == "AUTH"
                    && action.as_str() == "LOGIN_OK"
                    && outcome.as_str() == "OK")
        );
        assert!(actions.iter().any(
            |(category, action, _)| category.as_str() == "AUTH" && action.as_str() == "LOGOUT"
        ));
    }

    #[tokio::test]
    async fn login_rejects_bad_password_and_replayed_totp() {
        let store = Arc::new(MockStore::new(false));
        let (state, _dir) = build_test_state(store);
        let router = build_router(state);
        let step = current_step();
        let code = auth::generate_totp_code(TEST_SECRET, step as u64);

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/auth/login",
                None,
                None,
                Some(json!({"password": "wrong-password", "totp_code": code})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/auth/login",
                None,
                None,
                Some(json!({"password": TEST_PASSWORD, "totp_code": code})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/auth/login",
                None,
                None,
                Some(json!({"password": TEST_PASSWORD, "totp_code": code})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn vts_control_kill_switch_allows_emergency_stop_without_step_up() {
        let store = Arc::new(MockStore::new(false));
        let (state, _dir) = build_test_state(store.clone());
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;

        let response = router
            .clone()
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"kill_switch": true})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["kill_switch"], true);
        assert!(store.control_kill_switch());

        let response = router
            .clone()
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"kill_switch": false})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response_json(response).await["code"], "STEP_UP_REQUIRED");
        assert!(store.control_kill_switch());

        let response = router
            .clone()
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"max_daily_orders": 5})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response_json(response).await["code"], "STEP_UP_REQUIRED");

        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);
        let response = router
            .clone()
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"kill_switch": false, "totp_code": fresh})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["kill_switch"], false);
        assert!(!store.control_kill_switch());

        let response = router
            .clone()
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"max_daily_orders": 7, "totp_code": fresh})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response_json(response).await["code"], "STEP_UP_REQUIRED");
    }

    #[tokio::test]
    async fn journal_plan_rejects_forbidden_credential_keys() {
        let store = Arc::new(MockStore::new(false));
        let (state, _dir) = build_test_state(store.clone());
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;

        let payloads = [
            json!({
                "publication_id": Uuid::nil(),
                "account_type": "isa",
                "cash_krw": 1_000_000,
                "holdings": {},
                "cano": "50123456"
            }),
            json!({
                "publication_id": Uuid::nil(),
                "account_type": "isa",
                "cash_krw": 1_000_000,
                "holdings": {"kis_app_key": "abc"}
            }),
            json!({
                "publication_id": Uuid::nil(),
                "account_type": "isa",
                "cash_krw": 1_000_000,
                "holdings": {},
                "nested": {"app_secret": "x"}
            }),
        ];
        for payload in payloads {
            let response = router
                .clone()
                .oneshot(request(
                    "POST",
                    "/api/v1/journal/plan",
                    Some(&cookie),
                    Some(&csrf),
                    Some(payload),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let value = response_json(response).await;
            assert_eq!(value["code"], "FORBIDDEN_CREDENTIAL_KEY");
            assert!(!value.to_string().contains("50123456"));
        }
        assert!(store.journals().is_empty());
    }

    #[tokio::test]
    async fn journal_plan_and_reconcile_roundtrip() {
        let store = Arc::new(MockStore::new(false));
        let publication_id = seed_publication(&store);
        let (state, _dir) = build_test_state(store.clone());
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/journal/plan",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "publication_id": publication_id,
                    "account_type": "isa",
                    "cash_krw": 10_000_000,
                    "holdings": {},
                    "avg_cost_krw": {},
                    "cost_bps": 15,
                    "limit_buffer_bps": 200
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let value = response_json(response).await;
        let journal_id = value["journal_id"].as_str().unwrap().to_owned();
        assert_eq!(value["status"], "PLANNED");
        assert!(value["order_sheet"]["orders"].is_array());

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                &format!("/api/v1/journal/{journal_id}/reconcile"),
                Some(&cookie),
                Some(&csrf),
                Some(json!({"fills": []})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["entry"]["status"], "RECONCILED");
        assert_eq!(value["reconciliation"]["account_type"], "isa");

        let response = router
            .clone()
            .oneshot(request("GET", "/api/v1/journal", Some(&cookie), None, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["count"], 1);
    }

    #[tokio::test]
    async fn vts_preview_and_intent_require_fresh_step_up() {
        let store = Arc::new(MockStore::new(false));
        let publication_id = seed_publication(&store);
        store.state.lock().unwrap().vts_control.active_strategy_id = "buy_and_hold".to_owned();
        store.set_vts_snapshot(VtsAccountSnapshotRow {
            snapshot_id: Uuid::new_v4(),
            observed_at: Utc::now(),
            read_state: "current".to_owned(),
            net_asset_krw: 10_000_000,
            deposit_krw: 10_000_000,
            holdings_json: json!([]),
            error_code: None,
        });
        let (mut state, _dir) = build_test_state(store.clone());
        state.vts_enabled = true;
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;
        let execution_date = "2026-12-23";

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/vts/preview",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "publication_id": publication_id,
                    "execution_date": execution_date
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["allowed"], true);
        assert_eq!(value["zero_broker_calls"], true);
        assert_eq!(value["legs"].as_array().unwrap().len(), 1);

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/vts/intents",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "publication_id": publication_id,
                    "execution_date": execution_date
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response_json(response).await["code"], "STEP_UP_REQUIRED");

        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);
        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/vts/intents",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "publication_id": publication_id,
                    "execution_date": execution_date,
                    "totp_code": fresh
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let value = response_json(response).await;
        assert_eq!(value["status"], "APPROVED");
        let intent_id = value["intent_id"].as_str().unwrap().to_owned();

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                &format!("/api/v1/vts/intents/{intent_id}/cancel"),
                Some(&cookie),
                Some(&csrf),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["cancel_requested"], true);

        let actions = store.audit_actions();
        assert!(actions.iter().any(|(category, action, outcome)| {
            category.as_str() == "VTS"
                && action.as_str() == "INTENT_APPROVED"
                && outcome.as_str() == "OK"
        }));
    }

    #[tokio::test]
    async fn idle_session_expires_after_four_hours() {
        let store = Arc::new(MockStore::new(true));
        let (state, _dir) = build_test_state(store.clone());
        let router = build_router(state);
        let (cookie, _csrf) = login(&router, current_step()).await;

        {
            let mut inner = store.state.lock().unwrap();
            for session in &mut inner.sessions {
                session.last_seen_at = Utc::now() - Duration::hours(4) - Duration::seconds(1);
            }
        }

        let response = router
            .oneshot(request(
                "GET",
                "/api/v1/auth/session",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn step_up_failures_lock_out_owner() {
        let store = Arc::new(MockStore::new(true));
        let (state, _dir) = build_test_state(store.clone());
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;

        for attempt in 0..auth::MAX_LOGIN_FAILURES {
            let response = router
                .clone()
                .oneshot(request(
                    "PATCH",
                    "/api/v1/vts/control",
                    Some(&cookie),
                    Some(&csrf),
                    Some(json!({"kill_switch": false, "totp_code": "000000"})),
                ))
                .await
                .unwrap();
            if attempt + 1 < auth::MAX_LOGIN_FAILURES {
                assert_eq!(response.status(), StatusCode::FORBIDDEN);
            } else {
                assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
                assert_eq!(response_json(response).await["code"], "AUTH_LOCKED");
            }
        }

        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);
        let locked_response = router
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"kill_switch": false, "totp_code": fresh})),
            ))
            .await
            .unwrap();
        assert_eq!(locked_response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response_json(locked_response).await["code"], "AUTH_LOCKED");
    }

    #[tokio::test]
    async fn vts_intent_rejected_when_vts_disabled() {
        let store = Arc::new(MockStore::new(false));
        let publication_id = seed_publication(&store);
        let (state, _dir) = build_test_state(store);
        assert!(!state.vts_enabled);
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;
        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);

        let response = router
            .oneshot(request(
                "POST",
                "/api/v1/vts/intents",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "publication_id": publication_id,
                    "execution_date": "2026-12-23",
                    "totp_code": fresh
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(response_json(response).await["code"], "VTS_DISABLED");
    }

    #[tokio::test]
    async fn strategies_lists_registered_metadata() {
        let store = Arc::new(MockStore::new(false));
        let (state, _dir) = build_test_state(store);
        let router = build_router(state);
        let (cookie, _csrf) = login(&router, current_step()).await;

        let response = router
            .oneshot(request(
                "GET",
                "/api/v1/strategies",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        let strategies = value["strategies"].as_array().unwrap();
        assert_eq!(strategies.len(), 11);
        let baa = strategies
            .iter()
            .find(|item| item["strategy_id"] == "baa_g4_top3_kr")
            .unwrap();
        assert_eq!(baa["strategy_family"], "GLOBAL_DAA_ETF");
        assert_eq!(baa["status"], "SHADOW");
        let relative = strategies
            .iter()
            .find(|item| item["strategy_id"] == "relative_momentum")
            .unwrap();
        assert_eq!(relative["engine_kind"], "RUST_BUILTIN");
        assert_eq!(relative["strategy_family"], "ETF11_BASELINE");
        assert_eq!(relative["strategy_version"], "1.0.0");
        assert_eq!(relative["display_name_ko"], "상대 모멘텀");
        assert_eq!(relative["display_name_en"], "Relative Momentum");
        assert_eq!(relative["status"], "VTS_ELIGIBLE");
        assert_eq!(relative["rebalance_cadence"], "MONTHLY_LAST_BDAY");
        assert_eq!(relative["max_active_positions"], 3);
        assert_eq!(relative["max_single_weight_ppm"], 333_300);
        assert_eq!(relative["min_recommended_nav_krw"], 1_000_000);
        assert_eq!(relative["return_basis"], "PRICE_RETURN_ONLY");
        assert_eq!(relative["allowed_universe"].as_array().unwrap().len(), 11);
        assert!(
            relative["allowed_universe_sha256"]
                .as_str()
                .unwrap()
                .starts_with("sha256:")
        );
    }

    #[tokio::test]
    async fn vts_control_binding_fields_require_step_up() {
        let store = Arc::new(MockStore::new(false));
        let (state, _dir) = build_test_state(store.clone());
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;

        let payloads = [
            json!({"active_strategy_id": "relative_momentum"}),
            json!({"allowed_symbols": KR_ETF_CORE_INSTRUMENTS}),
            json!({"execution_mode": "SCHEDULED_AUTO"}),
        ];
        for payload in payloads {
            let response = router
                .clone()
                .oneshot(request(
                    "PATCH",
                    "/api/v1/vts/control",
                    Some(&cookie),
                    Some(&csrf),
                    Some(payload),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert_eq!(response_json(response).await["code"], "STEP_UP_REQUIRED");
        }

        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);
        let response = router
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"execution_mode": "SCHEDULED_AUTO", "totp_code": fresh})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["execution_mode"], "SCHEDULED_AUTO");
        assert_eq!(
            store.state.lock().unwrap().vts_control.execution_mode,
            "SCHEDULED_AUTO"
        );
    }

    #[tokio::test]
    async fn vts_control_rejects_non_bindable_strategies() {
        let store = Arc::new(MockStore::new(false));
        store.add_strategy(registry_row(
            "shadow_demo",
            "SHADOW",
            &["069500.KRX", "102110.KRX"],
            333_300,
        ));
        store.add_strategy(registry_row(
            "research_demo",
            "RESEARCH",
            &["069500.KRX", "102110.KRX"],
            333_300,
        ));
        let (state, _dir) = build_test_state(store.clone());
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;

        for strategy_id in ["shadow_demo", "research_demo"] {
            reset_totp_step(&store);
            let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);
            let response = router
                .clone()
                .oneshot(request(
                    "PATCH",
                    "/api/v1/vts/control",
                    Some(&cookie),
                    Some(&csrf),
                    Some(json!({"active_strategy_id": strategy_id, "totp_code": fresh})),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(
                response_json(response).await["code"],
                "STRATEGY_NOT_BINDABLE"
            );
        }
    }

    #[tokio::test]
    async fn vts_control_rejects_strategy_change_during_active_intent() {
        let store = Arc::new(MockStore::new(false));
        {
            let mut state = store.state.lock().unwrap();
            state.vts_intents.push(VtsOrderIntentRow {
                intent_id: Uuid::new_v4(),
                publication_id: Uuid::new_v4(),
                strategy_id: "relative_momentum".to_owned(),
                signal_source: "RULE_ENGINE".to_owned(),
                approval_mode: "MANUAL_OTP".to_owned(),
                allowed_universe_sha256: None,
                as_of: NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(),
                execution_date: NaiveDate::from_ymd_opt(2026, 12, 23).unwrap(),
                target_snapshot_sha256: format!("sha256:{}", "1".repeat(64)),
                targets_json: json!([]),
                price_mode: "prior_close".to_owned(),
                limit_buffer_bps: 0,
                status: "CLAIMED".to_owned(),
                cancel_requested: false,
                approved_at: Utc::now(),
                claimed_at: Some(Utc::now()),
                completed_at: None,
                error_code: None,
            });
        }
        let (state, _dir) = build_test_state(store);
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;
        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);

        let response = router
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"active_strategy_id": "dual_momentum", "totp_code": fresh})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            response_json(response).await["code"],
            "ACTIVE_INTENT_EXISTS"
        );
    }

    #[tokio::test]
    async fn vts_control_enforces_single_order_cap_consistency_for_two_stock_strategy() {
        let store = Arc::new(MockStore::new(false));
        store.add_strategy(registry_row(
            "vaa_g4_top2_kr",
            "VTS_ELIGIBLE",
            &["102110.KRX", "069500.KRX"],
            495_000,
        ));
        let (state, _dir) = build_test_state(store.clone());
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;

        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);
        let response = router
            .clone()
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "active_strategy_id": "vaa_g4_top2_kr",
                    "max_account_nav_krw": 1_500_000,
                    "max_single_order_krw": 500_000,
                    "totp_code": fresh
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response_json(response).await["code"],
            "SINGLE_ORDER_CAP_INCONSISTENT"
        );

        reset_totp_step(&store);
        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);
        let response = router
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "active_strategy_id": "vaa_g4_top2_kr",
                    "max_account_nav_krw": 1_500_000,
                    "max_single_order_krw": 750_000,
                    "totp_code": fresh
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["active_strategy_id"], "vaa_g4_top2_kr");
        assert_eq!(value["max_single_order_krw"], 750_000);
        assert_eq!(
            value["allowed_symbols_json"],
            json!(["069500.KRX", "102110.KRX"])
        );
    }

    #[tokio::test]
    async fn vts_control_strategy_switch_unions_catalogued_held_symbols() {
        let store = Arc::new(MockStore::new(false));
        store.add_strategy(registry_row(
            "narrow_demo",
            "VTS_ELIGIBLE",
            &["069500.KRX", "102110.KRX"],
            495_000,
        ));
        store.set_vts_snapshot(VtsAccountSnapshotRow {
            snapshot_id: Uuid::new_v4(),
            observed_at: Utc::now(),
            read_state: "current".to_owned(),
            net_asset_krw: 10_000_000,
            deposit_krw: 1_000_000,
            holdings_json: json!([
                {"symbol": "195930.KRX", "quantity": 5},
                {"symbol": "999999.KRX", "quantity": 3}
            ]),
            error_code: None,
        });
        let (state, _dir) = build_test_state(store.clone());
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;
        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);

        let response = router
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"active_strategy_id": "narrow_demo", "totp_code": fresh})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(
            value["allowed_symbols_json"],
            json!(["069500.KRX", "102110.KRX", "195930.KRX"])
        );
    }

    #[tokio::test]
    async fn vts_control_rejects_uncatalogued_allowed_symbol() {
        let store = Arc::new(MockStore::new(false));
        let (state, _dir) = build_test_state(store);
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;
        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);

        let response = router
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "allowed_symbols": ["069500.KRX", "999999.KRX"],
                    "totp_code": fresh
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response_json(response).await["code"], "INVALID_CONTROL");
    }

    #[tokio::test]
    async fn vts_preview_and_intent_support_custom_registered_strategy() {
        let store = Arc::new(MockStore::new(false));
        store.add_strategy(registry_row(
            "custom_global_demo",
            "VTS_ELIGIBLE",
            &["069500.KRX", "102110.KRX"],
            495_000,
        ));
        store.state.lock().unwrap().vts_control.active_strategy_id =
            "custom_global_demo".to_owned();
        let publication_id = Uuid::new_v4();
        let allowed_universe_sha256 = format!("sha256:{}", "c".repeat(64));
        store.add_publication(Etf11PublicationRow {
            publication_id,
            as_of: NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(),
            strategy_id: "custom_global_demo".to_owned(),
            strategy_version: "1.0.0".to_owned(),
            cash_weight_ppm: 10_000,
            targets_json: json!([
                {
                    "instrument_id": "069500.KRX",
                    "target_weight_ppm": 500_000,
                    "close_krw": 10_000
                },
                {
                    "instrument_id": "102110.KRX",
                    "target_weight_ppm": 490_000,
                    "close_krw": 10_000
                }
            ]),
            portfolio_reasons_json: json!([]),
            data_manifest_sha256: format!("sha256:{}", "d".repeat(64)),
            target_snapshot_sha256: format!("sha256:{}", "e".repeat(64)),
            signal_source: "EXTERNAL_SIGNAL".to_owned(),
            allowed_universe_sha256: Some(allowed_universe_sha256.clone()),
            is_current: true,
            published_at: Utc::now(),
        });
        store.set_vts_snapshot(VtsAccountSnapshotRow {
            snapshot_id: Uuid::new_v4(),
            observed_at: Utc::now(),
            read_state: "current".to_owned(),
            net_asset_krw: 10_000_000,
            deposit_krw: 10_000_000,
            holdings_json: json!([]),
            error_code: None,
        });
        let (mut state, _dir) = build_test_state(store.clone());
        state.vts_enabled = true;
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/vts/preview",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "publication_id": publication_id,
                    "execution_date": "2026-12-23"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let preview = response_json(response).await;
        assert_eq!(preview["allowed"], true);
        assert_eq!(preview["strategy_id"], "custom_global_demo");
        assert_eq!(preview["legs"].as_array().unwrap().len(), 2);

        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);
        let response = router
            .oneshot(request(
                "POST",
                "/api/v1/vts/intents",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "publication_id": publication_id,
                    "execution_date": "2026-12-23",
                    "totp_code": fresh
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let intent = response_json(response).await;
        assert_eq!(intent["strategy_id"], "custom_global_demo");
        assert_eq!(intent["approval_mode"], "MANUAL_OTP");
        assert_eq!(intent["signal_source"], "EXTERNAL_SIGNAL");
        assert_eq!(intent["allowed_universe_sha256"], allowed_universe_sha256);
    }

    #[tokio::test]
    async fn strategy_detail_returns_typed_dto_and_404_for_unknown() {
        let store = Arc::new(MockStore::new(false));
        let (state, _dir) = build_test_state(store);
        let router = build_router(state);
        let (cookie, _csrf) = login(&router, current_step()).await;

        let response = router
            .clone()
            .oneshot(request(
                "GET",
                "/api/v1/strategies/relative_momentum",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["strategy_id"], "relative_momentum");
        assert_eq!(value["status"], "VTS_ELIGIBLE");
        assert_eq!(value["max_active_positions"], 3);

        let response = router
            .oneshot(request(
                "GET",
                "/api/v1/strategies/does_not_exist",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(response_json(response).await["code"], "STRATEGY_NOT_FOUND");
    }

    #[tokio::test]
    async fn vts_preview_and_intent_reject_publication_strategy_mismatch() {
        let store = Arc::new(MockStore::new(false));
        let publication_id = seed_publication(&store);
        store.set_vts_snapshot(VtsAccountSnapshotRow {
            snapshot_id: Uuid::new_v4(),
            observed_at: Utc::now(),
            read_state: "current".to_owned(),
            net_asset_krw: 10_000_000,
            deposit_krw: 10_000_000,
            holdings_json: json!([]),
            error_code: None,
        });
        let (mut state, _dir) = build_test_state(store);
        state.vts_enabled = true;
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/vts/preview",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "publication_id": publication_id,
                    "execution_date": "2026-12-23"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["allowed"], false);
        assert_eq!(value["block_reason"], "strategy_mismatch");

        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);
        let response = router
            .oneshot(request(
                "POST",
                "/api/v1/vts/intents",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "publication_id": publication_id,
                    "execution_date": "2026-12-23",
                    "totp_code": fresh
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(response_json(response).await["code"], "STRATEGY_MISMATCH");
    }

    #[tokio::test]
    async fn vts_control_atomic_active_intent_failure_leaves_caps_unchanged() {
        let store = Arc::new(MockStore::new(false));
        {
            let mut state = store.state.lock().unwrap();
            state.vts_intents.push(VtsOrderIntentRow {
                intent_id: Uuid::new_v4(),
                publication_id: Uuid::new_v4(),
                strategy_id: "relative_momentum".to_owned(),
                signal_source: "RULE_ENGINE".to_owned(),
                approval_mode: "MANUAL_OTP".to_owned(),
                allowed_universe_sha256: None,
                as_of: NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(),
                execution_date: NaiveDate::from_ymd_opt(2026, 12, 23).unwrap(),
                target_snapshot_sha256: format!("sha256:{}", "1".repeat(64)),
                targets_json: json!([]),
                price_mode: "prior_close".to_owned(),
                limit_buffer_bps: 0,
                status: "CLAIMED".to_owned(),
                cancel_requested: false,
                approved_at: Utc::now(),
                claimed_at: Some(Utc::now()),
                completed_at: None,
                error_code: None,
            });
        }
        let (state, _dir) = build_test_state(store.clone());
        let router = build_router(state);
        let step = current_step();
        let (cookie, csrf) = login(&router, step).await;
        let fresh = auth::generate_totp_code(TEST_SECRET, (step + 1) as u64);

        let response = router
            .oneshot(request(
                "PATCH",
                "/api/v1/vts/control",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "active_strategy_id": "dual_momentum",
                    "max_daily_orders": 9,
                    "totp_code": fresh
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            response_json(response).await["code"],
            "ACTIVE_INTENT_EXISTS"
        );
        let control = store.state.lock().unwrap().vts_control.clone();
        assert_eq!(control.active_strategy_id, "relative_momentum");
        assert_eq!(control.max_daily_orders, None);
        assert!(
            !store
                .audit_actions()
                .iter()
                .any(|(_, action, outcome)| action == "CONTROL_UPDATE" && outcome == "OK")
        );
    }

    #[tokio::test]
    async fn journal_plan_supports_custom_non_etf11_publication() {
        let store = Arc::new(MockStore::new(false));
        let publication_id = Uuid::new_v4();
        store.add_publication(Etf11PublicationRow {
            publication_id,
            as_of: NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(),
            strategy_id: "custom_global_demo".to_owned(),
            strategy_version: "1.0.0".to_owned(),
            cash_weight_ppm: 0,
            targets_json: json!([{
                "instrument_id": "360750.KRX",
                "target_weight_ppm": 1_000_000,
                "close_krw": 10_000
            }]),
            portfolio_reasons_json: json!([]),
            data_manifest_sha256: format!("sha256:{}", "d".repeat(64)),
            target_snapshot_sha256: format!("sha256:{}", "e".repeat(64)),
            signal_source: "EXTERNAL_SIGNAL".to_owned(),
            allowed_universe_sha256: Some(format!("sha256:{}", "c".repeat(64))),
            is_current: true,
            published_at: Utc::now(),
        });
        let (state, _dir) = build_test_state(store.clone());
        let router = build_router(state);
        let (cookie, csrf) = login(&router, current_step()).await;

        let response = router
            .oneshot(request(
                "POST",
                "/api/v1/journal/plan",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "publication_id": publication_id,
                    "account_type": "isa",
                    "cash_krw": 1_000_000,
                    "holdings": {},
                    "avg_cost_krw": {},
                    "cost_bps": 15,
                    "limit_buffer_bps": 200
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let value = response_json(response).await;
        let orders = value["order_sheet"]["orders"].as_array().unwrap();
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0]["instrument_id"], "360750.KRX");
    }

    #[tokio::test]
    async fn etf11_simulations_supports_pack_a_rust_builtin_strategy() {
        let store = Arc::new(MockStore::new(false));
        let dir = TempDir::new().unwrap();
        write_synthetic_curated_bars(
            dir.path(),
            &["132030.KRX", "143850.KRX", "305080.KRX"],
            NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2025, 12, 31).unwrap(),
        );
        let state = build_test_state_at(store, dir.path());
        let router = build_router(state);
        let (cookie, csrf) = login(&router, current_step()).await;

        let response = router
            .oneshot(request(
                "POST",
                "/api/v1/etf11/simulations",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "strategy_id": "vol_target_global_kr",
                    "profile_id": "isa_15bp_buf200",
                    "initial_capital_krw": 10_000_000,
                    "monthly_inflow_krw": 0
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["strategy_id"], "vol_target_global_kr");
        assert_eq!(value["profile_id"], "isa_15bp_buf200");
        assert!(value["metrics"]["cagr"].is_number());
        assert!(!value["daily_nav"].as_array().unwrap().is_empty());
        assert!(value["rebalances"].is_array());
    }

    #[tokio::test]
    async fn etf11_simulations_rejects_external_and_unknown_strategies() {
        let store = Arc::new(MockStore::new(false));
        let mut external =
            registry_row("external_signal_demo", "SHADOW", &["069500.KRX"], 1_000_000);
        external.engine_kind = "EXTERNAL_SIGNAL".to_owned();
        store.add_strategy(external);
        let (state, _dir) = build_test_state(store);
        let router = build_router(state);
        let (cookie, csrf) = login(&router, current_step()).await;

        for (strategy_id, expected_code) in [
            ("external_signal_demo", "STRATEGY_NOT_SIMULATABLE"),
            ("unknown_strategy_demo", "INVALID_STRATEGY"),
        ] {
            let response = router
                .clone()
                .oneshot(request(
                    "POST",
                    "/api/v1/etf11/simulations",
                    Some(&cookie),
                    Some(&csrf),
                    Some(json!({
                        "strategy_id": strategy_id,
                        "profile_id": "isa_15bp_buf200"
                    })),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(response_json(response).await["code"], expected_code);
        }
    }

    #[tokio::test]
    async fn strategies_compare_requires_session_csrf_and_caps_strategies() {
        let store = Arc::new(MockStore::new(false));
        let (state, _dir) = build_test_state(store);
        let router = build_router(state);

        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/strategies/compare",
                None,
                None,
                Some(json!({"profile_id": "isa_15bp_buf200"})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let (cookie, csrf) = login(&router, current_step()).await;
        let response = router
            .clone()
            .oneshot(request(
                "POST",
                "/api/v1/strategies/compare",
                Some(&cookie),
                None,
                Some(json!({"profile_id": "isa_15bp_buf200"})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response_json(response).await["code"], "CSRF_INVALID");

        let too_many: Vec<String> = (0..13).map(|index| format!("strategy_{index}")).collect();
        let response = router
            .oneshot(request(
                "POST",
                "/api/v1/strategies/compare",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "strategy_ids": too_many,
                    "profile_id": "isa_15bp_buf200"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response_json(response).await["code"],
            "INVALID_COMPARE_REQUEST"
        );
    }

    #[tokio::test]
    async fn strategies_compare_skips_unknown_non_builtin_and_missing_data_and_overlays_db_status()
    {
        let store = Arc::new(MockStore::new(false));
        let mut promoted = store
            .state
            .lock()
            .unwrap()
            .strategy_registry
            .iter()
            .find(|row| row.strategy_id == "vol_target_global_kr")
            .cloned()
            .unwrap();
        promoted.status = "VTS_ELIGIBLE".to_owned();
        store.add_strategy(promoted);
        let mut external =
            registry_row("external_signal_demo", "SHADOW", &["132030.KRX"], 1_000_000);
        external.engine_kind = "EXTERNAL_SIGNAL".to_owned();
        store.add_strategy(external);

        let dir = TempDir::new().unwrap();
        write_synthetic_curated_bars(
            dir.path(),
            &["132030.KRX", "143850.KRX", "305080.KRX", "153130.KRX"],
            NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2025, 12, 31).unwrap(),
        );
        let state = build_test_state_at(store, dir.path());
        let router = build_router(state);
        let (cookie, csrf) = login(&router, current_step()).await;

        let response = router
            .oneshot(request(
                "POST",
                "/api/v1/strategies/compare",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "strategy_ids": [
                        "vol_target_global_kr",
                        "baa_g4_top3_kr",
                        "external_signal_demo",
                        "does_not_exist"
                    ],
                    "profile_id": "isa_15bp_buf200",
                    "include_walk_forward": false
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        let rows = value["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["strategy_id"], "vol_target_global_kr");
        assert_eq!(rows[0]["status"], "VTS_ELIGIBLE");
        assert!(rows[0]["walk_forward"].is_null());
        let skipped = value["skipped_strategies"].as_array().unwrap();
        assert!(
            skipped
                .iter()
                .any(|item| item["strategy_id"] == "baa_g4_top3_kr"
                    && item["reason"] == "MISSING_CURATED_BARS")
        );
        assert!(
            skipped
                .iter()
                .any(|item| item["strategy_id"] == "external_signal_demo"
                    && item["reason"] == "NOT_RUST_BUILTIN")
        );
        assert!(
            skipped
                .iter()
                .any(|item| item["strategy_id"] == "does_not_exist"
                    && item["reason"] == "UNKNOWN_STRATEGY")
        );
    }

    #[tokio::test]
    async fn strategies_compare_reports_missing_benchmark_data() {
        let store = Arc::new(MockStore::new(false));
        let (state, _dir) = build_test_state(store);
        let router = build_router(state);
        let (cookie, csrf) = login(&router, current_step()).await;

        let response = router
            .oneshot(request(
                "POST",
                "/api/v1/strategies/compare",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "strategy_ids": ["vol_target_global_kr"],
                    "profile_id": "isa_15bp_buf200"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response_json(response).await["code"],
            "BENCHMARK_DATA_NOT_FOUND"
        );
    }

    #[tokio::test]
    async fn strategies_compare_runs_full_pack_with_walk_forward_and_status_overlay() {
        let store = Arc::new(MockStore::new(false));
        let mut promoted = store
            .state
            .lock()
            .unwrap()
            .strategy_registry
            .iter()
            .find(|row| row.strategy_id == "vaa_g4_top2_kr")
            .cloned()
            .unwrap();
        promoted.status = "VTS_ELIGIBLE".to_owned();
        store.add_strategy(promoted);

        let dir = TempDir::new().unwrap();
        let mut symbols: Vec<&str> = KR_ETF_CORE_INSTRUMENTS.to_vec();
        symbols.extend(["195980.KRX", "261240.KRX", "305080.KRX", "304660.KRX"]);
        write_synthetic_curated_bars(
            dir.path(),
            &symbols,
            NaiveDate::from_ymd_opt(2018, 9, 12).unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 24).unwrap(),
        );
        let state = build_test_state_at(store, dir.path());
        let router = build_router(state);
        let (cookie, csrf) = login(&router, current_step()).await;

        let started = std::time::Instant::now();
        let response = router
            .oneshot(request(
                "POST",
                "/api/v1/strategies/compare",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "profile_id": "kr_individual_buf200",
                    "initial_capital_krw": 10_000_000,
                    "include_walk_forward": true
                })),
            ))
            .await
            .unwrap();
        let elapsed = started.elapsed();
        eprintln!(
            "lagrange-api 11-strategy 8-year compare handler elapsed: {:.3}s",
            elapsed.as_secs_f64()
        );
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "comparison handler took {elapsed:?}"
        );
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["benchmark_instrument"], "153130.KRX");
        assert_eq!(value["profile_id"], "kr_individual_buf200");
        assert_eq!(value["initial_capital_krw"], 10_000_000);
        assert_eq!(value["common_start_date"], "2018-09-12");
        assert_eq!(value["common_end_date"], "2026-12-24");
        assert!(value["skipped_strategies"].as_array().unwrap().is_empty());
        let rows = value["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 11);
        let vaa = rows
            .iter()
            .find(|row| row["strategy_id"] == "vaa_g4_top2_kr")
            .unwrap();
        assert_eq!(vaa["status"], "VTS_ELIGIBLE");
        assert_eq!(vaa["strategy_family"], "GLOBAL_DAA_ETF");
        let single = rows
            .iter()
            .find(|row| row["strategy_id"] == "vaa_g4_single_kr")
            .unwrap();
        assert_eq!(single["status"], "RESEARCH");
        let relative = rows
            .iter()
            .find(|row| row["strategy_id"] == "relative_momentum")
            .unwrap();
        assert_eq!(relative["strategy_family"], "ETF11_BASELINE");
        for row in rows {
            let walk_forward = &row["walk_forward"];
            assert!(walk_forward.is_object(), "walk_forward missing for {row}");
            let total_folds = walk_forward["total_folds"].as_u64().unwrap();
            let folds = walk_forward["folds"].as_array().unwrap();
            assert_eq!(total_folds as usize, folds.len());
            assert!(
                total_folds >= 4,
                "expected rolling folds, got {total_folds}"
            );
            assert!(
                walk_forward["positive_excess_sharpe_folds"]
                    .as_u64()
                    .unwrap()
                    <= total_folds
            );
            for fold in folds {
                assert!(fold["test_start_date"].is_string());
                assert!(fold["test_end_date"].is_string());
                assert!(fold["cagr"].is_number());
                assert!(fold["max_drawdown"].is_number());
                assert!(fold["turnover"].is_number());
                assert!(fold["total_tax_paid"].is_number());
                assert!(fold["mean_lot_quantization_l1_drag"].is_number());
            }
            let full = &row["full_period"];
            assert!(full["cagr"].is_number());
            assert!(full["sharpe"].is_number());
            assert!(full["excess_sharpe"].is_null() || full["excess_sharpe"].is_number());
            assert!(full["calmar"].is_null() || full["calmar"].is_number());
            let error = full["accounting_conservation_error"].as_f64().unwrap();
            assert!(error.abs() <= 1e-6, "accounting error {error}");
            assert!(row["seed_1m"]["lot_drag_warning"].is_boolean());
            assert!(row["seed_1m"]["cap_500k_compatible"].is_boolean());
            assert!(row["seed_1m"]["cap_750k_compatible"].is_boolean());
        }
    }
}
