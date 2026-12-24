//! Fail-closed scheduled `auto-propose --target vts` 7-gate scheduler.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, Utc};
use lagrange_core::domain::{InstrumentId, TradingDate, UtcTimestamp};
use lagrange_core::execution::{
    SafetyLimitsPolicy, SignalV2Input, VtsBalanceState, VtsHoldingState, VtsPriceMode,
    VtsSafetyLimits, plan_rebalance,
};
use lagrange_core::registry::{is_rebalance_due, parse_allowed_symbols_json, parse_targets_json};
use lagrange_store::db::{
    AuditEventRow, DbError, Etf11PublicationRow, NewVtsOrderIntent, PgAppRepo, StrategyRegistryRow,
    VtsAccountSnapshotRow, VtsControlRow, VtsOrderIntentRow,
};
use serde_json::Value;
use thiserror::Error;
use uuid::Uuid;

pub const DEFAULT_KILL_FILE: &str = "/run/vts-kill/executor.kill";
pub const SCHEDULED_AUTO: &str = "SCHEDULED_AUTO";

pub fn kst_today(now_utc: DateTime<Utc>) -> NaiveDate {
    let offset = FixedOffset::east_opt(9 * 3600).expect("valid KST offset");
    now_utc.with_timezone(&offset).date_naive()
}

pub fn default_kill_file() -> PathBuf {
    PathBuf::from(std::env::var("VTS_KILL_FILE").unwrap_or_else(|_| DEFAULT_KILL_FILE.to_owned()))
}
const SNAPSHOT_MAX_AGE_SECONDS: i64 = 7_200;
const SNAPSHOT_FUTURE_SKEW_SECONDS: i64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoProposeTarget {
    Vts,
}

impl AutoProposeTarget {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Vts => "VTS",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoProposeReport {
    pub date: NaiveDate,
    pub outcome: String,
    pub intent_id: Option<Uuid>,
}

#[derive(Debug, Error)]
pub enum AutoProposeError {
    #[error(transparent)]
    Db(#[from] DbError),
}

#[async_trait]
pub trait AutoProposeStore: Send + Sync {
    async fn get_vts_control(&self) -> Result<VtsControlRow, DbError>;

    async fn get_strategy_registry(
        &self,
        strategy_id: &str,
    ) -> Result<Option<StrategyRegistryRow>, DbError>;

    async fn is_open_trading_date(&self, date: NaiveDate) -> Result<Option<bool>, DbError>;

    async fn previous_open_trading_date(
        &self,
        before: NaiveDate,
    ) -> Result<Option<NaiveDate>, DbError>;

    async fn get_etf11_publication(
        &self,
        strategy_id: &str,
        as_of: Option<NaiveDate>,
    ) -> Result<Option<Etf11PublicationRow>, DbError>;

    async fn has_active_vts_intent(&self) -> Result<bool, DbError>;

    async fn has_non_cancelled_vts_intent_for_date(
        &self,
        execution_date: NaiveDate,
    ) -> Result<bool, DbError>;

    async fn get_latest_vts_account_snapshot(
        &self,
    ) -> Result<Option<VtsAccountSnapshotRow>, DbError>;

    async fn list_recent_strategy_publications(
        &self,
        strategy_id: &str,
        limit: i64,
    ) -> Result<Vec<Etf11PublicationRow>, DbError>;

    async fn insert_vts_order_intent(
        &self,
        intent: &NewVtsOrderIntent,
    ) -> Result<VtsOrderIntentRow, DbError>;

    async fn record_vts_auto_propose_outcome(
        &self,
        date: NaiveDate,
        outcome: &str,
        at: DateTime<Utc>,
    ) -> Result<VtsControlRow, DbError>;

    async fn insert_audit_event(
        &self,
        category: &str,
        action: &str,
        outcome: &str,
        detail_code: Option<&str>,
    ) -> Result<AuditEventRow, DbError>;
}

#[async_trait]
impl AutoProposeStore for PgAppRepo {
    async fn get_vts_control(&self) -> Result<VtsControlRow, DbError> {
        PgAppRepo::get_vts_control(self).await
    }

    async fn get_strategy_registry(
        &self,
        strategy_id: &str,
    ) -> Result<Option<StrategyRegistryRow>, DbError> {
        PgAppRepo::get_strategy_registry(self, strategy_id).await
    }

    async fn is_open_trading_date(&self, date: NaiveDate) -> Result<Option<bool>, DbError> {
        PgAppRepo::is_open_trading_date(self, date).await
    }

    async fn previous_open_trading_date(
        &self,
        before: NaiveDate,
    ) -> Result<Option<NaiveDate>, DbError> {
        PgAppRepo::previous_open_trading_date(self, before).await
    }

    async fn get_etf11_publication(
        &self,
        strategy_id: &str,
        as_of: Option<NaiveDate>,
    ) -> Result<Option<Etf11PublicationRow>, DbError> {
        PgAppRepo::get_etf11_publication(self, strategy_id, as_of).await
    }

