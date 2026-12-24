//! Fail-closed KIS VTS rebalance worker.
//!
//! Every tick binds the account fingerprint, refreshes the balance snapshot,
//! reconciles any active/unknown intent, and only then claims and executes a
//! single approved intent. Sells always complete before buys start, ambiguous
//! submissions lock the intent as `UNKNOWN_LOCKED`, and an incomplete sell
//! phase halts every remaining buy leg.

#![allow(dead_code)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Datelike, FixedOffset, NaiveTime, Utc, Weekday};
use lagrange_core::domain::{InstrumentId, OrderSide, TradingDate, UtcTimestamp};
use lagrange_core::execution::{
    SafetyLimitsPolicy, SignalV2Input, VtsBalanceState, VtsBlockReason, VtsHoldingState,
    VtsPriceMode, VtsSafetyLimits, plan_rebalance,
};
use lagrange_core::registry::{parse_allowed_symbols_json, parse_targets_json};
use serde_json::{Value as JsonValue, json};
use thiserror::Error;
use uuid::Uuid;

use crate::kis_vts::{
    BrokerOrderAck, BrokerOrderIdentity, BrokerOrderRecord, KisVtsClient, VtsBalanceSnapshot,
    VtsClientError, VtsHttpTransport,
};
use crate::vts_db::{
    LegExecutionUpdate, NewVtsAccountSnapshot, NewVtsOrderLeg, VtsControlRow, VtsDbError,
    VtsOrderIntentRow, VtsOrderLegRow, VtsStore,
};
use crate::webhook::{
    NoopWebhookTransport, WebhookEventKind, WebhookNotifier, WebhookPayload, WebhookTransport,
};

pub type KstClock = Arc<dyn Fn() -> DateTime<FixedOffset> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickOutcome {
    Idle,
    IdleKilled,
    Active,
    Halted,
    NoTrade,
    Completed,
    UnknownLocked,
    Reconciled,
    OutsideMarketHours,
}

impl TickOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::IdleKilled => "IDLE_KILLED",
            Self::Active => "ACTIVE",
            Self::Halted => "HALTED",
            Self::NoTrade => "NO_TRADE",
            Self::Completed => "COMPLETED",
            Self::UnknownLocked => "UNKNOWN_LOCKED",
            Self::Reconciled => "RECONCILED",
            Self::OutsideMarketHours => "OUTSIDE_MARKET_HOURS",
        }
    }
}

/// Inclusive start of the KRX regular-session order window (KST).
pub const KRX_ORDER_WINDOW_START: NaiveTime = match NaiveTime::from_hms_opt(9, 0, 0) {
    Some(time) => time,
    None => panic!("valid KRX order window start"),
};

/// Exclusive end of the KRX regular-session order window (KST).
pub const KRX_ORDER_WINDOW_END: NaiveTime = match NaiveTime::from_hms_opt(15, 20, 0) {
    Some(time) => time,
    None => panic!("valid KRX order window end"),
};

pub const BUY_TRIM_MIN_FILL_RATIO_BPS: u64 = 9_500;

pub fn resolve_buy_order_quantity(planned_qty: u64, buyable_qty: u64) -> Option<u64> {
    if planned_qty == 0 || buyable_qty == 0 {
        return None;
    }
    if buyable_qty >= planned_qty {
        return Some(planned_qty);
    }
    if (planned_qty - buyable_qty) <= 1
        || u128::from(buyable_qty) * 10_000
            >= u128::from(planned_qty) * u128::from(BUY_TRIM_MIN_FILL_RATIO_BPS)
    {
        Some(buyable_qty)
    } else {
        None
    }
}

/// KRX regular market hours: Monday through Friday, `09:00:00 <= t < 15:20:00` KST.
pub fn is_within_krx_order_window(now_kst: DateTime<FixedOffset>) -> bool {
    matches!(
        now_kst.weekday(),
        Weekday::Mon | Weekday::Tue | Weekday::Wed | Weekday::Thu | Weekday::Fri
    ) && now_kst.time() >= KRX_ORDER_WINDOW_START
        && now_kst.time() < KRX_ORDER_WINDOW_END
}

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error(transparent)]
    Db(#[from] VtsDbError),
    #[error(transparent)]
    Client(#[from] VtsClientError),
    #[error("account fingerprint mismatch")]
    AccountFingerprintMismatch,
    #[error("invalid stored VTS state")]
    InvalidState,
}

impl WorkerError {
    /// Static, non-sensitive status code safe for operational logs.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Db(_) => "DATABASE_ERROR",
            Self::Client(_) => "BROKER_CLIENT_ERROR",
            Self::AccountFingerprintMismatch => "ACCOUNT_FINGERPRINT_MISMATCH",
            Self::InvalidState => "INVALID_STATE",
        }
    }
}

pub struct VtsWorker<T: VtsHttpTransport, S: VtsStore, W: WebhookTransport = NoopWebhookTransport> {
    client: KisVtsClient<T>,
    store: S,
    kill_file: PathBuf,
    clock: KstClock,
    webhook: WebhookNotifier<W>,
}

impl<T: VtsHttpTransport, S: VtsStore> VtsWorker<T, S, NoopWebhookTransport> {
    pub fn new(client: KisVtsClient<T>, store: S, kill_file: PathBuf) -> Self {
        Self::with_clock(client, store, kill_file, Arc::new(default_kst_clock))
    }

    pub fn with_clock(
        client: KisVtsClient<T>,
        store: S,
        kill_file: PathBuf,
        clock: KstClock,
    ) -> Self {
        VtsWorker::with_clock_and_webhook(
            client,
            store,
            kill_file,
            clock,
            WebhookNotifier::disabled(NoopWebhookTransport),
        )
    }
}

impl<T: VtsHttpTransport, S: VtsStore, W: WebhookTransport> VtsWorker<T, S, W> {
    pub fn with_clock_and_webhook(
        client: KisVtsClient<T>,
        store: S,
        kill_file: PathBuf,
        clock: KstClock,
        webhook: WebhookNotifier<W>,
    ) -> Self {
        Self {
            client,
            store,
            kill_file,
            clock,
            webhook,
        }
    }

    fn clock(&self) -> DateTime<FixedOffset> {
        (self.clock)()
    }

    async fn emit_intent_webhook(
        &self,
        kind: WebhookEventKind,
        intent: &VtsOrderIntentRow,
        legs: &[VtsOrderLegRow],
        error_code: Option<&str>,
    ) {
        let payload = WebhookPayload::from_intent(kind, intent, legs, error_code);
        let _ = self.webhook.notify(&payload).await;
    }

    async fn complete_intent_notified(
        &self,
        intent: &VtsOrderIntentRow,
        legs: &[VtsOrderLegRow],
        status: &str,
        error_code: Option<&str>,
    ) -> Result<(), WorkerError> {
        self.store
            .complete_intent(intent.intent_id, status, error_code)
            .await?;
        let kind = match status {
            "COMPLETED" => Some(WebhookEventKind::Completed),
            "NO_TRADE" => Some(WebhookEventKind::NoTrade),
            "HALTED" => Some(if error_code == Some("KILL_SWITCH_ACTIVE") {
                WebhookEventKind::KillSwitchActive
            } else {
                WebhookEventKind::Halted
            }),
            _ => None,
        };
        if let Some(kind) = kind {
            self.emit_intent_webhook(kind, intent, legs, error_code)
                .await;
        }
        Ok(())
    }

    async fn notify_auto_propose_blocked_if_needed(
        &self,
        control: &VtsControlRow,
    ) -> Result<(), WorkerError> {
        let Some(proposed_at) = control.last_auto_propose_at else {
            return Ok(());
        };
        let Some(outcome) = control.last_auto_propose_outcome.as_deref() else {
            return Ok(());
        };
        if !outcome.starts_with("BLOCKED_") {
            return Ok(());
        }
        if !control
            .last_auto_propose_notified_at
            .is_none_or(|notified_at| proposed_at > notified_at)
        {
            return Ok(());
        }
        if !self.webhook.is_enabled() {
            return Ok(());
        }
        let payload = WebhookPayload::auto_propose_blocked(
            control.active_strategy_id.clone(),
            control.last_auto_propose_date,
            outcome.to_owned(),
        );
        if let Err(code) = self.webhook.notify(&payload).await {
            eprintln!("kis-vts-executor webhook error={code}");
            return Ok(());
        }
        self.store.mark_auto_propose_notified(proposed_at).await?;
        Ok(())
    }

    pub fn is_killed(&self, control: &VtsControlRow) -> bool {
        control.kill_switch || self.kill_file.exists()
    }

