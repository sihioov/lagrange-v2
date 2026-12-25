//! PostgreSQL `vts_executor` repository.
//!
//! Every SQL statement touches only the four `vts_*` tables and only the
//! columns granted to the `vts_executor` role in `0001_init.sql`. SQL lives in
//! named constants so the privilege boundary is audited by unit tests.

#![allow(dead_code)]

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use lagrange_core::domain::OrderSide;
use serde_json::Value as JsonValue;
use sqlx::Row;
use sqlx::postgres::{PgPool, PgRow};
use thiserror::Error;
use uuid::Uuid;

use crate::kis_vts::BrokerOrderIdentity;

const LOCK_CONTROL_SQL: &str = r#"
SELECT id
FROM vts_control
WHERE id = 1
FOR UPDATE
"#;

const SELECT_CONTROL_SQL: &str = r#"
SELECT
    id,
    kill_switch,
    account_fingerprint,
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
    allowed_symbols_json,
    execution_mode,
    last_auto_propose_date,
    last_auto_propose_outcome,
    last_auto_propose_at,
    last_auto_propose_notified_at,
    updated_at
FROM vts_control
WHERE id = 1
"#;

const BIND_ACCOUNT_FINGERPRINT_SQL: &str = r#"
UPDATE vts_control
SET account_fingerprint = $1,
    updated_at = now()
WHERE id = 1 AND account_fingerprint IS NULL
"#;

const MARK_AUTO_PROPOSE_NOTIFIED_SQL: &str = r#"
UPDATE vts_control
SET last_auto_propose_notified_at = $1,
    updated_at = now()
WHERE id = 1
"#;

const INSERT_SNAPSHOT_SQL: &str = r#"
INSERT INTO vts_account_snapshots (
    snapshot_id,
    observed_at,
    read_state,
    net_asset_krw,
    deposit_krw,
    holdings_json,
    error_code
)
VALUES ($1, $2, $3, $4, $5, $6, $7)
"#;

const SELECT_ACTIVE_INTENT_SQL: &str = r#"
SELECT
    intent_id,
    publication_id,
    strategy_id,
    signal_source,
    approval_mode,
    allowed_universe_sha256,
    as_of,
    execution_date,
    target_snapshot_sha256,
    targets_json,
    price_mode,
    limit_buffer_bps,
    status,
    cancel_requested,
    approved_at,
    claimed_at,
    completed_at,
    error_code
FROM vts_order_intents
WHERE status IN ('CLAIMED', 'SELLING', 'BUYING', 'UNKNOWN_LOCKED')
ORDER BY claimed_at ASC NULLS LAST, approved_at ASC
LIMIT 1
"#;

const SELECT_INTENT_SQL: &str = r#"
SELECT
    intent_id,
    publication_id,
    strategy_id,
    signal_source,
    approval_mode,
    allowed_universe_sha256,
    as_of,
    execution_date,
    target_snapshot_sha256,
    targets_json,
    price_mode,
    limit_buffer_bps,
    status,
    cancel_requested,
    approved_at,
    claimed_at,
    completed_at,
    error_code
FROM vts_order_intents
WHERE intent_id = $1
"#;

const CLAIM_NEXT_APPROVED_SQL: &str = r#"
UPDATE vts_order_intents
SET status = 'CLAIMED',
    claimed_at = now()
WHERE intent_id = (
    SELECT intent_id
    FROM vts_order_intents
    WHERE status = 'APPROVED'
      AND cancel_requested = FALSE
      AND execution_date = $1
      AND NOT EXISTS (
          SELECT 1
          FROM vts_order_intents
          WHERE status IN ('CLAIMED', 'SELLING', 'BUYING', 'UNKNOWN_LOCKED')
      )
    ORDER BY approved_at ASC, intent_id ASC
    LIMIT 1
    FOR UPDATE SKIP LOCKED
)
AND status = 'APPROVED'
RETURNING
    intent_id,
    publication_id,
    strategy_id,
    signal_source,
    approval_mode,
    allowed_universe_sha256,
    as_of,
    execution_date,
    target_snapshot_sha256,
    targets_json,
    price_mode,
    limit_buffer_bps,
    status,
    cancel_requested,
    approved_at,
    claimed_at,
    completed_at,
    error_code
