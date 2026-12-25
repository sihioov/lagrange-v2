//! Walk-forward validation and strategy comparison engine (`PR-2A`).
//!
//! Pure Rust, deterministic, and reusable by `lagrange-api` in `PR-2C`.
//! Every simulation decision reads only bars at or before its signal date.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use chrono::{Datelike, Months};
use serde::Serialize;

use crate::domain::{DailyBar, InstrumentId, KR_ETF_CORE_INSTRUMENTS, TradingDate};
use crate::etf11::{
    ETF11_BENCHMARK_INSTRUMENT, ETF11_TREND_FAST_WINDOW, ETF11_TREND_SLOW_WINDOW, Etf11Error,
    Etf11Panel, Etf11StrategyId, compute_etf11_target,
};
use crate::factors::sma;
use crate::global_daa::{GlobalDaaStrategyId, compute_global_daa_target_validated};
use crate::ledger::{
    AccountProfile, DailyRecord, PlannedTarget, SimulationMetrics, SimulationResult,
    simulate_portfolio,
};
use crate::registry::{
    RebalanceCadence, RegistryError, StrategyDefinition, StrategyEngineKind, StrategyPanel,
    StrategyRegistry, StrategyTargetSnapshot, TaxClass, builtin_strategy_definitions,
    check_single_order_cap_consistency,
};