    async fn has_active_vts_intent(&self) -> Result<bool, DbError> {
        PgAppRepo::has_active_vts_intent(self).await
    }

    async fn has_non_cancelled_vts_intent_for_date(
        &self,
        execution_date: NaiveDate,
    ) -> Result<bool, DbError> {
        PgAppRepo::has_non_cancelled_vts_intent_for_date(self, execution_date).await
    }

    async fn get_latest_vts_account_snapshot(
        &self,
    ) -> Result<Option<VtsAccountSnapshotRow>, DbError> {
        PgAppRepo::get_latest_vts_account_snapshot(self).await
    }

    async fn list_recent_strategy_publications(
        &self,
        strategy_id: &str,
        limit: i64,
    ) -> Result<Vec<Etf11PublicationRow>, DbError> {
        PgAppRepo::list_recent_strategy_publications(self, strategy_id, limit).await
    }

    async fn insert_vts_order_intent(
        &self,
        intent: &NewVtsOrderIntent,
    ) -> Result<VtsOrderIntentRow, DbError> {
        PgAppRepo::insert_vts_order_intent(self, intent).await
    }

    async fn record_vts_auto_propose_outcome(
        &self,
        date: NaiveDate,
        outcome: &str,
        at: DateTime<Utc>,
    ) -> Result<VtsControlRow, DbError> {
        PgAppRepo::record_vts_auto_propose_outcome(self, date, outcome, at).await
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
}

pub async fn run_auto_propose<S: AutoProposeStore>(
    store: &S,
    target: AutoProposeTarget,
    today: NaiveDate,
    kill_file: &Path,
    now_utc: DateTime<Utc>,
) -> Result<AutoProposeReport, AutoProposeError> {
    match target {
        AutoProposeTarget::Vts => run_vts_auto_propose(store, today, kill_file, now_utc).await,
    }
}

async fn run_vts_auto_propose<S: AutoProposeStore>(
    store: &S,
    today: NaiveDate,
    kill_file: &Path,
    now_utc: DateTime<Utc>,
) -> Result<AutoProposeReport, AutoProposeError> {
    let control = store.get_vts_control().await?;

    // Gate 1: kill switch or kill file.
    if control.kill_switch || kill_file.exists() {
        return record_outcome(store, today, now_utc, "BLOCKED_KILL_SWITCH", None).await;
    }

    // Gate 2: scheduled auto execution mode only.
    if control.execution_mode != SCHEDULED_AUTO {
        return record_outcome(store, today, now_utc, "SKIPPED_MANUAL_MODE", None).await;
    }

    // Gate 3: bound strategy must exist and be VTS bindable.
    let Some(strategy_row) = store
        .get_strategy_registry(&control.active_strategy_id)
        .await?
    else {
        return record_outcome(store, today, now_utc, "BLOCKED_STRATEGY_INELIGIBLE", None).await;
    };
    let Ok(definition) = strategy_row.to_definition() else {
        return record_outcome(store, today, now_utc, "BLOCKED_STRATEGY_INELIGIBLE", None).await;
    };
    if !definition.status.is_vts_bindable() {
        return record_outcome(store, today, now_utc, "BLOCKED_STRATEGY_INELIGIBLE", None).await;
    }

    // Gate 4: trading calendar checks.
    match store.is_open_trading_date(today).await? {
        Some(false) => {
            return record_outcome(store, today, now_utc, "SKIPPED_MARKET_CLOSED", None).await;
        }
        None => {
            return record_outcome(store, today, now_utc, "BLOCKED_CALENDAR_MISSING", None).await;
        }
        Some(true) => {}
    }
    let Some(prev_open) = store.previous_open_trading_date(today).await? else {
        return record_outcome(store, today, now_utc, "BLOCKED_CALENDAR_MISSING", None).await;
    };

    // Gate 5: current publication must match T-1.
    let Some(publication) = store
        .get_etf11_publication(&control.active_strategy_id, None)
        .await?
    else {
        return record_outcome(store, today, now_utc, "BLOCKED_STALE_PUBLICATION", None).await;
    };
    if publication.as_of != prev_open
        || publication.strategy_version != strategy_row.strategy_version
        || publication.allowed_universe_sha256.as_deref()
            != Some(strategy_row.allowed_universe_sha256.as_str())
    {
        return record_outcome(store, today, now_utc, "BLOCKED_STALE_PUBLICATION", None).await;
    }

    // Gate 6: no active intents and no non-cancelled intent or PROPOSED record
    // for today (idempotent).
    if store.has_active_vts_intent().await? {
        return record_outcome(store, today, now_utc, "BLOCKED_ACTIVE_INTENT", None).await;
    }
    if control.last_auto_propose_date == Some(today)
        && control.last_auto_propose_outcome.as_deref() == Some("PROPOSED")
    {
        return record_outcome(store, today, now_utc, "SKIPPED_ALREADY_PROPOSED", None).await;
    }
    if store.has_non_cancelled_vts_intent_for_date(today).await? {
        return record_outcome(store, today, now_utc, "SKIPPED_ALREADY_PROPOSED", None).await;
    }

    // Gate 7a: snapshot freshness.
    let Some(snapshot) = store.get_latest_vts_account_snapshot().await? else {
        return record_outcome(store, today, now_utc, "BLOCKED_STALE_SNAPSHOT", None).await;
    };
    if snapshot.read_state != "current" {
        return record_outcome(store, today, now_utc, "BLOCKED_STALE_SNAPSHOT", None).await;
    }
    let snapshot_age = now_utc.signed_duration_since(snapshot.observed_at);
    if snapshot_age > Duration::seconds(SNAPSHOT_MAX_AGE_SECONDS)
        || snapshot_age < Duration::seconds(-SNAPSHOT_FUTURE_SKEW_SECONDS)
    {
        return record_outcome(store, today, now_utc, "BLOCKED_STALE_SNAPSHOT", None).await;
    }

    // Gate 7b: independent whitelist must be non-empty and valid.
    let Ok(allowed_symbols) = parse_allowed_symbols_json(&control.allowed_symbols_json) else {
        return record_outcome(store, today, now_utc, "BLOCKED_INVALID_WHITELIST", None).await;
    };

    // Gate 7c: publication targets and snapshot holdings must parse.
    let Some(signal) = parse_publication_signal(&publication, today) else {
        return record_outcome(store, today, now_utc, "BLOCKED_INVALID_SIGNAL", None).await;
    };
    let Some(balance_state) = parse_balance_state(&snapshot) else {
        return record_outcome(store, today, now_utc, "BLOCKED_INVALID_SIGNAL", None).await;
    };

    // Gate 7d: rebalance cadence due check.
    let recent = store
        .list_recent_strategy_publications(&control.active_strategy_id, 2)
        .await?;
    let prev_target_snapshot_sha256 = recent
        .iter()
        .find(|row| row.publication_id != publication.publication_id)
        .map(|row| row.target_snapshot_sha256.as_str());
    let holdings_all_cash = balance_state
        .holdings
        .iter()
        .all(|holding| holding.quantity == 0);
    let has_nonzero_targets = signal.targets.iter().any(|target| target.weight_ppm > 0);
    if !is_rebalance_due(
        definition.rebalance_cadence,
        TradingDate::from_naive(publication.as_of),
        TradingDate::from_naive(today),
        prev_target_snapshot_sha256,
        &publication.target_snapshot_sha256,
        holdings_all_cash,
        has_nonzero_targets,
    ) {
        return record_outcome(store, today, now_utc, "SKIPPED_NOT_REBALANCE_DAY", None).await;
    }

    // Gate 7e: planner pre-check under the VTS policy.
    let Some((price_mode, limit_buffer_bps)) = parse_price_config(&control) else {
        return record_outcome(store, today, now_utc, "BLOCKED_INVALID_PRICE", None).await;
    };
    let Some(limits) = safety_limits_from_control(&control) else {
        return record_outcome(store, today, now_utc, "BLOCKED_INVALID_SIGNAL", None).await;
    };
    let plan = match plan_rebalance(
        &signal,
        &balance_state,
        &allowed_symbols,
        &limits,
        SafetyLimitsPolicy::Vts,
        price_mode,
        limit_buffer_bps,
        0,
    ) {
        Ok(plan) => plan,
        Err(reason) => {
            let outcome = format!("BLOCKED_{}", reason.as_str().to_ascii_uppercase());
            return record_outcome(store, today, now_utc, &outcome, None).await;
        }
    };
    if plan.is_no_trade() {
        return record_outcome(store, today, now_utc, "NO_TRADE_SKIPPED", None).await;
    }

    let intent_id = Uuid::new_v4();
    store
        .insert_vts_order_intent(&NewVtsOrderIntent {
            intent_id,
            publication_id: publication.publication_id,
            strategy_id: control.active_strategy_id.clone(),
            as_of: publication.as_of,
            execution_date: today,
            target_snapshot_sha256: publication.target_snapshot_sha256.clone(),
            targets_json: publication.targets_json.clone(),
            price_mode: control.price_mode.clone(),
            limit_buffer_bps: control.limit_buffer_bps,
            approved_at: now_utc,
            signal_source: publication.signal_source.clone(),
            approval_mode: SCHEDULED_AUTO.to_owned(),
            allowed_universe_sha256: publication.allowed_universe_sha256.clone(),
        })
        .await?;
    record_outcome(store, today, now_utc, "PROPOSED", Some(intent_id)).await
}

async fn record_outcome<S: AutoProposeStore>(
    store: &S,
    today: NaiveDate,
    now_utc: DateTime<Utc>,
    outcome: &str,
    intent_id: Option<Uuid>,
) -> Result<AutoProposeReport, AutoProposeError> {
    store
        .record_vts_auto_propose_outcome(today, outcome, now_utc)
        .await?;
    let audit_outcome = if outcome.starts_with("BLOCKED_") {
        "DENIED"
    } else {
        "OK"
    };
    store
        .insert_audit_event("VTS", "AUTO_PROPOSE", audit_outcome, Some(outcome))
        .await?;
    Ok(AutoProposeReport {
        date: today,
        outcome: outcome.to_owned(),
        intent_id,
    })
}

fn parse_publication_signal(
    publication: &Etf11PublicationRow,
    today: NaiveDate,
) -> Option<SignalV2Input> {
    let cash_ppm = u32::try_from(publication.cash_weight_ppm).ok()?;
    if cash_ppm > 1_000_000 {
        return None;
    }
    let targets = parse_targets_json(&publication.targets_json).ok()?;
    Some(SignalV2Input {
        strategy_config_id: publication.strategy_id.clone(),
        published_run_id: publication.publication_id.to_string(),
        strategy_id: publication.strategy_id.clone(),
        strategy_version: publication.strategy_version.clone(),
        target_snapshot_sha256: publication.target_snapshot_sha256.clone(),
        recommendation_as_of: TradingDate::from_naive(publication.as_of),
        execution_date: TradingDate::from_naive(today),
        observed_at: UtcTimestamp::from_datetime(publication.published_at),
        cash_ppm,
        targets,
    })
}

fn parse_balance_state(snapshot: &VtsAccountSnapshotRow) -> Option<VtsBalanceState> {
    let items = snapshot.holdings_json.as_array()?;
    let mut holdings = Vec::with_capacity(items.len());
    for item in items {
        let object = item.as_object()?;
        let symbol = object
            .get("symbol")
            .or_else(|| object.get("instrument_id"))
            .and_then(Value::as_str)?;
        let instrument_id = InstrumentId::parse_flexible_krx(symbol).ok()?;
        let quantity = object
            .get("quantity")
            .or_else(|| object.get("hldg_qty"))
            .and_then(value_as_u64)?;
        let orderable_quantity = object
            .get("orderable_quantity")
            .or_else(|| object.get("ord_psbl_qty"))
            .and_then(value_as_u64)?;
        let reference_price_krw = match object
            .get("reference_price_krw")
            .or_else(|| object.get("prpr"))
        {
            Some(value) if !value.is_null() => Some(value_as_i64(value)?),
            _ => None,
        };
        holdings.push(VtsHoldingState {
            instrument_id,
            quantity,
            orderable_quantity,
            reference_price_krw,
        });
    }
    Some(VtsBalanceState {
        nass_amt: snapshot.net_asset_krw,
        holdings,
    })
}

fn parse_price_config(control: &VtsControlRow) -> Option<(VtsPriceMode, u16)> {
    let mode = match control.price_mode.as_str() {
        "prior_close" => VtsPriceMode::PriorClose,
        "buffer_limit" => VtsPriceMode::BufferLimit,
        _ => return None,
    };
    let buffer = u16::try_from(control.limit_buffer_bps).ok()?;
    if buffer > 500 {
        return None;
    }
    Some((mode, buffer))
}

fn safety_limits_from_control(control: &VtsControlRow) -> Option<VtsSafetyLimits> {
    Some(VtsSafetyLimits {
        kill_switch: control.kill_switch,
        min_dispersed_nav_krw: control.min_dispersed_nav_krw,
        max_concentrated_positions: usize::try_from(control.max_concentrated_positions).ok()?,
        max_account_nav_krw: control.max_account_nav_krw,
        max_single_order_krw: control.max_single_order_krw,
        max_daily_turnover_bps: control
            .max_daily_turnover_bps
            .map(u32::try_from)
            .transpose()
            .ok()?,
        max_daily_orders: control
            .max_daily_orders
            .map(usize::try_from)
            .transpose()
            .ok()?,
        max_reference_gap_bps: control
            .max_reference_gap_bps
            .map(u32::try_from)
            .transpose()
            .ok()?,
    })
}

fn value_as_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn value_as_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use chrono::TimeZone;
    use serde_json::json;
    use tempfile::TempDir;

