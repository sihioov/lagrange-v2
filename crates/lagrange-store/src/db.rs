//! PostgreSQL `app`-role repository for Lagrange v2.
//!
//! Every query in this module is a runtime `sqlx::query` call so the crate
//! compiles without `DATABASE_URL` or compile-time checked query macros. The
//! methods honor the least-privilege grants for the `app` role in
//! `migrations/0001_init.sql`, including the column-level VTS boundary.

use std::collections::BTreeSet;
use std::str::FromStr;

use chrono::{DateTime, NaiveDate, Utc};
use lagrange_core::domain::StockMembershipState;
use lagrange_core::registry::{
    RebalanceCadence, RegistryError, ReturnBasis, StrategyDefinition, StrategyEngineKind,
    StrategyFamily, StrategyStatus, parse_allowed_symbols_json,
};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use sqlx::Row;
use sqlx::postgres::{PgPool, PgRow};
use thiserror::Error;
use uuid::Uuid;

/// The complete initial schema, applied once by the `migrator` role.
pub const INIT_SCHEMA_SQL: &str = include_str!("../migrations/0001_init.sql");

/// Strategy platform schema, applied after `0001_init.sql` by the `migrator` role.
pub const STRATEGY_PLATFORM_SCHEMA_SQL: &str =
    include_str!("../migrations/0002_strategy_platform.sql");

/// Global DAA ETF pack A seeds and display-name fixes, applied after `0002`.
pub const GLOBAL_DAA_PACK_SCHEMA_SQL: &str = include_str!("../migrations/0003_global_daa_pack.sql");

/// Transaction-scoped advisory lock key serializing active stock registrations.
const STOCK_UNIVERSE_LOCK_KEY: i64 = 0x4c41_4752_5354_4b32;

/// Compact fail-closed repository error.
#[derive(Debug, Error)]
pub enum DbError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error("record not found")]
    NotFound,
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),
    #[error("invalid stock membership state: {0}")]
    InvalidStockState(String),
    #[error("illegal stock membership transition: {from} -> {to}")]
    IllegalStockTransition {
        from: StockMembershipState,
        to: StockMembershipState,
    },
    #[error("active stock universe limit reached: {max_active}")]
    UniverseLimitReached { max_active: i64 },
    #[error("active VTS intent prevents this control update")]
    ActiveVtsIntentExists,
}

/// Applies `0001_init.sql` as the `migrator` role on a fresh database.
pub async fn apply_init_schema(pool: &PgPool) -> Result<(), DbError> {
    sqlx::raw_sql(INIT_SCHEMA_SQL).execute(pool).await?;
    Ok(())
}

/// Applies `0002_strategy_platform.sql` as the `migrator` role.
pub async fn apply_strategy_platform_migration(pool: &PgPool) -> Result<(), DbError> {
    sqlx::raw_sql(STRATEGY_PLATFORM_SCHEMA_SQL)
        .execute(pool)
        .await?;
    Ok(())
}

/// Applies `0003_global_daa_pack.sql` as the `migrator` role.
pub async fn apply_global_daa_pack_migration(pool: &PgPool) -> Result<(), DbError> {
    sqlx::raw_sql(GLOBAL_DAA_PACK_SCHEMA_SQL)
        .execute(pool)
        .await?;
    Ok(())
}

/// Applies all migrations sequentially on a fresh database. Safe to re-run
/// when any migration is already present. Each migration and its
/// `schema_migrations` record commit in one transaction.
pub async fn apply_all_migrations(pool: &PgPool) -> Result<(), DbError> {
    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS schema_migrations (
            version TEXT PRIMARY KEY,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT now()
        )
        "#,
    )
    .execute(pool)
    .await?;

    for (version, migration_sql) in [
        ("0001_init", INIT_SCHEMA_SQL),
        ("0002_strategy_platform", STRATEGY_PLATFORM_SCHEMA_SQL),
        ("0003_global_daa_pack", GLOBAL_DAA_PACK_SCHEMA_SQL),
    ] {
        let applied: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM schema_migrations WHERE version = $1)",
        )
        .bind(version)
        .fetch_one(pool)
        .await?;
        if applied {
            continue;
        }
        let mut tx = pool.begin().await?;
        sqlx::raw_sql(migration_sql).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO schema_migrations (version) VALUES ($1) ON CONFLICT (version) DO NOTHING",
        )
        .bind(version)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct PgAppRepo {
    pool: PgPool,
}

impl PgAppRepo {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub async fn ping(&self) -> Result<(), DbError> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    // -----------------------------------------------------------------
    // 1. Owner auth, sessions, append-only audit
    // -----------------------------------------------------------------

    pub async fn get_auth_state(&self) -> Result<OwnerAuthStateRow, DbError> {
        let row = sqlx::query(
            "SELECT failed_attempts, locked_until, last_accepted_totp_step \
             FROM owner_auth_state WHERE id = 1",
        )
        .fetch_optional(&self.pool)
        .await?
        .ok_or(DbError::NotFound)?;
        map_owner_auth_state(&row)
    }

    pub async fn record_auth_failure(
        &self,
        max_attempts: i32,
        lock_duration_secs: i64,
    ) -> Result<OwnerAuthStateRow, DbError> {
        let row = sqlx::query(
            r#"
            UPDATE owner_auth_state
            SET failed_attempts = failed_attempts + 1,
                locked_until = CASE
                    WHEN failed_attempts + 1 >= $1
                        THEN now() + make_interval(secs => $2::double precision)
                    ELSE locked_until
                END,
                updated_at = now()
            WHERE id = 1
            RETURNING failed_attempts, locked_until, last_accepted_totp_step
            "#,
        )
        .bind(max_attempts)
        .bind(lock_duration_secs)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(DbError::NotFound)?;
        map_owner_auth_state(&row)
    }

