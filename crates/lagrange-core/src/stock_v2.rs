//! Pure-Rust Stock V2 price/volume signal snapshot engine.
//!
//! This module performs no I/O and works on unadjusted daily `close` and
//! `volume` values (`FID_ORG_ADJ_PRC=1`).  The snapshot is a research-only
//! screening artifact: it is owner-only, derived from a vendor snapshot,
//! not strict point-in-time, and must not be used for automated orders or
//! execution liquidity assumptions.
//!
//! Factor formulas, cross-sectional percentile scoring, tie-breaking, and
//! condition thresholds match the reference `owner_equity_v2` engine.  The
//! `#189` per-symbol isolation flag excludes one conflicting instrument from
//! signals without blocking the remaining READY cohort.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::{
    ContentHash, DailyBar, InstrumentId, MINIMUM_OBSERVED_SESSIONS, StockMembershipState,
    TradingDate, UniverseHash, Venue,
};

/// Stable schema identifier for the Stock V2 signal snapshot.
pub const SCHEMA_ID: &str = "owner-equity-v2-signal-snapshot";
/// Factor equation and scoring policy version.
pub const FACTOR_VERSION: &str = "owner-equity-v2-price-volume-factors-v1";
/// Fixed price semantics for unadjusted original prices.
pub const PRICE_SEMANTICS: &str = "FID_ORG_ADJ_PRC=1_ORIGINAL_UNADJUSTED";
/// Capability limitation carried into every snapshot.
pub const CAPABILITY: &str = "PRICE_VOLUME_RESEARCH_ONLY";
/// Human-readable activity field limitation.
pub const ACTIVITY_LABEL: &str = "Activity/liquidity proxy, not execution liquidity";
/// Required limitation warnings carried into every snapshot.
pub const REQUIRED_WARNINGS: [&str; 4] = [
    "OWNER_ONLY",
    "VENDOR_SNAPSHOT",
    "STRICT_PIT_FALSE",
    "PRICE_VOLUME_RESEARCH_ONLY",
];

/// Minimum `return_20` required for a Bullish classification.
pub const BULLISH_RETURN_20_MIN: f64 = 0.02;
/// Maximum `return_20` for a Bearish classification via momentum.
pub const BEARISH_RETURN_20_MAX: f64 = -0.02;
/// Maximum `max_drawdown_120` for a Bearish classification via drawdown.
pub const BEARISH_DRAWDOWN_MAX: f64 = -0.15;
/// Maximum `volatility_120` allowed for a Bullish classification.
pub const BULLISH_VOLATILITY_120_MAX: f64 = 0.45;

const SCORE_RETURN_20_COEFFICIENT: f64 = 0.20;
const SCORE_RETURN_60_COEFFICIENT: f64 = 0.30;
const SCORE_RETURN_120_COEFFICIENT: f64 = 0.25;
const SCORE_TREND_COEFFICIENT: f64 = 0.10;
const SCORE_ACTIVITY_COEFFICIENT: f64 = 0.10;
const SCORE_DRAWDOWN_COEFFICIENT: f64 = 0.05;

/// Deterministic research condition classification for a signal row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResearchCondition {
    Bullish,
    Neutral,
    Bearish,
}

/// Typed reason an admitted input does not contribute a row to the snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StockV2ExclusionReason {
    /// The membership is inactive or soft-disabled.
    Inactive,
    /// The membership has not reached the READY state.
    NotReady,
    /// The instrument is isolated from signals (`#189` overlap conflict).
    Isolated,
    /// The exact snapshot date is absent from the observations up to `as_of`.
    Stale,
    /// Fewer than [`MINIMUM_OBSERVED_SESSIONS`] observations exist by `as_of`.
    InsufficientHistory,
}

/// One typed exclusion diagnostic for an admitted input.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StockV2Exclusion {
    pub instrument_id: InstrumentId,
    pub reason: StockV2ExclusionReason,
}

/// Input envelope consumed by [`StockV2SignalSnapshot::compute`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StockV2AdmittedInput {
    pub instrument_id: InstrumentId,
    pub active: bool,
    pub state: StockMembershipState,
    pub isolated_from_signals: bool,
    pub generation: u64,
    pub bars: Vec<DailyBar>,
}

/// Row-level structural or canonicalization failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum StockV2Error {
    #[error("stock v2 snapshot contains a duplicate instrument")]
    DuplicateInstrument,
    #[error("stock v2 generation must be positive")]
    InvalidGeneration,
    #[error("stock v2 input bars are not strictly sorted by trading date")]
    UnsortedBars,
    #[error("stock v2 factor value is nonfinite or out of bounds")]
    NumericInvalid,
    #[error("stock v2 snapshot canonicalization failed")]
    CanonicalizationFailed,
    #[error("stock v2 snapshot content hash does not match")]
    HashMismatch,
}

/// A deterministic row of Stock V2 price/volume factors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StockV2SignalRow {
    pub instrument_id: InstrumentId,
    pub generation: u64,
    pub return_20: f64,
    pub return_60: f64,
    pub return_120: f64,
    pub volatility_20: f64,
    pub volatility_60: f64,
    pub volatility_120: f64,
    pub max_drawdown_120: f64,
    pub sma_20: f64,
    pub sma_60: f64,
    pub trend_20_60: f64,
    pub average_volume_20: f64,
    pub volume_ratio_20_60: f64,
    pub average_trading_value_20: f64,
    pub score: f64,
    pub rank: usize,
    pub condition: ResearchCondition,
}