    #[derive(Clone)]
    struct MockState {
        control: VtsControlRow,
        strategy: Option<StrategyRegistryRow>,
        open_today: Option<bool>,
        prev_open: Option<NaiveDate>,
        publication: Option<Etf11PublicationRow>,
        recent_publications: Vec<Etf11PublicationRow>,
        active_intent: bool,
        non_cancelled_today: bool,
        snapshot: Option<VtsAccountSnapshotRow>,
        inserted_intents: Vec<VtsOrderIntentRow>,
        recorded_outcomes: Vec<(NaiveDate, String, DateTime<Utc>)>,
        audit_events: Vec<(String, String, String, Option<String>)>,
    }

    #[derive(Clone)]
    struct MockStore {
        state: Arc<Mutex<MockState>>,
    }

    impl MockStore {
        fn new(state: MockState) -> Self {
            Self {
                state: Arc::new(Mutex::new(state)),
            }
        }

        fn inserted(&self) -> Vec<VtsOrderIntentRow> {
            self.state.lock().expect("lock").inserted_intents.clone()
        }

        fn outcomes(&self) -> Vec<(NaiveDate, String, DateTime<Utc>)> {
            self.state.lock().expect("lock").recorded_outcomes.clone()
        }

        fn audit_events(&self) -> Vec<(String, String, String, Option<String>)> {
            self.state.lock().expect("lock").audit_events.clone()
        }
    }