    /// Atomically consumes a TOTP step while the owner account is not locked.
    /// Replay is impossible because the conditional UPDATE only succeeds when
    /// `last_accepted_totp_step < step` and no active lockout is in effect.
    pub async fn accept_totp_step(&self, step: i64) -> Result<bool, DbError> {
        let row = sqlx::query(
            r#"
            UPDATE owner_auth_state
            SET failed_attempts = 0,
                locked_until = NULL,
                last_accepted_totp_step = $1,
                updated_at = now()
            WHERE id = 1
              AND last_accepted_totp_step < $1
              AND (locked_until IS NULL OR locked_until <= now())
            RETURNING id
            "#,
        )
        .bind(step)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    pub async fn create_session(
        &self,
        session_hash: &[u8],
        csrf_hash: &[u8],
        expires_at: DateTime<Utc>,
        totp_stepup_until: Option<DateTime<Utc>>,
        client_ip_hash: Option<&[u8]>,
    ) -> Result<OwnerSessionRow, DbError> {
        let row = sqlx::query(
            r#"
            INSERT INTO owner_sessions (
                session_hash, csrf_hash, expires_at, totp_stepup_until, client_ip_hash
            )
            VALUES ($1, $2, $3, $4, $5)
            RETURNING session_hash, csrf_hash, created_at, last_seen_at, expires_at,
                      totp_stepup_until, revoked_at
            "#,
        )
        .bind(session_hash)
        .bind(csrf_hash)
        .bind(expires_at)
        .bind(totp_stepup_until)
        .bind(client_ip_hash)
        .fetch_one(&self.pool)
        .await?;
        map_owner_session(&row)
    }

    pub async fn get_active_session(
        &self,
        session_hash: &[u8],
    ) -> Result<Option<OwnerSessionRow>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT session_hash, csrf_hash, created_at, last_seen_at, expires_at,
                   totp_stepup_until, revoked_at
            FROM owner_sessions
            WHERE session_hash = $1
              AND revoked_at IS NULL
              AND expires_at > now()
              AND last_seen_at > now() - interval '4 hours'
            "#,
        )
        .bind(session_hash)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map_owner_session).transpose()
    }

    pub async fn touch_session(&self, session_hash: &[u8]) -> Result<bool, DbError> {
        let row = sqlx::query(
            r#"
            UPDATE owner_sessions
            SET last_seen_at = now()
            WHERE session_hash = $1
              AND revoked_at IS NULL
              AND expires_at > now()
              AND last_seen_at > now() - interval '4 hours'
            RETURNING session_hash
            "#,
        )
        .bind(session_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    pub async fn revoke_session(&self, session_hash: &[u8]) -> Result<bool, DbError> {
        let row = sqlx::query(
            r#"
            UPDATE owner_sessions
            SET revoked_at = now()
            WHERE session_hash = $1 AND revoked_at IS NULL
            RETURNING session_hash
            "#,
        )
        .bind(session_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    /// Appends one audit event. The `app` role has no UPDATE or DELETE grant.
    pub async fn insert_audit_event(
        &self,
        category: &str,
        action: &str,
        outcome: &str,
        detail_code: Option<&str>,
    ) -> Result<AuditEventRow, DbError> {
        let row = sqlx::query(
            r#"
            INSERT INTO audit_events (category, action, outcome, detail_code)
            VALUES ($1, $2, $3, $4)
            RETURNING event_id, category, action, outcome, detail_code, created_at
            "#,
        )
        .bind(category)
        .bind(action)
        .bind(outcome)
        .bind(detail_code)
        .fetch_one(&self.pool)
        .await?;
        map_audit_event(&row)
    }

    pub async fn list_recent_audit_events(
        &self,
        limit: i64,
    ) -> Result<Vec<AuditEventRow>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT event_id, category, action, outcome, detail_code, created_at
            FROM audit_events
            ORDER BY created_at DESC, event_id DESC
            LIMIT $1
            "#,
        )
        .bind(non_negative_limit(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_audit_event).collect()
    }

    // -----------------------------------------------------------------
    // 2. Trading calendar, collector runs, backup runs
    // -----------------------------------------------------------------

    pub async fn upsert_trading_calendar_day(
        &self,
        date: NaiveDate,
        is_open: bool,
        batch_id: Uuid,
        raw_sha256: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            r#"
            INSERT INTO trading_calendar (
                trading_date, is_open, source_batch_id, raw_sha256, observed_at
            )
            VALUES ($1, $2, $3, $4, now())
            ON CONFLICT (trading_date) DO UPDATE
            SET is_open = EXCLUDED.is_open,
                source_batch_id = EXCLUDED.source_batch_id,
                raw_sha256 = EXCLUDED.raw_sha256,
                observed_at = now()
            "#,
        )
        .bind(date)
        .bind(is_open)
        .bind(batch_id)
        .bind(raw_sha256)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn latest_open_trading_date(
        &self,
        through: NaiveDate,
    ) -> Result<Option<NaiveDate>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT MAX(trading_date) AS latest_date
            FROM trading_calendar
            WHERE is_open = TRUE AND trading_date <= $1
            "#,
        )
        .bind(through)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get::<Option<NaiveDate>, _>("latest_date")?)
    }

    pub async fn latest_calendar_date(&self) -> Result<Option<NaiveDate>, DbError> {
        let row = sqlx::query("SELECT MAX(trading_date) AS latest_date FROM trading_calendar")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.try_get::<Option<NaiveDate>, _>("latest_date")?)
    }

    pub async fn open_trading_dates_between(
        &self,
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<Vec<NaiveDate>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT trading_date
            FROM trading_calendar
            WHERE is_open = TRUE AND trading_date BETWEEN $1 AND $2
            ORDER BY trading_date ASC
            "#,
        )
        .bind(from)
        .bind(to)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| Ok(row.try_get::<NaiveDate, _>("trading_date")?))
            .collect()
    }

    pub async fn start_collector_run(
        &self,
        scope: &str,
        from_date: Option<NaiveDate>,
        to_date: Option<NaiveDate>,
    ) -> Result<CollectorRunRow, DbError> {
        let row = sqlx::query(
            r#"
            INSERT INTO collector_runs (scope, from_date, to_date, status)
            VALUES ($1, $2, $3, 'RUNNING')
            RETURNING run_id, scope, from_date, to_date, status, kis_get_count,
                      ksd_halt_code, error_code, started_at, finished_at
            "#,
        )
        .bind(scope)
        .bind(from_date)
        .bind(to_date)
        .fetch_one(&self.pool)
        .await?;
        map_collector_run(&row)
    }

    pub async fn finish_collector_run(
        &self,
        run_id: Uuid,
        status: &str,
        kis_get_count: i32,
        ksd_halt_code: Option<&str>,
        error_code: Option<&str>,
    ) -> Result<CollectorRunRow, DbError> {
        let row = sqlx::query(
            r#"
            UPDATE collector_runs
            SET status = $2,
                kis_get_count = $3,
                ksd_halt_code = $4,
                error_code = $5,
                finished_at = now()
            WHERE run_id = $1
            RETURNING run_id, scope, from_date, to_date, status, kis_get_count,
                      ksd_halt_code, error_code, started_at, finished_at
            "#,
        )
        .bind(run_id)
        .bind(status)
        .bind(kis_get_count)
        .bind(ksd_halt_code)
        .bind(error_code)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(DbError::NotFound)?;
        map_collector_run(&row)
    }

    pub async fn list_recent_collector_runs(
        &self,
        limit: i64,
    ) -> Result<Vec<CollectorRunRow>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT run_id, scope, from_date, to_date, status, kis_get_count,
                   ksd_halt_code, error_code, started_at, finished_at
            FROM collector_runs
            ORDER BY started_at DESC, run_id DESC
            LIMIT $1
            "#,
        )
        .bind(non_negative_limit(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_collector_run).collect()
    }

    pub async fn list_recent_backup_runs(&self, limit: i64) -> Result<Vec<BackupRunRow>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT backup_id, backup_date_kst, status, pg_dump_sha256,
                   pg_restore_verified, files_sha256_verified, total_backup_bytes,
                   free_disk_bytes, pruned_sets, error_code, started_at, finished_at
            FROM backup_runs
            ORDER BY backup_date_kst DESC, finished_at DESC, backup_id DESC
            LIMIT $1
            "#,
        )
        .bind(non_negative_limit(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_backup_run).collect()
    }

    // -----------------------------------------------------------------
    // 3. ETF11 publications
    // -----------------------------------------------------------------

    /// Publishes one batch in a single transaction. For every strategy in the
    /// batch, the previous current row is demoted before the new snapshot is
    /// inserted or promoted to `is_current = TRUE`.
    pub async fn publish_etf11_batch(
        &self,
        pubs: &[NewEtf11Publication],
    ) -> Result<Vec<Etf11PublicationRow>, DbError> {
        if pubs.is_empty() {
            return Ok(Vec::new());
        }

        let mut seen = BTreeSet::new();
        for publication in pubs {
            if !seen.insert(publication.strategy_id.as_str()) {
                return Err(DbError::InvalidInput(
                    "duplicate strategy_id in ETF11 publication batch",
                ));
            }
        }

        let mut tx = self.pool.begin().await?;
        for strategy_id in &seen {
            sqlx::query(
                r#"
                UPDATE strategy_publications
                SET is_current = FALSE
                WHERE strategy_id = $1 AND is_current = TRUE
                "#,
            )
            .bind(*strategy_id)
            .execute(&mut *tx)
            .await?;
        }

        let mut out = Vec::with_capacity(pubs.len());
        for publication in pubs {
            let row = sqlx::query(
                r#"
                INSERT INTO strategy_publications (
                    as_of, strategy_id, strategy_version, cash_weight_ppm,
                    targets_json, portfolio_reasons_json, data_manifest_sha256,
                    target_snapshot_sha256, signal_source, allowed_universe_sha256,
                    is_current, published_at
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, TRUE, now())
                ON CONFLICT (as_of, strategy_id, target_snapshot_sha256)
                DO UPDATE SET
                    strategy_version = EXCLUDED.strategy_version,
                    cash_weight_ppm = EXCLUDED.cash_weight_ppm,
                    targets_json = EXCLUDED.targets_json,
                    portfolio_reasons_json = EXCLUDED.portfolio_reasons_json,
                    data_manifest_sha256 = EXCLUDED.data_manifest_sha256,
                    signal_source = EXCLUDED.signal_source,
                    allowed_universe_sha256 = EXCLUDED.allowed_universe_sha256,
                    is_current = TRUE,
                    published_at = now()
                RETURNING publication_id, as_of, strategy_id, strategy_version,
                          cash_weight_ppm, targets_json, portfolio_reasons_json,
                          data_manifest_sha256, target_snapshot_sha256,
                          signal_source, allowed_universe_sha256, is_current,
                          published_at
                "#,
            )
            .bind(publication.as_of)
            .bind(&publication.strategy_id)
            .bind(&publication.strategy_version)
            .bind(publication.cash_weight_ppm)
            .bind(&publication.targets_json)
            .bind(&publication.portfolio_reasons_json)
            .bind(&publication.data_manifest_sha256)
            .bind(&publication.target_snapshot_sha256)
            .bind(&publication.signal_source)
            .bind(publication.allowed_universe_sha256.as_deref())
            .fetch_one(&mut *tx)
            .await?;
            out.push(map_etf11_publication(&row)?);
        }

        tx.commit().await?;
        Ok(out)
    }

    pub async fn get_etf11_publication(
        &self,
        strategy_id: &str,
        as_of: Option<NaiveDate>,
    ) -> Result<Option<Etf11PublicationRow>, DbError> {
        let row = match as_of {
            Some(date) => {
                sqlx::query(
                    r#"
                    SELECT publication_id, as_of, strategy_id, strategy_version,
                           cash_weight_ppm, targets_json, portfolio_reasons_json,
                           data_manifest_sha256, target_snapshot_sha256,
                           signal_source, allowed_universe_sha256, is_current,
                           published_at
                    FROM strategy_publications
                    WHERE strategy_id = $1 AND as_of = $2
                    ORDER BY is_current DESC, published_at DESC, publication_id DESC
                    LIMIT 1
                    "#,
                )
                .bind(strategy_id)
                .bind(date)
                .fetch_optional(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT publication_id, as_of, strategy_id, strategy_version,
                           cash_weight_ppm, targets_json, portfolio_reasons_json,
                           data_manifest_sha256, target_snapshot_sha256,
                           signal_source, allowed_universe_sha256, is_current,
                           published_at
                    FROM strategy_publications
                    WHERE strategy_id = $1 AND is_current = TRUE
                    ORDER BY as_of DESC, published_at DESC, publication_id DESC
                    LIMIT 1
                    "#,
                )
                .bind(strategy_id)
                .fetch_optional(&self.pool)
                .await?
            }
        };
        row.as_ref().map(map_etf11_publication).transpose()
    }

    pub async fn list_etf11_available_dates(
        &self,
        strategy_id: &str,
        limit: i64,
    ) -> Result<Vec<NaiveDate>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT DISTINCT as_of
            FROM strategy_publications
            WHERE strategy_id = $1
            ORDER BY as_of DESC
            LIMIT $2
            "#,
        )
        .bind(strategy_id)
        .bind(non_negative_limit(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| Ok(row.try_get::<NaiveDate, _>("as_of")?))
            .collect()
    }

    pub async fn latest_etf11_as_of(&self) -> Result<Option<NaiveDate>, DbError> {
        let row = sqlx::query("SELECT MAX(as_of) AS latest_as_of FROM strategy_publications")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.try_get::<Option<NaiveDate>, _>("latest_as_of")?)
    }

    // -----------------------------------------------------------------
    // 3b. Strategy platform catalog, registry, publications, calendar
    // -----------------------------------------------------------------

    pub async fn list_instrument_catalog(&self) -> Result<Vec<InstrumentCatalogRow>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT instrument_id, display_name, asset_class, tax_class, return_basis,
                   data_source, is_active, created_at, updated_at
            FROM instrument_catalog
            ORDER BY instrument_id ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_instrument_catalog).collect()
    }

    pub async fn list_strategy_registry(&self) -> Result<Vec<StrategyRegistryRow>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT strategy_id, engine_kind, strategy_family, strategy_version,
                   display_name_ko, display_name_en, status, rebalance_cadence,
                   allowed_universe_json, allowed_universe_sha256,
                   max_active_positions, max_single_weight_ppm, min_recommended_nav_krw,
                   return_basis, params_json, created_at, updated_at
            FROM strategy_registry
            ORDER BY strategy_id ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_strategy_registry).collect()
    }

    pub async fn get_strategy_registry(
        &self,
        strategy_id: &str,
    ) -> Result<Option<StrategyRegistryRow>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT strategy_id, engine_kind, strategy_family, strategy_version,
                   display_name_ko, display_name_en, status, rebalance_cadence,
                   allowed_universe_json, allowed_universe_sha256,
                   max_active_positions, max_single_weight_ppm, min_recommended_nav_krw,
                   return_basis, params_json, created_at, updated_at
            FROM strategy_registry
            WHERE strategy_id = $1
            "#,
        )
        .bind(strategy_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map_strategy_registry).transpose()
    }

    pub async fn upsert_strategy_registry(
        &self,
        entry: &NewStrategyRegistryRow,
    ) -> Result<StrategyRegistryRow, DbError> {
        let row = sqlx::query(
            r#"
            INSERT INTO strategy_registry (
                strategy_id, engine_kind, strategy_family, strategy_version,
                display_name_ko, display_name_en, status, rebalance_cadence,
                allowed_universe_json, allowed_universe_sha256,
                max_active_positions, max_single_weight_ppm, min_recommended_nav_krw,
                return_basis, params_json
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
            ON CONFLICT (strategy_id) DO UPDATE
            SET engine_kind = EXCLUDED.engine_kind,
                strategy_family = EXCLUDED.strategy_family,
                strategy_version = EXCLUDED.strategy_version,
                display_name_ko = EXCLUDED.display_name_ko,
                display_name_en = EXCLUDED.display_name_en,
                status = EXCLUDED.status,
                rebalance_cadence = EXCLUDED.rebalance_cadence,
                allowed_universe_json = EXCLUDED.allowed_universe_json,
                allowed_universe_sha256 = EXCLUDED.allowed_universe_sha256,
                max_active_positions = EXCLUDED.max_active_positions,
                max_single_weight_ppm = EXCLUDED.max_single_weight_ppm,
                min_recommended_nav_krw = EXCLUDED.min_recommended_nav_krw,
                return_basis = EXCLUDED.return_basis,
                params_json = EXCLUDED.params_json,
                updated_at = now()
            RETURNING strategy_id, engine_kind, strategy_family, strategy_version,
                      display_name_ko, display_name_en, status, rebalance_cadence,
                      allowed_universe_json, allowed_universe_sha256,
                      max_active_positions, max_single_weight_ppm, min_recommended_nav_krw,
                      return_basis, params_json, created_at, updated_at
            "#,
        )
        .bind(&entry.strategy_id)
        .bind(&entry.engine_kind)
        .bind(&entry.strategy_family)
        .bind(&entry.strategy_version)
        .bind(&entry.display_name_ko)
        .bind(&entry.display_name_en)
        .bind(&entry.status)
        .bind(&entry.rebalance_cadence)
        .bind(&entry.allowed_universe_json)
        .bind(&entry.allowed_universe_sha256)
        .bind(entry.max_active_positions)
        .bind(entry.max_single_weight_ppm)
        .bind(entry.min_recommended_nav_krw)
        .bind(&entry.return_basis)
        .bind(&entry.params_json)
        .fetch_one(&self.pool)
        .await?;
        map_strategy_registry(&row)
    }

    pub async fn get_strategy_publication_by_id(
        &self,
        publication_id: Uuid,
    ) -> Result<Option<Etf11PublicationRow>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT publication_id, as_of, strategy_id, strategy_version,
                   cash_weight_ppm, targets_json, portfolio_reasons_json,
                   data_manifest_sha256, target_snapshot_sha256,
                   signal_source, allowed_universe_sha256, is_current,
                   published_at
            FROM strategy_publications
            WHERE publication_id = $1
            "#,
        )
        .bind(publication_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map_etf11_publication).transpose()
    }

    pub async fn latest_strategy_as_of(
        &self,
        strategy_id: &str,
    ) -> Result<Option<NaiveDate>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT MAX(as_of) AS latest_as_of
            FROM strategy_publications
            WHERE strategy_id = $1
            "#,
        )
        .bind(strategy_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get::<Option<NaiveDate>, _>("latest_as_of")?)
    }

    pub async fn list_recent_strategy_publications(
        &self,
        strategy_id: &str,
        limit: i64,
    ) -> Result<Vec<Etf11PublicationRow>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT publication_id, as_of, strategy_id, strategy_version,
                   cash_weight_ppm, targets_json, portfolio_reasons_json,
                   data_manifest_sha256, target_snapshot_sha256,
                   signal_source, allowed_universe_sha256, is_current,
                   published_at
            FROM strategy_publications
            WHERE strategy_id = $1
            ORDER BY as_of DESC, published_at DESC, publication_id DESC
            LIMIT $2
            "#,
        )
        .bind(strategy_id)
        .bind(non_negative_limit(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_etf11_publication).collect()
    }

    pub async fn is_open_trading_date(&self, date: NaiveDate) -> Result<Option<bool>, DbError> {
        let row = sqlx::query("SELECT is_open FROM trading_calendar WHERE trading_date = $1")
            .bind(date)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref()
            .map(|row| row.try_get::<bool, _>("is_open"))
            .transpose()
            .map_err(DbError::from)
    }

    pub async fn previous_open_trading_date(
        &self,
        before: NaiveDate,
    ) -> Result<Option<NaiveDate>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT MAX(trading_date) AS previous_date
            FROM trading_calendar
            WHERE is_open = TRUE AND trading_date < $1
            "#,
        )
        .bind(before)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get::<Option<NaiveDate>, _>("previous_date")?)
    }

    // -----------------------------------------------------------------
    // 4. Stock V2 universe and signal snapshots
    // -----------------------------------------------------------------

    pub async fn list_stock_universe(&self) -> Result<Vec<StockUniverseRow>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT instrument_id, display_name, state, generation, last_observed_date,
                   observed_sessions, isolated_from_signals, failure_code, retryable,
                   raw_manifest_sha256, parquet_sha256, created_at, updated_at
            FROM stock_universe
            ORDER BY instrument_id ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_stock_universe).collect()
    }

    /// Registers a new stock under a transaction-scoped advisory lock so the
    /// number of active (non-DISABLED) instruments cannot exceed `max_active`.
    pub async fn register_stock(
        &self,
        instrument_id: &str,
        display_name: &str,
        max_active: i64,
    ) -> Result<StockUniverseRow, DbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(STOCK_UNIVERSE_LOCK_KEY)
            .execute(&mut *tx)
            .await?;

        let count_row = sqlx::query(
            "SELECT COUNT(*) AS active_count FROM stock_universe WHERE state <> 'DISABLED'",
        )
        .fetch_one(&mut *tx)
        .await?;
        let active_count: i64 = count_row.try_get("active_count")?;
        if active_count >= max_active {
            return Err(DbError::UniverseLimitReached { max_active });
        }

        let row = sqlx::query(
            r#"
            INSERT INTO stock_universe (
                instrument_id, display_name, state, generation, last_observed_date,
                observed_sessions, isolated_from_signals, failure_code, retryable,
                raw_manifest_sha256, parquet_sha256
            )
            VALUES ($1, $2, 'REQUESTED', 1, NULL, 0, FALSE, NULL, TRUE, NULL, NULL)
            RETURNING instrument_id, display_name, state, generation, last_observed_date,
                      observed_sessions, isolated_from_signals, failure_code, retryable,
                      raw_manifest_sha256, parquet_sha256, created_at, updated_at
            "#,
        )
        .bind(instrument_id)
        .bind(display_name)
        .fetch_one(&mut *tx)
        .await?;

        let stock = map_stock_universe(&row)?;
        tx.commit().await?;
        Ok(stock)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_stock_state(
        &self,
        instrument_id: &str,
        state: &str,
        generation: i64,
        last_observed_date: Option<NaiveDate>,
        observed_sessions: i32,
        isolated: bool,
        failure_code: Option<&str>,
        retryable: bool,
        raw_manifest_sha256: Option<&str>,
        parquet_sha256: Option<&str>,
    ) -> Result<StockUniverseRow, DbError> {
        parse_stock_state(state)?;
        let row = sqlx::query(
            r#"
            UPDATE stock_universe
            SET state = $2,
                generation = $3,
                last_observed_date = $4,
                observed_sessions = $5,
                isolated_from_signals = $6,
                failure_code = $7,
                retryable = $8,
                raw_manifest_sha256 = $9,
                parquet_sha256 = $10,
                updated_at = now()
            WHERE instrument_id = $1
            RETURNING instrument_id, display_name, state, generation, last_observed_date,
                      observed_sessions, isolated_from_signals, failure_code, retryable,
                      raw_manifest_sha256, parquet_sha256, created_at, updated_at
            "#,
        )
        .bind(instrument_id)
        .bind(state)
        .bind(generation)
        .bind(last_observed_date)
        .bind(observed_sessions)
        .bind(isolated)
        .bind(failure_code)
        .bind(retryable)
        .bind(raw_manifest_sha256)
        .bind(parquet_sha256)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(DbError::NotFound)?;
        map_stock_universe(&row)
    }

    /// Applies an Owner `retry` (`true`) or `disable` (`false`) action after
    /// validating the transition with `StockMembershipState`.
    pub async fn apply_stock_user_action(
        &self,
        instrument_id: &str,
        retry: bool,
    ) -> Result<StockUniverseRow, DbError> {
        let mut tx = self.pool.begin().await?;
        let existing =
            sqlx::query("SELECT state FROM stock_universe WHERE instrument_id = $1 FOR UPDATE")
                .bind(instrument_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(DbError::NotFound)?;

        let current_state: String = existing.try_get("state")?;
        let current = parse_stock_state(&current_state)?;
        let next = if retry {
            StockMembershipState::Requested
        } else {
            StockMembershipState::Disabled
        };
        current
            .transition_to(next)
            .map_err(|_| DbError::IllegalStockTransition {
                from: current,
                to: next,
            })?;

        let row = if retry {
            sqlx::query(
                r#"
                UPDATE stock_universe
                SET state = 'REQUESTED',
                    failure_code = NULL,
                    isolated_from_signals = FALSE,
                    retryable = TRUE,
                    updated_at = now()
                WHERE instrument_id = $1
                RETURNING instrument_id, display_name, state, generation, last_observed_date,
                          observed_sessions, isolated_from_signals, failure_code, retryable,
                          raw_manifest_sha256, parquet_sha256, created_at, updated_at
                "#,
            )
            .bind(instrument_id)
            .fetch_one(&mut *tx)
            .await?
        } else {
            sqlx::query(
                r#"
                UPDATE stock_universe
                SET state = 'DISABLED',
                    retryable = FALSE,
                    updated_at = now()
                WHERE instrument_id = $1
                RETURNING instrument_id, display_name, state, generation, last_observed_date,
                          observed_sessions, isolated_from_signals, failure_code, retryable,
                          raw_manifest_sha256, parquet_sha256, created_at, updated_at
                "#,
            )
            .bind(instrument_id)
            .fetch_one(&mut *tx)
            .await?
        };

        let stock = map_stock_universe(&row)?;
        tx.commit().await?;
        Ok(stock)
    }

    pub async fn publish_stock_signal_snapshot(
        &self,
        as_of: NaiveDate,
        universe_sha256: &str,
        content_sha256: &str,
        rows_json: &JsonValue,
        exclusions_json: &JsonValue,
    ) -> Result<StockSignalSnapshotRow, DbError> {
        let row = sqlx::query(
            r#"
            INSERT INTO stock_signal_snapshots (
                as_of, universe_sha256, content_sha256, rows_json, exclusions_json
            )
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (content_sha256) DO UPDATE
            SET as_of = EXCLUDED.as_of,
                universe_sha256 = EXCLUDED.universe_sha256,
                rows_json = EXCLUDED.rows_json,
                exclusions_json = EXCLUDED.exclusions_json
            RETURNING snapshot_id, as_of, universe_sha256, content_sha256,
                      rows_json, exclusions_json, published_at
            "#,
        )
        .bind(as_of)
        .bind(universe_sha256)
        .bind(content_sha256)
        .bind(rows_json)
        .bind(exclusions_json)
        .fetch_one(&self.pool)
        .await?;
        map_stock_signal_snapshot(&row)
    }

    pub async fn get_latest_stock_signal_snapshot(
        &self,
    ) -> Result<Option<StockSignalSnapshotRow>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT snapshot_id, as_of, universe_sha256, content_sha256,
                   rows_json, exclusions_json, published_at
            FROM stock_signal_snapshots
            ORDER BY as_of DESC, published_at DESC, snapshot_id DESC
            LIMIT 1
            "#,
        )
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map_stock_signal_snapshot).transpose()
    }

    // -----------------------------------------------------------------
    // 5. Manual live journal
    // -----------------------------------------------------------------

    pub async fn insert_live_journal_plan(
        &self,
        publication_id: Option<Uuid>,
        account_type: &str,
        execution_date: NaiveDate,
        order_sheet_json: &JsonValue,
    ) -> Result<LiveJournalEntryRow, DbError> {
        let row = sqlx::query(
            r#"
            INSERT INTO live_journal_entries (
                publication_id, account_type, execution_date, status, order_sheet_json
            )
            VALUES ($1, $2, $3, 'PLANNED', $4)
            RETURNING journal_id, publication_id, account_type, execution_date, status,
                      order_sheet_json, reconciliation_json, created_at, reconciled_at
            "#,
        )
        .bind(publication_id)
        .bind(account_type)
        .bind(execution_date)
        .bind(order_sheet_json)
        .fetch_one(&self.pool)
        .await?;
        map_live_journal_entry(&row)
    }

    pub async fn save_live_journal_reconciliation(
        &self,
        journal_id: Uuid,
        reconciliation_json: &JsonValue,
    ) -> Result<LiveJournalEntryRow, DbError> {
        let row = sqlx::query(
            r#"
            UPDATE live_journal_entries
            SET status = 'RECONCILED',
                reconciliation_json = $2,
                reconciled_at = now()
            WHERE journal_id = $1
            RETURNING journal_id, publication_id, account_type, execution_date, status,
                      order_sheet_json, reconciliation_json, created_at, reconciled_at
            "#,
        )
        .bind(journal_id)
        .bind(reconciliation_json)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(DbError::NotFound)?;
        map_live_journal_entry(&row)
    }

    pub async fn get_live_journal_entry(
        &self,
        journal_id: Uuid,
    ) -> Result<Option<LiveJournalEntryRow>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT journal_id, publication_id, account_type, execution_date, status,
                   order_sheet_json, reconciliation_json, created_at, reconciled_at
            FROM live_journal_entries
            WHERE journal_id = $1
            "#,
        )
        .bind(journal_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map_live_journal_entry).transpose()
    }

    pub async fn list_live_journal_entries(
        &self,
        limit: i64,
    ) -> Result<Vec<LiveJournalEntryRow>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT journal_id, publication_id, account_type, execution_date, status,
                   order_sheet_json, reconciliation_json, created_at, reconciled_at
            FROM live_journal_entries
            ORDER BY execution_date DESC, created_at DESC, journal_id DESC
            LIMIT $1
            "#,
        )
        .bind(non_negative_limit(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_live_journal_entry).collect()
    }

    // -----------------------------------------------------------------
    // 6. VTS app-role boundary
    // -----------------------------------------------------------------

    pub async fn get_vts_control(&self) -> Result<VtsControlRow, DbError> {
        let row = sqlx::query(
            r#"
            SELECT id, kill_switch, account_fingerprint, price_mode, limit_buffer_bps,
                   min_dispersed_nav_krw, max_concentrated_positions,
                   max_account_nav_krw, max_single_order_krw,
                   max_daily_turnover_bps, max_daily_orders, max_reference_gap_bps,
                   active_strategy_id, allowed_symbols_json, execution_mode,
                   last_auto_propose_date, last_auto_propose_outcome,
                   last_auto_propose_at, last_auto_propose_notified_at, updated_at
            FROM vts_control
            WHERE id = 1
            "#,
        )
        .fetch_optional(&self.pool)
        .await?
        .ok_or(DbError::NotFound)?;
        map_vts_control(&row)
    }

    /// Atomically updates every `vts_control` column granted to `app`.
    /// Row-locks `vts_control` first so an optional active-intent check and
    /// the control update commit together, coordinating with executor claims.
    pub async fn update_vts_control_atomic(
        &self,
        update: &VtsControlUpdate,
        require_no_active_intent: bool,
    ) -> Result<VtsControlRow, DbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT id FROM vts_control WHERE id = 1 FOR UPDATE")
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(DbError::NotFound)?;
        if require_no_active_intent {
            let active: bool = sqlx::query_scalar(
                r#"
                SELECT EXISTS (
                    SELECT 1
                    FROM vts_order_intents
                    WHERE status IN ('CLAIMED', 'SELLING', 'BUYING', 'UNKNOWN_LOCKED')
                )
                "#,
            )
            .fetch_one(&mut *tx)
            .await?;
            if active {
                return Err(DbError::ActiveVtsIntentExists);
            }
        }
        let row = sqlx::query(
            r#"
            UPDATE vts_control
            SET kill_switch = $1,
                price_mode = $2,
                limit_buffer_bps = $3,
                min_dispersed_nav_krw = $4,
                max_concentrated_positions = $5,
                max_account_nav_krw = $6,
                max_single_order_krw = $7,
                max_daily_turnover_bps = $8,
                max_daily_orders = $9,
                max_reference_gap_bps = $10,
                active_strategy_id = $11,
                allowed_symbols_json = $12,
                execution_mode = $13,
                updated_at = now()
            WHERE id = 1
            RETURNING id, kill_switch, account_fingerprint, price_mode, limit_buffer_bps,
                      min_dispersed_nav_krw, max_concentrated_positions,
                      max_account_nav_krw, max_single_order_krw,
                      max_daily_turnover_bps, max_daily_orders, max_reference_gap_bps,
                      active_strategy_id, allowed_symbols_json, execution_mode,
                      last_auto_propose_date, last_auto_propose_outcome,
                      last_auto_propose_at, last_auto_propose_notified_at, updated_at
            "#,
        )
        .bind(update.kill_switch)
        .bind(&update.price_mode)
        .bind(update.limit_buffer_bps)
        .bind(update.min_dispersed_nav_krw)
        .bind(update.max_concentrated_positions)
        .bind(update.max_account_nav_krw)
        .bind(update.max_single_order_krw)
        .bind(update.max_daily_turnover_bps)
        .bind(update.max_daily_orders)
        .bind(update.max_reference_gap_bps)
        .bind(&update.active_strategy_id)
        .bind(&update.allowed_symbols_json)
        .bind(&update.execution_mode)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(DbError::NotFound)?;
        let control = map_vts_control(&row)?;
        tx.commit().await?;
        Ok(control)
    }

    /// Records the latest `auto-propose` outcome columns granted to `app`.
    pub async fn record_vts_auto_propose_outcome(
        &self,
        date: NaiveDate,
        outcome: &str,
        at: DateTime<Utc>,
    ) -> Result<VtsControlRow, DbError> {
        let row = sqlx::query(
            r#"
            UPDATE vts_control
            SET last_auto_propose_date = $1,
                last_auto_propose_outcome = $2,
                last_auto_propose_at = $3,
                updated_at = now()
            WHERE id = 1
            RETURNING id, kill_switch, account_fingerprint, price_mode, limit_buffer_bps,
                      min_dispersed_nav_krw, max_concentrated_positions,
                      max_account_nav_krw, max_single_order_krw,
                      max_daily_turnover_bps, max_daily_orders, max_reference_gap_bps,
                      active_strategy_id, allowed_symbols_json, execution_mode,
                      last_auto_propose_date, last_auto_propose_outcome,
                      last_auto_propose_at, last_auto_propose_notified_at, updated_at
            "#,
        )
        .bind(date)
        .bind(outcome)
        .bind(at)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(DbError::NotFound)?;
        map_vts_control(&row)
    }

    pub async fn has_active_vts_intent(&self) -> Result<bool, DbError> {
        let row = sqlx::query(
            r#"
            SELECT EXISTS (
                SELECT 1
                FROM vts_order_intents
                WHERE status IN ('CLAIMED', 'SELLING', 'BUYING', 'UNKNOWN_LOCKED')
            ) AS active
            "#,
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get::<bool, _>("active")?)
    }

    pub async fn has_non_cancelled_vts_intent_for_date(
        &self,
        execution_date: NaiveDate,
    ) -> Result<bool, DbError> {
        let row = sqlx::query(
            r#"
            SELECT EXISTS (
                SELECT 1
                FROM vts_order_intents
                WHERE execution_date = $1 AND status <> 'CANCELLED'
            ) AS present
            "#,
        )
        .bind(execution_date)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get::<bool, _>("present")?)
    }

    pub async fn get_latest_vts_account_snapshot(
        &self,
    ) -> Result<Option<VtsAccountSnapshotRow>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT snapshot_id, observed_at, read_state, net_asset_krw, deposit_krw,
                   holdings_json, error_code
            FROM vts_account_snapshots
            ORDER BY observed_at DESC, snapshot_id DESC
            LIMIT 1
            "#,
        )
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map_vts_account_snapshot).transpose()
    }

    /// Inserts `vts_order_intents` columns granted to `app`.
    /// `status` and `cancel_requested` rely on their DB defaults
    /// (`APPROVED`, `FALSE`).
    pub async fn insert_vts_order_intent(
        &self,
        intent: &NewVtsOrderIntent,
    ) -> Result<VtsOrderIntentRow, DbError> {
        let row = sqlx::query(
            r#"
            INSERT INTO vts_order_intents (
                intent_id, publication_id, strategy_id, as_of, execution_date,
                target_snapshot_sha256, targets_json, price_mode, limit_buffer_bps,
                approved_at, signal_source, approval_mode, allowed_universe_sha256
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
            RETURNING intent_id, publication_id, strategy_id, as_of, execution_date,
                      target_snapshot_sha256, targets_json, price_mode, limit_buffer_bps,
                      signal_source, approval_mode, allowed_universe_sha256,
                      status, cancel_requested, approved_at, claimed_at, completed_at,
                      error_code
            "#,
        )
        .bind(intent.intent_id)
        .bind(intent.publication_id)
        .bind(&intent.strategy_id)
        .bind(intent.as_of)
        .bind(intent.execution_date)
        .bind(&intent.target_snapshot_sha256)
        .bind(&intent.targets_json)
        .bind(&intent.price_mode)
        .bind(intent.limit_buffer_bps)
        .bind(intent.approved_at)
        .bind(&intent.signal_source)
        .bind(&intent.approval_mode)
        .bind(intent.allowed_universe_sha256.as_deref())
        .fetch_one(&self.pool)
        .await?;
        map_vts_order_intent(&row)
    }

    /// Sets only the `cancel_requested` column granted to `app`.
    pub async fn request_vts_intent_cancel(&self, intent_id: Uuid) -> Result<bool, DbError> {
        let row = sqlx::query(
            r#"
            UPDATE vts_order_intents
            SET cancel_requested = TRUE
            WHERE intent_id = $1
            RETURNING intent_id
            "#,
        )
        .bind(intent_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    pub async fn list_vts_order_intents(
        &self,
        limit: i64,
    ) -> Result<Vec<VtsOrderIntentRow>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT intent_id, publication_id, strategy_id, as_of, execution_date,
                   target_snapshot_sha256, targets_json, price_mode, limit_buffer_bps,
                   signal_source, approval_mode, allowed_universe_sha256,
                   status, cancel_requested, approved_at, claimed_at, completed_at,
                   error_code
            FROM vts_order_intents
            ORDER BY approved_at DESC, intent_id DESC
            LIMIT $1
            "#,
        )
        .bind(non_negative_limit(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_vts_order_intent).collect()
    }

    pub async fn list_vts_order_legs_for_intent(
        &self,
        intent_id: Uuid,
    ) -> Result<Vec<VtsOrderLegPublicRow>, DbError> {
        let rows = sqlx::query(VtsOrderLegPublicRow::SELECT_SQL)
            .bind(intent_id)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(map_vts_order_leg_public).collect()
    }
}

fn non_negative_limit(limit: i64) -> i64 {
    limit.max(0)
}

fn parse_stock_state(state: &str) -> Result<StockMembershipState, DbError> {
    match state {
        "REQUESTED" => Ok(StockMembershipState::Requested),
        "VALIDATING" => Ok(StockMembershipState::Validating),
        "BACKFILLING" => Ok(StockMembershipState::Backfilling),
        "MATERIALIZING" => Ok(StockMembershipState::Materializing),
        "READY" => Ok(StockMembershipState::Ready),
        "INSUFFICIENT_HISTORY" => Ok(StockMembershipState::InsufficientHistory),
        "FAILED" => Ok(StockMembershipState::Failed),
        "DISABLED" => Ok(StockMembershipState::Disabled),
        other => Err(DbError::InvalidStockState(other.to_owned())),
    }
}

// ---------------------------------------------------------------------
// Row structs
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnerAuthStateRow {
    pub failed_attempts: i32,
    pub locked_until: Option<DateTime<Utc>>,
    pub last_accepted_totp_step: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnerSessionRow {
    pub session_hash: Vec<u8>,
    pub csrf_hash: Vec<u8>,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub totp_stepup_until: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEventRow {
    pub event_id: i64,
    pub category: String,
    pub action: String,
    pub outcome: String,
    pub detail_code: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectorRunRow {
    pub run_id: Uuid,
    pub scope: String,
    pub from_date: Option<NaiveDate>,
    pub to_date: Option<NaiveDate>,
    pub status: String,
    pub kis_get_count: i32,
    pub ksd_halt_code: Option<String>,
    pub error_code: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupRunRow {
    pub backup_id: Uuid,
    pub backup_date_kst: NaiveDate,
    pub status: String,
    pub pg_dump_sha256: Option<String>,
    pub pg_restore_verified: bool,
    pub files_sha256_verified: bool,
    pub total_backup_bytes: i64,
    pub free_disk_bytes: i64,
    pub pruned_sets: i32,
    pub error_code: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Etf11PublicationRow {
    pub publication_id: Uuid,
    pub as_of: NaiveDate,
    pub strategy_id: String,
    pub strategy_version: String,
    pub cash_weight_ppm: i32,
    pub targets_json: JsonValue,
    pub portfolio_reasons_json: JsonValue,
    pub data_manifest_sha256: String,
    pub target_snapshot_sha256: String,
    pub signal_source: String,
    pub allowed_universe_sha256: Option<String>,
    pub is_current: bool,
    pub published_at: DateTime<Utc>,
}

pub type StrategyPublicationRow = Etf11PublicationRow;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewEtf11Publication {
    pub as_of: NaiveDate,
    pub strategy_id: String,
    pub strategy_version: String,
    pub cash_weight_ppm: i32,
    pub targets_json: JsonValue,
    pub portfolio_reasons_json: JsonValue,
    pub data_manifest_sha256: String,
    pub target_snapshot_sha256: String,
    pub signal_source: String,
    pub allowed_universe_sha256: Option<String>,
}

pub type NewStrategyPublication = NewEtf11Publication;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstrumentCatalogRow {
    pub instrument_id: String,
    pub display_name: String,
    pub asset_class: String,
    pub tax_class: String,
    pub return_basis: String,
    pub data_source: String,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategyRegistryRow {
    pub strategy_id: String,
    pub engine_kind: String,
    pub strategy_family: String,
    pub strategy_version: String,
    pub display_name_ko: String,
    pub display_name_en: String,
    pub status: String,
    pub rebalance_cadence: String,
    pub allowed_universe_json: JsonValue,
    pub allowed_universe_sha256: String,
    pub max_active_positions: i32,
    pub max_single_weight_ppm: i32,
    pub min_recommended_nav_krw: i64,
    pub return_basis: String,
    pub params_json: JsonValue,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl StrategyRegistryRow {
    pub fn to_definition(&self) -> Result<StrategyDefinition, RegistryError> {
        let engine_kind = StrategyEngineKind::from_str(&self.engine_kind)?;
        let strategy_family = StrategyFamily::from_str(&self.strategy_family)?;
        let status = StrategyStatus::from_str(&self.status)?;
        let rebalance_cadence = RebalanceCadence::from_str(&self.rebalance_cadence)?;
        let return_basis = ReturnBasis::from_str(&self.return_basis)?;
        let max_active_positions = u16::try_from(self.max_active_positions).map_err(|_| {
            RegistryError::InvalidValue("max_active_positions is out of range".to_owned())
        })?;
        let max_single_weight_ppm = u32::try_from(self.max_single_weight_ppm).map_err(|_| {
            RegistryError::InvalidValue("max_single_weight_ppm is out of range".to_owned())
        })?;
        let allowed_universe = parse_allowed_symbols_json(&self.allowed_universe_json)?
            .into_iter()
            .collect();
        Ok(StrategyDefinition {
            strategy_id: self.strategy_id.clone(),
            engine_kind,
            strategy_family,
            strategy_version: self.strategy_version.clone(),
            display_name_ko: self.display_name_ko.clone(),
            display_name_en: self.display_name_en.clone(),
            status,
            rebalance_cadence,
            allowed_universe,
            max_active_positions,
            max_single_weight_ppm,
            min_recommended_nav_krw: self.min_recommended_nav_krw,
            return_basis,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewStrategyRegistryRow {
    pub strategy_id: String,
    pub engine_kind: String,
    pub strategy_family: String,
    pub strategy_version: String,
    pub display_name_ko: String,
    pub display_name_en: String,
    pub status: String,
    pub rebalance_cadence: String,
    pub allowed_universe_json: JsonValue,
    pub allowed_universe_sha256: String,
    pub max_active_positions: i32,
    pub max_single_weight_ppm: i32,
    pub min_recommended_nav_krw: i64,
    pub return_basis: String,
    pub params_json: JsonValue,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StockUniverseRow {
    pub instrument_id: String,
    pub display_name: String,
    pub state: String,
    pub generation: i64,
    pub last_observed_date: Option<NaiveDate>,
    pub observed_sessions: i32,
    pub isolated_from_signals: bool,
    pub failure_code: Option<String>,
    pub retryable: bool,
    pub raw_manifest_sha256: Option<String>,
    pub parquet_sha256: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StockSignalSnapshotRow {
    pub snapshot_id: Uuid,
    pub as_of: NaiveDate,
    pub universe_sha256: String,
    pub content_sha256: String,
    pub rows_json: JsonValue,
    pub exclusions_json: JsonValue,
    pub published_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveJournalEntryRow {
    pub journal_id: Uuid,
    pub publication_id: Option<Uuid>,
    pub account_type: String,
    pub execution_date: NaiveDate,
    pub status: String,
    pub order_sheet_json: JsonValue,
    pub reconciliation_json: Option<JsonValue>,
    pub created_at: DateTime<Utc>,
    pub reconciled_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VtsControlRow {
    pub id: i16,
    pub kill_switch: bool,
    pub account_fingerprint: Option<String>,
    pub price_mode: String,
    pub limit_buffer_bps: i32,
    pub min_dispersed_nav_krw: i64,
    pub max_concentrated_positions: i32,
    pub max_account_nav_krw: Option<i64>,
    pub max_single_order_krw: Option<i64>,
    pub max_daily_turnover_bps: Option<i32>,
    pub max_daily_orders: Option<i32>,
    pub max_reference_gap_bps: Option<i32>,
    pub active_strategy_id: String,
    pub allowed_symbols_json: JsonValue,
    pub execution_mode: String,
    pub last_auto_propose_date: Option<NaiveDate>,
    pub last_auto_propose_outcome: Option<String>,
    pub last_auto_propose_at: Option<DateTime<Utc>>,
    pub last_auto_propose_notified_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

/// All `vts_control` columns granted to the `app` role.
#[derive(Debug, Clone)]
pub struct VtsControlUpdate {
    pub kill_switch: bool,
    pub price_mode: String,
    pub limit_buffer_bps: i32,
    pub min_dispersed_nav_krw: i64,
    pub max_concentrated_positions: i32,
    pub max_account_nav_krw: Option<i64>,
    pub max_single_order_krw: Option<i64>,
    pub max_daily_turnover_bps: Option<i32>,
    pub max_daily_orders: Option<i32>,
    pub max_reference_gap_bps: Option<i32>,
    pub active_strategy_id: String,
    pub allowed_symbols_json: JsonValue,
    pub execution_mode: String,
}

#[derive(Debug, Clone)]
pub struct NewVtsOrderIntent {
    pub intent_id: Uuid,
    pub publication_id: Uuid,
    pub strategy_id: String,
    pub as_of: NaiveDate,
    pub execution_date: NaiveDate,
    pub target_snapshot_sha256: String,
    pub targets_json: JsonValue,
    pub price_mode: String,
    pub limit_buffer_bps: i32,
    pub approved_at: DateTime<Utc>,
    pub signal_source: String,
    pub approval_mode: String,
    pub allowed_universe_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VtsAccountSnapshotRow {
    pub snapshot_id: Uuid,
    pub observed_at: DateTime<Utc>,
    pub read_state: String,
    pub net_asset_krw: i64,
    pub deposit_krw: i64,
    pub holdings_json: JsonValue,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VtsOrderIntentRow {
    pub intent_id: Uuid,
    pub publication_id: Uuid,
    pub strategy_id: String,
    pub signal_source: String,
    pub approval_mode: String,
    pub allowed_universe_sha256: Option<String>,
    pub as_of: NaiveDate,
    pub execution_date: NaiveDate,
    pub target_snapshot_sha256: String,
    pub targets_json: JsonValue,
    pub price_mode: String,
    pub limit_buffer_bps: i32,
    pub status: String,
    pub cancel_requested: bool,
    pub approved_at: DateTime<Utc>,
    pub claimed_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub error_code: Option<String>,
}

/// Non-identifying view of `vts_order_legs` for the `app` role.
///
/// The four broker order identity columns are intentionally not selected and
/// the `app` role has no column-level SELECT grant for them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VtsOrderLegPublicRow {
    pub leg_id: Uuid,
    pub intent_id: Uuid,
    pub sequence_no: i32,
    pub side: String,
    pub symbol: String,
    pub planned_qty: i64,
    pub limit_price_krw: i64,
    pub filled_qty: i64,
    /// Exact `NUMERIC(18, 4)` decimal rendered as text.
    pub avg_fill_price_krw: Option<String>,
    pub cancelled_qty: i64,
    pub remaining_qty: i64,
    pub rejected_qty: i64,
    pub state: String,
    pub reconciliation_state: String,
    pub error_code: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// The exact 16-column SELECT granted to `app` on `vts_order_legs`.
pub const VTS_ORDER_LEG_PUBLIC_SELECT_SQL: &str = r#"
SELECT
    leg_id,
    intent_id,
    sequence_no,
    side,
    symbol,
    planned_qty,
    limit_price_krw,
    filled_qty,
    avg_fill_price_krw::TEXT AS avg_fill_price_krw,
    cancelled_qty,
    remaining_qty,
    rejected_qty,
    state,
    reconciliation_state,
    error_code,
    updated_at
FROM vts_order_legs
WHERE intent_id = $1
ORDER BY sequence_no ASC
"#;

impl VtsOrderLegPublicRow {
    pub const SELECT_SQL: &'static str = VTS_ORDER_LEG_PUBLIC_SELECT_SQL;
}

// ---------------------------------------------------------------------
// Row mapping
// ---------------------------------------------------------------------

fn map_owner_auth_state(row: &PgRow) -> Result<OwnerAuthStateRow, DbError> {
    Ok(OwnerAuthStateRow {
        failed_attempts: row.try_get("failed_attempts")?,
        locked_until: row.try_get("locked_until")?,
        last_accepted_totp_step: row.try_get("last_accepted_totp_step")?,
    })
}

fn map_owner_session(row: &PgRow) -> Result<OwnerSessionRow, DbError> {
    Ok(OwnerSessionRow {
        session_hash: row.try_get("session_hash")?,
        csrf_hash: row.try_get("csrf_hash")?,
        created_at: row.try_get("created_at")?,
        last_seen_at: row.try_get("last_seen_at")?,
        expires_at: row.try_get("expires_at")?,
        totp_stepup_until: row.try_get("totp_stepup_until")?,
        revoked_at: row.try_get("revoked_at")?,
    })
}

fn map_audit_event(row: &PgRow) -> Result<AuditEventRow, DbError> {
    Ok(AuditEventRow {
        event_id: row.try_get("event_id")?,
        category: row.try_get("category")?,
        action: row.try_get("action")?,
        outcome: row.try_get("outcome")?,
        detail_code: row.try_get("detail_code")?,
        created_at: row.try_get("created_at")?,
    })
}

fn map_collector_run(row: &PgRow) -> Result<CollectorRunRow, DbError> {
    Ok(CollectorRunRow {
        run_id: row.try_get("run_id")?,
        scope: row.try_get("scope")?,
        from_date: row.try_get("from_date")?,
        to_date: row.try_get("to_date")?,
        status: row.try_get("status")?,
        kis_get_count: row.try_get("kis_get_count")?,
        ksd_halt_code: row.try_get("ksd_halt_code")?,
        error_code: row.try_get("error_code")?,
        started_at: row.try_get("started_at")?,
        finished_at: row.try_get("finished_at")?,
    })
}

fn map_backup_run(row: &PgRow) -> Result<BackupRunRow, DbError> {
    Ok(BackupRunRow {
        backup_id: row.try_get("backup_id")?,
        backup_date_kst: row.try_get("backup_date_kst")?,
        status: row.try_get("status")?,
        pg_dump_sha256: row.try_get("pg_dump_sha256")?,
        pg_restore_verified: row.try_get("pg_restore_verified")?,
        files_sha256_verified: row.try_get("files_sha256_verified")?,
        total_backup_bytes: row.try_get("total_backup_bytes")?,
        free_disk_bytes: row.try_get("free_disk_bytes")?,
        pruned_sets: row.try_get("pruned_sets")?,
        error_code: row.try_get("error_code")?,
        started_at: row.try_get("started_at")?,
        finished_at: row.try_get("finished_at")?,
    })
}

fn map_instrument_catalog(row: &PgRow) -> Result<InstrumentCatalogRow, DbError> {
    Ok(InstrumentCatalogRow {
        instrument_id: row.try_get("instrument_id")?,
        display_name: row.try_get("display_name")?,
        asset_class: row.try_get("asset_class")?,
        tax_class: row.try_get("tax_class")?,
        return_basis: row.try_get("return_basis")?,
        data_source: row.try_get("data_source")?,
        is_active: row.try_get("is_active")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn map_strategy_registry(row: &PgRow) -> Result<StrategyRegistryRow, DbError> {
    Ok(StrategyRegistryRow {
        strategy_id: row.try_get("strategy_id")?,
        engine_kind: row.try_get("engine_kind")?,
        strategy_family: row.try_get("strategy_family")?,
        strategy_version: row.try_get("strategy_version")?,
        display_name_ko: row.try_get("display_name_ko")?,
        display_name_en: row.try_get("display_name_en")?,
        status: row.try_get("status")?,
        rebalance_cadence: row.try_get("rebalance_cadence")?,
        allowed_universe_json: row.try_get("allowed_universe_json")?,
        allowed_universe_sha256: row.try_get("allowed_universe_sha256")?,
        max_active_positions: row.try_get("max_active_positions")?,
        max_single_weight_ppm: row.try_get("max_single_weight_ppm")?,
        min_recommended_nav_krw: row.try_get("min_recommended_nav_krw")?,
        return_basis: row.try_get("return_basis")?,
        params_json: row.try_get("params_json")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn map_etf11_publication(row: &PgRow) -> Result<Etf11PublicationRow, DbError> {
    Ok(Etf11PublicationRow {
        publication_id: row.try_get("publication_id")?,
        as_of: row.try_get("as_of")?,
        strategy_id: row.try_get("strategy_id")?,
        strategy_version: row.try_get("strategy_version")?,
        cash_weight_ppm: row.try_get("cash_weight_ppm")?,
        targets_json: row.try_get("targets_json")?,
        portfolio_reasons_json: row.try_get("portfolio_reasons_json")?,
        data_manifest_sha256: row.try_get("data_manifest_sha256")?,
        target_snapshot_sha256: row.try_get("target_snapshot_sha256")?,
        signal_source: row.try_get("signal_source")?,
        allowed_universe_sha256: row.try_get("allowed_universe_sha256")?,
        is_current: row.try_get("is_current")?,
        published_at: row.try_get("published_at")?,
    })
}

fn map_stock_universe(row: &PgRow) -> Result<StockUniverseRow, DbError> {
    Ok(StockUniverseRow {
        instrument_id: row.try_get("instrument_id")?,
        display_name: row.try_get("display_name")?,
        state: row.try_get("state")?,
        generation: row.try_get("generation")?,
        last_observed_date: row.try_get("last_observed_date")?,
        observed_sessions: row.try_get("observed_sessions")?,
        isolated_from_signals: row.try_get("isolated_from_signals")?,
        failure_code: row.try_get("failure_code")?,
        retryable: row.try_get("retryable")?,
        raw_manifest_sha256: row.try_get("raw_manifest_sha256")?,
        parquet_sha256: row.try_get("parquet_sha256")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn map_stock_signal_snapshot(row: &PgRow) -> Result<StockSignalSnapshotRow, DbError> {
    Ok(StockSignalSnapshotRow {
        snapshot_id: row.try_get("snapshot_id")?,
        as_of: row.try_get("as_of")?,
        universe_sha256: row.try_get("universe_sha256")?,
        content_sha256: row.try_get("content_sha256")?,
        rows_json: row.try_get("rows_json")?,
        exclusions_json: row.try_get("exclusions_json")?,
        published_at: row.try_get("published_at")?,
    })
}

fn map_live_journal_entry(row: &PgRow) -> Result<LiveJournalEntryRow, DbError> {
    Ok(LiveJournalEntryRow {
        journal_id: row.try_get("journal_id")?,
        publication_id: row.try_get("publication_id")?,
        account_type: row.try_get("account_type")?,
        execution_date: row.try_get("execution_date")?,
        status: row.try_get("status")?,
        order_sheet_json: row.try_get("order_sheet_json")?,
        reconciliation_json: row.try_get("reconciliation_json")?,
        created_at: row.try_get("created_at")?,
        reconciled_at: row.try_get("reconciled_at")?,
    })
}

fn map_vts_control(row: &PgRow) -> Result<VtsControlRow, DbError> {
    Ok(VtsControlRow {
        id: row.try_get("id")?,
        kill_switch: row.try_get("kill_switch")?,
        account_fingerprint: row.try_get("account_fingerprint")?,
        price_mode: row.try_get("price_mode")?,
        limit_buffer_bps: row.try_get("limit_buffer_bps")?,
        min_dispersed_nav_krw: row.try_get("min_dispersed_nav_krw")?,
        max_concentrated_positions: row.try_get("max_concentrated_positions")?,
        max_account_nav_krw: row.try_get("max_account_nav_krw")?,
        max_single_order_krw: row.try_get("max_single_order_krw")?,
        max_daily_turnover_bps: row.try_get("max_daily_turnover_bps")?,
        max_daily_orders: row.try_get("max_daily_orders")?,
        max_reference_gap_bps: row.try_get("max_reference_gap_bps")?,
        active_strategy_id: row.try_get("active_strategy_id")?,
        allowed_symbols_json: row.try_get("allowed_symbols_json")?,
        execution_mode: row.try_get("execution_mode")?,
        last_auto_propose_date: row.try_get("last_auto_propose_date")?,
        last_auto_propose_outcome: row.try_get("last_auto_propose_outcome")?,
        last_auto_propose_at: row.try_get("last_auto_propose_at")?,
        last_auto_propose_notified_at: row.try_get("last_auto_propose_notified_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn map_vts_account_snapshot(row: &PgRow) -> Result<VtsAccountSnapshotRow, DbError> {
    Ok(VtsAccountSnapshotRow {
        snapshot_id: row.try_get("snapshot_id")?,
        observed_at: row.try_get("observed_at")?,
        read_state: row.try_get("read_state")?,
        net_asset_krw: row.try_get("net_asset_krw")?,
        deposit_krw: row.try_get("deposit_krw")?,
        holdings_json: row.try_get("holdings_json")?,
        error_code: row.try_get("error_code")?,
    })
}

fn map_vts_order_intent(row: &PgRow) -> Result<VtsOrderIntentRow, DbError> {
    Ok(VtsOrderIntentRow {
        intent_id: row.try_get("intent_id")?,
        publication_id: row.try_get("publication_id")?,
        strategy_id: row.try_get("strategy_id")?,
        signal_source: row.try_get("signal_source")?,
        approval_mode: row.try_get("approval_mode")?,
        allowed_universe_sha256: row.try_get("allowed_universe_sha256")?,
        as_of: row.try_get("as_of")?,
        execution_date: row.try_get("execution_date")?,
        target_snapshot_sha256: row.try_get("target_snapshot_sha256")?,
        targets_json: row.try_get("targets_json")?,
        price_mode: row.try_get("price_mode")?,
        limit_buffer_bps: row.try_get("limit_buffer_bps")?,
        status: row.try_get("status")?,
        cancel_requested: row.try_get("cancel_requested")?,
        approved_at: row.try_get("approved_at")?,
        claimed_at: row.try_get("claimed_at")?,
        completed_at: row.try_get("completed_at")?,
        error_code: row.try_get("error_code")?,
    })
}

fn map_vts_order_leg_public(row: &PgRow) -> Result<VtsOrderLegPublicRow, DbError> {
    Ok(VtsOrderLegPublicRow {
        leg_id: row.try_get("leg_id")?,
        intent_id: row.try_get("intent_id")?,
        sequence_no: row.try_get("sequence_no")?,
        side: row.try_get("side")?,
        symbol: row.try_get("symbol")?,
        planned_qty: row.try_get("planned_qty")?,
        limit_price_krw: row.try_get("limit_price_krw")?,
        filled_qty: row.try_get("filled_qty")?,
        avg_fill_price_krw: row.try_get("avg_fill_price_krw")?,
        cancelled_qty: row.try_get("cancelled_qty")?,
        remaining_qty: row.try_get("remaining_qty")?,
        rejected_qty: row.try_get("rejected_qty")?,
        state: row.try_get("state")?,
        reconciliation_state: row.try_get("reconciliation_state")?,
        error_code: row.try_get("error_code")?,
        updated_at: row.try_get("updated_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lagrange_core::global_daa::global_daa_strategy_definitions;
    use sha2::{Digest, Sha256};

    const EXPECTED_TABLES: [&str; 14] = [
        "owner_auth_state",
        "owner_sessions",
        "audit_events",
        "trading_calendar",
        "collector_runs",
        "backup_runs",
        "etf11_publications",
        "stock_universe",
        "stock_signal_snapshots",
        "live_journal_entries",
        "vts_control",
        "vts_account_snapshots",
        "vts_order_intents",
        "vts_order_legs",
    ];

    #[test]
    fn init_schema_contains_14_tables_and_role_grants() {
        assert_eq!(INIT_SCHEMA_SQL.matches("CREATE TABLE ").count(), 14);
        for table in EXPECTED_TABLES {
            let marker = format!("CREATE TABLE {table} (");
            assert!(
                INIT_SCHEMA_SQL.contains(&marker),
                "missing table declaration: {table}"
            );
        }

        for grant in [
            "GRANT ALL ON SCHEMA public TO migrator;",
            "GRANT USAGE ON SCHEMA public TO app;",
            "GRANT SELECT, INSERT, UPDATE, DELETE ON",
            "GRANT SELECT, INSERT ON audit_events TO app;",
            "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO app;",
            "GRANT SELECT ON vts_control, vts_account_snapshots, vts_order_intents TO app;",
            "GRANT UPDATE (cancel_requested) ON vts_order_intents TO app;",
            ") ON vts_order_legs TO app;",
            "GRANT USAGE ON SCHEMA public TO vts_executor;",
            "GRANT SELECT ON vts_control TO vts_executor;",
            "GRANT UPDATE (account_fingerprint, updated_at) ON vts_control TO vts_executor;",
        ] {
            assert!(
                INIT_SCHEMA_SQL.contains(grant),
                "missing role grant fragment: {grant}"
            );
        }
    }

    #[test]
    fn strategy_platform_schema_contains_tables_seeds_and_grants() {
        assert_eq!(
            STRATEGY_PLATFORM_SCHEMA_SQL
                .lines()
                .filter(|line| line.starts_with("CREATE TABLE "))
                .count(),
            3
        );
        for table in [
            "schema_migrations",
            "instrument_catalog",
            "strategy_registry",
        ] {
            assert!(
                STRATEGY_PLATFORM_SCHEMA_SQL
                    .lines()
                    .any(|line| { line.starts_with("CREATE TABLE ") && line.contains(table) }),
                "missing table declaration: {table}"
            );
        }

        for instrument in [
            "069500.KRX",
            "102110.KRX",
            "114260.KRX",
            "132030.KRX",
            "133690.KRX",
            "143850.KRX",
            "148070.KRX",
            "153130.KRX",
            "192090.KRX",
            "195930.KRX",
            "229200.KRX",
        ] {
            assert!(
                STRATEGY_PLATFORM_SCHEMA_SQL
                    .lines()
                    .any(|line| line.trim().starts_with(&format!("('{instrument}',"))),
                "missing instrument seed: {instrument}"
            );
        }

        for strategy in [
            "buy_and_hold",
            "inverse_volatility",
            "trend_following",
            "relative_momentum",
            "dual_momentum",
            "equal_weight",
        ] {
            assert!(
                STRATEGY_PLATFORM_SCHEMA_SQL
                    .lines()
                    .any(|line| line.trim().starts_with(&format!("'{strategy}',"))),
                "missing strategy seed: {strategy}"
            );
        }

        let normalized = STRATEGY_PLATFORM_SCHEMA_SQL
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for required in [
            "ALTER TABLE etf11_publications RENAME TO strategy_publications;",
            "ADD CONSTRAINT fk_strategy_publications_registry FOREIGN KEY (strategy_id) REFERENCES strategy_registry (strategy_id);",
            "REVOKE ALL ON schema_migrations, instrument_catalog, strategy_registry FROM PUBLIC;",
            "GRANT SELECT ON schema_migrations TO app;",
            "GRANT SELECT, INSERT, UPDATE, DELETE ON instrument_catalog, strategy_registry, strategy_publications TO app;",
            "GRANT UPDATE ( active_strategy_id, allowed_symbols_json, execution_mode, last_auto_propose_date, last_auto_propose_outcome, last_auto_propose_at ) ON vts_control TO app;",
            "GRANT INSERT ( signal_source, approval_mode, allowed_universe_sha256 ) ON vts_order_intents TO app;",
            "GRANT UPDATE (last_auto_propose_notified_at) ON vts_control TO vts_executor;",
        ] {
            assert!(
                normalized.contains(required),
                "missing schema statement: {required}"
            );
        }
        assert!(
            !normalized.contains("INSERT INTO schema_migrations"),
            "0002_strategy_platform.sql must not self-record migration versions"
        );
    }

    #[test]
    fn strategy_platform_schema_does_not_grant_vts_executor_platform_access() {
        let executor_grants = STRATEGY_PLATFORM_SCHEMA_SQL
            .lines()
            .map(str::trim)
            .filter(|line| line.contains("TO vts_executor"))
            .collect::<Vec<_>>();
        assert_eq!(
            executor_grants,
            vec!["GRANT UPDATE (last_auto_propose_notified_at) ON vts_control TO vts_executor;"]
        );

        for forbidden in [
            "allowed_symbols_json",
            "active_strategy_id",
            "execution_mode",
            "kill_switch",
            "strategy_registry",
            "strategy_publications",
            "instrument_catalog",
            "schema_migrations",
        ] {
            assert!(
                !executor_grants.iter().any(|line| line.contains(forbidden)),
                "vts_executor must not be granted {forbidden}"
            );
        }
    }

    #[test]
    fn global_daa_pack_schema_does_not_self_record_migration_version() {
        let normalized = GLOBAL_DAA_PACK_SCHEMA_SQL
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            !normalized.contains("INSERT INTO schema_migrations"),
            "0003_global_daa_pack.sql must not self-record migration versions"
        );
    }

    #[test]
    fn global_daa_pack_schema_fixes_names_and_seeds_four_global_etfs() {
        let normalized = GLOBAL_DAA_PACK_SCHEMA_SQL
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for (instrument, display_name) in [
            ("114260.KRX", "KODEX 국고채3년"),
            ("143850.KRX", "TIGER 미국S&P500선물(H)"),
            ("195930.KRX", "TIGER 유로스탁스50(합성 H)"),
        ] {
            let expected = format!(
                "UPDATE instrument_catalog SET display_name = '{display_name}', updated_at = now() WHERE instrument_id = '{instrument}';"
            );
            assert!(
                normalized.contains(&expected),
                "missing display-name fix: {instrument}"
            );
        }
        for (instrument, display_name, asset_class) in [
            ("195980.KRX", "PLUS 신흥국MSCI(합성 H)", "GLOBAL_EQUITY_ETF"),
            ("261240.KRX", "KODEX 미국달러선물", "FX_ETF"),
            ("305080.KRX", "TIGER 미국채10년선물", "BOND_ETF"),
            ("304660.KRX", "KODEX 미국30년국채울트라선물(H)", "BOND_ETF"),
        ] {
            let expected = format!(
                "('{instrument}', '{display_name}', '{asset_class}', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD')"
            );
            assert!(
                normalized.contains(&expected),
                "missing instrument seed: {instrument}"
            );
        }
        assert!(normalized.contains("ON CONFLICT (instrument_id) DO NOTHING;"));
    }

    #[test]
    fn global_daa_pack_schema_seeds_five_strategies_with_core_hashes() {
        let normalized = GLOBAL_DAA_PACK_SCHEMA_SQL
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let definitions = global_daa_strategy_definitions();
        assert_eq!(definitions.len(), 5);
        for definition in &definitions {
            let mut symbols = definition
                .allowed_universe
                .iter()
                .map(|instrument| instrument.canonical())
                .collect::<Vec<_>>();
            symbols.sort();
            symbols.dedup();
            let universe_json = serde_json::to_string(&symbols).expect("canonical JSON");
            let digest = Sha256::digest(universe_json.as_bytes());
            let computed_hash = format!(
                "sha256:{}",
                digest
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            );
            assert_eq!(
                computed_hash,
                definition.allowed_universe_sha256().as_str(),
                "core canonical hash drifted for {}",
                definition.strategy_id
            );
            let expected_row = format!(
                "'{}', '{}', '{}', '{}', '{}', '{}', '{}', '{}', '{universe_json}'::jsonb, 'sha256:' || encode(sha256(convert_to('{universe_json}', 'UTF8')), 'hex'), {}, {}, {}, '{}', '{{}}'::jsonb",
                definition.strategy_id,
                definition.engine_kind.as_str(),
                definition.strategy_family.as_str(),
                definition.strategy_version,
                definition.display_name_ko,
                definition.display_name_en,
                definition.status.as_str(),
                definition.rebalance_cadence.as_str(),
                definition.max_active_positions,
                definition.max_single_weight_ppm,
                definition.min_recommended_nav_krw,
                definition.return_basis.as_str(),
            );
            assert!(
                normalized.contains(&expected_row),
                "strategy seed mismatch for {}: {expected_row}",
                definition.strategy_id
            );
        }
        assert!(normalized.contains("ON CONFLICT (strategy_id) DO NOTHING;"));
    }

    #[test]
    fn global_daa_pack_schema_grants_nothing_to_vts_executor() {
        let executor_grants = GLOBAL_DAA_PACK_SCHEMA_SQL
            .lines()
            .map(str::trim)
            .filter(|line| line.contains("TO vts_executor"))
            .collect::<Vec<_>>();
        assert!(
            executor_grants.is_empty(),
            "0003_global_daa_pack.sql must not grant anything to vts_executor: {executor_grants:?}"
        );
        assert!(
            !GLOBAL_DAA_PACK_SCHEMA_SQL
                .lines()
                .any(|line| line.trim_start().to_ascii_uppercase().starts_with("GRANT ")),
            "0003_global_daa_pack.sql must not add new grants"
        );
    }

    #[test]
    fn vts_order_leg_public_sql_omits_broker_identifiers() {
        let sql = VtsOrderLegPublicRow::SELECT_SQL;
        assert_eq!(sql, VTS_ORDER_LEG_PUBLIC_SELECT_SQL);

        for forbidden in [
            "broker_order_date",
            "broker_branch_no",
            "broker_order_no",
            "broker_order_time",
        ] {
            assert!(
                !sql.contains(forbidden),
                "public VTS leg SQL must not select {forbidden}"
            );
        }

        for required in [
            "leg_id",
            "intent_id",
            "sequence_no",
            "side",
            "symbol",
            "planned_qty",
            "limit_price_krw",
            "filled_qty",
            "avg_fill_price_krw",
            "cancelled_qty",
            "remaining_qty",
            "rejected_qty",
            "state",
            "reconciliation_state",
            "error_code",
            "updated_at",
        ] {
            assert!(
                sql.contains(required),
                "public VTS leg SQL missing granted column {required}"
            );
        }
    }

    #[test]
    fn db_error_stays_compact() {
        assert!(std::mem::size_of::<DbError>() <= 128);
    }
}