/// The pure deterministic Stock V2 signal snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StockV2SignalSnapshot {
    pub schema_id: String,
    pub factor_version: String,
    pub owner_only: bool,
    pub vendor_snapshot: bool,
    pub strict_pit: bool,
    pub price_semantics: String,
    pub capability: String,
    pub activity_label: String,
    pub warnings: Vec<String>,
    pub universe_sha256: UniverseHash,
    pub as_of: TradingDate,
    pub rows: Vec<StockV2SignalRow>,
    /// Diagnostics are not part of the canonical snapshot bytes or hashes.
    #[serde(skip)]
    pub exclusions: Vec<StockV2Exclusion>,
    pub content_sha256: ContentHash,
}

#[derive(Serialize)]
struct SnapshotHashPayload<'a> {
    schema_id: &'a str,
    factor_version: &'a str,
    owner_only: bool,
    vendor_snapshot: bool,
    strict_pit: bool,
    price_semantics: &'a str,
    capability: &'a str,
    activity_label: &'a str,
    warnings: &'a [String],
    universe_sha256: &'a UniverseHash,
    as_of: TradingDate,
    rows: &'a [StockV2SignalRow],
    content_sha256: &'static str,
}

impl StockV2SignalSnapshot {
    /// Computes a deterministic Stock V2 signal snapshot.
    pub fn compute(
        inputs: &[StockV2AdmittedInput],
        as_of: TradingDate,
    ) -> Result<Self, StockV2Error> {
        let mut seen = BTreeSet::new();
        for input in inputs {
            validate_input(input)?;
            if !seen.insert(input.instrument_id.clone()) {
                return Err(StockV2Error::DuplicateInstrument);
            }
        }

        let mut ordered = inputs.iter().collect::<Vec<_>>();
        ordered.sort_by(|left, right| left.instrument_id.cmp(&right.instrument_id));

        let mut rows = Vec::new();
        let mut exclusions = Vec::new();
        for input in ordered {
            if !input.active {
                exclusions.push(StockV2Exclusion {
                    instrument_id: input.instrument_id.clone(),
                    reason: StockV2ExclusionReason::Inactive,
                });
                continue;
            }
            if input.state != StockMembershipState::Ready {
                exclusions.push(StockV2Exclusion {
                    instrument_id: input.instrument_id.clone(),
                    reason: StockV2ExclusionReason::NotReady,
                });
                continue;
            }
            if input.isolated_from_signals {
                exclusions.push(StockV2Exclusion {
                    instrument_id: input.instrument_id.clone(),
                    reason: StockV2ExclusionReason::Isolated,
                });
                continue;
            }

            let bars = bars_through(&input.bars, as_of);
            if !bars.iter().any(|bar| bar.trading_date == as_of) {
                exclusions.push(StockV2Exclusion {
                    instrument_id: input.instrument_id.clone(),
                    reason: StockV2ExclusionReason::Stale,
                });
                continue;
            }
            if bars.len() < MINIMUM_OBSERVED_SESSIONS as usize {
                exclusions.push(StockV2Exclusion {
                    instrument_id: input.instrument_id.clone(),
                    reason: StockV2ExclusionReason::InsufficientHistory,
                });
                continue;
            }
            rows.push(metrics(input, &bars)?);
        }

        assign_scores_and_ranks(&mut rows)?;
        exclusions.sort();
        let universe_sha256 =
            UniverseHash::from_active_ready(rows.iter().map(|row| &row.instrument_id))
                .map_err(|_| StockV2Error::CanonicalizationFailed)?;
        let mut snapshot = Self {
            schema_id: SCHEMA_ID.to_owned(),
            factor_version: FACTOR_VERSION.to_owned(),
            owner_only: true,
            vendor_snapshot: true,
            strict_pit: false,
            price_semantics: PRICE_SEMANTICS.to_owned(),
            capability: CAPABILITY.to_owned(),
            activity_label: ACTIVITY_LABEL.to_owned(),
            warnings: REQUIRED_WARNINGS
                .iter()
                .map(|warning| (*warning).to_owned())
                .collect(),
            universe_sha256,
            as_of,
            rows,
            exclusions: Vec::new(),
            content_sha256: ContentHash::from_bytes(b""),
        };

        // Cross the exact serde boundary before hashing, matching the
        // reference engine so bytes/hashes stay stable after readback.
        let canonical =
            serde_json::to_vec(&snapshot).map_err(|_| StockV2Error::CanonicalizationFailed)?;
        snapshot =
            serde_json::from_slice(&canonical).map_err(|_| StockV2Error::CanonicalizationFailed)?;
        assign_scores_and_ranks(&mut snapshot.rows)?;
        snapshot.content_sha256 = snapshot.compute_hash()?;
        snapshot.exclusions = exclusions;
        snapshot.verify()?;
        Ok(snapshot)
    }