    #[async_trait]
    impl AutoProposeStore for MockStore {
        async fn get_vts_control(&self) -> Result<VtsControlRow, DbError> {
            Ok(self.state.lock().expect("lock").control.clone())
        }

        async fn get_strategy_registry(
            &self,
            strategy_id: &str,
        ) -> Result<Option<StrategyRegistryRow>, DbError> {
            let state = self.state.lock().expect("lock");
            Ok(state
                .strategy
                .as_ref()
                .filter(|row| row.strategy_id == strategy_id)
                .cloned())
        }

        async fn is_open_trading_date(&self, _date: NaiveDate) -> Result<Option<bool>, DbError> {
            Ok(self.state.lock().expect("lock").open_today)
        }

        async fn previous_open_trading_date(
            &self,
            _before: NaiveDate,
        ) -> Result<Option<NaiveDate>, DbError> {
            Ok(self.state.lock().expect("lock").prev_open)
        }

        async fn get_etf11_publication(
            &self,
            strategy_id: &str,
            as_of: Option<NaiveDate>,
        ) -> Result<Option<Etf11PublicationRow>, DbError> {
            let state = self.state.lock().expect("lock");
            Ok(state
                .publication
                .as_ref()
                .filter(|row| row.strategy_id == strategy_id)
                .filter(|row| as_of.is_none_or(|date| row.as_of == date))
                .cloned())
        }