    fn kill_or_cancel_code(
        &self,
        control: &VtsControlRow,
        intent: &VtsOrderIntentRow,
    ) -> Option<&'static str> {
        if self.is_killed(control) {
            Some("KILL_SWITCH_ACTIVE")
        } else if intent.cancel_requested {
            Some("CANCEL_REQUESTED")
        } else {
            None
        }
    }

    pub async fn verify_account_binding(&self) -> Result<(), WorkerError> {
        let control = self.store.get_control().await?;
        let expected = self.client.account_fingerprint().as_str();
        match control.account_fingerprint.as_deref() {
            None => {
                let bound = self
                    .store
                    .bind_account_fingerprint_if_absent(expected)
                    .await?;
                if !bound {
                    let control = self.store.get_control().await?;
                    if control.account_fingerprint.as_deref() != Some(expected) {
                        return Err(WorkerError::AccountFingerprintMismatch);
                    }
                }
                Ok(())
            }
            Some(existing) if existing == expected => Ok(()),
            Some(_) => Err(WorkerError::AccountFingerprintMismatch),
        }
    }

    pub async fn run_tick(&self) -> Result<TickOutcome, WorkerError> {
        self.verify_account_binding().await?;
        let initial_control = self.store.get_control().await?;
        self.notify_auto_propose_blocked_if_needed(&initial_control)
            .await?;

        let active_outcome = match self.store.find_active_intent().await? {
            Some(intent) if intent.status == "UNKNOWN_LOCKED" => {
                Some(self.reconcile_unknown_intent(intent, true).await?)
            }
            Some(intent) => Some(self.reconcile_active_intent(intent).await?),
            None => None,
        };

        let balance = match self.refresh_balance_snapshot().await? {
            Some(balance) => balance,
            None => return Ok(active_outcome.unwrap_or(TickOutcome::Idle)),
        };

        if let Some(outcome) = active_outcome {
            return Ok(outcome);
        }

        let control = self.store.get_control().await?;
        if self.is_killed(&control) {
            return Ok(TickOutcome::IdleKilled);
        }

        let now_kst = self.clock();
        if !is_within_krx_order_window(now_kst) {
            return Ok(TickOutcome::OutsideMarketHours);
        }
        let today_kst = now_kst.date_naive();
        let Some(intent) = self.store.claim_next_approved_intent(today_kst).await? else {
            return Ok(TickOutcome::Idle);
        };
        self.emit_intent_webhook(WebhookEventKind::IntentClaimed, &intent, &[], None)
            .await;

        self.execute_intent(intent, balance).await
    }

    async fn execute_intent(
        &self,
        intent: VtsOrderIntentRow,
        balance: VtsBalanceSnapshot,
    ) -> Result<TickOutcome, WorkerError> {
        let control = self.store.get_control().await?;
        if intent.strategy_id != control.active_strategy_id {
            self.complete_intent_notified(&intent, &[], "HALTED", Some("STRATEGY_MISMATCH"))
                .await?;
            return Ok(TickOutcome::Halted);
        }
        if intent.approval_mode == "SCHEDULED_AUTO" && control.execution_mode != "SCHEDULED_AUTO" {
            self.complete_intent_notified(&intent, &[], "HALTED", Some("EXECUTION_MODE_MISMATCH"))
                .await?;
            return Ok(TickOutcome::Halted);
        }
        let signal = match parse_intent_signal(&intent) {
            Some(signal) => signal,
            None => {
                self.complete_intent_notified(&intent, &[], "HALTED", Some("INVALID_SIGNAL"))
                    .await?;
                return Ok(TickOutcome::Halted);
            }
        };

        let Ok(allowed_symbols) = parse_allowed_symbols_json(&control.allowed_symbols_json) else {
            self.complete_intent_notified(&intent, &[], "HALTED", Some("INVALID_WHITELIST"))
                .await?;
            return Ok(TickOutcome::Halted);
        };

        let limits = match safety_limits_from_control(&control) {
            Some(limits) => limits,
            None => {
                self.complete_intent_notified(&intent, &[], "HALTED", Some("INVALID_SIGNAL"))
                    .await?;
                return Ok(TickOutcome::Halted);
            }
        };

        let (price_mode, limit_buffer_bps) = match intent_price_config(&intent) {
            Ok(config) => config,
            Err(reason) => {
                let code = reason.as_str().to_ascii_uppercase();
                self.complete_intent_notified(&intent, &[], "HALTED", Some(&code))
                    .await?;
                return Ok(TickOutcome::Halted);
            }
        };

        let balance_state = match balance_to_state(&balance) {
            Ok(state) => state,
            Err(code) => {
                self.complete_intent_notified(&intent, &[], "HALTED", Some(code))
                    .await?;
                return Ok(TickOutcome::Halted);
            }
        };

        let existing_daily_orders = self
            .store
            .count_daily_submitted_legs(intent.execution_date)
            .await?;
        let plan = match plan_rebalance(
            &signal,
            &balance_state,
            &allowed_symbols,
            &limits,
            SafetyLimitsPolicy::Vts,
            price_mode,
            limit_buffer_bps,
            existing_daily_orders,
        ) {
            Ok(plan) => plan,
            Err(reason) => {
                let code = reason.as_str().to_ascii_uppercase();
                self.complete_intent_notified(&intent, &[], "HALTED", Some(&code))
                    .await?;
                return Ok(TickOutcome::Halted);
            }
        };

        if plan.is_no_trade() {
            self.complete_intent_notified(&intent, &[], "NO_TRADE", None)
                .await?;
            return Ok(TickOutcome::NoTrade);
        }

        let mut legs = Vec::with_capacity(plan.legs().len());
        for (index, leg) in plan.legs().iter().enumerate() {
            let sequence_no = i32::try_from(index).map_err(|_| WorkerError::InvalidState)?;
            let planned_qty =
                i64::try_from(leg.planned_quantity).map_err(|_| WorkerError::InvalidState)?;
            let inserted = self
                .store
                .insert_leg(&NewVtsOrderLeg {
                    leg_id: Uuid::new_v4(),
                    intent_id: intent.intent_id,
                    sequence_no,
                    side: leg.side,
                    symbol: leg.symbol.clone(),
                    planned_qty,
                    limit_price_krw: leg.limit_price_krw,
                })
                .await?;
            legs.push(inserted);
        }

        if let Some(outcome) = self.run_sell_phase(&intent, &mut legs).await? {
            return Ok(outcome);
        }
        if let Some(outcome) = self.run_buy_phase(&intent, &mut legs).await? {
            return Ok(outcome);
        }

        if !legs.is_empty() && legs.iter().all(|leg| leg.state == "FILLED") {
            let _ = self.refresh_balance_snapshot().await?;
            self.complete_intent_notified(&intent, &legs, "COMPLETED", None)
                .await?;
            return Ok(TickOutcome::Completed);
        }

        self.complete_intent_notified(&intent, &legs, "HALTED", Some("REBALANCE_INCOMPLETE"))
            .await?;
        Ok(TickOutcome::Halted)
    }

    async fn halt_outside_market_hours(
        &self,
        intent: &VtsOrderIntentRow,
        legs: &mut [VtsOrderLegRow],
        halted_leg_index: Option<usize>,
    ) -> Result<Option<TickOutcome>, WorkerError> {
        if let Some(index) = halted_leg_index {
            self.skip_leg(legs, index).await?;
        }
        self.skip_pending_legs(legs).await?;
        self.complete_intent_notified(intent, legs, "HALTED", Some("OUTSIDE_MARKET_HOURS"))
            .await?;
        Ok(Some(TickOutcome::Halted))
    }

    async fn run_sell_phase(
        &self,
        intent: &VtsOrderIntentRow,
        legs: &mut [VtsOrderLegRow],
    ) -> Result<Option<TickOutcome>, WorkerError> {
        let sell_indices = legs
            .iter()
            .enumerate()
            .filter(|(_, leg)| leg.side == "SELL" && leg.state == "PENDING")
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if sell_indices.is_empty() {
            return Ok(None);
        }
        if !is_within_krx_order_window(self.clock()) {
            return self.halt_outside_market_hours(intent, legs, None).await;
        }
        self.store
            .set_intent_status(intent.intent_id, "SELLING", None)
            .await?;

        for index in sell_indices {
            let control = self.store.get_control().await?;
            let current = self.store.get_intent(intent.intent_id).await?;
            if let Some(code) = self.kill_or_cancel_code(&control, &current) {
                self.skip_pending_legs(legs).await?;
                self.complete_intent_notified(intent, legs, "HALTED", Some(code))
                    .await?;
                return Ok(Some(TickOutcome::Halted));
            }

            let planned_qty =
                u64::try_from(legs[index].planned_qty).map_err(|_| WorkerError::InvalidState)?;
            let symbol = legs[index].symbol.clone();
            let limit_price_krw = legs[index].limit_price_krw;

            if !is_within_krx_order_window(self.clock()) {
                return self
                    .halt_outside_market_hours(intent, legs, Some(index))
                    .await;
            }
            self.reserve_leg(legs, index, planned_qty).await?;
            if self.kill_file.exists() {
                self.skip_leg(legs, index).await?;
                self.skip_pending_legs(legs).await?;
                self.complete_intent_notified(intent, legs, "HALTED", Some("KILL_SWITCH_ACTIVE"))
                    .await?;
                return Ok(Some(TickOutcome::Halted));
            }
            if !is_within_krx_order_window(self.clock()) {
                return self
                    .halt_outside_market_hours(intent, legs, Some(index))
                    .await;
            }
            match self
                .client
                .submit_order(
                    OrderSide::Sell,
                    &symbol,
                    planned_qty,
                    limit_price_krw,
                    intent.execution_date,
                )
                .await
            {
                Err(VtsClientError::AmbiguousSubmission) => {
                    self.lock_unknown_leg(legs, index, "SUBMISSION_AMBIGUOUS")
                        .await?;
                    self.store
                        .set_intent_status(
                            intent.intent_id,
                            "UNKNOWN_LOCKED",
                            Some("SUBMISSION_AMBIGUOUS"),
                        )
                        .await?;
                    self.emit_intent_webhook(
                        WebhookEventKind::UnknownLocked,
                        intent,
                        legs,
                        Some("SUBMISSION_AMBIGUOUS"),
                    )
                    .await;
                    return Ok(Some(TickOutcome::UnknownLocked));
                }
                Err(error) => {
                    let code = client_error_code(&error);
                    self.reject_leg(legs, index, code).await?;
                    self.skip_pending_legs(legs).await?;
                    self.complete_intent_notified(intent, legs, "HALTED", Some(code))
                        .await?;
                    return Ok(Some(TickOutcome::Halted));
                }
                Ok(ack) => {
                    self.record_ack(legs, index, &ack).await?;
                    self.reconcile_leg_by_ack(legs, index, &ack).await?;
                    let leg = &legs[index];
                    if is_live_leg_state(&leg.state) {
                        return Ok(Some(TickOutcome::Active));
                    }
                    if leg.state != "FILLED"
                        || leg.remaining_qty > 0
                        || leg.filled_qty != leg.planned_qty
                    {
                        self.skip_pending_legs(legs).await?;
                        self.complete_intent_notified(
                            intent,
                            legs,
                            "HALTED",
                            Some("SELL_PHASE_INCOMPLETE"),
                        )
                        .await?;
                        return Ok(Some(TickOutcome::Halted));
                    }
                }
            }
        }
        Ok(None)
    }

    async fn run_buy_phase(
        &self,
        intent: &VtsOrderIntentRow,
        legs: &mut [VtsOrderLegRow],
    ) -> Result<Option<TickOutcome>, WorkerError> {
        let buy_indices = legs
            .iter()
            .enumerate()
            .filter(|(_, leg)| leg.side == "BUY" && leg.state == "PENDING")
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if buy_indices.is_empty() {
            return Ok(None);
        }
        if !is_within_krx_order_window(self.clock()) {
            return self.halt_outside_market_hours(intent, legs, None).await;
        }
        self.store
            .set_intent_status(intent.intent_id, "BUYING", None)
            .await?;

        for index in buy_indices {
            let control = self.store.get_control().await?;
            let current = self.store.get_intent(intent.intent_id).await?;
            if let Some(code) = self.kill_or_cancel_code(&control, &current) {
                self.skip_pending_legs(legs).await?;
                self.complete_intent_notified(intent, legs, "HALTED", Some(code))
                    .await?;
                return Ok(Some(TickOutcome::Halted));
            }

            let planned_qty =
                u64::try_from(legs[index].planned_qty).map_err(|_| WorkerError::InvalidState)?;
            let symbol = legs[index].symbol.clone();
            let limit_price_krw = legs[index].limit_price_krw;

            let buyable = match self
                .client
                .inquire_buyable_quantity(&symbol, limit_price_krw)
                .await
            {
                Ok(quantity) => quantity,
                Err(error) => {
                    let code = client_error_code(&error);
                    self.reject_leg(legs, index, code).await?;
                    self.skip_pending_legs(legs).await?;
                    self.complete_intent_notified(intent, legs, "HALTED", Some(code))
                        .await?;
                    return Ok(Some(TickOutcome::Halted));
                }
            };
            let Some(order_qty) = resolve_buy_order_quantity(planned_qty, buyable) else {
                self.reject_leg(legs, index, "BUYABLE_QUANTITY_INSUFFICIENT")
                    .await?;
                self.skip_pending_legs(legs).await?;
                self.complete_intent_notified(
                    intent,
                    legs,
                    "HALTED",
                    Some("BUYABLE_QUANTITY_INSUFFICIENT"),
                )
                .await?;
                return Ok(Some(TickOutcome::Halted));
            };
            let order_qty_i64 = i64::try_from(order_qty).map_err(|_| WorkerError::InvalidState)?;

            let control = self.store.get_control().await?;
            let current = self.store.get_intent(intent.intent_id).await?;
            if let Some(code) = self.kill_or_cancel_code(&control, &current) {
                self.skip_pending_legs(legs).await?;
                self.complete_intent_notified(intent, legs, "HALTED", Some(code))
                    .await?;
                return Ok(Some(TickOutcome::Halted));
            }

            if !is_within_krx_order_window(self.clock()) {
                return self
                    .halt_outside_market_hours(intent, legs, Some(index))
                    .await;
            }
            self.reserve_leg(legs, index, order_qty).await?;
            if self.kill_file.exists() {
                self.skip_leg(legs, index).await?;
                self.skip_pending_legs(legs).await?;
                self.complete_intent_notified(intent, legs, "HALTED", Some("KILL_SWITCH_ACTIVE"))
                    .await?;
                return Ok(Some(TickOutcome::Halted));
            }
            if !is_within_krx_order_window(self.clock()) {
                return self
                    .halt_outside_market_hours(intent, legs, Some(index))
                    .await;
            }
            match self
                .client
                .submit_order(
                    OrderSide::Buy,
                    &symbol,
                    order_qty,
                    limit_price_krw,
                    intent.execution_date,
                )
                .await
            {
                Err(VtsClientError::AmbiguousSubmission) => {
                    self.lock_unknown_leg(legs, index, "SUBMISSION_AMBIGUOUS")
                        .await?;
                    self.store
                        .set_intent_status(
                            intent.intent_id,
                            "UNKNOWN_LOCKED",
                            Some("SUBMISSION_AMBIGUOUS"),
                        )
                        .await?;
                    self.emit_intent_webhook(
                        WebhookEventKind::UnknownLocked,
                        intent,
                        legs,
                        Some("SUBMISSION_AMBIGUOUS"),
                    )
                    .await;
                    return Ok(Some(TickOutcome::UnknownLocked));
                }
                Err(error) => {
                    let code = client_error_code(&error);
                    self.reject_leg(legs, index, code).await?;
                    self.skip_pending_legs(legs).await?;
                    self.complete_intent_notified(intent, legs, "HALTED", Some(code))
                        .await?;
                    return Ok(Some(TickOutcome::Halted));
                }
                Ok(ack) => {
                    self.record_ack(legs, index, &ack).await?;
                    self.reconcile_leg_by_ack(legs, index, &ack).await?;
                    let leg = &legs[index];
                    if is_live_leg_state(&leg.state) {
                        return Ok(Some(TickOutcome::Active));
                    }
                    if leg.state != "FILLED"
                        || leg.remaining_qty > 0
                        || leg.filled_qty != order_qty_i64
                    {
                        self.skip_pending_legs(legs).await?;
                        self.complete_intent_notified(
                            intent,
                            legs,
                            "HALTED",
                            Some("BUY_PHASE_INCOMPLETE"),
                        )
                        .await?;
                        return Ok(Some(TickOutcome::Halted));
                    }
                }
            }
        }
        Ok(None)
    }

    async fn reconcile_unknown_intent(
        &self,
        intent: VtsOrderIntentRow,
        already_unknown_locked: bool,
    ) -> Result<TickOutcome, WorkerError> {
        let mut legs = self.store.list_legs_for_intent(intent.intent_id).await?;
        let records = self
            .client
            .inquire_daily_orders(intent.execution_date, intent.execution_date, None, None)
            .await?;
        let mut known: BTreeSet<BrokerOrderIdentity> = self
            .store
            .list_known_broker_order_identities(intent.execution_date)
            .await?
            .into_iter()
            .collect();
        let unknown_indices = legs
            .iter()
            .enumerate()
            .filter(|(_, leg)| leg.state == "UNKNOWN")
            .map(|(index, _)| index)
            .collect::<Vec<_>>();

        for index in unknown_indices {
            let leg = legs[index].clone();
            let side = parse_leg_side(&leg.side)?;
            let expected_order_qty = u64::try_from(expected_order_quantity(&leg)?)
                .map_err(|_| WorkerError::InvalidState)?;
            let matches = records
                .iter()
                .filter(|record| {
                    record.symbol == leg.symbol
                        && record.side == side
                        && record.order_quantity == expected_order_qty
                        && record.order_price_krw == leg.limit_price_krw
                        && !known.contains(&record.identity())
                })
                .collect::<Vec<_>>();
            if matches.len() == 1 {
                let record = matches[0];
                let update = leg_update_from_record(&leg, record, "reconciled", None)?;
                let identity = record.identity();
                self.persist_leg_update(&mut legs, index, update).await?;
                known.insert(identity);
            } else {
                let mut update = LegExecutionUpdate::from_leg(&leg);
                update.reconciliation_state = "unresolved".to_owned();
                if update.error_code.is_none() {
                    update.error_code = Some("SUBMISSION_AMBIGUOUS".to_owned());
                }
                self.persist_leg_update(&mut legs, index, update).await?;
            }
        }

        if legs.iter().all(|leg| leg.state != "UNKNOWN") {
            self.skip_pending_legs(&mut legs).await?;
            self.complete_intent_notified(
                &intent,
                &legs,
                "HALTED",
                Some("RECONCILED_MANUAL_REVIEW"),
            )
            .await?;
            Ok(TickOutcome::Reconciled)
        } else {
            let error_code = intent
                .error_code
                .as_deref()
                .or(Some("SUBMISSION_AMBIGUOUS"));
            self.store
                .set_intent_status(intent.intent_id, "UNKNOWN_LOCKED", error_code)
                .await?;
            if !already_unknown_locked {
                self.emit_intent_webhook(
                    WebhookEventKind::UnknownLocked,
                    &intent,
                    &legs,
                    error_code,
                )
                .await;
            }
            Ok(TickOutcome::UnknownLocked)
        }
    }

    async fn reconcile_active_intent(
        &self,
        intent: VtsOrderIntentRow,
    ) -> Result<TickOutcome, WorkerError> {
        let mut legs = self.store.list_legs_for_intent(intent.intent_id).await?;

        if legs.is_empty() {
            self.complete_intent_notified(&intent, &[], "HALTED", Some("CLAIM_INTERRUPTED"))
                .await?;
            return Ok(TickOutcome::Halted);
        }

        if legs.iter().any(|leg| leg.state == "UNKNOWN") {
            self.store
                .set_intent_status(
                    intent.intent_id,
                    "UNKNOWN_LOCKED",
                    Some("SUBMISSION_AMBIGUOUS"),
                )
                .await?;
            let locked = self.store.get_intent(intent.intent_id).await?;
            return self.reconcile_unknown_intent(locked, false).await;
        }

        if let Some(index) = legs
            .iter()
            .position(|leg| leg.state == "RESERVED" && leg.broker_order_no.is_none())
        {
            self.lock_unknown_leg(&mut legs, index, "SUBMISSION_AMBIGUOUS")
                .await?;
            self.store
                .set_intent_status(
                    intent.intent_id,
                    "UNKNOWN_LOCKED",
                    Some("SUBMISSION_AMBIGUOUS"),
                )
                .await?;
            self.emit_intent_webhook(
                WebhookEventKind::UnknownLocked,
                &intent,
                &legs,
                Some("SUBMISSION_AMBIGUOUS"),
            )
            .await;
            return Ok(TickOutcome::UnknownLocked);
        }

        let live_indices = legs
            .iter()
            .enumerate()
            .filter(|(_, leg)| is_live_leg_state(&leg.state))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if !live_indices.is_empty() {
            let records = self
                .client
                .inquire_daily_orders(intent.execution_date, intent.execution_date, None, None)
                .await?;
            for index in live_indices {
                let leg = legs[index].clone();
                let Some(identity) = leg.broker_identity() else {
                    continue;
                };
                if let Some(record) = records.iter().find(|record| record.identity() == identity) {
                    let update = leg_update_from_record(
                        &leg,
                        record,
                        &leg.reconciliation_state,
                        leg.error_code.clone(),
                    )?;
                    self.persist_leg_update(&mut legs, index, update).await?;
                }
            }
        }

        if legs.iter().any(|leg| is_live_leg_state(&leg.state)) {
            let control = self.store.get_control().await?;
            let current = self.store.get_intent(intent.intent_id).await?;
            if self.kill_or_cancel_code(&control, &current).is_some() {
                self.skip_pending_legs(&mut legs).await?;
            }
            return Ok(TickOutcome::Active);
        }

        let control = self.store.get_control().await?;
        let current = self.store.get_intent(intent.intent_id).await?;
        if let Some(code) = self.kill_or_cancel_code(&control, &current) {
            self.skip_pending_legs(&mut legs).await?;
            self.complete_intent_notified(&intent, &legs, "HALTED", Some(code))
                .await?;
            return Ok(TickOutcome::Halted);
        }

        if legs.iter().any(|leg| {
            leg.side == "SELL"
                && matches!(
                    leg.state.as_str(),
                    "CANCELLED" | "REJECTED" | "SKIPPED_SELL_HALT"
                )
        }) {
            self.skip_pending_legs(&mut legs).await?;
            self.complete_intent_notified(&intent, &legs, "HALTED", Some("SELL_PHASE_INCOMPLETE"))
                .await?;
            return Ok(TickOutcome::Halted);
        }

        if legs
            .iter()
            .any(|leg| leg.side == "SELL" && leg.state == "PENDING")
        {
            let outcome = self.run_sell_phase(&intent, &mut legs).await?;
            if let Some(outcome) = outcome {
                return Ok(outcome);
            }
        }

        if legs.iter().any(|leg| {
            leg.side == "BUY"
                && matches!(
                    leg.state.as_str(),
                    "CANCELLED" | "REJECTED" | "SKIPPED_SELL_HALT"
                )
        }) {
            self.skip_pending_legs(&mut legs).await?;
            self.complete_intent_notified(&intent, &legs, "HALTED", Some("BUY_PHASE_INCOMPLETE"))
                .await?;
            return Ok(TickOutcome::Halted);
        }

        if legs
            .iter()
            .any(|leg| leg.side == "BUY" && leg.state == "PENDING")
        {
            let outcome = self.run_buy_phase(&intent, &mut legs).await?;
            if let Some(outcome) = outcome {
                return Ok(outcome);
            }
        }

        if legs.iter().all(|leg| {
            leg.state == "FILLED"
                && leg.remaining_qty == 0
                && expected_order_quantity(leg).is_ok_and(|qty| leg.filled_qty == qty)
        }) {
            let _ = self.refresh_balance_snapshot().await?;
            self.complete_intent_notified(&intent, &legs, "COMPLETED", None)
                .await?;
            return Ok(TickOutcome::Completed);
        }

        self.complete_intent_notified(&intent, &legs, "HALTED", Some("REBALANCE_INCOMPLETE"))
            .await?;
        Ok(TickOutcome::Halted)
    }

    async fn refresh_balance_snapshot(&self) -> Result<Option<VtsBalanceSnapshot>, WorkerError> {
        let observed_at = self.clock().with_timezone(&Utc);
        match self.client.inquire_balance().await {
            Ok(snapshot) => {
                if snapshot.nass_amt < 0 {
                    self.store
                        .insert_account_snapshot(&NewVtsAccountSnapshot {
                            snapshot_id: Uuid::new_v4(),
                            observed_at,
                            read_state: "unavailable".to_owned(),
                            net_asset_krw: 0,
                            deposit_krw: 0,
                            holdings_json: json!([]),
                            error_code: Some("NEGATIVE_NET_ASSET".to_owned()),
                        })
                        .await?;
                    return Ok(None);
                }
                let holdings_json = JsonValue::Array(
                    snapshot
                        .holdings
                        .iter()
                        .map(|holding| {
                            json!({
                                "symbol": holding.symbol.as_str(),
                                "name": holding.name.as_str(),
                                "quantity": holding.quantity,
                                "orderable_quantity": holding.orderable_quantity,
                                "reference_price_krw": holding.reference_price_krw,
                            })
                        })
                        .collect(),
                );
                self.store
                    .insert_account_snapshot(&NewVtsAccountSnapshot {
                        snapshot_id: Uuid::new_v4(),
                        observed_at,
                        read_state: "current".to_owned(),
                        net_asset_krw: snapshot.nass_amt,
                        deposit_krw: snapshot.deposit_krw,
                        holdings_json,
                        error_code: None,
                    })
                    .await?;
                Ok(Some(snapshot))
            }
            Err(error) => {
                self.store
                    .insert_account_snapshot(&NewVtsAccountSnapshot {
                        snapshot_id: Uuid::new_v4(),
                        observed_at,
                        read_state: "unavailable".to_owned(),
                        net_asset_krw: 0,
                        deposit_krw: 0,
                        holdings_json: json!([]),
                        error_code: Some(balance_error_code(&error).to_owned()),
                    })
                    .await?;
                Ok(None)
            }
        }
    }

    async fn reserve_leg(
        &self,
        legs: &mut [VtsOrderLegRow],
        index: usize,
        order_qty: u64,
    ) -> Result<(), WorkerError> {
        let order_qty_i64 = i64::try_from(order_qty).map_err(|_| WorkerError::InvalidState)?;
        let mut update = LegExecutionUpdate::from_leg(&legs[index]);
        update.state = "RESERVED".to_owned();
        update.remaining_qty = order_qty_i64;
        self.persist_leg_update(legs, index, update).await
    }

    async fn reject_leg(
        &self,
        legs: &mut [VtsOrderLegRow],
        index: usize,
        code: &'static str,
    ) -> Result<(), WorkerError> {
        let mut update = LegExecutionUpdate::from_leg(&legs[index]);
        update.state = "REJECTED".to_owned();
        update.error_code = Some(code.to_owned());
        self.persist_leg_update(legs, index, update).await
    }

    async fn lock_unknown_leg(
        &self,
        legs: &mut [VtsOrderLegRow],
        index: usize,
        code: &'static str,
    ) -> Result<(), WorkerError> {
        let mut update = LegExecutionUpdate::from_leg(&legs[index]);
        update.state = "UNKNOWN".to_owned();
        update.reconciliation_state = "unresolved".to_owned();
        update.error_code = Some(code.to_owned());
        self.persist_leg_update(legs, index, update).await
    }

    async fn record_ack(
        &self,
        legs: &mut [VtsOrderLegRow],
        index: usize,
        ack: &BrokerOrderAck,
    ) -> Result<(), WorkerError> {
        let mut update = LegExecutionUpdate::from_leg(&legs[index]);
        update.state = "SUBMITTED".to_owned();
        update.reconciliation_state = "not_required".to_owned();
        update.broker_order_date = Some(ack.order_date);
        update.broker_branch_no = Some(ack.branch_no.clone());
        update.broker_order_no = Some(ack.order_no.clone());
        update.broker_order_time = Some(ack.order_time.clone());
        update.error_code = None;
        self.persist_leg_update(legs, index, update).await
    }

    async fn reconcile_leg_by_ack(
        &self,
        legs: &mut [VtsOrderLegRow],
        index: usize,
        ack: &BrokerOrderAck,
    ) -> Result<(), WorkerError> {
        let identity = ack.identity();
        let records = self
            .client
            .inquire_daily_orders(
                ack.order_date,
                ack.order_date,
                Some(&ack.branch_no),
                Some(&ack.order_no),
            )
            .await?;
        let leg = legs[index].clone();
        if let Some(record) = records.iter().find(|record| record.identity() == identity) {
            let update = leg_update_from_record(
                &leg,
                record,
                &leg.reconciliation_state,
                leg.error_code.clone(),
            )?;
            self.persist_leg_update(legs, index, update).await?;
        }
        Ok(())
    }

    async fn skip_leg(&self, legs: &mut [VtsOrderLegRow], index: usize) -> Result<(), WorkerError> {
        let mut update = LegExecutionUpdate::from_leg(&legs[index]);
        update.state = "SKIPPED_SELL_HALT".to_owned();
        self.persist_leg_update(legs, index, update).await
    }

    async fn skip_pending_legs(&self, legs: &mut [VtsOrderLegRow]) -> Result<(), WorkerError> {
        let pending_indices = legs
            .iter()
            .enumerate()
            .filter(|(_, leg)| leg.state == "PENDING")
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        for index in pending_indices {
            self.skip_leg(legs, index).await?;
        }
        Ok(())
    }

    async fn persist_leg_update(
        &self,
        legs: &mut [VtsOrderLegRow],
        index: usize,
        update: LegExecutionUpdate,
    ) -> Result<(), WorkerError> {
        let leg_id = legs[index].leg_id;
        self.store.update_leg_execution(leg_id, &update).await?;
        apply_leg_update(&mut legs[index], &update);
        legs[index].updated_at = self.clock().with_timezone(&Utc);
        Ok(())
    }
}

