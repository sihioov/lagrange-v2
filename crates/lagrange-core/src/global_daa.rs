//! Global DAA ETF pack A strategies (`PR-2A`).
//!
//! Pure Rust, deterministic target weight math over integer ppm weights.
//! All strategies rebalance monthly on the last business day, keep price-only
//! screening semantics, and emit a `sum(weights) + cash == 1_000_000` snapshot.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use crate::domain::{
    ContentHash, DailyBar, InstrumentId, TradingDate, WEIGHT_SCALE_PPM, WEIGHT_STEP_PPM, WeightPpm,
};
use crate::etf11::{Etf11TargetItem, Etf11TargetSnapshot, Reason, ReasonCode};
use crate::factors::{momentum_13612w, realized_vol_annualized, sma_12_momentum};
use crate::registry::{
    RebalanceCadence, RegistryError, ReturnBasis, StrategyDefinition, StrategyEngineKind,
    StrategyFamily, StrategyPanel, StrategyPlugin, StrategyStatus, StrategyTargetSnapshot,
};

pub const GLOBAL_DAA_STRATEGY_VERSION: &str = "1.0.0";
pub const GLOBAL_DAA_VOL_WINDOW: usize = 60;
pub const GLOBAL_DAA_TARGET_VOL: f64 = 0.10;
pub const GLOBAL_DAA_MAX_WEIGHT: f64 = 0.45;
pub const GLOBAL_DAA_RISK_FREE_SYMBOL: &str = "153130.KRX";

const G4_CANARY: [&str; 4] = ["143850.KRX", "195930.KRX", "195980.KRX", "305080.KRX"];
const C3_DEFENSIVE: [&str; 3] = ["114260.KRX", "153130.KRX", "261240.KRX"];
const BAA_OFFENSIVE: [&str; 5] = [
    "069500.KRX",
    "133690.KRX",
    "143850.KRX",
    "195930.KRX",
    "195980.KRX",
];
const BAA_DEFENSIVE: [&str; 6] = [
    "114260.KRX",
    "132030.KRX",
    "153130.KRX",
    "261240.KRX",
    "304660.KRX",
    "305080.KRX",
];
const VOL_TARGET_CORE: [&str; 3] = ["132030.KRX", "143850.KRX", "305080.KRX"];

const VAA_UNIVERSE: [&str; 7] = [
    "114260.KRX",
    "143850.KRX",
    "153130.KRX",
    "195930.KRX",
    "195980.KRX",
    "261240.KRX",
    "305080.KRX",
];
const BAA_UNIVERSE: [&str; 11] = [
    "069500.KRX",
    "114260.KRX",
    "132030.KRX",
    "133690.KRX",
    "143850.KRX",
    "153130.KRX",
    "195930.KRX",
    "195980.KRX",
    "261240.KRX",
    "304660.KRX",
    "305080.KRX",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GlobalDaaStrategyId {
    VaaG4Top2Kr,
    BaaG4Top3Kr,
    BaaG4Top2Kr,
    VolTargetGlobalKr,
    VaaG4SingleKr,
}

impl GlobalDaaStrategyId {
    pub const ALL: [Self; 5] = [
        Self::VaaG4Top2Kr,
        Self::BaaG4Top3Kr,
        Self::BaaG4Top2Kr,
        Self::VolTargetGlobalKr,
        Self::VaaG4SingleKr,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VaaG4Top2Kr => "vaa_g4_top2_kr",
            Self::BaaG4Top3Kr => "baa_g4_top3_kr",
            Self::BaaG4Top2Kr => "baa_g4_top2_kr",
            Self::VolTargetGlobalKr => "vol_target_global_kr",
            Self::VaaG4SingleKr => "vaa_g4_single_kr",
        }
    }

    pub const fn status(self) -> StrategyStatus {
        match self {
            Self::VaaG4SingleKr => StrategyStatus::Research,
            Self::VaaG4Top2Kr | Self::BaaG4Top3Kr | Self::BaaG4Top2Kr | Self::VolTargetGlobalKr => {
                StrategyStatus::Shadow
            }
        }
    }

    pub const fn max_active_positions(self) -> u16 {
        match self {
            Self::VaaG4Top2Kr => 2,
            Self::BaaG4Top3Kr => 3,
            Self::BaaG4Top2Kr => 2,
            Self::VolTargetGlobalKr => 3,
            Self::VaaG4SingleKr => 1,
        }
    }

    pub const fn max_single_weight_ppm(self) -> u32 {
        match self {
            Self::VaaG4Top2Kr => 495_000,
            Self::BaaG4Top3Kr => 333_300,
            Self::BaaG4Top2Kr => 495_000,
            Self::VolTargetGlobalKr => 450_000,
            Self::VaaG4SingleKr => 1_000_000,
        }
    }

    fn display_names(self) -> (&'static str, &'static str) {
        match self {
            Self::VaaG4Top2Kr => ("VAA G4 상위 2종목", "VAA G4 Top 2"),
            Self::BaaG4Top3Kr => ("BAA G4 상위 3종목", "BAA G4 Top 3"),
            Self::BaaG4Top2Kr => ("BAA G4 상위 2종목", "BAA G4 Top 2"),
            Self::VolTargetGlobalKr => ("글로벌 변동성 타겟", "Vol Target Global"),
            Self::VaaG4SingleKr => ("VAA G4 단일 종목 (연구)", "VAA G4 Single (Research)"),
        }
    }

    fn universe_symbols(self) -> &'static [&'static str] {
        match self {
            Self::VaaG4Top2Kr | Self::VaaG4SingleKr => &VAA_UNIVERSE,
            Self::BaaG4Top3Kr | Self::BaaG4Top2Kr => &BAA_UNIVERSE,
            Self::VolTargetGlobalKr => &VOL_TARGET_CORE,
        }
    }
}

impl fmt::Display for GlobalDaaStrategyId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for GlobalDaaStrategyId {
    type Err = RegistryError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "vaa_g4_top2_kr" => Ok(Self::VaaG4Top2Kr),
            "baa_g4_top3_kr" => Ok(Self::BaaG4Top3Kr),
            "baa_g4_top2_kr" => Ok(Self::BaaG4Top2Kr),
            "vol_target_global_kr" => Ok(Self::VolTargetGlobalKr),
            "vaa_g4_single_kr" => Ok(Self::VaaG4SingleKr),
            _ => Err(RegistryError::UnknownStrategy(value.to_owned())),
        }
    }
}

fn parse_symbols(symbols: &[&str]) -> Vec<InstrumentId> {
    let mut ids = symbols
        .iter()
        .map(|symbol| {
            InstrumentId::parse(symbol).expect("static global DAA instrument id must be valid")
        })
        .collect::<Vec<_>>();
    ids.sort_by_key(InstrumentId::canonical);
    ids
}

pub fn global_daa_strategy_definitions() -> Vec<StrategyDefinition> {
    GlobalDaaStrategyId::ALL
        .into_iter()
        .map(|strategy| {
            let (display_name_ko, display_name_en) = strategy.display_names();
            StrategyDefinition {
                strategy_id: strategy.as_str().to_owned(),
                engine_kind: StrategyEngineKind::RustBuiltin,
                strategy_family: StrategyFamily::GlobalDaaEtf,
                strategy_version: GLOBAL_DAA_STRATEGY_VERSION.to_owned(),
                display_name_ko: display_name_ko.to_owned(),
                display_name_en: display_name_en.to_owned(),
                status: strategy.status(),
                rebalance_cadence: RebalanceCadence::MonthlyLastBday,
                allowed_universe: parse_symbols(strategy.universe_symbols()),
                max_active_positions: strategy.max_active_positions(),
                max_single_weight_ppm: strategy.max_single_weight_ppm(),
                min_recommended_nav_krw: 1_000_000,
                return_basis: ReturnBasis::PriceReturnOnly,
            }
        })
        .collect()
}

pub struct GlobalDaaStrategyPlugin {
    strategy: GlobalDaaStrategyId,
    definition: StrategyDefinition,
}

impl GlobalDaaStrategyPlugin {
    pub fn new(strategy: GlobalDaaStrategyId) -> Self {
        let definition = global_daa_strategy_definitions()
            .into_iter()
            .find(|definition| definition.strategy_id == strategy.as_str())
            .expect("global DAA strategy definition must exist");
        Self {
            strategy,
            definition,
        }
    }
}

impl StrategyPlugin for GlobalDaaStrategyPlugin {
    fn definition(&self) -> &StrategyDefinition {
        &self.definition
    }