pub const RISK_FREE_BENCHMARK_SYMBOL: &str = "153130.KRX";
pub const SEED_1M_KRW: i64 = 1_000_000;
pub const SEED_1M_LOT_DRAG_WARNING_THRESHOLD: f64 = 0.06;
pub const MAX_COMPARE_STRATEGIES: usize = 12;
pub const WALK_FORWARD_WARMUP_MONTHS: u32 = 36;
pub const WALK_FORWARD_FOLD_MONTHS: i32 = 12;
pub const WALK_FORWARD_MIN_SESSIONS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SkipReason {
    UnknownStrategy,
    NotRustBuiltin,
    MissingCuratedBars,
    InvalidDefinition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedStrategy {
    pub strategy_id: String,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StrategyFullPeriodMetrics {
    pub cagr: f64,
    pub sharpe: f64,
    pub excess_sharpe: Option<f64>,
    pub max_drawdown: f64,
    pub calmar: Option<f64>,
    pub turnover: f64,
    pub total_costs: f64,
    pub total_tax_paid: f64,
    pub mean_lot_quantization_l1_drag: f64,
    pub max_lot_quantization_l1_drag: f64,
    pub halted_sell_rebalance_count: usize,
    pub unfilled_buy_order_count: usize,
    pub accounting_conservation_error: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SeedOneMillionSensitivity {
    pub mean_lot_quantization_l1_drag: f64,
    pub max_lot_quantization_l1_drag: f64,
    pub lot_drag_warning: bool,
    pub cap_500k_compatible: bool,
    pub cap_750k_compatible: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WalkForwardFold {
    pub fold_index: usize,
    pub test_start_date: TradingDate,
    pub test_end_date: TradingDate,
    pub cagr: f64,
    pub excess_sharpe: Option<f64>,
    pub max_drawdown: f64,
    pub turnover: f64,
    pub total_tax_paid: f64,
    pub mean_lot_quantization_l1_drag: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WalkForwardSummary {
    pub total_folds: usize,
    pub positive_excess_sharpe_folds: usize,
    pub median_fold_cagr: Option<f64>,
    pub worst_fold_mdd: Option<f64>,
    pub folds: Vec<WalkForwardFold>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StrategyComparisonRow {
    pub strategy_id: String,
    pub strategy_family: String,
    pub status: String,
    pub max_active_positions: u16,
    pub max_single_weight_ppm: u32,
    pub full_period: StrategyFullPeriodMetrics,
    pub seed_1m: SeedOneMillionSensitivity,
    pub walk_forward: Option<WalkForwardSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StrategyComparisonReport {
    pub common_start_date: TradingDate,
    pub common_end_date: TradingDate,
    pub benchmark_instrument: String,
    pub profile_id: String,
    pub initial_capital_krw: i64,
    pub skipped_strategies: Vec<SkippedStrategy>,
    pub rows: Vec<StrategyComparisonRow>,
}

fn benchmark_close_index(benchmark_bars: &[DailyBar]) -> Option<BTreeMap<TradingDate, f64>> {
    let mut closes = BTreeMap::new();
    for bar in benchmark_bars {
        let close = bar.close.to_f64();
        if !close.is_finite() || close <= 0.0 {
            return None;
        }
        closes.insert(bar.trading_date, close);
    }
    Some(closes)
}

fn excess_sharpe_vs_benchmark_with_closes(
    daily_records: &[DailyRecord],
    closes: &BTreeMap<TradingDate, f64>,
) -> Option<f64> {
    let mut excess = Vec::with_capacity(daily_records.len().saturating_sub(1));
    for index in 1..daily_records.len() {
        let previous_date = daily_records[index - 1].session_date;
        let current_date = daily_records[index].session_date;
        let previous_close = *closes.get(&previous_date)?;
        let current_close = *closes.get(&current_date)?;
        let benchmark_return = current_close / previous_close - 1.0;
        let portfolio_return = daily_records[index].daily_return;
        let value = portfolio_return - benchmark_return;
        if !benchmark_return.is_finite() || !portfolio_return.is_finite() || !value.is_finite() {
            return None;
        }
        excess.push(value);
    }
    if excess.len() < 2 {
        return None;
    }
    let mean = excess.iter().sum::<f64>() / excess.len() as f64;
    let variance = excess
        .iter()
        .map(|value| {
            let delta = value - mean;
            delta * delta
        })
        .sum::<f64>()
        / (excess.len() - 1) as f64;
    let deviation = variance.sqrt();
    if !mean.is_finite() || !deviation.is_finite() || deviation <= 0.0 {
        return None;
    }
    let result = mean / deviation * 252.0_f64.sqrt();
    result.is_finite().then_some(result)
}

/// Annualized Sharpe ratio of daily strategy returns in excess of the risk-free
/// benchmark (`153130.KRX`) close-to-close return.
pub fn excess_sharpe_vs_benchmark(
    daily_records: &[DailyRecord],
    benchmark_bars: &[DailyBar],
) -> Option<f64> {
    let closes = benchmark_close_index(benchmark_bars)?;
    excess_sharpe_vs_benchmark_with_closes(daily_records, &closes)
}

pub fn calmar_ratio(cagr: f64, max_drawdown: f64) -> Option<f64> {
    if max_drawdown < 0.0 && cagr.is_finite() && max_drawdown.is_finite() {
        let result = cagr / max_drawdown.abs();
        result.is_finite().then_some(result)
    } else {
        None
    }
}

/// Calmar ratio from a positive drawdown magnitude (for example `0.30` for a
/// 30% peak-to-trough drawdown).
pub fn calmar_ratio_from_magnitude(cagr: f64, max_drawdown_magnitude: f64) -> Option<f64> {
    if max_drawdown_magnitude > 0.0 && cagr.is_finite() && max_drawdown_magnitude.is_finite() {
        let result = cagr / max_drawdown_magnitude;
        result.is_finite().then_some(result)
    } else {
        None
    }
}

/// Annualizes cumulative period turnover (`(buy + sell) / avg_nav`) using the
/// standard 252 trading-day year so multi-year comparisons report annual turnover.
pub fn annualized_turnover(cumulative_turnover: f64, trading_days: usize) -> f64 {
    if trading_days == 0 || !cumulative_turnover.is_finite() {
        return 0.0;
    }
    let result = cumulative_turnover * (252.0 / trading_days as f64);
    if result.is_finite() { result } else { 0.0 }
}

fn previous_common_session(
    panel: &StrategyPanel,
    universe: &[InstrumentId],
    before: TradingDate,
) -> Option<TradingDate> {
    let first = panel.bars.get(universe.first()?)?;
    let end = first.partition_point(|bar| bar.trading_date < before);
    for bar in first[..end].iter().rev() {
        let candidate = bar.trading_date;
        let all_present = universe.iter().all(|instrument| {
            panel
                .bars
                .get(instrument)
                .and_then(|series| {
                    series
                        .binary_search_by(|bar| bar.trading_date.cmp(&candidate))
                        .ok()
                })
                .is_some()
        });
        if all_present {
            return Some(candidate);
        }
    }
    None
}

enum TargetEngine {
    Etf11 {
        strategy: Etf11StrategyId,
        panel: Etf11Panel,
    },
    GlobalDaa(GlobalDaaStrategyId),
}

impl TargetEngine {
    fn snapshot(
        &self,
        strategy_panel: &StrategyPanel,
        signal_date: TradingDate,
    ) -> Result<StrategyTargetSnapshot, RegistryError> {
        match self {
            Self::Etf11 { strategy, panel } => {
                Ok(compute_etf11_target(*strategy, panel, signal_date)?)
            }
            Self::GlobalDaa(strategy) => {
                compute_global_daa_target_validated(*strategy, strategy_panel, signal_date)
            }
        }
    }
}

fn decision_for_signal(
    engine: &TargetEngine,
    panel: &StrategyPanel,
    signal_date: TradingDate,
) -> Result<(PlannedTarget, (Vec<u32>, u32)), RegistryError> {
    let snapshot = engine.snapshot(panel, signal_date)?;
    let weights_ppm = snapshot
        .items
        .iter()
        .map(|item| (item.instrument_id.clone(), item.target_weight_ppm.get()))
        .collect::<BTreeMap<_, _>>();
    let key = (
        snapshot
            .items
            .iter()
            .map(|item| item.target_weight_ppm.get())
            .collect::<Vec<_>>(),
        snapshot.cash_weight_ppm.get(),
    );
    Ok((
        PlannedTarget {
            signal_date,
            weights_ppm,
            cash_ppm: snapshot.cash_weight_ppm.get(),
        },
        key,
    ))
}

fn same_calendar_week(left: TradingDate, right: TradingDate) -> bool {
    let left = left.as_naive();
    let right = right.as_naive();
    left.year() == right.year() && left.iso_week() == right.iso_week()
}

/// Builds decisions from the strategy cadence with zero lookahead and runs
/// `simulate_portfolio` on the requested evaluation dates.
pub fn simulate_builtin_strategy(
    strategy_id: &str,
    panel: &StrategyPanel,
    eval_dates: &[TradingDate],
    inflow_dates: &BTreeSet<TradingDate>,
    profile: &AccountProfile,
    tax_classes: &BTreeMap<InstrumentId, TaxClass>,
) -> Result<SimulationResult, RegistryError> {
    panel.validate()?;
    if eval_dates.is_empty() {
        return Err(RegistryError::InvalidPanel(
            "evaluation dates must not be empty",
        ));
    }
    let registry = StrategyRegistry::builtin();
    let definition = registry
        .definition(strategy_id)
        .ok_or_else(|| RegistryError::UnknownStrategy(strategy_id.to_owned()))?
        .clone();
    if definition.engine_kind != StrategyEngineKind::RustBuiltin {
        return Err(RegistryError::NotRustBuiltin(strategy_id.to_owned()));
    }
    let last_eval = *eval_dates.last().expect("evaluation dates are non-empty");
    let engine = if let Ok(strategy) = Etf11StrategyId::from_str(strategy_id) {
        let mut subset = BTreeMap::new();
        for canonical in KR_ETF_CORE_INSTRUMENTS {
            let instrument = InstrumentId::parse(canonical)?;
            if let Some(series) = panel.bars.get(&instrument) {
                let end = series.partition_point(|bar| bar.trading_date <= last_eval);
                subset.insert(instrument, series[..end].to_vec());
            }
        }
        TargetEngine::Etf11 {
            strategy,
            panel: Etf11Panel::new(subset)?,
        }
    } else if let Ok(strategy) = GlobalDaaStrategyId::from_str(strategy_id) {
        TargetEngine::GlobalDaa(strategy)
    } else {
        return Err(RegistryError::UnknownStrategy(strategy_id.to_owned()));
    };
    let first_eval = eval_dates[0];
    let previous_session = previous_common_session(panel, &definition.allowed_universe, first_eval);
    let is_buy_and_hold = strategy_id == "buy_and_hold";
    let mut decisions: BTreeMap<TradingDate, PlannedTarget> = BTreeMap::new();
    if is_buy_and_hold {
        if let Some(previous) = previous_session {
            let (planned, _) = decision_for_signal(&engine, panel, previous)?;
            decisions.insert(first_eval, planned);
        } else if let Some(&second) = eval_dates.get(1) {
            let (planned, _) = decision_for_signal(&engine, panel, first_eval)?;
            decisions.insert(second, planned);
        }
    } else {
        match definition.rebalance_cadence {
            RebalanceCadence::DailySignalChange => {
                let is_trend_following = matches!(
                    engine,
                    TargetEngine::Etf11 {
                        strategy: Etf11StrategyId::TrendFollowing,
                        ..
                    }
                );
                let trend_data = if is_trend_following {
                    let benchmark = InstrumentId::parse(ETF11_BENCHMARK_INSTRUMENT)?;
                    let series = panel
                        .bars
                        .get(&benchmark)
                        .ok_or(RegistryError::Etf11(Etf11Error::MissingInstrument))?;
                    let end = series.partition_point(|bar| bar.trading_date <= last_eval);
                    let bars_slice = &series[..end];
                    let closes = bars_slice
                        .iter()
                        .map(|bar| bar.adj_close.to_f64())
                        .collect::<Vec<_>>();
                    Some((bars_slice, closes))
                } else {
                    None
                };
                let mut pairs = Vec::new();
                if let Some(previous) = previous_session {
                    pairs.push((previous, first_eval));
                }
                for window in eval_dates.windows(2) {
                    pairs.push((window[0], window[1]));
                }
                let mut previous_key: Option<(Vec<u32>, u32)> = None;
                let mut previous_trend_state: Option<bool> = None;
                for (signal_date, execution_date) in pairs {
                    if let Some((bars_slice, closes)) = &trend_data {
                        let end = bars_slice.partition_point(|bar| bar.trading_date <= signal_date);
                        let state = matches!(
                            (
                                sma(&closes[..end], ETF11_TREND_FAST_WINDOW),
                                sma(&closes[..end], ETF11_TREND_SLOW_WINDOW)
                            ),
                            (Some(fast), Some(slow)) if fast > slow
                        );
                        if previous_trend_state == Some(state) {
                            continue;
                        }
                        previous_trend_state = Some(state);
                    }
                    let (planned, key) = decision_for_signal(&engine, panel, signal_date)?;
                    if previous_key.as_ref() != Some(&key) {
                        decisions.insert(execution_date, planned);
                    }
                    previous_key = Some(key);
                }
            }
            RebalanceCadence::MonthlyLastBday | RebalanceCadence::WeeklyLastBday => {
                let monthly = definition.rebalance_cadence == RebalanceCadence::MonthlyLastBday;
                if let Some(previous) = previous_session {
                    let (planned, _) = decision_for_signal(&engine, panel, previous)?;
                    decisions.insert(first_eval, planned);
                }
                for window in eval_dates.windows(2) {
                    let left = window[0].as_naive();
                    let right = window[1].as_naive();
                    let boundary = if monthly {
                        left.year() != right.year() || left.month() != right.month()
                    } else {
                        !same_calendar_week(window[0], window[1])
                    };
                    if boundary {
                        let (planned, _) = decision_for_signal(&engine, panel, window[0])?;
                        decisions.insert(window[1], planned);
                    }
                }
            }
            RebalanceCadence::ManualOnly => {}
        }
    }

    let mut needed_dates: BTreeSet<TradingDate> = eval_dates.iter().copied().collect();
    for decision in decisions.values() {
        needed_dates.insert(decision.signal_date);
    }
    let mut bars_by_date: BTreeMap<TradingDate, BTreeMap<InstrumentId, DailyBar>> = BTreeMap::new();
    for instrument in &definition.allowed_universe {
        let Some(series) = panel.bars.get(instrument) else {
            continue;
        };
        for bar in series {
            if needed_dates.contains(&bar.trading_date) {
                bars_by_date
                    .entry(bar.trading_date)
                    .or_default()
                    .insert(instrument.clone(), bar.clone());
            }
        }
    }
    simulate_portfolio(
        &bars_by_date,
        &decisions,
        eval_dates,
        inflow_dates,
        profile,
        tax_classes,
    )
    .map_err(RegistryError::from)
}

fn monthly_inflow_dates(
    eval_dates: &[TradingDate],
    monthly_inflow_krw: i64,
) -> BTreeSet<TradingDate> {
    let mut dates = BTreeSet::new();
    if monthly_inflow_krw <= 0 {
        return dates;
    }
    let mut seen_months = BTreeSet::new();
    for date in eval_dates {
        let naive = date.as_naive();
        if seen_months.insert((naive.year(), naive.month())) {
            dates.insert(*date);
        }
    }
    dates
}

fn month_index(date: chrono::NaiveDate) -> i32 {
    date.year() * 12 + date.month() as i32 - 1
}

fn walk_forward_fold_dates(
    common_sessions: &[TradingDate],
) -> Vec<(TradingDate, Vec<TradingDate>)> {
    let Some(&first) = common_sessions.first() else {
        return Vec::new();
    };
    let Some(&last) = common_sessions.last() else {
        return Vec::new();
    };
    let threshold = first
        .as_naive()
        .checked_add_months(Months::new(WALK_FORWARD_WARMUP_MONTHS))
        .unwrap_or(first.as_naive());
    let threshold_month = month_index(threshold);
    let boundary_month = if threshold.day() == 1 {
        threshold_month
    } else {
        threshold_month + 1
    };
    let last_month = month_index(last.as_naive());
    let mut folds = Vec::new();
    let mut fold_month = boundary_month;
    loop {
        let end_month = fold_month + WALK_FORWARD_FOLD_MONTHS - 1;
        if end_month > last_month {
            break;
        }
        let fold_dates = common_sessions
            .iter()
            .copied()
            .filter(|date| {
                let month = month_index(date.as_naive());
                month >= fold_month && month <= end_month
            })
            .collect::<Vec<_>>();
        if fold_dates.len() >= WALK_FORWARD_MIN_SESSIONS {
            folds.push((fold_dates[0], fold_dates));
        }
        fold_month += WALK_FORWARD_FOLD_MONTHS;
    }
    folds
}

fn median(values: impl IntoIterator<Item = f64>) -> Option<f64> {
    let mut sorted = values.into_iter().collect::<Vec<_>>();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    if sorted.len() % 2 == 1 {
        Some(sorted[sorted.len() / 2])
    } else {
        Some((sorted[sorted.len() / 2 - 1] + sorted[sorted.len() / 2]) / 2.0)
    }
}

fn run_walk_forward(
    definition: &StrategyDefinition,
    panel: &StrategyPanel,
    common_sessions: &[TradingDate],
    profile: &AccountProfile,
    tax_classes: &BTreeMap<InstrumentId, TaxClass>,
    benchmark_closes: &BTreeMap<TradingDate, f64>,
) -> Result<WalkForwardSummary, RegistryError> {
    let mut folds = Vec::new();
    for (fold_index, (_test_start, fold_dates)) in walk_forward_fold_dates(common_sessions)
        .into_iter()
        .enumerate()
    {
        let test_start_date = fold_dates[0];
        let test_end_date = *fold_dates.last().expect("fold dates are non-empty");
        let inflow_dates = monthly_inflow_dates(&fold_dates, profile.monthly_inflow_krw);
        let result = simulate_builtin_strategy(
            &definition.strategy_id,
            panel,
            &fold_dates,
            &inflow_dates,
            profile,
            tax_classes,
        )?;
        let excess_sharpe = excess_sharpe_vs_benchmark_with_closes(&result.daily, benchmark_closes);
        folds.push(WalkForwardFold {
            fold_index,
            test_start_date,
            test_end_date,
            cagr: result.metrics.cagr,
            excess_sharpe,
            max_drawdown: result.metrics.max_drawdown,
            turnover: result.metrics.turnover,
            total_tax_paid: result.metrics.total_tax_paid.to_f64(),
            mean_lot_quantization_l1_drag: result.metrics.mean_lot_quantization_l1_drag,
        });
    }
    let total_folds = folds.len();
    let positive_excess_sharpe_folds = folds
        .iter()
        .filter(|fold| fold.excess_sharpe.is_some_and(|value| value > 0.0))
        .count();
    let median_fold_cagr = median(folds.iter().map(|fold| fold.cagr));
    let worst_fold_mdd = folds.iter().map(|fold| fold.max_drawdown).reduce(f64::max);
    Ok(WalkForwardSummary {
        total_folds,
        positive_excess_sharpe_folds,
        median_fold_cagr,
        worst_fold_mdd,
        folds,
    })
}

fn full_period_metrics(
    metrics: &SimulationMetrics,
    result_daily: &[DailyRecord],
    benchmark_closes: &BTreeMap<TradingDate, f64>,
) -> StrategyFullPeriodMetrics {
    let excess_sharpe = excess_sharpe_vs_benchmark_with_closes(result_daily, benchmark_closes);
    let calmar = calmar_ratio_from_magnitude(metrics.cagr, metrics.max_drawdown);
    StrategyFullPeriodMetrics {
        cagr: metrics.cagr,
        sharpe: metrics.sharpe,
        excess_sharpe,
        max_drawdown: metrics.max_drawdown,
        calmar,
        turnover: annualized_turnover(metrics.turnover, result_daily.len()),
        total_costs: metrics.total_costs.to_f64(),
        total_tax_paid: metrics.total_tax_paid.to_f64(),
        mean_lot_quantization_l1_drag: metrics.mean_lot_quantization_l1_drag,
        max_lot_quantization_l1_drag: metrics.max_lot_quantization_l1_drag,
        halted_sell_rebalance_count: metrics.halted_sell_rebalance_count,
        unfilled_buy_order_count: metrics.unfilled_buy_order_count,
        accounting_conservation_error: metrics.accounting_conservation_error.to_f64(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn compare_builtin_strategies(
    strategy_ids: &[String],
    panel: &StrategyPanel,
    profile: &AccountProfile,
    tax_classes: &BTreeMap<InstrumentId, TaxClass>,
    start_date: Option<TradingDate>,
    end_date: Option<TradingDate>,
    include_walk_forward: bool,
    metadata_overrides: Option<&BTreeMap<String, StrategyDefinition>>,
) -> Result<StrategyComparisonReport, RegistryError> {
    panel.validate()?;
    let registry = StrategyRegistry::builtin();
    let explicit_ids = !strategy_ids.is_empty();
    let raw_requested_ids = if explicit_ids {
        strategy_ids.to_vec()
    } else {
        builtin_strategy_definitions()
            .into_iter()
            .map(|definition| definition.strategy_id)
            .collect::<Vec<_>>()
    };
    let mut seen_ids = BTreeSet::new();
    let requested_ids = raw_requested_ids
        .into_iter()
        .filter(|id| seen_ids.insert(id.clone()))
        .collect::<Vec<_>>();
    if explicit_ids && requested_ids.len() > MAX_COMPARE_STRATEGIES {
        return Err(RegistryError::TooManyStrategies {
            max: MAX_COMPARE_STRATEGIES,
        });
    }
    let benchmark_id = InstrumentId::parse(RISK_FREE_BENCHMARK_SYMBOL)?;
    let benchmark_bars = panel
        .bars
        .get(&benchmark_id)
        .filter(|bars| !bars.is_empty())
        .ok_or(RegistryError::MissingBenchmark)?;
    let benchmark_closes = benchmark_close_index(benchmark_bars).unwrap_or_default();
    let mut skipped_strategies = Vec::new();
    let mut ready_definitions = Vec::new();
    for strategy_id in &requested_ids {
        let Some(core_definition) = registry.definition(strategy_id) else {
            skipped_strategies.push(SkippedStrategy {
                strategy_id: strategy_id.clone(),
                reason: SkipReason::UnknownStrategy,
            });
            continue;
        };
        let definition = match metadata_overrides.and_then(|overrides| overrides.get(strategy_id)) {
            Some(override_definition) => {
                if override_definition.engine_kind != StrategyEngineKind::RustBuiltin {
                    skipped_strategies.push(SkippedStrategy {
                        strategy_id: strategy_id.clone(),
                        reason: SkipReason::NotRustBuiltin,
                    });
                    continue;
                }
                if override_definition.allowed_universe_sha256()
                    != core_definition.allowed_universe_sha256()
                {
                    return Err(RegistryError::UniverseMismatch {
                        strategy_id: strategy_id.clone(),
                    });
                }
                override_definition.clone()
            }
            None => {
                if core_definition.engine_kind != StrategyEngineKind::RustBuiltin {
                    skipped_strategies.push(SkippedStrategy {
                        strategy_id: strategy_id.clone(),
                        reason: SkipReason::NotRustBuiltin,
                    });
                    continue;
                }
                core_definition.clone()
            }
        };
        let missing_bars = definition.allowed_universe.iter().any(|instrument| {
            panel
                .bars
                .get(instrument)
                .is_none_or(|bars| bars.is_empty())
        });
        if missing_bars {
            skipped_strategies.push(SkippedStrategy {
                strategy_id: strategy_id.clone(),
                reason: SkipReason::MissingCuratedBars,
            });
            continue;
        }
        ready_definitions.push(definition);
        if !explicit_ids && ready_definitions.len() >= MAX_COMPARE_STRATEGIES {
            break;
        }
    }
    if ready_definitions.is_empty() {
        return Err(RegistryError::NoReadyStrategies);
    }
    let mut common_dates: Option<BTreeSet<TradingDate>> = None;
    for definition in &ready_definitions {
        for instrument in &definition.allowed_universe {
            let dates = panel
                .bars
                .get(instrument)
                .expect("ready strategy universe bars exist")
                .iter()
                .map(|bar| bar.trading_date)
                .collect::<BTreeSet<_>>();
            common_dates = Some(match common_dates {
                None => dates,
                Some(previous) => previous.intersection(&dates).copied().collect(),
            });
        }
    }
    let benchmark_dates = benchmark_bars
        .iter()
        .map(|bar| bar.trading_date)
        .collect::<BTreeSet<_>>();
    let common_dates = common_dates
        .unwrap_or_default()
        .intersection(&benchmark_dates)
        .copied()
        .filter(|date| start_date.is_none_or(|start| *date >= start))
        .filter(|date| end_date.is_none_or(|end| *date <= end))
        .collect::<Vec<_>>();
    if common_dates.is_empty() {
        return Err(RegistryError::EmptyCommonRange);
    }
    let common_start_date = common_dates[0];
    let common_end_date = *common_dates.last().expect("common dates are non-empty");
    let full_inflow_dates = monthly_inflow_dates(&common_dates, profile.monthly_inflow_krw);
    let mut rows = Vec::with_capacity(ready_definitions.len());
    for definition in &ready_definitions {
        let full_result = simulate_builtin_strategy(
            &definition.strategy_id,
            panel,
            &common_dates,
            &full_inflow_dates,
            profile,
            tax_classes,
        )?;
        let full_period =
            full_period_metrics(&full_result.metrics, &full_result.daily, &benchmark_closes);
        let mut seed_profile = profile.clone();
        seed_profile.initial_capital_krw = SEED_1M_KRW;
        seed_profile.monthly_inflow_krw = 0;
        let seed_result = simulate_builtin_strategy(
            &definition.strategy_id,
            panel,
            &common_dates,
            &BTreeSet::new(),
            &seed_profile,
            tax_classes,
        )?;
        let mean_seed_drag = seed_result.metrics.mean_lot_quantization_l1_drag;
        let seed_1m = SeedOneMillionSensitivity {
            mean_lot_quantization_l1_drag: mean_seed_drag,
            max_lot_quantization_l1_drag: seed_result.metrics.max_lot_quantization_l1_drag,
            lot_drag_warning: mean_seed_drag > SEED_1M_LOT_DRAG_WARNING_THRESHOLD,
            cap_500k_compatible: check_single_order_cap_consistency(
                1_500_000,
                definition.max_single_weight_ppm,
                500_000,
            ),
            cap_750k_compatible: check_single_order_cap_consistency(
                1_500_000,
                definition.max_single_weight_ppm,
                750_000,
            ),
        };
        let walk_forward = if include_walk_forward {
            Some(run_walk_forward(
                definition,
                panel,
                &common_dates,
                profile,
                tax_classes,
                &benchmark_closes,
            )?)
        } else {
            None
        };
        rows.push(StrategyComparisonRow {
            strategy_id: definition.strategy_id.clone(),
            strategy_family: definition.strategy_family.as_str().to_owned(),
            status: definition.status.as_str().to_owned(),
            max_active_positions: definition.max_active_positions,
            max_single_weight_ppm: definition.max_single_weight_ppm,
            full_period,
            seed_1m,
            walk_forward,
        });
    }
    Ok(StrategyComparisonReport {
        common_start_date,
        common_end_date,
        benchmark_instrument: RISK_FREE_BENCHMARK_SYMBOL.to_owned(),
        profile_id: profile.id.clone(),
        initial_capital_krw: profile.initial_capital_krw,
        skipped_strategies,
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{FixedPoint, Price};
    use crate::registry::builtin_tax_classes;
    use chrono::{Duration, NaiveDate, Weekday};
    use std::time::{Duration as StdDuration, Instant};

    fn price_from_f64(value: f64) -> Price {
        Price::from_scale4_bits((value * 10_000.0).round() as i128).expect("positive test price")
    }

    fn date(value: &str) -> TradingDate {
        TradingDate::parse(value).expect("date")
    }

    fn bar(instrument_id: &InstrumentId, trading_date: TradingDate, close: f64) -> DailyBar {
        let price = price_from_f64(close);
        DailyBar {
            instrument_id: instrument_id.clone(),
            trading_date,
            open: price,
            high: price,
            low: price,
            close: price,
            adj_close: price,
            volume: 1_000,
            trading_value: None,
        }
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-12,
            "actual {actual} expected {expected}"
        );
    }

    #[test]
    fn excess_sharpe_vs_benchmark_matches_sample_math_and_guards() {
        let dates = [
            date("2024-01-02"),
            date("2024-01-03"),
            date("2024-01-04"),
            date("2024-01-05"),
            date("2024-01-08"),
        ];
        let strategy_returns = [0.5, 0.012, -0.004, 0.008, 0.002];
        let daily_records = dates
            .iter()
            .zip(strategy_returns)
            .map(|(session_date, daily_return)| DailyRecord {
                session_date: *session_date,
                nav: FixedPoint::from_int(10_000_000),
                cash: FixedPoint::ZERO,
                daily_return,
                cash_inflow: 0,
                rebalance: false,
            })
            .collect::<Vec<_>>();
        let benchmark = InstrumentId::parse(RISK_FREE_BENCHMARK_SYMBOL).unwrap();
        let benchmark_closes = [100.0, 100.5, 100.7, 101.0, 100.9];
        let benchmark_bars = dates
            .iter()
            .zip(benchmark_closes)
            .map(|(trading_date, close)| bar(&benchmark, *trading_date, close))
            .collect::<Vec<_>>();
        let excess = (1..dates.len())
            .map(|index| {
                let benchmark_return = benchmark_closes[index] / benchmark_closes[index - 1] - 1.0;
                strategy_returns[index] - benchmark_return
            })
            .collect::<Vec<_>>();
        let mean = excess.iter().sum::<f64>() / excess.len() as f64;
        let variance = excess
            .iter()
            .map(|value| {
                let delta = value - mean;
                delta * delta
            })
            .sum::<f64>()
            / (excess.len() - 1) as f64;
        let expected = mean / variance.sqrt() * 252.0_f64.sqrt();
        let actual = excess_sharpe_vs_benchmark(&daily_records, &benchmark_bars).unwrap();
        assert_close(actual, expected);

        assert!(excess_sharpe_vs_benchmark(&daily_records[..2], &benchmark_bars).is_none());
        let missing_benchmark = &benchmark_bars[..2];
        assert!(excess_sharpe_vs_benchmark(&daily_records, missing_benchmark).is_none());

        let flat_benchmark = dates
            .iter()
            .map(|trading_date| bar(&benchmark, *trading_date, 100.0))
            .collect::<Vec<_>>();
        let flat_strategy = dates
            .iter()
            .map(|session_date| DailyRecord {
                session_date: *session_date,
                nav: FixedPoint::from_int(10_000_000),
                cash: FixedPoint::ZERO,
                daily_return: 0.0,
                cash_inflow: 0,
                rebalance: false,
            })
            .collect::<Vec<_>>();
        assert!(excess_sharpe_vs_benchmark(&flat_strategy, &flat_benchmark).is_none());
    }

    #[test]
    fn calmar_ratio_uses_negative_drawdown_guard() {
        assert_eq!(calmar_ratio(0.12, -0.30), Some(0.4));
        assert_eq!(calmar_ratio(-0.05, -0.25), Some(-0.2));
        assert_eq!(calmar_ratio(0.12, 0.0), None);
        assert_eq!(calmar_ratio(0.12, 0.30), None);
        assert_eq!(calmar_ratio(f64::NAN, -0.30), None);
        assert_eq!(calmar_ratio(0.12, f64::NEG_INFINITY), None);
    }

    #[test]
    fn calmar_ratio_from_magnitude_requires_positive_drawdown() {
        assert_eq!(calmar_ratio_from_magnitude(0.12, 0.30), Some(0.4));
        assert_eq!(calmar_ratio_from_magnitude(-0.05, 0.25), Some(-0.2));
        assert_eq!(calmar_ratio_from_magnitude(0.12, 0.0), None);
        assert_eq!(calmar_ratio_from_magnitude(0.12, -0.30), None);
        assert_eq!(calmar_ratio_from_magnitude(f64::NAN, 0.30), None);
        assert_eq!(calmar_ratio_from_magnitude(0.12, f64::INFINITY), None);
    }

    #[test]
    fn annualized_turnover_scales_cumulative_turnover_by_252_trading_days() {
        assert_close(annualized_turnover(8.0, 2_016), 1.0);
        assert_close(annualized_turnover(2.5, 252), 2.5);
        assert_close(annualized_turnover(1.0, 126), 2.0);
        assert_close(annualized_turnover(5.0, 0), 0.0);
        assert_close(annualized_turnover(f64::NAN, 252), 0.0);
        assert_close(annualized_turnover(f64::INFINITY, 252), 0.0);
    }

    fn business_days(start: (i32, u32, u32), end: (i32, u32, u32)) -> Vec<TradingDate> {
        let mut current =
            NaiveDate::from_ymd_opt(start.0, start.1, start.2).expect("valid start date");
        let end = NaiveDate::from_ymd_opt(end.0, end.1, end.2).expect("valid end date");
        let mut dates = Vec::new();
        while current <= end {
            if !matches!(current.weekday(), Weekday::Sat | Weekday::Sun) {
                dates.push(TradingDate::from_naive(current));
            }
            current += Duration::days(1);
        }
        dates
    }

    fn synthetic_15_symbol_panel() -> StrategyPanel {
        let dates = business_days((2018, 1, 2), (2026, 12, 31));
        let symbols = [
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
            "195980.KRX",
            "229200.KRX",
            "261240.KRX",
            "304660.KRX",
            "305080.KRX",
        ];
        let mut bars = BTreeMap::new();
        for (symbol_index, symbol) in symbols.iter().enumerate() {
            let instrument_id = InstrumentId::parse(symbol).expect("instrument");
            let symbol_index_f64 = symbol_index as f64;
            let base = 7_000.0 + symbol_index_f64 * 550.0;
            let drift = 0.00022 + (symbol_index_f64 % 5.0 - 2.0) * 0.00009;
            let mut previous_close = base;
            let mut series = Vec::with_capacity(dates.len());
            for (day_index, &trading_date) in dates.iter().enumerate() {
                let t = day_index as f64;
                let trend = (drift * t).exp();
                let wave = 1.0
                    + 0.12 * ((t / 55.0) + symbol_index_f64 * 0.7).sin()
                    + 0.04 * ((t / 17.0) + symbol_index_f64 * 1.3).cos();
                let close_value = (base * trend * wave).max(1.0);
                let open_value = if day_index == 0 {
                    close_value
                } else {
                    (previous_close * (1.0 + 0.002 * (t * 0.7 + symbol_index_f64).sin())).max(1.0)
                };
                let open_bits = (open_value * 10_000.0).round() as i128;
                let close_bits = (close_value * 10_000.0).round() as i128;
                let wing = ((base * 10_000.0 * 0.002).round() as i128).max(1);
                let high_bits = open_bits.max(close_bits) + wing;
                let low_bits = (open_bits.min(close_bits) - wing).max(1);
                let open = Price::from_scale4_bits(open_bits).expect("open");
                let high = Price::from_scale4_bits(high_bits).expect("high");
                let low = Price::from_scale4_bits(low_bits).expect("low");
                let close = Price::from_scale4_bits(close_bits).expect("close");
                previous_close = close_value;
                series.push(DailyBar {
                    instrument_id: instrument_id.clone(),
                    trading_date,
                    open,
                    high,
                    low,
                    close,
                    adj_close: close,
                    volume: 1_000_000 + (day_index as u64 % 1_000),
                    trading_value: None,
                });
            }
            bars.insert(instrument_id, series);
        }
        StrategyPanel::new(bars).expect("valid synthetic panel")
    }

    #[test]
    fn compare_all_eleven_builtin_strategies_with_walk_forward_is_conserved_and_lookahead_free() {
        let panel = synthetic_15_symbol_panel();
        let tax_classes = builtin_tax_classes();
        let profile = AccountProfile::kr_individual_buf200();
        let strategy_ids = builtin_strategy_definitions()
            .into_iter()
            .map(|definition| definition.strategy_id)
            .collect::<Vec<_>>();
        assert_eq!(strategy_ids.len(), 11);

        let started = Instant::now();
        let report = compare_builtin_strategies(
            &strategy_ids,
            &panel,
            &profile,
            &tax_classes,
            None,
            None,
            true,
            None,
        )
        .expect("comparison succeeds");
        let elapsed = started.elapsed();
        eprintln!(
            "compare_builtin_strategies(11 strategies, walk-forward) elapsed_ms={}",
            elapsed.as_millis()
        );
        let max_elapsed = if cfg!(debug_assertions) {
            StdDuration::from_secs(30)
        } else {
            StdDuration::from_secs(10)
        };
        assert!(
            elapsed < max_elapsed,
            "comparison took {elapsed:?} (limit {max_elapsed:?})"
        );
        assert!(report.skipped_strategies.is_empty());
        assert_eq!(report.rows.len(), 11);
        assert_eq!(report.benchmark_instrument, RISK_FREE_BENCHMARK_SYMBOL);
        assert_eq!(report.profile_id, profile.id);
        assert_eq!(report.initial_capital_krw, profile.initial_capital_krw);
        assert!(report.common_start_date < report.common_end_date);
        for row in &report.rows {
            assert!(row.full_period.cagr.is_finite(), "{}", row.strategy_id);
            assert!(row.full_period.sharpe.is_finite(), "{}", row.strategy_id);
            assert!(
                row.full_period
                    .excess_sharpe
                    .is_none_or(|value| value.is_finite()),
                "{}",
                row.strategy_id
            );
            assert!(
                row.full_period.max_drawdown.is_finite() && row.full_period.max_drawdown >= 0.0,
                "{}",
                row.strategy_id
            );
            assert!(
                row.full_period.calmar.is_none_or(|value| value.is_finite()),
                "{}",
                row.strategy_id
            );
            assert!(
                row.full_period.accounting_conservation_error.abs() <= 1e-6,
                "{} conservation error {}",
                row.strategy_id,
                row.full_period.accounting_conservation_error
            );
            assert!(row.seed_1m.mean_lot_quantization_l1_drag >= 0.0);
            let walk_forward = row
                .walk_forward
                .as_ref()
                .expect("walk-forward summary must be present");
            assert!(
                walk_forward.total_folds >= 4,
                "{} folds {}",
                row.strategy_id,
                walk_forward.total_folds
            );
            assert_eq!(walk_forward.total_folds, walk_forward.folds.len());
            assert!(walk_forward.positive_excess_sharpe_folds <= walk_forward.total_folds);
            assert!(walk_forward.median_fold_cagr.is_some_and(f64::is_finite));
            assert!(
                walk_forward
                    .worst_fold_mdd
                    .is_some_and(|value| value >= 0.0)
            );
            for fold in &walk_forward.folds {
                assert!(fold.cagr.is_finite());
                assert!(fold.excess_sharpe.is_none_or(f64::is_finite));
                assert!(fold.max_drawdown >= 0.0);
                assert!(fold.turnover >= 0.0);
            }
        }
        let baa_top3 = report
            .rows
            .iter()
            .find(|row| row.strategy_id == "baa_g4_top3_kr")
            .expect("baa top3 row");
        assert!(baa_top3.seed_1m.cap_500k_compatible);
        assert!(baa_top3.seed_1m.cap_750k_compatible);
        let common_sessions = panel
            .bars
            .get(&InstrumentId::parse(RISK_FREE_BENCHMARK_SYMBOL).unwrap())
            .unwrap()
            .iter()
            .map(|entry| entry.trading_date)
            .filter(|day| *day >= report.common_start_date && *day <= report.common_end_date)
            .collect::<Vec<_>>();
        let direct_baa = simulate_builtin_strategy(
            "baa_g4_top3_kr",
            &panel,
            &common_sessions,
            &BTreeSet::new(),
            &profile,
            &tax_classes,
        )
        .expect("direct baa simulation succeeds");
        assert!(direct_baa.metrics.turnover > 0.0);
        assert_close(
            baa_top3.full_period.turnover,
            annualized_turnover(direct_baa.metrics.turnover, direct_baa.daily.len()),
        );
        assert!(baa_top3.full_period.turnover < direct_baa.metrics.turnover);
        let vaa_single = report
            .rows
            .iter()
            .find(|row| row.strategy_id == "vaa_g4_single_kr")
            .expect("vaa single row");
        assert!(!vaa_single.seed_1m.cap_500k_compatible);
        assert!(!vaa_single.seed_1m.cap_750k_compatible);

        let fold_end = report.rows[0].walk_forward.as_ref().unwrap().folds[0].test_end_date;
        let mut mutated_bars = panel.bars.clone();
        for series in mutated_bars.values_mut() {
            for entry in series
                .iter_mut()
                .filter(|entry| entry.trading_date > fold_end)
            {
                let bump = |price: Price| {
                    Price::from_scale4_bits((price.scale4_bits() * 13) / 10)
                        .expect("bumped price remains positive")
                };
                entry.open = bump(entry.open);
                entry.high = bump(entry.high);
                entry.low = bump(entry.low);
                entry.close = bump(entry.close);
                entry.adj_close = bump(entry.adj_close);
                entry.volume += 1;
            }
        }
        let mutated_panel = StrategyPanel::new(mutated_bars).expect("mutated panel is valid");
        let mutated_report = compare_builtin_strategies(
            &strategy_ids,
            &mutated_panel,
            &profile,
            &tax_classes,
            None,
            None,
            true,
            None,
        )
        .expect("mutated comparison succeeds");
        for (baseline_row, mutated_row) in report.rows.iter().zip(&mutated_report.rows) {
            let baseline_fold = &baseline_row.walk_forward.as_ref().unwrap().folds[0];
            let mutated_fold = &mutated_row.walk_forward.as_ref().unwrap().folds[0];
            assert_eq!(
                baseline_fold, mutated_fold,
                "fold 0 changed after mutating bars after {} for {}",
                fold_end, baseline_row.strategy_id
            );
        }
    }

    #[test]
    fn compare_rejects_too_many_explicit_ids_only_after_dedup() {
        let panel = synthetic_15_symbol_panel();
        let tax_classes = builtin_tax_classes();
        let profile = AccountProfile::kr_individual_buf200();
        let unique: Vec<String> = (0..=MAX_COMPARE_STRATEGIES)
            .map(|index| format!("strategy_{index}"))
            .collect();
        let error = compare_builtin_strategies(
            &unique,
            &panel,
            &profile,
            &tax_classes,
            None,
            None,
            false,
            None,
        )
        .expect_err("over cap must fail");
        assert!(matches!(
            error,
            RegistryError::TooManyStrategies { max } if max == MAX_COMPARE_STRATEGIES
        ));

        let mut deduplicated = unique[..MAX_COMPARE_STRATEGIES].to_vec();
        deduplicated.push(deduplicated[0].clone());
        let error = compare_builtin_strategies(
            &deduplicated,
            &panel,
            &profile,
            &tax_classes,
            None,
            None,
            false,
            None,
        )
        .expect_err("all unknown strategies are not ready");
        assert!(matches!(error, RegistryError::NoReadyStrategies));
    }

    #[test]
    fn compare_reports_typed_missing_benchmark_and_empty_range() {
        let tax_classes = builtin_tax_classes();
        let profile = AccountProfile::kr_individual_buf200();
        let empty_panel = StrategyPanel::new(BTreeMap::new()).expect("empty panel");
        let error = compare_builtin_strategies(
            &["vol_target_global_kr".to_owned()],
            &empty_panel,
            &profile,
            &tax_classes,
            None,
            None,
            false,
            None,
        )
        .expect_err("missing benchmark must be typed");
        assert!(matches!(error, RegistryError::MissingBenchmark));

        let panel = synthetic_15_symbol_panel();
        let error = compare_builtin_strategies(
            &["vol_target_global_kr".to_owned()],
            &panel,
            &profile,
            &tax_classes,
            Some(date("2030-01-01")),
            None,
            false,
            None,
        )
        .expect_err("empty common range must be typed");
        assert!(matches!(error, RegistryError::EmptyCommonRange));
    }

    #[test]
    fn compare_uses_authoritative_metadata_override_and_rejects_universe_drift() {
        let panel = synthetic_15_symbol_panel();
        let tax_classes = builtin_tax_classes();
        let profile = AccountProfile::kr_individual_buf200();
        let strategy_id = "vol_target_global_kr".to_owned();
        let mut override_definition = builtin_strategy_definitions()
            .into_iter()
            .find(|definition| definition.strategy_id == strategy_id)
            .expect("vol target definition");
        override_definition.status = crate::registry::StrategyStatus::VtsEligible;
        let mut overrides = BTreeMap::new();
        overrides.insert(strategy_id.clone(), override_definition.clone());

        let report = compare_builtin_strategies(
            std::slice::from_ref(&strategy_id),
            &panel,
            &profile,
            &tax_classes,
            None,
            None,
            false,
            Some(&overrides),
        )
        .expect("override comparison succeeds");
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].status, "VTS_ELIGIBLE");

        override_definition.allowed_universe.pop();
        overrides.insert(strategy_id.clone(), override_definition);
        let error = compare_builtin_strategies(
            std::slice::from_ref(&strategy_id),
            &panel,
            &profile,
            &tax_classes,
            None,
            None,
            false,
            Some(&overrides),
        )
        .expect_err("universe drift must fail closed");
        assert!(matches!(
            error,
            RegistryError::UniverseMismatch { strategy_id: ref id } if id == &strategy_id
        ));
    }

    #[test]
    fn skip_reason_serializes_as_screaming_snake_case() {
        assert_eq!(
            serde_json::to_string(&SkipReason::UnknownStrategy).unwrap(),
            "\"UNKNOWN_STRATEGY\""
        );
        assert_eq!(
            serde_json::to_string(&SkipReason::NotRustBuiltin).unwrap(),
            "\"NOT_RUST_BUILTIN\""
        );
        assert_eq!(
            serde_json::to_string(&SkipReason::MissingCuratedBars).unwrap(),
            "\"MISSING_CURATED_BARS\""
        );
        assert_eq!(
            serde_json::to_string(&SkipReason::InvalidDefinition).unwrap(),
            "\"INVALID_DEFINITION\""
        );
    }
}