    /// Serializes the complete canonical snapshot including its self-hash.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, StockV2Error> {
        serde_json::to_vec(self).map_err(|_| StockV2Error::CanonicalizationFailed)
    }

    /// Computes the SHA-256 hash over canonical snapshot bytes with the
    /// self-hash field cleared.
    pub fn compute_hash(&self) -> Result<ContentHash, StockV2Error> {
        let payload = SnapshotHashPayload {
            schema_id: &self.schema_id,
            factor_version: &self.factor_version,
            owner_only: self.owner_only,
            vendor_snapshot: self.vendor_snapshot,
            strict_pit: self.strict_pit,
            price_semantics: &self.price_semantics,
            capability: &self.capability,
            activity_label: &self.activity_label,
            warnings: &self.warnings,
            universe_sha256: &self.universe_sha256,
            as_of: self.as_of,
            rows: &self.rows,
            content_sha256: "",
        };
        let bytes =
            serde_json::to_vec(&payload).map_err(|_| StockV2Error::CanonicalizationFailed)?;
        Ok(ContentHash::from_bytes(&bytes))
    }

    /// Verifies the self-contained structural, numeric, lineage, ranking, and
    /// content-hash invariants of this snapshot.
    pub fn verify(&self) -> Result<(), StockV2Error> {
        self.verify_structure()?;
        if self.compute_hash()? != self.content_sha256 {
            return Err(StockV2Error::HashMismatch);
        }
        Ok(())
    }

    fn verify_structure(&self) -> Result<(), StockV2Error> {
        if self.schema_id != SCHEMA_ID
            || self.factor_version != FACTOR_VERSION
            || !self.owner_only
            || !self.vendor_snapshot
            || self.strict_pit
            || self.price_semantics != PRICE_SEMANTICS
            || self.capability != CAPABILITY
            || self.activity_label != ACTIVITY_LABEL
            || self.warnings != REQUIRED_WARNINGS
        {
            return Err(StockV2Error::CanonicalizationFailed);
        }
        if !canonical_hash(self.content_sha256.as_str()) {
            return Err(StockV2Error::CanonicalizationFailed);
        }

        verify_signal_rows(&self.rows, &self.universe_sha256)?;

        let ids = self
            .rows
            .iter()
            .map(|row| row.instrument_id.clone())
            .collect::<BTreeSet<_>>();
        let mut exclusion_ids = BTreeSet::new();
        for exclusion in &self.exclusions {
            validate_instrument(&exclusion.instrument_id)?;
            if ids.contains(&exclusion.instrument_id)
                || !exclusion_ids.insert(exclusion.instrument_id.clone())
            {
                return Err(StockV2Error::CanonicalizationFailed);
            }
        }
        if self.exclusions.windows(2).any(|pair| pair[0] > pair[1]) {
            return Err(StockV2Error::CanonicalizationFailed);
        }
        Ok(())
    }
}

fn validate_input(input: &StockV2AdmittedInput) -> Result<(), StockV2Error> {
    validate_instrument(&input.instrument_id)?;
    if input.generation == 0 {
        return Err(StockV2Error::InvalidGeneration);
    }
    let mut previous = None;
    for bar in &input.bars {
        if bar.instrument_id != input.instrument_id {
            return Err(StockV2Error::CanonicalizationFailed);
        }
        if previous.is_some_and(|date| bar.trading_date <= date) {
            return Err(StockV2Error::UnsortedBars);
        }
        bar.validate().map_err(|_| StockV2Error::NumericInvalid)?;
        previous = Some(bar.trading_date);
    }
    Ok(())
}

fn validate_instrument(instrument: &InstrumentId) -> Result<(), StockV2Error> {
    if instrument.venue() != Venue::Krx
        || instrument.symbol().len() != 6
        || !instrument
            .symbol()
            .bytes()
            .all(|byte| byte.is_ascii_digit())
    {
        Err(StockV2Error::CanonicalizationFailed)
    } else {
        Ok(())
    }
}

fn verify_signal_rows(
    rows: &[StockV2SignalRow],
    universe_sha256: &UniverseHash,
) -> Result<(), StockV2Error> {
    let mut ids = BTreeSet::new();
    for (position, row) in rows.iter().enumerate() {
        validate_instrument(&row.instrument_id)?;
        if row.generation == 0 {
            return Err(StockV2Error::InvalidGeneration);
        }
        if !canonical_row(row) {
            return Err(StockV2Error::NumericInvalid);
        }
        if !ids.insert(row.instrument_id.clone())
            || row.rank != position + 1
            || condition(row) != row.condition
        {
            return Err(StockV2Error::CanonicalizationFailed);
        }
    }
    let expected_universe =
        UniverseHash::from_active_ready(rows.iter().map(|row| &row.instrument_id))
            .map_err(|_| StockV2Error::CanonicalizationFailed)?;
    if &expected_universe != universe_sha256 {
        return Err(StockV2Error::CanonicalizationFailed);
    }

    let scores = cross_section_scores(rows)?;
    let mut expected_order = (0..rows.len()).collect::<Vec<_>>();
    expected_order.sort_by(|left, right| {
        scores[*right]
            .total_cmp(&scores[*left])
            .then_with(|| rows[*left].instrument_id.cmp(&rows[*right].instrument_id))
    });
    for (position, expected_index) in expected_order.into_iter().enumerate() {
        if rows[position].instrument_id != rows[expected_index].instrument_id
            || rows[position].rank != position + 1
            || !same_number(rows[position].score, scores[position])
        {
            return Err(StockV2Error::CanonicalizationFailed);
        }
    }
    Ok(())
}

fn bars_through(bars: &[DailyBar], as_of: TradingDate) -> Vec<&DailyBar> {
    bars.iter()
        .take_while(|bar| bar.trading_date <= as_of)
        .collect()
}

