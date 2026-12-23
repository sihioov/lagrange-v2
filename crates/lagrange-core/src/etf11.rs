//! Pure Rust ETF11 target engine (`PRICE_RETURN_ONLY`).
//!
//! Only the six shipped strategies are represented here: the five Lagrange
//! baselines plus the `equal_weight` comparison baseline.  No Track A
//! candidate is included.  Strategy math is deterministic, uses integer ppm
//! weights, and always keeps `sum(item weights) + cash == 1_000_000`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use chrono::Datelike;
use serde::Serialize;
use thiserror::Error;

use crate::domain::{
    ContentHash, DailyBar, DomainError, InstrumentId, KR_ETF_CORE_INSTRUMENTS, Price, TradingDate,
    WEIGHT_SCALE_PPM, WEIGHT_STEP_PPM, WeightPpm,
};
use crate::factors::{momentum_12_1, realized_vol_annualized, return_months, sma};

pub const ETF11_STRATEGY_VERSION: &str = "1.0.0";
pub const ETF11_BENCHMARK_INSTRUMENT: &str = "069500.KRX";
pub const ETF11_VOL_WINDOW: usize = 60;
pub const ETF11_TREND_FAST_WINDOW: usize = 50;
pub const ETF11_TREND_SLOW_WINDOW: usize = 200;
pub const ETF11_MAX_WEIGHT: f64 = 0.30;
pub const ETF11_RELATIVE_TOP_N: usize = 3;
pub const ETF11_RELATIVE_SLOT_PPM: u32 = 333_300;
pub const ETF11_EQUAL_WEIGHT_SLOT_PPM: u32 = 90_900;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Etf11StrategyId {
    BuyAndHold,
    InverseVolatility,
    TrendFollowing,
    RelativeMomentum,
    DualMomentum,
    EqualWeight,
}

impl Etf11StrategyId {
    pub const ALL: [Self; 6] = [
        Self::BuyAndHold,
        Self::InverseVolatility,
        Self::TrendFollowing,
        Self::RelativeMomentum,
        Self::DualMomentum,
        Self::EqualWeight,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BuyAndHold => "buy_and_hold",
            Self::InverseVolatility => "inverse_volatility",
            Self::TrendFollowing => "trend_following",
            Self::RelativeMomentum => "relative_momentum",
            Self::DualMomentum => "dual_momentum",
            Self::EqualWeight => "equal_weight",
        }
    }
}

impl fmt::Display for Etf11StrategyId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for Etf11StrategyId {
    type Err = Etf11Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "buy_and_hold" => Ok(Self::BuyAndHold),
            "inverse_volatility" => Ok(Self::InverseVolatility),
            "trend_following" => Ok(Self::TrendFollowing),
            "relative_momentum" => Ok(Self::RelativeMomentum),
            "dual_momentum" => Ok(Self::DualMomentum),
            "equal_weight" => Ok(Self::EqualWeight),
            _ => Err(Etf11Error::UnsupportedStrategy),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReasonCode {
    SelectedTopN,
    NotSelectedBeyondTopN,
    ExcludedMandatoryFactorNull,
    AllCashNoEligible,
    WeightCappedAtMax,
    WeightRoundingResidueToCash,
    CashFloorApplied,
    BenchmarkHeld,
    TrendPositive,
    TrendNegativeCash,
    AbsoluteMomentumPassed,
    DefensiveCashSelected,
    InverseVolWeighted,
    NotSelectedByStrategy,
}

impl ReasonCode {
    pub const ALL: [Self; 14] = [
        Self::SelectedTopN,
        Self::NotSelectedBeyondTopN,
        Self::ExcludedMandatoryFactorNull,
        Self::AllCashNoEligible,
        Self::WeightCappedAtMax,
        Self::WeightRoundingResidueToCash,
        Self::CashFloorApplied,
        Self::BenchmarkHeld,
        Self::TrendPositive,
        Self::TrendNegativeCash,
        Self::AbsoluteMomentumPassed,
        Self::DefensiveCashSelected,
        Self::InverseVolWeighted,
        Self::NotSelectedByStrategy,
    ];

    pub const fn as_str(&self) -> &'static str {
        match *self {
            Self::SelectedTopN => "SELECTED_TOP_N",
            Self::NotSelectedBeyondTopN => "NOT_SELECTED_BEYOND_TOP_N",
            Self::ExcludedMandatoryFactorNull => "EXCLUDED_MANDATORY_FACTOR_NULL",
            Self::AllCashNoEligible => "ALL_CASH_NO_ELIGIBLE",
            Self::WeightCappedAtMax => "WEIGHT_CAPPED_AT_MAX",
            Self::WeightRoundingResidueToCash => "WEIGHT_ROUNDING_RESIDUE_TO_CASH",
            Self::CashFloorApplied => "CASH_FLOOR_APPLIED",
            Self::BenchmarkHeld => "BENCHMARK_HELD",
            Self::TrendPositive => "TREND_POSITIVE",
            Self::TrendNegativeCash => "TREND_NEGATIVE_CASH",
            Self::AbsoluteMomentumPassed => "ABSOLUTE_MOMENTUM_PASSED",
            Self::DefensiveCashSelected => "DEFENSIVE_CASH_SELECTED",
            Self::InverseVolWeighted => "INVERSE_VOL_WEIGHTED",
            Self::NotSelectedByStrategy => "NOT_SELECTED_BY_STRATEGY",
        }
    }
}

impl fmt::Display for ReasonCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason {
    pub code: ReasonCode,
    pub params: BTreeMap<String, String>,
    pub text_ko: String,
    pub text_en: String,
}