    fn compute_target(
        &self,
        panel: &StrategyPanel,
        as_of: TradingDate,
    ) -> Result<StrategyTargetSnapshot, RegistryError> {
        compute_global_daa_target(self.strategy, panel, as_of)
    }
}

struct SymbolContext<'a> {
    id: InstrumentId,
    bars: &'a [DailyBar],
    close_krw: i64,
}

struct StrategyOutcome {
    weights_ppm: Vec<u32>,
    ranks: Vec<Option<u32>>,
    score_text: Vec<Option<String>>,
    item_reasons: Vec<Vec<Reason>>,
    cash_ppm: u32,
    portfolio_reasons: Vec<Reason>,
}

impl StrategyOutcome {
    fn empty(count: usize) -> Self {
        Self {
            weights_ppm: vec![0; count],
            ranks: vec![None; count],
            score_text: vec![None; count],
            item_reasons: (0..count).map(|_| vec![not_selected_reason()]).collect(),
            cash_ppm: 0,
            portfolio_reasons: Vec::new(),
        }
    }
}

pub fn compute_global_daa_target(
    strategy: GlobalDaaStrategyId,
    panel: &StrategyPanel,
    as_of: TradingDate,
) -> Result<StrategyTargetSnapshot, RegistryError> {
    panel.validate()?;
    compute_global_daa_target_validated(strategy, panel, as_of)
}

pub(crate) fn compute_global_daa_target_validated(
    strategy: GlobalDaaStrategyId,
    panel: &StrategyPanel,
    as_of: TradingDate,
) -> Result<StrategyTargetSnapshot, RegistryError> {
    let universe = parse_symbols(strategy.universe_symbols());
    let contexts = build_contexts(panel, &universe, as_of)?;
    let outcome = match strategy {
        GlobalDaaStrategyId::VaaG4Top2Kr => build_vaa(&contexts, as_of, 2, 495_000)?,
        GlobalDaaStrategyId::VaaG4SingleKr => build_vaa(&contexts, as_of, 1, 1_000_000)?,
        GlobalDaaStrategyId::BaaG4Top3Kr => build_baa(&contexts, as_of, 3, 333_300)?,
        GlobalDaaStrategyId::BaaG4Top2Kr => build_baa(&contexts, as_of, 2, 495_000)?,
        GlobalDaaStrategyId::VolTargetGlobalKr => build_vol_target(&contexts, as_of)?,
    };
    finish_snapshot(strategy, as_of, &contexts, outcome)
}

fn build_contexts<'a>(
    panel: &'a StrategyPanel,
    universe: &[InstrumentId],
    as_of: TradingDate,
) -> Result<Vec<SymbolContext<'a>>, RegistryError> {
    let mut contexts = Vec::with_capacity(universe.len());
    for instrument in universe {
        let series = panel
            .bars
            .get(instrument)
            .ok_or(RegistryError::InvalidPanel(
                "missing required global DAA universe instrument",
            ))?;
        let end = series.partition_point(|bar| bar.trading_date <= as_of);
        let last_bar = end
            .checked_sub(1)
            .and_then(|index| series.get(index))
            .ok_or(RegistryError::InvalidPanel(
                "global DAA panel has no bar on or before the requested as-of date",
            ))?;
        let whole = last_bar.close.amount().with_scale(0)?;
        let close_krw = i64::try_from(whole.bits())
            .map_err(|_| RegistryError::InvalidPanel("close price is out of range"))?;
        contexts.push(SymbolContext {
            id: instrument.clone(),
            bars: &series[..end],
            close_krw,
        });
    }
    Ok(contexts)
}