fn metrics(
    input: &StockV2AdmittedInput,
    bars: &[&DailyBar],
) -> Result<StockV2SignalRow, StockV2Error> {
    let closes = bars
        .iter()
        .map(|bar| bar.close.to_f64())
        .collect::<Vec<_>>();
    let volumes = bars.iter().map(|bar| bar.volume as f64).collect::<Vec<_>>();
    let end = closes.len() - 1;
    let trailing_return = |window: usize| closes[end] / closes[end - window] - 1.0;
    let sma = |window: usize| closes[closes.len() - window..].iter().sum::<f64>() / window as f64;
    let average_volume =
        |window: usize| volumes[volumes.len() - window..].iter().sum::<f64>() / window as f64;
    let volatility = |window: usize| annualized_volatility(&closes[closes.len() - window - 1..]);
    let average_volume_20 = average_volume(20);
    let average_volume_60 = average_volume(60);
    if average_volume_60 == 0.0 {
        return Err(StockV2Error::NumericInvalid);
    }
    let sma_20 = sma(20);
    let sma_60 = sma(60);
    let row = StockV2SignalRow {
        instrument_id: input.instrument_id.clone(),
        generation: input.generation,
        return_20: normalize_zero(trailing_return(20)),
        return_60: normalize_zero(trailing_return(60)),
        return_120: normalize_zero(trailing_return(120)),
        volatility_20: normalize_zero(volatility(20)),
        volatility_60: normalize_zero(volatility(60)),
        volatility_120: normalize_zero(volatility(120)),
        max_drawdown_120: normalize_zero(drawdown(&closes[closes.len() - 120..])),
        sma_20: normalize_zero(sma_20),
        sma_60: normalize_zero(sma_60),
        trend_20_60: normalize_zero(sma_20 / sma_60 - 1.0),
        average_volume_20: normalize_zero(average_volume_20),
        volume_ratio_20_60: normalize_zero(average_volume_20 / average_volume_60),
        average_trading_value_20: normalize_zero(
            bars[bars.len() - 20..]
                .iter()
                .map(|bar| bar.close.to_f64() * bar.volume as f64)
                .sum::<f64>()
                / 20.0,
        ),
        score: 0.0,
        rank: 0,
        condition: ResearchCondition::Neutral,
    };
    if !canonical_row(&row) {
        return Err(StockV2Error::NumericInvalid);
    }
    Ok(StockV2SignalRow {
        condition: condition(&row),
        ..row
    })
}

fn assign_scores_and_ranks(rows: &mut [StockV2SignalRow]) -> Result<(), StockV2Error> {
    let scores = cross_section_scores(rows)?;
    for (row, score) in rows.iter_mut().zip(scores) {
        row.score = score;
    }
    rows.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.instrument_id.cmp(&right.instrument_id))
    });
    for (position, row) in rows.iter_mut().enumerate() {
        row.rank = position + 1;
    }
    Ok(())
}

fn cross_section_scores(rows: &[StockV2SignalRow]) -> Result<Vec<f64>, StockV2Error> {
    let return20 = rows.iter().map(|row| row.return_20).collect::<Vec<_>>();
    let return60 = rows.iter().map(|row| row.return_60).collect::<Vec<_>>();
    let return120 = rows.iter().map(|row| row.return_120).collect::<Vec<_>>();
    let trend = rows.iter().map(|row| row.trend_20_60).collect::<Vec<_>>();
    let activity = rows
        .iter()
        .map(|row| row.volume_ratio_20_60)
        .collect::<Vec<_>>();
    let drawdowns = rows
        .iter()
        .map(|row| row.max_drawdown_120)
        .collect::<Vec<_>>();
    let factors = [
        &return20[..],
        &return60[..],
        &return120[..],
        &trend[..],
        &activity[..],
        &drawdowns[..],
    ];
    if factors
        .iter()
        .flat_map(|values| values.iter())
        .any(|value| !canonical_number(*value))
    {
        return Err(StockV2Error::NumericInvalid);
    }
    let scores = (0..rows.len())
        .map(|position| {
            SCORE_RETURN_20_COEFFICIENT * percentile(&return20, position)
                + SCORE_RETURN_60_COEFFICIENT * percentile(&return60, position)
                + SCORE_RETURN_120_COEFFICIENT * percentile(&return120, position)
                + SCORE_TREND_COEFFICIENT * percentile(&trend, position)
                + SCORE_ACTIVITY_COEFFICIENT * percentile(&activity, position)
                + SCORE_DRAWDOWN_COEFFICIENT * percentile(&drawdowns, position)
        })
        .map(normalize_zero)
        .collect::<Vec<_>>();
    if scores
        .iter()
        .any(|score| !canonical_number(*score) || !(0.0..=1.0).contains(score))
    {
        return Err(StockV2Error::NumericInvalid);
    }
    Ok(scores)
}

fn canonical_row(row: &StockV2SignalRow) -> bool {
    [
        row.return_20,
        row.return_60,
        row.return_120,
        row.volatility_20,
        row.volatility_60,
        row.volatility_120,
        row.max_drawdown_120,
        row.sma_20,
        row.sma_60,
        row.trend_20_60,
        row.average_volume_20,
        row.volume_ratio_20_60,
        row.average_trading_value_20,
        row.score,
    ]
    .iter()
    .all(|value| canonical_number(*value))
        && row.return_20 > -1.0
        && row.return_60 > -1.0
        && row.return_120 > -1.0
        && row.volatility_20 >= 0.0
        && row.volatility_60 >= 0.0
        && row.volatility_120 >= 0.0
        && (-1.0..=0.0).contains(&row.max_drawdown_120)
        && row.sma_20 > 0.0
        && row.sma_60 > 0.0
        && row.average_volume_20 >= 0.0
        && row.volume_ratio_20_60 >= 0.0
        && row.average_trading_value_20 >= 0.0
        && (0.0..=1.0).contains(&row.score)
}

fn canonical_number(value: f64) -> bool {
    value.is_finite() && !(value == 0.0 && value.is_sign_negative())
}

fn same_number(left: f64, right: f64) -> bool {
    canonical_number(left) && canonical_number(right) && left.to_bits() == right.to_bits()
}

fn normalize_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

fn annualized_volatility(prices: &[f64]) -> f64 {
    let returns = prices
        .windows(2)
        .map(|pair| (pair[1] / pair[0]).ln())
        .collect::<Vec<_>>();
    let mean = returns.iter().sum::<f64>() / returns.len() as f64;
    let variance = returns
        .iter()
        .map(|value| (value - mean).powi(2))
        .sum::<f64>()
        / returns.len() as f64;
    variance.sqrt() * 252.0_f64.sqrt()
}