impl Reason {
    pub fn code(&self) -> &'static str {
        self.code.as_str()
    }

    pub fn params(&self) -> &BTreeMap<String, String> {
        &self.params
    }

    pub fn text_ko(&self) -> &str {
        &self.text_ko
    }

    pub fn text_en(&self) -> &str {
        &self.text_en
    }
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
                "최고 수익률 {}이 절대 모멘텀 기준 {} 이하 — 방어적 현금",
                param("return_"),
                param("threshold")
            ),
            format!(
                "Best return {} at or below absolute threshold {} — defensive cash",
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Etf11Panel {
    pub bars: BTreeMap<InstrumentId, Vec<DailyBar>>,
}

impl Etf11Panel {
    pub fn new(bars: BTreeMap<InstrumentId, Vec<DailyBar>>) -> Result<Self, Etf11Error> {
        let panel = Self { bars };
        panel.validate()?;
        Ok(panel)
    }

    pub fn from_bars(bars: BTreeMap<InstrumentId, Vec<DailyBar>>) -> Result<Self, Etf11Error> {
        Self::new(bars)
    }

    pub fn bars(&self) -> &BTreeMap<InstrumentId, Vec<DailyBar>> {
        &self.bars
    }

    pub fn validate(&self) -> Result<(), Etf11Error> {
        let expected = canonical_instruments();
        let expected_set = expected.iter().cloned().collect::<BTreeSet<_>>();
        for instrument in &expected {
            let series = self
                .bars
                .get(instrument)
                .ok_or(Etf11Error::MissingInstrument)?;
            for (index, bar) in series.iter().enumerate() {
                if bar.instrument_id != *instrument {
                    return Err(Etf11Error::InstrumentMismatch);
                }
                if index > 0 && !(series[index - 1].trading_date < bar.trading_date) {
                    return Err(Etf11Error::UnsortedBars);
                }
            }
        }
        for instrument in self.bars.keys() {
            if !expected_set.contains(instrument) {
                return Err(Etf11Error::UnsupportedInstrument);
            }
        }
        Ok(())
    }

    /// Trading dates present for every one of the 11 canonical instruments.
    pub fn sessions(&self) -> Vec<TradingDate> {
        let mut intersection: Option<BTreeSet<TradingDate>> = None;
        for instrument in canonical_instruments() {
            let Some(series) = self.bars.get(&instrument) else {
                return Vec::new();
            };
            let dates = series
                .iter()
                .map(|bar| bar.trading_date)
                .collect::<BTreeSet<_>>();
            intersection = Some(match intersection {
                None => dates,
                Some(previous) => previous.intersection(&dates).copied().collect(),
            });
        }
        intersection
            .map(|dates| dates.into_iter().collect())
            .unwrap_or_default()
    }

    /// Last common trading date of each calendar month present in the panel.
    pub fn decision_dates_monthly(&self) -> Vec<TradingDate> {
        let mut decision_dates = Vec::new();
        let mut current_month: Option<(i32, u32)> = None;
        for date in self.sessions() {
            let month = (date.as_naive().year(), date.as_naive().month());
            if current_month == Some(month) {
                if let Some(last) = decision_dates.last_mut() {
                    *last = date;
                }
            } else {
                decision_dates.push(date);
                current_month = Some(month);
            }
        }
        decision_dates
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Etf11Error {
    #[error("unsupported ETF11 strategy")]
    UnsupportedStrategy,
    #[error("ETF11 panel is missing a required instrument")]
    MissingInstrument,
    #[error("ETF11 panel contains an unsupported instrument")]
    UnsupportedInstrument,
    #[error("ETF11 panel bars are not strictly sorted by trading date")]
    UnsortedBars,
    #[error("ETF11 panel bar instrument does not match its series key")]
    InstrumentMismatch,
    #[error("ETF11 panel has no bar for the requested as-of date")]
    MissingAsOfBar,
    #[error("ETF11 mandatory factor input is missing")]
    MissingFactor,
    #[error("ETF11 factor input is invalid")]
    InvalidFactorValue,
    #[error("ETF11 target arithmetic failed")]
    Arithmetic,
    #[error("ETF11 target snapshot hash is invalid")]
    HashMismatch,
    #[error("invalid domain value: {0}")]
    Domain(#[from] DomainError),
}

impl PartialEq<&str> for InstrumentId {
    fn eq(&self, other: &&str) -> bool {
        self.canonical() == *other
    }
}

impl PartialEq<str> for InstrumentId {
    fn eq(&self, other: &str) -> bool {
        self.canonical() == other
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Etf11TargetItem {
    pub instrument_id: InstrumentId,
    pub rank: Option<u32>,
    pub score_text: Option<String>,
    pub target_weight_ppm: WeightPpm,
    pub close_krw: i64,
    pub reasons: Vec<Reason>,
}

impl Etf11TargetItem {
    pub fn instrument_id(&self) -> &InstrumentId {
        &self.instrument_id
    }

    pub fn rank(&self) -> Option<u32> {
        self.rank
    }

    pub fn score(&self) -> Option<&str> {
        self.score_text.as_deref()
    }

    pub fn target_weight_ppm(&self) -> WeightPpm {
        self.target_weight_ppm
    }

    pub fn target_weight(&self) -> String {
        self.target_weight_ppm.as_decimal_string()
    }

    pub fn close_krw(&self) -> i64 {
        self.close_krw
    }

    pub fn reasons(&self) -> &[Reason] {
        &self.reasons
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Etf11TargetSnapshot {
    pub strategy_id: String,
    pub strategy_version: String,
    pub as_of: TradingDate,
    pub items: Vec<Etf11TargetItem>,
    pub cash_weight_ppm: WeightPpm,
    pub portfolio_reasons: Vec<Reason>,
    pub target_snapshot_sha256: ContentHash,
}

impl Etf11TargetSnapshot {
    pub fn strategy_id(&self) -> &str {
        &self.strategy_id
    }

    pub fn strategy_version(&self) -> &str {
        &self.strategy_version
    }

    pub fn as_of(&self) -> TradingDate {
        self.as_of
    }

    pub fn items(&self) -> &[Etf11TargetItem] {
        &self.items
    }

    pub fn cash_weight_ppm(&self) -> WeightPpm {
        self.cash_weight_ppm
    }

    pub fn cash_weight(&self) -> String {
        self.cash_weight_ppm.as_decimal_string()
    }

    pub fn portfolio_reasons(&self) -> &[Reason] {
        &self.portfolio_reasons
    }

    pub fn target_snapshot_sha256(&self) -> &ContentHash {
        &self.target_snapshot_sha256
    }

    pub fn canonical_bytes(&self) -> Result<Vec<u8>, Etf11Error> {
        let canonical = CanonicalTarget {
            strategy_id: &self.strategy_id,
            strategy_version: &self.strategy_version,
            as_of: &self.as_of,
            items: self.items.iter().map(CanonicalItem::from_item).collect(),
            cash_weight_ppm: self.cash_weight_ppm.get(),
            portfolio_reasons: self
                .portfolio_reasons
                .iter()
                .map(CanonicalReason::from_reason)
                .collect(),
        };
        serde_json::to_vec(&canonical).map_err(|_| Etf11Error::Arithmetic)
    }

    pub fn recompute_hash(&self) -> Result<ContentHash, Etf11Error> {
        Ok(ContentHash::from_bytes(&self.canonical_bytes()?))
    }

    pub fn validate_hash(&self) -> Result<(), Etf11Error> {
        if self.recompute_hash()? != self.target_snapshot_sha256 {
            return Err(Etf11Error::HashMismatch);
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct CanonicalTarget<'a> {
    strategy_id: &'a str,
    strategy_version: &'a str,
    as_of: &'a TradingDate,
    items: Vec<CanonicalItem<'a>>,
    cash_weight_ppm: u32,
    portfolio_reasons: Vec<CanonicalReason<'a>>,
}

#[derive(Serialize)]
struct CanonicalItem<'a> {
    instrument_id: &'a InstrumentId,
    rank: Option<u32>,
    score_text: Option<&'a str>,
    target_weight_ppm: u32,
    close_krw: i64,
    reasons: Vec<CanonicalReason<'a>>,
}

impl<'a> CanonicalItem<'a> {
    fn from_item(item: &'a Etf11TargetItem) -> Self {
        Self {
            instrument_id: &item.instrument_id,
            rank: item.rank,
            score_text: item.score_text.as_deref(),
            target_weight_ppm: item.target_weight_ppm.get(),
            close_krw: item.close_krw,
            reasons: item
                .reasons
                .iter()
                .map(CanonicalReason::from_reason)
                .collect(),
        }
    }
}

#[derive(Serialize)]
struct CanonicalReason<'a> {
    code: &'a str,
    params: &'a BTreeMap<String, String>,
    text_ko: &'a str,
    text_en: &'a str,
}

impl<'a> CanonicalReason<'a> {
    fn from_reason(reason: &'a Reason) -> Self {
        Self {
            code: reason.code.as_str(),
            params: &reason.params,
            text_ko: &reason.text_ko,
            text_en: &reason.text_en,
        }
    }
}

struct InstrumentContext<'a> {
    id: InstrumentId,
    bars: &'a [DailyBar],
    closes: Vec<f64>,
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

struct InverseVolatilityOutcome {
    weights_ppm: Vec<u32>,
    raw_weights: Vec<f64>,
    capped: Vec<bool>,
    cash_ppm: u32,
}

pub fn compute_etf11_target(
    strategy: Etf11StrategyId,
    panel: &Etf11Panel,
    as_of: TradingDate,
) -> Result<Etf11TargetSnapshot, Etf11Error> {
    panel.validate()?;
    let contexts = build_contexts(panel, as_of)?;
    let outcome = match strategy {
        Etf11StrategyId::BuyAndHold => build_buy_and_hold(&contexts)?,
        Etf11StrategyId::InverseVolatility => build_inverse_volatility(&contexts)?,
        Etf11StrategyId::TrendFollowing => build_trend_following(&contexts)?,
        Etf11StrategyId::RelativeMomentum => build_relative_momentum(&contexts, as_of)?,
        Etf11StrategyId::DualMomentum => build_dual_momentum(&contexts, as_of)?,
        Etf11StrategyId::EqualWeight => build_equal_weight(&contexts)?,
    };
    finish_snapshot(strategy, as_of, &contexts, outcome)
}

fn canonical_instruments() -> Vec<InstrumentId> {
    KR_ETF_CORE_INSTRUMENTS
        .iter()
        .map(|symbol| {
            InstrumentId::parse(symbol).expect("static ETF11 instrument id must be valid")
        })
        .collect()
}

fn build_contexts<'a>(
    panel: &'a Etf11Panel,
    as_of: TradingDate,
) -> Result<Vec<InstrumentContext<'a>>, Etf11Error> {
    let mut contexts = Vec::with_capacity(KR_ETF_CORE_INSTRUMENTS.len());
    for instrument in canonical_instruments() {
        let series = panel
            .bars
            .get(&instrument)
            .ok_or(Etf11Error::MissingInstrument)?;
        let end = series.partition_point(|bar| bar.trading_date <= as_of);
        let as_of_bar = end
            .checked_sub(1)
            .and_then(|index| series.get(index))
            .filter(|bar| bar.trading_date == as_of)
            .ok_or(Etf11Error::MissingAsOfBar)?;
        let bars = &series[..end];
        let closes = bars
            .iter()
            .map(|bar| bar.adj_close.to_f64())
            .collect::<Vec<_>>();
        let close_krw = price_to_krw(as_of_bar.close)?;
        contexts.push(InstrumentContext {
            id: instrument,
            bars,
            closes,
            close_krw,
        });
    }
    Ok(contexts)
}

fn price_to_krw(price: Price) -> Result<i64, Etf11Error> {
    let whole = price.amount().with_scale(0)?;
    i64::try_from(whole.bits()).map_err(|_| Etf11Error::Arithmetic)
}

fn benchmark_index(contexts: &[InstrumentContext<'_>]) -> Result<usize, Etf11Error> {
    contexts
        .iter()
        .position(|context| context.id.canonical() == ETF11_BENCHMARK_INSTRUMENT)
        .ok_or(Etf11Error::MissingInstrument)
}

fn not_selected_reason() -> Reason {
    make_reason(ReasonCode::NotSelectedByStrategy, [])
}

fn all_cash_no_eligible(outcome: &mut StrategyOutcome) {
    outcome
        .weights_ppm
        .iter_mut()
        .for_each(|weight| *weight = 0);
    outcome.cash_ppm = WEIGHT_SCALE_PPM;
    outcome.ranks.iter_mut().for_each(|rank| *rank = None);
    outcome
        .score_text
        .iter_mut()
        .for_each(|score| *score = None);
    outcome.portfolio_reasons = vec![make_reason(ReasonCode::AllCashNoEligible, [])];
}

fn build_buy_and_hold(contexts: &[InstrumentContext<'_>]) -> Result<StrategyOutcome, Etf11Error> {
    let mut outcome = StrategyOutcome::empty(contexts.len());
    let index = benchmark_index(contexts)?;
    let weight_text = python_float_string(1.0)?;
    outcome.weights_ppm[index] = WEIGHT_SCALE_PPM;
    outcome.ranks[index] = Some(1);
    outcome.score_text[index] = Some(weight_text.clone());
    outcome.item_reasons[index] = vec![make_reason(
        ReasonCode::BenchmarkHeld,
        [
            ("benchmark", contexts[index].id.canonical()),
            ("target_weight", weight_text),
        ],
    )];
    outcome.cash_ppm = 0;
    Ok(outcome)
}

fn build_equal_weight(contexts: &[InstrumentContext<'_>]) -> Result<StrategyOutcome, Etf11Error> {
    let mut outcome = StrategyOutcome::empty(contexts.len());
    let top_n_text = contexts.len().to_string();
    for index in 0..outcome.weights_ppm.len() {
        outcome.weights_ppm[index] = ETF11_EQUAL_WEIGHT_SLOT_PPM;
        outcome.ranks[index] = Some(u32::try_from(index + 1).map_err(|_| Etf11Error::Arithmetic)?);
        outcome.item_reasons[index] = vec![make_reason(
            ReasonCode::SelectedTopN,
            [
                ("top_n", top_n_text.clone()),
                ("rank", (index + 1).to_string()),
            ],
        )];
    }
    let total = ETF11_EQUAL_WEIGHT_SLOT_PPM
        .checked_mul(u32::try_from(contexts.len()).map_err(|_| Etf11Error::Arithmetic)?)
        .ok_or(Etf11Error::Arithmetic)?;
    outcome.cash_ppm = WEIGHT_SCALE_PPM
        .checked_sub(total)
        .ok_or(Etf11Error::Arithmetic)?;
    if outcome.cash_ppm != 0 {
        outcome.portfolio_reasons.push(make_reason(
            ReasonCode::WeightRoundingResidueToCash,
            [(
                "residue",
                python_round4_string((outcome.cash_ppm / 100) as i64),
            )],
        ));
    }
    Ok(outcome)
}

fn build_inverse_volatility(
    contexts: &[InstrumentContext<'_>],
) -> Result<StrategyOutcome, Etf11Error> {
    let mut outcome = StrategyOutcome::empty(contexts.len());
    let raw_vols = contexts
        .iter()
        .map(|context| realized_vol_annualized(&context.closes, ETF11_VOL_WINDOW))
        .collect::<Vec<_>>();
    if raw_vols.iter().all(Option::is_none) {
        all_cash_no_eligible(&mut outcome);
        outcome.item_reasons.iter_mut().for_each(|reasons| {
            *reasons = vec![make_reason(
                ReasonCode::ExcludedMandatoryFactorNull,
                [("factor", "vol_60".to_owned())],
            )];
        });
        return Ok(outcome);
    }
    let mut vols = Vec::with_capacity(contexts.len());
    for volatility in raw_vols {
        let value = volatility.ok_or(Etf11Error::MissingFactor)?;
        if !value.is_finite() || value <= 0.0 {
            return Err(Etf11Error::InvalidFactorValue);
        }
        vols.push(value);
    }
    let computed = inverse_volatility_outcome(&vols)?;
    let max_weight_text = python_float_string(ETF11_MAX_WEIGHT)?;
    for (index, context) in contexts.iter().enumerate() {
        outcome.weights_ppm[index] = computed.weights_ppm[index];
        outcome.ranks[index] = Some(u32::try_from(index + 1).map_err(|_| Etf11Error::Arithmetic)?);
        outcome.score_text[index] = Some(python_float_string(computed.raw_weights[index])?);
        let units = computed.weights_ppm[index] / WEIGHT_STEP_PPM;
        let mut reasons = vec![make_reason(
            ReasonCode::InverseVolWeighted,
            [
                ("instrument", context.id.canonical()),
                ("vol", python_round_string(vols[index], 6)?),
                ("weight", python_round4_string(i64::from(units))),
            ],
        )];
        if computed.capped[index] {
            reasons.push(make_reason(
                ReasonCode::WeightCappedAtMax,
                [("max_weight", max_weight_text.clone())],
            ));
        }
        outcome.item_reasons[index] = reasons;
    }
    outcome.cash_ppm = computed.cash_ppm;
    if outcome.cash_ppm != 0 {
        outcome.portfolio_reasons.push(make_reason(
            ReasonCode::WeightRoundingResidueToCash,
            [(
                "residue",
                python_round4_string((outcome.cash_ppm / 100) as i64),
            )],
        ));
    }
    Ok(outcome)
}

fn inverse_volatility_outcome(vols: &[f64]) -> Result<InverseVolatilityOutcome, Etf11Error> {
    if vols.is_empty() {
        return Err(Etf11Error::InvalidFactorValue);
    }
    let mut inverse = Vec::with_capacity(vols.len());
    for &volatility in vols {
        if !volatility.is_finite() || volatility <= 0.0 {
            return Err(Etf11Error::InvalidFactorValue);
        }
        let value = 1.0 / volatility;
        if !value.is_finite() || value <= 0.0 {
            return Err(Etf11Error::Arithmetic);
        }
        inverse.push(value);
    }
    let total_inverse = inverse
        .iter()
        .try_fold(0.0_f64, |total, value| {
            let next = total + value;
            next.is_finite().then_some(next)
        })
        .ok_or(Etf11Error::Arithmetic)?;
    if !total_inverse.is_finite() || total_inverse <= 0.0 {
        return Err(Etf11Error::Arithmetic);
    }
    let max_weight_units = round_f64_half_even_to_units4(ETF11_MAX_WEIGHT)?;
    let mut raw_weights = Vec::with_capacity(vols.len());
    let mut capped = Vec::with_capacity(vols.len());
    let mut weight_units = Vec::with_capacity(vols.len());
    for &inverse_value in &inverse {
        let raw_weight = inverse_value / total_inverse;
        if !raw_weight.is_finite() || raw_weight < 0.0 {
            return Err(Etf11Error::Arithmetic);
        }
        let rounded_units = round_f64_half_even_to_units4(raw_weight.min(ETF11_MAX_WEIGHT))?;
        let units = rounded_units.min(max_weight_units);
        if units < 0 {
            return Err(Etf11Error::Arithmetic);
        }
        raw_weights.push(raw_weight);
        weight_units.push(units);
        capped.push(raw_weight > ETF11_MAX_WEIGHT || rounded_units > max_weight_units);
    }
    let mut weights_ppm = weight_units
        .iter()
        .map(|units| {
            units
                .checked_mul(i64::from(WEIGHT_STEP_PPM))
                .ok_or(Etf11Error::Arithmetic)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut total = weights_ppm
        .iter()
        .try_fold(0_i64, |sum, weight| sum.checked_add(*weight))
        .ok_or(Etf11Error::Arithmetic)?;
    let mut excess = total - i64::from(WEIGHT_SCALE_PPM);
    while excess > 0 {
        let mut changed = false;
        for weight in weights_ppm.iter_mut().rev() {
            if excess <= 0 {
                break;
            }
            let step = i64::from(WEIGHT_STEP_PPM);
            if *weight >= step {
                *weight -= step;
                excess -= step;
                changed = true;
            }
        }
        if !changed {
            return Err(Etf11Error::Arithmetic);
        }
    }
    total = weights_ppm
        .iter()
        .try_fold(0_i64, |sum, weight| sum.checked_add(*weight))
        .ok_or(Etf11Error::Arithmetic)?;
    let cash_ppm = i64::from(WEIGHT_SCALE_PPM)
        .checked_sub(total)
        .ok_or(Etf11Error::Arithmetic)?;
    if cash_ppm < 0 {
        return Err(Etf11Error::Arithmetic);
    }
    let weights_ppm = weights_ppm
        .into_iter()
        .map(|weight| u32::try_from(weight).map_err(|_| Etf11Error::Arithmetic))
        .collect::<Result<Vec<_>, _>>()?;
    let cash_ppm = u32::try_from(cash_ppm).map_err(|_| Etf11Error::Arithmetic)?;
    Ok(InverseVolatilityOutcome {
        weights_ppm,
        raw_weights,
        capped,
        cash_ppm,
    })
}

fn build_trend_following(
    contexts: &[InstrumentContext<'_>],
) -> Result<StrategyOutcome, Etf11Error> {
    let mut outcome = StrategyOutcome::empty(contexts.len());
    let index = benchmark_index(contexts)?;
    let fast = sma(&contexts[index].closes, ETF11_TREND_FAST_WINDOW);
    let slow = sma(&contexts[index].closes, ETF11_TREND_SLOW_WINDOW);
    let fast_text = ETF11_TREND_FAST_WINDOW.to_string();
    let slow_text = ETF11_TREND_SLOW_WINDOW.to_string();
    let invested = matches!((fast, slow), (Some(fast), Some(slow)) if fast > slow);
    if invested {
        let fast_value = fast.expect("checked above");
        let last_close = *contexts[index]
            .closes
            .last()
            .ok_or(Etf11Error::MissingAsOfBar)?;
        let score = last_close / fast_value - 1.0;
        if !score.is_finite() {
            return Err(Etf11Error::Arithmetic);
        }
        outcome.weights_ppm[index] = WEIGHT_SCALE_PPM;
        outcome.ranks[index] = Some(1);
        outcome.score_text[index] = Some(python_float_string(score)?);
        outcome.item_reasons[index] = vec![make_reason(
            ReasonCode::TrendPositive,
            [("fast", fast_text), ("slow", slow_text)],
        )];
        outcome.cash_ppm = 0;
    } else {
        outcome.cash_ppm = WEIGHT_SCALE_PPM;
        outcome.portfolio_reasons.push(make_reason(
            ReasonCode::TrendNegativeCash,
            [("fast", fast_text), ("slow", slow_text)],
        ));
    }
    Ok(outcome)
}

fn build_relative_momentum(
    contexts: &[InstrumentContext<'_>],
    as_of: TradingDate,
) -> Result<StrategyOutcome, Etf11Error> {
    let mut outcome = StrategyOutcome::empty(contexts.len());
    let raw_scores = contexts
        .iter()
        .map(|context| momentum_12_1(context.bars, as_of))
        .collect::<Vec<_>>();
    let valid = raw_scores
        .iter()
        .all(|score| score.is_some_and(|value| value.is_finite()));
    if !valid {
        all_cash_no_eligible(&mut outcome);
        for (index, score) in raw_scores.iter().enumerate() {
            if !score.is_some_and(|value| value.is_finite()) {
                outcome.item_reasons[index] = vec![make_reason(
                    ReasonCode::ExcludedMandatoryFactorNull,
                    [("factor", "momentum_12_1".to_owned())],
                )];
            }
        }
        return Ok(outcome);
    }
    let scores = raw_scores
        .into_iter()
        .map(|score| score.expect("validated above"))
        .collect::<Vec<_>>();
    let mut ranked = (0..contexts.len()).collect::<Vec<_>>();
    ranked.sort_by(|&left, &right| {
        let left_score = scores[left];
        let right_score = scores[right];
        match right_score
            .partial_cmp(&left_score)
            .unwrap_or(Ordering::Equal)
        {
            Ordering::Equal => contexts[left]
                .id
                .canonical()
                .cmp(&contexts[right].id.canonical()),
            ordering => ordering,
        }
    });
    let top_n = ETF11_RELATIVE_TOP_N.min(ranked.len());
    let top_n_text = top_n.to_string();
    for (position, &index) in ranked.iter().enumerate() {
        if position < top_n {
            outcome.weights_ppm[index] = ETF11_RELATIVE_SLOT_PPM;
            outcome.ranks[index] =
                Some(u32::try_from(position + 1).map_err(|_| Etf11Error::Arithmetic)?);
            outcome.score_text[index] = Some(python_float_string(scores[index])?);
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
    let total = ETF11_RELATIVE_SLOT_PPM
        .checked_mul(u32::try_from(top_n).map_err(|_| Etf11Error::Arithmetic)?)
        .ok_or(Etf11Error::Arithmetic)?;
    outcome.cash_ppm = WEIGHT_SCALE_PPM
        .checked_sub(total)
        .ok_or(Etf11Error::Arithmetic)?;
    if outcome.cash_ppm != 0 {
        outcome.portfolio_reasons.push(make_reason(
            ReasonCode::WeightRoundingResidueToCash,
            [(
                "residue",
                python_round4_string((outcome.cash_ppm / 100) as i64),
            )],
        ));
    }
    Ok(outcome)
}

fn build_dual_momentum(
    contexts: &[InstrumentContext<'_>],
    as_of: TradingDate,
) -> Result<StrategyOutcome, Etf11Error> {
    let mut outcome = StrategyOutcome::empty(contexts.len());
    let raw_scores = contexts
        .iter()
        .map(|context| return_months(context.bars, as_of, 12))
        .collect::<Vec<_>>();
    let valid = raw_scores
        .iter()
        .all(|score| score.is_some_and(|value| value.is_finite()));
    if !valid {
        all_cash_no_eligible(&mut outcome);
        for (index, score) in raw_scores.iter().enumerate() {
            if !score.is_some_and(|value| value.is_finite()) {
                outcome.item_reasons[index] = vec![make_reason(
                    ReasonCode::ExcludedMandatoryFactorNull,
                    [("factor", "return_12m".to_owned())],
                )];
            }
        }
        return Ok(outcome);
    }
    let scores = raw_scores
        .into_iter()
        .map(|score| score.expect("validated above"))
        .collect::<Vec<_>>();
    let mut best_index = 0usize;
    let mut best_value = scores[0];
    for index in 1..contexts.len() {
        let value = scores[index];
        if value > best_value
            || (value == best_value
                && contexts[index].id.canonical() > contexts[best_index].id.canonical())
        {
            best_index = index;
            best_value = value;
        }
    }
    let return_text = python_round_string(best_value, 6)?;
    let threshold_text = python_float_string(0.0)?;
    if best_value > 0.0 {
        outcome.weights_ppm[best_index] = WEIGHT_SCALE_PPM;
        outcome.ranks[best_index] = Some(1);
        outcome.score_text[best_index] = Some(python_float_string(best_value)?);
        outcome.item_reasons[best_index] = vec![make_reason(
            ReasonCode::AbsoluteMomentumPassed,
            [
                ("instrument", contexts[best_index].id.canonical()),
                ("return_", return_text),
                ("threshold", threshold_text),
            ],
        )];
        outcome.cash_ppm = 0;
    } else {
        outcome.cash_ppm = WEIGHT_SCALE_PPM;
        outcome.portfolio_reasons.push(make_reason(
            ReasonCode::DefensiveCashSelected,
            [
                ("instrument", contexts[best_index].id.canonical()),
                ("return_", return_text),
                ("threshold", threshold_text),
            ],
        ));
    }
    Ok(outcome)
}

fn finish_snapshot(
    strategy: Etf11StrategyId,
    as_of: TradingDate,
    contexts: &[InstrumentContext<'_>],
    outcome: StrategyOutcome,
) -> Result<Etf11TargetSnapshot, Etf11Error> {
    if contexts.len() != KR_ETF_CORE_INSTRUMENTS.len()
        || outcome.weights_ppm.len() != contexts.len()
        || outcome.ranks.len() != contexts.len()
        || outcome.score_text.len() != contexts.len()
        || outcome.item_reasons.len() != contexts.len()
    {
        return Err(Etf11Error::Arithmetic);
    }
    let mut total = u64::from(outcome.cash_ppm);
    for weight in &outcome.weights_ppm {
        total = total
            .checked_add(u64::from(*weight))
            .ok_or(Etf11Error::Arithmetic)?;
    }
    if total != u64::from(WEIGHT_SCALE_PPM) {
        return Err(Etf11Error::Arithmetic);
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
    let cash_weight_ppm = WeightPpm::new(outcome.cash_ppm)?;
    let mut snapshot = Etf11TargetSnapshot {
        strategy_id: strategy.as_str().to_owned(),
        strategy_version: ETF11_STRATEGY_VERSION.to_owned(),
        as_of,
        items,
        cash_weight_ppm,
        portfolio_reasons: outcome.portfolio_reasons,
        target_snapshot_sha256: ContentHash::from_bytes(b"etf11-target-placeholder"),
    };
    snapshot.target_snapshot_sha256 = snapshot.recompute_hash()?;
    Ok(snapshot)
}

fn pow10(power: u32) -> Result<i128, Etf11Error> {
    let mut result = 1_i128;
    for _ in 0..power {
        result = result.checked_mul(10).ok_or(Etf11Error::Arithmetic)?;
    }
    Ok(result)
}

fn decimal_components(text: &str) -> Result<(bool, i128, i32), Etf11Error> {
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(index) => {
            let exponent = text[index + 1..]
                .parse::<i32>()
                .map_err(|_| Etf11Error::Arithmetic)?;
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
        return Err(Etf11Error::Arithmetic);
    }
    let significand = format!("{whole}{fraction}")
        .parse::<i128>()
        .map_err(|_| Etf11Error::Arithmetic)?;
    let power = exponent
        .checked_sub(i32::try_from(fraction.len()).map_err(|_| Etf11Error::Arithmetic)?)
        .ok_or(Etf11Error::Arithmetic)?;
    Ok((negative, significand, power))
}

fn round_f64_half_even_to_units4(value: f64) -> Result<i64, Etf11Error> {
    if !value.is_finite() {
        return Err(Etf11Error::InvalidFactorValue);
    }
    let text = format!("{value:?}");
    let (negative, significand, power) = decimal_components(&text)?;
    let power = power.checked_add(4).ok_or(Etf11Error::Arithmetic)?;
    let units = if power >= 0 {
        significand
            .checked_mul(pow10(power as u32)?)
            .ok_or(Etf11Error::Arithmetic)?
    } else {
        let divisor = pow10((-power) as u32)?;
        let quotient = significand / divisor;
        let remainder = significand % divisor;
        let doubled = remainder.checked_mul(2).ok_or(Etf11Error::Arithmetic)?;
        let round_up = match doubled.cmp(&divisor) {
            Ordering::Greater => true,
            Ordering::Equal => quotient % 2 != 0,
            Ordering::Less => false,
        };
        quotient
            .checked_add(i128::from(round_up))
            .ok_or(Etf11Error::Arithmetic)?
    };
    let units = if negative { -units } else { units };
    i64::try_from(units).map_err(|_| Etf11Error::Arithmetic)
}

fn python_float_string(value: f64) -> Result<String, Etf11Error> {
    if !value.is_finite() {
        return Err(Etf11Error::InvalidFactorValue);
    }
    let mut text = format!("{value:?}");
    if let Some(index) = text.find(['e', 'E']) {
        let mantissa = &text[..index];
        let exponent = text[index + 1..]
            .parse::<i32>()
            .map_err(|_| Etf11Error::Arithmetic)?;
        let sign = if exponent < 0 { '-' } else { '+' };
        return Ok(format!("{mantissa}e{sign}{:02}", exponent.unsigned_abs()));
    }
    if !text.contains('.') {
        text.push_str(".0");
    }
    Ok(text)
}

fn python_round_string(value: f64, decimal_places: usize) -> Result<String, Etf11Error> {
    if !value.is_finite() {
        return Err(Etf11Error::InvalidFactorValue);
    }
    let rounded = format!("{value:.decimal_places$}")
        .parse::<f64>()
        .map_err(|_| Etf11Error::Arithmetic)?;
    python_float_string(rounded)
}

fn python_round4_string(units: i64) -> String {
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

    fn price_from_f64(value: f64) -> Price {
        Price::from_scale4_bits((value * 10_000.0).round() as i128).expect("positive test price")
    }

    fn make_panel(count: usize, price_for: impl Fn(usize, usize) -> f64) -> Etf11Panel {
        let base = TradingDate::from_ymd(2022, 1, 3).expect("base date");
        let mut bars = BTreeMap::new();
        for (symbol_index, symbol) in KR_ETF_CORE_INSTRUMENTS.iter().enumerate() {
            let instrument = InstrumentId::parse(symbol).expect("instrument");
            let mut series = Vec::with_capacity(count);
            for day in 0..count {
                let date = base.checked_add_days(day as i64).expect("incremented date");
                let price = price_from_f64(price_for(symbol_index, day));
                series.push(DailyBar {
                    instrument_id: instrument.clone(),
                    trading_date: date,
                    open: price,
                    high: price,
                    low: price,
                    close: price,
                    adj_close: price,
                    volume: 1_000,
                    trading_value: None,
                });
            }
            bars.insert(instrument, series);
        }
        Etf11Panel::new(bars).expect("valid panel")
    }

    fn as_of_for(count: usize) -> TradingDate {
        TradingDate::from_ymd(2022, 1, 3)
            .expect("base date")
            .checked_add_days(count as i64 - 1)
            .expect("as-of date")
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
    fn reason_codes_match_the_closed_fourteen_code_taxonomy() {
        let expected = [
            "SELECTED_TOP_N",
            "NOT_SELECTED_BEYOND_TOP_N",
            "EXCLUDED_MANDATORY_FACTOR_NULL",
            "ALL_CASH_NO_ELIGIBLE",
            "WEIGHT_CAPPED_AT_MAX",
            "WEIGHT_ROUNDING_RESIDUE_TO_CASH",
            "CASH_FLOOR_APPLIED",
            "BENCHMARK_HELD",
            "TREND_POSITIVE",
            "TREND_NEGATIVE_CASH",
            "ABSOLUTE_MOMENTUM_PASSED",
            "DEFENSIVE_CASH_SELECTED",
            "INVERSE_VOL_WEIGHTED",
            "NOT_SELECTED_BY_STRATEGY",
        ];
        assert_eq!(ReasonCode::ALL.len(), 14);
        for (code, text) in ReasonCode::ALL.iter().zip(expected) {
            assert_eq!(code.as_str(), text);
        }
        let reason = make_reason(
            ReasonCode::TrendPositive,
            [("fast", "50".to_owned()), ("slow", "200".to_owned())],
        );
        assert_eq!(reason.code(), "TREND_POSITIVE");
        assert_eq!(reason.text_ko(), "빠른 이평 50 > 느린 이평 200 — 상승 추세");
        assert_eq!(reason.text_en(), "Fast MA 50 above slow MA 200 — uptrend");
    }

    #[test]
    fn panel_sessions_and_monthly_decision_dates_use_common_dates() {
        let panel = make_panel(60, |_, day| 100.0 + (day % 3) as f64);
        let sessions = panel.sessions();
        assert_eq!(sessions.len(), 60);
        assert_eq!(sessions[0], TradingDate::from_ymd(2022, 1, 3).unwrap());
        assert_eq!(sessions[59], as_of_for(60));
        let decisions = panel.decision_dates_monthly();
        assert_eq!(
            decisions,
            vec![
                TradingDate::from_ymd(2022, 1, 31).unwrap(),
                TradingDate::from_ymd(2022, 2, 28).unwrap(),
                TradingDate::from_ymd(2022, 3, 3).unwrap(),
            ]
        );
    }

    #[test]
    fn panel_validation_rejects_missing_extra_and_unsorted_series() {
        let base = make_panel(10, |_, _| 100.0);
        let mut missing = base.bars.clone();
        missing.remove(&InstrumentId::parse("132030.KRX").unwrap());
        assert_eq!(Etf11Panel::new(missing), Err(Etf11Error::MissingInstrument));

        let mut extra = base.bars.clone();
        extra.insert(InstrumentId::parse("900000.KRX").unwrap(), Vec::new());
        assert_eq!(
            Etf11Panel::new(extra),
            Err(Etf11Error::UnsupportedInstrument)
        );

        let mut unsorted = base.bars.clone();
        let series = unsorted
            .get_mut(&InstrumentId::parse("069500.KRX").unwrap())
            .unwrap();
        series.swap(0, 1);
        assert_eq!(Etf11Panel::new(unsorted), Err(Etf11Error::UnsortedBars));

        let mut duplicate = base.bars.clone();
        let series = duplicate
            .get_mut(&InstrumentId::parse("069500.KRX").unwrap())
            .unwrap();
        series[1].trading_date = series[0].trading_date;
        assert_eq!(Etf11Panel::new(duplicate), Err(Etf11Error::UnsortedBars));
    }

    #[test]
    fn buy_and_hold_holds_only_the_benchmark_with_zero_cash() {
        let panel = make_panel(70, |_, _| 100.0);
        let snapshot =
            compute_etf11_target(Etf11StrategyId::BuyAndHold, &panel, as_of_for(70)).unwrap();
        assert_eq!(snapshot.strategy_id, "buy_and_hold");
        assert_eq!(snapshot.strategy_version, "1.0.0");
        assert_eq!(sum_weights_and_cash(&snapshot), 1_000_000);
        assert_eq!(snapshot.cash_weight_ppm.get(), 0);
        let benchmark = item(&snapshot, "069500.KRX");
        assert_eq!(benchmark.target_weight_ppm.get(), 1_000_000);
        assert_eq!(benchmark.rank, Some(1));
        assert_eq!(benchmark.score_text.as_deref(), Some("1.0"));
        assert_eq!(benchmark.close_krw, 100);
        assert_eq!(benchmark.reasons[0].code, ReasonCode::BenchmarkHeld);
        assert_eq!(benchmark.reasons[0].params["benchmark"], "069500.KRX");
        assert_eq!(
            item(&snapshot, "229200.KRX").reasons[0].code,
            ReasonCode::NotSelectedByStrategy
        );
    }

    #[test]
    fn equal_weight_assigns_90900_ppm_each_with_100_ppm_cash() {
        let panel = make_panel(70, |_, _| 100.0);
        let snapshot =
            compute_etf11_target(Etf11StrategyId::EqualWeight, &panel, as_of_for(70)).unwrap();
        assert_eq!(snapshot.items.len(), 11);
        assert_eq!(sum_weights_and_cash(&snapshot), 1_000_000);
        assert_eq!(snapshot.cash_weight_ppm.get(), 100);
        for item in &snapshot.items {
            assert_eq!(item.target_weight_ppm.get(), 90_900);
            assert_eq!(item.reasons[0].code, ReasonCode::SelectedTopN);
        }
        assert_eq!(
            snapshot.portfolio_reasons[0].code,
            ReasonCode::WeightRoundingResidueToCash
        );
        assert_eq!(snapshot.portfolio_reasons[0].params["residue"], "0.0001");
    }

    #[test]
    fn inverse_volatility_rounds_equal_volatilities_to_90900_ppm_each() {
        let panel = make_panel(70, |_, day| if day % 2 == 0 { 101.0 } else { 99.0 });
        let snapshot =
            compute_etf11_target(Etf11StrategyId::InverseVolatility, &panel, as_of_for(70))
                .unwrap();
        assert_eq!(sum_weights_and_cash(&snapshot), 1_000_000);
        assert_eq!(snapshot.cash_weight_ppm.get(), 100);
        for item in &snapshot.items {
            assert_eq!(item.target_weight_ppm.get(), 90_900);
            assert_eq!(item.reasons[0].code, ReasonCode::InverseVolWeighted);
        }
        assert_eq!(
            snapshot.portfolio_reasons[0].code,
            ReasonCode::WeightRoundingResidueToCash
        );
    }

    #[test]
    fn inverse_volatility_caps_a_low_volatility_asset_at_30_percent() {
        let panel = make_panel(70, |symbol, day| {
            let amplitude = if symbol == 0 { 0.0001 } else { 0.02 };
            if day % 2 == 0 {
                100.0 * (1.0 + amplitude)
            } else {
                100.0 * (1.0 - amplitude)
            }
        });
        let snapshot =
            compute_etf11_target(Etf11StrategyId::InverseVolatility, &panel, as_of_for(70))
                .unwrap();
        assert_eq!(sum_weights_and_cash(&snapshot), 1_000_000);
        let capped = item(&snapshot, "069500.KRX");
        assert_eq!(capped.target_weight_ppm.get(), 300_000);
        assert!(capped.reasons.iter().any(|reason| {
            reason.code == ReasonCode::WeightCappedAtMax && reason.params["max_weight"] == "0.3"
        }));
        assert!(
            snapshot
                .items
                .iter()
                .all(|item| item.target_weight_ppm.get() <= 300_000)
        );
        assert!(snapshot.cash_weight_ppm.get() > 0);
        assert_eq!(
            snapshot.portfolio_reasons[0].code,
            ReasonCode::WeightRoundingResidueToCash
        );
    }

    #[test]
    fn inverse_volatility_cap_and_reverse_excess_correction_match_reference() {
        // Raw weights sum to exactly 1 before capping:
        // three 30.000666..% capped to 30%, seven 1.257% rounding to 1.26%,
        // and one 1.199% rounding to 1.20%.
        let mut raw = vec![0.3000066666666667_f64; 3];
        raw.extend(std::iter::repeat_n(0.01257_f64, 7));
        raw.push(0.01199_f64);
        let vols = raw.iter().map(|weight| 1.0 / *weight).collect::<Vec<_>>();
        let outcome = inverse_volatility_outcome(&vols).unwrap();
        assert_eq!(outcome.cash_ppm, 0);
        assert_eq!(
            outcome.weights_ppm,
            vec![
                300_000, 300_000, 300_000, 12_600, 12_600, 12_600, 12_600, 12_600, 12_600, 12_500,
                11_900
            ]
        );
        assert_eq!(
            outcome.capped,
            vec![
                true, true, true, false, false, false, false, false, false, false, false
            ]
        );
        assert_eq!(
            outcome.weights_ppm.iter().sum::<u32>() + outcome.cash_ppm,
            1_000_000
        );
    }

    #[test]
    fn inverse_volatility_all_missing_is_all_cash_and_partial_missing_is_an_error() {
        let short = make_panel(30, |_, day| if day % 2 == 0 { 101.0 } else { 99.0 });
        let all_cash =
            compute_etf11_target(Etf11StrategyId::InverseVolatility, &short, as_of_for(30))
                .unwrap();
        assert_eq!(all_cash.cash_weight_ppm.get(), 1_000_000);
        assert!(
            all_cash
                .items
                .iter()
                .all(|item| item.target_weight_ppm.get() == 0)
        );
        assert_eq!(
            all_cash.portfolio_reasons[0].code,
            ReasonCode::AllCashNoEligible
        );
        assert_eq!(
            all_cash.items[0].reasons[0].code,
            ReasonCode::ExcludedMandatoryFactorNull
        );

        let mut partial = make_panel(70, |_, day| if day % 2 == 0 { 101.0 } else { 99.0 });
        let instrument = InstrumentId::parse("132030.KRX").unwrap();
        let series = partial.bars.get_mut(&instrument).unwrap();
        let keep_from = series.len() - 30;
        *series = series[keep_from..].to_vec();
        assert_eq!(
            compute_etf11_target(Etf11StrategyId::InverseVolatility, &partial, as_of_for(70)),
            Err(Etf11Error::MissingFactor)
        );
    }

    #[test]
    fn trend_following_invests_above_200_day_average_and_holds_cash_otherwise() {
        let rising = make_panel(450, |symbol, day| {
            if symbol == 0 {
                100.0 + 0.2 * day as f64
            } else {
                100.0
            }
        });
        let snapshot =
            compute_etf11_target(Etf11StrategyId::TrendFollowing, &rising, as_of_for(450)).unwrap();
        assert_eq!(sum_weights_and_cash(&snapshot), 1_000_000);
        assert_eq!(
            item(&snapshot, "069500.KRX").target_weight_ppm.get(),
            1_000_000
        );
        assert_eq!(snapshot.cash_weight_ppm.get(), 0);
        assert_eq!(
            item(&snapshot, "069500.KRX").reasons[0].code,
            ReasonCode::TrendPositive
        );
        assert_eq!(
            item(&snapshot, "069500.KRX").reasons[0].params["fast"],
            "50"
        );
        assert_eq!(
            item(&snapshot, "069500.KRX").reasons[0].params["slow"],
            "200"
        );

        let falling = make_panel(450, |symbol, day| {
            if symbol == 0 {
                1_000.0 - 0.5 * day as f64
            } else {
                100.0
            }
        });
        let cash_snapshot =
            compute_etf11_target(Etf11StrategyId::TrendFollowing, &falling, as_of_for(450))
                .unwrap();
        assert_eq!(cash_snapshot.cash_weight_ppm.get(), 1_000_000);
        assert!(
            cash_snapshot
                .items
                .iter()
                .all(|item| item.target_weight_ppm.get() == 0)
        );
        assert_eq!(
            cash_snapshot.portfolio_reasons[0].code,
            ReasonCode::TrendNegativeCash
        );

        let insufficient = make_panel(150, |symbol, day| {
            if symbol == 0 {
                100.0 + 0.2 * day as f64
            } else {
                100.0
            }
        });
        let short_snapshot = compute_etf11_target(
            Etf11StrategyId::TrendFollowing,
            &insufficient,
            as_of_for(150),
        )
        .unwrap();
        assert_eq!(short_snapshot.cash_weight_ppm.get(), 1_000_000);
        assert_eq!(
            short_snapshot.portfolio_reasons[0].code,
            ReasonCode::TrendNegativeCash
        );
    }

    #[test]
    fn relative_momentum_breaks_ties_by_ascending_instrument_id_and_reserves_100_ppm() {
        let panel = make_panel(450, |_, day| 100.0 + 0.05 * day as f64);
        let snapshot =
            compute_etf11_target(Etf11StrategyId::RelativeMomentum, &panel, as_of_for(450))
                .unwrap();
        assert_eq!(sum_weights_and_cash(&snapshot), 1_000_000);
        assert_eq!(snapshot.cash_weight_ppm.get(), 100);
        let selected = snapshot
            .items
            .iter()
            .filter(|item| item.target_weight_ppm.get() == 333_300)
            .map(|item| item.instrument_id.canonical())
            .collect::<Vec<_>>();
        assert_eq!(
            selected,
            vec![
                "069500.KRX".to_owned(),
                "102110.KRX".to_owned(),
                "114260.KRX".to_owned()
            ]
        );
        for (rank, symbol) in ["069500.KRX", "102110.KRX", "114260.KRX"]
            .iter()
            .enumerate()
        {
            let selected_item = item(&snapshot, symbol);
            assert_eq!(selected_item.rank, Some(rank as u32 + 1));
            assert_eq!(selected_item.reasons[0].code, ReasonCode::SelectedTopN);
            assert_eq!(
                selected_item.reasons[0].params["rank"],
                (rank + 1).to_string()
            );
            assert_eq!(selected_item.reasons[0].params["top_n"], "3");
        }
        let fourth = item(&snapshot, "132030.KRX");
        assert_eq!(fourth.target_weight_ppm.get(), 0);
        assert_eq!(fourth.reasons[0].code, ReasonCode::NotSelectedBeyondTopN);
        assert_eq!(fourth.reasons[0].params["rank"], "4");
        assert_eq!(
            snapshot.portfolio_reasons[0].code,
            ReasonCode::WeightRoundingResidueToCash
        );
        assert_eq!(snapshot.portfolio_reasons[0].params["residue"], "0.0001");
    }

    #[test]
    fn relative_momentum_missing_factor_is_all_cash() {
        let mut panel = make_panel(450, |_, day| 100.0 + 0.05 * day as f64);
        let instrument = InstrumentId::parse("102110.KRX").unwrap();
        let series = panel.bars.get_mut(&instrument).unwrap();
        let keep_from = series.len() - 30;
        *series = series[keep_from..].to_vec();
        let snapshot =
            compute_etf11_target(Etf11StrategyId::RelativeMomentum, &panel, as_of_for(450))
                .unwrap();
        assert_eq!(snapshot.cash_weight_ppm.get(), 1_000_000);
        assert!(
            snapshot
                .items
                .iter()
                .all(|item| item.target_weight_ppm.get() == 0)
        );
        assert_eq!(
            snapshot.portfolio_reasons[0].code,
            ReasonCode::AllCashNoEligible
        );
        assert_eq!(
            item(&snapshot, "102110.KRX").reasons[0].code,
            ReasonCode::ExcludedMandatoryFactorNull
        );
    }

    #[test]
    fn dual_momentum_uses_descending_instrument_tie_break_and_defensive_cash() {
        let rising = make_panel(450, |_, day| 100.0 + 0.05 * day as f64);
        let snapshot =
            compute_etf11_target(Etf11StrategyId::DualMomentum, &rising, as_of_for(450)).unwrap();
        assert_eq!(sum_weights_and_cash(&snapshot), 1_000_000);
        assert_eq!(snapshot.cash_weight_ppm.get(), 0);
        assert_eq!(
            item(&snapshot, "229200.KRX").target_weight_ppm.get(),
            1_000_000
        );
        assert_eq!(item(&snapshot, "229200.KRX").rank, Some(1));
        assert_eq!(
            item(&snapshot, "229200.KRX").reasons[0].code,
            ReasonCode::AbsoluteMomentumPassed
        );
        assert_eq!(
            item(&snapshot, "229200.KRX").reasons[0].params["threshold"],
            "0.0"
        );
        assert_eq!(item(&snapshot, "069500.KRX").target_weight_ppm.get(), 0);

        let falling = make_panel(450, |_, day| 500.0 - 0.5 * day as f64);
        let cash_snapshot =
            compute_etf11_target(Etf11StrategyId::DualMomentum, &falling, as_of_for(450)).unwrap();
        assert_eq!(cash_snapshot.cash_weight_ppm.get(), 1_000_000);
        assert!(
            cash_snapshot
                .items
                .iter()
                .all(|item| item.target_weight_ppm.get() == 0)
        );
        assert_eq!(
            cash_snapshot.portfolio_reasons[0].code,
            ReasonCode::DefensiveCashSelected
        );
        assert_eq!(
            cash_snapshot.portfolio_reasons[0].params["instrument"],
            "229200.KRX"
        );
    }

    #[test]
    fn decimal_round_half_even_and_python_float_strings_match_reference() {
        assert_eq!(round_f64_half_even_to_units4(0.00005).unwrap(), 0);
        assert_eq!(round_f64_half_even_to_units4(0.00015).unwrap(), 2);
        assert_eq!(round_f64_half_even_to_units4(0.33335).unwrap(), 3334);
        assert_eq!(round_f64_half_even_to_units4(1.0 / 3.0).unwrap(), 3333);
        assert_eq!(python_float_string(0.123456789).unwrap(), "0.123456789");
        assert_eq!(python_float_string(1e-7).unwrap(), "1e-07");
        assert_eq!(python_float_string(1.0).unwrap(), "1.0");
        assert_eq!(python_round_string(0.0000025, 6).unwrap(), "3e-06");
        assert_eq!(python_round4_string(3_000), "0.3");
        assert_eq!(python_round4_string(909), "0.0909");
        assert_eq!(python_round4_string(1), "0.0001");
        assert_eq!(python_round4_string(0), "0.0");
    }

    #[test]
    fn target_snapshot_hash_is_deterministic_and_excludes_its_own_field() {
        let panel = make_panel(70, |_, day| if day % 2 == 0 { 101.0 } else { 99.0 });
        let first =
            compute_etf11_target(Etf11StrategyId::EqualWeight, &panel, as_of_for(70)).unwrap();
        let second =
            compute_etf11_target(Etf11StrategyId::EqualWeight, &panel, as_of_for(70)).unwrap();
        assert_eq!(first.target_snapshot_sha256, second.target_snapshot_sha256);
        assert!(first.target_snapshot_sha256.as_str().starts_with("sha256:"));
        assert_eq!(
            first.target_snapshot_sha256,
            first.recompute_hash().unwrap()
        );
        assert!(first.validate_hash().is_ok());
        let canonical = String::from_utf8(first.canonical_bytes().unwrap()).unwrap();
        assert!(!canonical.contains("target_snapshot_sha256"));
        let mut tampered = first.clone();
        tampered.cash_weight_ppm = WeightPpm::new(101).unwrap();
        assert_eq!(tampered.validate_hash(), Err(Etf11Error::HashMismatch));
        let different_strategy =
            compute_etf11_target(Etf11StrategyId::BuyAndHold, &panel, as_of_for(70)).unwrap();
        assert_ne!(
            first.target_snapshot_sha256,
            different_strategy.target_snapshot_sha256
        );
    }
}