        async fn has_active_vts_intent(&self) -> Result<bool, DbError> {
            Ok(self.state.lock().expect("lock").active_intent)
        }

        async fn has_non_cancelled_vts_intent_for_date(
            &self,
            _execution_date: NaiveDate,
        ) -> Result<bool, DbError> {
            Ok(self.state.lock().expect("lock").non_cancelled_today)
        }

        async fn get_latest_vts_account_snapshot(
            &self,
        ) -> Result<Option<VtsAccountSnapshotRow>, DbError> {
            Ok(self.state.lock().expect("lock").snapshot.clone())
        }

        async fn list_recent_strategy_publications(
            &self,
            strategy_id: &str,
            limit: i64,
        ) -> Result<Vec<Etf11PublicationRow>, DbError> {
            let state = self.state.lock().expect("lock");
            Ok(state
                .recent_publications
                .iter()
                .filter(|row| row.strategy_id == strategy_id)
                .take(usize::try_from(limit).unwrap_or(0))
                .cloned()
                .collect())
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
            let mut state = self.state.lock().expect("lock");
            state.inserted_intents.push(row.clone());
            state.non_cancelled_today = true;
            Ok(row)
        }

        async fn record_vts_auto_propose_outcome(
            &self,
            date: NaiveDate,
            outcome: &str,
            at: DateTime<Utc>,
        ) -> Result<VtsControlRow, DbError> {
            let mut state = self.state.lock().expect("lock");
            state.recorded_outcomes.push((date, outcome.to_owned(), at));
            state.control.last_auto_propose_date = Some(date);
            state.control.last_auto_propose_outcome = Some(outcome.to_owned());
            state.control.last_auto_propose_at = Some(at);
            Ok(state.control.clone())
        }

        async fn insert_audit_event(
            &self,
            category: &str,
            action: &str,
            outcome: &str,
            detail_code: Option<&str>,
        ) -> Result<AuditEventRow, DbError> {
            let mut state = self.state.lock().expect("lock");
            state.audit_events.push((
                category.to_owned(),
                action.to_owned(),
                outcome.to_owned(),
                detail_code.map(str::to_owned),
            ));
            Ok(AuditEventRow {
                event_id: i64::try_from(state.audit_events.len()).unwrap_or(0),
                category: category.to_owned(),
                action: action.to_owned(),
                outcome: outcome.to_owned(),
                detail_code: detail_code.map(str::to_owned),
                created_at: Utc::now(),
            })
        }
    }

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("date")
    }