pub fn default_kst_clock() -> DateTime<FixedOffset> {
    let kst = FixedOffset::east_opt(9 * 3600).expect("valid KST offset");
    Utc::now().with_timezone(&kst)
}

fn is_live_leg_state(state: &str) -> bool {
    matches!(state, "SUBMITTED" | "OPEN" | "PARTIALLY_FILLED")
}

fn apply_leg_update(leg: &mut VtsOrderLegRow, update: &LegExecutionUpdate) {
    leg.filled_qty = update.filled_qty;
    leg.avg_fill_price_krw = update.avg_fill_price_krw.clone();
    leg.cancelled_qty = update.cancelled_qty;
    leg.remaining_qty = update.remaining_qty;
    leg.rejected_qty = update.rejected_qty;
    leg.state = update.state.clone();
    leg.reconciliation_state = update.reconciliation_state.clone();
    leg.broker_order_date = update.broker_order_date;
    leg.broker_branch_no = update.broker_branch_no.clone();
    leg.broker_order_no = update.broker_order_no.clone();
    leg.broker_order_time = update.broker_order_time.clone();
    leg.error_code = update.error_code.clone();
}

fn parse_leg_side(side: &str) -> Result<OrderSide, WorkerError> {
    match side {
        "SELL" => Ok(OrderSide::Sell),
        "BUY" => Ok(OrderSide::Buy),
        _ => Err(WorkerError::InvalidState),
    }
}

fn expected_order_quantity(leg: &VtsOrderLegRow) -> Result<i64, WorkerError> {
    if leg.planned_qty <= 0 {
        return Err(WorkerError::InvalidState);
    }
    match leg.side.as_str() {
        "SELL" => Ok(leg.planned_qty),
        "BUY" => {
            let accounted = leg
                .filled_qty
                .checked_add(leg.cancelled_qty)
                .and_then(|sum| sum.checked_add(leg.rejected_qty))
                .and_then(|sum| sum.checked_add(leg.remaining_qty))
                .ok_or(WorkerError::InvalidState)?;
            if accounted == 0 {
                Ok(leg.planned_qty)
            } else if accounted <= leg.planned_qty {
                Ok(accounted)
            } else {
                Err(WorkerError::InvalidState)
            }
        }
        _ => Err(WorkerError::InvalidState),
    }
}

fn leg_state_from_broker(
    expected_qty: i64,
    filled_qty: i64,
    cancelled_qty: i64,
    rejected_qty: i64,
    remaining_qty: i64,
) -> &'static str {
    if expected_qty > 0
        && filled_qty == expected_qty
        && remaining_qty == 0
        && cancelled_qty == 0
        && rejected_qty == 0
    {
        "FILLED"
    } else if remaining_qty == 0 && cancelled_qty > 0 {
        "CANCELLED"
    } else if remaining_qty == 0 && rejected_qty > 0 {
        "REJECTED"
    } else if filled_qty > 0 {
        "PARTIALLY_FILLED"
    } else if cancelled_qty > 0 {
        "CANCELLED"
    } else if rejected_qty > 0 {
        "REJECTED"
    } else {
        "OPEN"
    }
}

fn leg_update_from_record(
    leg: &VtsOrderLegRow,
    record: &BrokerOrderRecord,
    reconciliation_state: &str,
    error_code: Option<String>,
) -> Result<LegExecutionUpdate, WorkerError> {
    let expected_qty = expected_order_quantity(leg)?;
    let broker_order_qty =
        i64::try_from(record.order_quantity).map_err(|_| WorkerError::InvalidState)?;
    let filled_qty =
        i64::try_from(record.filled_quantity).map_err(|_| WorkerError::InvalidState)?;
    let cancelled_qty =
        i64::try_from(record.cancelled_quantity).map_err(|_| WorkerError::InvalidState)?;
    let rejected_qty =
        i64::try_from(record.rejected_quantity).map_err(|_| WorkerError::InvalidState)?;
    let remaining_qty =
        i64::try_from(record.remaining_quantity).map_err(|_| WorkerError::InvalidState)?;
    let record_accounted = filled_qty
        .checked_add(cancelled_qty)
        .and_then(|sum| sum.checked_add(rejected_qty))
        .and_then(|sum| sum.checked_add(remaining_qty))
        .ok_or(WorkerError::InvalidState)?;
    if broker_order_qty != expected_qty
        || filled_qty > expected_qty
        || record_accounted != expected_qty
    {
        return Err(WorkerError::InvalidState);
    }
    Ok(LegExecutionUpdate {
        filled_qty,
        avg_fill_price_krw: record.avg_fill_price_krw.clone(),
        cancelled_qty,
        remaining_qty,
        rejected_qty,
        state: leg_state_from_broker(
            expected_qty,
            filled_qty,
            cancelled_qty,
            rejected_qty,
            remaining_qty,
        )
        .to_owned(),
        reconciliation_state: reconciliation_state.to_owned(),
        broker_order_date: Some(record.order_date),
        broker_branch_no: Some(record.branch_no.clone()),
        broker_order_no: Some(record.order_no.clone()),
        broker_order_time: Some(record.order_time.clone()),
        error_code,
    })
}

fn client_error_code(error: &VtsClientError) -> &'static str {
    match error {
        VtsClientError::InvalidCredentials => "INVALID_CREDENTIALS",
        VtsClientError::InvalidSymbol => "INVALID_SYMBOL",
        VtsClientError::InvalidLimitPrice => "INVALID_PRICE",
        VtsClientError::InvalidQuantity => "INVALID_QUANTITY",
        VtsClientError::InvalidArgument(_) => "INVALID_ARGUMENT",
        VtsClientError::Transport(_) => "BROKER_TRANSPORT_ERROR",
        VtsClientError::HttpStatus(_) => "BROKER_HTTP_ERROR",
        VtsClientError::TokenRejected | VtsClientError::TokenMalformed => "BROKER_TOKEN_ERROR",
        VtsClientError::BrokerRejected => "BROKER_REJECTED",
        VtsClientError::MalformedResponse | VtsClientError::MissingField(_) => {
            "BROKER_MALFORMED_RESPONSE"
        }
        VtsClientError::UnexpectedContinuation | VtsClientError::PageLimitExceeded => {
            "BROKER_PAGINATION_ERROR"
        }
        VtsClientError::AmbiguousSubmission => "SUBMISSION_AMBIGUOUS",
    }
}

fn balance_error_code(error: &VtsClientError) -> &'static str {
    match error {
        VtsClientError::Transport(_) => "BALANCE_TRANSPORT_ERROR",
        VtsClientError::HttpStatus(_) => "BALANCE_HTTP_ERROR",
        VtsClientError::TokenRejected | VtsClientError::TokenMalformed => "BALANCE_TOKEN_ERROR",
        VtsClientError::MalformedResponse | VtsClientError::MissingField(_) => {
            "BALANCE_MALFORMED_RESPONSE"
        }
        VtsClientError::UnexpectedContinuation | VtsClientError::PageLimitExceeded => {
            "BALANCE_PAGINATION_ERROR"
        }
        VtsClientError::BrokerRejected => "BALANCE_REJECTED",
        VtsClientError::InvalidCredentials
        | VtsClientError::InvalidSymbol
        | VtsClientError::InvalidLimitPrice
        | VtsClientError::InvalidQuantity
        | VtsClientError::InvalidArgument(_)
        | VtsClientError::AmbiguousSubmission => "BALANCE_READ_FAILED",
    }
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

fn intent_price_config(intent: &VtsOrderIntentRow) -> Result<(VtsPriceMode, u16), VtsBlockReason> {
    let mode = match intent.price_mode.as_str() {
        "prior_close" => VtsPriceMode::PriorClose,
        "buffer_limit" => VtsPriceMode::BufferLimit,
        _ => return Err(VtsBlockReason::InvalidSignal),
    };
    let buffer =
        u16::try_from(intent.limit_buffer_bps).map_err(|_| VtsBlockReason::InvalidPrice)?;
    if buffer > 500 {
        return Err(VtsBlockReason::InvalidPrice);
    }
    Ok((mode, buffer))
}

fn balance_to_state(snapshot: &VtsBalanceSnapshot) -> Result<VtsBalanceState, &'static str> {
    let mut holdings = Vec::with_capacity(snapshot.holdings.len());
    for holding in &snapshot.holdings {
        let instrument_id =
            InstrumentId::from_krx_symbol(&holding.symbol).map_err(|_| "UNKNOWN_HOLDING_SYMBOL")?;
        holdings.push(VtsHoldingState {
            instrument_id,
            quantity: holding.quantity,
            orderable_quantity: holding.orderable_quantity,
            reference_price_krw: holding.reference_price_krw,
        });
    }
    Ok(VtsBalanceState {
        nass_amt: snapshot.nass_amt,
        holdings,
    })
}