"#;

const UPDATE_INTENT_STATUS_SQL: &str = r#"
UPDATE vts_order_intents
SET status = $2,
    error_code = $3
WHERE intent_id = $1
"#;

const COMPLETE_INTENT_SQL: &str = r#"
UPDATE vts_order_intents
SET status = $2,
    error_code = $3,
    completed_at = now()
WHERE intent_id = $1
"#;

const SELECT_LEGS_SQL: &str = r#"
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
    broker_order_date,
    broker_branch_no,
    broker_order_no,
    broker_order_time,
    error_code,
    updated_at
FROM vts_order_legs
WHERE intent_id = $1
ORDER BY sequence_no ASC
"#;

const INSERT_LEG_SQL: &str = r#"
INSERT INTO vts_order_legs (
    leg_id,
    intent_id,
    sequence_no,
    side,
    symbol,
    planned_qty,
    limit_price_krw,
    filled_qty,
    cancelled_qty,
    remaining_qty,
    rejected_qty,
    state,
    reconciliation_state
)
VALUES ($1, $2, $3, $4, $5, $6, $7, 0, 0, $8, 0, 'PENDING', 'not_required')
RETURNING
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
    broker_order_date,
    broker_branch_no,
    broker_order_no,
    broker_order_time,
    error_code,
    updated_at
"#;

const UPDATE_LEG_SQL: &str = r#"
UPDATE vts_order_legs
SET filled_qty = $2,
    avg_fill_price_krw = $3::text::NUMERIC(18, 4),
    cancelled_qty = $4,
    remaining_qty = $5,
    rejected_qty = $6,
    state = $7,
    reconciliation_state = $8,
    broker_order_date = $9,
    broker_branch_no = $10,
    broker_order_no = $11,
    broker_order_time = $12,
    error_code = $13,
    updated_at = now()
WHERE leg_id = $1
"#;

const COUNT_DAILY_SUBMITTED_LEGS_SQL: &str = r#"
SELECT COUNT(*) AS submitted_count
FROM vts_order_legs
INNER JOIN vts_order_intents
    ON vts_order_intents.intent_id = vts_order_legs.intent_id
WHERE vts_order_intents.execution_date = $1
  AND vts_order_legs.state NOT IN ('PENDING', 'SKIPPED_SELL_HALT')
"#;

const LIST_KNOWN_BROKER_IDENTITIES_SQL: &str = r#"
SELECT
    broker_order_date,
    broker_branch_no,
    broker_order_no,
    broker_order_time
FROM vts_order_legs
WHERE broker_order_date = $1
  AND broker_branch_no IS NOT NULL
  AND broker_order_no IS NOT NULL
  AND broker_order_time IS NOT NULL
"#;

const ALL_SQL: [&str; 15] = [
    LOCK_CONTROL_SQL,
    SELECT_CONTROL_SQL,
    BIND_ACCOUNT_FINGERPRINT_SQL,
    MARK_AUTO_PROPOSE_NOTIFIED_SQL,
    INSERT_SNAPSHOT_SQL,
    SELECT_ACTIVE_INTENT_SQL,
    SELECT_INTENT_SQL,
    CLAIM_NEXT_APPROVED_SQL,
    UPDATE_INTENT_STATUS_SQL,
    COMPLETE_INTENT_SQL,
    SELECT_LEGS_SQL,
    INSERT_LEG_SQL,
    UPDATE_LEG_SQL,
    COUNT_DAILY_SUBMITTED_LEGS_SQL,
    LIST_KNOWN_BROKER_IDENTITIES_SQL,
];