    fn now_utc() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0)
            .single()
            .expect("timestamp")
    }

    fn base_control() -> VtsControlRow {
        VtsControlRow {
            id: 1,
            kill_switch: false,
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
            allowed_symbols_json: json!(["069500.KRX"]),
            execution_mode: SCHEDULED_AUTO.to_owned(),
            last_auto_propose_date: None,
            last_auto_propose_outcome: None,
            last_auto_propose_at: None,
            last_auto_propose_notified_at: None,
            updated_at: now_utc(),
        }
    }

    fn strategy_row(status: &str, cadence: &str) -> StrategyRegistryRow {
        StrategyRegistryRow {
            strategy_id: "relative_momentum".to_owned(),
            engine_kind: "RUST_BUILTIN".to_owned(),
            strategy_family: "ETF11_BASELINE".to_owned(),
            strategy_version: "1.0.0".to_owned(),
            display_name_ko: "상대 모멘텀".to_owned(),
            display_name_en: "Relative Momentum".to_owned(),
            status: status.to_owned(),
            rebalance_cadence: cadence.to_owned(),
            allowed_universe_json: json!(["069500.KRX"]),
            allowed_universe_sha256: format!("sha256:{}", "a".repeat(64)),
            max_active_positions: 1,
            max_single_weight_ppm: 1_000_000,
            min_recommended_nav_krw: 1_000_000,
            return_basis: "PRICE_RETURN_ONLY".to_owned(),
            params_json: json!({}),
            created_at: now_utc(),
            updated_at: now_utc(),
        }
    }

    fn publication(as_of: NaiveDate) -> Etf11PublicationRow {
        Etf11PublicationRow {
            publication_id: Uuid::new_v4(),
            as_of,
            strategy_id: "relative_momentum".to_owned(),
            strategy_version: "1.0.0".to_owned(),
            cash_weight_ppm: 0,
            targets_json: json!([{
                "instrument_id": "069500.KRX",
                "target_weight_ppm": 1_000_000,
                "close_krw": 10_000
            }]),
            portfolio_reasons_json: json!([]),
            data_manifest_sha256: format!("sha256:{}", "b".repeat(64)),
            target_snapshot_sha256: format!("sha256:{}", "c".repeat(64)),
            signal_source: "RULE_ENGINE".to_owned(),
            allowed_universe_sha256: Some(format!("sha256:{}", "a".repeat(64))),
            is_current: true,
            published_at: now_utc(),
        }
    }

    fn snapshot(now: DateTime<Utc>) -> VtsAccountSnapshotRow {
        VtsAccountSnapshotRow {
            snapshot_id: Uuid::new_v4(),
            observed_at: now - Duration::seconds(60),
            read_state: "current".to_owned(),
            net_asset_krw: 10_000_000,
            deposit_krw: 1_000_000,
            holdings_json: json!([]),
            error_code: None,
        }
    }

    fn happy_state(now: DateTime<Utc>) -> MockState {
        let pub_row = publication(date(2025, 12, 31));
        MockState {
            control: base_control(),
            strategy: Some(strategy_row("VTS_ELIGIBLE", "MONTHLY_LAST_BDAY")),
            open_today: Some(true),
            prev_open: Some(date(2025, 12, 31)),
            publication: Some(pub_row.clone()),
            recent_publications: vec![pub_row],
            active_intent: false,
            non_cancelled_today: false,
            snapshot: Some(snapshot(now)),
            inserted_intents: Vec::new(),
            recorded_outcomes: Vec::new(),
            audit_events: Vec::new(),
        }
    }

    async fn run(store: &MockStore, today: NaiveDate, kill_file: &Path) -> AutoProposeReport {
        run_auto_propose(store, AutoProposeTarget::Vts, today, kill_file, now_utc())
            .await
            .expect("auto-propose")
    }

    fn assert_outcome(report: &AutoProposeReport, expected: &str) {
        assert_eq!(report.outcome, expected);
    }

    #[tokio::test]
    async fn happy_path_proposes_scheduled_auto_intent() {
        let temp = TempDir::new().expect("tempdir");
        let pub_row = publication(date(2025, 12, 31));
        let snapshot_id_hash = pub_row.allowed_universe_sha256.clone();
        let state = happy_state(now_utc());
        let store = MockStore::new(state);
        let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
        assert_outcome(&report, "PROPOSED");
        assert!(report.intent_id.is_some());

        let inserted = store.inserted();
        assert_eq!(inserted.len(), 1);
        let intent = &inserted[0];
        assert_eq!(intent.approval_mode, "SCHEDULED_AUTO");
        assert_eq!(intent.status, "APPROVED");
        assert_eq!(intent.strategy_id, "relative_momentum");
        assert_eq!(intent.signal_source, "RULE_ENGINE");
        assert_eq!(intent.allowed_universe_sha256, snapshot_id_hash);
        assert_eq!(intent.execution_date, date(2026, 1, 2));

        let outcomes = store.outcomes();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].1, "PROPOSED");
        let audit = store.audit_events();
        assert_eq!(audit.len(), 1);
        assert_eq!(
            audit[0],
            (
                "VTS".to_owned(),
                "AUTO_PROPOSE".to_owned(),
                "OK".to_owned(),
                Some("PROPOSED".to_owned())
            )
        );
    }

    #[tokio::test]
    async fn gate1_kill_switch_and_kill_file_block() {
        let temp = TempDir::new().expect("tempdir");
        let mut state = happy_state(now_utc());
        state.control.kill_switch = true;
        let store = MockStore::new(state);
        let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
        assert_outcome(&report, "BLOCKED_KILL_SWITCH");
        assert!(store.inserted().is_empty());
        assert_eq!(store.audit_events()[0].2, "DENIED");

        let state = happy_state(now_utc());
        let store = MockStore::new(state);
        let kill_file = temp.path().join("executor.kill");
        std::fs::write(&kill_file, b"stop").expect("kill file");
        let report = run(&store, date(2026, 1, 2), &kill_file).await;
        assert_outcome(&report, "BLOCKED_KILL_SWITCH");
        assert!(store.inserted().is_empty());
    }

    #[tokio::test]
    async fn gate2_manual_mode_is_skipped() {
        let temp = TempDir::new().expect("tempdir");
        let mut state = happy_state(now_utc());
        state.control.execution_mode = "MANUAL_OTP".to_owned();
        let store = MockStore::new(state);
        let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
        assert_outcome(&report, "SKIPPED_MANUAL_MODE");
        assert!(store.inserted().is_empty());
        assert_eq!(store.audit_events()[0].2, "OK");
    }

    #[tokio::test]
    async fn gate3_missing_or_ineligible_strategy_blocks() {
        let temp = TempDir::new().expect("tempdir");
        for state in [
            {
                let mut s = happy_state(now_utc());
                s.strategy = None;
                s
            },
            {
                let mut s = happy_state(now_utc());
                s.strategy = Some(strategy_row("SHADOW", "MONTHLY_LAST_BDAY"));
                s
            },
            {
                let mut s = happy_state(now_utc());
                s.strategy = Some(strategy_row("RESEARCH", "MONTHLY_LAST_BDAY"));
                s
            },
        ] {
            let store = MockStore::new(state);
            let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
            assert_outcome(&report, "BLOCKED_STRATEGY_INELIGIBLE");
            assert!(store.inserted().is_empty());
            assert_eq!(store.audit_events()[0].2, "DENIED");
        }
    }

    #[tokio::test]
    async fn gate4_market_closed_and_missing_calendar() {
        let temp = TempDir::new().expect("tempdir");
        let mut state = happy_state(now_utc());
        state.open_today = Some(false);
        let store = MockStore::new(state);
        let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
        assert_outcome(&report, "SKIPPED_MARKET_CLOSED");
        assert!(store.inserted().is_empty());

        for state in [
            {
                let mut s = happy_state(now_utc());
                s.open_today = None;
                s
            },
            {
                let mut s = happy_state(now_utc());
                s.prev_open = None;
                s
            },
        ] {
            let store = MockStore::new(state);
            let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
            assert_outcome(&report, "BLOCKED_CALENDAR_MISSING");
            assert!(store.inserted().is_empty());
        }
    }

    #[tokio::test]
    async fn gate5_stale_or_missing_publication_blocks() {
        let temp = TempDir::new().expect("tempdir");
        for state in [
            {
                let mut s = happy_state(now_utc());
                s.publication = None;
                s
            },
            {
                let mut s = happy_state(now_utc());
                s.publication = Some(publication(date(2025, 12, 30)));
                s
            },
        ] {
            let store = MockStore::new(state);
            let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
            assert_outcome(&report, "BLOCKED_STALE_PUBLICATION");
            assert!(store.inserted().is_empty());
            assert_eq!(store.audit_events()[0].2, "DENIED");
        }
    }

    #[tokio::test]
    async fn gate5_rejects_publication_version_and_universe_hash_mismatch() {
        let temp = TempDir::new().expect("tempdir");
        let mut wrong_version = happy_state(now_utc());
        wrong_version
            .publication
            .as_mut()
            .expect("publication")
            .strategy_version = "9.9.9".to_owned();
        let store = MockStore::new(wrong_version);
        let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
        assert_outcome(&report, "BLOCKED_STALE_PUBLICATION");
        assert!(store.inserted().is_empty());

        let mut wrong_hash = happy_state(now_utc());
        wrong_hash
            .publication
            .as_mut()
            .expect("publication")
            .allowed_universe_sha256 = Some(format!("sha256:{}", "f".repeat(64)));
        let store = MockStore::new(wrong_hash);
        let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
        assert_outcome(&report, "BLOCKED_STALE_PUBLICATION");
        assert!(store.inserted().is_empty());
    }

    #[tokio::test]
    async fn gate6_active_intent_blocks_and_second_run_is_idempotent() {
        let temp = TempDir::new().expect("tempdir");
        let mut state = happy_state(now_utc());
        state.active_intent = true;
        let store = MockStore::new(state);
        let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
        assert_outcome(&report, "BLOCKED_ACTIVE_INTENT");
        assert!(store.inserted().is_empty());

        let store = MockStore::new(happy_state(now_utc()));
        let kill_file = temp.path().join("missing.kill");
        let first = run(&store, date(2026, 1, 2), &kill_file).await;
        assert_outcome(&first, "PROPOSED");
        let second = run(&store, date(2026, 1, 2), &kill_file).await;
        assert_outcome(&second, "SKIPPED_ALREADY_PROPOSED");
        assert_eq!(store.inserted().len(), 1);
        assert_eq!(store.outcomes().len(), 2);
        assert_eq!(store.audit_events()[1].2, "OK");
    }

    #[tokio::test]
    async fn gate6_same_day_proposed_record_is_idempotent_without_intent_lookup() {
        let temp = TempDir::new().expect("tempdir");
        let mut state = happy_state(now_utc());
        state.control.last_auto_propose_date = Some(date(2026, 1, 2));
        state.control.last_auto_propose_outcome = Some("PROPOSED".to_owned());
        let store = MockStore::new(state);
        let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
        assert_outcome(&report, "SKIPPED_ALREADY_PROPOSED");
        assert!(store.inserted().is_empty());
    }

    #[tokio::test]
    async fn gate7_stale_snapshot_blocks() {
        let temp = TempDir::new().expect("tempdir");
        for state in [
            {
                let mut s = happy_state(now_utc());
                s.snapshot = None;
                s
            },
            {
                let mut s = happy_state(now_utc());
                s.snapshot.as_mut().unwrap().read_state = "unavailable".to_owned();
                s
            },
            {
                let mut s = happy_state(now_utc());
                s.snapshot.as_mut().unwrap().observed_at = now_utc() - Duration::seconds(7_201);
                s
            },
            {
                let mut s = happy_state(now_utc());
                s.snapshot.as_mut().unwrap().observed_at = now_utc() + Duration::seconds(301);
                s
            },
        ] {
            let store = MockStore::new(state);
            let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
            assert_outcome(&report, "BLOCKED_STALE_SNAPSHOT");
            assert!(store.inserted().is_empty());
            assert_eq!(store.audit_events()[0].2, "DENIED");
        }
    }

    #[tokio::test]
    async fn gate7_invalid_whitelist_blocks() {
        let temp = TempDir::new().expect("tempdir");
        for value in [json!([]), json!("not-an-array"), json!(["BAD"])] {
            let mut state = happy_state(now_utc());
            state.control.allowed_symbols_json = value;
            let store = MockStore::new(state);
            let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
            assert_outcome(&report, "BLOCKED_INVALID_WHITELIST");
            assert!(store.inserted().is_empty());
        }
    }

    #[tokio::test]
    async fn gate7_not_rebalance_day_is_skipped() {
        let temp = TempDir::new().expect("tempdir");
        let mut state = happy_state(now_utc());
        let pub_row = publication(date(2025, 12, 12));
        state.publication = Some(pub_row.clone());
        state.recent_publications = vec![pub_row];
        state.control.allowed_symbols_json = json!(["069500.KRX"]);
        state.snapshot.as_mut().unwrap().holdings_json = json!([{
            "symbol": "069500",
            "quantity": 100,
            "orderable_quantity": 100,
            "reference_price_krw": 10_000
        }]);
        state.prev_open = Some(date(2025, 12, 12));
        let store = MockStore::new(state);
        let report = run(
            &store,
            date(2025, 12, 15),
            &temp.path().join("missing.kill"),
        )
        .await;
        assert_outcome(&report, "SKIPPED_NOT_REBALANCE_DAY");
        assert!(store.inserted().is_empty());
        assert_eq!(store.audit_events()[0].2, "OK");
    }

    #[tokio::test]
    async fn gate7_no_trade_is_skipped() {
        let temp = TempDir::new().expect("tempdir");
        let mut state = happy_state(now_utc());
        state.snapshot.as_mut().unwrap().holdings_json = json!([{
            "symbol": "069500",
            "quantity": 1000,
            "orderable_quantity": 1000,
            "reference_price_krw": 10_000
        }]);
        let store = MockStore::new(state);
        let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
        assert_outcome(&report, "NO_TRADE_SKIPPED");
        assert!(store.inserted().is_empty());
        assert_eq!(store.audit_events()[0].2, "OK");
    }

    #[tokio::test]
    async fn gate7_missing_orderable_quantity_blocks_as_invalid_signal() {
        let temp = TempDir::new().expect("tempdir");
        let mut state = happy_state(now_utc());
        state.snapshot.as_mut().unwrap().holdings_json = json!([{
            "symbol": "069500",
            "quantity": 100,
            "reference_price_krw": 10_000
        }]);
        let store = MockStore::new(state);
        let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
        assert_outcome(&report, "BLOCKED_INVALID_SIGNAL");
        assert!(store.inserted().is_empty());
    }

    #[tokio::test]
    async fn gate7_planner_block_holds_outside_whitelist() {
        let temp = TempDir::new().expect("tempdir");
        let mut state = happy_state(now_utc());
        state.snapshot.as_mut().unwrap().holdings_json = json!([{
            "symbol": "114260",
            "quantity": 100,
            "orderable_quantity": 100,
            "reference_price_krw": 10_000
        }]);
        let store = MockStore::new(state);
        let report = run(&store, date(2026, 1, 2), &temp.path().join("missing.kill")).await;
        assert_outcome(&report, "BLOCKED_UNKNOWN_HOLDING_SYMBOL");
        assert!(store.inserted().is_empty());
        assert_eq!(store.audit_events()[0].2, "DENIED");
    }
}
