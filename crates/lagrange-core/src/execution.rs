use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use thiserror::Error;

use crate::domain::*;
use crate::ledger::*;
use crate::registry::TaxClass;

pub const ORDER_SHEET_SCHEMA: &str = "lagrange-alpha-live-order-sheet-v1";
pub const RECONCILIATION_SCHEMA: &str = "lagrange-alpha-live-reconcile-v1";
pub const ASSUMED_ISA_COST_BPS: u16 = 15;
const EXEC_RATIO_SCALE: u8 = 16;
const MARK_PRICE_SCALE: u8 = 20;
const FORBIDDEN_KEYS: [&str; 6] = [
    "cano",
    "app_key",
    "app_secret",
    "account_number",
    "access_token",
    "token",
];

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExecutionError {
    #[error("forbidden credential/account key in input: {0}")]
    ForbiddenCredentialKey(String),
    #[error("invalid execution input: {0}")]
    InvalidInput(String),
    #[error("missing reference close for {0}")]
    MissingReferenceClose(InstrumentId),
    #[error("fills oversell {0}")]
    Oversell(InstrumentId),
    #[error("ledger error: {0}")]
    Ledger(#[from] LedgerError),
    #[error("domain error: {0}")]
    Domain(#[from] DomainError),
}

fn fp_add(a: FixedPoint, b: FixedPoint) -> Result<FixedPoint, ExecutionError> {
    Ok(a.checked_add(b)?)
}

fn fp_sub(a: FixedPoint, b: FixedPoint) -> Result<FixedPoint, ExecutionError> {
    Ok(a.checked_sub(b)?)
}

fn fp_mul(a: FixedPoint, b: FixedPoint) -> Result<FixedPoint, ExecutionError> {
    Ok(a.checked_mul(b)?)
}

fn fp_neg(value: FixedPoint) -> Result<FixedPoint, ExecutionError> {
    let bits = value
        .bits()
        .checked_neg()
        .ok_or(ExecutionError::Domain(DomainError::Overflow {
            operation: "neg",
        }))?;
    Ok(FixedPoint::from_i128(bits, value.scale())?)
}

fn fp_u64(value: u64) -> Result<FixedPoint, ExecutionError> {
    Ok(FixedPoint::from_i128(i128::from(value), 0)?)
}

fn etf11_instruments() -> Vec<InstrumentId> {
    KR_ETF_CORE_INSTRUMENTS
        .iter()
        .map(|canonical| InstrumentId::parse(canonical).expect("valid ETF11 instrument constant"))
        .collect()
}

fn is_forbidden_key(key: &str) -> bool {
    let lowered = key.to_lowercase();
    FORBIDDEN_KEYS.contains(&lowered.as_str()) || lowered.starts_with("kis_")
}

pub fn reject_forbidden_credential_keys(value: &Value) -> Result<(), ExecutionError> {
    match value {
        Value::Object(map) => {
            for (key, item) in map {
                if is_forbidden_key(key) {
                    return Err(ExecutionError::ForbiddenCredentialKey(key.clone()));
                }
                reject_forbidden_credential_keys(item)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                reject_forbidden_credential_keys(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalTargetInput {
    pub instrument_id: InstrumentId,
    pub weight_ppm: u32,
    pub close_krw: i64,
}

pub type SignalTarget = SignalTargetInput;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalV2Input {
    pub strategy_config_id: String,
    pub published_run_id: String,
    pub strategy_id: String,
    pub strategy_version: String,
    pub target_snapshot_sha256: String,
    pub recommendation_as_of: TradingDate,
    pub execution_date: TradingDate,
    pub observed_at: UtcTimestamp,
    pub cash_ppm: u32,
    pub targets: Vec<SignalTargetInput>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualAccountState {
    pub cash_krw: FixedPoint,
    pub holdings: BTreeMap<InstrumentId, u64>,
    pub avg_cost_krw: BTreeMap<InstrumentId, FixedPoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualExecutionFill {
    pub instrument_id: InstrumentId,
    pub side: OrderSide,
    pub filled_quantity: u64,
    pub avg_fill_price_krw: FixedPoint,
    pub actual_fee_krw: FixedPoint,
    pub actual_tax_krw: FixedPoint,
    pub session_open_krw: Option<FixedPoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedOrder {
    pub instrument_id: InstrumentId,
    pub symbol: String,
    pub side: OrderSide,
    pub quantity: u64,
    pub requested_quantity: u64,
    pub reference_close_krw: i64,
    pub limit_price_krw: FixedPoint,
    pub estimated_notional_krw: FixedPoint,
    pub estimated_fee_krw: FixedPoint,
    pub estimated_tax_krw: FixedPoint,
    pub estimated_net_cash_krw: FixedPoint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderSheet {
    pub schema: String,
    pub tax_mode: TaxMode,
    pub buy_gate_rule: String,
    pub signal: BTreeMap<String, String>,
    pub assumptions: BTreeMap<String, String>,
    pub pretrade_nav_krw: FixedPoint,
    pub initial_cash_krw: FixedPoint,
    pub available_buy_cash_krw: FixedPoint,
    pub remaining_cash_krw: FixedPoint,
    pub estimated_sell_notional_krw: FixedPoint,
    pub estimated_sell_fee_krw: FixedPoint,
    pub estimated_sell_tax_krw: FixedPoint,
    pub estimated_sell_net_proceeds_krw: FixedPoint,
    pub estimated_buy_notional_krw: FixedPoint,
    pub estimated_buy_fee_krw: FixedPoint,
    pub estimated_total_fee_krw: FixedPoint,
    pub estimated_total_tax_krw: FixedPoint,
    pub planned_buy_notional_plus_fee_krw: FixedPoint,
    pub planned_buy_within_available_cash: bool,
    pub reference_closes_krw: BTreeMap<InstrumentId, i64>,
    pub target_weights_ppm: BTreeMap<InstrumentId, u32>,
    pub target_cash_ppm: u32,
    pub current_shares: BTreeMap<InstrumentId, u64>,
    pub target_shares: BTreeMap<InstrumentId, u64>,
    pub projected_shares: BTreeMap<InstrumentId, u64>,
    pub avg_cost_krw: BTreeMap<InstrumentId, FixedPoint>,
    pub orders: Vec<PlannedOrder>,
    pub lot_quantization_l1_drag: FixedPoint,
    pub lot_drag_warning: bool,
    pub warnings: Vec<String>,
}

impl OrderSheet {
    pub fn account_type(&self) -> &'static str {
        match self.tax_mode {
            TaxMode::Untaxed => "isa",
            TaxMode::KrIndividual => "kr_individual",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconciliationRow {
    pub instrument_id: InstrumentId,
    pub side: OrderSide,
    pub filled_quantity: u64,
    pub planned_quantity: u64,
    pub avg_fill_price_krw: FixedPoint,
    pub actual_fee_krw: FixedPoint,
    pub actual_tax_krw: FixedPoint,
    pub slippage_vs_close_krw: FixedPoint,
    pub slippage_vs_close_bps: Option<FixedPoint>,
    pub session_open_krw: Option<FixedPoint>,
    pub slippage_vs_open_krw: Option<FixedPoint>,
    pub slippage_vs_open_bps: Option<FixedPoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveJournalReconciliation {
    pub schema: String,
    pub account_type: String,
    pub sell_phase_incomplete: bool,
    pub unfilled_sell_count: usize,
    pub unfilled_buy_count: usize,
    pub unfilled_order_count: usize,
    pub buy_while_sell_incomplete_violation: bool,
    pub assumed_isa_15bp_cost_krw: FixedPoint,
    pub actual_fee_krw: FixedPoint,
    pub fee_vs_isa_15bp_diff_krw: FixedPoint,
    pub fee_vs_isa_15bp_diff_bps: FixedPoint,
    pub expected_tax_krw: FixedPoint,
    pub actual_tax_krw: FixedPoint,
    pub tax_diff_krw: FixedPoint,
    pub realized_slippage_vs_close_krw: FixedPoint,
    pub realized_slippage_vs_close_bps: FixedPoint,
    pub realized_slippage_vs_open_krw: Option<FixedPoint>,
    pub realized_slippage_vs_open_bps: Option<FixedPoint>,
    pub total_actual_drag_krw: FixedPoint,
    pub total_vs_isa_15bp_diff_krw: FixedPoint,
    pub pretrade_nav_krw: FixedPoint,
    pub ending_cash_krw: FixedPoint,
    pub ending_nav_krw: FixedPoint,
    pub market_pnl_krw: FixedPoint,
    pub accounting_conservation_error_krw: FixedPoint,
    pub post_fill_holdings: BTreeMap<InstrumentId, u64>,
    pub lot_quantization_l1_drag: FixedPoint,
    pub planned_lot_quantization_l1_drag: FixedPoint,
    pub lot_drag_vs_plan_diff: FixedPoint,
    pub fill_reconciliations: Vec<ReconciliationRow>,
    pub warnings: Vec<String>,
}

pub fn plan_live_journal(
    signal: &SignalV2Input,
    account: &ManualAccountState,
    tax_mode: TaxMode,
    cost_bps: u16,
    limit_buffer_bps: u16,
) -> Result<OrderSheet, ExecutionError> {
    plan_live_journal_internal(
        signal,
        account,
        tax_mode,
        None,
        cost_bps,
        limit_buffer_bps,
        true,
    )
}

pub fn plan_live_journal_with_tax(
    signal: &SignalV2Input,
    account: &ManualAccountState,
    tax_mode: TaxMode,
    tax_classes: &BTreeMap<InstrumentId, TaxClass>,
    cost_bps: u16,
    limit_buffer_bps: u16,
) -> Result<OrderSheet, ExecutionError> {
    plan_live_journal_internal(
        signal,
        account,
        tax_mode,
        Some(tax_classes),
        cost_bps,
        limit_buffer_bps,
        false,
    )
}

fn plan_live_journal_internal(
    signal: &SignalV2Input,
    account: &ManualAccountState,
    tax_mode: TaxMode,
    tax_classes: Option<&BTreeMap<InstrumentId, TaxClass>>,
    cost_bps: u16,
    limit_buffer_bps: u16,
    etf11_mode: bool,
) -> Result<OrderSheet, ExecutionError> {
    if limit_buffer_bps >= 10_000 {
        return Err(ExecutionError::InvalidInput(
            "limit_buffer_bps must be between 0 and 9999".to_owned(),
        ));
    }
    if signal.cash_ppm > 1_000_000 {
        return Err(ExecutionError::InvalidInput(
            "cash_ppm exceeds 1000000".to_owned(),
        ));
    }

    let mut closes_i64: BTreeMap<InstrumentId, i64> = BTreeMap::new();
    let mut closes_fp: BTreeMap<InstrumentId, FixedPoint> = BTreeMap::new();
    let mut weights: BTreeMap<InstrumentId, u32> = BTreeMap::new();
    for target in &signal.targets {
        if etf11_mode && !target.instrument_id.is_etf11() {
            return Err(ExecutionError::InvalidInput(format!(
                "unknown ETF11 symbol: {}",
                target.instrument_id
            )));
        }
        if closes_i64.contains_key(&target.instrument_id) {
            return Err(ExecutionError::InvalidInput(format!(
                "duplicate signal target: {}",
                target.instrument_id
            )));
        }
        if target.close_krw <= 0 {
            return Err(ExecutionError::InvalidInput(format!(
                "close_krw must be positive for {}",
                target.instrument_id
            )));
        }
        if target.weight_ppm > 1_000_000 {
            return Err(ExecutionError::InvalidInput(format!(
                "weight_ppm exceeds 1000000 for {}",
                target.instrument_id
            )));
        }
        closes_i64.insert(target.instrument_id.clone(), target.close_krw);
        closes_fp.insert(
            target.instrument_id.clone(),
            FixedPoint::from_int(target.close_krw),
        );
        weights.insert(target.instrument_id.clone(), target.weight_ppm);
    }
    let instruments = if etf11_mode {
        let etf11 = etf11_instruments();
        let mut weight_sum: u64 = 0;
        for instrument in &etf11 {
            if !closes_i64.contains_key(instrument) {
                return Err(ExecutionError::InvalidInput(format!(
                    "signal is missing target for {}",
                    instrument
                )));
            }
            weight_sum += u64::from(*weights.get(instrument).unwrap_or(&0));
        }
        if weight_sum + u64::from(signal.cash_ppm) != 1_000_000 {
            return Err(ExecutionError::InvalidInput(format!(
                "signal weights ({weight_sum}) + cash_ppm ({}) must equal 1000000",
                signal.cash_ppm
            )));
        }
        etf11
    } else {
        let mut instrument_set: BTreeSet<InstrumentId> = closes_i64.keys().cloned().collect();
        for (instrument, quantity) in &account.holdings {
            if *quantity > 0 {
                if !closes_i64.contains_key(instrument) {
                    return Err(ExecutionError::InvalidInput(format!(
                        "signal is missing target for {}",
                        instrument
                    )));
                }
                instrument_set.insert(instrument.clone());
            }
        }
        let instruments: Vec<InstrumentId> = instrument_set.into_iter().collect();
        let weight_sum: u64 = weights.values().map(|weight| u64::from(*weight)).sum();
        if weight_sum + u64::from(signal.cash_ppm) != 1_000_000 {
            return Err(ExecutionError::InvalidInput(format!(
                "signal weights ({weight_sum}) + cash_ppm ({}) must equal 1000000",
                signal.cash_ppm
            )));
        }
        instruments
    };

    let resolve_tax_class = |instrument: &InstrumentId| -> TaxClass {
        match tax_classes {
            Some(classes) => classes
                .get(instrument)
                .copied()
                .unwrap_or(TaxClass::TaxableNonEquityEtf),
            None => {
                let canonical = instrument.canonical();
                if KR_TAX_EXEMPT_DOMESTIC_EQUITY_ETFS.contains(&canonical.as_str()) {
                    TaxClass::ExemptDomesticEquityEtf
                } else {
                    TaxClass::TaxableNonEquityEtf
                }
            }
        }
    };

    let mut holdings: BTreeMap<InstrumentId, u64> = BTreeMap::new();
    for instrument in &instruments {
        holdings.insert(
            instrument.clone(),
            account.holdings.get(instrument).copied().unwrap_or(0),
        );
    }

    let mut pretrade_nav = account.cash_krw;
    for instrument in &instruments {
        let quantity = *holdings.get(instrument).unwrap_or(&0);
        let close = *closes_fp
            .get(instrument)
            .ok_or_else(|| ExecutionError::MissingReferenceClose(instrument.clone()))?;
        pretrade_nav = fp_add(pretrade_nav, fp_mul(fp_u64(quantity)?, close)?)?;
    }
    if !pretrade_nav.is_positive() {
        return Err(ExecutionError::InvalidInput(
            "pretrade NAV must be positive".to_owned(),
        ));
    }

    let rate = FixedPoint::from_i128(i128::from(cost_bps), 4)?;
    let mut target_shares: BTreeMap<InstrumentId, u64> = BTreeMap::new();
    for instrument in &instruments {
        let close = *closes_fp
            .get(instrument)
            .ok_or_else(|| ExecutionError::MissingReferenceClose(instrument.clone()))?;
        let weight = *weights.get(instrument).unwrap_or(&0);
        target_shares.insert(
            instrument.clone(),
            target_quantity(pretrade_nav, weight, close)?,
        );
    }

    let mut projected_shares = holdings.clone();
    let mut warnings: Vec<String> = Vec::new();
    let mut orders: Vec<PlannedOrder> = Vec::new();
    let mut sell_notional = FixedPoint::ZERO;
    let mut sell_fee = FixedPoint::ZERO;
    let mut sell_tax = FixedPoint::ZERO;
    let mut sell_net_proceeds = FixedPoint::ZERO;

    for instrument in &instruments {
        let current = *holdings.get(instrument).unwrap_or(&0);
        let target = *target_shares.get(instrument).unwrap_or(&0);
        if current <= target {
            continue;
        }
        let quantity = current - target;
        let close = *closes_fp
            .get(instrument)
            .ok_or_else(|| ExecutionError::MissingReferenceClose(instrument.clone()))?;
        let factor = FixedPoint::from_i128(i128::from(10_000i64 - i64::from(limit_buffer_bps)), 4)?;
        let raw_limit = fp_mul(close, factor)?;
        let sell_limit = FixedPoint::from_int(snap_krx_limit_price(raw_limit, OrderSide::Sell)?);
        let notional = fp_mul(fp_u64(quantity)?, sell_limit)?;
        let fee = fp_mul(notional, rate)?;
        let tax_class = resolve_tax_class(instrument);
        let average_cost = match account.avg_cost_krw.get(instrument) {
            Some(value) => *value,
            None => {
                if tax_mode == TaxMode::KrIndividual && tax_class == TaxClass::TaxableNonEquityEtf {
                    warnings.push(format!(
                        "avg_cost_krw missing for taxable sell {}; assuming zero cost basis",
                        instrument.canonical()
                    ));
                }
                FixedPoint::ZERO
            }
        };
        let tax = sell_realized_gain_tax_with_class(
            tax_class,
            notional,
            quantity,
            average_cost,
            fee,
            tax_mode,
        )?;
        let proceeds = fp_sub(fp_sub(notional, fee)?, tax)?;
        sell_notional = fp_add(sell_notional, notional)?;
        sell_fee = fp_add(sell_fee, fee)?;
        sell_tax = fp_add(sell_tax, tax)?;
        sell_net_proceeds = fp_add(sell_net_proceeds, proceeds)?;
        projected_shares.insert(instrument.clone(), current - quantity);
        orders.push(PlannedOrder {
            instrument_id: instrument.clone(),
            symbol: instrument.symbol().to_owned(),
            side: OrderSide::Sell,
            quantity,
            requested_quantity: quantity,
            reference_close_krw: *closes_i64
                .get(instrument)
                .ok_or_else(|| ExecutionError::MissingReferenceClose(instrument.clone()))?,
            limit_price_krw: sell_limit,
            estimated_notional_krw: notional,
            estimated_fee_krw: fee,
            estimated_tax_krw: tax,
            estimated_net_cash_krw: proceeds,
        });
    }

    let available_buy_cash = fp_add(account.cash_krw, sell_net_proceeds)?;
    let mut remaining_cash = available_buy_cash;
    let mut buy_notional = FixedPoint::ZERO;
    let mut buy_fee = FixedPoint::ZERO;
    for instrument in &instruments {
        let current = *holdings.get(instrument).unwrap_or(&0);
        let target = *target_shares.get(instrument).unwrap_or(&0);
        let requested = target.saturating_sub(current);
        if requested == 0 {
            continue;
        }
        let close = *closes_fp
            .get(instrument)
            .ok_or_else(|| ExecutionError::MissingReferenceClose(instrument.clone()))?;
        let factor = FixedPoint::from_i128(i128::from(10_000i64 + i64::from(limit_buffer_bps)), 4)?;
        let raw_limit = fp_mul(close, factor)?;
        let buy_limit = FixedPoint::from_int(snap_krx_limit_price(raw_limit, OrderSide::Buy)?);
        let unit_cost = fp_mul(buy_limit, fp_add(FixedPoint::ONE, rate)?)?;
        let affordable = floor_quantity(remaining_cash, unit_cost)?;
        let mut quantity = requested.min(affordable);
        while quantity > 0 && fp_mul(fp_u64(quantity)?, unit_cost)? > remaining_cash {
            quantity -= 1;
        }
        if quantity == 0 {
            continue;
        }
        let notional = fp_mul(fp_u64(quantity)?, buy_limit)?;
        let fee = fp_mul(notional, rate)?;
        let outlay = fp_add(notional, fee)?;
        remaining_cash = fp_sub(remaining_cash, outlay)?;
        buy_notional = fp_add(buy_notional, notional)?;
        buy_fee = fp_add(buy_fee, fee)?;
        let projected = projected_shares
            .get_mut(instrument)
            .ok_or_else(|| ExecutionError::InvalidInput("missing projected shares".to_owned()))?;
        *projected = projected
            .checked_add(quantity)
            .ok_or(ExecutionError::InvalidInput(
                "projected shares overflow".to_owned(),
            ))?;
        orders.push(PlannedOrder {
            instrument_id: instrument.clone(),
            symbol: instrument.symbol().to_owned(),
            side: OrderSide::Buy,
            quantity,
            requested_quantity: requested,
            reference_close_krw: *closes_i64
                .get(instrument)
                .ok_or_else(|| ExecutionError::MissingReferenceClose(instrument.clone()))?,
            limit_price_krw: buy_limit,
            estimated_notional_krw: notional,
            estimated_fee_krw: fee,
            estimated_tax_krw: FixedPoint::ZERO,
            estimated_net_cash_krw: fp_neg(outlay)?,
        });
    }

    let planned_buy_outlay = fp_add(buy_notional, buy_fee)?;
    if remaining_cash.is_negative() || planned_buy_outlay > available_buy_cash {
        return Err(ExecutionError::InvalidInput(
            "planned buys exceed available sell-first cash".to_owned(),
        ));
    }

    let lot_drag = lot_quantization_l1_drag(
        &projected_shares,
        &closes_fp,
        pretrade_nav,
        &weights,
        signal.cash_ppm,
    )?;
    let lot_drag_warning = lot_drag > FixedPoint::from_i128(6, 2)?;
    if lot_drag_warning {
        warnings.push(format!(
            "lot_quantization_l1_drag {:.6} exceeds 6% small-account threshold",
            lot_drag.to_f64()
        ));
    }

    let mut signal_meta: BTreeMap<String, String> = BTreeMap::new();
    signal_meta.insert(
        "strategy_config_id".to_owned(),
        signal.strategy_config_id.clone(),
    );
    signal_meta.insert(
        "published_run_id".to_owned(),
        signal.published_run_id.clone(),
    );
    signal_meta.insert("strategy_id".to_owned(), signal.strategy_id.clone());
    signal_meta.insert(
        "strategy_version".to_owned(),
        signal.strategy_version.clone(),
    );
    signal_meta.insert(
        "target_snapshot_sha256".to_owned(),
        signal.target_snapshot_sha256.clone(),
    );
    signal_meta.insert(
        "recommendation_as_of".to_owned(),
        signal.recommendation_as_of.to_string(),
    );
    signal_meta.insert(
        "execution_date".to_owned(),
        signal.execution_date.to_string(),
    );
    signal_meta.insert("observed_at".to_owned(), signal.observed_at.to_string());

    let mut assumptions: BTreeMap<String, String> = BTreeMap::new();
    assumptions.insert("cost_bps".to_owned(), cost_bps.to_string());
    assumptions.insert("limit_buffer_bps".to_owned(), limit_buffer_bps.to_string());

    Ok(OrderSheet {
        schema: ORDER_SHEET_SCHEMA.to_owned(),
        tax_mode,
        buy_gate_rule: "halt_all_buys_until_all_sells_fill".to_owned(),
        signal: signal_meta,
        assumptions,
        pretrade_nav_krw: pretrade_nav,
        initial_cash_krw: account.cash_krw,
        available_buy_cash_krw: available_buy_cash,
        remaining_cash_krw: remaining_cash,
        estimated_sell_notional_krw: sell_notional,
        estimated_sell_fee_krw: sell_fee,
        estimated_sell_tax_krw: sell_tax,
        estimated_sell_net_proceeds_krw: sell_net_proceeds,
        estimated_buy_notional_krw: buy_notional,
        estimated_buy_fee_krw: buy_fee,
        estimated_total_fee_krw: fp_add(sell_fee, buy_fee)?,
        estimated_total_tax_krw: sell_tax,
        planned_buy_notional_plus_fee_krw: planned_buy_outlay,
        planned_buy_within_available_cash: planned_buy_outlay <= available_buy_cash,
        reference_closes_krw: closes_i64,
        target_weights_ppm: weights,
        target_cash_ppm: signal.cash_ppm,
        current_shares: holdings,
        target_shares,
        projected_shares,
        avg_cost_krw: account.avg_cost_krw.clone(),
        orders,
        lot_quantization_l1_drag: lot_drag,
        lot_drag_warning,
        warnings,
    })
}

fn checked_qty_add(target: &mut u64, value: u64) -> Result<(), ExecutionError> {
    *target = target
        .checked_add(value)
        .ok_or_else(|| ExecutionError::InvalidInput("quantity overflow".to_owned()))?;
    Ok(())
}

fn reference_close_fp(
    sheet: &OrderSheet,
    instrument: &InstrumentId,
) -> Result<FixedPoint, ExecutionError> {
    let close = sheet
        .reference_closes_krw
        .get(instrument)
        .copied()
        .ok_or_else(|| ExecutionError::MissingReferenceClose(instrument.clone()))?;
    Ok(FixedPoint::from_int(close))
}

fn ratio_diff_bps(
    price: FixedPoint,
    reference: FixedPoint,
    buy_side: bool,
) -> Result<FixedPoint, ExecutionError> {
    let ratio = divide_fixed(price, reference, EXEC_RATIO_SCALE)?;
    let delta = if buy_side {
        fp_sub(ratio, FixedPoint::ONE)?
    } else {
        fp_sub(FixedPoint::ONE, ratio)?
    };
    fp_mul(delta, FixedPoint::from_int(10_000))
}

pub fn reconcile_live_journal(
    sheet: &OrderSheet,
    fills: &[ManualExecutionFill],
    session_opens: &BTreeMap<InstrumentId, i64>,
) -> Result<LiveJournalReconciliation, ExecutionError> {
    let instruments = etf11_instruments();
    let mut planned_sell: BTreeMap<InstrumentId, u64> = BTreeMap::new();
    let mut planned_buy: BTreeMap<InstrumentId, u64> = BTreeMap::new();
    let mut sell_quantity: BTreeMap<InstrumentId, u64> = BTreeMap::new();
    let mut buy_quantity: BTreeMap<InstrumentId, u64> = BTreeMap::new();
    let mut fill_quantity_by_symbol: BTreeMap<InstrumentId, u64> = BTreeMap::new();
    let mut fill_notional_by_symbol: BTreeMap<InstrumentId, FixedPoint> = BTreeMap::new();
    for instrument in &instruments {
        planned_sell.insert(instrument.clone(), 0);
        planned_buy.insert(instrument.clone(), 0);
        sell_quantity.insert(instrument.clone(), 0);
        buy_quantity.insert(instrument.clone(), 0);
        fill_quantity_by_symbol.insert(instrument.clone(), 0);
        fill_notional_by_symbol.insert(instrument.clone(), FixedPoint::ZERO);
    }

    for order in &sheet.orders {
        let target = match order.side {
            OrderSide::Sell => planned_sell.get_mut(&order.instrument_id),
            OrderSide::Buy => planned_buy.get_mut(&order.instrument_id),
        };
        let entry = target.ok_or_else(|| {
            ExecutionError::InvalidInput(format!(
                "planned order references unknown instrument {}",
                order.instrument_id
            ))
        })?;
        checked_qty_add(entry, order.quantity)?;
    }

    let mut sell_notional = FixedPoint::ZERO;
    let mut buy_notional = FixedPoint::ZERO;
    let mut actual_fee = FixedPoint::ZERO;
    let mut actual_tax = FixedPoint::ZERO;
    let mut total_fill_notional = FixedPoint::ZERO;
    for fill in fills {
        let notional = fp_mul(fill.avg_fill_price_krw, fp_u64(fill.filled_quantity)?)?;
        total_fill_notional = fp_add(total_fill_notional, notional)?;
        let qty_entry = fill_quantity_by_symbol
            .get_mut(&fill.instrument_id)
            .ok_or_else(|| {
                ExecutionError::InvalidInput(format!(
                    "fill references unknown instrument {}",
                    fill.instrument_id
                ))
            })?;
        checked_qty_add(qty_entry, fill.filled_quantity)?;
        let notional_entry = fill_notional_by_symbol
            .get_mut(&fill.instrument_id)
            .ok_or_else(|| {
                ExecutionError::InvalidInput(format!(
                    "fill references unknown instrument {}",
                    fill.instrument_id
                ))
            })?;
        *notional_entry = fp_add(*notional_entry, notional)?;
        actual_fee = fp_add(actual_fee, fill.actual_fee_krw)?;
        actual_tax = fp_add(actual_tax, fill.actual_tax_krw)?;
        match fill.side {
            OrderSide::Sell => {
                let entry = sell_quantity.get_mut(&fill.instrument_id).ok_or_else(|| {
                    ExecutionError::InvalidInput(format!(
                        "fill references unknown instrument {}",
                        fill.instrument_id
                    ))
                })?;
                checked_qty_add(entry, fill.filled_quantity)?;
                sell_notional = fp_add(sell_notional, notional)?;
            }
            OrderSide::Buy => {
                let entry = buy_quantity.get_mut(&fill.instrument_id).ok_or_else(|| {
                    ExecutionError::InvalidInput(format!(
                        "fill references unknown instrument {}",
                        fill.instrument_id
                    ))
                })?;
                checked_qty_add(entry, fill.filled_quantity)?;
                buy_notional = fp_add(buy_notional, notional)?;
            }
        }
    }

    let mut warnings: Vec<String> = Vec::new();
    let mut unfilled_sell_count = 0usize;
    let mut unfilled_buy_count = 0usize;
    for instrument in &instruments {
        let planned = *planned_sell.get(instrument).unwrap_or(&0);
        let filled = *sell_quantity.get(instrument).unwrap_or(&0);
        if planned > 0 && filled < planned {
            unfilled_sell_count += 1;
        }
        let planned = *planned_buy.get(instrument).unwrap_or(&0);
        let filled = *buy_quantity.get(instrument).unwrap_or(&0);
        if planned > 0 && filled < planned {
            unfilled_buy_count += 1;
        }
    }
    let sell_phase_incomplete = unfilled_sell_count > 0;
    let buy_while_sell_incomplete_violation = sell_phase_incomplete
        && fills
            .iter()
            .any(|fill| fill.side == OrderSide::Buy && fill.filled_quantity > 0);
    if sell_phase_incomplete {
        warnings.push(format!(
            "sell phase incomplete: {unfilled_sell_count} planned sell order(s) unfilled or partial"
        ));
    }
    if buy_while_sell_incomplete_violation {
        warnings.push(
            "buy fills occurred while sell phase is incomplete; halt all buys until all sells fill"
                .to_owned(),
        );
    }

    let mut fill_reconciliations: Vec<ReconciliationRow> = Vec::new();
    let mut total_close_slippage = FixedPoint::ZERO;
    let mut close_reference_notional = FixedPoint::ZERO;
    let mut total_open_slippage = FixedPoint::ZERO;
    let mut open_reference_notional = FixedPoint::ZERO;
    let mut has_open_data = false;
    for fill in fills {
        let symbol = &fill.instrument_id;
        let reference = reference_close_fp(sheet, symbol)?;
        let quantity = fp_u64(fill.filled_quantity)?;
        let price = fill.avg_fill_price_krw;
        let (close_slippage, close_bps, planned_quantity) = if fill.filled_quantity == 0 {
            let planned_quantity = match fill.side {
                OrderSide::Buy => *planned_buy.get(symbol).unwrap_or(&0),
                OrderSide::Sell => *planned_sell.get(symbol).unwrap_or(&0),
            };
            (FixedPoint::ZERO, None, planned_quantity)
        } else if fill.side == OrderSide::Buy {
            let slippage = fp_mul(fp_sub(price, reference)?, quantity)?;
            let bps = ratio_diff_bps(price, reference, true)?;
            (slippage, Some(bps), *planned_buy.get(symbol).unwrap_or(&0))
        } else {
            let slippage = fp_mul(fp_sub(reference, price)?, quantity)?;
            let bps = ratio_diff_bps(price, reference, false)?;
            (slippage, Some(bps), *planned_sell.get(symbol).unwrap_or(&0))
        };
        total_close_slippage = fp_add(total_close_slippage, close_slippage)?;
        close_reference_notional = fp_add(close_reference_notional, fp_mul(quantity, reference)?)?;
        let open_price = fill.session_open_krw.or_else(|| {
            session_opens
                .get(symbol)
                .map(|open| FixedPoint::from_int(*open))
        });
        let mut open_slippage: Option<FixedPoint> = None;
        let mut open_bps: Option<FixedPoint> = None;
        if let Some(open_price) = open_price
            && fill.filled_quantity > 0
        {
            has_open_data = true;
            if fill.side == OrderSide::Buy {
                let slippage = fp_mul(fp_sub(price, open_price)?, quantity)?;
                let bps = ratio_diff_bps(price, open_price, true)?;
                open_slippage = Some(slippage);
                open_bps = Some(bps);
                total_open_slippage = fp_add(total_open_slippage, slippage)?;
            } else {
                let slippage = fp_mul(fp_sub(open_price, price)?, quantity)?;
                let bps = ratio_diff_bps(price, open_price, false)?;
                open_slippage = Some(slippage);
                open_bps = Some(bps);
                total_open_slippage = fp_add(total_open_slippage, slippage)?;
            }
            open_reference_notional =
                fp_add(open_reference_notional, fp_mul(quantity, open_price)?)?;
        }
        fill_reconciliations.push(ReconciliationRow {
            instrument_id: symbol.clone(),
            side: fill.side,
            filled_quantity: fill.filled_quantity,
            planned_quantity,
            avg_fill_price_krw: price,
            actual_fee_krw: fill.actual_fee_krw,
            actual_tax_krw: fill.actual_tax_krw,
            slippage_vs_close_krw: close_slippage,
            slippage_vs_close_bps: close_bps,
            session_open_krw: open_price,
            slippage_vs_open_krw: open_slippage,
            slippage_vs_open_bps: open_bps,
        });
    }

    let mut sell_notional_by_symbol: BTreeMap<InstrumentId, FixedPoint> = BTreeMap::new();
    let mut sell_fee_by_symbol: BTreeMap<InstrumentId, FixedPoint> = BTreeMap::new();
    for instrument in &instruments {
        sell_notional_by_symbol.insert(instrument.clone(), FixedPoint::ZERO);
        sell_fee_by_symbol.insert(instrument.clone(), FixedPoint::ZERO);
    }
    for fill in fills {
        if fill.side == OrderSide::Sell && fill.filled_quantity > 0 {
            let notional = fp_mul(fill.avg_fill_price_krw, fp_u64(fill.filled_quantity)?)?;
            if let Some(entry) = sell_notional_by_symbol.get_mut(&fill.instrument_id) {
                *entry = fp_add(*entry, notional)?;
            }
            if let Some(entry) = sell_fee_by_symbol.get_mut(&fill.instrument_id) {
                *entry = fp_add(*entry, fill.actual_fee_krw)?;
            }
        }
    }
    let mut expected_tax = FixedPoint::ZERO;
    for instrument in &instruments {
        let quantity = *sell_quantity.get(instrument).unwrap_or(&0);
        if quantity == 0 {
            continue;
        }
        let average_cost = match sheet.avg_cost_krw.get(instrument) {
            Some(value) => *value,
            None => {
                if sheet.tax_mode == TaxMode::KrIndividual
                    && instrument.is_kr_taxable_non_equity_etf()
                {
                    warnings.push(format!(
                        "avg_cost_krw missing for taxable sell {}; assuming zero cost basis",
                        instrument.canonical()
                    ));
                }
                FixedPoint::ZERO
            }
        };
        let proceeds = *sell_notional_by_symbol
            .get(instrument)
            .unwrap_or(&FixedPoint::ZERO);
        let fee = *sell_fee_by_symbol
            .get(instrument)
            .unwrap_or(&FixedPoint::ZERO);
        expected_tax = fp_add(
            expected_tax,
            sell_realized_gain_tax(
                instrument,
                proceeds,
                quantity,
                average_cost,
                fee,
                sheet.tax_mode,
            )?,
        )?;
    }

    let assumed_isa_cost = fp_mul(total_fill_notional, FixedPoint::from_i128(15, 4)?)?;
    let fee_diff = fp_sub(actual_fee, assumed_isa_cost)?;
    let fee_diff_bps = if total_fill_notional.is_positive() {
        fp_mul(
            divide_fixed(fee_diff, total_fill_notional, EXEC_RATIO_SCALE)?,
            FixedPoint::from_int(10_000),
        )?
    } else {
        FixedPoint::ZERO
    };
    let total_actual_drag = fp_add(fp_add(actual_fee, actual_tax)?, total_close_slippage)?;

    let mut post_shares: BTreeMap<InstrumentId, u64> = BTreeMap::new();
    for instrument in &instruments {
        let current = *sheet.current_shares.get(instrument).unwrap_or(&0);
        let bought = *buy_quantity.get(instrument).unwrap_or(&0);
        let sold = *sell_quantity.get(instrument).unwrap_or(&0);
        let remaining = i128::from(current) + i128::from(bought) - i128::from(sold);
        if remaining < 0 {
            return Err(ExecutionError::Oversell(instrument.clone()));
        }
        let remaining = u64::try_from(remaining).map_err(|_| {
            ExecutionError::InvalidInput(format!("post-fill shares overflow for {instrument}"))
        })?;
        post_shares.insert(instrument.clone(), remaining);
    }

    let mut ending_cash = sheet.initial_cash_krw;
    ending_cash = fp_add(ending_cash, sell_notional)?;
    ending_cash = fp_sub(ending_cash, buy_notional)?;
    ending_cash = fp_sub(ending_cash, actual_fee)?;
    ending_cash = fp_sub(ending_cash, actual_tax)?;

    let mut mark_prices: BTreeMap<InstrumentId, FixedPoint> = BTreeMap::new();
    let mut reference_closes_fp: BTreeMap<InstrumentId, FixedPoint> = BTreeMap::new();
    for instrument in &instruments {
        let reference = reference_close_fp(sheet, instrument)?;
        reference_closes_fp.insert(instrument.clone(), reference);
        let filled_quantity = *fill_quantity_by_symbol.get(instrument).unwrap_or(&0);
        let mark = if filled_quantity > 0 {
            let filled_notional = *fill_notional_by_symbol
                .get(instrument)
                .unwrap_or(&FixedPoint::ZERO);
            divide_fixed(filled_notional, fp_u64(filled_quantity)?, MARK_PRICE_SCALE)?
        } else {
            reference
        };
        mark_prices.insert(instrument.clone(), mark);
    }

    let mut ending_nav = ending_cash;
    for instrument in &instruments {
        let shares = *post_shares.get(instrument).unwrap_or(&0);
        let mark = *mark_prices.get(instrument).unwrap_or(&FixedPoint::ZERO);
        ending_nav = fp_add(ending_nav, fp_mul(fp_u64(shares)?, mark)?)?;
    }
    let mut pretrade_nav = sheet.initial_cash_krw;
    for instrument in &instruments {
        let shares = *sheet.current_shares.get(instrument).unwrap_or(&0);
        let reference = *reference_closes_fp
            .get(instrument)
            .unwrap_or(&FixedPoint::ZERO);
        pretrade_nav = fp_add(pretrade_nav, fp_mul(fp_u64(shares)?, reference)?)?;
    }
    if !pretrade_nav.is_positive() {
        return Err(ExecutionError::InvalidInput(
            "pretrade NAV must be positive".to_owned(),
        ));
    }
    let mut market_pnl = FixedPoint::ZERO;
    for instrument in &instruments {
        let shares = *sheet.current_shares.get(instrument).unwrap_or(&0);
        let reference = *reference_closes_fp
            .get(instrument)
            .unwrap_or(&FixedPoint::ZERO);
        let mark = *mark_prices.get(instrument).unwrap_or(&FixedPoint::ZERO);
        market_pnl = fp_add(
            market_pnl,
            fp_mul(fp_sub(mark, reference)?, fp_u64(shares)?)?,
        )?;
    }
    for fill in fills {
        let mark = *mark_prices.get(&fill.instrument_id).ok_or_else(|| {
            ExecutionError::InvalidInput(format!(
                "fill references unknown instrument {}",
                fill.instrument_id
            ))
        })?;
        let quantity = fp_u64(fill.filled_quantity)?;
        let adjustment = match fill.side {
            OrderSide::Sell => fp_mul(fp_sub(fill.avg_fill_price_krw, mark)?, quantity)?,
            OrderSide::Buy => fp_mul(fp_sub(mark, fill.avg_fill_price_krw)?, quantity)?,
        };
        market_pnl = fp_add(market_pnl, adjustment)?;
    }
    let expected_nav = fp_sub(
        fp_sub(fp_add(pretrade_nav, market_pnl)?, actual_fee)?,
        actual_tax,
    )?;
    let conservation_error = fp_sub(ending_nav, expected_nav)?;

    let realized_lot_drag = lot_quantization_l1_drag(
        &post_shares,
        &reference_closes_fp,
        pretrade_nav,
        &sheet.target_weights_ppm,
        sheet.target_cash_ppm,
    )?;
    let lot_drag_vs_plan = fp_sub(realized_lot_drag, sheet.lot_quantization_l1_drag)?;

    let close_slippage_bps = if close_reference_notional.is_positive() {
        fp_mul(
            divide_fixed(
                total_close_slippage,
                close_reference_notional,
                EXEC_RATIO_SCALE,
            )?,
            FixedPoint::from_int(10_000),
        )?
    } else {
        FixedPoint::ZERO
    };
    let open_slippage_krw = if has_open_data {
        Some(total_open_slippage)
    } else {
        None
    };
    let open_slippage_bps = if has_open_data && open_reference_notional.is_positive() {
        Some(fp_mul(
            divide_fixed(
                total_open_slippage,
                open_reference_notional,
                EXEC_RATIO_SCALE,
            )?,
            FixedPoint::from_int(10_000),
        )?)
    } else {
        None
    };

    Ok(LiveJournalReconciliation {
        schema: RECONCILIATION_SCHEMA.to_owned(),
        account_type: sheet.account_type().to_owned(),
        sell_phase_incomplete,
        unfilled_sell_count,
        unfilled_buy_count,
        unfilled_order_count: unfilled_sell_count + unfilled_buy_count,
        buy_while_sell_incomplete_violation,
        assumed_isa_15bp_cost_krw: assumed_isa_cost,
        actual_fee_krw: actual_fee,
        fee_vs_isa_15bp_diff_krw: fee_diff,
        fee_vs_isa_15bp_diff_bps: fee_diff_bps,
        expected_tax_krw: expected_tax,
        actual_tax_krw: actual_tax,
        tax_diff_krw: fp_sub(actual_tax, expected_tax)?,
        realized_slippage_vs_close_krw: total_close_slippage,
        realized_slippage_vs_close_bps: close_slippage_bps,
        realized_slippage_vs_open_krw: open_slippage_krw,
        realized_slippage_vs_open_bps: open_slippage_bps,
        total_actual_drag_krw: total_actual_drag,
        total_vs_isa_15bp_diff_krw: fp_sub(total_actual_drag, assumed_isa_cost)?,
        pretrade_nav_krw: pretrade_nav,
        ending_cash_krw: ending_cash,
        ending_nav_krw: ending_nav,
        market_pnl_krw: market_pnl,
        accounting_conservation_error_krw: conservation_error,
        post_fill_holdings: post_shares,
        lot_quantization_l1_drag: realized_lot_drag,
        planned_lot_quantization_l1_drag: sheet.lot_quantization_l1_drag,
        lot_drag_vs_plan_diff: lot_drag_vs_plan,
        fill_reconciliations,
        warnings,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VtsPriceMode {
    PriorClose,
    BufferLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SafetyLimitsPolicy {
    Vts,
    LiveStrict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtsSafetyLimits {
    pub kill_switch: bool,
    pub min_dispersed_nav_krw: i64,
    pub max_concentrated_positions: usize,
    pub max_account_nav_krw: Option<i64>,
    pub max_single_order_krw: Option<i64>,
    pub max_daily_turnover_bps: Option<u32>,
    pub max_daily_orders: Option<usize>,
    pub max_reference_gap_bps: Option<u32>,
}

impl Default for VtsSafetyLimits {
    fn default() -> Self {
        Self {
            kill_switch: false,
            min_dispersed_nav_krw: 5_000_000,
            max_concentrated_positions: 3,
            max_account_nav_krw: None,
            max_single_order_krw: None,
            max_daily_turnover_bps: None,
            max_daily_orders: None,
            max_reference_gap_bps: None,
        }
    }
}

impl VtsSafetyLimits {
    pub fn new() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VtsBlockReason {
    KillSwitchActive,
    MandatoryCapMissing,
    AllowedSymbolsEmpty,
    UnknownHoldingSymbol,
    NetAssetUnavailable,
    AccountNavCapExceeded,
    LotQuantizationGuardBlocked,
    ReferencePriceGapExceeded,
    QuantityNotOrderable,
    SingleOrderCapExceeded,
    DailyTurnoverCapExceeded,
    DailyOrderCountCapExceeded,
    InvalidPrice,
    InvalidSignal,
    StrategyMismatch,
    ExecutionModeMismatch,
}

impl VtsBlockReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::KillSwitchActive => "kill_switch_active",
            Self::MandatoryCapMissing => "mandatory_cap_missing",
            Self::AllowedSymbolsEmpty => "allowed_symbols_empty",
            Self::UnknownHoldingSymbol => "unknown_holding_symbol",
            Self::NetAssetUnavailable => "net_asset_unavailable",
            Self::AccountNavCapExceeded => "account_nav_cap_exceeded",
            Self::LotQuantizationGuardBlocked => "lot_quantization_guard_blocked",
            Self::ReferencePriceGapExceeded => "reference_price_gap_exceeded",
            Self::QuantityNotOrderable => "quantity_not_orderable",
            Self::SingleOrderCapExceeded => "single_order_cap_exceeded",
            Self::DailyTurnoverCapExceeded => "daily_turnover_cap_exceeded",
            Self::DailyOrderCountCapExceeded => "daily_order_count_cap_exceeded",
            Self::InvalidPrice => "invalid_price",
            Self::InvalidSignal => "invalid_signal",
            Self::StrategyMismatch => "strategy_mismatch",
            Self::ExecutionModeMismatch => "execution_mode_mismatch",
        }
    }
}

impl std::fmt::Display for VtsBlockReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for VtsBlockReason {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtsHoldingState {
    pub instrument_id: InstrumentId,
    pub quantity: u64,
    pub orderable_quantity: u64,
    pub reference_price_krw: Option<i64>,
}

pub type VtsHolding = VtsHoldingState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtsBalanceState {
    pub nass_amt: i64,
    pub holdings: Vec<VtsHoldingState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VtsRebalanceState {
    NoTrade,
    Planned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtsRebalanceLeg {
    pub instrument_id: InstrumentId,
    pub symbol: String,
    pub side: OrderSide,
    pub planned_quantity: u64,
    pub limit_price_krw: i64,
    pub notional_krw: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtsRebalancePlan {
    pub account_nav_krw: i64,
    pub state: VtsRebalanceState,
    pub legs: Vec<VtsRebalanceLeg>,
}

impl VtsRebalancePlan {
    pub fn is_no_trade(&self) -> bool {
        self.state == VtsRebalanceState::NoTrade
    }

    pub fn legs(&self) -> &[VtsRebalanceLeg] {
        &self.legs
    }
}

fn valid_vts_price(close_krw: i64) -> bool {
    (1..=1_000_000_000).contains(&close_krw) && (close_krw < 2_000 || close_krw % 5 == 0)
}

fn compute_vts_limit_price(
    close_krw: i64,
    side: OrderSide,
    price_mode: VtsPriceMode,
    limit_buffer_bps: u16,
) -> Result<i64, VtsBlockReason> {
    if !valid_vts_price(close_krw) {
        return Err(VtsBlockReason::InvalidPrice);
    }
    match price_mode {
        VtsPriceMode::PriorClose => Ok(close_krw),
        VtsPriceMode::BufferLimit => {
            if limit_buffer_bps > 500 {
                return Err(VtsBlockReason::InvalidPrice);
            }
            let factor_bps = match side {
                OrderSide::Buy => 10_000i64 + i64::from(limit_buffer_bps),
                OrderSide::Sell => 10_000i64 - i64::from(limit_buffer_bps),
            };
            let raw = FixedPoint::from_i128(i128::from(close_krw) * i128::from(factor_bps), 4)
                .map_err(|_| VtsBlockReason::InvalidPrice)?;
            snap_krx_limit_price(raw, side).map_err(|_| VtsBlockReason::InvalidPrice)
        }
    }
}

pub fn plan_vts_rebalance(
    signal: &SignalV2Input,
    balance: &VtsBalanceState,
    limits: &VtsSafetyLimits,
    price_mode: VtsPriceMode,
    limit_buffer_bps: u16,
    existing_daily_orders: usize,
) -> Result<VtsRebalancePlan, VtsBlockReason> {
    let allowed_symbols: BTreeSet<InstrumentId> = etf11_instruments().into_iter().collect();
    plan_rebalance_with_required(
        signal,
        balance,
        &allowed_symbols,
        limits,
        SafetyLimitsPolicy::Vts,
        price_mode,
        limit_buffer_bps,
        existing_daily_orders,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn plan_rebalance(
    signal: &SignalV2Input,
    balance: &VtsBalanceState,
    allowed_symbols: &BTreeSet<InstrumentId>,
    limits: &VtsSafetyLimits,
    policy: SafetyLimitsPolicy,
    price_mode: VtsPriceMode,
    limit_buffer_bps: u16,
    existing_daily_orders: usize,
) -> Result<VtsRebalancePlan, VtsBlockReason> {
    plan_rebalance_with_required(
        signal,
        balance,
        allowed_symbols,
        limits,
        policy,
        price_mode,
        limit_buffer_bps,
        existing_daily_orders,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn plan_rebalance_with_required(
    signal: &SignalV2Input,
    balance: &VtsBalanceState,
    allowed_symbols: &BTreeSet<InstrumentId>,
    limits: &VtsSafetyLimits,
    policy: SafetyLimitsPolicy,
    price_mode: VtsPriceMode,
    limit_buffer_bps: u16,
    existing_daily_orders: usize,
    require_all_allowed_targets: bool,
) -> Result<VtsRebalancePlan, VtsBlockReason> {
    if limits.kill_switch {
        return Err(VtsBlockReason::KillSwitchActive);
    }
    if policy == SafetyLimitsPolicy::LiveStrict
        && (limits.max_account_nav_krw.is_none()
            || limits.max_single_order_krw.is_none()
            || limits.max_daily_turnover_bps.is_none()
            || limits.max_daily_orders.is_none()
            || limits.max_reference_gap_bps.is_none())
    {
        return Err(VtsBlockReason::MandatoryCapMissing);
    }
    if allowed_symbols.is_empty() {
        return Err(VtsBlockReason::AllowedSymbolsEmpty);
    }

    let mut current_quantities: BTreeMap<InstrumentId, u64> = BTreeMap::new();
    for instrument in allowed_symbols {
        current_quantities.insert(instrument.clone(), 0);
    }
    let mut holdings_by_symbol: BTreeMap<InstrumentId, VtsHoldingState> = BTreeMap::new();
    for holding in &balance.holdings {
        if holding.quantity > 0 && !allowed_symbols.contains(&holding.instrument_id) {
            return Err(VtsBlockReason::UnknownHoldingSymbol);
        }
        if allowed_symbols.contains(&holding.instrument_id) {
            current_quantities.insert(holding.instrument_id.clone(), holding.quantity);
            holdings_by_symbol.insert(holding.instrument_id.clone(), holding.clone());
        }
    }

    if balance.nass_amt <= 0 {
        return Err(VtsBlockReason::NetAssetUnavailable);
    }
    let account_nav = balance.nass_amt;
    if let Some(cap) = limits.max_account_nav_krw
        && account_nav > cap
    {
        return Err(VtsBlockReason::AccountNavCapExceeded);
    }

    let active_target_count = signal
        .targets
        .iter()
        .filter(|target| target.weight_ppm > 0)
        .count();
    if account_nav < limits.min_dispersed_nav_krw
        && active_target_count > limits.max_concentrated_positions
    {
        return Err(VtsBlockReason::LotQuantizationGuardBlocked);
    }

    if price_mode == VtsPriceMode::BufferLimit && limit_buffer_bps > 500 {
        return Err(VtsBlockReason::InvalidPrice);
    }
    if signal.targets.is_empty() {
        return Err(VtsBlockReason::InvalidSignal);
    }
    let mut seen_targets: BTreeSet<InstrumentId> = BTreeSet::new();
    let mut weight_sum: u64 = 0;
    for target in &signal.targets {
        if !allowed_symbols.contains(&target.instrument_id) {
            return Err(VtsBlockReason::InvalidSignal);
        }
        if !seen_targets.insert(target.instrument_id.clone()) {
            return Err(VtsBlockReason::InvalidSignal);
        }
        if target.weight_ppm > 1_000_000 {
            return Err(VtsBlockReason::InvalidSignal);
        }
        if !valid_vts_price(target.close_krw) {
            return Err(VtsBlockReason::InvalidPrice);
        }
        weight_sum += u64::from(target.weight_ppm);
    }
    if require_all_allowed_targets && seen_targets.len() != allowed_symbols.len() {
        return Err(VtsBlockReason::InvalidSignal);
    }
    for holding in &balance.holdings {
        if holding.quantity > 0 && !seen_targets.contains(&holding.instrument_id) {
            return Err(VtsBlockReason::InvalidSignal);
        }
    }
    if weight_sum + u64::from(signal.cash_ppm) != 1_000_000 {
        return Err(VtsBlockReason::InvalidSignal);
    }

    if let Some(max_gap_bps) = limits.max_reference_gap_bps {
        for target in &signal.targets {
            if let Some(holding) = holdings_by_symbol.get(&target.instrument_id)
                && let Some(reference_price) = holding.reference_price_krw
            {
                let diff = (i128::from(reference_price) - i128::from(target.close_krw)).abs();
                if diff * 10_000 > i128::from(max_gap_bps) * i128::from(target.close_krw) {
                    return Err(VtsBlockReason::ReferencePriceGapExceeded);
                }
            }
        }
    }

    let mut changes: Vec<VtsRebalanceLeg> = Vec::new();
    for target in &signal.targets {
        let buy_price = compute_vts_limit_price(
            target.close_krw,
            OrderSide::Buy,
            price_mode,
            limit_buffer_bps,
        )?;
        let sell_price = compute_vts_limit_price(
            target.close_krw,
            OrderSide::Sell,
            price_mode,
            limit_buffer_bps,
        )?;
        let numerator = i128::from(account_nav) * i128::from(target.weight_ppm);
        let denominator = 1_000_000i128 * i128::from(buy_price);
        let target_quantity = numerator / denominator;
        let target_quantity =
            u64::try_from(target_quantity).map_err(|_| VtsBlockReason::InvalidSignal)?;
        let current = *current_quantities.get(&target.instrument_id).unwrap_or(&0);
        let delta = i128::from(target_quantity) - i128::from(current);
        if delta == 0 {
            continue;
        }
        let side = if delta > 0 {
            OrderSide::Buy
        } else {
            OrderSide::Sell
        };
        let order_quantity = if delta > 0 {
            u64::try_from(delta).map_err(|_| VtsBlockReason::InvalidSignal)?
        } else {
            let wanted = u64::try_from(-delta).map_err(|_| VtsBlockReason::InvalidSignal)?;
            let orderable = holdings_by_symbol
                .get(&target.instrument_id)
                .map(|holding| holding.orderable_quantity)
                .unwrap_or(0);
            wanted.min(orderable)
        };
        if order_quantity == 0 {
            return Err(VtsBlockReason::QuantityNotOrderable);
        }
        let limit_price = match side {
            OrderSide::Buy => buy_price,
            OrderSide::Sell => sell_price,
        };
        let notional = i128::from(order_quantity)
            .checked_mul(i128::from(limit_price))
            .and_then(|value| i64::try_from(value).ok())
            .ok_or(VtsBlockReason::InvalidSignal)?;
        changes.push(VtsRebalanceLeg {
            instrument_id: target.instrument_id.clone(),
            symbol: target.instrument_id.symbol().to_owned(),
            side,
            planned_quantity: order_quantity,
            limit_price_krw: limit_price,
            notional_krw: notional,
        });
    }

    let mut sells: Vec<VtsRebalanceLeg> = changes
        .iter()
        .filter(|leg| leg.side == OrderSide::Sell)
        .cloned()
        .collect();
    let mut buys: Vec<VtsRebalanceLeg> = changes
        .iter()
        .filter(|leg| leg.side == OrderSide::Buy)
        .cloned()
        .collect();
    let sort_key = |left: &VtsRebalanceLeg, right: &VtsRebalanceLeg| {
        right
            .notional_krw
            .cmp(&left.notional_krw)
            .then_with(|| left.symbol.cmp(&right.symbol))
    };
    sells.sort_by(sort_key);
    buys.sort_by(sort_key);
    let mut legs = sells;
    legs.extend(buys);

    if let Some(cap) = limits.max_single_order_krw
        && legs
            .iter()
            .any(|leg| i128::from(leg.notional_krw) > i128::from(cap))
    {
        return Err(VtsBlockReason::SingleOrderCapExceeded);
    }
    let total_turnover: i128 = legs.iter().map(|leg| i128::from(leg.notional_krw)).sum();
    if let Some(max_turnover_bps) = limits.max_daily_turnover_bps
        && total_turnover * 10_000 > i128::from(max_turnover_bps) * i128::from(account_nav)
    {
        return Err(VtsBlockReason::DailyTurnoverCapExceeded);
    }
    if let Some(max_daily_orders) = limits.max_daily_orders
        && existing_daily_orders.saturating_add(legs.len()) > max_daily_orders
    {
        return Err(VtsBlockReason::DailyOrderCountCapExceeded);
    }

    let state = if legs.is_empty() {
        VtsRebalanceState::NoTrade
    } else {
        VtsRebalanceState::Planned
    };
    Ok(VtsRebalancePlan {
        account_nav_krw: account_nav,
        state,
        legs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instrument(symbol: &str) -> InstrumentId {
        InstrumentId::from_krx_symbol(symbol).unwrap()
    }

    fn signal_with(
        weights: &[(&str, u32)],
        closes: &[(&str, i64)],
        cash_ppm: u32,
    ) -> SignalV2Input {
        let mut targets = Vec::new();
        for canonical in KR_ETF_CORE_INSTRUMENTS {
            let instrument_id = InstrumentId::parse(canonical).unwrap();
            let weight = weights
                .iter()
                .find(|(symbol, _)| *symbol == instrument_id.symbol())
                .map(|(_, weight)| *weight)
                .unwrap_or(0);
            let close_krw = closes
                .iter()
                .find(|(symbol, _)| *symbol == instrument_id.symbol())
                .map(|(_, close)| *close)
                .unwrap_or(10_000);
            targets.push(SignalTargetInput {
                instrument_id,
                weight_ppm: weight,
                close_krw,
            });
        }
        SignalV2Input {
            strategy_config_id: "cfg".to_owned(),
            published_run_id: "run".to_owned(),
            strategy_id: "etf11".to_owned(),
            strategy_version: "v2".to_owned(),
            target_snapshot_sha256: "sha256:00".to_owned(),
            recommendation_as_of: TradingDate::parse("2026-01-01").unwrap(),
            execution_date: TradingDate::parse("2026-01-02").unwrap(),
            observed_at: UtcTimestamp::parse_rfc3339("2026-01-02T00:00:00Z").unwrap(),
            cash_ppm,
            targets,
        }
    }

    fn fixed(value: i64) -> FixedPoint {
        FixedPoint::from_int(value)
    }

    fn fp_mul_qty(quantity: u64, price: FixedPoint) -> FixedPoint {
        FixedPoint::from_i128(i128::from(quantity), 0)
            .unwrap()
            .checked_mul(price)
            .unwrap()
    }

    fn vts_balance(nass_amt: i64, holdings: Vec<VtsHoldingState>) -> VtsBalanceState {
        VtsBalanceState { nass_amt, holdings }
    }

    fn holding(
        symbol: &str,
        quantity: u64,
        orderable_quantity: u64,
        reference_price_krw: Option<i64>,
    ) -> VtsHoldingState {
        VtsHoldingState {
            instrument_id: instrument(symbol),
            quantity,
            orderable_quantity,
            reference_price_krw,
        }
    }

    #[test]
    fn rejects_forbidden_credential_keys_recursively_case_insensitively() {
        let safe = serde_json::json!({
            "cash_krw": 1000000,
            "holdings": {"069500": 10},
            "nested": [{"note": "ok"}]
        });
        assert!(reject_forbidden_credential_keys(&safe).is_ok());

        let direct = serde_json::json!({"CANO": "50123456"});
        assert!(matches!(
            reject_forbidden_credential_keys(&direct),
            Err(ExecutionError::ForbiddenCredentialKey(_))
        ));

        let nested = serde_json::json!({
            "outer": [{"App_Secret": "secret"}]
        });
        assert!(matches!(
            reject_forbidden_credential_keys(&nested),
            Err(ExecutionError::ForbiddenCredentialKey(_))
        ));

        let kis_key = serde_json::json!({"KIS_APP_KEY": "value"});
        assert!(matches!(
            reject_forbidden_credential_keys(&kis_key),
            Err(ExecutionError::ForbiddenCredentialKey(_))
        ));

        let token = serde_json::json!({"account": {"Token": "value"}});
        assert!(matches!(
            reject_forbidden_credential_keys(&token),
            Err(ExecutionError::ForbiddenCredentialKey(_))
        ));
    }

    #[test]
    fn live_journal_plans_sell_first_with_tax_and_reconciles() {
        let signal = signal_with(&[("069500", 1_000_000)], &[], 0);
        let mut holdings = BTreeMap::new();
        holdings.insert(instrument("114260"), 1000);
        let mut avg_cost = BTreeMap::new();
        avg_cost.insert(instrument("114260"), fixed(8000));
        let account = ManualAccountState {
            cash_krw: fixed(10_000_000),
            holdings,
            avg_cost_krw: avg_cost,
        };
        let sheet = plan_live_journal(&signal, &account, TaxMode::KrIndividual, 15, 200).unwrap();

        assert_eq!(sheet.schema, ORDER_SHEET_SCHEMA);
        assert_eq!(sheet.buy_gate_rule, "halt_all_buys_until_all_sells_fill");
        assert_eq!(sheet.account_type(), "kr_individual");
        assert_eq!(sheet.orders[0].side, OrderSide::Sell);
        assert_eq!(sheet.orders[0].instrument_id, instrument("114260"));
        assert_eq!(sheet.orders[0].limit_price_krw, fixed(9800));
        assert!(sheet.orders[0].estimated_tax_krw > FixedPoint::ZERO);
        assert_eq!(
            sheet.estimated_sell_tax_krw,
            sheet.orders[0].estimated_tax_krw
        );
        assert!(sheet.orders.iter().any(
            |order| order.side == OrderSide::Buy && order.instrument_id == instrument("069500")
        ));
        assert!(sheet.planned_buy_within_available_cash);
        assert!(sheet.remaining_cash_krw >= FixedPoint::ZERO);

        let mut fills = Vec::new();
        for order in &sheet.orders {
            let notional = fp_mul_qty(order.quantity, order.limit_price_krw);
            let fee = fp_mul(notional, FixedPoint::from_i128(15, 4).unwrap()).unwrap();
            fills.push(ManualExecutionFill {
                instrument_id: order.instrument_id.clone(),
                side: order.side,
                filled_quantity: order.quantity,
                avg_fill_price_krw: order.limit_price_krw,
                actual_fee_krw: fee,
                actual_tax_krw: order.estimated_tax_krw,
                session_open_krw: Some(order.limit_price_krw),
            });
        }
        let opens = BTreeMap::new();
        let reconciliation = reconcile_live_journal(&sheet, &fills, &opens).unwrap();
        assert_eq!(reconciliation.schema, RECONCILIATION_SCHEMA);
        assert_eq!(reconciliation.unfilled_sell_count, 0);
        assert_eq!(reconciliation.unfilled_buy_count, 0);
        assert_eq!(reconciliation.unfilled_order_count, 0);
        assert!(!reconciliation.buy_while_sell_incomplete_violation);
        assert_eq!(
            reconciliation.expected_tax_krw,
            sheet.estimated_sell_tax_krw
        );
        assert_eq!(reconciliation.tax_diff_krw, FixedPoint::ZERO);
        assert_eq!(reconciliation.fee_vs_isa_15bp_diff_krw, FixedPoint::ZERO);
        assert!(reconciliation.accounting_conservation_error_krw.is_zero());
        let expected_buy_quantity = sheet
            .orders
            .iter()
            .find(|order| order.side == OrderSide::Buy)
            .unwrap()
            .quantity;
        assert_eq!(
            *reconciliation
                .post_fill_holdings
                .get(&instrument("069500"))
                .unwrap(),
            expected_buy_quantity
        );
        assert_eq!(
            *reconciliation
                .post_fill_holdings
                .get(&instrument("114260"))
                .unwrap(),
            0
        );
    }

    #[test]
    fn live_journal_warns_missing_avg_cost_and_lot_drag_threshold() {
        let signal = signal_with(
            &[
                ("069500", 333_333),
                ("102110", 333_333),
                ("229200", 333_334),
            ],
            &[
                ("069500", 100_000),
                ("102110", 100_000),
                ("229200", 100_000),
            ],
            0,
        );
        let account = ManualAccountState {
            cash_krw: fixed(1_000_000),
            holdings: BTreeMap::new(),
            avg_cost_krw: BTreeMap::new(),
        };
        let sheet = plan_live_journal(&signal, &account, TaxMode::Untaxed, 15, 0).unwrap();
        assert!(sheet.lot_drag_warning);
        assert!(
            sheet
                .warnings
                .iter()
                .any(|warning| warning.contains("lot_quantization_l1_drag"))
        );

        let mut holdings = BTreeMap::new();
        holdings.insert(instrument("114260"), 10);
        let taxable_signal = signal_with(&[("069500", 1_000_000)], &[], 0);
        let taxable_account = ManualAccountState {
            cash_krw: fixed(10_000_000),
            holdings,
            avg_cost_krw: BTreeMap::new(),
        };
        let taxable_sheet = plan_live_journal(
            &taxable_signal,
            &taxable_account,
            TaxMode::KrIndividual,
            15,
            200,
        )
        .unwrap();
        assert!(
            taxable_sheet
                .warnings
                .iter()
                .any(|warning| warning.contains("avg_cost_krw missing for taxable sell"))
        );
    }

    #[test]
    fn reconcile_flags_buy_while_sell_incomplete_and_rejects_oversell() {
        let signal = signal_with(&[("069500", 1_000_000)], &[], 0);
        let mut holdings = BTreeMap::new();
        holdings.insert(instrument("114260"), 1000);
        let mut avg_cost = BTreeMap::new();
        avg_cost.insert(instrument("114260"), fixed(8000));
        let account = ManualAccountState {
            cash_krw: fixed(10_000_000),
            holdings,
            avg_cost_krw: avg_cost,
        };
        let sheet = plan_live_journal(&signal, &account, TaxMode::KrIndividual, 15, 200).unwrap();
        let buy_order = sheet
            .orders
            .iter()
            .find(|order| order.side == OrderSide::Buy)
            .unwrap();
        let buy_fill = ManualExecutionFill {
            instrument_id: buy_order.instrument_id.clone(),
            side: OrderSide::Buy,
            filled_quantity: 1,
            avg_fill_price_krw: buy_order.limit_price_krw,
            actual_fee_krw: FixedPoint::ZERO,
            actual_tax_krw: FixedPoint::ZERO,
            session_open_krw: Some(fixed(10_000)),
        };
        let opens = BTreeMap::new();
        let reconciliation =
            reconcile_live_journal(&sheet, std::slice::from_ref(&buy_fill), &opens).unwrap();
        assert_eq!(reconciliation.unfilled_sell_count, 1);
        assert!(reconciliation.sell_phase_incomplete);
        assert!(reconciliation.buy_while_sell_incomplete_violation);
        assert!(reconciliation.accounting_conservation_error_krw.is_zero());

        let oversell = ManualExecutionFill {
            instrument_id: instrument("114260"),
            side: OrderSide::Sell,
            filled_quantity: 1001,
            avg_fill_price_krw: fixed(9800),
            actual_fee_krw: FixedPoint::ZERO,
            actual_tax_krw: FixedPoint::ZERO,
            session_open_krw: Some(fixed(10_000)),
        };
        assert!(matches!(
            reconcile_live_journal(&sheet, &[oversell], &opens),
            Err(ExecutionError::Oversell(_))
        ));
    }

    #[test]
    fn vts_kill_switch_and_basic_guards() {
        let signal = signal_with(&[("069500", 1_000_000)], &[], 0);
        let balance = vts_balance(10_000_000, Vec::new());
        let limits = VtsSafetyLimits {
            kill_switch: true,
            ..VtsSafetyLimits::default()
        };
        assert_eq!(
            plan_vts_rebalance(&signal, &balance, &limits, VtsPriceMode::PriorClose, 0, 0),
            Err(VtsBlockReason::KillSwitchActive)
        );

        let unknown_holding =
            vts_balance(10_000_000, vec![holding("360750", 10, 10, Some(10_000))]);
        assert_eq!(
            plan_vts_rebalance(
                &signal,
                &unknown_holding,
                &VtsSafetyLimits::default(),
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::UnknownHoldingSymbol)
        );

        let zero_nav = vts_balance(0, Vec::new());
        assert_eq!(
            plan_vts_rebalance(
                &signal,
                &zero_nav,
                &VtsSafetyLimits::default(),
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::NetAssetUnavailable)
        );

        let nav_capped = VtsSafetyLimits {
            max_account_nav_krw: Some(5_000_000),
            ..VtsSafetyLimits::default()
        };
        assert_eq!(
            plan_vts_rebalance(
                &signal,
                &balance,
                &nav_capped,
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::AccountNavCapExceeded)
        );
    }

    #[test]
    fn vts_lot_quantization_guard_blocks_small_account_with_many_targets() {
        let signal = signal_with(
            &[
                ("069500", 250_000),
                ("102110", 250_000),
                ("229200", 250_000),
                ("114260", 250_000),
            ],
            &[],
            0,
        );
        let balance = vts_balance(4_000_000, Vec::new());
        assert_eq!(
            plan_vts_rebalance(
                &signal,
                &balance,
                &VtsSafetyLimits::default(),
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::LotQuantizationGuardBlocked)
        );
    }

    #[test]
    fn vts_sell_first_ordering_and_no_trade() {
        let signal = signal_with(&[("102110", 500_000), ("229200", 500_000)], &[], 0);
        let balance = vts_balance(
            10_000_000,
            vec![holding("069500", 1000, 1000, Some(10_000))],
        );
        let plan = plan_vts_rebalance(
            &signal,
            &balance,
            &VtsSafetyLimits::default(),
            VtsPriceMode::PriorClose,
            0,
            0,
        )
        .unwrap();
        assert_eq!(plan.state, VtsRebalanceState::Planned);
        assert_eq!(plan.legs.len(), 3);
        assert_eq!(plan.legs[0].side, OrderSide::Sell);
        assert_eq!(plan.legs[0].symbol, "069500");
        assert_eq!(plan.legs[0].planned_quantity, 1000);
        assert_eq!(plan.legs[0].notional_krw, 10_000_000);
        assert_eq!(plan.legs[1].side, OrderSide::Buy);
        assert_eq!(plan.legs[2].side, OrderSide::Buy);
        assert_eq!(plan.legs[1].symbol, "102110");
        assert_eq!(plan.legs[2].symbol, "229200");

        let no_trade_signal = signal_with(&[("069500", 1_000_000)], &[], 0);
        let no_trade_balance = vts_balance(
            10_000_000,
            vec![holding("069500", 1000, 1000, Some(10_000))],
        );
        let no_trade = plan_vts_rebalance(
            &no_trade_signal,
            &no_trade_balance,
            &VtsSafetyLimits::default(),
            VtsPriceMode::PriorClose,
            0,
            0,
        )
        .unwrap();
        assert_eq!(no_trade.state, VtsRebalanceState::NoTrade);
        assert!(no_trade.legs.is_empty());
    }

    #[test]
    fn vts_reference_gap_quantity_and_cap_guards() {
        let signal = signal_with(&[("069500", 1_000_000)], &[], 0);
        let gap_balance = vts_balance(
            10_000_000,
            vec![holding("069500", 1000, 1000, Some(10_500))],
        );
        let gap_limits = VtsSafetyLimits {
            max_reference_gap_bps: Some(100),
            ..VtsSafetyLimits::default()
        };
        assert_eq!(
            plan_vts_rebalance(
                &signal,
                &gap_balance,
                &gap_limits,
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::ReferencePriceGapExceeded)
        );

        let unorderable_balance =
            vts_balance(10_000_000, vec![holding("069500", 1000, 0, Some(10_000))]);
        let sell_all_signal = signal_with(&[], &[], 1_000_000);
        assert_eq!(
            plan_vts_rebalance(
                &sell_all_signal,
                &unorderable_balance,
                &VtsSafetyLimits::default(),
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::QuantityNotOrderable)
        );

        let buy_balance = vts_balance(10_000_000, Vec::new());
        let single_cap = VtsSafetyLimits {
            max_single_order_krw: Some(5_000_000),
            ..VtsSafetyLimits::default()
        };
        assert_eq!(
            plan_vts_rebalance(
                &signal,
                &buy_balance,
                &single_cap,
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::SingleOrderCapExceeded)
        );

        let turnover_cap = VtsSafetyLimits {
            max_daily_turnover_bps: Some(5_000),
            ..VtsSafetyLimits::default()
        };
        assert_eq!(
            plan_vts_rebalance(
                &signal,
                &buy_balance,
                &turnover_cap,
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::DailyTurnoverCapExceeded)
        );

        let order_count_cap = VtsSafetyLimits {
            max_daily_orders: Some(1),
            ..VtsSafetyLimits::default()
        };
        assert_eq!(
            plan_vts_rebalance(
                &signal,
                &buy_balance,
                &order_count_cap,
                VtsPriceMode::PriorClose,
                0,
                1
            ),
            Err(VtsBlockReason::DailyOrderCountCapExceeded)
        );
    }

    #[test]
    fn vts_invalid_price_signal_and_buffer_limit() {
        let balance = vts_balance(10_000_000, Vec::new());
        let bad_price_signal = signal_with(&[("069500", 1_000_000)], &[("069500", 2003)], 0);
        assert_eq!(
            plan_vts_rebalance(
                &bad_price_signal,
                &balance,
                &VtsSafetyLimits::default(),
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::InvalidPrice)
        );

        let signal = signal_with(&[("069500", 1_000_000)], &[], 0);
        assert_eq!(
            plan_vts_rebalance(
                &signal,
                &balance,
                &VtsSafetyLimits::default(),
                VtsPriceMode::BufferLimit,
                501,
                0
            ),
            Err(VtsBlockReason::InvalidPrice)
        );

        let mut duplicate_signal = signal.clone();
        let duplicate = duplicate_signal.targets[0].clone();
        duplicate_signal.targets.push(duplicate);
        assert_eq!(
            plan_vts_rebalance(
                &duplicate_signal,
                &balance,
                &VtsSafetyLimits::default(),
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::InvalidSignal)
        );

        let mut overweight_signal = signal.clone();
        overweight_signal.targets[0].weight_ppm = 1_000_001;
        assert_eq!(
            plan_vts_rebalance(
                &overweight_signal,
                &balance,
                &VtsSafetyLimits::default(),
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::InvalidSignal)
        );

        let mut incomplete_signal = signal.clone();
        incomplete_signal.targets.pop();
        assert_eq!(
            plan_vts_rebalance(
                &incomplete_signal,
                &balance,
                &VtsSafetyLimits::default(),
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::InvalidSignal)
        );

        let mut under_allocated = signal.clone();
        under_allocated.targets[0].weight_ppm = 500_000;
        under_allocated.cash_ppm = 0;
        assert_eq!(
            plan_vts_rebalance(
                &under_allocated,
                &balance,
                &VtsSafetyLimits::default(),
                VtsPriceMode::PriorClose,
                0,
                0
            ),
            Err(VtsBlockReason::InvalidSignal)
        );

        let buffer_plan = plan_vts_rebalance(
            &signal,
            &balance,
            &VtsSafetyLimits::default(),
            VtsPriceMode::BufferLimit,
            200,
            0,
        )
        .unwrap();
        assert_eq!(buffer_plan.legs.len(), 1);
        assert_eq!(buffer_plan.legs[0].limit_price_krw, 10_200);
        assert_eq!(buffer_plan.legs[0].planned_quantity, 980);
    }

    fn custom_signal(entries: &[(&str, u32, i64)], cash_ppm: u32) -> SignalV2Input {
        let targets = entries
            .iter()
            .map(|(canonical, weight_ppm, close_krw)| SignalTargetInput {
                instrument_id: InstrumentId::parse(canonical).unwrap(),
                weight_ppm: *weight_ppm,
                close_krw: *close_krw,
            })
            .collect();
        SignalV2Input {
            strategy_config_id: "cfg".to_owned(),
            published_run_id: "run".to_owned(),
            strategy_id: "global_daa".to_owned(),
            strategy_version: "1.0.0".to_owned(),
            target_snapshot_sha256: "sha256:00".to_owned(),
            recommendation_as_of: TradingDate::parse("2026-01-01").unwrap(),
            execution_date: TradingDate::parse("2026-01-02").unwrap(),
            observed_at: UtcTimestamp::parse_rfc3339("2026-01-02T00:00:00Z").unwrap(),
            cash_ppm,
            targets,
        }
    }

    fn custom_allowed(canonicals: &[&str]) -> BTreeSet<InstrumentId> {
        canonicals
            .iter()
            .map(|canonical| InstrumentId::parse(canonical).unwrap())
            .collect()
    }

    #[test]
    fn plan_rebalance_works_with_custom_non_etf11_universe() {
        let allowed = custom_allowed(&["005930.KRX", "360750.KRX"]);
        let signal = custom_signal(
            &[
                ("005930.KRX", 500_000, 10_000),
                ("360750.KRX", 500_000, 10_000),
            ],
            0,
        );
        let balance = vts_balance(10_000_000, Vec::new());
        let plan = plan_rebalance(
            &signal,
            &balance,
            &allowed,
            &VtsSafetyLimits::default(),
            SafetyLimitsPolicy::Vts,
            VtsPriceMode::PriorClose,
            0,
            0,
        )
        .unwrap();
        assert_eq!(plan.state, VtsRebalanceState::Planned);
        assert_eq!(plan.legs.len(), 2);
        assert!(plan.legs.iter().all(|leg| leg.side == OrderSide::Buy));
        let symbols: BTreeSet<&str> = plan.legs.iter().map(|leg| leg.symbol.as_str()).collect();
        assert_eq!(symbols, BTreeSet::from(["005930", "360750"]));
        assert!(
            plan.legs
                .iter()
                .all(|leg| leg.planned_quantity == 500 && leg.notional_krw == 5_000_000)
        );
    }

    #[test]
    fn plan_rebalance_rejects_unknown_holdings_outside_allowed_symbols() {
        let allowed = custom_allowed(&["005930.KRX"]);
        let signal = custom_signal(&[("005930.KRX", 1_000_000, 10_000)], 0);
        let balance = vts_balance(
            10_000_000,
            vec![VtsHoldingState {
                instrument_id: instrument("360750"),
                quantity: 10,
                orderable_quantity: 10,
                reference_price_krw: Some(10_000),
            }],
        );
        assert_eq!(
            plan_rebalance(
                &signal,
                &balance,
                &allowed,
                &VtsSafetyLimits::default(),
                SafetyLimitsPolicy::Vts,
                VtsPriceMode::PriorClose,
                0,
                0,
            ),
            Err(VtsBlockReason::UnknownHoldingSymbol)
        );
        assert_eq!(
            plan_rebalance(
                &signal,
                &vts_balance(10_000_000, Vec::new()),
                &BTreeSet::new(),
                &VtsSafetyLimits::default(),
                SafetyLimitsPolicy::Vts,
                VtsPriceMode::PriorClose,
                0,
                0,
            ),
            Err(VtsBlockReason::AllowedSymbolsEmpty)
        );
    }

    #[test]
    fn plan_rebalance_handles_cross_universe_handoff_sell_leg() {
        let allowed = custom_allowed(&["005930.KRX", "360750.KRX"]);
        let signal = custom_signal(
            &[("360750.KRX", 0, 10_000), ("005930.KRX", 1_000_000, 10_000)],
            0,
        );
        let balance = vts_balance(
            10_000_000,
            vec![VtsHoldingState {
                instrument_id: instrument("360750"),
                quantity: 100,
                orderable_quantity: 100,
                reference_price_krw: Some(10_000),
            }],
        );
        let plan = plan_rebalance(
            &signal,
            &balance,
            &allowed,
            &VtsSafetyLimits::default(),
            SafetyLimitsPolicy::Vts,
            VtsPriceMode::PriorClose,
            0,
            0,
        )
        .unwrap();
        assert_eq!(plan.state, VtsRebalanceState::Planned);
        assert_eq!(plan.legs.len(), 2);
        assert_eq!(plan.legs[0].side, OrderSide::Sell);
        assert_eq!(plan.legs[0].symbol, "360750");
        assert_eq!(plan.legs[0].planned_quantity, 100);
        assert_eq!(plan.legs[0].notional_krw, 1_000_000);
        assert_eq!(plan.legs[1].side, OrderSide::Buy);
        assert_eq!(plan.legs[1].symbol, "005930");
        assert_eq!(plan.legs[1].planned_quantity, 1_000);
    }

    #[test]
    fn plan_rebalance_rejects_missing_held_symbol_in_targets() {
        let allowed = custom_allowed(&["005930.KRX", "360750.KRX"]);
        let signal = custom_signal(&[("005930.KRX", 1_000_000, 10_000)], 0);
        let balance = vts_balance(
            10_000_000,
            vec![VtsHoldingState {
                instrument_id: instrument("360750"),
                quantity: 100,
                orderable_quantity: 100,
                reference_price_krw: Some(10_000),
            }],
        );
        assert_eq!(
            plan_rebalance(
                &signal,
                &balance,
                &allowed,
                &VtsSafetyLimits::default(),
                SafetyLimitsPolicy::Vts,
                VtsPriceMode::PriorClose,
                0,
                0,
            ),
            Err(VtsBlockReason::InvalidSignal)
        );
    }

    #[test]
    fn plan_rebalance_live_strict_requires_all_five_caps() {
        let allowed = custom_allowed(&["005930.KRX"]);
        let signal = custom_signal(&[("005930.KRX", 1_000_000, 10_000)], 0);
        let balance = vts_balance(10_000_000, Vec::new());
        let full_limits = VtsSafetyLimits {
            kill_switch: false,
            min_dispersed_nav_krw: 5_000_000,
            max_concentrated_positions: 3,
            max_account_nav_krw: Some(20_000_000),
            max_single_order_krw: Some(10_000_000),
            max_daily_turnover_bps: Some(20_000),
            max_daily_orders: Some(10),
            max_reference_gap_bps: Some(300),
        };
        let plan = plan_rebalance(
            &signal,
            &balance,
            &allowed,
            &full_limits,
            SafetyLimitsPolicy::LiveStrict,
            VtsPriceMode::PriorClose,
            0,
            0,
        )
        .unwrap();
        assert_eq!(plan.state, VtsRebalanceState::Planned);
        assert_eq!(plan.legs.len(), 1);

        for index in 0..5 {
            let mut missing = full_limits.clone();
            match index {
                0 => missing.max_account_nav_krw = None,
                1 => missing.max_single_order_krw = None,
                2 => missing.max_daily_turnover_bps = None,
                3 => missing.max_daily_orders = None,
                4 => missing.max_reference_gap_bps = None,
                _ => unreachable!(),
            }
            assert_eq!(
                plan_rebalance(
                    &signal,
                    &balance,
                    &allowed,
                    &missing,
                    SafetyLimitsPolicy::LiveStrict,
                    VtsPriceMode::PriorClose,
                    0,
                    0,
                ),
                Err(VtsBlockReason::MandatoryCapMissing),
                "cap index {index} missing must block LiveStrict"
            );
        }
    }

    #[test]
    fn plan_live_journal_with_tax_supports_custom_symbols() {
        let signal = custom_signal(&[("005930.KRX", 1_000_000, 10_000)], 0);
        let account = ManualAccountState {
            cash_krw: fixed(1_000_000),
            holdings: BTreeMap::new(),
            avg_cost_krw: BTreeMap::new(),
        };
        let tax_classes =
            BTreeMap::from([(instrument("005930"), TaxClass::ExemptDomesticEquityEtf)]);
        let sheet = plan_live_journal_with_tax(
            &signal,
            &account,
            TaxMode::KrIndividual,
            &tax_classes,
            15,
            200,
        )
        .unwrap();
        assert_eq!(sheet.orders.len(), 1);
        assert_eq!(sheet.orders[0].instrument_id, instrument("005930"));
        assert_eq!(sheet.orders[0].side, OrderSide::Buy);
        assert_eq!(sheet.orders[0].reference_close_krw, 10_000);
    }
}