#[derive(Debug, Error)]
pub enum VtsDbError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error("VTS control row is missing")]
    ControlMissing,
    #[error("VTS row is missing or invalid")]
    InvalidRow,
}

#[derive(Debug, Clone)]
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

#[derive(Debug, Clone)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtsOrderLegRow {
    pub leg_id: Uuid,
    pub intent_id: Uuid,
    pub sequence_no: i32,
    pub side: String,
    pub symbol: String,
    pub planned_qty: i64,
    pub limit_price_krw: i64,
    pub filled_qty: i64,
    pub avg_fill_price_krw: Option<String>,
    pub cancelled_qty: i64,
    pub remaining_qty: i64,
    pub rejected_qty: i64,
    pub state: String,
    pub reconciliation_state: String,
    pub broker_order_date: Option<NaiveDate>,
    pub broker_branch_no: Option<String>,
    pub broker_order_no: Option<String>,
    pub broker_order_time: Option<String>,
    pub error_code: Option<String>,
    pub updated_at: DateTime<Utc>,
}

impl VtsOrderLegRow {
    pub fn broker_identity(&self) -> Option<BrokerOrderIdentity> {
        Some(BrokerOrderIdentity {
            order_date: self.broker_order_date?,
            branch_no: self.broker_branch_no.clone()?,
            order_no: self.broker_order_no.clone()?,
            order_time: self.broker_order_time.clone()?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct NewVtsAccountSnapshot {
    pub snapshot_id: Uuid,
    pub observed_at: DateTime<Utc>,
    pub read_state: String,
    pub net_asset_krw: i64,
    pub deposit_krw: i64,
    pub holdings_json: JsonValue,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewVtsOrderLeg {
    pub leg_id: Uuid,
    pub intent_id: Uuid,
    pub sequence_no: i32,
    pub side: OrderSide,
    pub symbol: String,
    pub planned_qty: i64,
    pub limit_price_krw: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegExecutionUpdate {
    pub filled_qty: i64,
    pub avg_fill_price_krw: Option<String>,
    pub cancelled_qty: i64,
    pub remaining_qty: i64,
    pub rejected_qty: i64,
    pub state: String,
    pub reconciliation_state: String,
    pub broker_order_date: Option<NaiveDate>,
    pub broker_branch_no: Option<String>,
    pub broker_order_no: Option<String>,
    pub broker_order_time: Option<String>,
    pub error_code: Option<String>,
}

impl LegExecutionUpdate {
    pub fn from_leg(leg: &VtsOrderLegRow) -> Self {
        Self {
            filled_qty: leg.filled_qty,
            avg_fill_price_krw: leg.avg_fill_price_krw.clone(),
            cancelled_qty: leg.cancelled_qty,
            remaining_qty: leg.remaining_qty,
            rejected_qty: leg.rejected_qty,
            state: leg.state.clone(),
            reconciliation_state: leg.reconciliation_state.clone(),
            broker_order_date: leg.broker_order_date,
            broker_branch_no: leg.broker_branch_no.clone(),
            broker_order_no: leg.broker_order_no.clone(),
            broker_order_time: leg.broker_order_time.clone(),
            error_code: leg.error_code.clone(),
        }
    }
}

#[async_trait]
pub trait VtsStore: Send + Sync {
    async fn get_control(&self) -> Result<VtsControlRow, VtsDbError>;

    async fn bind_account_fingerprint_if_absent(
        &self,
        fingerprint: &str,
    ) -> Result<bool, VtsDbError>;

    async fn mark_auto_propose_notified(
        &self,
        notified_at: DateTime<Utc>,
    ) -> Result<(), VtsDbError>;

    async fn insert_account_snapshot(
        &self,
        snapshot: &NewVtsAccountSnapshot,
    ) -> Result<(), VtsDbError>;

    async fn find_active_intent(&self) -> Result<Option<VtsOrderIntentRow>, VtsDbError>;

    async fn get_intent(&self, intent_id: Uuid) -> Result<VtsOrderIntentRow, VtsDbError>;

    async fn claim_next_approved_intent(
        &self,
        execution_date: NaiveDate,
    ) -> Result<Option<VtsOrderIntentRow>, VtsDbError>;

    async fn set_intent_status(
        &self,
        intent_id: Uuid,
        status: &str,
        error_code: Option<&str>,
    ) -> Result<(), VtsDbError>;

    async fn complete_intent(
        &self,
        intent_id: Uuid,
        status: &str,
        error_code: Option<&str>,
    ) -> Result<(), VtsDbError>;

    async fn list_legs_for_intent(
        &self,
        intent_id: Uuid,
    ) -> Result<Vec<VtsOrderLegRow>, VtsDbError>;

    async fn insert_leg(&self, leg: &NewVtsOrderLeg) -> Result<VtsOrderLegRow, VtsDbError>;

    async fn update_leg_execution(
        &self,
        leg_id: Uuid,
        update: &LegExecutionUpdate,
    ) -> Result<(), VtsDbError>;

    async fn count_daily_submitted_legs(
        &self,
        execution_date: NaiveDate,
    ) -> Result<usize, VtsDbError>;

    async fn list_known_broker_order_identities(
        &self,
        order_date: NaiveDate,
    ) -> Result<Vec<BrokerOrderIdentity>, VtsDbError>;
}

#[derive(Debug, Clone)]
pub struct VtsPgRepo {
    pool: PgPool,
}

impl VtsPgRepo {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl VtsStore for VtsPgRepo {
    async fn get_control(&self) -> Result<VtsControlRow, VtsDbError> {
        let row = sqlx::query(SELECT_CONTROL_SQL)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(VtsDbError::ControlMissing)?;
        map_control(&row)
    }

    async fn bind_account_fingerprint_if_absent(
        &self,
        fingerprint: &str,
    ) -> Result<bool, VtsDbError> {
        let result = sqlx::query(BIND_ACCOUNT_FINGERPRINT_SQL)
            .bind(fingerprint)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    async fn mark_auto_propose_notified(
        &self,
        notified_at: DateTime<Utc>,
    ) -> Result<(), VtsDbError> {
        sqlx::query(MARK_AUTO_PROPOSE_NOTIFIED_SQL)
            .bind(notified_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn insert_account_snapshot(
        &self,
        snapshot: &NewVtsAccountSnapshot,
    ) -> Result<(), VtsDbError> {
        sqlx::query(INSERT_SNAPSHOT_SQL)
            .bind(snapshot.snapshot_id)
            .bind(snapshot.observed_at)
            .bind(snapshot.read_state.as_str())
            .bind(snapshot.net_asset_krw)
            .bind(snapshot.deposit_krw)
            .bind(&snapshot.holdings_json)
            .bind(snapshot.error_code.as_deref())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn find_active_intent(&self) -> Result<Option<VtsOrderIntentRow>, VtsDbError> {
        let row = sqlx::query(SELECT_ACTIVE_INTENT_SQL)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(map_intent).transpose()
    }

    async fn get_intent(&self, intent_id: Uuid) -> Result<VtsOrderIntentRow, VtsDbError> {
        let row = sqlx::query(SELECT_INTENT_SQL)
            .bind(intent_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(VtsDbError::InvalidRow)?;
        map_intent(&row)
    }

    async fn claim_next_approved_intent(
        &self,
        execution_date: NaiveDate,
    ) -> Result<Option<VtsOrderIntentRow>, VtsDbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(LOCK_CONTROL_SQL)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(VtsDbError::ControlMissing)?;
        let row = sqlx::query(CLAIM_NEXT_APPROVED_SQL)
            .bind(execution_date)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        row.as_ref().map(map_intent).transpose()
    }

    async fn set_intent_status(
        &self,
        intent_id: Uuid,
        status: &str,
        error_code: Option<&str>,
    ) -> Result<(), VtsDbError> {
        sqlx::query(UPDATE_INTENT_STATUS_SQL)
            .bind(intent_id)
            .bind(status)
            .bind(error_code)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn complete_intent(
        &self,
        intent_id: Uuid,
        status: &str,
        error_code: Option<&str>,
    ) -> Result<(), VtsDbError> {
        sqlx::query(COMPLETE_INTENT_SQL)
            .bind(intent_id)
            .bind(status)
            .bind(error_code)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_legs_for_intent(
        &self,
        intent_id: Uuid,
    ) -> Result<Vec<VtsOrderLegRow>, VtsDbError> {
        let rows = sqlx::query(SELECT_LEGS_SQL)
            .bind(intent_id)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(map_leg).collect()
    }

    async fn insert_leg(&self, leg: &NewVtsOrderLeg) -> Result<VtsOrderLegRow, VtsDbError> {
        let row = sqlx::query(INSERT_LEG_SQL)
            .bind(leg.leg_id)
            .bind(leg.intent_id)
            .bind(leg.sequence_no)
            .bind(leg.side.as_str())
            .bind(leg.symbol.as_str())
            .bind(leg.planned_qty)
            .bind(leg.limit_price_krw)
            .bind(leg.planned_qty)
            .fetch_one(&self.pool)
            .await?;
        map_leg(&row)
    }

    async fn update_leg_execution(
        &self,
        leg_id: Uuid,
        update: &LegExecutionUpdate,
    ) -> Result<(), VtsDbError> {
        sqlx::query(UPDATE_LEG_SQL)
            .bind(leg_id)
            .bind(update.filled_qty)
            .bind(update.avg_fill_price_krw.as_deref())
            .bind(update.cancelled_qty)
            .bind(update.remaining_qty)
            .bind(update.rejected_qty)
            .bind(update.state.as_str())
            .bind(update.reconciliation_state.as_str())
            .bind(update.broker_order_date)
            .bind(update.broker_branch_no.as_deref())
            .bind(update.broker_order_no.as_deref())
            .bind(update.broker_order_time.as_deref())
            .bind(update.error_code.as_deref())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn count_daily_submitted_legs(
        &self,
        execution_date: NaiveDate,
    ) -> Result<usize, VtsDbError> {
        let row = sqlx::query(COUNT_DAILY_SUBMITTED_LEGS_SQL)
            .bind(execution_date)
            .fetch_one(&self.pool)
            .await?;
        let count: i64 = row.try_get("submitted_count")?;
        usize::try_from(count).map_err(|_| VtsDbError::InvalidRow)
    }

    async fn list_known_broker_order_identities(
        &self,
        order_date: NaiveDate,
    ) -> Result<Vec<BrokerOrderIdentity>, VtsDbError> {
        let rows = sqlx::query(LIST_KNOWN_BROKER_IDENTITIES_SQL)
            .bind(order_date)
            .fetch_all(&self.pool)
            .await?;
        let mut identities = Vec::with_capacity(rows.len());
        for row in &rows {
            let broker_order_date: Option<NaiveDate> = row.try_get("broker_order_date")?;
            let broker_branch_no: Option<String> = row.try_get("broker_branch_no")?;
            let broker_order_no: Option<String> = row.try_get("broker_order_no")?;
            let broker_order_time: Option<String> = row.try_get("broker_order_time")?;
            let (Some(order_date), Some(branch_no), Some(order_no), Some(order_time)) = (
                broker_order_date,
                broker_branch_no,
                broker_order_no,
                broker_order_time,
            ) else {
                return Err(VtsDbError::InvalidRow);
            };
            identities.push(BrokerOrderIdentity {
                order_date,
                branch_no,
                order_no,
                order_time,
            });
        }
        Ok(identities)
    }
}

fn map_control(row: &PgRow) -> Result<VtsControlRow, VtsDbError> {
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

fn map_intent(row: &PgRow) -> Result<VtsOrderIntentRow, VtsDbError> {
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

fn map_leg(row: &PgRow) -> Result<VtsOrderLegRow, VtsDbError> {
    Ok(VtsOrderLegRow {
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
        broker_order_date: row.try_get("broker_order_date")?,
        broker_branch_no: row.try_get("broker_branch_no")?,
        broker_order_no: row.try_get("broker_order_no")?,
        broker_order_time: row.try_get("broker_order_time")?,
        error_code: row.try_get("error_code")?,
        updated_at: row.try_get("updated_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORBIDDEN_TABLES: [&str; 14] = [
        "owner_auth_state",
        "owner_sessions",
        "audit_events",
        "trading_calendar",
        "collector_runs",
        "backup_runs",
        "schema_migrations",
        "instrument_catalog",
        "strategy_registry",
        "strategy_publications",
        "etf11_publications",
        "stock_universe",
        "stock_signal_snapshots",
        "live_journal_entries",
    ];

    const CONTROL_UPDATE_COLUMNS: [&str; 3] = [
        "account_fingerprint",
        "last_auto_propose_notified_at",
        "updated_at",
    ];
    const INTENT_UPDATE_COLUMNS: [&str; 4] = ["status", "claimed_at", "completed_at", "error_code"];
    const LEG_UPDATE_COLUMNS: [&str; 13] = [
        "filled_qty",
        "avg_fill_price_krw",
        "cancelled_qty",
        "remaining_qty",
        "rejected_qty",
        "state",
        "reconciliation_state",
        "broker_order_date",
        "broker_branch_no",
        "broker_order_no",
        "broker_order_time",
        "error_code",
        "updated_at",
    ];
    const SNAPSHOT_INSERT_COLUMNS: [&str; 7] = [
        "snapshot_id",
        "observed_at",
        "read_state",
        "net_asset_krw",
        "deposit_krw",
        "holdings_json",
        "error_code",
    ];
    const LEG_INSERT_COLUMNS: [&str; 13] = [
        "leg_id",
        "intent_id",
        "sequence_no",
        "side",
        "symbol",
        "planned_qty",
        "limit_price_krw",
        "filled_qty",
        "cancelled_qty",
        "remaining_qty",
        "rejected_qty",
        "state",
        "reconciliation_state",
    ];

    fn allowed_table(token: &str) -> bool {
        matches!(
            token,
            "vts_control" | "vts_account_snapshots" | "vts_order_intents" | "vts_order_legs"
        )
    }

    fn find_keyword(text: &str, keyword: &str) -> Option<usize> {
        let bytes = text.as_bytes();
        let kw = keyword.as_bytes();
        let mut index = 0;
        while index + kw.len() <= bytes.len() {
            if &bytes[index..index + kw.len()] == kw {
                let before_ok = index == 0
                    || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_');
                let after = index + kw.len();
                let after_ok = after == bytes.len()
                    || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
                if before_ok && after_ok {
                    return Some(index);
                }
            }
            index += 1;
        }
        None
    }

    fn split_top_level_commas(text: &str) -> Vec<String> {
        let mut parts = Vec::new();
        let mut current = String::new();
        let mut depth = 0usize;
        for ch in text.chars() {
            match ch {
                '(' => {
                    depth += 1;
                    current.push(ch);
                }
                ')' => {
                    depth = depth.saturating_sub(1);
                    current.push(ch);
                }
                ',' if depth == 0 => {
                    parts.push(current.trim().to_owned());
                    current.clear();
                }
                _ => current.push(ch),
            }
        }
        if !current.trim().is_empty() {
            parts.push(current.trim().to_owned());
        }
        parts
    }

    #[test]
    fn sql_only_touches_vts_tables_and_granted_columns() {
        for sql in ALL_SQL {
            let lowered = sql.to_ascii_lowercase();
            assert!(!lowered.contains("delete "), "DELETE is not granted: {sql}");
            for forbidden in FORBIDDEN_TABLES {
                assert!(
                    !lowered.contains(forbidden),
                    "forbidden table {forbidden} referenced"
                );
            }

            let tokens = lowered
                .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .filter(|token| !token.is_empty())
                .collect::<Vec<_>>();
            for (index, token) in tokens.iter().enumerate() {
                if !matches!(*token, "from" | "join" | "into" | "update") {
                    continue;
                }
                if *token == "update" && index > 0 && tokens[index - 1] == "for" {
                    continue;
                }
                let target = tokens.get(index + 1).copied().unwrap_or_default();
                assert!(
                    allowed_table(target),
                    "statement references non-vts table {target}"
                );
            }
        }

        for (sql, expected_columns) in [
            (
                BIND_ACCOUNT_FINGERPRINT_SQL,
                CONTROL_UPDATE_COLUMNS.as_slice(),
            ),
            (
                MARK_AUTO_PROPOSE_NOTIFIED_SQL,
                CONTROL_UPDATE_COLUMNS.as_slice(),
            ),
            (UPDATE_INTENT_STATUS_SQL, INTENT_UPDATE_COLUMNS.as_slice()),
            (COMPLETE_INTENT_SQL, INTENT_UPDATE_COLUMNS.as_slice()),
            (CLAIM_NEXT_APPROVED_SQL, INTENT_UPDATE_COLUMNS.as_slice()),
            (UPDATE_LEG_SQL, LEG_UPDATE_COLUMNS.as_slice()),
        ] {
            let lowered = sql.to_ascii_lowercase();
            let set_start = find_keyword(&lowered, "set").expect("update statement has SET");
            let after_set = &lowered[set_start + 3..];
            let where_index = find_keyword(after_set, "where").expect("update statement has WHERE");
            let assignments = split_top_level_commas(&after_set[..where_index]);
            if sql == CLAIM_NEXT_APPROVED_SQL {
                // The claim statement uses literal assignments only.
                for assignment in assignments {
                    let column = assignment.split('=').next().unwrap_or_default().trim();
                    assert!(
                        expected_columns.contains(&column),
                        "column {column} is not granted for update"
                    );
                }
                continue;
            }
            for assignment in assignments {
                let column = assignment.split('=').next().unwrap_or_default().trim();
                assert!(
                    expected_columns.contains(&column),
                    "column {column} is not granted for update"
                );
            }
        }

        for (sql, expected_columns) in [
            (INSERT_SNAPSHOT_SQL, SNAPSHOT_INSERT_COLUMNS.as_slice()),
            (INSERT_LEG_SQL, LEG_INSERT_COLUMNS.as_slice()),
        ] {
            let lowered = sql.to_ascii_lowercase();
            let columns_start = lowered.find('(').expect("insert column list");
            let columns_end = lowered[columns_start..]
                .find(')')
                .map(|offset| columns_start + offset)
                .expect("insert column list end");
            let columns = split_top_level_commas(&lowered[columns_start + 1..columns_end]);
            for column in columns {
                assert!(
                    expected_columns.contains(&column.as_str()),
                    "column {column} is not in the allowed insert list"
                );
            }
        }
    }

    #[test]
    fn claim_sql_filters_approved_cancel_and_active_intents() {
        let lowered = CLAIM_NEXT_APPROVED_SQL.to_ascii_lowercase();
        assert!(lowered.contains("status = 'approved'"));
        assert!(lowered.contains("cancel_requested = false"));
        assert!(lowered.contains("execution_date = $1"));
        assert!(lowered.contains("unknown_locked"));
        assert!(lowered.contains("claimed_at = now()"));
    }
}