fn drawdown(prices: &[f64]) -> f64 {
    let mut peak = prices[0];
    prices.iter().fold(0.0_f64, |worst, price| {
        peak = peak.max(*price);
        worst.min(*price / peak - 1.0)
    })
}

fn percentile(values: &[f64], position: usize) -> f64 {
    values
        .iter()
        .filter(|value| **value <= values[position])
        .count() as f64
        / values.len() as f64
}

fn condition(row: &StockV2SignalRow) -> ResearchCondition {
    if row.return_20 >= BULLISH_RETURN_20_MIN
        && row.sma_20 >= row.sma_60
        && row.volatility_120 <= BULLISH_VOLATILITY_120_MAX
    {
        ResearchCondition::Bullish
    } else if row.return_20 <= BEARISH_RETURN_20_MAX
        || (row.sma_20 < row.sma_60 && row.max_drawdown_120 <= BEARISH_DRAWDOWN_MAX)
    {
        ResearchCondition::Bearish
    } else {
        ResearchCondition::Neutral
    }
}

fn canonical_hash(value: &str) -> bool {
    value
        .strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Price;

    const AS_OF: &str = "2026-08-31";

    fn as_of() -> TradingDate {
        TradingDate::parse(AS_OF).unwrap()
    }

    fn instrument(symbol: &str) -> InstrumentId {
        InstrumentId::parse(&format!("{symbol}.KRX")).unwrap()
    }

    fn bar(instrument_id: &InstrumentId, date: TradingDate, close: i64, volume: u64) -> DailyBar {
        let price = Price::from_krw_int(close).unwrap();
        DailyBar {
            instrument_id: instrument_id.clone(),
            trading_date: date,
            open: price,
            high: price,
            low: price,
            close: price,
            adj_close: price,
            volume,
            trading_value: None,
        }
    }

    fn input_from_closes(symbol: &str, closes: &[i64], end: TradingDate) -> StockV2AdmittedInput {
        let instrument_id = instrument(symbol);
        let start = end.checked_add_days(-((closes.len() - 1) as i64)).unwrap();
        let bars = closes
            .iter()
            .enumerate()
            .map(|(offset, close)| {
                let date = start.checked_add_days(offset as i64).unwrap();
                bar(&instrument_id, date, *close, 1_000)
            })
            .collect();
        StockV2AdmittedInput {
            instrument_id,
            active: true,
            state: StockMembershipState::Ready,
            isolated_from_signals: false,
            generation: 1,
            bars,
        }
    }

    fn linear_input(
        symbol: &str,
        count: usize,
        base: i64,
        slope: i64,
        end: TradingDate,
    ) -> StockV2AdmittedInput {
        let closes = (0..count)
            .map(|offset| base + offset as i64 * slope)
            .collect::<Vec<_>>();
        input_from_closes(symbol, &closes, end)
    }

    fn input(symbol: &str, count: usize, slope: i64) -> StockV2AdmittedInput {
        linear_input(symbol, count, 100, slope, as_of())
    }

    fn ids(snapshot: &StockV2SignalSnapshot) -> Vec<String> {
        snapshot
            .rows
            .iter()
            .map(|row| row.instrument_id.to_string())
            .collect()
    }

    fn approx(left: f64, right: f64) {
        assert!(
            (left - right).abs() <= 1.0e-12,
            "{left} != {right} (delta {})",
            (left - right).abs()
        );
    }

    #[test]
    fn numeric_bounds_and_zero_volume_are_enforced() {
        let flat = input("000001", 121, 0);
        let snapshot = StockV2SignalSnapshot::compute(&[flat], as_of()).unwrap();
        let row = &snapshot.rows[0];
        assert_eq!(row.return_20, 0.0);
        assert_eq!(row.return_60, 0.0);
        assert_eq!(row.return_120, 0.0);
        assert_eq!(row.volatility_20, 0.0);
        assert_eq!(row.volatility_60, 0.0);
        assert_eq!(row.volatility_120, 0.0);
        assert_eq!(row.max_drawdown_120, 0.0);
        assert_eq!(row.sma_20, 100.0);
        assert_eq!(row.sma_60, 100.0);
        assert_eq!(row.trend_20_60, 0.0);
        assert_eq!(row.average_volume_20, 1_000.0);
        assert_eq!(row.volume_ratio_20_60, 1.0);
        assert_eq!(row.average_trading_value_20, 100_000.0);
        assert_eq!(row.score, 1.0);
        assert_eq!(row.rank, 1);
        assert_eq!(row.condition, ResearchCondition::Neutral);
        assert!(canonical_row(row));

        let mut zero_volume = input("000002", 121, 1);
        for bar in &mut zero_volume.bars {
            bar.volume = 0;
        }
        assert_eq!(
            StockV2SignalSnapshot::compute(&[zero_volume], as_of()),
            Err(StockV2Error::NumericInvalid)
        );
    }

    #[test]
    fn factors_match_reference_formulas() {
        let snapshot = StockV2SignalSnapshot::compute(&[input("001000", 121, 1)], as_of()).unwrap();
        let row = &snapshot.rows[0];
        approx(row.return_20, 220.0 / 200.0 - 1.0);
        approx(row.return_60, 220.0 / 160.0 - 1.0);
        approx(row.return_120, 220.0 / 100.0 - 1.0);
        approx(row.sma_20, 210.5);
        approx(row.sma_60, 190.5);
        approx(row.trend_20_60, 210.5 / 190.5 - 1.0);
        assert_eq!(row.average_volume_20, 1_000.0);
        approx(row.volume_ratio_20_60, 1.0);
        approx(row.average_trading_value_20, 210.5 * 1_000.0);
        assert_eq!(row.max_drawdown_120, 0.0);
        assert!(row.volatility_20 > 0.0);
        assert!(row.volatility_60 > 0.0);
        assert!(row.volatility_120 > 0.0);
        assert_eq!(row.condition, ResearchCondition::Bullish);
        snapshot.verify().unwrap();
    }

    #[test]
    fn exact_121_is_eligible_and_120_is_typed_insufficient_history() {
        let eligible = StockV2SignalSnapshot::compute(&[input("000003", 121, 1)], as_of()).unwrap();
        assert_eq!(eligible.rows.len(), 1);
        assert!(eligible.exclusions.is_empty());

        let insufficient =
            StockV2SignalSnapshot::compute(&[input("000004", 120, 1)], as_of()).unwrap();
        assert!(insufficient.rows.is_empty());
        assert_eq!(
            insufficient.exclusions,
            vec![StockV2Exclusion {
                instrument_id: instrument("000004"),
                reason: StockV2ExclusionReason::InsufficientHistory,
            }]
        );
        assert_eq!(
            insufficient.universe_sha256,
            UniverseHash::from_active_ready(std::iter::empty::<&InstrumentId>()).unwrap()
        );
    }

    #[test]
    fn missing_exact_as_of_is_stale_and_exclusions_do_not_affect_hashes() {
        let stale_end = as_of().checked_add_days(-1).unwrap();
        let stale = linear_input("000005", 121, 100, 1, stale_end);
        let mut not_ready = input("000006", 121, 100);
        not_ready.state = StockMembershipState::Backfilling;

        let stale_only =
            StockV2SignalSnapshot::compute(std::slice::from_ref(&stale), as_of()).unwrap();
        let with_not_ready = StockV2SignalSnapshot::compute(&[stale, not_ready], as_of()).unwrap();
        assert!(with_not_ready.rows.is_empty());
        assert_eq!(
            with_not_ready.universe_sha256,
            UniverseHash::from_active_ready(std::iter::empty::<&InstrumentId>()).unwrap()
        );
        assert_eq!(
            with_not_ready.exclusions,
            vec![
                StockV2Exclusion {
                    instrument_id: instrument("000005"),
                    reason: StockV2ExclusionReason::Stale,
                },
                StockV2Exclusion {
                    instrument_id: instrument("000006"),
                    reason: StockV2ExclusionReason::NotReady,
                },
            ]
        );
        assert_eq!(
            stale_only.canonical_bytes().unwrap(),
            with_not_ready.canonical_bytes().unwrap()
        );
        assert_eq!(stale_only.content_sha256, with_not_ready.content_sha256);
    }

    #[test]
    fn isolated_stock_does_not_block_or_perturb_ready_rows() {
        let ready = input("000300", 121, 1);
        let mut isolated = input("000301", 121, 5);
        isolated.isolated_from_signals = true;

        let ready_only =
            StockV2SignalSnapshot::compute(std::slice::from_ref(&ready), as_of()).unwrap();
        let with_isolated =
            StockV2SignalSnapshot::compute(&[ready.clone(), isolated.clone()], as_of()).unwrap();

        assert_eq!(with_isolated.rows.len(), 1);
        assert_eq!(with_isolated.rows[0].instrument_id, ready.instrument_id);
        assert_eq!(
            with_isolated.exclusions,
            vec![StockV2Exclusion {
                instrument_id: isolated.instrument_id,
                reason: StockV2ExclusionReason::Isolated,
            }]
        );
        assert_eq!(with_isolated.rows, ready_only.rows);
        assert_eq!(
            with_isolated.canonical_bytes().unwrap(),
            ready_only.canonical_bytes().unwrap()
        );
        assert_eq!(with_isolated.content_sha256, ready_only.content_sha256);
        assert_eq!(with_isolated.universe_sha256, ready_only.universe_sha256);
        with_isolated.verify().unwrap();
    }

    #[test]
    fn exclusion_reasons_are_typed_and_sorted() {
        let mut inactive = input("000500", 121, 1);
        inactive.active = false;
        let mut not_ready = input("000501", 121, 1);
        not_ready.state = StockMembershipState::Requested;
        let mut isolated = input("000502", 121, 1);
        isolated.isolated_from_signals = true;
        let stale = linear_input("000503", 121, 100, 1, as_of().checked_add_days(-2).unwrap());
        let insufficient = input("000504", 120, 1);
        let included = input("000505", 121, 1);

        let snapshot = StockV2SignalSnapshot::compute(
            &[insufficient, included, stale, isolated, not_ready, inactive],
            as_of(),
        )
        .unwrap();

        assert_eq!(ids(&snapshot), vec!["000505.KRX"]);
        assert_eq!(snapshot.rows[0].rank, 1);
        assert_eq!(
            snapshot
                .exclusions
                .iter()
                .map(|exclusion| (exclusion.instrument_id.to_string(), exclusion.reason))
                .collect::<Vec<_>>(),
            vec![
                ("000500.KRX".to_owned(), StockV2ExclusionReason::Inactive),
                ("000501.KRX".to_owned(), StockV2ExclusionReason::NotReady),
                ("000502.KRX".to_owned(), StockV2ExclusionReason::Isolated),
                ("000503.KRX".to_owned(), StockV2ExclusionReason::Stale),
                (
                    "000504.KRX".to_owned(),
                    StockV2ExclusionReason::InsufficientHistory
                ),
            ]
        );
        snapshot.verify().unwrap();
    }

    #[test]
    fn active_ready_cardinality_is_dynamic_from_one_to_one_hundred() {
        for count in [1usize, 2, 31, 100] {
            let inputs = (0..count)
                .map(|index| input(&format!("{:06}", index + 10), 121, (index + 1) as i64))
                .collect::<Vec<_>>();
            let snapshot = StockV2SignalSnapshot::compute(&inputs, as_of())
                .unwrap_or_else(|error| panic!("count {count}: {error:?}"));
            assert_eq!(snapshot.rows.len(), count);
            assert_eq!(
                snapshot.rows.iter().map(|row| row.rank).collect::<Vec<_>>(),
                (1..=count).collect::<Vec<_>>()
            );
            assert_eq!(
                snapshot.universe_sha256,
                UniverseHash::from_active_ready(snapshot.rows.iter().map(|row| &row.instrument_id))
                    .unwrap()
            );
            snapshot.verify().unwrap();
        }
    }

    #[test]
    fn permutation_is_byte_and_hash_idempotent() {
        let inputs = (0..4)
            .map(|index| input(&format!("{:06}", index + 20), 121, (index + 1) as i64))
            .collect::<Vec<_>>();
        let first = StockV2SignalSnapshot::compute(&inputs, as_of()).unwrap();
        let mut shuffled = inputs.clone();
        shuffled.reverse();
        let second = StockV2SignalSnapshot::compute(&shuffled, as_of()).unwrap();
        assert_eq!(
            first.canonical_bytes().unwrap(),
            second.canonical_bytes().unwrap()
        );
        assert_eq!(first.content_sha256, second.content_sha256);
        assert_eq!(ids(&first), ids(&second));
    }

    #[test]
    fn equal_scores_are_tied_by_canonical_instrument_id() {
        let inputs = vec![
            input("000032", 121, 1),
            input("000030", 121, 1),
            input("000031", 121, 1),
        ];
        let snapshot = StockV2SignalSnapshot::compute(&inputs, as_of()).unwrap();
        assert_eq!(
            ids(&snapshot),
            vec!["000030.KRX", "000031.KRX", "000032.KRX"]
        );
        assert_eq!(
            snapshot
                .rows
                .iter()
                .map(|row| row.score)
                .collect::<Vec<_>>(),
            vec![1.0; 3]
        );
        assert_eq!(
            snapshot.rows.iter().map(|row| row.rank).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn scores_follow_weighted_percentile_ranking() {
        let low = input("000040", 121, 1);
        let high = input("000041", 121, 2);
        let snapshot = StockV2SignalSnapshot::compute(&[low, high], as_of()).unwrap();
        assert_eq!(ids(&snapshot), vec!["000041.KRX", "000040.KRX"]);
        approx(snapshot.rows[0].score, 1.0);
        approx(snapshot.rows[1].score, 0.575);
        assert_eq!(snapshot.rows[0].rank, 1);
        assert_eq!(snapshot.rows[1].rank, 2);

        let removed = StockV2SignalSnapshot::compute(&[input("000040", 121, 1)], as_of()).unwrap();
        assert_eq!(ids(&removed), vec!["000040.KRX"]);
        assert_eq!(removed.rows[0].rank, 1);
        approx(removed.rows[0].score, 1.0);
        assert_ne!(snapshot.content_sha256, removed.content_sha256);
    }

    #[test]
    fn conditions_cover_bullish_neutral_and_bearish_branches() {
        // Bullish: return_20 >= 0.02, sma_20 >= sma_60, volatility_120 <= 0.45.
        let bullish = input("000101", 121, 1);

        // Neutral: flat prices.
        let neutral = input("000104", 121, 0);

        // Bearish via return_20 <= -0.02 with shallow drawdown (-0.03).
        let mut shallow_decline = vec![100i64; 111];
        shallow_decline.extend_from_slice(&[99, 99, 99, 98, 98, 98, 97, 97, 97, 97]);
        let bearish_momentum = input_from_closes("000102", &shallow_decline, as_of());

        // Bearish via sma_20 < sma_60 and drawdown <= -0.15 while
        // return_20 stays above -0.02.
        let mut drawdown_series = vec![100i64; 61];
        for offset in 61..=80 {
            drawdown_series.push(100 - (((offset - 60) * 16) / 20));
        }
        drawdown_series.extend(std::iter::repeat(84i64).take(20));
        for offset in 101..=120 {
            drawdown_series.push(84 + (((offset - 100) * 6) / 20));
        }
        assert_eq!(drawdown_series.len(), 121);
        let bearish_drawdown = input_from_closes("000103", &drawdown_series, as_of());

        let snapshot = StockV2SignalSnapshot::compute(
            &[bullish, bearish_momentum, bearish_drawdown, neutral],
            as_of(),
        )
        .unwrap();

        let condition_for = |symbol: &str| {
            snapshot
                .rows
                .iter()
                .find(|row| row.instrument_id == instrument(symbol))
                .unwrap()
                .condition
        };
        assert_eq!(condition_for("000101"), ResearchCondition::Bullish);
        assert_eq!(condition_for("000102"), ResearchCondition::Bearish);
        assert_eq!(condition_for("000103"), ResearchCondition::Bearish);
        assert_eq!(condition_for("000104"), ResearchCondition::Neutral);

        let drawdown_row = snapshot
            .rows
            .iter()
            .find(|row| row.instrument_id == instrument("000103"))
            .unwrap();
        assert!(drawdown_row.return_20 > BEARISH_RETURN_20_MAX);
        assert!(drawdown_row.sma_20 < drawdown_row.sma_60);
        assert!(drawdown_row.max_drawdown_120 <= BEARISH_DRAWDOWN_MAX);
        snapshot.verify().unwrap();
    }

    #[test]
    fn future_observations_do_not_change_as_of_snapshot() {
        let baseline = input("000060", 121, 1);
        let future = linear_input("000060", 126, 100, 1, as_of().checked_add_days(5).unwrap());
        let baseline_snapshot =
            StockV2SignalSnapshot::compute(std::slice::from_ref(&baseline), as_of()).unwrap();
        let future_snapshot =
            StockV2SignalSnapshot::compute(std::slice::from_ref(&future), as_of()).unwrap();
        assert_eq!(
            baseline_snapshot.canonical_bytes().unwrap(),
            future_snapshot.canonical_bytes().unwrap()
        );
        assert_eq!(
            baseline_snapshot.content_sha256,
            future_snapshot.content_sha256
        );
        assert_eq!(
            baseline_snapshot.rows[0].return_120,
            future_snapshot.rows[0].return_120
        );
        assert_eq!(
            baseline_snapshot.rows[0].score,
            future_snapshot.rows[0].score
        );
    }

    #[test]
    fn invalid_inputs_are_rejected() {
        let duplicate = input("000050", 121, 1);
        assert_eq!(
            StockV2SignalSnapshot::compute(&[duplicate.clone(), duplicate], as_of()),
            Err(StockV2Error::DuplicateInstrument)
        );

        let mut bad_generation = input("000051", 121, 1);
        bad_generation.generation = 0;
        assert_eq!(
            StockV2SignalSnapshot::compute(&[bad_generation], as_of()),
            Err(StockV2Error::InvalidGeneration)
        );

        let mut unsorted = input("000052", 121, 1);
        unsorted.bars.swap(10, 11);
        assert_eq!(
            StockV2SignalSnapshot::compute(&[unsorted], as_of()),
            Err(StockV2Error::UnsortedBars)
        );

        let mut duplicate_date = input("000053", 121, 1);
        duplicate_date.bars[5].trading_date = duplicate_date.bars[4].trading_date;
        assert_eq!(
            StockV2SignalSnapshot::compute(&[duplicate_date], as_of()),
            Err(StockV2Error::UnsortedBars)
        );
    }

    #[test]
    fn hash_verification_and_serde_round_trip() {
        for inputs in [
            vec![input("000080", 121, 1)],
            vec![input("000070", 121, 1), input("000071", 121, 2)],
        ] {
            let snapshot = StockV2SignalSnapshot::compute(&inputs, as_of()).unwrap();
            let bytes = snapshot.canonical_bytes().unwrap();
            let parsed: StockV2SignalSnapshot = serde_json::from_slice(&bytes).unwrap();
            assert!(parsed.exclusions.is_empty());
            assert_eq!(parsed.canonical_bytes().unwrap(), bytes);
            parsed.verify().unwrap();

            let mut changed_hash = snapshot.clone();
            changed_hash.content_sha256 = ContentHash::from_bytes(b"tampered");
            assert_eq!(changed_hash.verify(), Err(StockV2Error::HashMismatch));

            let mut changed_number = snapshot.clone();
            let volume = &mut changed_number.rows[0].average_volume_20;
            *volume = f64::from_bits(volume.to_bits() + 1);
            assert_eq!(changed_number.verify(), Err(StockV2Error::HashMismatch));

            let mut changed_condition = snapshot.clone();
            changed_condition.rows[0].condition = match changed_condition.rows[0].condition {
                ResearchCondition::Bullish => ResearchCondition::Bearish,
                ResearchCondition::Neutral => ResearchCondition::Bullish,
                ResearchCondition::Bearish => ResearchCondition::Neutral,
            };
            changed_condition.content_sha256 = changed_condition.compute_hash().unwrap();
            assert_eq!(
                changed_condition.verify(),
                Err(StockV2Error::CanonicalizationFailed)
            );

            let mut changed_structure = snapshot.clone();
            changed_structure.owner_only = false;
            changed_structure.content_sha256 = changed_structure.compute_hash().unwrap();
            assert_eq!(
                changed_structure.verify(),
                Err(StockV2Error::CanonicalizationFailed)
            );
        }
    }

    #[test]
    fn verify_rejects_unsorted_ranks_and_overlapping_exclusions() {
        let snapshot = StockV2SignalSnapshot::compute(
            &[input("000090", 121, 1), input("000091", 121, 2)],
            as_of(),
        )
        .unwrap();

        let mut swapped = snapshot.clone();
        swapped.rows.swap(0, 1);
        assert_eq!(swapped.verify(), Err(StockV2Error::CanonicalizationFailed));

        let mut overlap = snapshot.clone();
        overlap.exclusions = vec![StockV2Exclusion {
            instrument_id: instrument("000090"),
            reason: StockV2ExclusionReason::Isolated,
        }];
        overlap.content_sha256 = overlap.compute_hash().unwrap();
        assert_eq!(overlap.verify(), Err(StockV2Error::CanonicalizationFailed));

        let mut unsorted_exclusions = snapshot.clone();
        unsorted_exclusions.exclusions = vec![
            StockV2Exclusion {
                instrument_id: instrument("000093"),
                reason: StockV2ExclusionReason::Isolated,
            },
            StockV2Exclusion {
                instrument_id: instrument("000092"),
                reason: StockV2ExclusionReason::Inactive,
            },
        ];
        unsorted_exclusions.content_sha256 = unsorted_exclusions.compute_hash().unwrap();
        assert_eq!(
            unsorted_exclusions.verify(),
            Err(StockV2Error::CanonicalizationFailed)
        );
    }
}