fn parse_intent_signal(intent: &VtsOrderIntentRow) -> Option<SignalV2Input> {
    let targets = parse_targets_json(&intent.targets_json).ok()?;
    if targets.is_empty() {
        return None;
    }
    let weight_sum: u64 = targets
        .iter()
        .map(|target| u64::from(target.weight_ppm))
        .sum();
    if weight_sum > 1_000_000 {
        return None;
    }
    let cash_ppm = u32::try_from(1_000_000 - weight_sum).ok()?;
    Some(SignalV2Input {
        strategy_config_id: intent.strategy_id.clone(),
        published_run_id: intent.publication_id.to_string(),
        strategy_id: intent.strategy_id.clone(),
        strategy_version: intent.signal_source.clone(),
        target_snapshot_sha256: intent.target_snapshot_sha256.clone(),
        recommendation_as_of: TradingDate::from_naive(intent.as_of),
        execution_date: TradingDate::from_naive(intent.execution_date),
        observed_at: UtcTimestamp::from_datetime(intent.approved_at),
        cash_ppm,
        targets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use chrono::{NaiveDate, TimeZone};
    use lagrange_core::domain::{KR_ETF_CORE_INSTRUMENTS, Secret};

    use crate::kis_vts::{
        KIS_VTS_TOKEN_PATH, VtsChannel, VtsCredentials, VtsHttpMethod, VtsHttpRequest,
        VtsHttpResponse, VtsTransportError,
    };

    #[derive(Debug, Clone)]
    #[allow(dead_code)]
    struct RecordedBrokerRequest {
        method: VtsHttpMethod,
        path: String,
        tr_id: Option<String>,
        query: Vec<(String, String)>,
    }

    impl RecordedBrokerRequest {
        fn query_value(&self, key: &str) -> Option<&str> {
            self.query
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        }
    }

    #[derive(Debug, Clone)]
    #[allow(dead_code)]
    struct OrderPost {
        side_code: String,
        tr_id: String,
        symbol: String,
        quantity: u64,
        price: i64,
        body: JsonValue,
    }

    struct BrokerState {
        nass_amt: i64,
        holdings: Vec<JsonValue>,
        buyable_qty: u64,
        buyable_amt: i64,
        submit_fail: bool,
        submit_rejected: bool,
        fill_on_order: bool,
        daily_orders: Vec<JsonValue>,
        next_order_no: u32,
        requests: Vec<RecordedBrokerRequest>,
        order_posts: Vec<OrderPost>,
    }

    #[derive(Clone)]
    struct MockBroker {
        state: Arc<Mutex<BrokerState>>,
    }

    impl MockBroker {
        fn new_default() -> Self {
            Self {
                state: Arc::new(Mutex::new(BrokerState {
                    nass_amt: 10_000_000,
                    holdings: vec![json!({
                        "pdno": "114260",
                        "prdt_name": "KODEX 200",
                        "hldg_qty": "500",
                        "ord_psbl_qty": "500",
                        "prpr": "10000"
                    })],
                    buyable_qty: 100_000,
                    buyable_amt: 1_000_000_000,
                    submit_fail: false,
                    submit_rejected: false,
                    fill_on_order: true,
                    daily_orders: Vec::new(),
                    next_order_no: 1,
                    requests: Vec::new(),
                    order_posts: Vec::new(),
                })),
            }
        }

        fn set_buyable(&self, quantity: u64, amount: i64) {
            let mut state = self.state.lock().expect("lock");
            state.buyable_qty = quantity;
            state.buyable_amt = amount;
        }

        fn set_submit_fail(&self, fail: bool) {
            self.state.lock().expect("lock").submit_fail = fail;
        }

        fn set_submit_rejected(&self, rejected: bool) {
            self.state.lock().expect("lock").submit_rejected = rejected;
        }

        fn set_fill_on_order(&self, fill: bool) {
            self.state.lock().expect("lock").fill_on_order = fill;
        }

        fn set_daily_orders(&self, orders: Vec<JsonValue>) {
            self.state.lock().expect("lock").daily_orders = orders;
        }

        fn order_posts(&self) -> Vec<OrderPost> {
            self.state.lock().expect("lock").order_posts.clone()
        }

        fn requests(&self) -> Vec<RecordedBrokerRequest> {
            self.state.lock().expect("lock").requests.clone()
        }
    }

    fn token_response() -> VtsHttpResponse {
        VtsHttpResponse {
            status: 200,
            headers: Vec::new(),
            body: br#"{"access_token":"fixture-token","expires_in":86400}"#.to_vec(),
        }
    }

    fn vts_response(body: JsonValue, tr_cont: &str) -> VtsHttpResponse {
        VtsHttpResponse {
            status: 200,
            headers: vec![("tr_cont".to_owned(), tr_cont.to_owned())],
            body: body.to_string().into_bytes(),
        }
    }

    #[async_trait]
    impl VtsHttpTransport for MockBroker {
        async fn send(
            &self,
            request: VtsHttpRequest,
        ) -> Result<VtsHttpResponse, VtsTransportError> {
            let mut state = self.state.lock().expect("lock");
            state.requests.push(RecordedBrokerRequest {
                method: request.method,
                path: request.path.clone(),
                tr_id: request.header("tr_id").map(str::to_owned),
                query: request.query.clone(),
            });
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            if request.path == VtsChannel::InquireBalance.path() {
                let body = json!({
                    "rt_cd": "0",
                    "output1": state.holdings.clone(),
                    "output2": [{
                        "nass_amt": state.nass_amt.to_string(),
                        "dnca_tot_amt": "1000000"
                    }]
                });
                return Ok(vts_response(body, "D"));
            }
            if request.path == VtsChannel::InquireBuyable.path() {
                let body = json!({
                    "rt_cd": "0",
                    "output": {
                        "nrcvb_buy_qty": state.buyable_qty.to_string(),
                        "nrcvb_buy_amt": state.buyable_amt.to_string()
                    }
                });
                return Ok(vts_response(body, "D"));
            }
            if request.path == VtsChannel::InquireDailyOrders.path() {
                let branch_filter = request
                    .query
                    .iter()
                    .find(|(key, _)| key == "ORD_GNO_BRNO")
                    .map(|(_, value)| value.as_str())
                    .unwrap_or("");
                let order_filter = request
                    .query
                    .iter()
                    .find(|(key, _)| key == "ODNO")
                    .map(|(_, value)| value.as_str())
                    .unwrap_or("");
                let rows = state
                    .daily_orders
                    .iter()
                    .filter(|row| {
                        (branch_filter.is_empty()
                            || row.get("ord_gno_brno").and_then(JsonValue::as_str)
                                == Some(branch_filter))
                            && (order_filter.is_empty()
                                || row.get("odno").and_then(JsonValue::as_str)
                                    == Some(order_filter))
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                return Ok(vts_response(json!({"rt_cd": "0", "output1": rows}), "D"));
            }
            if request.path == VtsChannel::OrderCashBuy.path() {
                let tr_id = request.header("tr_id").unwrap_or_default().to_owned();
                let body: JsonValue = serde_json::from_slice(request.body.expose())
                    .map_err(|_| VtsTransportError::RequestFailed)?;
                let side_code = if tr_id == VtsChannel::OrderCashSell.tr_id() {
                    "01"
                } else {
                    "02"
                };
                let symbol = body
                    .get("PDNO")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let quantity = body
                    .get("ORD_QTY")
                    .and_then(JsonValue::as_str)
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(0);
                let price = body
                    .get("ORD_UNPR")
                    .and_then(JsonValue::as_str)
                    .and_then(|value| value.parse::<i64>().ok())
                    .unwrap_or(0);
                state.order_posts.push(OrderPost {
                    side_code: side_code.to_owned(),
                    tr_id: tr_id.clone(),
                    symbol: symbol.clone(),
                    quantity,
                    price,
                    body,
                });
                if state.submit_rejected {
                    return Ok(VtsHttpResponse {
                        status: 200,
                        headers: Vec::new(),
                        body: json!({"rt_cd": "1", "msg1": "order rejected"})
                            .to_string()
                            .into_bytes(),
                    });
                }
                if state.submit_fail {
                    return Err(VtsTransportError::RequestFailed);
                }
                let order_sequence = state.next_order_no;
                let order_no = format!("{order_sequence:010}");
                state.next_order_no += 1;
                let filled = state.fill_on_order;
                let order_row = json!({
                    "ord_dt": "20261223",
                    "ord_gno_brno": "00950",
                    "odno": order_no.as_str(),
                    "ord_tmd": "090000",
                    "pdno": symbol.as_str(),
                    "sll_buy_dvsn_cd": side_code,
                    "ord_qty": quantity.to_string(),
                    "ord_unpr": price.to_string(),
                    "tot_ccld_qty": if filled { quantity.to_string() } else { "0".to_owned() },
                    "avg_prvs": if filled { price.to_string() } else { "0".to_owned() },
                    "rmn_qty": if filled { "0".to_owned() } else { quantity.to_string() },
                    "cncl_cfrm_qty": "0",
                    "rjct_qty": "0"
                });
                state.daily_orders.push(order_row);
                return Ok(vts_response(
                    json!({
                        "rt_cd": "0",
                        "output": {
                            "KRX_FWDG_ORD_ORGNO": "00950",
                            "ODNO": order_no.as_str(),
                            "ORD_TMD": "090000"
                        }
                    }),
                    "D",
                ));
            }
            Err(VtsTransportError::ForbiddenRequest)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn daily_order_row(
        order_no: &str,
        symbol: &str,
        side_code: &str,
        quantity: u64,
        price: i64,
        filled_qty: u64,
        remaining_qty: u64,
        cancelled_qty: u64,
        rejected_qty: u64,
        order_date: &str,
    ) -> JsonValue {
        let avg_prvs = if filled_qty > 0 {
            price.to_string()
        } else {
            "0".to_owned()
        };
        json!({
            "ord_dt": order_date,
            "ord_gno_brno": "00950",
            "odno": order_no,
            "ord_tmd": "090000",
            "pdno": symbol,
            "sll_buy_dvsn_cd": side_code,
            "ord_qty": quantity.to_string(),
            "ord_unpr": price.to_string(),
            "tot_ccld_qty": filled_qty.to_string(),
            "avg_prvs": avg_prvs,
            "rmn_qty": remaining_qty.to_string(),
            "cncl_cfrm_qty": cancelled_qty.to_string(),
            "rjct_qty": rejected_qty.to_string()
        })
    }

    fn filled_daily_order(
        order_no: &str,
        symbol: &str,
        side_code: &str,
        quantity: u64,
        price: i64,
        order_date: &str,
    ) -> JsonValue {
        json!({
            "ord_dt": order_date,
            "ord_gno_brno": "00950",
            "odno": order_no,
            "ord_tmd": "090000",
            "pdno": symbol,
            "sll_buy_dvsn_cd": side_code,
            "ord_qty": quantity.to_string(),
            "ord_unpr": price.to_string(),
            "tot_ccld_qty": quantity.to_string(),
            "avg_prvs": price.to_string(),
            "rmn_qty": "0",
            "cncl_cfrm_qty": "0",
            "rjct_qty": "0"
        })
    }

    struct StoreState {
        control: VtsControlRow,
        intents: Vec<VtsOrderIntentRow>,
        legs: Vec<VtsOrderLegRow>,
        snapshots: Vec<NewVtsAccountSnapshot>,
        intent_status_history: Vec<(Uuid, String)>,
    }

    #[derive(Clone)]
    struct FakeStore {
        state: Arc<Mutex<StoreState>>,
    }

    impl FakeStore {
        fn new(control: VtsControlRow, intents: Vec<VtsOrderIntentRow>) -> Self {
            Self {
                state: Arc::new(Mutex::new(StoreState {
                    control,
                    intents,
                    legs: Vec::new(),
                    snapshots: Vec::new(),
                    intent_status_history: Vec::new(),
                })),
            }
        }

        fn control(&self) -> VtsControlRow {
            self.state.lock().expect("lock").control.clone()
        }

        fn set_cancel_requested(&self, intent_id: Uuid, cancel_requested: bool) {
            let mut state = self.state.lock().expect("lock");
            if let Some(intent) = state
                .intents
                .iter_mut()
                .find(|intent| intent.intent_id == intent_id)
            {
                intent.cancel_requested = cancel_requested;
            }
        }

        fn push_intent(&self, intent: VtsOrderIntentRow) {
            self.state.lock().expect("lock").intents.push(intent);
        }

        fn single_intent(&self) -> VtsOrderIntentRow {
            self.state.lock().expect("lock").intents[0].clone()
        }

        fn legs(&self) -> Vec<VtsOrderLegRow> {
            self.state.lock().expect("lock").legs.clone()
        }

        fn snapshots(&self) -> Vec<NewVtsAccountSnapshot> {
            self.state.lock().expect("lock").snapshots.clone()
        }

        fn intent_status_history(&self) -> Vec<(Uuid, String)> {
            self.state
                .lock()
                .expect("lock")
                .intent_status_history
                .clone()
        }
    }

    #[async_trait]
    impl VtsStore for FakeStore {
        async fn get_control(&self) -> Result<VtsControlRow, VtsDbError> {
            Ok(self.control())
        }

        async fn bind_account_fingerprint_if_absent(
            &self,
            fingerprint: &str,
        ) -> Result<bool, VtsDbError> {
            let mut state = self.state.lock().expect("lock");
            if state.control.account_fingerprint.is_none() {
                state.control.account_fingerprint = Some(fingerprint.to_owned());
                state.control.updated_at = Utc::now();
                Ok(true)
            } else {
                Ok(false)
            }
        }

        async fn mark_auto_propose_notified(
            &self,
            notified_at: DateTime<Utc>,
        ) -> Result<(), VtsDbError> {
            let mut state = self.state.lock().expect("lock");
            state.control.last_auto_propose_notified_at = Some(notified_at);
            Ok(())
        }

        async fn insert_account_snapshot(
            &self,
            snapshot: &NewVtsAccountSnapshot,
        ) -> Result<(), VtsDbError> {
            self.state
                .lock()
                .expect("lock")
                .snapshots
                .push(snapshot.clone());
            Ok(())
        }

        async fn find_active_intent(&self) -> Result<Option<VtsOrderIntentRow>, VtsDbError> {
            let state = self.state.lock().expect("lock");
            Ok(state
                .intents
                .iter()
                .find(|intent| {
                    matches!(
                        intent.status.as_str(),
                        "CLAIMED" | "SELLING" | "BUYING" | "UNKNOWN_LOCKED"
                    )
                })
                .cloned())
        }

        async fn get_intent(&self, intent_id: Uuid) -> Result<VtsOrderIntentRow, VtsDbError> {
            let state = self.state.lock().expect("lock");
            state
                .intents
                .iter()
                .find(|intent| intent.intent_id == intent_id)
                .cloned()
                .ok_or(VtsDbError::InvalidRow)
        }

        async fn claim_next_approved_intent(
            &self,
            execution_date: NaiveDate,
        ) -> Result<Option<VtsOrderIntentRow>, VtsDbError> {
            let mut state = self.state.lock().expect("lock");
            if state.intents.iter().any(|intent| {
                matches!(
                    intent.status.as_str(),
                    "CLAIMED" | "SELLING" | "BUYING" | "UNKNOWN_LOCKED"
                )
            }) {
                return Ok(None);
            }
            let candidate_id = state
                .intents
                .iter()
                .filter(|intent| {
                    intent.status == "APPROVED"
                        && !intent.cancel_requested
                        && intent.execution_date == execution_date
                })
                .min_by(|left, right| {
                    left.approved_at
                        .cmp(&right.approved_at)
                        .then_with(|| left.intent_id.cmp(&right.intent_id))
                })
                .map(|intent| intent.intent_id);
            let Some(intent_id) = candidate_id else {
                return Ok(None);
            };
            let intent = state
                .intents
                .iter_mut()
                .find(|intent| intent.intent_id == intent_id)
                .expect("intent exists");
            intent.status = "CLAIMED".to_owned();
            intent.claimed_at = Some(Utc::now());
            Ok(Some(intent.clone()))
        }

        async fn set_intent_status(
            &self,
            intent_id: Uuid,
            status: &str,
            error_code: Option<&str>,
        ) -> Result<(), VtsDbError> {
            let mut state = self.state.lock().expect("lock");
            let intent = state
                .intents
                .iter_mut()
                .find(|intent| intent.intent_id == intent_id)
                .ok_or(VtsDbError::InvalidRow)?;
            intent.status = status.to_owned();
            intent.error_code = error_code.map(str::to_owned);
            state
                .intent_status_history
                .push((intent_id, status.to_owned()));
            Ok(())
        }

        async fn complete_intent(
            &self,
            intent_id: Uuid,
            status: &str,
            error_code: Option<&str>,
        ) -> Result<(), VtsDbError> {
            let mut state = self.state.lock().expect("lock");
            let intent = state
                .intents
                .iter_mut()
                .find(|intent| intent.intent_id == intent_id)
                .ok_or(VtsDbError::InvalidRow)?;
            intent.status = status.to_owned();
            intent.error_code = error_code.map(str::to_owned);
            intent.completed_at = Some(Utc::now());
            state
                .intent_status_history
                .push((intent_id, status.to_owned()));
            Ok(())
        }

        async fn list_legs_for_intent(
            &self,
            intent_id: Uuid,
        ) -> Result<Vec<VtsOrderLegRow>, VtsDbError> {
            let state = self.state.lock().expect("lock");
            let mut legs = state
                .legs
                .iter()
                .filter(|leg| leg.intent_id == intent_id)
                .cloned()
                .collect::<Vec<_>>();
            legs.sort_by_key(|leg| leg.sequence_no);
            Ok(legs)
        }

        async fn insert_leg(&self, leg: &NewVtsOrderLeg) -> Result<VtsOrderLegRow, VtsDbError> {
            let row = VtsOrderLegRow {
                leg_id: leg.leg_id,
                intent_id: leg.intent_id,
                sequence_no: leg.sequence_no,
                side: leg.side.as_str().to_owned(),
                symbol: leg.symbol.clone(),
                planned_qty: leg.planned_qty,
                limit_price_krw: leg.limit_price_krw,
                filled_qty: 0,
                avg_fill_price_krw: None,
                cancelled_qty: 0,
                remaining_qty: leg.planned_qty,
                rejected_qty: 0,
                state: "PENDING".to_owned(),
                reconciliation_state: "not_required".to_owned(),
                broker_order_date: None,
                broker_branch_no: None,
                broker_order_no: None,
                broker_order_time: None,
                error_code: None,
                updated_at: Utc::now(),
            };
            self.state.lock().expect("lock").legs.push(row.clone());
            Ok(row)
        }

        async fn update_leg_execution(
            &self,
            leg_id: Uuid,
            update: &LegExecutionUpdate,
        ) -> Result<(), VtsDbError> {
            let mut state = self.state.lock().expect("lock");
            let leg = state
                .legs
                .iter_mut()
                .find(|leg| leg.leg_id == leg_id)
                .ok_or(VtsDbError::InvalidRow)?;
            apply_leg_update(leg, update);
            leg.updated_at = Utc::now();
            Ok(())
        }

        async fn count_daily_submitted_legs(
            &self,
            execution_date: NaiveDate,
        ) -> Result<usize, VtsDbError> {
            let state = self.state.lock().expect("lock");
            let intent_ids = state
                .intents
                .iter()
                .filter(|intent| intent.execution_date == execution_date)
                .map(|intent| intent.intent_id)
                .collect::<BTreeSet<_>>();
            Ok(state
                .legs
                .iter()
                .filter(|leg| {
                    intent_ids.contains(&leg.intent_id)
                        && leg.state != "PENDING"
                        && leg.state != "SKIPPED_SELL_HALT"
                })
                .count())
        }

        async fn list_known_broker_order_identities(
            &self,
            order_date: NaiveDate,
        ) -> Result<Vec<BrokerOrderIdentity>, VtsDbError> {
            let state = self.state.lock().expect("lock");
            let mut identities = Vec::new();
            for leg in &state.legs {
                if let Some(identity) = leg.broker_identity()
                    && identity.order_date == order_date
                {
                    identities.push(identity);
                }
            }
            Ok(identities)
        }
    }

    fn test_date() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 23).expect("date")
    }

    fn control_row(kill_switch: bool, fingerprint: Option<String>) -> VtsControlRow {
        VtsControlRow {
            id: 1,
            kill_switch,
            account_fingerprint: fingerprint,
            price_mode: "prior_close".to_owned(),
            limit_buffer_bps: 0,
            min_dispersed_nav_krw: 5_000_000,
            max_concentrated_positions: 3,
            max_account_nav_krw: None,
            max_single_order_krw: None,
            max_daily_turnover_bps: None,
            max_daily_orders: None,
            max_reference_gap_bps: None,
            active_strategy_id: "equal_weight".to_owned(),
            allowed_symbols_json: JsonValue::Array(
                KR_ETF_CORE_INSTRUMENTS
                    .iter()
                    .map(|symbol| json!(symbol))
                    .collect(),
            ),
            execution_mode: "MANUAL_OTP".to_owned(),
            last_auto_propose_date: None,
            last_auto_propose_outcome: None,
            last_auto_propose_at: None,
            last_auto_propose_notified_at: None,
            updated_at: Utc::now(),
        }
    }

    fn fixture_credentials(cano: &str) -> VtsCredentials {
        VtsCredentials::new(
            Secret::new("fixture-app-key".to_owned()),
            Secret::new("fixture-app-secret".to_owned()),
            Secret::new(cano.to_owned()),
            Secret::new("01".to_owned()),
        )
        .expect("valid credentials")
    }

    fn fingerprint(cano: &str) -> String {
        fixture_credentials(cano).fingerprint().as_str().to_owned()
    }

    fn intent_targets_json() -> JsonValue {
        let targets = KR_ETF_CORE_INSTRUMENTS
            .iter()
            .map(|canonical| {
                let instrument_id = InstrumentId::parse(canonical).expect("instrument");
                let weight = if instrument_id.symbol() == "069500" {
                    1_000_000
                } else {
                    0
                };
                json!({
                    "instrument_id": canonical,
                    "target_weight_ppm": weight,
                    "close_krw": 10_000
                })
            })
            .collect::<Vec<_>>();
        JsonValue::Array(targets)
    }

    fn approved_intent(execution_date: NaiveDate) -> VtsOrderIntentRow {
        VtsOrderIntentRow {
            intent_id: Uuid::new_v4(),
            publication_id: Uuid::new_v4(),
            strategy_id: "equal_weight".to_owned(),
            signal_source: "RULE_ENGINE".to_owned(),
            approval_mode: "MANUAL_OTP".to_owned(),
            allowed_universe_sha256: None,
            as_of: execution_date.pred_opt().unwrap_or(execution_date),
            execution_date,
            target_snapshot_sha256: format!("sha256:{}", "0".repeat(64)),
            targets_json: intent_targets_json(),
            price_mode: "prior_close".to_owned(),
            limit_buffer_bps: 0,
            status: "APPROVED".to_owned(),
            cancel_requested: false,
            approved_at: Utc::now(),
            claimed_at: None,
            completed_at: None,
            error_code: None,
        }
    }

    fn buy_only_intent(execution_date: NaiveDate) -> VtsOrderIntentRow {
        let mut intent = approved_intent(execution_date);
        intent.targets_json = JsonValue::Array(
            KR_ETF_CORE_INSTRUMENTS
                .iter()
                .map(|canonical| {
                    let instrument_id = InstrumentId::parse(canonical).expect("instrument");
                    let is_buy_target = instrument_id.symbol() == "069500";
                    json!({
                        "instrument_id": canonical,
                        "target_weight_ppm": if is_buy_target { 1_000_000 } else { 0 },
                        "close_krw": if is_buy_target { 82_110 } else { 10_000 }
                    })
                })
                .collect(),
        );
        intent
    }

    fn configure_trimmed_buy_broker(broker: &MockBroker, buyable_amt: i64) {
        let mut state = broker.state.lock().expect("lock");
        state.nass_amt = 3_300_000;
        state.holdings = Vec::new();
        state.buyable_qty = 32;
        state.buyable_amt = buyable_amt;
    }

    fn kst_datetime(
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
    ) -> DateTime<FixedOffset> {
        let kst = FixedOffset::east_opt(9 * 3600).expect("kst");
        kst.with_ymd_and_hms(year, month, day, hour, minute, second)
            .single()
            .expect("timestamp")
    }

    fn make_worker_at(
        broker: MockBroker,
        store: FakeStore,
        kill_file: PathBuf,
        cano: &str,
        now_kst: DateTime<FixedOffset>,
    ) -> VtsWorker<MockBroker, FakeStore> {
        let client =
            KisVtsClient::with_min_interval(broker, fixture_credentials(cano), Duration::ZERO);
        let clock: KstClock = Arc::new(move || now_kst);
        VtsWorker::with_clock(client, store, kill_file, clock)
    }

    fn make_worker(
        broker: MockBroker,
        store: FakeStore,
        kill_file: PathBuf,
        cano: &str,
    ) -> VtsWorker<MockBroker, FakeStore> {
        make_worker_at(
            broker,
            store,
            kill_file,
            cano,
            kst_datetime(2026, 12, 23, 9, 0, 0),
        )
    }

    fn make_worker_at_with_webhook<W: WebhookTransport>(
        broker: MockBroker,
        store: FakeStore,
        kill_file: PathBuf,
        cano: &str,
        now_kst: DateTime<FixedOffset>,
        webhook: WebhookNotifier<W>,
    ) -> VtsWorker<MockBroker, FakeStore, W> {
        let client =
            KisVtsClient::with_min_interval(broker, fixture_credentials(cano), Duration::ZERO);
        let clock: KstClock = Arc::new(move || now_kst);
        VtsWorker::with_clock_and_webhook(client, store, kill_file, clock, webhook)
    }

    #[derive(Clone, Default)]
    struct RecordingWebhook {
        sent: Arc<Mutex<Vec<JsonValue>>>,
        fail: bool,
    }

    impl RecordingWebhook {
        fn failing() -> Self {
            Self {
                sent: Arc::new(Mutex::new(Vec::new())),
                fail: true,
            }
        }

        fn sent(&self) -> Vec<JsonValue> {
            self.sent.lock().expect("lock").clone()
        }
    }

    #[async_trait]
    impl WebhookTransport for RecordingWebhook {
        async fn send(&self, _url: &Secret<String>, body: &[u8]) -> Result<(), &'static str> {
            if self.fail {
                return Err("WEBHOOK_SEND_FAILED");
            }
            let value: JsonValue = serde_json::from_slice(body).map_err(|_| "WEBHOOK_JSON")?;
            self.sent.lock().expect("lock").push(value);
            Ok(())
        }
    }

    #[tokio::test]
    async fn account_fingerprint_binds_first_boot_and_mismatch_blocks_orders() {
        let temp = tempfile::tempdir().expect("tempdir");
        let expected = fingerprint("50123456");
        let store = FakeStore::new(control_row(false, None), Vec::new());
        let worker = make_worker(
            MockBroker::new_default(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );
        worker.verify_account_binding().await.expect("bind");
        assert_eq!(
            store.control().account_fingerprint.as_deref(),
            Some(expected.as_str())
        );
        worker
            .verify_account_binding()
            .await
            .expect("idempotent bind");

        let intent = approved_intent(test_date());
        let intent_id = intent.intent_id;
        let broker = MockBroker::new_default();
        let store = FakeStore::new(control_row(false, Some(expected)), vec![intent]);
        let mismatch_worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123457",
        );
        let error = mismatch_worker
            .run_tick()
            .await
            .expect_err("fingerprint mismatch fails closed");
        assert!(matches!(error, WorkerError::AccountFingerprintMismatch));
        assert!(broker.order_posts().is_empty());
        let stored = store
            .state
            .lock()
            .expect("lock")
            .intents
            .iter()
            .find(|row| row.intent_id == intent_id)
            .cloned()
            .expect("intent");
        assert_eq!(stored.status, "APPROVED");
    }

    #[tokio::test]
    async fn kill_switch_and_kill_file_prevent_any_order_post() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let date = test_date();

        let broker = MockBroker::new_default();
        let store = FakeStore::new(
            control_row(true, Some(bound.clone())),
            vec![approved_intent(date)],
        );
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::IdleKilled);
        assert!(broker.order_posts().is_empty());
        assert_eq!(store.single_intent().status, "APPROVED");

        let broker = MockBroker::new_default();
        let store = FakeStore::new(control_row(false, Some(bound)), vec![approved_intent(date)]);
        let kill_file = temp.path().join("executor.kill");
        std::fs::write(&kill_file, b"stop").expect("kill file");
        let worker = make_worker(broker.clone(), store.clone(), kill_file, "50123456");
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::IdleKilled);
        assert!(broker.order_posts().is_empty());
        assert_eq!(store.single_intent().status, "APPROVED");
    }

    #[tokio::test]
    async fn sells_execute_before_buys_and_completed_intent_marks_all_filled() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        let store = FakeStore::new(
            control_row(false, Some(bound)),
            vec![approved_intent(test_date())],
        );
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Completed);

        let posts = broker.order_posts();
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].side_code, "01");
        assert_eq!(posts[0].tr_id, "VTTC0011U");
        assert_eq!(posts[0].symbol, "114260");
        assert_eq!(posts[0].quantity, 500);
        assert_eq!(posts[0].price, 10_000);
        assert_eq!(
            posts[0].body.get("SLL_TYPE").and_then(JsonValue::as_str),
            Some("01")
        );
        assert_eq!(posts[1].side_code, "02");
        assert_eq!(posts[1].tr_id, "VTTC0012U");
        assert_eq!(posts[1].symbol, "069500");
        assert_eq!(posts[1].quantity, 1_000);
        assert_eq!(posts[1].price, 10_000);
        assert!(posts[1].body.get("SLL_TYPE").is_none());

        let intent = store.single_intent();
        assert_eq!(intent.status, "COMPLETED");
        assert!(intent.completed_at.is_some());
        assert!(intent.error_code.is_none());

        let legs = store.legs();
        assert_eq!(legs.len(), 2);
        assert!(legs.iter().all(|leg| leg.state == "FILLED"));
        assert!(legs.iter().all(|leg| leg.filled_qty == leg.planned_qty));
        assert!(legs.iter().all(|leg| leg.remaining_qty == 0));
        assert!(legs.iter().all(|leg| leg.avg_fill_price_krw.is_some()));
        assert!(legs.iter().all(|leg| {
            leg.broker_order_no
                .as_deref()
                .is_some_and(|order_no| order_no.len() == 10)
        }));

        let snapshots = store.snapshots();
        assert!(snapshots.len() >= 2);
        assert!(
            snapshots
                .iter()
                .all(|snapshot| snapshot.read_state == "current")
        );
        let holdings = snapshots[0].holdings_json.as_array().expect("holdings");
        assert_eq!(holdings[0]["symbol"].as_str(), Some("114260"));
        assert_eq!(holdings[0]["quantity"].as_u64(), Some(500));
        assert_eq!(holdings[0]["orderable_quantity"].as_u64(), Some(500));
        assert_eq!(holdings[0]["reference_price_krw"].as_i64(), Some(10_000));
        assert!(holdings[0].get("name").is_some());
    }

    #[tokio::test]
    async fn incomplete_sell_phase_halts_all_buys_as_skipped() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        broker.set_fill_on_order(false);
        let store = FakeStore::new(
            control_row(false, Some(bound)),
            vec![approved_intent(test_date())],
        );
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Active);

        let posts = broker.order_posts();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].side_code, "01");

        let legs = store.legs();
        assert_eq!(legs.len(), 2);
        assert_eq!(legs[0].state, "OPEN");
        assert_eq!(legs[0].filled_qty, 0);
        assert_eq!(legs[0].remaining_qty, 500);
        assert_eq!(legs[1].state, "PENDING");
        let intent = store.single_intent();
        assert_eq!(intent.status, "SELLING");
        assert!(intent.completed_at.is_none());

        broker.set_daily_orders(vec![daily_order_row(
            "0000000001",
            "114260",
            "01",
            500,
            10_000,
            0,
            0,
            500,
            0,
            "20261223",
        )]);
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Halted);
        assert_eq!(broker.order_posts().len(), 1);

        let legs = store.legs();
        assert_eq!(legs.len(), 2);
        assert_eq!(legs[0].state, "CANCELLED");
        assert_eq!(legs[0].cancelled_qty, 500);
        assert_eq!(legs[1].state, "SKIPPED_SELL_HALT");

        let intent = store.single_intent();
        assert_eq!(intent.status, "HALTED");
        assert_eq!(intent.error_code.as_deref(), Some("SELL_PHASE_INCOMPLETE"));
        assert!(intent.completed_at.is_some());
    }

    #[tokio::test]
    async fn open_sell_leg_resumes_buy_phase_when_filled_on_later_tick() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        broker.set_fill_on_order(false);
        let store = FakeStore::new(
            control_row(false, Some(bound)),
            vec![approved_intent(test_date())],
        );
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Active);
        assert_eq!(broker.order_posts().len(), 1);
        assert_eq!(store.single_intent().status, "SELLING");
        assert_eq!(store.legs()[0].state, "OPEN");

        broker.set_fill_on_order(true);
        broker.set_daily_orders(vec![daily_order_row(
            "0000000001",
            "114260",
            "01",
            500,
            10_000,
            500,
            0,
            0,
            0,
            "20261223",
        )]);
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Completed);

        let posts = broker.order_posts();
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].side_code, "01");
        assert_eq!(posts[1].side_code, "02");
        assert_eq!(posts[1].symbol, "069500");

        let legs = store.legs();
        assert!(legs.iter().all(|leg| leg.state == "FILLED"));
        let intent = store.single_intent();
        assert_eq!(intent.status, "COMPLETED");
        assert!(intent.error_code.is_none());
        assert!(intent.completed_at.is_some());
    }

    #[tokio::test]
    async fn active_intent_with_unknown_leg_promotes_to_unknown_locked_and_reconciles() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        broker.set_daily_orders(vec![daily_order_row(
            "0000000001",
            "114260",
            "01",
            500,
            10_000,
            500,
            0,
            0,
            0,
            "20261223",
        )]);
        let mut intent = approved_intent(test_date());
        intent.status = "SELLING".to_owned();
        intent.claimed_at = Some(Utc::now());
        let intent_id = intent.intent_id;
        let store = FakeStore::new(control_row(false, Some(bound)), vec![intent]);
        let sell_leg = store
            .insert_leg(&NewVtsOrderLeg {
                leg_id: Uuid::new_v4(),
                intent_id,
                sequence_no: 0,
                side: OrderSide::Sell,
                symbol: "114260".to_owned(),
                planned_qty: 500,
                limit_price_krw: 10_000,
            })
            .await
            .expect("sell leg");
        store
            .insert_leg(&NewVtsOrderLeg {
                leg_id: Uuid::new_v4(),
                intent_id,
                sequence_no: 1,
                side: OrderSide::Buy,
                symbol: "069500".to_owned(),
                planned_qty: 1_000,
                limit_price_krw: 10_000,
            })
            .await
            .expect("buy leg");
        let mut unknown_update = LegExecutionUpdate::from_leg(&sell_leg);
        unknown_update.state = "UNKNOWN".to_owned();
        unknown_update.reconciliation_state = "unresolved".to_owned();
        unknown_update.error_code = Some("SUBMISSION_AMBIGUOUS".to_owned());
        store
            .update_leg_execution(sell_leg.leg_id, &unknown_update)
            .await
            .expect("lock unknown");

        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Reconciled);
        assert!(broker.order_posts().is_empty());

        let legs = store.legs();
        assert_eq!(legs[0].state, "FILLED");
        assert_eq!(legs[0].reconciliation_state, "reconciled");
        assert_eq!(legs[0].broker_order_no.as_deref(), Some("0000000001"));
        assert_eq!(legs[1].state, "SKIPPED_SELL_HALT");
        let intent = store.single_intent();
        assert_eq!(intent.status, "HALTED");
        assert_eq!(
            intent.error_code.as_deref(),
            Some("RECONCILED_MANUAL_REVIEW")
        );
        assert!(intent.completed_at.is_some());
    }

    #[tokio::test]
    async fn broker_rejected_order_halts_without_unknown_lock() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        broker.set_submit_rejected(true);
        let store = FakeStore::new(
            control_row(false, Some(bound)),
            vec![approved_intent(test_date())],
        );
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Halted);
        assert_eq!(broker.order_posts().len(), 1);

        let legs = store.legs();
        assert_eq!(legs[0].state, "REJECTED");
        assert_eq!(legs[0].error_code.as_deref(), Some("BROKER_REJECTED"));
        assert_eq!(legs[1].state, "SKIPPED_SELL_HALT");
        assert!(!legs.iter().any(|leg| leg.state == "UNKNOWN"));
        let intent = store.single_intent();
        assert_eq!(intent.status, "HALTED");
        assert_eq!(intent.error_code.as_deref(), Some("BROKER_REJECTED"));
        assert!(intent.completed_at.is_some());
    }

    #[test]
    fn resolve_buy_order_quantity_allows_small_cash_trims_only() {
        assert_eq!(resolve_buy_order_quantity(0, 0), None);
        assert_eq!(resolve_buy_order_quantity(40, 0), None);
        assert_eq!(resolve_buy_order_quantity(40, 40), Some(40));
        assert_eq!(resolve_buy_order_quantity(40, 41), Some(40));
        assert_eq!(resolve_buy_order_quantity(40, 39), Some(39));
        assert_eq!(resolve_buy_order_quantity(40, 38), Some(38));
        assert_eq!(resolve_buy_order_quantity(40, 37), None);
        assert_eq!(resolve_buy_order_quantity(3, 2), Some(2));
        assert_eq!(resolve_buy_order_quantity(2, 1), Some(1));
        assert_eq!(resolve_buy_order_quantity(1_000, 500), None);
    }

    #[test]
    fn leg_state_from_broker_maps_terminal_partial_cancel_and_reject() {
        assert_eq!(leg_state_from_broker(2, 2, 0, 0, 0), "FILLED");
        assert_eq!(leg_state_from_broker(2, 1, 1, 0, 0), "CANCELLED");
        assert_eq!(leg_state_from_broker(2, 1, 0, 1, 0), "REJECTED");
        assert_eq!(leg_state_from_broker(2, 1, 0, 0, 1), "PARTIALLY_FILLED");
        assert_eq!(leg_state_from_broker(2, 0, 1, 0, 1), "CANCELLED");
        assert_eq!(leg_state_from_broker(2, 0, 0, 1, 1), "REJECTED");
        assert_eq!(leg_state_from_broker(2, 0, 0, 0, 2), "OPEN");
    }

    #[test]
    fn leg_update_rejects_out_of_range_or_mismatched_broker_order_quantity() {
        fn leg_row(side: &str, planned_qty: i64, remaining_qty: i64) -> VtsOrderLegRow {
            VtsOrderLegRow {
                leg_id: Uuid::new_v4(),
                intent_id: Uuid::new_v4(),
                sequence_no: 0,
                side: side.to_owned(),
                symbol: "069500".to_owned(),
                planned_qty,
                limit_price_krw: 82_110,
                filled_qty: 0,
                avg_fill_price_krw: None,
                cancelled_qty: 0,
                remaining_qty,
                rejected_qty: 0,
                state: "SUBMITTED".to_owned(),
                reconciliation_state: "not_required".to_owned(),
                broker_order_date: None,
                broker_branch_no: None,
                broker_order_no: None,
                broker_order_time: None,
                error_code: None,
                updated_at: Utc::now(),
            }
        }

        fn broker_record(
            order_qty: u64,
            filled: u64,
            remaining: u64,
            cancelled: u64,
            rejected: u64,
        ) -> BrokerOrderRecord {
            BrokerOrderRecord {
                order_date: test_date(),
                branch_no: "00950".to_owned(),
                order_no: "0000000001".to_owned(),
                order_time: "090000".to_owned(),
                symbol: "069500".to_owned(),
                side: OrderSide::Buy,
                order_quantity: order_qty,
                order_price_krw: 82_110,
                filled_quantity: filled,
                avg_fill_price_krw: None,
                remaining_quantity: remaining,
                cancelled_quantity: cancelled,
                rejected_quantity: rejected,
            }
        }

        let full_leg = leg_row("BUY", 40, 40);
        assert!(matches!(
            leg_update_from_record(
                &full_leg,
                &broker_record(0, 0, 40, 0, 0),
                "reconciled",
                None
            ),
            Err(WorkerError::InvalidState)
        ));
        assert!(matches!(
            leg_update_from_record(
                &full_leg,
                &broker_record(50, 0, 40, 0, 0),
                "reconciled",
                None
            ),
            Err(WorkerError::InvalidState)
        ));

        let trimmed_leg = leg_row("BUY", 40, 39);
        assert_eq!(expected_order_quantity(&trimmed_leg).expect("expected"), 39);
        assert!(matches!(
            leg_update_from_record(
                &trimmed_leg,
                &broker_record(40, 39, 0, 0, 0),
                "reconciled",
                None
            ),
            Err(WorkerError::InvalidState)
        ));
        assert!(matches!(
            leg_update_from_record(
                &trimmed_leg,
                &broker_record(38, 38, 0, 0, 0),
                "reconciled",
                None
            ),
            Err(WorkerError::InvalidState)
        ));
        assert!(matches!(
            leg_update_from_record(
                &trimmed_leg,
                &broker_record(39, 10, 0, 0, 0),
                "reconciled",
                None
            ),
            Err(WorkerError::InvalidState)
        ));

        let mut partial_leg = leg_row("BUY", 40, 39);
        assert_eq!(expected_order_quantity(&partial_leg).expect("expected"), 39);
        let tick_one = leg_update_from_record(
            &partial_leg,
            &broker_record(39, 10, 29, 0, 0),
            "reconciled",
            None,
        )
        .expect("first partial tick");
        assert_eq!(tick_one.state, "PARTIALLY_FILLED");
        assert_eq!(tick_one.filled_qty, 10);
        assert_eq!(tick_one.remaining_qty, 29);
        apply_leg_update(&mut partial_leg, &tick_one);
        assert_eq!(expected_order_quantity(&partial_leg).expect("expected"), 39);

        let tick_two = leg_update_from_record(
            &partial_leg,
            &broker_record(39, 39, 0, 0, 0),
            "reconciled",
            None,
        )
        .expect("final tick");
        assert_eq!(tick_two.state, "FILLED");
        assert_eq!(tick_two.filled_qty, 39);
        assert_eq!(tick_two.remaining_qty, 0);
        apply_leg_update(&mut partial_leg, &tick_two);
        assert_eq!(partial_leg.state, "FILLED");
        assert_eq!(partial_leg.filled_qty, 39);
        assert_eq!(expected_order_quantity(&partial_leg).expect("expected"), 39);
    }

    #[tokio::test]
    async fn insufficient_buyable_quantity_halts_buy_leg() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        broker.set_buyable(100_000, 5_000_000);
        let store = FakeStore::new(
            control_row(false, Some(bound)),
            vec![approved_intent(test_date())],
        );
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Halted);

        let posts = broker.order_posts();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].side_code, "01");

        let buyable_request = broker
            .requests()
            .into_iter()
            .find(|request| request.tr_id.as_deref() == Some("VTTC8908R"))
            .expect("buyable request");
        assert_eq!(buyable_request.query_value("PDNO"), Some("069500"));
        assert_eq!(buyable_request.query_value("ORD_UNPR"), Some(""));
        assert_eq!(buyable_request.query_value("ORD_DVSN"), Some("01"));
        assert_eq!(
            buyable_request.query_value("CMA_EVLU_AMT_ICLD_YN"),
            Some("N")
        );
        assert_eq!(buyable_request.query_value("OVRS_ICLD_YN"), Some("N"));

        let legs = store.legs();
        assert_eq!(legs.len(), 2);
        assert_eq!(legs[0].state, "FILLED");
        assert_eq!(legs[1].state, "REJECTED");
        assert_eq!(
            legs[1].error_code.as_deref(),
            Some("BUYABLE_QUANTITY_INSUFFICIENT")
        );

        let intent = store.single_intent();
        assert_eq!(intent.status, "HALTED");
        assert_eq!(
            intent.error_code.as_deref(),
            Some("BUYABLE_QUANTITY_INSUFFICIENT")
        );
        assert!(intent.completed_at.is_some());
    }

    #[tokio::test]
    async fn trimmed_buy_leg_fills_and_completes_intent_including_later_tick_reconciliation() {
        for immediate_fill in [true, false] {
            let temp = tempfile::tempdir().expect("tempdir");
            let bound = fingerprint("50123456");
            let broker = MockBroker::new_default();
            configure_trimmed_buy_broker(&broker, 3_250_000);
            broker.set_fill_on_order(immediate_fill);
            let store = FakeStore::new(
                control_row(false, Some(bound)),
                vec![buy_only_intent(test_date())],
            );
            let worker = make_worker(
                broker.clone(),
                store.clone(),
                temp.path().join("missing.kill"),
                "50123456",
            );

            let outcome = worker.run_tick().await.expect("tick");
            let posts = broker.order_posts();
            assert_eq!(posts.len(), 1);
            assert_eq!(posts[0].side_code, "02");
            assert_eq!(posts[0].symbol, "069500");
            assert_eq!(posts[0].quantity, 39);
            assert_eq!(posts[0].price, 82_110);

            if immediate_fill {
                assert_eq!(outcome, TickOutcome::Completed);
                let legs = store.legs();
                assert_eq!(legs[0].state, "FILLED");
                assert_eq!(legs[0].filled_qty, 39);
                assert_eq!(legs[0].remaining_qty, 0);
            } else {
                assert_eq!(outcome, TickOutcome::Active);
                let legs = store.legs();
                assert_eq!(legs[0].state, "OPEN");
                assert_eq!(legs[0].filled_qty, 0);
                assert_eq!(legs[0].remaining_qty, 39);
                assert_eq!(store.single_intent().status, "BUYING");

                broker.set_daily_orders(vec![filled_daily_order(
                    "0000000001",
                    "069500",
                    "02",
                    39,
                    82_110,
                    "20261223",
                )]);
                let outcome = worker.run_tick().await.expect("tick");
                assert_eq!(outcome, TickOutcome::Completed);
                let legs = store.legs();
                assert_eq!(legs[0].state, "FILLED");
                assert_eq!(legs[0].filled_qty, 39);
                assert_eq!(legs[0].remaining_qty, 0);
            }

            let intent = store.single_intent();
            assert_eq!(intent.status, "COMPLETED");
            assert!(intent.error_code.is_none());
            assert!(intent.completed_at.is_some());
            assert_eq!(broker.order_posts().len(), 1);
        }
    }

    #[tokio::test]
    async fn trimmed_buy_leg_ambiguous_submission_reconciles_unknown_locked_by_submitted_qty() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        configure_trimmed_buy_broker(&broker, 3_250_000);
        broker.set_submit_fail(true);
        let store = FakeStore::new(
            control_row(false, Some(bound)),
            vec![buy_only_intent(test_date())],
        );
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );

        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::UnknownLocked);
        let posts = broker.order_posts();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].quantity, 39);
        assert_eq!(posts[0].price, 82_110);

        let legs = store.legs();
        assert_eq!(legs.len(), 1);
        assert_eq!(legs[0].planned_qty, 40);
        assert_eq!(legs[0].state, "UNKNOWN");
        assert_eq!(legs[0].remaining_qty, 39);
        assert_eq!(legs[0].reconciliation_state, "unresolved");
        assert_eq!(legs[0].error_code.as_deref(), Some("SUBMISSION_AMBIGUOUS"));
        let intent = store.single_intent();
        assert_eq!(intent.status, "UNKNOWN_LOCKED");
        assert_eq!(intent.error_code.as_deref(), Some("SUBMISSION_AMBIGUOUS"));
        assert!(intent.completed_at.is_none());

        broker.set_daily_orders(vec![filled_daily_order(
            "0000000001",
            "069500",
            "02",
            39,
            82_110,
            "20261223",
        )]);
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Reconciled);
        assert_eq!(broker.order_posts().len(), 1);
        let legs = store.legs();
        assert_eq!(legs[0].state, "FILLED");
        assert_eq!(legs[0].reconciliation_state, "reconciled");
        assert_eq!(legs[0].filled_qty, 39);
        assert_eq!(legs[0].remaining_qty, 0);
        assert_eq!(legs[0].broker_order_no.as_deref(), Some("0000000001"));
        let intent = store.single_intent();
        assert_eq!(intent.status, "HALTED");
        assert_eq!(
            intent.error_code.as_deref(),
            Some("RECONCILED_MANUAL_REVIEW")
        );
        assert!(intent.completed_at.is_some());
    }

    #[tokio::test]
    async fn ambiguous_submission_locks_unknown_and_reconciles_only_with_exact_single_evidence() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let date = test_date();
        let broker = MockBroker::new_default();
        broker.set_submit_fail(true);
        let store = FakeStore::new(control_row(false, Some(bound)), vec![approved_intent(date)]);
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );

        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::UnknownLocked);
        assert_eq!(broker.order_posts().len(), 1);
        let legs = store.legs();
        assert_eq!(legs.len(), 2);
        assert_eq!(legs[0].state, "UNKNOWN");
        assert_eq!(legs[0].reconciliation_state, "unresolved");
        assert_eq!(legs[0].error_code.as_deref(), Some("SUBMISSION_AMBIGUOUS"));
        assert_eq!(legs[1].state, "PENDING");
        let intent = store.single_intent();
        assert_eq!(intent.status, "UNKNOWN_LOCKED");
        assert_eq!(intent.error_code.as_deref(), Some("SUBMISSION_AMBIGUOUS"));
        assert!(intent.completed_at.is_none());

        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::UnknownLocked);
        assert_eq!(broker.order_posts().len(), 1);
        assert_eq!(store.single_intent().status, "UNKNOWN_LOCKED");

        broker.set_daily_orders(vec![
            filled_daily_order("0000000001", "114260", "01", 500, 10_000, "20261223"),
            filled_daily_order("0000000002", "114260", "01", 500, 10_000, "20261223"),
        ]);
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::UnknownLocked);
        assert_eq!(broker.order_posts().len(), 1);
        assert_eq!(store.legs()[0].state, "UNKNOWN");
        assert_eq!(store.legs()[0].reconciliation_state, "unresolved");
        assert_eq!(store.single_intent().status, "UNKNOWN_LOCKED");

        broker.set_daily_orders(vec![
            filled_daily_order("0000000001", "114260", "01", 500, 10_000, "20261223"),
            filled_daily_order("0000000002", "069500", "02", 1_000, 10_000, "20261223"),
        ]);
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Reconciled);
        assert_eq!(broker.order_posts().len(), 1);
        let legs = store.legs();
        assert_eq!(legs[0].state, "FILLED");
        assert_eq!(legs[0].reconciliation_state, "reconciled");
        assert_eq!(legs[0].broker_order_no.as_deref(), Some("0000000001"));
        assert_eq!(legs[0].filled_qty, 500);
        assert_eq!(legs[1].state, "SKIPPED_SELL_HALT");
        let intent = store.single_intent();
        assert_eq!(intent.status, "HALTED");
        assert_eq!(
            intent.error_code.as_deref(),
            Some("RECONCILED_MANUAL_REVIEW")
        );
        assert!(intent.completed_at.is_some());

        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Idle);
        assert_eq!(broker.order_posts().len(), 1);
    }

    #[tokio::test]
    async fn cancel_requested_intent_is_not_claimed_or_submitted() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let date = test_date();
        let broker = MockBroker::new_default();
        let store = FakeStore::new(control_row(false, Some(bound)), vec![approved_intent(date)]);
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );
        let intent_id = store.single_intent().intent_id;
        store.set_cancel_requested(intent_id, true);
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Idle);
        assert!(broker.order_posts().is_empty());
        assert_eq!(store.single_intent().status, "APPROVED");
    }

    #[tokio::test]
    async fn balance_read_failure_persists_unavailable_snapshot_without_claiming() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let date = test_date();
        let broker = MockBroker::new_default();
        broker.set_submit_fail(false);
        {
            let mut state = broker.state.lock().expect("lock");
            state.holdings = vec![json!({
                "pdno": "BAD",
                "prdt_name": "broken",
                "hldg_qty": "1",
                "ord_psbl_qty": "1",
                "prpr": "10000"
            })];
        }
        let store = FakeStore::new(control_row(false, Some(bound)), vec![approved_intent(date)]);
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );
        let outcome = worker.run_tick().await.expect("clean tick");
        assert_eq!(outcome, TickOutcome::Idle);
        assert!(broker.order_posts().is_empty());
        assert_eq!(store.single_intent().status, "APPROVED");
        let snapshots = store.snapshots();
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].read_state, "unavailable");
        assert_eq!(snapshots[0].net_asset_krw, 0);
        assert_eq!(
            snapshots[0].error_code.as_deref(),
            Some("BALANCE_MALFORMED_RESPONSE")
        );
    }

    #[test]
    fn krx_order_window_boundaries_match_regular_market_hours() {
        assert!(!is_within_krx_order_window(kst_datetime(
            2026, 12, 23, 8, 59, 59
        )));
        assert!(is_within_krx_order_window(kst_datetime(
            2026, 12, 23, 9, 0, 0
        )));
        assert!(is_within_krx_order_window(kst_datetime(
            2026, 12, 23, 15, 19, 59
        )));
        assert!(!is_within_krx_order_window(kst_datetime(
            2026, 12, 23, 15, 20, 0
        )));
        assert!(is_within_krx_order_window(kst_datetime(
            2026, 12, 24, 10, 0, 0
        )));
        assert!(is_within_krx_order_window(kst_datetime(
            2026, 12, 25, 10, 0, 0
        )));
        assert!(!is_within_krx_order_window(kst_datetime(
            2026, 12, 26, 10, 0, 0
        )));
        assert!(!is_within_krx_order_window(kst_datetime(
            2026, 12, 27, 10, 0, 0
        )));
        assert_eq!(
            TickOutcome::OutsideMarketHours.as_str(),
            "OUTSIDE_MARKET_HOURS"
        );
    }

    #[tokio::test]
    async fn run_tick_outside_order_window_refreshes_balance_without_claiming() {
        for (hour, minute) in [(1, 15), (15, 20)] {
            let temp = tempfile::tempdir().expect("tempdir");
            let bound = fingerprint("50123456");
            let broker = MockBroker::new_default();
            let store = FakeStore::new(
                control_row(false, Some(bound)),
                vec![approved_intent(test_date())],
            );
            let worker = make_worker_at(
                broker.clone(),
                store.clone(),
                temp.path().join("missing.kill"),
                "50123456",
                kst_datetime(2026, 12, 23, hour, minute, 0),
            );

            let outcome = worker.run_tick().await.expect("tick");
            assert_eq!(outcome, TickOutcome::OutsideMarketHours);

            let snapshots = store.snapshots();
            assert_eq!(snapshots.len(), 1);
            assert_eq!(snapshots[0].read_state, "current");
            assert!(
                broker
                    .requests()
                    .iter()
                    .any(|request| { request.path == VtsChannel::InquireBalance.path() })
            );
            assert!(broker.order_posts().is_empty());
            let intent = store.single_intent();
            assert_eq!(intent.status, "APPROVED");
            assert!(intent.claimed_at.is_none());
        }
    }

    #[tokio::test]
    async fn run_tick_after_close_still_reconciles_active_and_unknown_locked_intents() {
        {
            let temp = tempfile::tempdir().expect("tempdir");
            let bound = fingerprint("50123456");
            let broker = MockBroker::new_default();
            broker.set_daily_orders(vec![daily_order_row(
                "0000000001",
                "114260",
                "01",
                500,
                10_000,
                0,
                500,
                0,
                0,
                "20261223",
            )]);
            let mut intent = approved_intent(test_date());
            intent.status = "SELLING".to_owned();
            intent.claimed_at = Some(Utc::now());
            let intent_id = intent.intent_id;
            let store = FakeStore::new(control_row(false, Some(bound)), vec![intent]);
            let sell_leg = store
                .insert_leg(&NewVtsOrderLeg {
                    leg_id: Uuid::new_v4(),
                    intent_id,
                    sequence_no: 0,
                    side: OrderSide::Sell,
                    symbol: "114260".to_owned(),
                    planned_qty: 500,
                    limit_price_krw: 10_000,
                })
                .await
                .expect("sell leg");
            let mut update = LegExecutionUpdate::from_leg(&sell_leg);
            update.state = "OPEN".to_owned();
            update.broker_order_date = Some(test_date());
            update.broker_branch_no = Some("00950".to_owned());
            update.broker_order_no = Some("0000000001".to_owned());
            update.broker_order_time = Some("090000".to_owned());
            store
                .update_leg_execution(sell_leg.leg_id, &update)
                .await
                .expect("open sell leg");

            let worker = make_worker_at(
                broker.clone(),
                store.clone(),
                temp.path().join("missing.kill"),
                "50123456",
                kst_datetime(2026, 12, 23, 15, 25, 0),
            );
            let outcome = worker.run_tick().await.expect("tick");
            assert_eq!(outcome, TickOutcome::Active);
            assert!(broker.order_posts().is_empty());
            assert_eq!(store.single_intent().status, "SELLING");
            assert_eq!(store.snapshots().len(), 1);
        }

        {
            let temp = tempfile::tempdir().expect("tempdir");
            let bound = fingerprint("50123456");
            let broker = MockBroker::new_default();
            broker.set_daily_orders(vec![daily_order_row(
                "0000000002",
                "069500",
                "02",
                1_000,
                10_000,
                0,
                1_000,
                0,
                0,
                "20261223",
            )]);
            let mut intent = approved_intent(test_date());
            intent.status = "BUYING".to_owned();
            intent.claimed_at = Some(Utc::now());
            let intent_id = intent.intent_id;
            let store = FakeStore::new(control_row(false, Some(bound)), vec![intent]);
            let buy_leg = store
                .insert_leg(&NewVtsOrderLeg {
                    leg_id: Uuid::new_v4(),
                    intent_id,
                    sequence_no: 0,
                    side: OrderSide::Buy,
                    symbol: "069500".to_owned(),
                    planned_qty: 1_000,
                    limit_price_krw: 10_000,
                })
                .await
                .expect("buy leg");
            let mut update = LegExecutionUpdate::from_leg(&buy_leg);
            update.state = "OPEN".to_owned();
            update.broker_order_date = Some(test_date());
            update.broker_branch_no = Some("00950".to_owned());
            update.broker_order_no = Some("0000000002".to_owned());
            update.broker_order_time = Some("090000".to_owned());
            store
                .update_leg_execution(buy_leg.leg_id, &update)
                .await
                .expect("open buy leg");

            let worker = make_worker_at(
                broker.clone(),
                store.clone(),
                temp.path().join("missing.kill"),
                "50123456",
                kst_datetime(2026, 12, 23, 15, 25, 0),
            );
            let outcome = worker.run_tick().await.expect("tick");
            assert_eq!(outcome, TickOutcome::Active);
            assert!(broker.order_posts().is_empty());
            assert_eq!(store.single_intent().status, "BUYING");
            assert_eq!(store.snapshots().len(), 1);
        }

        {
            let temp = tempfile::tempdir().expect("tempdir");
            let bound = fingerprint("50123456");
            let broker = MockBroker::new_default();
            broker.set_daily_orders(vec![daily_order_row(
                "0000000001",
                "114260",
                "01",
                500,
                10_000,
                500,
                0,
                0,
                0,
                "20261223",
            )]);
            let mut intent = approved_intent(test_date());
            intent.status = "UNKNOWN_LOCKED".to_owned();
            intent.claimed_at = Some(Utc::now());
            let intent_id = intent.intent_id;
            let store = FakeStore::new(control_row(false, Some(bound)), vec![intent]);
            let sell_leg = store
                .insert_leg(&NewVtsOrderLeg {
                    leg_id: Uuid::new_v4(),
                    intent_id,
                    sequence_no: 0,
                    side: OrderSide::Sell,
                    symbol: "114260".to_owned(),
                    planned_qty: 500,
                    limit_price_krw: 10_000,
                })
                .await
                .expect("sell leg");
            store
                .insert_leg(&NewVtsOrderLeg {
                    leg_id: Uuid::new_v4(),
                    intent_id,
                    sequence_no: 1,
                    side: OrderSide::Buy,
                    symbol: "069500".to_owned(),
                    planned_qty: 1_000,
                    limit_price_krw: 10_000,
                })
                .await
                .expect("buy leg");
            let mut unknown_update = LegExecutionUpdate::from_leg(&sell_leg);
            unknown_update.state = "UNKNOWN".to_owned();
            unknown_update.reconciliation_state = "unresolved".to_owned();
            unknown_update.error_code = Some("SUBMISSION_AMBIGUOUS".to_owned());
            store
                .update_leg_execution(sell_leg.leg_id, &unknown_update)
                .await
                .expect("lock unknown");

            let worker = make_worker_at(
                broker.clone(),
                store.clone(),
                temp.path().join("missing.kill"),
                "50123456",
                kst_datetime(2026, 12, 23, 15, 25, 0),
            );
            let outcome = worker.run_tick().await.expect("tick");
            assert_eq!(outcome, TickOutcome::Reconciled);
            assert!(broker.order_posts().is_empty());
            assert_eq!(store.snapshots().len(), 1);
            let legs = store.legs();
            assert_eq!(legs[0].state, "FILLED");
            assert_eq!(legs[0].reconciliation_state, "reconciled");
            assert_eq!(legs[1].state, "SKIPPED_SELL_HALT");
            let intent = store.single_intent();
            assert_eq!(intent.status, "HALTED");
            assert_eq!(
                intent.error_code.as_deref(),
                Some("RECONCILED_MANUAL_REVIEW")
            );
        }
    }

    #[tokio::test]
    async fn run_tick_after_close_halts_pending_buy_after_sell_fills() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        broker.set_daily_orders(vec![filled_daily_order(
            "0000000001",
            "114260",
            "01",
            500,
            10_000,
            "20261223",
        )]);
        let mut intent = approved_intent(test_date());
        intent.status = "SELLING".to_owned();
        intent.claimed_at = Some(Utc::now());
        let intent_id = intent.intent_id;
        let store = FakeStore::new(control_row(false, Some(bound)), vec![intent]);
        let sell_leg = store
            .insert_leg(&NewVtsOrderLeg {
                leg_id: Uuid::new_v4(),
                intent_id,
                sequence_no: 0,
                side: OrderSide::Sell,
                symbol: "114260".to_owned(),
                planned_qty: 500,
                limit_price_krw: 10_000,
            })
            .await
            .expect("sell leg");
        store
            .insert_leg(&NewVtsOrderLeg {
                leg_id: Uuid::new_v4(),
                intent_id,
                sequence_no: 1,
                side: OrderSide::Buy,
                symbol: "069500".to_owned(),
                planned_qty: 1_000,
                limit_price_krw: 10_000,
            })
            .await
            .expect("buy leg");
        let mut update = LegExecutionUpdate::from_leg(&sell_leg);
        update.state = "OPEN".to_owned();
        update.broker_order_date = Some(test_date());
        update.broker_branch_no = Some("00950".to_owned());
        update.broker_order_no = Some("0000000001".to_owned());
        update.broker_order_time = Some("090000".to_owned());
        store
            .update_leg_execution(sell_leg.leg_id, &update)
            .await
            .expect("open sell leg");

        let worker = make_worker_at(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
            kst_datetime(2026, 12, 23, 15, 25, 0),
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Halted);
        assert!(broker.order_posts().is_empty());

        let legs = store.legs();
        assert_eq!(legs.len(), 2);
        assert_eq!(legs[0].state, "FILLED");
        assert_eq!(legs[1].state, "SKIPPED_SELL_HALT");
        let intent = store.single_intent();
        assert_eq!(intent.status, "HALTED");
        assert_eq!(intent.error_code.as_deref(), Some("OUTSIDE_MARKET_HOURS"));
        assert!(intent.completed_at.is_some());
        assert!(
            store
                .intent_status_history()
                .iter()
                .all(
                    |(recorded_intent, transition)| *recorded_intent != intent_id
                        || transition.as_str() != "BUYING"
                )
        );
    }

    #[tokio::test]
    async fn run_tick_after_close_halts_pending_sell_without_submitting() {
        for status in ["CLAIMED", "SELLING"] {
            let temp = tempfile::tempdir().expect("tempdir");
            let bound = fingerprint("50123456");
            let broker = MockBroker::new_default();
            let mut intent = approved_intent(test_date());
            intent.status = status.to_owned();
            intent.claimed_at = Some(Utc::now());
            let intent_id = intent.intent_id;
            let store = FakeStore::new(control_row(false, Some(bound)), vec![intent]);
            store
                .insert_leg(&NewVtsOrderLeg {
                    leg_id: Uuid::new_v4(),
                    intent_id,
                    sequence_no: 0,
                    side: OrderSide::Sell,
                    symbol: "114260".to_owned(),
                    planned_qty: 500,
                    limit_price_krw: 10_000,
                })
                .await
                .expect("sell leg");
            store
                .insert_leg(&NewVtsOrderLeg {
                    leg_id: Uuid::new_v4(),
                    intent_id,
                    sequence_no: 1,
                    side: OrderSide::Buy,
                    symbol: "069500".to_owned(),
                    planned_qty: 1_000,
                    limit_price_krw: 10_000,
                })
                .await
                .expect("buy leg");

            let worker = make_worker_at(
                broker.clone(),
                store.clone(),
                temp.path().join("missing.kill"),
                "50123456",
                kst_datetime(2026, 12, 23, 15, 25, 0),
            );
            let outcome = worker.run_tick().await.expect("tick");
            assert_eq!(outcome, TickOutcome::Halted);
            assert!(broker.order_posts().is_empty());

            let legs = store.legs();
            assert_eq!(legs.len(), 2);
            assert!(legs.iter().all(|leg| leg.state == "SKIPPED_SELL_HALT"));
            let intent = store.single_intent();
            assert_eq!(intent.status, "HALTED");
            assert_eq!(intent.error_code.as_deref(), Some("OUTSIDE_MARKET_HOURS"));
            assert!(intent.completed_at.is_some());
            assert!(
                store
                    .intent_status_history()
                    .iter()
                    .all(
                        |(recorded_intent, transition)| *recorded_intent != intent_id
                            || transition.as_str() != "SELLING"
                    )
            );
        }
    }

    #[tokio::test]
    async fn run_tick_at_market_open_claims_and_executes_approved_intent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        let store = FakeStore::new(
            control_row(false, Some(bound)),
            vec![approved_intent(test_date())],
        );
        let worker = make_worker_at(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
            kst_datetime(2026, 12, 23, 9, 0, 0),
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Completed);
        assert_eq!(broker.order_posts().len(), 2);
        assert_eq!(store.single_intent().status, "COMPLETED");
    }

    #[tokio::test]
    async fn custom_non_etf11_strategy_executes_when_symbol_in_control_whitelist() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        {
            let mut state = broker.state.lock().expect("lock");
            state.holdings = Vec::new();
            state.nass_amt = 10_000_000;
        }
        let mut control = control_row(false, Some(bound));
        control.active_strategy_id = "global_demo".to_owned();
        control.allowed_symbols_json = json!(["360750.KRX"]);
        let mut intent = approved_intent(test_date());
        intent.strategy_id = "global_demo".to_owned();
        intent.signal_source = "EXTERNAL_SIGNAL".to_owned();
        intent.targets_json = json!([{
            "instrument_id": "360750.KRX",
            "target_weight_ppm": 1_000_000,
            "close_krw": 10_000
        }]);
        let store = FakeStore::new(control, vec![intent]);
        let transport = RecordingWebhook::default();
        let webhook = WebhookNotifier::enabled(
            Secret::new("https://hooks.example/secret".to_owned()),
            transport.clone(),
        );
        let worker = make_worker_at_with_webhook(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
            kst_datetime(2026, 12, 23, 9, 0, 0),
            webhook,
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Completed);
        let posts = broker.order_posts();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].symbol, "360750");
        assert_eq!(posts[0].side_code, "02");
        assert_eq!(store.single_intent().status, "COMPLETED");
        let events = transport
            .sent()
            .into_iter()
            .filter_map(|payload| {
                payload
                    .get("event_code")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>();
        assert!(events.contains(&"INTENT_CLAIMED".to_owned()));
        assert!(events.contains(&"COMPLETED".to_owned()));
    }

    #[tokio::test]
    async fn intent_target_outside_whitelist_halts_with_invalid_signal_and_no_orders() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        {
            let mut state = broker.state.lock().expect("lock");
            state.holdings = Vec::new();
        }
        let mut control = control_row(false, Some(bound));
        control.active_strategy_id = "global_demo".to_owned();
        control.allowed_symbols_json = json!(["360750.KRX"]);
        let mut intent = approved_intent(test_date());
        intent.strategy_id = "global_demo".to_owned();
        intent.targets_json = json!([{
            "instrument_id": "069500.KRX",
            "target_weight_ppm": 1_000_000,
            "close_krw": 10_000
        }]);
        let store = FakeStore::new(control, vec![intent]);
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Halted);
        assert!(broker.order_posts().is_empty());
        let stored = store.single_intent();
        assert_eq!(stored.status, "HALTED");
        assert_eq!(stored.error_code.as_deref(), Some("INVALID_SIGNAL"));
    }

    #[tokio::test]
    async fn account_holding_outside_whitelist_halts_with_unknown_holding_symbol() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        let mut control = control_row(false, Some(bound));
        control.active_strategy_id = "global_demo".to_owned();
        control.allowed_symbols_json = json!(["360750.KRX"]);
        let mut intent = approved_intent(test_date());
        intent.strategy_id = "global_demo".to_owned();
        intent.targets_json = json!([{
            "instrument_id": "360750.KRX",
            "target_weight_ppm": 1_000_000,
            "close_krw": 10_000
        }]);
        let store = FakeStore::new(control, vec![intent]);
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Halted);
        assert!(broker.order_posts().is_empty());
        let stored = store.single_intent();
        assert_eq!(stored.status, "HALTED");
        assert_eq!(stored.error_code.as_deref(), Some("UNKNOWN_HOLDING_SYMBOL"));
    }

    #[tokio::test]
    async fn auto_propose_blocked_notifies_once_outside_market_hours_until_newer_outcome() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        let proposed_at = Utc
            .with_ymd_and_hms(2026, 12, 23, 0, 0, 0)
            .single()
            .expect("timestamp");
        let mut control = control_row(false, Some(bound));
        control.last_auto_propose_date = NaiveDate::from_ymd_opt(2026, 12, 23);
        control.last_auto_propose_outcome = Some("BLOCKED_KILL_SWITCH".to_owned());
        control.last_auto_propose_at = Some(proposed_at);
        let store = FakeStore::new(control, Vec::new());
        let transport = RecordingWebhook::default();
        let webhook = WebhookNotifier::enabled(
            Secret::new("https://hooks.example/secret".to_owned()),
            transport.clone(),
        );
        let worker = make_worker_at_with_webhook(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
            kst_datetime(2026, 12, 23, 8, 41, 0),
            webhook,
        );

        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::OutsideMarketHours);
        let sent = transport.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["event_code"], "AUTO_PROPOSE_BLOCKED");
        assert_eq!(sent[0]["error_code"], "BLOCKED_KILL_SWITCH");
        assert_eq!(sent[0]["strategy_id"], "equal_weight");
        assert_eq!(
            store.control().last_auto_propose_notified_at,
            Some(proposed_at)
        );

        let outcome = worker.run_tick().await.expect("second tick");
        assert_eq!(outcome, TickOutcome::OutsideMarketHours);
        assert_eq!(transport.sent().len(), 1);

        let newer = proposed_at + chrono::Duration::seconds(60);
        {
            let mut state = store.state.lock().expect("lock");
            state.control.last_auto_propose_outcome = Some("BLOCKED_STALE_SNAPSHOT".to_owned());
            state.control.last_auto_propose_at = Some(newer);
        }
        let outcome = worker.run_tick().await.expect("third tick");
        assert_eq!(outcome, TickOutcome::OutsideMarketHours);
        let sent = transport.sent();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1]["error_code"], "BLOCKED_STALE_SNAPSHOT");
        assert_eq!(store.control().last_auto_propose_notified_at, Some(newer));
    }

    #[tokio::test]
    async fn webhook_failure_never_prevents_intent_completion() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        let store = FakeStore::new(
            control_row(false, Some(bound)),
            vec![approved_intent(test_date())],
        );
        let transport = RecordingWebhook::failing();
        let webhook = WebhookNotifier::enabled(
            Secret::new("https://hooks.example/secret".to_owned()),
            transport.clone(),
        );
        let worker = make_worker_at_with_webhook(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
            kst_datetime(2026, 12, 23, 9, 0, 0),
            webhook,
        );
        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Completed);
        assert_eq!(broker.order_posts().len(), 2);
        assert_eq!(store.single_intent().status, "COMPLETED");
        assert!(transport.sent().is_empty());
    }

    #[tokio::test]
    async fn intent_strategy_mismatch_halts_without_submitting_orders() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        let mut intent = approved_intent(test_date());
        intent.strategy_id = "dual_momentum".to_owned();
        let store = FakeStore::new(control_row(false, Some(bound)), vec![intent]);
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );

        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Halted);
        assert!(broker.order_posts().is_empty());
        let stored = store.single_intent();
        assert_eq!(stored.status, "HALTED");
        assert_eq!(stored.error_code.as_deref(), Some("STRATEGY_MISMATCH"));
    }

    #[tokio::test]
    async fn scheduled_auto_intent_halts_when_execution_mode_is_manual() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        let mut intent = approved_intent(test_date());
        intent.approval_mode = "SCHEDULED_AUTO".to_owned();
        let store = FakeStore::new(control_row(false, Some(bound)), vec![intent]);
        let worker = make_worker(
            broker.clone(),
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
        );

        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::Halted);
        assert!(broker.order_posts().is_empty());
        let stored = store.single_intent();
        assert_eq!(stored.status, "HALTED");
        assert_eq!(
            stored.error_code.as_deref(),
            Some("EXECUTION_MODE_MISMATCH")
        );
    }

    fn blocked_auto_propose_control(bound: String) -> VtsControlRow {
        let mut control = control_row(false, Some(bound));
        let proposed_at = Utc
            .with_ymd_and_hms(2026, 12, 23, 0, 0, 0)
            .single()
            .expect("timestamp");
        control.last_auto_propose_date = NaiveDate::from_ymd_opt(2026, 12, 23);
        control.last_auto_propose_outcome = Some("BLOCKED_KILL_SWITCH".to_owned());
        control.last_auto_propose_at = Some(proposed_at);
        control.last_auto_propose_notified_at = None;
        control
    }

    #[tokio::test]
    async fn failed_webhook_does_not_advance_auto_propose_notified_at() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        let store = FakeStore::new(blocked_auto_propose_control(bound), Vec::new());
        let transport = RecordingWebhook::failing();
        let webhook = WebhookNotifier::enabled(
            Secret::new("https://hooks.example/secret".to_owned()),
            transport.clone(),
        );
        let worker = make_worker_at_with_webhook(
            broker,
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
            kst_datetime(2026, 12, 23, 8, 41, 0),
            webhook,
        );

        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::OutsideMarketHours);
        assert!(transport.sent().is_empty());
        assert_eq!(store.control().last_auto_propose_notified_at, None);
    }

    #[tokio::test]
    async fn disabled_webhook_does_not_advance_auto_propose_notified_at() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        let store = FakeStore::new(blocked_auto_propose_control(bound), Vec::new());
        let transport = RecordingWebhook::default();
        let webhook = WebhookNotifier::disabled(transport.clone());
        let worker = make_worker_at_with_webhook(
            broker,
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
            kst_datetime(2026, 12, 23, 8, 41, 0),
            webhook,
        );

        let outcome = worker.run_tick().await.expect("tick");
        assert_eq!(outcome, TickOutcome::OutsideMarketHours);
        assert!(transport.sent().is_empty());
        assert_eq!(store.control().last_auto_propose_notified_at, None);
    }

    #[tokio::test]
    async fn unresolved_unknown_locked_intent_notifies_only_on_transition() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bound = fingerprint("50123456");
        let broker = MockBroker::new_default();
        let mut intent = approved_intent(test_date());
        intent.status = "SELLING".to_owned();
        intent.claimed_at = Some(Utc::now());
        let intent_id = intent.intent_id;
        let store = FakeStore::new(control_row(false, Some(bound)), vec![intent]);
        let leg = store
            .insert_leg(&NewVtsOrderLeg {
                leg_id: Uuid::new_v4(),
                intent_id,
                sequence_no: 0,
                side: OrderSide::Sell,
                symbol: "114260".to_owned(),
                planned_qty: 500,
                limit_price_krw: 10_000,
            })
            .await
            .expect("leg");
        let mut update = LegExecutionUpdate::from_leg(&leg);
        update.state = "UNKNOWN".to_owned();
        update.reconciliation_state = "unresolved".to_owned();
        update.error_code = Some("SUBMISSION_AMBIGUOUS".to_owned());
        store
            .update_leg_execution(leg.leg_id, &update)
            .await
            .expect("lock unknown");

        let transport = RecordingWebhook::default();
        let webhook = WebhookNotifier::enabled(
            Secret::new("https://hooks.example/secret".to_owned()),
            transport.clone(),
        );
        let worker = make_worker_at_with_webhook(
            broker,
            store.clone(),
            temp.path().join("missing.kill"),
            "50123456",
            kst_datetime(2026, 12, 23, 9, 0, 0),
            webhook,
        );

        let outcome = worker.run_tick().await.expect("first tick");
        assert_eq!(outcome, TickOutcome::UnknownLocked);
        assert_eq!(store.single_intent().status, "UNKNOWN_LOCKED");
        let sent = transport.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["event_code"], "UNKNOWN_LOCKED");

        let outcome = worker.run_tick().await.expect("second tick");
        assert_eq!(outcome, TickOutcome::UnknownLocked);
        assert_eq!(store.single_intent().status, "UNKNOWN_LOCKED");
        let sent = transport.sent();
        assert_eq!(sent.len(), 1);
    }
}
