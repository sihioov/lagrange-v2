use std::collections::{BTreeMap, BTreeSet};

use thiserror::Error;

use crate::domain::*;
use crate::registry::TaxClass;

const AVG_COST_SCALE: u8 = 20;
const RATIO_SCALE: u8 = 16;
const TRADING_DAYS: f64 = 252.0;
const SQRT_252: f64 = 15.874_507_866_387_544;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LedgerError {
    #[error("domain error: {0}")]
    Domain(#[from] DomainError),
    #[error("invalid ledger parameter: {0}")]
    InvalidParameter(&'static str),
    #[error("missing price for {0}")]
    MissingPrice(InstrumentId),
    #[error("accounting conservation error: {0}")]
    AccountingConservation(FixedPoint),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaxMode {
    Untaxed,
    KrIndividual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FillMode {
    NextOpen,
    PriorCloseBufferLimit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountProfile {
    pub id: String,
    pub initial_capital_krw: i64,
    pub monthly_inflow_krw: i64,
    pub cost_bps: u16,
    pub tax_mode: TaxMode,
    pub fill_mode: FillMode,
    pub limit_buffer_bps: u16,
}

impl AccountProfile {
    pub fn isa_15bp_buf200() -> Self {
        Self {
            id: "isa_15bp_buf200".to_owned(),
            initial_capital_krw: 10_000_000,
            monthly_inflow_krw: 0,
            cost_bps: 15,
            tax_mode: TaxMode::Untaxed,
            fill_mode: FillMode::PriorCloseBufferLimit,
            limit_buffer_bps: 200,
        }
    }

    pub fn kr_individual_buf200() -> Self {
        Self {
            id: "kr_individual_buf200".to_owned(),
            initial_capital_krw: 10_000_000,
            monthly_inflow_krw: 0,
            cost_bps: 15,
            tax_mode: TaxMode::KrIndividual,
            fill_mode: FillMode::PriorCloseBufferLimit,
            limit_buffer_bps: 200,
        }
    }

    pub fn illustrative_10bp() -> Self {
        Self {
            id: "illustrative_10bp".to_owned(),
            initial_capital_krw: 10_000_000,
            monthly_inflow_krw: 0,
            cost_bps: 10,
            tax_mode: TaxMode::Untaxed,
            fill_mode: FillMode::NextOpen,
            limit_buffer_bps: 0,
        }
    }

    pub fn zero_cost() -> Self {
        Self {
            id: "zero_cost".to_owned(),
            initial_capital_krw: 10_000_000,
            monthly_inflow_krw: 0,
            cost_bps: 0,
            tax_mode: TaxMode::Untaxed,
            fill_mode: FillMode::NextOpen,
            limit_buffer_bps: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTarget {
    pub signal_date: TradingDate,
    pub weights_ppm: BTreeMap<InstrumentId, u32>,
    pub cash_ppm: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerFillRecord {
    pub instrument_id: InstrumentId,
    pub side: OrderSide,
    pub quantity: u64,
    pub fill_price: FixedPoint,
    pub notional: FixedPoint,
    pub cost: FixedPoint,
    pub tax: FixedPoint,
    pub limit_price: Option<FixedPoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebalanceRecord {
    pub signal_date: TradingDate,
    pub execution_date: TradingDate,
    pub pretrade_nav: FixedPoint,
    pub cash_after: FixedPoint,
    pub target_weights_ppm: BTreeMap<InstrumentId, u32>,
    pub target_cash_ppm: u32,
    pub target_quantities: BTreeMap<InstrumentId, u64>,
    pub fills: Vec<LedgerFillRecord>,
    pub buy_notional: FixedPoint,
    pub sell_notional: FixedPoint,
    pub total_costs: FixedPoint,
    pub total_tax_paid: FixedPoint,
    pub sell_phase_incomplete: bool,
    pub buy_phase_halted: bool,
    pub lot_quantization_l1_drag: FixedPoint,
    pub open_nav_after_costs: FixedPoint,
    pub position_count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DailyRecord {
    pub session_date: TradingDate,
    pub nav: FixedPoint,
    pub cash: FixedPoint,
    pub daily_return: f64,
    pub cash_inflow: i64,
    pub rebalance: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SimulationMetrics {
    pub cagr: f64,
    pub annualized_volatility: f64,
    pub sharpe: f64,
    pub max_drawdown: f64,
    pub ending_nav: FixedPoint,
    pub ending_cash: FixedPoint,
    pub buy_notional: FixedPoint,
    pub sell_notional: FixedPoint,
    pub turnover: f64,
    pub total_costs: FixedPoint,
    pub total_tax_paid: FixedPoint,
    pub market_pnl: FixedPoint,
    pub total_contributions: FixedPoint,
    pub halted_sell_rebalance_count: usize,
    pub unfilled_buy_order_count: usize,
    pub mean_lot_quantization_l1_drag: f64,
    pub max_lot_quantization_l1_drag: f64,
    pub decision_count: usize,
    pub daily_session_count: usize,
    pub accounting_conservation_error: FixedPoint,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SimulationResult {
    pub metrics: SimulationMetrics,
    pub daily: Vec<DailyRecord>,
    pub rebalances: Vec<RebalanceRecord>,
}

fn pow10_i128(exp: u32) -> Result<i128, LedgerError> {
    if exp > 38 {
        return Err(LedgerError::Domain(DomainError::Overflow {
            operation: "pow10",
        }));
    }
    10i128
        .checked_pow(exp)
        .ok_or(LedgerError::Domain(DomainError::Overflow {
            operation: "pow10",
        }))
}

fn fp_add(a: FixedPoint, b: FixedPoint) -> Result<FixedPoint, LedgerError> {
    Ok(a.checked_add(b)?)
}

fn fp_sub(a: FixedPoint, b: FixedPoint) -> Result<FixedPoint, LedgerError> {
    Ok(a.checked_sub(b)?)
}

fn fp_mul(a: FixedPoint, b: FixedPoint) -> Result<FixedPoint, LedgerError> {
    Ok(a.checked_mul(b)?)
}

fn fp_u64(value: u64) -> Result<FixedPoint, LedgerError> {
    Ok(FixedPoint::from_i128(i128::from(value), 0)?)
}

fn normalize_fp(value: FixedPoint) -> FixedPoint {
    let mut bits = value.bits();
    let mut scale = value.scale();
    while scale > 0 && bits % 10 == 0 {
        bits /= 10;
        scale -= 1;
    }
    FixedPoint::from_i128(bits, scale).unwrap_or(value)
}

/// Exact decimal division with round-half-even at `result_scale`.
pub fn divide_fixed(
    a: FixedPoint,
    b: FixedPoint,
    result_scale: u8,
) -> Result<FixedPoint, LedgerError> {
    if result_scale > MAX_SCALE {
        return Err(LedgerError::Domain(DomainError::ScaleExceedsMax {
            scale: result_scale,
            max: MAX_SCALE,
        }));
    }
    if b.bits() == 0 {
        return Err(LedgerError::Domain(DomainError::DivisionByZero));
    }
    let a = normalize_fp(a);
    let b = normalize_fp(b);
    let common_scale = a.scale().max(b.scale());
    let a_factor = pow10_i128(u32::from(common_scale - a.scale()))?;
    let b_factor = pow10_i128(u32::from(common_scale - b.scale()))?;
    let a_bits =
        a.bits()
            .checked_mul(a_factor)
            .ok_or(LedgerError::Domain(DomainError::Overflow {
                operation: "div_scale",
            }))?;
    let b_bits =
        b.bits()
            .checked_mul(b_factor)
            .ok_or(LedgerError::Domain(DomainError::Overflow {
                operation: "div_scale",
            }))?;
    let negative = (a_bits < 0) != (b_bits < 0);
    let num = a_bits.unsigned_abs();
    let den = b_bits.unsigned_abs();
    let mut quotient = num / den;
    let mut remainder = num % den;
    for _ in 0..result_scale {
        remainder =
            remainder
                .checked_mul(10)
                .ok_or(LedgerError::Domain(DomainError::Overflow {
                    operation: "div_digit",
                }))?;
        let digit = remainder / den;
        remainder %= den;
        quotient = quotient
            .checked_mul(10)
            .and_then(|value| value.checked_add(digit))
            .ok_or(LedgerError::Domain(DomainError::Overflow {
                operation: "div_digit",
            }))?;
    }
    let twice = remainder
        .checked_mul(2)
        .ok_or(LedgerError::Domain(DomainError::Overflow {
            operation: "div_round",
        }))?;
    if twice > den || (twice == den && quotient % 2 != 0) {
        quotient = quotient
            .checked_add(1)
            .ok_or(LedgerError::Domain(DomainError::Overflow {
                operation: "div_round",
            }))?;
    }
    let signed = i128::try_from(quotient).map_err(|_| {
        LedgerError::Domain(DomainError::Overflow {
            operation: "div_result",
        })
    })?;
    let signed = if negative { -signed } else { signed };
    Ok(FixedPoint::from_i128(signed, result_scale)?)
}

pub fn snap_krx_limit_price(raw_price: FixedPoint, side: OrderSide) -> Result<i64, LedgerError> {
    if !raw_price.is_positive() {
        return Err(LedgerError::InvalidParameter(
            "raw limit price must be positive",
        ));
    }
    let tick: i128 = if raw_price >= FixedPoint::from_int(2000) {
        5
    } else {
        1
    };
    let scale_factor = pow10_i128(u32::from(raw_price.scale()))?;
    let denom =
        scale_factor
            .checked_mul(tick)
            .ok_or(LedgerError::Domain(DomainError::Overflow {
                operation: "snap_price",
            }))?;
    let bits = raw_price.bits();
    let units = match side {
        OrderSide::Sell => {
            bits.checked_add(denom - 1)
                .ok_or(LedgerError::Domain(DomainError::Overflow {
                    operation: "snap_price",
                }))?
                / denom
        }
        OrderSide::Buy => bits / denom,
    };
    let snapped = units
        .checked_mul(tick)
        .ok_or(LedgerError::Domain(DomainError::Overflow {
            operation: "snap_price",
        }))?;
    let clamped = snapped.max(1);
    i64::try_from(clamped).map_err(|_| {
        LedgerError::Domain(DomainError::Overflow {
            operation: "snap_price",
        })
    })
}

pub fn floor_quantity(notional: FixedPoint, price: FixedPoint) -> Result<u64, LedgerError> {
    if !price.is_positive() {
        return Err(LedgerError::InvalidParameter("price must be positive"));
    }
    if notional.is_negative() {
        return Err(LedgerError::InvalidParameter(
            "notional must be nonnegative",
        ));
    }
    if notional.is_zero() {
        return Ok(0);
    }
    let notional = normalize_fp(notional);
    let price = normalize_fp(price);
    let common_scale = notional.scale().max(price.scale());
    let n_factor = pow10_i128(u32::from(common_scale - notional.scale()))?;
    let p_factor = pow10_i128(u32::from(common_scale - price.scale()))?;
    let n_bits = notional
        .bits()
        .checked_mul(n_factor)
        .ok_or(LedgerError::Domain(DomainError::Overflow {
            operation: "floor_quantity",
        }))?;
    let p_bits = price
        .bits()
        .checked_mul(p_factor)
        .ok_or(LedgerError::Domain(DomainError::Overflow {
            operation: "floor_quantity",
        }))?;
    let q = n_bits / p_bits;
    u64::try_from(q).map_err(|_| {
        LedgerError::Domain(DomainError::Overflow {
            operation: "floor_quantity",
        })
    })
}

pub fn target_quantity(
    pretrade_nav: FixedPoint,
    weight_ppm: u32,
    price: FixedPoint,
) -> Result<u64, LedgerError> {
    if !price.is_positive() {
        return Err(LedgerError::InvalidParameter("price must be positive"));
    }
    if weight_ppm == 0 || !pretrade_nav.is_positive() {
        return Ok(0);
    }
    let nav = normalize_fp(pretrade_nav);
    let price = normalize_fp(price);
    let mut common_scale = nav.scale().max(price.scale());
    let nav_factor = pow10_i128(u32::from(common_scale - nav.scale()))?;
    let price_factor = pow10_i128(u32::from(common_scale - price.scale()))?;
    let mut nav_bits = nav
        .bits()
        .checked_mul(nav_factor)
        .ok_or(LedgerError::Domain(DomainError::Overflow {
            operation: "target_quantity",
        }))?;
    let mut price_bits = price
        .bits()
        .checked_mul(price_factor)
        .ok_or(LedgerError::Domain(DomainError::Overflow {
            operation: "target_quantity",
        }))?;
    while common_scale > 0 && nav_bits % 10 == 0 && price_bits % 10 == 0 {
        nav_bits /= 10;
        price_bits /= 10;
        common_scale -= 1;
    }
    let numerator = nav_bits
        .checked_mul(i128::from(weight_ppm))
        .ok_or(LedgerError::Domain(DomainError::Overflow {
            operation: "target_quantity",
        }))?;
    let denominator = price_bits
        .checked_mul(1_000_000)
        .ok_or(LedgerError::Domain(DomainError::Overflow {
            operation: "target_quantity",
        }))?;
    let quantity = numerator / denominator;
    u64::try_from(quantity).map_err(|_| {
        LedgerError::Domain(DomainError::Overflow {
            operation: "target_quantity",
        })
    })
}

pub fn sell_realized_gain_tax_with_class(
    tax_class: TaxClass,
    proceeds: FixedPoint,
    quantity: u64,
    avg_cost: FixedPoint,
    fee: FixedPoint,
    tax_mode: TaxMode,
) -> Result<FixedPoint, LedgerError> {
    if tax_mode == TaxMode::Untaxed || quantity == 0 {
        return Ok(FixedPoint::ZERO);
    }
    if matches!(
        tax_class,
        TaxClass::ExemptDomesticEquityEtf | TaxClass::KrCommonStock
    ) {
        return Ok(FixedPoint::ZERO);
    }
    let cost_basis = fp_mul(avg_cost, fp_u64(quantity)?)?;
    let gain = fp_sub(fp_sub(proceeds, cost_basis)?, fee)?;
    if !gain.is_positive() {
        return Ok(FixedPoint::ZERO);
    }
    let tax_rate = FixedPoint::from_i128(KR_REALIZED_GAIN_TAX_NUM, 3)?;
    fp_mul(gain, tax_rate)
}

pub fn sell_realized_gain_tax(
    instrument: &InstrumentId,
    proceeds: FixedPoint,
    quantity: u64,
    avg_cost: FixedPoint,
    fee: FixedPoint,
    tax_mode: TaxMode,
) -> Result<FixedPoint, LedgerError> {
    let canonical = instrument.canonical();
    let tax_class = if KR_TAX_EXEMPT_DOMESTIC_EQUITY_ETFS.contains(&canonical.as_str()) {
        TaxClass::ExemptDomesticEquityEtf
    } else {
        TaxClass::TaxableNonEquityEtf
    };
    sell_realized_gain_tax_with_class(tax_class, proceeds, quantity, avg_cost, fee, tax_mode)
}

pub fn lot_quantization_l1_drag(
    shares: &BTreeMap<InstrumentId, u64>,
    prices: &BTreeMap<InstrumentId, FixedPoint>,
    pretrade_nav: FixedPoint,
    target_weights_ppm: &BTreeMap<InstrumentId, u32>,
    target_cash_ppm: u32,
) -> Result<FixedPoint, LedgerError> {
    let mut universe: BTreeSet<InstrumentId> = BTreeSet::new();
    universe.extend(shares.keys().cloned());
    universe.extend(prices.keys().cloned());
    universe.extend(target_weights_ppm.keys().cloned());

    let mut actual_weights: BTreeMap<InstrumentId, FixedPoint> = BTreeMap::new();
    let mut sum_actual = FixedPoint::ZERO;
    for symbol in &universe {
        let weight = match (shares.get(symbol), prices.get(symbol)) {
            (Some(&quantity), Some(&price)) if pretrade_nav.is_positive() => {
                let market_value = fp_mul(fp_u64(quantity)?, price)?;
                divide_fixed(market_value, pretrade_nav, RATIO_SCALE)?
            }
            _ => FixedPoint::ZERO,
        };
        sum_actual = fp_add(sum_actual, weight)?;
        actual_weights.insert(symbol.clone(), weight);
    }
    let actual_cash_weight = fp_sub(FixedPoint::ONE, sum_actual)?;
    let mut drag = FixedPoint::ZERO;
    for symbol in &universe {
        let target_weight = FixedPoint::from_i128(
            i128::from(target_weights_ppm.get(symbol).copied().unwrap_or(0)),
            6,
        )?;
        let actual = *actual_weights.get(symbol).unwrap_or(&FixedPoint::ZERO);
        drag = fp_add(drag, fp_sub(actual, target_weight)?.abs())?;
    }
    let target_cash = FixedPoint::from_i128(i128::from(target_cash_ppm), 6)?;
    drag = fp_add(drag, fp_sub(actual_cash_weight, target_cash)?.abs())?;
    Ok(drag)
}

fn etf11_order_index(instrument: &InstrumentId) -> Option<usize> {
    let canonical = instrument.canonical();
    KR_ETF_CORE_INSTRUMENTS
        .iter()
        .position(|candidate| *candidate == canonical.as_str())
}

struct DayInfo {
    open: FixedPoint,
    high: FixedPoint,
    low: FixedPoint,
    close: FixedPoint,
}

pub fn simulate_etf11(
    bars_by_date: &BTreeMap<TradingDate, BTreeMap<InstrumentId, DailyBar>>,
    decisions: &BTreeMap<TradingDate, PlannedTarget>,
    eval_dates: &[TradingDate],
    inflow_dates: &BTreeSet<TradingDate>,
    profile: &AccountProfile,
) -> Result<SimulationResult, LedgerError> {
    let mut tax_classes = BTreeMap::new();
    for canonical in KR_ETF_CORE_INSTRUMENTS {
        let instrument = InstrumentId::parse(canonical)?;
        let tax_class = if KR_TAX_EXEMPT_DOMESTIC_EQUITY_ETFS.contains(&canonical) {
            TaxClass::ExemptDomesticEquityEtf
        } else {
            TaxClass::TaxableNonEquityEtf
        };
        tax_classes.insert(instrument, tax_class);
    }
    simulate_portfolio(
        bars_by_date,
        decisions,
        eval_dates,
        inflow_dates,
        profile,
        &tax_classes,
    )
}

pub fn simulate_portfolio(
    bars_by_date: &BTreeMap<TradingDate, BTreeMap<InstrumentId, DailyBar>>,
    decisions: &BTreeMap<TradingDate, PlannedTarget>,
    eval_dates: &[TradingDate],
    inflow_dates: &BTreeSet<TradingDate>,
    profile: &AccountProfile,
    tax_classes: &BTreeMap<InstrumentId, TaxClass>,
) -> Result<SimulationResult, LedgerError> {
    if profile.initial_capital_krw <= 0 {
        return Err(LedgerError::InvalidParameter(
            "initial capital must be positive",
        ));
    }
    if profile.monthly_inflow_krw < 0 {
        return Err(LedgerError::InvalidParameter(
            "monthly inflow must not be negative",
        ));
    }
    if profile.limit_buffer_bps >= 10_000 {
        return Err(LedgerError::InvalidParameter(
            "limit_buffer_bps must be less than 10000",
        ));
    }

    let mut instrument_set: BTreeSet<InstrumentId> = BTreeSet::new();
    for day_bars in bars_by_date.values() {
        for instrument in day_bars.keys() {
            instrument_set.insert(instrument.clone());
        }
    }
    for decision in decisions.values() {
        for instrument in decision.weights_ppm.keys() {
            instrument_set.insert(instrument.clone());
        }
    }
    let mut instruments: Vec<InstrumentId> = instrument_set.into_iter().collect();
    instruments.sort_by(|left, right| {
        let left_order = etf11_order_index(left).unwrap_or(usize::MAX);
        let right_order = etf11_order_index(right).unwrap_or(usize::MAX);
        left_order
            .cmp(&right_order)
            .then_with(|| left.canonical().cmp(&right.canonical()))
    });

    let initial_capital = FixedPoint::from_int(profile.initial_capital_krw);
    let mut cash = initial_capital;
    let mut total_inflows = FixedPoint::ZERO;
    let mut total_costs = FixedPoint::ZERO;
    let mut total_tax_paid = FixedPoint::ZERO;
    let mut buy_notional = FixedPoint::ZERO;
    let mut sell_notional = FixedPoint::ZERO;
    let mut market_pnl = FixedPoint::ZERO;
    let rate = FixedPoint::from_i128(i128::from(profile.cost_bps), 4)?;

    let mut shares: BTreeMap<InstrumentId, u64> = BTreeMap::new();
    let mut avg_cost: BTreeMap<InstrumentId, FixedPoint> = BTreeMap::new();
    for instrument in &instruments {
        shares.insert(instrument.clone(), 0);
        avg_cost.insert(instrument.clone(), FixedPoint::ZERO);
    }

    let mut last_close: BTreeMap<InstrumentId, FixedPoint> = BTreeMap::new();
    if let Some((_, first_bars)) = bars_by_date.iter().next() {
        for (instrument, bar) in first_bars {
            last_close.insert(instrument.clone(), bar.close.amount());
        }
    }
    let mut previous_prices = last_close.clone();
    let mut previous_nav: Option<FixedPoint> = None;
    let mut daily_records: Vec<DailyRecord> = Vec::new();
    let mut daily_returns: Vec<f64> = Vec::new();
    let mut nav_values: Vec<FixedPoint> = Vec::new();
    let mut rebalance_rows: Vec<RebalanceRecord> = Vec::new();
    let mut halted_sell_rebalance_count: usize = 0;
    let mut unfilled_buy_order_count: usize = 0;

    for day in eval_dates {
        let day_prices: BTreeMap<InstrumentId, DayInfo> = bars_by_date
            .get(day)
            .map(|bars| {
                bars.iter()
                    .map(|(instrument, bar)| {
                        (
                            instrument.clone(),
                            DayInfo {
                                open: bar.open.amount(),
                                high: bar.high.amount(),
                                low: bar.low.amount(),
                                close: bar.close.amount(),
                            },
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        let active_symbols: Vec<InstrumentId> = instruments
            .iter()
            .filter(|instrument| day_prices.contains_key(*instrument))
            .cloned()
            .collect();

        let mut open_now: BTreeMap<InstrumentId, FixedPoint> = BTreeMap::new();
        let mut close_now: BTreeMap<InstrumentId, FixedPoint> = BTreeMap::new();
        for instrument in &instruments {
            if let Some(info) = day_prices.get(instrument) {
                open_now.insert(instrument.clone(), info.open);
                close_now.insert(instrument.clone(), info.close);
            } else if let Some(carry) = last_close
                .get(instrument)
                .or_else(|| previous_prices.get(instrument))
            {
                open_now.insert(instrument.clone(), *carry);
                close_now.insert(instrument.clone(), *carry);
            }
        }

        let old_shares = shares.clone();
        let inflow = if inflow_dates.contains(day) {
            FixedPoint::from_int(profile.monthly_inflow_krw)
        } else {
            FixedPoint::ZERO
        };
        if !inflow.is_zero() {
            cash = fp_add(cash, inflow)?;
            total_inflows = fp_add(total_inflows, inflow)?;
        }

        for (instrument, open_price) in &open_now {
            let quantity = *old_shares.get(instrument).unwrap_or(&0);
            if quantity > 0 {
                let previous = previous_prices
                    .get(instrument)
                    .copied()
                    .unwrap_or(*open_price);
                let diff = fp_sub(*open_price, previous)?;
                market_pnl = fp_add(market_pnl, fp_mul(fp_u64(quantity)?, diff)?)?;
            }
        }

        let is_rebalance = decisions.contains_key(day);
        if let Some(decision) = decisions.get(day) {
            let signal_prices = bars_by_date.get(&decision.signal_date);
            let mut target_weights: BTreeMap<InstrumentId, u32> = BTreeMap::new();
            for instrument in &instruments {
                target_weights.insert(
                    instrument.clone(),
                    decision.weights_ppm.get(instrument).copied().unwrap_or(0),
                );
            }

            let mut pretrade_nav = cash;
            for (instrument, open_price) in &open_now {
                let quantity = *shares.get(instrument).unwrap_or(&0);
                pretrade_nav = fp_add(pretrade_nav, fp_mul(fp_u64(quantity)?, *open_price)?)?;
            }

            let mut target_qty: BTreeMap<InstrumentId, u64> = BTreeMap::new();
            for instrument in &instruments {
                if day_prices.contains_key(instrument) {
                    let price = *open_now
                        .get(instrument)
                        .ok_or_else(|| LedgerError::MissingPrice(instrument.clone()))?;
                    let weight = *target_weights.get(instrument).unwrap_or(&0);
                    target_qty.insert(
                        instrument.clone(),
                        target_quantity(pretrade_nav, weight, price)?,
                    );
                } else {
                    target_qty.insert(instrument.clone(), *shares.get(instrument).unwrap_or(&0));
                }
            }

            let mut fills: Vec<LedgerFillRecord> = Vec::new();
            let mut rebalance_buy_notional = FixedPoint::ZERO;
            let mut rebalance_sell_notional = FixedPoint::ZERO;
            let mut rebalance_costs = FixedPoint::ZERO;
            let mut rebalance_tax = FixedPoint::ZERO;
            let mut missing_sell = false;

            for instrument in &instruments {
                let current = *shares.get(instrument).unwrap_or(&0);
                let target = *target_qty.get(instrument).unwrap_or(&0);
                if current <= target {
                    continue;
                }
                let quantity = current - target;
                let open_price = *open_now
                    .get(instrument)
                    .ok_or_else(|| LedgerError::MissingPrice(instrument.clone()))?;
                let mut fill_price = open_price;
                let mut limit_price: Option<FixedPoint> = None;
                if profile.fill_mode == FillMode::PriorCloseBufferLimit {
                    let prior_close = signal_prices
                        .and_then(|prices| prices.get(instrument))
                        .map(|bar| bar.close.amount())
                        .or_else(|| last_close.get(instrument).copied());
                    let Some(prior_close) = prior_close else {
                        missing_sell = true;
                        continue;
                    };
                    let factor = FixedPoint::from_i128(
                        i128::from(10_000i64 - i64::from(profile.limit_buffer_bps)),
                        4,
                    )?;
                    let raw_limit = fp_mul(prior_close, factor)?;
                    let snapped = snap_krx_limit_price(raw_limit, OrderSide::Sell)?;
                    let limit = FixedPoint::from_int(snapped);
                    limit_price = Some(limit);
                    let high = day_prices
                        .get(instrument)
                        .map(|info| info.high)
                        .ok_or_else(|| LedgerError::MissingPrice(instrument.clone()))?;
                    if high < limit {
                        missing_sell = true;
                        continue;
                    }
                    fill_price = if open_price > limit {
                        open_price
                    } else {
                        limit
                    };
                }
                let notional = fp_mul(fp_u64(quantity)?, fill_price)?;
                let cost = fp_mul(notional, rate)?;
                let average_cost = *avg_cost.get(instrument).unwrap_or(&FixedPoint::ZERO);
                let tax_class = tax_classes
                    .get(instrument)
                    .copied()
                    .unwrap_or(TaxClass::TaxableNonEquityEtf);
                let tax = sell_realized_gain_tax_with_class(
                    tax_class,
                    notional,
                    quantity,
                    average_cost,
                    cost,
                    profile.tax_mode,
                )?;
                let net = fp_sub(fp_sub(notional, cost)?, tax)?;
                cash = fp_add(cash, net)?;
                let remaining_shares = current - quantity;
                shares.insert(instrument.clone(), remaining_shares);
                let price_diff = fp_sub(fill_price, open_price)?;
                market_pnl = fp_add(market_pnl, fp_mul(fp_u64(quantity)?, price_diff)?)?;
                if remaining_shares == 0 {
                    avg_cost.insert(instrument.clone(), FixedPoint::ZERO);
                }
                sell_notional = fp_add(sell_notional, notional)?;
                rebalance_sell_notional = fp_add(rebalance_sell_notional, notional)?;
                total_costs = fp_add(total_costs, cost)?;
                rebalance_costs = fp_add(rebalance_costs, cost)?;
                total_tax_paid = fp_add(total_tax_paid, tax)?;
                rebalance_tax = fp_add(rebalance_tax, tax)?;
                fills.push(LedgerFillRecord {
                    instrument_id: instrument.clone(),
                    side: OrderSide::Sell,
                    quantity,
                    fill_price,
                    notional,
                    cost,
                    tax,
                    limit_price,
                });
            }

            let halted_buy_phase =
                profile.fill_mode == FillMode::PriorCloseBufferLimit && missing_sell;
            if halted_buy_phase {
                halted_sell_rebalance_count += 1;
            } else {
                for instrument in &active_symbols {
                    let current = *shares.get(instrument).unwrap_or(&0);
                    let target = *target_qty.get(instrument).unwrap_or(&0);
                    let requested = target.saturating_sub(current);
                    if requested == 0 {
                        continue;
                    }
                    let open_price = *open_now
                        .get(instrument)
                        .ok_or_else(|| LedgerError::MissingPrice(instrument.clone()))?;
                    let mut fill_price = open_price;
                    let mut limit_price: Option<FixedPoint> = None;
                    if profile.fill_mode == FillMode::PriorCloseBufferLimit {
                        let prior_close = signal_prices
                            .and_then(|prices| prices.get(instrument))
                            .map(|bar| bar.close.amount())
                            .or_else(|| last_close.get(instrument).copied());
                        let Some(prior_close) = prior_close else {
                            unfilled_buy_order_count += 1;
                            continue;
                        };
                        let factor = FixedPoint::from_i128(
                            i128::from(10_000i64 + i64::from(profile.limit_buffer_bps)),
                            4,
                        )?;
                        let raw_limit = fp_mul(prior_close, factor)?;
                        let snapped = snap_krx_limit_price(raw_limit, OrderSide::Buy)?;
                        let limit = FixedPoint::from_int(snapped);
                        limit_price = Some(limit);
                        let low = day_prices
                            .get(instrument)
                            .map(|info| info.low)
                            .ok_or_else(|| LedgerError::MissingPrice(instrument.clone()))?;
                        if low > limit {
                            unfilled_buy_order_count += 1;
                            continue;
                        }
                        fill_price = if open_price < limit {
                            open_price
                        } else {
                            limit
                        };
                    }
                    let unit_cost = fp_mul(fill_price, fp_add(FixedPoint::ONE, rate)?)?;
                    let affordable = floor_quantity(cash, unit_cost)?;
                    let quantity = requested.min(affordable);
                    if quantity == 0 {
                        continue;
                    }
                    let notional = fp_mul(fp_u64(quantity)?, fill_price)?;
                    let cost = fp_mul(notional, rate)?;
                    let previous_shares = current;
                    cash = fp_sub(cash, fp_add(notional, cost)?)?;
                    let new_shares =
                        previous_shares
                            .checked_add(quantity)
                            .ok_or(LedgerError::Domain(DomainError::Overflow {
                                operation: "shares_add",
                            }))?;
                    shares.insert(instrument.clone(), new_shares);
                    let price_diff = fp_sub(open_price, fill_price)?;
                    market_pnl = fp_add(market_pnl, fp_mul(fp_u64(quantity)?, price_diff)?)?;
                    let old_cost = *avg_cost.get(instrument).unwrap_or(&FixedPoint::ZERO);
                    let numerator = fp_add(
                        fp_mul(old_cost, fp_u64(previous_shares)?)?,
                        fp_mul(fill_price, fp_u64(quantity)?)?,
                    )?;
                    let new_avg = divide_fixed(numerator, fp_u64(new_shares)?, AVG_COST_SCALE)?;
                    avg_cost.insert(instrument.clone(), new_avg);
                    buy_notional = fp_add(buy_notional, notional)?;
                    rebalance_buy_notional = fp_add(rebalance_buy_notional, notional)?;
                    total_costs = fp_add(total_costs, cost)?;
                    rebalance_costs = fp_add(rebalance_costs, cost)?;
                    fills.push(LedgerFillRecord {
                        instrument_id: instrument.clone(),
                        side: OrderSide::Buy,
                        quantity,
                        fill_price,
                        notional,
                        cost,
                        tax: FixedPoint::ZERO,
                        limit_price,
                    });
                }
            }

            let mut open_nav_after_costs = cash;
            for (instrument, open_price) in &open_now {
                let quantity = *shares.get(instrument).unwrap_or(&0);
                open_nav_after_costs = fp_add(
                    open_nav_after_costs,
                    fp_mul(fp_u64(quantity)?, *open_price)?,
                )?;
            }
            let l1_drag = lot_quantization_l1_drag(
                &shares,
                &open_now,
                pretrade_nav,
                &target_weights,
                decision.cash_ppm,
            )?;
            let position_count = shares.values().filter(|quantity| **quantity > 0).count();
            rebalance_rows.push(RebalanceRecord {
                signal_date: decision.signal_date,
                execution_date: *day,
                pretrade_nav,
                cash_after: cash,
                target_weights_ppm: target_weights,
                target_cash_ppm: decision.cash_ppm,
                target_quantities: target_qty,
                fills,
                buy_notional: rebalance_buy_notional,
                sell_notional: rebalance_sell_notional,
                total_costs: rebalance_costs,
                total_tax_paid: rebalance_tax,
                sell_phase_incomplete: missing_sell,
                buy_phase_halted: halted_buy_phase,
                lot_quantization_l1_drag: l1_drag,
                open_nav_after_costs,
                position_count,
            });
        }

        for (instrument, info) in &day_prices {
            close_now.insert(instrument.clone(), info.close);
            if let Some(open_price) = open_now.get(instrument) {
                let quantity = *shares.get(instrument).unwrap_or(&0);
                if quantity > 0 {
                    let diff = fp_sub(info.close, *open_price)?;
                    market_pnl = fp_add(market_pnl, fp_mul(fp_u64(quantity)?, diff)?)?;
                }
            }
            last_close.insert(instrument.clone(), info.close);
        }

        let mut nav = cash;
        for (instrument, close_price) in &close_now {
            let quantity = *shares.get(instrument).unwrap_or(&0);
            nav = fp_add(nav, fp_mul(fp_u64(quantity)?, *close_price)?)?;
        }
        let denominator_base = previous_nav.unwrap_or(initial_capital);
        let denominator = fp_add(denominator_base, inflow)?;
        let day_return = if denominator.is_positive() {
            let ratio = divide_fixed(nav, denominator, RATIO_SCALE)?;
            fp_sub(ratio, FixedPoint::ONE)?.to_f64()
        } else {
            0.0
        };
        daily_returns.push(day_return);
        nav_values.push(nav);
        daily_records.push(DailyRecord {
            session_date: *day,
            nav,
            cash,
            daily_return: day_return,
            cash_inflow: if inflow_dates.contains(day) {
                profile.monthly_inflow_krw
            } else {
                0
            },
            rebalance: is_rebalance,
        });
        previous_nav = Some(nav);
        previous_prices = close_now;
    }

    let accounting_error = if let Some(&ending_nav) = nav_values.last() {
        let contributed = fp_add(initial_capital, total_inflows)?;
        let right = fp_sub(
            fp_sub(fp_add(contributed, market_pnl)?, total_costs)?,
            total_tax_paid,
        )?;
        fp_sub(ending_nav, right)?
    } else {
        FixedPoint::ZERO
    };
    let tolerance = FixedPoint::from_i128(1, 6)?;
    if accounting_error.abs() > tolerance {
        return Err(LedgerError::AccountingConservation(accounting_error));
    }

    let n = daily_returns.len();
    let (cagr, annualized_volatility, sharpe, max_drawdown) = if n > 0 {
        let gross_factor = daily_returns
            .iter()
            .fold(1.0f64, |acc, value| acc * (1.0 + value));
        let cagr = if gross_factor > 0.0 {
            gross_factor.powf(TRADING_DAYS / n as f64) - 1.0
        } else {
            -1.0
        };
        let mean = daily_returns.iter().sum::<f64>() / n as f64;
        let deviation = if n > 1 {
            let variance = daily_returns
                .iter()
                .map(|value| {
                    let diff = value - mean;
                    diff * diff
                })
                .sum::<f64>()
                / (n - 1) as f64;
            variance.sqrt()
        } else {
            0.0
        };
        let annualized_volatility = deviation * SQRT_252;
        let sharpe = if deviation > 0.0 {
            mean / deviation * SQRT_252
        } else {
            0.0
        };
        let mut equity = 1.0f64;
        let mut peak = 1.0f64;
        let mut max_drawdown = 0.0f64;
        for value in &daily_returns {
            equity *= 1.0 + value;
            if equity > peak {
                peak = equity;
            }
            let drawdown = 1.0 - equity / peak;
            if drawdown > max_drawdown {
                max_drawdown = drawdown;
            }
        }
        (cagr, annualized_volatility, sharpe, max_drawdown.max(0.0))
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };

    let average_nav = if nav_values.is_empty() {
        initial_capital.to_f64()
    } else {
        nav_values.iter().map(|value| value.to_f64()).sum::<f64>() / nav_values.len() as f64
    };
    let total_traded = fp_add(buy_notional, sell_notional)?;
    let turnover = if average_nav > 0.0 {
        total_traded.to_f64() / average_nav
    } else {
        0.0
    };
    let lot_drags: Vec<f64> = rebalance_rows
        .iter()
        .map(|row| row.lot_quantization_l1_drag.to_f64())
        .collect();
    let mean_drag = if lot_drags.is_empty() {
        0.0
    } else {
        lot_drags.iter().sum::<f64>() / lot_drags.len() as f64
    };
    let max_drag = lot_drags.iter().copied().fold(0.0f64, f64::max);
    let ending_nav = nav_values.last().copied().unwrap_or(initial_capital);

    let metrics = SimulationMetrics {
        cagr,
        annualized_volatility,
        sharpe,
        max_drawdown,
        ending_nav,
        ending_cash: cash,
        buy_notional,
        sell_notional,
        turnover,
        total_costs,
        total_tax_paid,
        market_pnl,
        total_contributions: total_inflows,
        halted_sell_rebalance_count,
        unfilled_buy_order_count,
        mean_lot_quantization_l1_drag: mean_drag,
        max_lot_quantization_l1_drag: max_drag,
        decision_count: rebalance_rows.len(),
        daily_session_count: n,
        accounting_conservation_error: accounting_error,
    };

    Ok(SimulationResult {
        metrics,
        daily: daily_records,
        rebalances: rebalance_rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instrument(symbol: &str) -> InstrumentId {
        InstrumentId::from_krx_symbol(symbol).unwrap()
    }

    fn date(day: &str) -> TradingDate {
        TradingDate::parse(day).unwrap()
    }

    fn price(value: &str) -> Price {
        Price::parse(value).unwrap()
    }

    fn bar(
        symbol: &str,
        trading_date: &str,
        open: &str,
        high: &str,
        low: &str,
        close: &str,
    ) -> DailyBar {
        DailyBar {
            instrument_id: instrument(symbol),
            trading_date: date(trading_date),
            open: price(open),
            high: price(high),
            low: price(low),
            close: price(close),
            adj_close: price(close),
            volume: 1_000_000,
            trading_value: None,
        }
    }

    fn weight_map(entries: &[(&str, u32)]) -> BTreeMap<InstrumentId, u32> {
        entries
            .iter()
            .map(|(symbol, weight)| (instrument(symbol), *weight))
            .collect()
    }

    fn price_map(entries: &[(&str, &str)]) -> BTreeMap<InstrumentId, FixedPoint> {
        entries
            .iter()
            .map(|(symbol, value)| (instrument(symbol), FixedPoint::parse(value).unwrap()))
            .collect()
    }

    #[test]
    fn snap_krx_limit_price_uses_floor_ceil_and_tick_size() {
        let raw_small = FixedPoint::parse("1004.2").unwrap();
        assert_eq!(
            snap_krx_limit_price(raw_small, OrderSide::Sell).unwrap(),
            1005
        );
        assert_eq!(
            snap_krx_limit_price(raw_small, OrderSide::Buy).unwrap(),
            1004
        );

        let raw_large = FixedPoint::parse("9804.2").unwrap();
        assert_eq!(
            snap_krx_limit_price(raw_large, OrderSide::Sell).unwrap(),
            9805
        );
        assert_eq!(
            snap_krx_limit_price(raw_large, OrderSide::Buy).unwrap(),
            9800
        );

        let boundary = FixedPoint::parse("1999.8").unwrap();
        assert_eq!(
            snap_krx_limit_price(boundary, OrderSide::Sell).unwrap(),
            2000
        );
        assert_eq!(
            snap_krx_limit_price(boundary, OrderSide::Buy).unwrap(),
            1999
        );

        let tiny = FixedPoint::parse("0.2").unwrap();
        assert_eq!(snap_krx_limit_price(tiny, OrderSide::Buy).unwrap(), 1);
        assert_eq!(snap_krx_limit_price(tiny, OrderSide::Sell).unwrap(), 1);
    }

    #[test]
    fn floor_quantity_matches_python_floor_division() {
        let notional = FixedPoint::from_int(1_000_000);
        let price = FixedPoint::from_int(7_000);
        assert_eq!(floor_quantity(notional, price).unwrap(), 142);
        assert_eq!(
            floor_quantity(
                FixedPoint::parse("100.99").unwrap(),
                FixedPoint::parse("10").unwrap()
            )
            .unwrap(),
            10
        );
    }

    #[test]
    fn sell_tax_applies_15_4_percent_only_to_taxable_non_equity_etfs() {
        let proceeds = FixedPoint::from_int(1_000_000);
        let avg_cost = FixedPoint::from_int(5_000);
        let fee = FixedPoint::from_int(150);

        let taxable = instrument("114260");
        let tax = sell_realized_gain_tax(
            &taxable,
            proceeds,
            100,
            avg_cost,
            fee,
            TaxMode::KrIndividual,
        )
        .unwrap();
        assert_eq!(tax, FixedPoint::parse("76976.9").unwrap());

        let exempt_symbols = ["069500", "102110", "229200"];
        for symbol in exempt_symbols {
            let instrument = instrument(symbol);
            let tax = sell_realized_gain_tax(
                &instrument,
                proceeds,
                100,
                avg_cost,
                fee,
                TaxMode::KrIndividual,
            )
            .unwrap();
            assert_eq!(tax, FixedPoint::ZERO);
        }

        let untaxed =
            sell_realized_gain_tax(&taxable, proceeds, 100, avg_cost, fee, TaxMode::Untaxed)
                .unwrap();
        assert_eq!(untaxed, FixedPoint::ZERO);

        let loss = sell_realized_gain_tax(
            &taxable,
            FixedPoint::from_int(400_000),
            100,
            avg_cost,
            fee,
            TaxMode::KrIndividual,
        )
        .unwrap();
        assert_eq!(loss, FixedPoint::ZERO);

        let zero_qty =
            sell_realized_gain_tax(&taxable, proceeds, 0, avg_cost, fee, TaxMode::KrIndividual)
                .unwrap();
        assert_eq!(zero_qty, FixedPoint::ZERO);
    }

    type SellHaltScenario = (
        BTreeMap<TradingDate, BTreeMap<InstrumentId, DailyBar>>,
        BTreeMap<TradingDate, PlannedTarget>,
        Vec<TradingDate>,
    );

    fn build_sell_halt_scenario() -> SellHaltScenario {
        let d0 = date("2026-01-02");
        let d1 = date("2026-01-05");
        let d2 = date("2026-01-06");

        let mut bars: BTreeMap<TradingDate, BTreeMap<InstrumentId, DailyBar>> = BTreeMap::new();
        bars.insert(
            d0,
            [
                (
                    instrument("069500"),
                    bar("069500", "2026-01-02", "10000", "10100", "9900", "10000"),
                ),
                (
                    instrument("102110"),
                    bar("102110", "2026-01-02", "10000", "10100", "9900", "10000"),
                ),
            ]
            .into_iter()
            .collect(),
        );
        bars.insert(
            d1,
            [
                (
                    instrument("069500"),
                    bar("069500", "2026-01-05", "10000", "10100", "9900", "10000"),
                ),
                (
                    instrument("102110"),
                    bar("102110", "2026-01-05", "10000", "10100", "9900", "10000"),
                ),
            ]
            .into_iter()
            .collect(),
        );
        bars.insert(
            d2,
            [
                // High 9600 is below the 9800 sell limit derived from prior close 10000.
                (
                    instrument("069500"),
                    bar("069500", "2026-01-06", "9500", "9600", "9400", "9500"),
                ),
                (
                    instrument("102110"),
                    bar("102110", "2026-01-06", "10000", "10100", "9900", "10000"),
                ),
            ]
            .into_iter()
            .collect(),
        );

        let mut decisions = BTreeMap::new();
        decisions.insert(
            d1,
            PlannedTarget {
                signal_date: d0,
                weights_ppm: weight_map(&[("069500", 1_000_000)]),
                cash_ppm: 0,
            },
        );
        decisions.insert(
            d2,
            PlannedTarget {
                signal_date: d1,
                weights_ppm: weight_map(&[("102110", 1_000_000)]),
                cash_ppm: 0,
            },
        );
        (bars, decisions, vec![d1, d2])
    }

    #[test]
    fn sell_halt_blocks_all_buys_and_conserves_accounting() {
        let (bars, decisions, eval_dates) = build_sell_halt_scenario();
        let profile = AccountProfile::isa_15bp_buf200();
        let result =
            simulate_etf11(&bars, &decisions, &eval_dates, &BTreeSet::new(), &profile).unwrap();

        assert_eq!(result.rebalances.len(), 2);
        assert_eq!(result.metrics.halted_sell_rebalance_count, 1);
        assert_eq!(result.metrics.unfilled_buy_order_count, 0);

        let halt_rebalance = &result.rebalances[1];
        assert!(halt_rebalance.sell_phase_incomplete);
        assert!(halt_rebalance.buy_phase_halted);
        assert!(halt_rebalance.fills.is_empty());
        assert_eq!(halt_rebalance.buy_notional, FixedPoint::ZERO);

        assert!(result.metrics.accounting_conservation_error.is_zero());
        assert!(
            result.metrics.accounting_conservation_error.abs()
                <= FixedPoint::parse("0.000001").unwrap()
        );
    }

    #[test]
    fn r4_zero_cost_and_realistic_taxable_profiles_differ_with_conservation() {
        let d0 = date("2026-01-02");
        let d1 = date("2026-01-05");
        let d2 = date("2026-01-06");
        let d3 = date("2026-01-07");

        let mut bars: BTreeMap<TradingDate, BTreeMap<InstrumentId, DailyBar>> = BTreeMap::new();
        for (day, open, close, high, low) in [
            (d0, "10000", "10000", "10100", "9900"),
            (d1, "10000", "10000", "10100", "9900"),
            (d2, "10200", "10200", "10300", "10100"),
            (d3, "10200", "10200", "10300", "10100"),
        ] {
            bars.insert(
                day,
                [
                    (
                        instrument("069500"),
                        bar("069500", &day.to_string(), open, high, low, close),
                    ),
                    (
                        instrument("114260"),
                        bar("114260", &day.to_string(), open, high, low, close),
                    ),
                ]
                .into_iter()
                .collect(),
            );
        }
        let mut decisions = BTreeMap::new();
        decisions.insert(
            d1,
            PlannedTarget {
                signal_date: d0,
                weights_ppm: weight_map(&[("114260", 1_000_000)]),
                cash_ppm: 0,
            },
        );
        decisions.insert(
            d2,
            PlannedTarget {
                signal_date: d1,
                weights_ppm: weight_map(&[("069500", 1_000_000)]),
                cash_ppm: 0,
            },
        );
        let eval_dates = vec![d1, d2, d3];

        let r4 = simulate_etf11(
            &bars,
            &decisions,
            &eval_dates,
            &BTreeSet::new(),
            &AccountProfile::zero_cost(),
        )
        .unwrap();
        let illustrative = simulate_etf11(
            &bars,
            &decisions,
            &eval_dates,
            &BTreeSet::new(),
            &AccountProfile::illustrative_10bp(),
        )
        .unwrap();
        let realistic = simulate_etf11(
            &bars,
            &decisions,
            &eval_dates,
            &BTreeSet::new(),
            &AccountProfile::kr_individual_buf200(),
        )
        .unwrap();

        assert!(r4.metrics.accounting_conservation_error.is_zero());
        assert!(illustrative.metrics.accounting_conservation_error.is_zero());
        assert!(realistic.metrics.accounting_conservation_error.is_zero());
        assert_eq!(r4.metrics.total_costs, FixedPoint::ZERO);
        assert_eq!(r4.metrics.total_tax_paid, FixedPoint::ZERO);
        assert!(illustrative.metrics.total_costs > FixedPoint::ZERO);
        assert!(realistic.metrics.total_costs > FixedPoint::ZERO);
        assert!(realistic.metrics.total_tax_paid > FixedPoint::ZERO);
        assert_ne!(r4.metrics.ending_nav, realistic.metrics.ending_nav);
    }

    #[test]
    fn lot_quantization_l1_drag_reports_cash_and_weight_deviation() {
        let shares = BTreeMap::from([(instrument("069500"), 50)]);
        let prices = price_map(&[("069500", "10000")]);
        let target = weight_map(&[("069500", 1_000_000)]);
        let drag =
            lot_quantization_l1_drag(&shares, &prices, FixedPoint::from_int(600_000), &target, 0)
                .unwrap();
        // actual weight 500000/600000 = 0.833333..., cash weight 0.166666...
        assert!(drag > FixedPoint::parse("0.33").unwrap());
        assert!(drag < FixedPoint::parse("0.34").unwrap());
    }

    #[test]
    fn simulate_portfolio_applies_per_instrument_tax_class_for_custom_symbol() {
        let d0 = date("2026-01-02");
        let d1 = date("2026-01-05");
        let d2 = date("2026-01-06");

        let mut bars: BTreeMap<TradingDate, BTreeMap<InstrumentId, DailyBar>> = BTreeMap::new();
        for (day, open, close, high, low) in [
            (d0, "10000", "10000", "10100", "9900"),
            (d1, "10000", "10000", "10100", "9900"),
            (d2, "10200", "10200", "10300", "10100"),
        ] {
            bars.insert(
                day,
                BTreeMap::from([(
                    instrument("005930"),
                    bar("005930", &day.to_string(), open, high, low, close),
                )]),
            );
        }
        let mut decisions = BTreeMap::new();
        decisions.insert(
            d1,
            PlannedTarget {
                signal_date: d0,
                weights_ppm: weight_map(&[("005930", 1_000_000)]),
                cash_ppm: 0,
            },
        );
        decisions.insert(
            d2,
            PlannedTarget {
                signal_date: d1,
                weights_ppm: BTreeMap::new(),
                cash_ppm: 1_000_000,
            },
        );
        let eval_dates = vec![d1, d2];
        let profile = AccountProfile::kr_individual_buf200();
        let custom = instrument("005930");

        let exempt_classes = BTreeMap::from([(custom.clone(), TaxClass::ExemptDomesticEquityEtf)]);
        let exempt = simulate_portfolio(
            &bars,
            &decisions,
            &eval_dates,
            &BTreeSet::new(),
            &profile,
            &exempt_classes,
        )
        .unwrap();
        assert_eq!(exempt.metrics.total_tax_paid, FixedPoint::ZERO);
        assert!(
            exempt.metrics.accounting_conservation_error.abs()
                <= FixedPoint::from_i128(1, 6).unwrap()
        );

        let taxable_classes = BTreeMap::from([(custom.clone(), TaxClass::TaxableNonEquityEtf)]);
        let taxable = simulate_portfolio(
            &bars,
            &decisions,
            &eval_dates,
            &BTreeSet::new(),
            &profile,
            &taxable_classes,
        )
        .unwrap();
        assert!(taxable.metrics.total_tax_paid > FixedPoint::ZERO);
        assert!(
            taxable.metrics.accounting_conservation_error.abs()
                <= FixedPoint::from_i128(1, 6).unwrap()
        );
        assert!(taxable.metrics.ending_nav < exempt.metrics.ending_nav);

        // Missing map entries default fail-closed to taxable non-equity ETF.
        let defaulted = simulate_portfolio(
            &bars,
            &decisions,
            &eval_dates,
            &BTreeSet::new(),
            &profile,
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            defaulted.metrics.total_tax_paid,
            taxable.metrics.total_tax_paid
        );
        assert_eq!(defaulted.metrics.ending_nav, taxable.metrics.ending_nav);
    }
}