fn context_index(contexts: &[SymbolContext<'_>], symbol: &str) -> Result<usize, RegistryError> {
    contexts
        .iter()
        .position(|context| context.id.canonical() == symbol)
        .ok_or(RegistryError::InvalidPanel(
            "missing global DAA universe instrument",
        ))
}

fn indices_for(
    contexts: &[SymbolContext<'_>],
    symbols: &[&str],
) -> Result<Vec<usize>, RegistryError> {
    symbols
        .iter()
        .map(|symbol| context_index(contexts, symbol))
        .collect()
}

fn apply_all_cash(
    outcome: &mut StrategyOutcome,
    portfolio_factor: &str,
    item_factors: &[Option<&str>],
) {
    outcome
        .weights_ppm
        .iter_mut()
        .for_each(|weight| *weight = 0);
    outcome.ranks.iter_mut().for_each(|rank| *rank = None);
    outcome
        .score_text
        .iter_mut()
        .for_each(|score| *score = None);
    outcome.cash_ppm = WEIGHT_SCALE_PPM;
    outcome.portfolio_reasons = vec![
        make_reason(ReasonCode::AllCashNoEligible, []),
        make_reason(
            ReasonCode::ExcludedMandatoryFactorNull,
            [("factor", portfolio_factor.to_owned())],
        ),
    ];
    for (index, reasons) in outcome.item_reasons.iter_mut().enumerate() {
        *reasons = match item_factors.get(index).copied().flatten() {
            Some(factor) => vec![make_reason(
                ReasonCode::ExcludedMandatoryFactorNull,
                [("factor", factor.to_owned())],
            )],
            None => vec![not_selected_reason()],
        };
    }
}

fn all_cash_outcome(
    count: usize,
    portfolio_factor: &str,
    item_factors: &[Option<&str>],
) -> StrategyOutcome {
    let mut outcome = StrategyOutcome::empty(count);
    apply_all_cash(&mut outcome, portfolio_factor, item_factors);
    outcome
}

fn build_vaa(
    contexts: &[SymbolContext<'_>],
    as_of: TradingDate,
    top_n: usize,
    slot_ppm: u32,
) -> Result<StrategyOutcome, RegistryError> {
    let count = contexts.len();
    let raw_scores = contexts
        .iter()
        .map(|context| momentum_13612w(context.bars, as_of))
        .collect::<Vec<_>>();
    let invalid = raw_scores
        .iter()
        .map(|score| !score.is_some_and(|value| value.is_finite()))
        .collect::<Vec<_>>();
    if invalid.iter().any(|missing| *missing) {
        let item_factors = invalid
            .iter()
            .map(|missing| missing.then_some("momentum_13612w"))
            .collect::<Vec<_>>();
        return Ok(all_cash_outcome(count, "momentum_13612w", &item_factors));
    }
    let scores = raw_scores
        .into_iter()
        .map(|score| score.expect("validated above"))
        .collect::<Vec<_>>();
    let g4 = indices_for(contexts, &G4_CANARY)?;
    let c3 = indices_for(contexts, &C3_DEFENSIVE)?;
    let offensive = g4.iter().all(|&index| scores[index] > 0.0);
    let mut ranked = if offensive { g4 } else { c3 };
    rank_by_score(&mut ranked, &scores, contexts);
    let top_n = top_n.min(ranked.len());
    let mut outcome = StrategyOutcome::empty(count);
    let top_n_text = top_n.to_string();
    for (position, &index) in ranked.iter().enumerate() {
        if position < top_n {
            outcome.weights_ppm[index] = slot_ppm;
            outcome.ranks[index] = Some(
                u32::try_from(position + 1)
                    .map_err(|_| RegistryError::InvalidValue("rank overflow".to_owned()))?,
            );
            outcome.score_text[index] = Some(float_string(scores[index])?);
            outcome.item_reasons[index] = vec![make_reason(
                ReasonCode::SelectedTopN,
                [
                    ("top_n", top_n_text.clone()),
                    ("rank", (position + 1).to_string()),
                ],
            )];
        } else {
            outcome.item_reasons[index] = vec![make_reason(
                ReasonCode::NotSelectedBeyondTopN,
                [
                    ("rank", (position + 1).to_string()),
                    ("top_n", top_n_text.clone()),
                ],
            )];
        }
    }
    let total = slot_ppm
        .checked_mul(
            u32::try_from(top_n)
                .map_err(|_| RegistryError::InvalidValue("slot count overflow".to_owned()))?,
        )
        .ok_or_else(|| RegistryError::InvalidValue("weight overflow".to_owned()))?;
    outcome.cash_ppm = WEIGHT_SCALE_PPM
        .checked_sub(total)
        .ok_or_else(|| RegistryError::InvalidValue("weight sum exceeds scale".to_owned()))?;
    if outcome.cash_ppm != 0 {
        outcome
            .portfolio_reasons
            .push(residue_reason(outcome.cash_ppm));
    }
    Ok(outcome)
}

fn build_baa(
    contexts: &[SymbolContext<'_>],
    as_of: TradingDate,
    top_n: usize,
    slot_ppm: u32,
) -> Result<StrategyOutcome, RegistryError> {
    let count = contexts.len();
    let canary = indices_for(contexts, G4_CANARY.as_slice())?;
    let raw_momentum = canary
        .iter()
        .map(|&index| {
            momentum_13612w(contexts[index].bars, as_of).filter(|value| value.is_finite())
        })
        .collect::<Vec<_>>();
    let raw_sma = contexts
        .iter()
        .map(|context| sma_12_momentum(context.bars, as_of).filter(|value| value.is_finite()))
        .collect::<Vec<_>>();
    let canary_missing = raw_momentum.iter().any(Option::is_none);
    let sma_missing = raw_sma.iter().any(Option::is_none);
    if canary_missing || sma_missing {
        let mut item_factors = vec![None; count];
        for (position, &index) in canary.iter().enumerate() {
            if raw_momentum[position].is_none() {
                item_factors[index] = Some("momentum_13612w");
            }
        }
        for (index, score) in raw_sma.iter().enumerate() {
            if score.is_none() && item_factors[index].is_none() {
                item_factors[index] = Some("sma_12_momentum");
            }
        }
        let portfolio_factor = if canary_missing {
            "momentum_13612w"
        } else {
            "sma_12_momentum"
        };
        return Ok(all_cash_outcome(count, portfolio_factor, &item_factors));
    }
    let momentum = raw_momentum
        .into_iter()
        .map(|value| value.expect("validated above"))
        .collect::<Vec<_>>();
    let sma_scores = raw_sma
        .into_iter()
        .map(|value| value.expect("validated above"))
        .collect::<Vec<_>>();
    let offensive = momentum.iter().all(|score| *score > 0.0);
    let mut ranked = if offensive {
        indices_for(contexts, &BAA_OFFENSIVE)?
    } else {
        indices_for(contexts, &BAA_DEFENSIVE)?
    };
    rank_by_score(&mut ranked, &sma_scores, contexts);
    let top_n = top_n.min(ranked.len());
    let top_n_text = top_n.to_string();
    let mut outcome = StrategyOutcome::empty(count);
    let base_total = slot_ppm
        .checked_mul(
            u32::try_from(top_n)
                .map_err(|_| RegistryError::InvalidValue("slot count overflow".to_owned()))?,
        )
        .ok_or_else(|| RegistryError::InvalidValue("weight overflow".to_owned()))?;
    let base_cash = WEIGHT_SCALE_PPM
        .checked_sub(base_total)
        .ok_or_else(|| RegistryError::InvalidValue("weight sum exceeds scale".to_owned()))?;
    outcome.cash_ppm = base_cash;
    let threshold_index = context_index(contexts, GLOBAL_DAA_RISK_FREE_SYMBOL)?;
    let sma_threshold = sma_scores[threshold_index];
    let threshold_text = float_string(sma_threshold)?;
    let mut folded_cash: u32 = 0;
    for (position, &index) in ranked.iter().enumerate() {
        if position >= top_n {
            outcome.item_reasons[index] = vec![make_reason(
                ReasonCode::NotSelectedBeyondTopN,
                [
                    ("rank", (position + 1).to_string()),
                    ("top_n", top_n_text.clone()),
                ],
            )];
            continue;
        }
        let rank = u32::try_from(position + 1)
            .map_err(|_| RegistryError::InvalidValue("rank overflow".to_owned()))?;
        outcome.ranks[index] = Some(rank);
        outcome.score_text[index] = Some(float_string(sma_scores[index])?);
        if !offensive && (sma_scores[index] <= sma_threshold || sma_scores[index] <= 0.0) {
            outcome.weights_ppm[index] = 0;
            folded_cash = folded_cash
                .checked_add(slot_ppm)
                .ok_or_else(|| RegistryError::InvalidValue("cash overflow".to_owned()))?;
            outcome.item_reasons[index] = vec![make_reason(
                ReasonCode::DefensiveCashSelected,
                [
                    ("instrument", contexts[index].id.canonical()),
                    ("return_", float_string(sma_scores[index])?),
                    ("threshold", threshold_text.clone()),
                ],
            )];
        } else {
            outcome.weights_ppm[index] = slot_ppm;
            outcome.item_reasons[index] = vec![make_reason(
                ReasonCode::SelectedTopN,
                [
                    ("top_n", top_n_text.clone()),
                    ("rank", (position + 1).to_string()),
                ],
            )];
        }
    }
    outcome.cash_ppm = outcome
        .cash_ppm
        .checked_add(folded_cash)
        .ok_or_else(|| RegistryError::InvalidValue("cash overflow".to_owned()))?;
    if base_cash != 0 && folded_cash == 0 {
        outcome
            .portfolio_reasons
            .push(residue_reason(outcome.cash_ppm));
    }
    Ok(outcome)
}

enum VolTargetFailure {
    AllCash(&'static str),
    Registry(RegistryError),
}

impl From<RegistryError> for VolTargetFailure {
    fn from(error: RegistryError) -> Self {
        Self::Registry(error)
    }
}

fn build_vol_target(
    contexts: &[SymbolContext<'_>],
    as_of: TradingDate,
) -> Result<StrategyOutcome, RegistryError> {
    let count = contexts.len();
    match compute_vol_target(contexts, as_of) {
        Ok(outcome) => Ok(outcome),
        Err(VolTargetFailure::AllCash(factor)) => {
            let item_factors = vec![Some(factor); count];
            Ok(all_cash_outcome(count, factor, &item_factors))
        }
        Err(VolTargetFailure::Registry(error)) => Err(error),
    }
}

fn compute_vol_target(
    contexts: &[SymbolContext<'_>],
    as_of: TradingDate,
) -> Result<StrategyOutcome, VolTargetFailure> {
    let count = contexts.len();
    let Some(common_dates) = common_dates_for_contexts(contexts) else {
        return Err(VolTargetFailure::AllCash("vol_60"));
    };
    let last_date = common_dates.last().copied();
    if last_date != Some(as_of) || common_dates.len() < GLOBAL_DAA_VOL_WINDOW + 1 {
        return Err(VolTargetFailure::AllCash("vol_60"));
    }
    let window_dates = &common_dates[common_dates.len() - GLOBAL_DAA_VOL_WINDOW - 1..];
    let mut closes_by_asset: Vec<Vec<f64>> = Vec::with_capacity(count);
    for context in contexts {
        let mut closes = Vec::with_capacity(window_dates.len());
        for &date in window_dates {
            let index = context
                .bars
                .binary_search_by(|bar| bar.trading_date.cmp(&date))
                .ok();
            let Some(bar) = index.and_then(|index| context.bars.get(index)) else {
                return Err(VolTargetFailure::AllCash("vol_60"));
            };
            let price = bar.adj_close.to_f64();
            if !price.is_finite() || price <= 0.0 {
                return Err(VolTargetFailure::AllCash("vol_60"));
            }
            closes.push(price);
        }
        closes_by_asset.push(closes);
    }
    let mut vols = Vec::with_capacity(count);
    for closes in &closes_by_asset {
        let Some(vol) = realized_vol_annualized(closes, GLOBAL_DAA_VOL_WINDOW)
            .filter(|value| value.is_finite() && *value > 0.0)
        else {
            return Err(VolTargetFailure::AllCash("vol_60"));
        };
        vols.push(vol);
    }
    let inverse = vols.iter().map(|vol| 1.0 / vol).collect::<Vec<_>>();
    let total_inverse = inverse.iter().sum::<f64>();
    if !total_inverse.is_finite() || total_inverse <= 0.0 {
        return Err(VolTargetFailure::AllCash("vol_60"));
    }
    let raw_weights = inverse
        .iter()
        .map(|value| *value / total_inverse)
        .collect::<Vec<_>>();
    let mut portfolio_returns = Vec::with_capacity(GLOBAL_DAA_VOL_WINDOW);
    for step in 1..=GLOBAL_DAA_VOL_WINDOW {
        let mut portfolio_return = 0.0;
        for (asset, closes) in closes_by_asset.iter().enumerate() {
            let log_return = (closes[step] / closes[step - 1]).ln();
            if !log_return.is_finite() {
                return Err(VolTargetFailure::AllCash("port_vol"));
            }
            portfolio_return += raw_weights[asset] * log_return;
        }
        if !portfolio_return.is_finite() {
            return Err(VolTargetFailure::AllCash("port_vol"));
        }
        portfolio_returns.push(portfolio_return);
    }
    let mean = portfolio_returns.iter().sum::<f64>() / GLOBAL_DAA_VOL_WINDOW as f64;
    let variance = portfolio_returns
        .iter()
        .map(|value| {
            let delta = value - mean;
            delta * delta
        })
        .sum::<f64>()
        / (GLOBAL_DAA_VOL_WINDOW - 1) as f64;
    let port_vol = variance.max(0.0).sqrt() * 252.0_f64.sqrt();
    if !port_vol.is_finite() || port_vol <= 0.0 {
        return Err(VolTargetFailure::AllCash("port_vol"));
    }
    let scale = (GLOBAL_DAA_TARGET_VOL / port_vol).min(1.0);
    let mut uncapped_weights = Vec::with_capacity(count);
    for raw_weight in &raw_weights {
        let uncapped = raw_weight * scale;
        if !uncapped.is_finite() || uncapped < 0.0 {
            return Err(VolTargetFailure::AllCash("port_vol"));
        }
        uncapped_weights.push(uncapped);
    }
    let mut weights_ppm = Vec::with_capacity(count);
    let mut capped_flags = Vec::with_capacity(count);
    for uncapped in uncapped_weights {
        let capped = uncapped > GLOBAL_DAA_MAX_WEIGHT;
        let clamped = uncapped.min(GLOBAL_DAA_MAX_WEIGHT);
        let units = round_f64_half_even_to_units4(clamped)?;
        if units < 0 {
            return Err(RegistryError::InvalidValue("negative weight".to_owned()).into());
        }
        let weight = units
            .checked_mul(i64::from(WEIGHT_STEP_PPM))
            .ok_or_else(|| RegistryError::InvalidValue("weight overflow".to_owned()))?;
        weights_ppm.push(
            u32::try_from(weight)
                .map_err(|_| RegistryError::InvalidValue("weight overflow".to_owned()))?,
        );
        capped_flags.push(capped);
    }
    let mut total = weights_ppm
        .iter()
        .map(|weight| i64::from(*weight))
        .sum::<i64>();
    let mut excess = total - i64::from(WEIGHT_SCALE_PPM);
    while excess > 0 {
        let mut changed = false;
        for weight in weights_ppm.iter_mut().rev() {
            if excess <= 0 {
                break;
            }
            let step = i64::from(WEIGHT_STEP_PPM);
            if i64::from(*weight) >= step {
                *weight -= WEIGHT_STEP_PPM;
                excess -= step;
                changed = true;
            }
        }
        if !changed {
            return Err(RegistryError::InvalidValue("weight sum exceeds scale".to_owned()).into());
        }
    }
    total = weights_ppm
        .iter()
        .map(|weight| i64::from(*weight))
        .sum::<i64>();
    let cash_ppm = i64::from(WEIGHT_SCALE_PPM)
        .checked_sub(total)
        .ok_or_else(|| RegistryError::InvalidValue("weight sum exceeds scale".to_owned()))?;
    if cash_ppm < 0 {
        return Err(RegistryError::InvalidValue("weight sum exceeds scale".to_owned()).into());
    }
    let mut outcome = StrategyOutcome::empty(count);
    outcome.cash_ppm = u32::try_from(cash_ppm)
        .map_err(|_| RegistryError::InvalidValue("cash overflow".to_owned()))?;
    let max_weight_text = float_string(GLOBAL_DAA_MAX_WEIGHT)?;
    for (index, context) in contexts.iter().enumerate() {
        outcome.weights_ppm[index] = weights_ppm[index];
        outcome.ranks[index] = Some(
            u32::try_from(index + 1)
                .map_err(|_| RegistryError::InvalidValue("rank overflow".to_owned()))?,
        );
        outcome.score_text[index] = Some(float_string(raw_weights[index])?);
        let units = weights_ppm[index] / WEIGHT_STEP_PPM;
        let mut reasons = vec![make_reason(
            ReasonCode::InverseVolWeighted,
            [
                ("instrument", context.id.canonical()),
                ("vol", round_string(vols[index], 6)?),
                ("weight", round4_string(i64::from(units))),
            ],
        )];
        if capped_flags[index] {
            reasons.push(make_reason(
                ReasonCode::WeightCappedAtMax,
                [("max_weight", max_weight_text.clone())],
            ));
        }
        outcome.item_reasons[index] = reasons;
    }
    if outcome.cash_ppm != 0 {
        outcome
            .portfolio_reasons
            .push(residue_reason(outcome.cash_ppm));
    }
    Ok(outcome)
}

fn common_dates_for_contexts(contexts: &[SymbolContext<'_>]) -> Option<Vec<TradingDate>> {
    let first = contexts.first()?;
    let mut dates = first
        .bars
        .iter()
        .map(|bar| bar.trading_date)
        .collect::<Vec<_>>();
    for context in &contexts[1..] {
        let other = context
            .bars
            .iter()
            .map(|bar| bar.trading_date)
            .collect::<Vec<_>>();
        let mut filtered = Vec::new();
        let mut left = 0usize;
        let mut right = 0usize;
        while left < dates.len() && right < other.len() {
            match dates[left].cmp(&other[right]) {
                Ordering::Less => left += 1,
                Ordering::Greater => right += 1,
                Ordering::Equal => {
                    filtered.push(dates[left]);
                    left += 1;
                    right += 1;
                }
            }
        }
        dates = filtered;
        if dates.is_empty() {
            return Some(dates);
        }
    }
    Some(dates)
}

fn rank_by_score(indices: &mut [usize], scores: &[f64], contexts: &[SymbolContext<'_>]) {
    indices.sort_by(|&left, &right| {
        match scores[right]
            .partial_cmp(&scores[left])
            .unwrap_or(Ordering::Equal)
        {
            Ordering::Equal => contexts[left]
                .id
                .canonical()
                .cmp(&contexts[right].id.canonical()),
            ordering => ordering,
        }
    });
}

fn finish_snapshot(
    strategy: GlobalDaaStrategyId,
    as_of: TradingDate,
    contexts: &[SymbolContext<'_>],
    outcome: StrategyOutcome,
) -> Result<StrategyTargetSnapshot, RegistryError> {
    if contexts.len() != outcome.weights_ppm.len()
        || outcome.ranks.len() != contexts.len()
        || outcome.score_text.len() != contexts.len()
        || outcome.item_reasons.len() != contexts.len()
    {
        return Err(RegistryError::InvalidValue(
            "global DAA outcome shape mismatch".to_owned(),
        ));
    }
    let mut total = u64::from(outcome.cash_ppm);
    for weight in &outcome.weights_ppm {
        total = total
            .checked_add(u64::from(*weight))
            .ok_or_else(|| RegistryError::InvalidValue("weight overflow".to_owned()))?;
    }
    if total != u64::from(WEIGHT_SCALE_PPM) {
        return Err(RegistryError::InvalidValue(
            "weights and cash must sum to 1000000".to_owned(),
        ));
    }
    let mut items = Vec::with_capacity(contexts.len());
    for (index, context) in contexts.iter().enumerate() {
        items.push(Etf11TargetItem {
            instrument_id: context.id.clone(),
            rank: outcome.ranks[index],
            score_text: outcome.score_text[index].clone(),
            target_weight_ppm: WeightPpm::new(outcome.weights_ppm[index])?,
            close_krw: context.close_krw,
            reasons: outcome.item_reasons[index].clone(),
        });
    }
    let mut snapshot = Etf11TargetSnapshot {
        strategy_id: strategy.as_str().to_owned(),
        strategy_version: GLOBAL_DAA_STRATEGY_VERSION.to_owned(),
        as_of,
        items,
        cash_weight_ppm: WeightPpm::new(outcome.cash_ppm)?,
        portfolio_reasons: outcome.portfolio_reasons,
        target_snapshot_sha256: ContentHash::from_bytes(b"global-daa-target-placeholder"),
    };
    snapshot.target_snapshot_sha256 = snapshot.recompute_hash()?;
    Ok(snapshot)
}

fn residue_reason(cash_ppm: u32) -> Reason {
    make_reason(
        ReasonCode::WeightRoundingResidueToCash,
        [(
            "residue",
            round4_string(i64::from(cash_ppm / WEIGHT_STEP_PPM)),
        )],
    )
}

fn not_selected_reason() -> Reason {
    make_reason(ReasonCode::NotSelectedByStrategy, [])
}

fn make_reason(
    code: ReasonCode,
    params: impl IntoIterator<Item = (&'static str, String)>,
) -> Reason {
    let params = params
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect::<BTreeMap<_, _>>();
    let param = |key: &str| params.get(key).map(String::as_str).unwrap_or("?");
    let (text_ko, text_en) = match code {
        ReasonCode::SelectedTopN => (
            format!(
                "상위 {}개 이내 선정 (순위 {})",
                param("top_n"),
                param("rank")
            ),
            format!("Ranked {} within top {}", param("rank"), param("top_n")),
        ),
        ReasonCode::NotSelectedBeyondTopN => (
            format!("순위 {} — 상위 {} 밖", param("rank"), param("top_n")),
            format!("Rank {} is beyond top {}", param("rank"), param("top_n")),
        ),
        ReasonCode::ExcludedMandatoryFactorNull => (
            format!("필수 팩터 {} 결측(NULL)으로 제외", param("factor")),
            format!("Excluded: mandatory factor {} is NULL", param("factor")),
        ),
        ReasonCode::AllCashNoEligible => (
            "선정 가능한 종목이 없어 전액 현금 유지".to_owned(),
            "No eligible instrument; portfolio held in cash".to_owned(),
        ),
        ReasonCode::WeightCappedAtMax => (
            format!("최대 비중 {} 상한 적용", param("max_weight")),
            format!("Weight capped at max {}", param("max_weight")),
        ),
        ReasonCode::WeightRoundingResidueToCash => (
            format!("반올림 잔여 {}을 현금으로 배분", param("residue")),
            format!("Rounding residue {} allocated to cash", param("residue")),
        ),
        ReasonCode::CashFloorApplied => (
            format!("현금 최소 비중 {} 보장", param("cash_floor")),
            format!("Cash floor {} maintained", param("cash_floor")),
        ),
        ReasonCode::BenchmarkHeld => (
            format!(
                "벤치마크 {} 비중 {} 보유",
                param("benchmark"),
                param("target_weight")
            ),
            format!(
                "Holding benchmark {} at weight {}",
                param("benchmark"),
                param("target_weight")
            ),
        ),
        ReasonCode::TrendPositive => (
            format!(
                "빠른 이평 {} > 느린 이평 {} — 상승 추세",
                param("fast"),
                param("slow")
            ),
            format!(
                "Fast MA {} above slow MA {} — uptrend",
                param("fast"),
                param("slow")
            ),
        ),
        ReasonCode::TrendNegativeCash => (
            format!(
                "빠른 이평 {} <= 느린 이평 {} — 현금 유지",
                param("fast"),
                param("slow")
            ),
            format!(
                "Fast MA {} at or below slow MA {} — hold cash",
                param("fast"),
                param("slow")
            ),
        ),
        ReasonCode::AbsoluteMomentumPassed => (
            format!(
                "12개월 수익률 {}이 절대 모멘텀 기준 {} 초과",
                param("return_"),
                param("threshold")
            ),
            format!(
                "12-month return {} above absolute threshold {}",
                param("return_"),
                param("threshold")
            ),
        ),
        ReasonCode::DefensiveCashSelected => (
            format!(
                "기준 {} 이하 수익률 {} — 방어적 현금",
                param("threshold"),
                param("return_")
            ),
            format!(
                "Return {} at or below threshold {} — defensive cash",
                param("return_"),
                param("threshold")
            ),
        ),
        ReasonCode::InverseVolWeighted => (
            format!("변동성 {} 역가중 비중 {}", param("vol"), param("weight")),
            format!(
                "Inverse-volatility weight {} (vol {})",
                param("weight"),
                param("vol")
            ),
        ),
        ReasonCode::NotSelectedByStrategy => (
            "전략이 이 고정 유니버스 종목을 선택하지 않았습니다.".to_owned(),
            "The strategy did not select this canonical universe member.".to_owned(),
        ),
    };
    Reason {
        code,
        params,
        text_ko,
        text_en,
    }
}

fn pow10(power: u32) -> Result<i128, RegistryError> {
    let mut result = 1_i128;
    for _ in 0..power {
        result = result
            .checked_mul(10)
            .ok_or_else(|| RegistryError::InvalidValue("decimal overflow".to_owned()))?;
    }
    Ok(result)
}

fn decimal_components(text: &str) -> Result<(bool, i128, i32), RegistryError> {
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(index) => {
            let exponent = text[index + 1..]
                .parse::<i32>()
                .map_err(|_| RegistryError::InvalidValue("invalid decimal exponent".to_owned()))?;
            (&text[..index], exponent)
        }
        None => (text, 0),
    };
    let negative = mantissa.starts_with('-');
    let unsigned = mantissa.strip_prefix(['+', '-']).unwrap_or(mantissa);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if (whole.is_empty() && fraction.is_empty())
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(RegistryError::InvalidValue(
            "invalid decimal representation".to_owned(),
        ));
    }
    let significand = format!("{whole}{fraction}")
        .parse::<i128>()
        .map_err(|_| RegistryError::InvalidValue("decimal overflow".to_owned()))?;
    let power = exponent
        .checked_sub(
            i32::try_from(fraction.len())
                .map_err(|_| RegistryError::InvalidValue("decimal overflow".to_owned()))?,
        )
        .ok_or_else(|| RegistryError::InvalidValue("decimal overflow".to_owned()))?;
    Ok((negative, significand, power))
}

fn round_f64_half_even_to_units4(value: f64) -> Result<i64, RegistryError> {
    if !value.is_finite() {
        return Err(RegistryError::InvalidValue(
            "non-finite factor value".to_owned(),
        ));
    }
    let text = format!("{value:?}");
    let (negative, significand, power) = decimal_components(&text)?;
    let power = power
        .checked_add(4)
        .ok_or_else(|| RegistryError::InvalidValue("decimal overflow".to_owned()))?;
    let units = if power >= 0 {
        significand
            .checked_mul(pow10(power as u32)?)
            .ok_or_else(|| RegistryError::InvalidValue("decimal overflow".to_owned()))?
    } else {
        let divisor = pow10((-power) as u32)?;
        let quotient = significand / divisor;
        let remainder = significand % divisor;
        let doubled = remainder
            .checked_mul(2)
            .ok_or_else(|| RegistryError::InvalidValue("decimal overflow".to_owned()))?;
        let round_up = match doubled.cmp(&divisor) {
            Ordering::Greater => true,
            Ordering::Equal => quotient % 2 != 0,
            Ordering::Less => false,
        };
        quotient
            .checked_add(i128::from(round_up))
            .ok_or_else(|| RegistryError::InvalidValue("decimal overflow".to_owned()))?
    };
    let units = if negative { -units } else { units };
    i64::try_from(units).map_err(|_| RegistryError::InvalidValue("decimal overflow".to_owned()))
}

fn float_string(value: f64) -> Result<String, RegistryError> {
    if !value.is_finite() {
        return Err(RegistryError::InvalidValue(
            "non-finite factor value".to_owned(),
        ));
    }
    let mut text = format!("{value:?}");
    if let Some(index) = text.find(['e', 'E']) {
        let mantissa = &text[..index];
        let exponent = text[index + 1..]
            .parse::<i32>()
            .map_err(|_| RegistryError::InvalidValue("invalid decimal exponent".to_owned()))?;
        let sign = if exponent < 0 { '-' } else { '+' };
        return Ok(format!("{mantissa}e{sign}{:02}", exponent.unsigned_abs()));
    }
    if !text.contains('.') {
        text.push_str(".0");
    }
    Ok(text)
}

fn round_string(value: f64, decimal_places: usize) -> Result<String, RegistryError> {
    if !value.is_finite() {
        return Err(RegistryError::InvalidValue(
            "non-finite factor value".to_owned(),
        ));
    }
    let rounded = format!("{value:.decimal_places$}")
        .parse::<f64>()
        .map_err(|_| RegistryError::InvalidValue("decimal overflow".to_owned()))?;
    float_string(rounded)
}

fn round4_string(units: i64) -> String {
    let negative = units < 0;
    let absolute = units.unsigned_abs();
    let whole = absolute / 10_000;
    let fraction = absolute % 10_000;
    let mut text = format!("{whole}.{fraction:04}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.push('0');
    }
    if negative && units != 0 {
        text.insert(0, '-');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Price;
    use crate::registry::{StrategyRegistry, builtin_strategy_definitions};
    use chrono::{Datelike, Duration, NaiveDate};

    fn price_from_f64(value: f64) -> Price {
        Price::from_scale4_bits((value * 10_000.0).round() as i128).expect("positive test price")
    }

    fn instrument(symbol: &str) -> InstrumentId {
        InstrumentId::parse(symbol).expect("instrument")
    }

    fn date(value: &str) -> TradingDate {
        TradingDate::parse(value).expect("date")
    }

    fn daily_dates(start: TradingDate, end: TradingDate) -> Vec<TradingDate> {
        let mut dates = Vec::new();
        let mut current = start.as_naive();
        let end = end.as_naive();
        while current <= end {
            dates.push(TradingDate::from_naive(current));
            current += Duration::days(1);
        }
        dates
    }

    fn monthly_bar(
        instrument_id: &InstrumentId,
        trading_date: TradingDate,
        price: f64,
    ) -> DailyBar {
        let price = price_from_f64(price);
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

    fn month_index(date: NaiveDate) -> i32 {
        date.year() * 12 + date.month() as i32
    }

    fn growth_panel(
        symbols_and_growth: &[(&str, f64)],
        start: TradingDate,
        end: TradingDate,
    ) -> StrategyPanel {
        let dates = daily_dates(start, end);
        let base_month = month_index(start.as_naive());
        let mut bars = BTreeMap::new();
        for (symbol, growth) in symbols_and_growth {
            let instrument_id = instrument(symbol);
            let series = dates
                .iter()
                .map(|&trading_date| {
                    let months = month_index(trading_date.as_naive()) - base_month;
                    let price = 100.0 * (1.0 + *growth).powi(months);
                    monthly_bar(&instrument_id, trading_date, price)
                })
                .collect();
            bars.insert(instrument_id, series);
        }
        StrategyPanel::new(bars).expect("valid panel")
    }

    fn full_vaa_growth(offensive: bool) -> Vec<(&'static str, f64)> {
        vec![
            ("143850.KRX", if offensive { 0.02 } else { 0.0 }),
            ("195930.KRX", 0.01),
            ("195980.KRX", 0.015),
            ("305080.KRX", 0.005),
            ("114260.KRX", 0.03),
            ("153130.KRX", 0.001),
            ("261240.KRX", 0.025),
        ]
    }

    fn full_baa_growth(offensive: bool) -> Vec<(&'static str, f64)> {
        vec![
            ("069500.KRX", 0.05),
            ("114260.KRX", 0.03),
            ("132030.KRX", -0.01),
            ("133690.KRX", 0.04),
            ("143850.KRX", if offensive { 0.02 } else { 0.0 }),
            ("153130.KRX", 0.02),
            ("195930.KRX", 0.01),
            ("195980.KRX", 0.015),
            ("261240.KRX", 0.0),
            ("304660.KRX", -0.02),
            ("305080.KRX", 0.005),
        ]
    }

    fn item<'a>(snapshot: &'a Etf11TargetSnapshot, symbol: &str) -> &'a Etf11TargetItem {
        snapshot
            .items
            .iter()
            .find(|item| item.instrument_id.canonical() == symbol)
            .expect("canonical item")
    }

    fn sum_weights_and_cash(snapshot: &Etf11TargetSnapshot) -> u32 {
        snapshot
            .items
            .iter()
            .map(|item| item.target_weight_ppm.get())
            .sum::<u32>()
            + snapshot.cash_weight_ppm.get()
    }

    #[test]
    fn vaa_switches_to_defensive_sleeve_and_keeps_one_percent_cash_buffer() {
        let as_of = date("2024-01-15");
        let start = date("2022-01-01");
        let end = date("2024-01-31");
        let offensive_panel = growth_panel(&full_vaa_growth(true), start, end);
        let offensive =
            compute_global_daa_target(GlobalDaaStrategyId::VaaG4Top2Kr, &offensive_panel, as_of)
                .unwrap();
        assert_eq!(offensive.strategy_id, "vaa_g4_top2_kr");
        assert_eq!(offensive.strategy_version, "1.0.0");
        assert_eq!(sum_weights_and_cash(&offensive), 1_000_000);
        assert_eq!(offensive.cash_weight_ppm.get(), 10_000);
        assert_eq!(
            item(&offensive, "143850.KRX").target_weight_ppm.get(),
            495_000
        );
        assert_eq!(
            item(&offensive, "195980.KRX").target_weight_ppm.get(),
            495_000
        );
        assert_eq!(item(&offensive, "114260.KRX").target_weight_ppm.get(), 0);
        assert_eq!(
            item(&offensive, "143850.KRX").reasons[0].code,
            ReasonCode::SelectedTopN
        );

        let defensive_panel = growth_panel(&full_vaa_growth(false), start, end);
        let defensive =
            compute_global_daa_target(GlobalDaaStrategyId::VaaG4Top2Kr, &defensive_panel, as_of)
                .unwrap();
        assert_eq!(sum_weights_and_cash(&defensive), 1_000_000);
        assert_eq!(defensive.cash_weight_ppm.get(), 10_000);
        assert_eq!(
            item(&defensive, "114260.KRX").target_weight_ppm.get(),
            495_000
        );
        assert_eq!(
            item(&defensive, "261240.KRX").target_weight_ppm.get(),
            495_000
        );
        assert_eq!(item(&defensive, "143850.KRX").target_weight_ppm.get(), 0);

        let single =
            compute_global_daa_target(GlobalDaaStrategyId::VaaG4SingleKr, &defensive_panel, as_of)
                .unwrap();
        assert_eq!(single.cash_weight_ppm.get(), 0);
        assert_eq!(
            item(&single, "114260.KRX").target_weight_ppm.get(),
            1_000_000
        );
        assert_eq!(
            single
                .items
                .iter()
                .filter(|item| item.target_weight_ppm.get() > 0)
                .count(),
            1
        );
    }

    #[test]
    fn vaa_ties_break_by_canonical_instrument_id() {
        let as_of = date("2024-01-15");
        let panel = growth_panel(
            &[
                ("143850.KRX", 0.02),
                ("195930.KRX", 0.02),
                ("195980.KRX", 0.02),
                ("305080.KRX", 0.02),
                ("114260.KRX", 0.01),
                ("153130.KRX", 0.01),
                ("261240.KRX", 0.01),
            ],
            date("2022-01-01"),
            date("2024-01-31"),
        );
        let snapshot =
            compute_global_daa_target(GlobalDaaStrategyId::VaaG4Top2Kr, &panel, as_of).unwrap();
        assert_eq!(
            item(&snapshot, "143850.KRX").target_weight_ppm.get(),
            495_000
        );
        assert_eq!(
            item(&snapshot, "195930.KRX").target_weight_ppm.get(),
            495_000
        );
        assert_eq!(item(&snapshot, "195980.KRX").target_weight_ppm.get(), 0);
        assert_eq!(item(&snapshot, "305080.KRX").target_weight_ppm.get(), 0);
    }

    #[test]
    fn baa_offensive_selects_top_sma_and_respects_slot_caps() {
        let as_of = date("2024-01-15");
        let panel = growth_panel(
            &full_baa_growth(true),
            date("2022-01-01"),
            date("2024-01-31"),
        );
        let top3 =
            compute_global_daa_target(GlobalDaaStrategyId::BaaG4Top3Kr, &panel, as_of).unwrap();
        assert_eq!(sum_weights_and_cash(&top3), 1_000_000);
        assert_eq!(top3.cash_weight_ppm.get(), 100);
        assert_eq!(item(&top3, "069500.KRX").target_weight_ppm.get(), 333_300);
        assert_eq!(item(&top3, "133690.KRX").target_weight_ppm.get(), 333_300);
        assert_eq!(item(&top3, "143850.KRX").target_weight_ppm.get(), 333_300);
        for entry in &top3.items {
            assert!(entry.target_weight_ppm.get() <= 333_300);
        }
        let top2 =
            compute_global_daa_target(GlobalDaaStrategyId::BaaG4Top2Kr, &panel, as_of).unwrap();
        assert_eq!(sum_weights_and_cash(&top2), 1_000_000);
        assert_eq!(top2.cash_weight_ppm.get(), 10_000);
        assert_eq!(item(&top2, "069500.KRX").target_weight_ppm.get(), 495_000);
        assert_eq!(item(&top2, "133690.KRX").target_weight_ppm.get(), 495_000);
        for entry in &top2.items {
            assert!(entry.target_weight_ppm.get() <= 495_000);
        }
    }

    #[test]
    fn baa_defensive_folds_weak_or_zero_sma_slots_into_cash() {
        let as_of = date("2024-01-15");
        let panel = growth_panel(
            &full_baa_growth(false),
            date("2022-01-01"),
            date("2024-01-31"),
        );
        let top3 =
            compute_global_daa_target(GlobalDaaStrategyId::BaaG4Top3Kr, &panel, as_of).unwrap();
        assert_eq!(sum_weights_and_cash(&top3), 1_000_000);
        assert_eq!(item(&top3, "114260.KRX").target_weight_ppm.get(), 333_300);
        assert_eq!(item(&top3, "153130.KRX").target_weight_ppm.get(), 0);
        assert_eq!(item(&top3, "305080.KRX").target_weight_ppm.get(), 0);
        assert_eq!(
            item(&top3, "153130.KRX").reasons[0].code,
            ReasonCode::DefensiveCashSelected
        );
        assert_eq!(
            item(&top3, "305080.KRX").reasons[0].code,
            ReasonCode::DefensiveCashSelected
        );
        assert_eq!(top3.cash_weight_ppm.get(), 666_700);
        for entry in &top3.items {
            assert!(entry.target_weight_ppm.get() <= 333_300);
        }

        let top2 =
            compute_global_daa_target(GlobalDaaStrategyId::BaaG4Top2Kr, &panel, as_of).unwrap();
        assert_eq!(sum_weights_and_cash(&top2), 1_000_000);
        assert_eq!(item(&top2, "114260.KRX").target_weight_ppm.get(), 495_000);
        assert_eq!(item(&top2, "153130.KRX").target_weight_ppm.get(), 0);
        assert_eq!(top2.cash_weight_ppm.get(), 505_000);
        for entry in &top2.items {
            assert!(entry.target_weight_ppm.get() <= 495_000);
        }
    }

    fn vol_panel(
        asset_returns: [&dyn Fn(usize) -> f64; 3],
        sessions: usize,
    ) -> (StrategyPanel, TradingDate) {
        let start = date("2022-01-01");
        let dates = daily_dates(start, start.checked_add_days(sessions as i64 - 1).unwrap());
        let as_of = *dates.last().unwrap();
        let symbols = ["132030.KRX", "143850.KRX", "305080.KRX"];
        let mut bars = BTreeMap::new();
        for (asset, symbol) in symbols.iter().enumerate() {
            let instrument_id = instrument(symbol);
            let mut level = 100.0_f64;
            let mut series = Vec::with_capacity(dates.len());
            for (index, &trading_date) in dates.iter().enumerate() {
                if index > 0 {
                    level *= 1.0 + asset_returns[asset](index);
                }
                series.push(monthly_bar(&instrument_id, trading_date, level));
            }
            bars.insert(instrument_id, series);
        }
        (StrategyPanel::new(bars).expect("valid vol panel"), as_of)
    }

    #[test]
    fn vol_target_uses_correlation_aware_portfolio_vol_and_never_levers_above_one() {
        let (panel, as_of) = vol_panel(
            [
                &|index| if index % 2 == 0 { 0.0005 } else { -0.0004 },
                &|index| if index % 2 == 0 { 0.0005 } else { -0.0004 },
                &|index| if index % 2 == 0 { 0.0005 } else { -0.0004 },
            ],
            80,
        );
        let snapshot =
            compute_global_daa_target(GlobalDaaStrategyId::VolTargetGlobalKr, &panel, as_of)
                .unwrap();
        assert_eq!(sum_weights_and_cash(&snapshot), 1_000_000);
        // Low vol portfolio would scale to 10% target if leverage were allowed,
        // but scale is capped at 1.0 so each asset stays near one third.
        for symbol in ["132030.KRX", "143850.KRX", "305080.KRX"] {
            assert_eq!(item(&snapshot, symbol).target_weight_ppm.get(), 333_300);
        }
        assert_eq!(snapshot.cash_weight_ppm.get(), 100);
    }

    #[test]
    fn vol_target_scales_down_high_vol_and_enforces_45_percent_cap() {
        let (panel, as_of) = vol_panel(
            [
                &|index| if index % 2 == 0 { 0.0004 } else { -0.0004 },
                &|index| if index % 2 == 0 { 0.02 } else { -0.02 },
                &|index| if index % 2 == 0 { -0.02 } else { 0.02 },
            ],
            80,
        );
        let snapshot =
            compute_global_daa_target(GlobalDaaStrategyId::VolTargetGlobalKr, &panel, as_of)
                .unwrap();
        assert_eq!(sum_weights_and_cash(&snapshot), 1_000_000);
        let first = item(&snapshot, "132030.KRX");
        assert_eq!(first.target_weight_ppm.get(), 450_000);
        assert!(
            first
                .reasons
                .iter()
                .any(|reason| reason.code == ReasonCode::WeightCappedAtMax)
        );
        // The two high-vol, anti-correlated assets share the remaining weight
        // and total invested weight stays below 100% (scale <= 1).
        let invested = snapshot
            .items
            .iter()
            .map(|item| item.target_weight_ppm.get())
            .sum::<u32>();
        assert!(invested <= 1_000_000);
        assert_eq!(snapshot.cash_weight_ppm.get(), 1_000_000 - invested);
        assert_eq!(
            item(&snapshot, "143850.KRX").target_weight_ppm.get(),
            item(&snapshot, "305080.KRX").target_weight_ppm.get()
        );
        assert!(item(&snapshot, "143850.KRX").target_weight_ppm.get() > 0);
    }

    #[test]
    fn vol_target_half_even_rounding_matches_bankers_rounding() {
        assert_eq!(round_f64_half_even_to_units4(0.12345).unwrap(), 1_234);
        assert_eq!(round_f64_half_even_to_units4(0.12355).unwrap(), 1_236);
        assert_eq!(round_f64_half_even_to_units4(0.33335).unwrap(), 3_334);
        assert_eq!(round_f64_half_even_to_units4(0.33345).unwrap(), 3_334);
    }

    #[test]
    fn missing_warmup_factor_emits_all_cash_snapshot_for_every_strategy() {
        let short_panel = growth_panel(
            &full_vaa_growth(true),
            date("2023-12-01"),
            date("2024-01-15"),
        );
        let as_of = date("2024-01-15");
        let vaa = compute_global_daa_target(GlobalDaaStrategyId::VaaG4Top2Kr, &short_panel, as_of)
            .unwrap();
        assert_eq!(vaa.cash_weight_ppm.get(), 1_000_000);
        assert!(
            vaa.items
                .iter()
                .all(|item| item.target_weight_ppm.get() == 0)
        );
        assert_eq!(vaa.portfolio_reasons[0].code, ReasonCode::AllCashNoEligible);
        assert_eq!(
            vaa.portfolio_reasons[1].code,
            ReasonCode::ExcludedMandatoryFactorNull
        );

        let short_vol_panel = vol_panel([&|_| 0.001, &|_| 0.001, &|_| 0.001], 30).0;
        let vol_as_of = date("2022-01-30");
        let vol = compute_global_daa_target(
            GlobalDaaStrategyId::VolTargetGlobalKr,
            &short_vol_panel,
            vol_as_of,
        )
        .unwrap();
        assert_eq!(vol.cash_weight_ppm.get(), 1_000_000);
        assert!(
            vol.portfolio_reasons
                .iter()
                .any(|reason| reason.code == ReasonCode::ExcludedMandatoryFactorNull)
        );

        let baa_short = growth_panel(
            &full_baa_growth(true),
            date("2023-12-01"),
            date("2024-01-15"),
        );
        let baa =
            compute_global_daa_target(GlobalDaaStrategyId::BaaG4Top3Kr, &baa_short, as_of).unwrap();
        assert_eq!(baa.cash_weight_ppm.get(), 1_000_000);
        assert!(
            baa.items
                .iter()
                .all(|item| item.target_weight_ppm.get() == 0)
        );

        let after_last_bar = compute_global_daa_target(
            GlobalDaaStrategyId::VaaG4Top2Kr,
            &short_panel,
            date("2024-01-16"),
        )
        .expect("missing exact as-of bar emits all-cash snapshot");
        assert_eq!(after_last_bar.cash_weight_ppm.get(), 1_000_000);
        assert_eq!(
            after_last_bar.portfolio_reasons[0].code,
            ReasonCode::AllCashNoEligible
        );
    }

    #[test]
    fn missing_exact_as_of_bar_emits_all_cash_and_missing_or_future_symbol_still_errors() {
        let as_of = date("2024-01-16");
        let vaa_panel = growth_panel(
            &full_vaa_growth(true),
            date("2022-01-01"),
            date("2024-01-15"),
        );
        let vaa = compute_global_daa_target(GlobalDaaStrategyId::VaaG4Top2Kr, &vaa_panel, as_of)
            .expect("missing as_of bar emits snapshot");
        assert_eq!(vaa.cash_weight_ppm.get(), 1_000_000);
        assert!(
            vaa.items
                .iter()
                .all(|item| item.target_weight_ppm.get() == 0)
        );
        assert_eq!(vaa.portfolio_reasons[0].code, ReasonCode::AllCashNoEligible);
        assert_eq!(
            vaa.portfolio_reasons[1].code,
            ReasonCode::ExcludedMandatoryFactorNull
        );
        let last_close_krw = vaa_panel.bars[&instrument("143850.KRX")]
            .last()
            .expect("last bar")
            .close
            .amount()
            .with_scale(0)
            .expect("whole")
            .bits();
        assert_eq!(item(&vaa, "143850.KRX").close_krw, last_close_krw as i64);

        let baa_panel = growth_panel(
            &full_baa_growth(true),
            date("2022-01-01"),
            date("2024-01-15"),
        );
        let baa =
            compute_global_daa_target(GlobalDaaStrategyId::BaaG4Top3Kr, &baa_panel, as_of).unwrap();
        assert_eq!(baa.cash_weight_ppm.get(), 1_000_000);
        assert_eq!(baa.portfolio_reasons[0].code, ReasonCode::AllCashNoEligible);
        assert_eq!(
            baa.portfolio_reasons[1].code,
            ReasonCode::ExcludedMandatoryFactorNull
        );

        let (vol_panel_data, vol_last) = vol_panel([&|_| 0.001, &|_| 0.001, &|_| 0.001], 80);
        let vol_as_of = vol_last.checked_add_days(1).unwrap();
        let vol = compute_global_daa_target(
            GlobalDaaStrategyId::VolTargetGlobalKr,
            &vol_panel_data,
            vol_as_of,
        )
        .unwrap();
        assert_eq!(vol.cash_weight_ppm.get(), 1_000_000);
        assert_eq!(vol.portfolio_reasons[0].code, ReasonCode::AllCashNoEligible);
        assert_eq!(
            vol.portfolio_reasons[1].code,
            ReasonCode::ExcludedMandatoryFactorNull
        );
        assert_eq!(
            vol.portfolio_reasons[1]
                .params
                .get("factor")
                .map(String::as_str),
            Some("vol_60")
        );

        let mut missing_symbol_bars = vaa_panel.bars.clone();
        missing_symbol_bars.remove(&instrument("143850.KRX"));
        let missing_symbol_panel = StrategyPanel::new(missing_symbol_bars).unwrap();
        assert!(matches!(
            compute_global_daa_target(
                GlobalDaaStrategyId::VaaG4Top2Kr,
                &missing_symbol_panel,
                date("2024-01-15")
            ),
            Err(RegistryError::InvalidPanel(_))
        ));

        let future_panel = growth_panel(
            &full_vaa_growth(true),
            date("2024-02-01"),
            date("2024-03-01"),
        );
        assert!(matches!(
            compute_global_daa_target(
                GlobalDaaStrategyId::VaaG4Top2Kr,
                &future_panel,
                date("2024-01-15")
            ),
            Err(RegistryError::InvalidPanel(_))
        ));
    }

    #[test]
    fn baa_tags_each_missing_item_with_its_actual_missing_factor() {
        let as_of = date("2024-01-15");
        let mut bars = growth_panel(
            &full_baa_growth(true),
            date("2022-01-01"),
            date("2024-01-31"),
        )
        .bars;
        let canary = instrument("143850.KRX");
        bars.get_mut(&canary)
            .unwrap()
            .retain(|bar| bar.trading_date < as_of);
        let non_canary = instrument("069500.KRX");
        let recent = growth_panel(
            &[("069500.KRX", 0.05)],
            date("2023-12-01"),
            date("2024-01-31"),
        );
        bars.insert(non_canary.clone(), recent.bars[&non_canary].clone());
        let panel = StrategyPanel::new(bars).unwrap();
        let snapshot =
            compute_global_daa_target(GlobalDaaStrategyId::BaaG4Top3Kr, &panel, as_of).unwrap();
        assert_eq!(snapshot.cash_weight_ppm.get(), 1_000_000);
        assert_eq!(
            snapshot.portfolio_reasons[0].code,
            ReasonCode::AllCashNoEligible
        );
        let factor = |symbol: &str| {
            item(&snapshot, symbol).reasons[0]
                .params
                .get("factor")
                .map(String::as_str)
        };
        assert_eq!(
            item(&snapshot, "143850.KRX").reasons[0].code,
            ReasonCode::ExcludedMandatoryFactorNull
        );
        assert_eq!(factor("143850.KRX"), Some("momentum_13612w"));
        assert_eq!(
            item(&snapshot, "069500.KRX").reasons[0].code,
            ReasonCode::ExcludedMandatoryFactorNull
        );
        assert_eq!(factor("069500.KRX"), Some("sma_12_momentum"));
    }

    #[test]
    fn universe_constants_are_sorted_unions_of_sleeve_constants() {
        fn union(groups: &[&[&'static str]]) -> Vec<&'static str> {
            let mut set = std::collections::BTreeSet::new();
            for group in groups {
                for symbol in *group {
                    set.insert(*symbol);
                }
            }
            set.into_iter().collect::<Vec<_>>()
        }
        assert_eq!(VAA_UNIVERSE.to_vec(), union(&[&G4_CANARY, &C3_DEFENSIVE]));
        assert_eq!(
            BAA_UNIVERSE.to_vec(),
            union(&[&G4_CANARY, &BAA_OFFENSIVE, &BAA_DEFENSIVE])
        );
    }

    #[test]
    fn future_bars_do_not_change_global_daa_target_snapshot() {
        let as_of = date("2024-01-15");
        let panel = growth_panel(
            &full_vaa_growth(true),
            date("2022-01-01"),
            date("2024-01-31"),
        );
        let baseline =
            compute_global_daa_target(GlobalDaaStrategyId::VaaG4Top2Kr, &panel, as_of).unwrap();
        let mut mutated_bars = panel.bars.clone();
        for series in mutated_bars.values_mut() {
            for bar in series.iter_mut().filter(|bar| bar.trading_date > as_of) {
                let price = price_from_f64(bar.close.to_f64() * 2.0);
                bar.close = price;
                bar.adj_close = price;
                bar.high = price;
                bar.low = price;
                bar.open = price;
            }
        }
        let mutated = StrategyPanel::new(mutated_bars).unwrap();
        let after =
            compute_global_daa_target(GlobalDaaStrategyId::VaaG4Top2Kr, &mutated, as_of).unwrap();
        assert_eq!(baseline, after);
    }

    #[test]
    fn global_daa_strategies_are_registered_with_expected_metadata() {
        let registry = StrategyRegistry::builtin();
        let definitions = builtin_strategy_definitions();
        assert_eq!(definitions.len(), 11);
        let daa = definitions
            .iter()
            .filter(|definition| definition.strategy_family == StrategyFamily::GlobalDaaEtf)
            .collect::<Vec<_>>();
        assert_eq!(daa.len(), 5);
        for (strategy, definition) in GlobalDaaStrategyId::ALL
            .into_iter()
            .zip(global_daa_strategy_definitions())
        {
            assert_eq!(definition.strategy_id, strategy.as_str());
            assert_eq!(definition.status, strategy.status());
            assert_eq!(
                definition.max_active_positions,
                strategy.max_active_positions()
            );
            assert_eq!(
                definition.max_single_weight_ppm,
                strategy.max_single_weight_ppm()
            );
            assert_eq!(
                definition.rebalance_cadence,
                RebalanceCadence::MonthlyLastBday
            );
            assert_eq!(definition.return_basis, ReturnBasis::PriceReturnOnly);
            assert_eq!(definition.min_recommended_nav_krw, 1_000_000);
            assert_eq!(
                registry
                    .definition(strategy.as_str())
                    .expect("registered definition")
                    .allowed_universe,
                definition.allowed_universe
            );
        }
        let id = GlobalDaaStrategyId::VaaG4Top2Kr;
        assert_eq!(id.as_str(), "vaa_g4_top2_kr");
        assert_eq!(id.to_string(), "vaa_g4_top2_kr");
        assert_eq!(
            "vol_target_global_kr"
                .parse::<GlobalDaaStrategyId>()
                .unwrap(),
            GlobalDaaStrategyId::VolTargetGlobalKr
        );
        assert!("missing".parse::<GlobalDaaStrategyId>().is_err());
    }
}
