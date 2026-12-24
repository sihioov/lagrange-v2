//! Strategy plugin registry, instrument catalog, tax metadata, and external
//! signal validation contract (`PR-1A`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use chrono::Datelike;
use serde_json::Value;
use thiserror::Error;

use crate::domain::{
    ContentHash, DailyBar, DomainError, InstrumentId, KR_ETF_CORE_INSTRUMENTS, TradingDate,
    WEIGHT_SCALE_PPM, WeightPpm,
};
use crate::etf11::{
    ETF11_STRATEGY_VERSION, Etf11Error, Etf11Panel, Etf11StrategyId, Etf11TargetItem,
    Etf11TargetSnapshot, Reason, ReasonCode, compute_etf11_target,
};
use crate::execution::{SignalTargetInput, reject_forbidden_credential_keys};
use crate::global_daa::{
    GlobalDaaStrategyId, GlobalDaaStrategyPlugin, global_daa_strategy_definitions,
};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RegistryError {
    #[error("unknown strategy: {0}")]
    UnknownStrategy(String),
    #[error("strategy is not a rust builtin: {0}")]
    NotRustBuiltin(String),
    #[error("strategy is not an external signal strategy")]
    NotExternalSignal,
    #[error("strategy status is not collectible")]
    NotCollectible,
    #[error("invalid strategy panel: {0}")]
    InvalidPanel(&'static str),
    #[error("missing risk-free benchmark bars")]
    MissingBenchmark,
    #[error("no ready strategies to compare")]
    NoReadyStrategies,
    #[error("common date range is empty")]
    EmptyCommonRange,
    #[error("strategy comparison supports at most {max} strategies")]
    TooManyStrategies { max: usize },
    #[error("strategy universe mismatch for {strategy_id}")]
    UniverseMismatch { strategy_id: String },
    #[error("invalid external signal: {0}")]
    InvalidExternalSignal(String),
    #[error("external signal target snapshot hash mismatch")]
    HashMismatch,
    #[error("invalid registry value: {0}")]
    InvalidValue(String),
    #[error("domain error: {0}")]
    Domain(#[from] DomainError),
    #[error("ETF11 error: {0}")]
    Etf11(#[from] Etf11Error),
    #[error("ledger error: {0}")]
    Ledger(#[from] crate::ledger::LedgerError),
    #[error("execution error: {0}")]
    Execution(#[from] crate::execution::ExecutionError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AssetClass {
    KrEquityEtf,
    GlobalEquityEtf,
    BondEtf,
    CommodityEtf,
    FxEtf,
    CashEquivEtf,
    KrCommonStock,
}

impl AssetClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::KrEquityEtf => "KR_EQUITY_ETF",
            Self::GlobalEquityEtf => "GLOBAL_EQUITY_ETF",
            Self::BondEtf => "BOND_ETF",
            Self::CommodityEtf => "COMMODITY_ETF",
            Self::FxEtf => "FX_ETF",
            Self::CashEquivEtf => "CASH_EQUIV_ETF",
            Self::KrCommonStock => "KR_COMMON_STOCK",
        }
    }
}

impl fmt::Display for AssetClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AssetClass {
    type Err = RegistryError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "KR_EQUITY_ETF" => Ok(Self::KrEquityEtf),
            "GLOBAL_EQUITY_ETF" => Ok(Self::GlobalEquityEtf),
            "BOND_ETF" => Ok(Self::BondEtf),
            "COMMODITY_ETF" => Ok(Self::CommodityEtf),
            "FX_ETF" => Ok(Self::FxEtf),
            "CASH_EQUIV_ETF" => Ok(Self::CashEquivEtf),
            "KR_COMMON_STOCK" => Ok(Self::KrCommonStock),
            _ => Err(RegistryError::InvalidValue(format!(
                "invalid AssetClass: {s}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TaxClass {
    ExemptDomesticEquityEtf,
    TaxableNonEquityEtf,
    KrCommonStock,
}

impl TaxClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExemptDomesticEquityEtf => "EXEMPT_DOMESTIC_EQUITY_ETF",
            Self::TaxableNonEquityEtf => "TAXABLE_NON_EQUITY_ETF",
            Self::KrCommonStock => "KR_COMMON_STOCK",
        }
    }
}

impl fmt::Display for TaxClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaxClass {
    type Err = RegistryError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "EXEMPT_DOMESTIC_EQUITY_ETF" => Ok(Self::ExemptDomesticEquityEtf),
            "TAXABLE_NON_EQUITY_ETF" => Ok(Self::TaxableNonEquityEtf),
            "KR_COMMON_STOCK" => Ok(Self::KrCommonStock),
            _ => Err(RegistryError::InvalidValue(format!(
                "invalid TaxClass: {s}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ReturnBasis {
    PriceReturnOnly,
    TrEtf,
    UnadjustedScreeningOnly,
}

impl ReturnBasis {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PriceReturnOnly => "PRICE_RETURN_ONLY",
            Self::TrEtf => "TR_ETF",
            Self::UnadjustedScreeningOnly => "UNADJUSTED_SCREENING_ONLY",
        }
    }
}

impl fmt::Display for ReturnBasis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReturnBasis {
    type Err = RegistryError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "PRICE_RETURN_ONLY" => Ok(Self::PriceReturnOnly),
            "TR_ETF" => Ok(Self::TrEtf),
            "UNADJUSTED_SCREENING_ONLY" => Ok(Self::UnadjustedScreeningOnly),
            _ => Err(RegistryError::InvalidValue(format!(
                "invalid ReturnBasis: {s}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DataSourceKind {
    KisReadDailyKsd,
    KisPlusOpendart,
}

impl DataSourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::KisReadDailyKsd => "KIS_READ_DAILY_KSD",
            Self::KisPlusOpendart => "KIS_PLUS_OPENDART",
        }
    }
}

impl fmt::Display for DataSourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DataSourceKind {
    type Err = RegistryError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "KIS_READ_DAILY_KSD" => Ok(Self::KisReadDailyKsd),
            "KIS_PLUS_OPENDART" => Ok(Self::KisPlusOpendart),
            _ => Err(RegistryError::InvalidValue(format!(
                "invalid DataSourceKind: {s}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StrategyEngineKind {
    RustBuiltin,
    ExternalSignal,
}

impl StrategyEngineKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RustBuiltin => "RUST_BUILTIN",
            Self::ExternalSignal => "EXTERNAL_SIGNAL",
        }
    }
}

impl fmt::Display for StrategyEngineKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StrategyEngineKind {
    type Err = RegistryError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "RUST_BUILTIN" => Ok(Self::RustBuiltin),
            "EXTERNAL_SIGNAL" => Ok(Self::ExternalSignal),
            _ => Err(RegistryError::InvalidValue(format!(
                "invalid StrategyEngineKind: {s}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StrategyFamily {
    Etf11Baseline,
    GlobalDaaEtf,
    FundamentalFactor,
    AiSignal,
}

impl StrategyFamily {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Etf11Baseline => "ETF11_BASELINE",
            Self::GlobalDaaEtf => "GLOBAL_DAA_ETF",
            Self::FundamentalFactor => "FUNDAMENTAL_FACTOR",
            Self::AiSignal => "AI_SIGNAL",
        }
    }
}

impl fmt::Display for StrategyFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StrategyFamily {
    type Err = RegistryError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ETF11_BASELINE" => Ok(Self::Etf11Baseline),
            "GLOBAL_DAA_ETF" => Ok(Self::GlobalDaaEtf),
            "FUNDAMENTAL_FACTOR" => Ok(Self::FundamentalFactor),
            "AI_SIGNAL" => Ok(Self::AiSignal),
            _ => Err(RegistryError::InvalidValue(format!(
                "invalid StrategyFamily: {s}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RebalanceCadence {
    MonthlyLastBday,
    WeeklyLastBday,
    DailySignalChange,
    ManualOnly,
}

impl RebalanceCadence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MonthlyLastBday => "MONTHLY_LAST_BDAY",
            Self::WeeklyLastBday => "WEEKLY_LAST_BDAY",
            Self::DailySignalChange => "DAILY_SIGNAL_CHANGE",
            Self::ManualOnly => "MANUAL_ONLY",
        }
    }
}

impl fmt::Display for RebalanceCadence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RebalanceCadence {
    type Err = RegistryError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "MONTHLY_LAST_BDAY" => Ok(Self::MonthlyLastBday),
            "WEEKLY_LAST_BDAY" => Ok(Self::WeeklyLastBday),
            "DAILY_SIGNAL_CHANGE" => Ok(Self::DailySignalChange),
            "MANUAL_ONLY" => Ok(Self::ManualOnly),
            _ => Err(RegistryError::InvalidValue(format!(
                "invalid RebalanceCadence: {s}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StrategyStatus {
    Research,
    Shadow,
    VtsEligible,
    LiveEligible,
    Deprecated,
}

impl StrategyStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Research => "RESEARCH",
            Self::Shadow => "SHADOW",
            Self::VtsEligible => "VTS_ELIGIBLE",
            Self::LiveEligible => "LIVE_ELIGIBLE",
            Self::Deprecated => "DEPRECATED",
        }
    }

    pub const fn is_collectible(self) -> bool {
        matches!(self, Self::Shadow | Self::VtsEligible | Self::LiveEligible)
    }

    pub const fn is_vts_bindable(self) -> bool {
        matches!(self, Self::VtsEligible | Self::LiveEligible)
    }

    pub const fn is_live_bindable(self) -> bool {
        matches!(self, Self::LiveEligible)
    }
}

impl fmt::Display for StrategyStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StrategyStatus {
    type Err = RegistryError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "RESEARCH" => Ok(Self::Research),
            "SHADOW" => Ok(Self::Shadow),
            "VTS_ELIGIBLE" => Ok(Self::VtsEligible),
            "LIVE_ELIGIBLE" => Ok(Self::LiveEligible),
            "DEPRECATED" => Ok(Self::Deprecated),
            _ => Err(RegistryError::InvalidValue(format!(
                "invalid StrategyStatus: {s}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SignalSource {
    RuleEngine,
    ExternalSignal,
    AiProposal,
}

impl SignalSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RuleEngine => "RULE_ENGINE",
            Self::ExternalSignal => "EXTERNAL_SIGNAL",
            Self::AiProposal => "AI_PROPOSAL",
        }
    }
}

impl fmt::Display for SignalSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SignalSource {
    type Err = RegistryError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "RULE_ENGINE" => Ok(Self::RuleEngine),
            "EXTERNAL_SIGNAL" => Ok(Self::ExternalSignal),
            "AI_PROPOSAL" => Ok(Self::AiProposal),
            _ => Err(RegistryError::InvalidValue(format!(
                "invalid SignalSource: {s}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstrumentSpec {
    pub instrument_id: InstrumentId,
    pub display_name: String,
    pub asset_class: AssetClass,
    pub tax_class: TaxClass,
    pub return_basis: ReturnBasis,
    pub data_source: DataSourceKind,
    pub is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyDefinition {
    pub strategy_id: String,
    pub engine_kind: StrategyEngineKind,
    pub strategy_family: StrategyFamily,
    pub strategy_version: String,
    pub display_name_ko: String,
    pub display_name_en: String,
    pub status: StrategyStatus,
    pub rebalance_cadence: RebalanceCadence,
    pub allowed_universe: Vec<InstrumentId>,
    pub max_active_positions: u16,
    pub max_single_weight_ppm: u32,
    pub min_recommended_nav_krw: i64,
    pub return_basis: ReturnBasis,
}

impl StrategyDefinition {
    /// SHA-256 over the canonical JSON array of sorted, de-duplicated canonical
    /// `instrument_id` strings (for example `["069500.KRX",...]`).
    pub fn allowed_universe_sha256(&self) -> ContentHash {
        let mut symbols: Vec<String> = self
            .allowed_universe
            .iter()
            .map(InstrumentId::canonical)
            .collect();
        symbols.sort();
        symbols.dedup();
        let bytes = serde_json::to_vec(&symbols)
            .expect("serializing a vector of canonical instrument ids cannot fail");
        ContentHash::from_bytes(&bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyPanel {
    pub bars: BTreeMap<InstrumentId, Vec<DailyBar>>,
}

impl StrategyPanel {
    pub fn new(bars: BTreeMap<InstrumentId, Vec<DailyBar>>) -> Result<Self, RegistryError> {
        let panel = Self { bars };
        panel.validate()?;
        Ok(panel)
    }

    pub fn bars(&self) -> &BTreeMap<InstrumentId, Vec<DailyBar>> {
        &self.bars
    }

    pub fn validate(&self) -> Result<(), RegistryError> {
        for (instrument, series) in &self.bars {
            for (index, bar) in series.iter().enumerate() {
                if bar.instrument_id != *instrument {
                    return Err(RegistryError::InvalidPanel(
                        "bar instrument does not match its series key",
                    ));
                }
                if index > 0 && !(series[index - 1].trading_date < bar.trading_date) {
                    return Err(RegistryError::InvalidPanel(
                        "bars must be strictly sorted by trading date",
                    ));
                }
            }
        }
        Ok(())
    }
}

pub type StrategyTargetSnapshot = Etf11TargetSnapshot;
pub type StrategyTargetItem = Etf11TargetItem;

pub trait StrategyPlugin: Send + Sync {
    fn definition(&self) -> &StrategyDefinition;
    fn compute_target(
        &self,
        panel: &StrategyPanel,
        as_of: TradingDate,
    ) -> Result<StrategyTargetSnapshot, RegistryError>;
}

struct Etf11StrategyPlugin {
    strategy: Etf11StrategyId,
    definition: StrategyDefinition,
}

impl StrategyPlugin for Etf11StrategyPlugin {
    fn definition(&self) -> &StrategyDefinition {
        &self.definition
    }

    fn compute_target(
        &self,
        panel: &StrategyPanel,
        as_of: TradingDate,
    ) -> Result<StrategyTargetSnapshot, RegistryError> {
        panel.validate()?;
        let mut subset = BTreeMap::new();
        for canonical in KR_ETF_CORE_INSTRUMENTS {
            let instrument = InstrumentId::parse(canonical)?;
            if let Some(series) = panel.bars.get(&instrument) {
                subset.insert(instrument, series.clone());
            }
        }
        let etf11_panel = Etf11Panel::new(subset)?;
        Ok(compute_etf11_target(self.strategy, &etf11_panel, as_of)?)
    }
}

pub struct StrategyRegistry {
    plugins: BTreeMap<String, Box<dyn StrategyPlugin>>,
}

impl StrategyRegistry {
    pub fn new() -> Self {
        Self {
            plugins: BTreeMap::new(),
        }
    }

    pub fn builtin() -> Self {
        let mut registry = Self::new();
        for definition in builtin_strategy_definitions() {
            if let Ok(strategy) = Etf11StrategyId::from_str(&definition.strategy_id) {
                registry.register(Box::new(Etf11StrategyPlugin {
                    strategy,
                    definition,
                }));
            } else if let Ok(strategy) = GlobalDaaStrategyId::from_str(&definition.strategy_id) {
                registry.register(Box::new(GlobalDaaStrategyPlugin::new(strategy)));
            }
        }
        registry
    }

    pub fn register(&mut self, plugin: Box<dyn StrategyPlugin>) {
        let strategy_id = plugin.definition().strategy_id.clone();
        self.plugins.insert(strategy_id, plugin);
    }

    pub fn definition(&self, strategy_id: &str) -> Option<&StrategyDefinition> {
        self.plugins
            .get(strategy_id)
            .map(|plugin| plugin.definition())
    }

    pub fn definitions(&self) -> Vec<StrategyDefinition> {
        self.plugins
            .values()
            .map(|plugin| plugin.definition().clone())
            .collect()
    }

    pub fn compute_target(
        &self,
        strategy_id: &str,
        panel: &StrategyPanel,
        as_of: TradingDate,
    ) -> Result<StrategyTargetSnapshot, RegistryError> {
        let plugin = self
            .plugins
            .get(strategy_id)
            .ok_or_else(|| RegistryError::UnknownStrategy(strategy_id.to_owned()))?;
        if plugin.definition().engine_kind != StrategyEngineKind::RustBuiltin {
            return Err(RegistryError::NotRustBuiltin(strategy_id.to_owned()));
        }
        plugin.compute_target(panel, as_of)
    }
}

impl Default for StrategyRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedExternalSignal {
    pub strategy_id: String,
    pub strategy_version: String,
    pub as_of: TradingDate,
    pub cash_ppm: u32,
    pub signal_source: SignalSource,
    pub target_snapshot_sha256: ContentHash,
    pub snapshot: StrategyTargetSnapshot,
}

pub fn builtin_instrument_catalog() -> Vec<InstrumentSpec> {
    let entries = [
        (
            "069500.KRX",
            "KODEX 200",
            AssetClass::KrEquityEtf,
            TaxClass::ExemptDomesticEquityEtf,
        ),
        (
            "102110.KRX",
            "TIGER 200",
            AssetClass::KrEquityEtf,
            TaxClass::ExemptDomesticEquityEtf,
        ),
        (
            "114260.KRX",
            "KODEX 국고채3년",
            AssetClass::BondEtf,
            TaxClass::TaxableNonEquityEtf,
        ),
        (
            "132030.KRX",
            "KODEX 골드선물(H)",
            AssetClass::CommodityEtf,
            TaxClass::TaxableNonEquityEtf,
        ),
        (
            "133690.KRX",
            "TIGER 미국나스닥100",
            AssetClass::GlobalEquityEtf,
            TaxClass::TaxableNonEquityEtf,
        ),
        (
            "143850.KRX",
            "TIGER 미국S&P500선물(H)",
            AssetClass::GlobalEquityEtf,
            TaxClass::TaxableNonEquityEtf,
        ),
        (
            "148070.KRX",
            "KOSEF 국고채10년",
            AssetClass::BondEtf,
            TaxClass::TaxableNonEquityEtf,
        ),
        (
            "153130.KRX",
            "KODEX 단기채권",
            AssetClass::CashEquivEtf,
            TaxClass::TaxableNonEquityEtf,
        ),
        (
            "192090.KRX",
            "TIGER 차이나CSI300",
            AssetClass::GlobalEquityEtf,
            TaxClass::TaxableNonEquityEtf,
        ),
        (
            "195930.KRX",
            "TIGER 유로스탁스50(합성 H)",
            AssetClass::GlobalEquityEtf,
            TaxClass::TaxableNonEquityEtf,
        ),
        (
            "195980.KRX",
            "PLUS 신흥국MSCI(합성 H)",
            AssetClass::GlobalEquityEtf,
            TaxClass::TaxableNonEquityEtf,
        ),
        (
            "229200.KRX",
            "KODEX 코스닥150",
            AssetClass::KrEquityEtf,
            TaxClass::ExemptDomesticEquityEtf,
        ),
        (
            "261240.KRX",
            "KODEX 미국달러선물",
            AssetClass::FxEtf,
            TaxClass::TaxableNonEquityEtf,
        ),
        (
            "304660.KRX",
            "KODEX 미국30년국채울트라선물(H)",
            AssetClass::BondEtf,
            TaxClass::TaxableNonEquityEtf,
        ),
        (
            "305080.KRX",
            "TIGER 미국채10년선물",
            AssetClass::BondEtf,
            TaxClass::TaxableNonEquityEtf,
        ),
    ];
    entries
        .into_iter()
        .map(
            |(canonical, display_name, asset_class, tax_class)| InstrumentSpec {
                instrument_id: InstrumentId::parse(canonical)
                    .expect("static ETF11 instrument id must be valid"),
                display_name: display_name.to_owned(),
                asset_class,
                tax_class,
                return_basis: ReturnBasis::PriceReturnOnly,
                data_source: DataSourceKind::KisReadDailyKsd,
                is_active: true,
            },
        )
        .collect()
}

pub fn builtin_tax_classes() -> BTreeMap<InstrumentId, TaxClass> {
    builtin_instrument_catalog()
        .into_iter()
        .map(|spec| (spec.instrument_id, spec.tax_class))
        .collect()
}

fn etf11_universe() -> Vec<InstrumentId> {
    KR_ETF_CORE_INSTRUMENTS
        .iter()
        .map(|canonical| {
            InstrumentId::parse(canonical).expect("static ETF11 instrument id must be valid")
        })
        .collect()
}

pub fn builtin_strategy_definitions() -> Vec<StrategyDefinition> {
    let mut all = etf11_strategy_definitions();
    all.extend(global_daa_strategy_definitions());
    all
}

fn etf11_strategy_definitions() -> Vec<StrategyDefinition> {
    let definitions = [
        (
            Etf11StrategyId::BuyAndHold,
            "매수 후 보유",
            "Buy & Hold",
            RebalanceCadence::MonthlyLastBday,
            1u16,
            1_000_000u32,
        ),
        (
            Etf11StrategyId::InverseVolatility,
            "역변동성",
            "Inverse Volatility",
            RebalanceCadence::MonthlyLastBday,
            11u16,
            300_000u32,
        ),
        (
            Etf11StrategyId::TrendFollowing,
            "추세 추종",
            "Trend Following",
            RebalanceCadence::DailySignalChange,
            1u16,
            1_000_000u32,
        ),
        (
            Etf11StrategyId::RelativeMomentum,
            "상대 모멘텀",
            "Relative Momentum",
            RebalanceCadence::MonthlyLastBday,
            3u16,
            333_300u32,
        ),
        (
            Etf11StrategyId::DualMomentum,
            "듀얼 모멘텀",
            "Dual Momentum",
            RebalanceCadence::MonthlyLastBday,
            1u16,
            1_000_000u32,
        ),
        (
            Etf11StrategyId::EqualWeight,
            "동일가중 (비교선)",
            "Equal Weight (baseline)",
            RebalanceCadence::MonthlyLastBday,
            11u16,
            90_900u32,
        ),
    ];
    definitions
        .into_iter()
        .map(
            |(
                strategy,
                display_name_ko,
                display_name_en,
                rebalance_cadence,
                max_active_positions,
                max_single_weight_ppm,
            )| StrategyDefinition {
                strategy_id: strategy.as_str().to_owned(),
                engine_kind: StrategyEngineKind::RustBuiltin,
                strategy_family: StrategyFamily::Etf11Baseline,
                strategy_version: ETF11_STRATEGY_VERSION.to_owned(),
                display_name_ko: display_name_ko.to_owned(),
                display_name_en: display_name_en.to_owned(),
                status: StrategyStatus::VtsEligible,
                rebalance_cadence,
                allowed_universe: etf11_universe(),
                max_active_positions,
                max_single_weight_ppm,
                min_recommended_nav_krw: if max_active_positions <= 3 {
                    1_000_000
                } else {
                    5_000_000
                },
                return_basis: ReturnBasis::PriceReturnOnly,
            },
        )
        .collect()
}

pub fn compute_builtin_strategy_target(
    strategy_id: &str,
    panel: &StrategyPanel,
    as_of: TradingDate,
) -> Result<StrategyTargetSnapshot, RegistryError> {
    StrategyRegistry::builtin().compute_target(strategy_id, panel, as_of)
}

fn parse_reason_code(code: &str) -> Result<ReasonCode, RegistryError> {
    let parsed = match code {
        "SELECTED_TOP_N" => ReasonCode::SelectedTopN,
        "NOT_SELECTED_BEYOND_TOP_N" => ReasonCode::NotSelectedBeyondTopN,
        "EXCLUDED_MANDATORY_FACTOR_NULL" => ReasonCode::ExcludedMandatoryFactorNull,
        "ALL_CASH_NO_ELIGIBLE" => ReasonCode::AllCashNoEligible,
        "WEIGHT_CAPPED_AT_MAX" => ReasonCode::WeightCappedAtMax,
        "WEIGHT_ROUNDING_RESIDUE_TO_CASH" => ReasonCode::WeightRoundingResidueToCash,
        "CASH_FLOOR_APPLIED" => ReasonCode::CashFloorApplied,
        "BENCHMARK_HELD" => ReasonCode::BenchmarkHeld,
        "TREND_POSITIVE" => ReasonCode::TrendPositive,
        "TREND_NEGATIVE_CASH" => ReasonCode::TrendNegativeCash,
        "ABSOLUTE_MOMENTUM_PASSED" => ReasonCode::AbsoluteMomentumPassed,
        "DEFENSIVE_CASH_SELECTED" => ReasonCode::DefensiveCashSelected,
        "INVERSE_VOL_WEIGHTED" => ReasonCode::InverseVolWeighted,
        "NOT_SELECTED_BY_STRATEGY" => ReasonCode::NotSelectedByStrategy,
        _ => {
            return Err(RegistryError::InvalidExternalSignal(format!(
                "unknown reason code: {code}"
            )));
        }
    };
    Ok(parsed)
}

fn parse_param_value(value: &Value, field: &str) -> Result<String, RegistryError> {
    match value {
        Value::String(text) => Ok(text.clone()),
        Value::Number(number) => Ok(number.to_string()),
        Value::Bool(flag) => Ok(flag.to_string()),
        Value::Null => Ok(String::new()),
        _ => Err(RegistryError::InvalidExternalSignal(format!(
            "{field} values must be scalar"
        ))),
    }
}

fn parse_reason(value: &Value, field: &str) -> Result<Reason, RegistryError> {
    match value {
        Value::String(code) => Ok(Reason {
            code: parse_reason_code(code)?,
            params: BTreeMap::new(),
            text_ko: code.clone(),
            text_en: code.clone(),
        }),
        Value::Object(map) => {
            let code_text = map.get("code").and_then(Value::as_str).ok_or_else(|| {
                RegistryError::InvalidExternalSignal(format!("{field}.code must be a string"))
            })?;
            let mut params = BTreeMap::new();
            if let Some(params_value) = map.get("params") {
                match params_value {
                    Value::Object(params_map) => {
                        for (key, value) in params_map {
                            params.insert(
                                key.clone(),
                                parse_param_value(value, &format!("{field}.params.{key}"))?,
                            );
                        }
                    }
                    Value::Null => {}
                    _ => {
                        return Err(RegistryError::InvalidExternalSignal(format!(
                            "{field}.params must be an object"
                        )));
                    }
                }
            }
            let text_ko = match map.get("text_ko") {
                Some(Value::String(text)) => text.clone(),
                None | Some(Value::Null) => code_text.to_owned(),
                Some(_) => {
                    return Err(RegistryError::InvalidExternalSignal(format!(
                        "{field}.text_ko must be a string"
                    )));
                }
            };
            let text_en = match map.get("text_en") {
                Some(Value::String(text)) => text.clone(),
                None | Some(Value::Null) => code_text.to_owned(),
                Some(_) => {
                    return Err(RegistryError::InvalidExternalSignal(format!(
                        "{field}.text_en must be a string"
                    )));
                }
            };
            Ok(Reason {
                code: parse_reason_code(code_text)?,
                params,
                text_ko,
                text_en,
            })
        }
        _ => Err(RegistryError::InvalidExternalSignal(format!(
            "{field} must be a string or object"
        ))),
    }
}

fn parse_reasons(value: Option<&Value>, field: &str) -> Result<Vec<Reason>, RegistryError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, item)| parse_reason(item, &format!("{field}[{index}]")))
            .collect(),
        Some(_) => Err(RegistryError::InvalidExternalSignal(format!(
            "{field} must be an array"
        ))),
    }
}

fn parse_u32_value(value: &Value, field: &str) -> Result<u32, RegistryError> {
    match value {
        Value::Number(number) => {
            let raw = number.as_u64().ok_or_else(|| {
                RegistryError::InvalidExternalSignal(format!(
                    "{field} must be a non-negative integer"
                ))
            })?;
            u32::try_from(raw).map_err(|_| {
                RegistryError::InvalidExternalSignal(format!(
                    "{field} must be a non-negative 32-bit integer"
                ))
            })
        }
        Value::String(text) => text.trim().parse::<u32>().map_err(|_| {
            RegistryError::InvalidExternalSignal(format!("{field} must be a non-negative integer"))
        }),
        _ => Err(RegistryError::InvalidExternalSignal(format!(
            "{field} must be a non-negative integer"
        ))),
    }
}

fn parse_i64_value(value: &Value, field: &str) -> Result<i64, RegistryError> {
    match value {
        Value::Number(number) => {
            if let Some(raw) = number.as_i64() {
                Ok(raw)
            } else if let Some(raw) = number.as_u64() {
                i64::try_from(raw).map_err(|_| {
                    RegistryError::InvalidExternalSignal(format!("{field} exceeds i64 range"))
                })
            } else {
                Err(RegistryError::InvalidExternalSignal(format!(
                    "{field} must be an integer"
                )))
            }
        }
        Value::String(text) => text.trim().parse::<i64>().map_err(|_| {
            RegistryError::InvalidExternalSignal(format!("{field} must be an integer"))
        }),
        _ => Err(RegistryError::InvalidExternalSignal(format!(
            "{field} must be an integer"
        ))),
    }
}

fn parse_signal_source(
    value: Option<&Value>,
    def: &StrategyDefinition,
) -> Result<SignalSource, RegistryError> {
    match value {
        None | Some(Value::Null) => Ok(SignalSource::ExternalSignal),
        Some(Value::String(text)) => match text.as_str() {
            "EXTERNAL_SIGNAL" => Ok(SignalSource::ExternalSignal),
            "AI_PROPOSAL" => {
                if def.strategy_family == StrategyFamily::AiSignal {
                    Ok(SignalSource::AiProposal)
                } else {
                    Err(RegistryError::InvalidExternalSignal(
                        "AI_PROPOSAL signal_source is only allowed for AiSignal strategies"
                            .to_owned(),
                    ))
                }
            }
            other => Err(RegistryError::InvalidExternalSignal(format!(
                "unsupported signal_source for external signal: {other}"
            ))),
        },
        Some(_) => Err(RegistryError::InvalidExternalSignal(
            "signal_source must be a string".to_owned(),
        )),
    }
}

pub fn parse_allowed_symbols_json(value: &Value) -> Result<BTreeSet<InstrumentId>, RegistryError> {
    let items = value.as_array().ok_or_else(|| {
        RegistryError::InvalidValue("allowed_symbols_json must be an array".to_owned())
    })?;
    if items.is_empty() {
        return Err(RegistryError::InvalidValue(
            "allowed_symbols_json must not be empty".to_owned(),
        ));
    }
    let mut symbols = BTreeSet::new();
    for item in items {
        let text = item.as_str().ok_or_else(|| {
            RegistryError::InvalidValue("allowed_symbols_json entries must be strings".to_owned())
        })?;
        symbols.insert(InstrumentId::parse(text)?);
    }
    Ok(symbols)
}

pub fn parse_targets_json(value: &Value) -> Result<Vec<SignalTargetInput>, RegistryError> {
    let items = match value {
        Value::Array(items) => items.as_slice(),
        Value::Object(object) => object
            .get("targets")
            .or_else(|| object.get("items"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .ok_or_else(|| RegistryError::InvalidValue("targets must be an array".to_owned()))?,
        _ => {
            return Err(RegistryError::InvalidValue(
                "targets must be an array".to_owned(),
            ));
        }
    };
    if items.is_empty() {
        return Err(RegistryError::InvalidValue(
            "targets must not be empty".to_owned(),
        ));
    }
    let mut targets = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let object = item.as_object().ok_or_else(|| {
            RegistryError::InvalidValue(format!("targets[{index}] must be an object"))
        })?;
        let symbol = object
            .get("instrument_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                RegistryError::InvalidValue(format!(
                    "targets[{index}].instrument_id must be a string"
                ))
            })?;
        let instrument_id = InstrumentId::parse(symbol)?;
        let weight_value = object
            .get("target_weight_ppm")
            .or_else(|| object.get("weight_ppm"))
            .ok_or_else(|| {
                RegistryError::InvalidValue(format!(
                    "targets[{index}] requires target_weight_ppm or weight_ppm"
                ))
            })?;
        let weight_ppm = match weight_value {
            Value::Number(number) => number
                .as_u64()
                .and_then(|raw| u32::try_from(raw).ok())
                .ok_or_else(|| {
                    RegistryError::InvalidValue(format!(
                        "targets[{index}].weight_ppm must be a non-negative integer"
                    ))
                })?,
            Value::String(text) => text.trim().parse::<u32>().map_err(|_| {
                RegistryError::InvalidValue(format!(
                    "targets[{index}].weight_ppm must be a non-negative integer"
                ))
            })?,
            _ => {
                return Err(RegistryError::InvalidValue(format!(
                    "targets[{index}].weight_ppm must be a non-negative integer"
                )));
            }
        };
        if weight_ppm > WEIGHT_SCALE_PPM {
            return Err(RegistryError::InvalidValue(format!(
                "targets[{index}].weight_ppm exceeds 1000000"
            )));
        }
        let close_value = object.get("close_krw").ok_or_else(|| {
            RegistryError::InvalidValue(format!("targets[{index}].close_krw is required"))
        })?;
        let close_krw = match close_value {
            Value::Number(number) => number.as_i64().ok_or_else(|| {
                RegistryError::InvalidValue(format!(
                    "targets[{index}].close_krw must be an integer"
                ))
            })?,
            Value::String(text) => text.trim().parse::<i64>().map_err(|_| {
                RegistryError::InvalidValue(format!(
                    "targets[{index}].close_krw must be an integer"
                ))
            })?,
            _ => {
                return Err(RegistryError::InvalidValue(format!(
                    "targets[{index}].close_krw must be an integer"
                )));
            }
        };
        if !(1..=1_000_000_000).contains(&close_krw) || !(close_krw < 2_000 || close_krw % 5 == 0) {
            return Err(RegistryError::InvalidValue(format!(
                "targets[{index}].close_krw violates KRX tick rules"
            )));
        }
        targets.push(SignalTargetInput {
            instrument_id,
            weight_ppm,
            close_krw,
        });
    }
    Ok(targets)
}

pub fn validate_external_signal_json(
    raw: &Value,
    def: &StrategyDefinition,
) -> Result<ValidatedExternalSignal, RegistryError> {
    reject_forbidden_credential_keys(raw)?;
    if def.engine_kind != StrategyEngineKind::ExternalSignal {
        return Err(RegistryError::NotExternalSignal);
    }
    if !def.status.is_collectible() {
        return Err(RegistryError::NotCollectible);
    }

    let object = raw.as_object().ok_or_else(|| {
        RegistryError::InvalidExternalSignal("root must be a JSON object".to_owned())
    })?;
    let strategy_id = object
        .get("strategy_id")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            RegistryError::InvalidExternalSignal("strategy_id must be a string".to_owned())
        })?;
    if strategy_id != def.strategy_id {
        return Err(RegistryError::InvalidExternalSignal(format!(
            "strategy_id {strategy_id} does not match definition {}",
            def.strategy_id
        )));
    }
    let strategy_version = object
        .get("strategy_version")
        .and_then(Value::as_str)
        .filter(|version| !version.trim().is_empty())
        .ok_or_else(|| {
            RegistryError::InvalidExternalSignal(
                "strategy_version must be a non-empty string".to_owned(),
            )
        })?
        .to_owned();
    if strategy_version != def.strategy_version {
        return Err(RegistryError::InvalidExternalSignal(format!(
            "strategy_version {strategy_version} does not match definition {}",
            def.strategy_version
        )));
    }
    let as_of = object
        .get("as_of")
        .and_then(Value::as_str)
        .ok_or_else(|| RegistryError::InvalidExternalSignal("as_of must be a string".to_owned()))?;
    let as_of = TradingDate::parse(as_of)
        .map_err(|_| RegistryError::InvalidExternalSignal("as_of must be YYYY-MM-DD".to_owned()))?;
    let cash_value = object
        .get("cash_ppm")
        .or_else(|| object.get("cash_weight_ppm"))
        .ok_or_else(|| {
            RegistryError::InvalidExternalSignal(
                "cash_ppm (or cash_weight_ppm) is required".to_owned(),
            )
        })?;
    let cash_ppm = parse_u32_value(cash_value, "cash_ppm")?;
    if cash_ppm > WEIGHT_SCALE_PPM {
        return Err(RegistryError::InvalidExternalSignal(
            "cash_ppm exceeds 1000000".to_owned(),
        ));
    }
    let signal_source = parse_signal_source(object.get("signal_source"), def)?;

    let allowed_universe: BTreeSet<InstrumentId> = def.allowed_universe.iter().cloned().collect();
    let targets = object
        .get("targets")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            RegistryError::InvalidExternalSignal("targets must be an array".to_owned())
        })?;

    let mut items = Vec::with_capacity(targets.len());
    let mut seen = BTreeSet::new();
    let mut weight_sum: u64 = 0;
    let mut active_target_count: usize = 0;
    for (index, target) in targets.iter().enumerate() {
        let target_object = target.as_object().ok_or_else(|| {
            RegistryError::InvalidExternalSignal(format!("targets[{index}] must be an object"))
        })?;
        let instrument_text = target_object
            .get("instrument_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                RegistryError::InvalidExternalSignal(format!(
                    "targets[{index}].instrument_id must be a string"
                ))
            })?;
        let instrument_id = InstrumentId::parse(instrument_text).map_err(|_| {
            RegistryError::InvalidExternalSignal(format!(
                "targets[{index}].instrument_id is invalid: {instrument_text}"
            ))
        })?;
        if !allowed_universe.contains(&instrument_id) {
            return Err(RegistryError::InvalidExternalSignal(format!(
                "target {} is outside allowed_universe",
                instrument_id.canonical()
            )));
        }
        if !seen.insert(instrument_id.clone()) {
            return Err(RegistryError::InvalidExternalSignal(format!(
                "duplicate target {}",
                instrument_id.canonical()
            )));
        }
        let weight_value = target_object
            .get("weight_ppm")
            .or_else(|| target_object.get("target_weight_ppm"))
            .ok_or_else(|| {
                RegistryError::InvalidExternalSignal(format!(
                    "targets[{index}] requires weight_ppm or target_weight_ppm"
                ))
            })?;
        let weight_ppm = parse_u32_value(weight_value, &format!("targets[{index}].weight_ppm"))?;
        if weight_ppm > WEIGHT_SCALE_PPM {
            return Err(RegistryError::InvalidExternalSignal(format!(
                "targets[{index}].weight_ppm exceeds 1000000"
            )));
        }
        if weight_ppm > def.max_single_weight_ppm {
            return Err(RegistryError::InvalidExternalSignal(format!(
                "targets[{index}].weight_ppm exceeds strategy max_single_weight_ppm"
            )));
        }
        if weight_ppm > 0 {
            active_target_count += 1;
        }
        weight_sum = weight_sum
            .checked_add(u64::from(weight_ppm))
            .ok_or_else(|| {
                RegistryError::InvalidExternalSignal("weight sum overflow".to_owned())
            })?;
        let close_value = target_object.get("close_krw").ok_or_else(|| {
            RegistryError::InvalidExternalSignal(format!("targets[{index}].close_krw is required"))
        })?;
        let close_krw = parse_i64_value(close_value, &format!("targets[{index}].close_krw"))?;
        if !(1..=1_000_000_000).contains(&close_krw) || !(close_krw < 2_000 || close_krw % 5 == 0) {
            return Err(RegistryError::InvalidExternalSignal(format!(
                "targets[{index}].close_krw violates KRX tick rules"
            )));
        }
        let rank = match target_object.get("rank") {
            None | Some(Value::Null) => None,
            Some(value) => Some(parse_u32_value(value, &format!("targets[{index}].rank"))?),
        };
        let score_text = match target_object.get("score") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text.clone()),
            Some(Value::Number(number)) => Some(number.to_string()),
            Some(_) => {
                return Err(RegistryError::InvalidExternalSignal(format!(
                    "targets[{index}].score must be a string or number"
                )));
            }
        };
        let reasons = parse_reasons(
            target_object.get("reasons"),
            &format!("targets[{index}].reasons"),
        )?;
        items.push(Etf11TargetItem {
            instrument_id,
            rank,
            score_text,
            target_weight_ppm: WeightPpm::new(weight_ppm)?,
            close_krw,
            reasons,
        });
    }
    if active_target_count > usize::from(def.max_active_positions) {
        return Err(RegistryError::InvalidExternalSignal(format!(
            "active target count {active_target_count} exceeds max_active_positions {}",
            def.max_active_positions
        )));
    }
    if weight_sum + u64::from(cash_ppm) != u64::from(WEIGHT_SCALE_PPM) {
        return Err(RegistryError::InvalidExternalSignal(format!(
            "sum(weight_ppm) {weight_sum} + cash_ppm {cash_ppm} must equal 1000000"
        )));
    }
    items.sort_by(|left, right| {
        left.instrument_id
            .canonical()
            .cmp(&right.instrument_id.canonical())
    });

    let portfolio_reasons = parse_reasons(
        object
            .get("portfolio_reasons")
            .or_else(|| object.get("portfolio_reasons_json")),
        "portfolio_reasons",
    )?;
    let mut snapshot = StrategyTargetSnapshot {
        strategy_id: strategy_id.to_owned(),
        strategy_version: strategy_version.clone(),
        as_of,
        items,
        cash_weight_ppm: WeightPpm::new(cash_ppm)?,
        portfolio_reasons,
        target_snapshot_sha256: ContentHash::from_bytes(b"external-signal-placeholder"),
    };
    let computed = snapshot.recompute_hash()?;
    if let Some(supplied) = object.get("target_snapshot_sha256") {
        match supplied {
            Value::Null => {}
            Value::String(text) => {
                let parsed = ContentHash::parse(text).map_err(|_| RegistryError::HashMismatch)?;
                if parsed != computed {
                    return Err(RegistryError::HashMismatch);
                }
            }
            _ => {
                return Err(RegistryError::InvalidExternalSignal(
                    "target_snapshot_sha256 must be a string".to_owned(),
                ));
            }
        }
    }
    snapshot.target_snapshot_sha256 = computed.clone();
    Ok(ValidatedExternalSignal {
        strategy_id: strategy_id.to_owned(),
        strategy_version,
        as_of,
        cash_ppm,
        signal_source,
        target_snapshot_sha256: computed,
        snapshot,
    })
}

pub fn check_single_order_cap_consistency(
    max_account_nav_krw: i64,
    max_single_weight_ppm: u32,
    max_single_order_krw: i64,
) -> bool {
    if max_account_nav_krw <= 0 || max_single_weight_ppm == 0 || max_single_order_krw <= 0 {
        return false;
    }
    let required =
        (i128::from(max_account_nav_krw) * i128::from(max_single_weight_ppm) + 999_999) / 1_000_000;
    required <= i128::from(max_single_order_krw)
}

#[allow(clippy::too_many_arguments)]
pub fn is_rebalance_due(
    cadence: RebalanceCadence,
    as_of: TradingDate,
    execution_date: TradingDate,
    prev_target_snapshot_sha256: Option<&str>,
    current_target_snapshot_sha256: &str,
    holdings_all_cash: bool,
    has_nonzero_targets: bool,
) -> bool {
    if execution_date <= as_of {
        return false;
    }
    let cadence_due = match cadence {
        RebalanceCadence::ManualOnly => return false,
        RebalanceCadence::MonthlyLastBday => {
            let as_of_date = as_of.as_naive();
            let execution = execution_date.as_naive();
            as_of_date.year() != execution.year() || as_of_date.month() != execution.month()
        }
        RebalanceCadence::WeeklyLastBday => {
            as_of.as_naive().iso_week() != execution_date.as_naive().iso_week()
        }
        RebalanceCadence::DailySignalChange => {
            prev_target_snapshot_sha256 != Some(current_target_snapshot_sha256)
        }
    };
    if holdings_all_cash && has_nonzero_targets {
        return true;
    }
    cadence_due
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Price;
    use crate::etf11::compute_etf11_target;
    use chrono::Weekday;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn instrument(canonical: &str) -> InstrumentId {
        InstrumentId::parse(canonical).unwrap()
    }

    fn date(value: &str) -> TradingDate {
        TradingDate::parse(value).unwrap()
    }

    fn price(value: &str) -> Price {
        Price::parse(value).unwrap()
    }

    fn external_definition() -> StrategyDefinition {
        StrategyDefinition {
            strategy_id: "global_demo".to_owned(),
            engine_kind: StrategyEngineKind::ExternalSignal,
            strategy_family: StrategyFamily::GlobalDaaEtf,
            strategy_version: "2.0.0".to_owned(),
            display_name_ko: "글로벌 데모".to_owned(),
            display_name_en: "Global Demo".to_owned(),
            status: StrategyStatus::Shadow,
            rebalance_cadence: RebalanceCadence::MonthlyLastBday,
            allowed_universe: vec![instrument("069500.KRX"), instrument("360750.KRX")],
            max_active_positions: 2,
            max_single_weight_ppm: 600_000,
            min_recommended_nav_krw: 1_000_000,
            return_basis: ReturnBasis::PriceReturnOnly,
        }
    }

    fn happy_external_signal() -> Value {
        json!({
            "strategy_id": "global_demo",
            "strategy_version": "2.0.0",
            "as_of": "2026-12-23",
            "cash_ppm": 100_000,
            "targets": [
                {
                    "instrument_id": "360750.KRX",
                    "target_weight_ppm": 600_000,
                    "close_krw": 10_005,
                    "rank": 1,
                    "score": "0.75",
                    "reasons": [{
                        "code": "SELECTED_TOP_N",
                        "params": {"top_n": "2", "rank": "1"},
                        "text_ko": "상위 2개 이내 선정",
                        "text_en": "Ranked within top 2"
                    }]
                },
                {
                    "instrument_id": "069500.KRX",
                    "weight_ppm": 300_000,
                    "close_krw": 1_005
                }
            ],
            "portfolio_reasons": [{
                "code": "TREND_POSITIVE",
                "params": {"fast": "50", "slow": "200"},
                "text_ko": "상승 추세",
                "text_en": "Uptrend"
            }]
        })
    }

    fn synthetic_panel(sessions: usize) -> (StrategyPanel, Etf11Panel, TradingDate) {
        let mut dates = Vec::with_capacity(sessions);
        let mut current = date("2025-01-01");
        while dates.len() < sessions {
            let weekday = current.as_naive().weekday();
            if weekday != Weekday::Sat && weekday != Weekday::Sun {
                dates.push(current);
            }
            current = current.checked_add_days(1).unwrap();
        }
        let mut bars_by_symbol = BTreeMap::new();
        for (symbol_index, canonical) in KR_ETF_CORE_INSTRUMENTS.iter().enumerate() {
            let instrument_id = instrument(canonical);
            let mut series = Vec::with_capacity(dates.len());
            for (index, trading_date) in dates.iter().enumerate() {
                let base = 10_000
                    + ((index as i64 * 37 + symbol_index as i64 * 113) % 2_000)
                    + index as i64 * 3;
                let close = price(&base.to_string());
                let open = price(&(base - 5).max(1).to_string());
                let high = price(&(base + 10).to_string());
                let low = price(&(base - 10).max(1).to_string());
                series.push(DailyBar {
                    instrument_id: instrument_id.clone(),
                    trading_date: *trading_date,
                    open,
                    high,
                    low,
                    close,
                    adj_close: close,
                    volume: 1_000_000,
                    trading_value: None,
                });
            }
            bars_by_symbol.insert(instrument_id, series);
        }
        let as_of = *dates.last().unwrap();
        let etf11_panel = Etf11Panel::new(bars_by_symbol.clone()).unwrap();
        let panel = StrategyPanel::new(bars_by_symbol).unwrap();
        (panel, etf11_panel, as_of)
    }

    #[test]
    fn builtin_catalog_and_definitions_match_etf11_contract() {
        let catalog = builtin_instrument_catalog();
        assert_eq!(catalog.len(), KR_ETF_CORE_INSTRUMENTS.len() + 4);
        assert_eq!(catalog.len(), 15);
        let mut symbols = BTreeSet::new();
        for spec in &catalog {
            assert!(spec.is_active);
            assert_eq!(spec.return_basis, ReturnBasis::PriceReturnOnly);
            assert_eq!(spec.data_source, DataSourceKind::KisReadDailyKsd);
            assert!(!spec.display_name.is_empty());
            assert!(symbols.insert(spec.instrument_id.canonical()));
        }
        for canonical in KR_ETF_CORE_INSTRUMENTS {
            assert!(symbols.contains(canonical));
        }
        for canonical in ["195980.KRX", "261240.KRX", "304660.KRX", "305080.KRX"] {
            assert!(symbols.contains(canonical));
        }
        let by_symbol: BTreeMap<_, _> = catalog
            .iter()
            .map(|spec| (spec.instrument_id.canonical(), spec))
            .collect();
        for symbol in ["069500.KRX", "102110.KRX", "229200.KRX"] {
            assert_eq!(
                by_symbol[symbol].tax_class,
                TaxClass::ExemptDomesticEquityEtf
            );
            assert_eq!(by_symbol[symbol].asset_class, AssetClass::KrEquityEtf);
        }
        for symbol in [
            "114260.KRX",
            "132030.KRX",
            "133690.KRX",
            "143850.KRX",
            "148070.KRX",
            "153130.KRX",
            "192090.KRX",
            "195930.KRX",
            "195980.KRX",
            "261240.KRX",
            "304660.KRX",
            "305080.KRX",
        ] {
            assert_eq!(by_symbol[symbol].tax_class, TaxClass::TaxableNonEquityEtf);
        }
        assert_eq!(by_symbol["114260.KRX"].display_name, "KODEX 국고채3년");
        assert_eq!(
            by_symbol["143850.KRX"].display_name,
            "TIGER 미국S&P500선물(H)"
        );
        assert_eq!(
            by_symbol["195930.KRX"].display_name,
            "TIGER 유로스탁스50(합성 H)"
        );
        assert_eq!(
            by_symbol["195980.KRX"].asset_class,
            AssetClass::GlobalEquityEtf
        );
        assert_eq!(by_symbol["261240.KRX"].asset_class, AssetClass::FxEtf);
        assert_eq!(by_symbol["304660.KRX"].asset_class, AssetClass::BondEtf);
        assert_eq!(by_symbol["305080.KRX"].asset_class, AssetClass::BondEtf);
        assert_eq!(by_symbol["114260.KRX"].asset_class, AssetClass::BondEtf);
        assert_eq!(
            by_symbol["132030.KRX"].asset_class,
            AssetClass::CommodityEtf
        );
        assert_eq!(
            by_symbol["153130.KRX"].asset_class,
            AssetClass::CashEquivEtf
        );
        assert_eq!(
            by_symbol["143850.KRX"].asset_class,
            AssetClass::GlobalEquityEtf
        );

        let definitions = builtin_strategy_definitions();
        assert_eq!(definitions.len(), 11);
        let etf11_definitions = definitions
            .iter()
            .filter(|definition| definition.strategy_family == StrategyFamily::Etf11Baseline)
            .collect::<Vec<_>>();
        assert_eq!(etf11_definitions.len(), 6);
        let global_daa_definitions = definitions
            .iter()
            .filter(|definition| definition.strategy_family == StrategyFamily::GlobalDaaEtf)
            .collect::<Vec<_>>();
        assert_eq!(global_daa_definitions.len(), 5);
        let expected_ids = [
            "buy_and_hold",
            "inverse_volatility",
            "trend_following",
            "relative_momentum",
            "dual_momentum",
            "equal_weight",
        ];
        for (definition, expected_id) in etf11_definitions.iter().zip(expected_ids) {
            assert_eq!(definition.strategy_id, expected_id);
            assert_eq!(definition.engine_kind, StrategyEngineKind::RustBuiltin);
            assert_eq!(definition.strategy_family, StrategyFamily::Etf11Baseline);
            assert_eq!(definition.strategy_version, ETF11_STRATEGY_VERSION);
            assert_eq!(definition.status, StrategyStatus::VtsEligible);
            assert_eq!(definition.return_basis, ReturnBasis::PriceReturnOnly);
            assert_eq!(definition.allowed_universe.len(), 11);
            assert!(!definition.display_name_ko.is_empty());
            assert!(!definition.display_name_en.is_empty());
            assert_eq!(
                definition.min_recommended_nav_krw,
                if definition.max_active_positions <= 3 {
                    1_000_000
                } else {
                    5_000_000
                }
            );
        }
        let by_id: BTreeMap<_, _> = definitions
            .iter()
            .map(|definition| (definition.strategy_id.as_str(), definition))
            .collect();
        assert_eq!(
            by_id["trend_following"].rebalance_cadence,
            RebalanceCadence::DailySignalChange
        );
        assert_eq!(
            by_id["buy_and_hold"].rebalance_cadence,
            RebalanceCadence::MonthlyLastBday
        );
        assert_eq!(by_id["buy_and_hold"].max_active_positions, 1);
        assert_eq!(by_id["trend_following"].max_active_positions, 1);
        assert_eq!(by_id["dual_momentum"].max_active_positions, 1);
        assert_eq!(by_id["relative_momentum"].max_active_positions, 3);
        assert_eq!(by_id["inverse_volatility"].max_active_positions, 11);
        assert_eq!(by_id["equal_weight"].max_active_positions, 11);
        assert_eq!(by_id["buy_and_hold"].max_single_weight_ppm, 1_000_000);
        assert_eq!(by_id["inverse_volatility"].max_single_weight_ppm, 300_000);
        assert_eq!(by_id["trend_following"].max_single_weight_ppm, 1_000_000);
        assert_eq!(by_id["relative_momentum"].max_single_weight_ppm, 333_300);
        assert_eq!(by_id["dual_momentum"].max_single_weight_ppm, 1_000_000);
        assert_eq!(by_id["equal_weight"].max_single_weight_ppm, 90_900);
        assert_eq!(by_id["buy_and_hold"].min_recommended_nav_krw, 1_000_000);
        assert_eq!(
            by_id["relative_momentum"].min_recommended_nav_krw,
            1_000_000
        );
        assert_eq!(
            by_id["inverse_volatility"].min_recommended_nav_krw,
            5_000_000
        );
        assert_eq!(by_id["equal_weight"].min_recommended_nav_krw, 5_000_000);

        assert!(StrategyStatus::Shadow.is_collectible());
        assert!(StrategyStatus::VtsEligible.is_collectible());
        assert!(StrategyStatus::LiveEligible.is_collectible());
        assert!(!StrategyStatus::Research.is_collectible());
        assert!(!StrategyStatus::Deprecated.is_collectible());
        assert!(!StrategyStatus::Shadow.is_vts_bindable());
        assert!(StrategyStatus::VtsEligible.is_vts_bindable());
        assert!(StrategyStatus::LiveEligible.is_vts_bindable());
        assert!(!StrategyStatus::VtsEligible.is_live_bindable());
        assert!(StrategyStatus::LiveEligible.is_live_bindable());
    }

    #[test]
    fn registry_enum_strings_round_trip_sql_values() {
        assert_eq!(AssetClass::KrEquityEtf.as_str(), "KR_EQUITY_ETF");
        assert_eq!(
            "GLOBAL_EQUITY_ETF".parse::<AssetClass>().unwrap(),
            AssetClass::GlobalEquityEtf
        );
        assert_eq!(
            "TAXABLE_NON_EQUITY_ETF".parse::<TaxClass>().unwrap(),
            TaxClass::TaxableNonEquityEtf
        );
        assert_eq!("TR_ETF".parse::<ReturnBasis>().unwrap(), ReturnBasis::TrEtf);
        assert_eq!(
            "KIS_PLUS_OPENDART".parse::<DataSourceKind>().unwrap(),
            DataSourceKind::KisPlusOpendart
        );
        assert_eq!(
            "EXTERNAL_SIGNAL".parse::<StrategyEngineKind>().unwrap(),
            StrategyEngineKind::ExternalSignal
        );
        assert_eq!(
            "GLOBAL_DAA_ETF".parse::<StrategyFamily>().unwrap(),
            StrategyFamily::GlobalDaaEtf
        );
        assert_eq!(
            "WEEKLY_LAST_BDAY".parse::<RebalanceCadence>().unwrap(),
            RebalanceCadence::WeeklyLastBday
        );
        assert_eq!(
            "VTS_ELIGIBLE".parse::<StrategyStatus>().unwrap(),
            StrategyStatus::VtsEligible
        );
        assert_eq!(
            "AI_PROPOSAL".parse::<SignalSource>().unwrap(),
            SignalSource::AiProposal
        );
    }

    #[test]
    fn allowed_universe_sha256_is_canonical_and_deterministic() {
        let definition = &builtin_strategy_definitions()[0];
        let expected = ContentHash::from_bytes(
            br#"["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]"#,
        );
        assert_eq!(definition.allowed_universe_sha256(), expected);

        let mut reversed = definition.clone();
        reversed.allowed_universe.reverse();
        reversed.allowed_universe.push(instrument("069500.KRX"));
        assert_eq!(
            reversed.allowed_universe_sha256(),
            definition.allowed_universe_sha256()
        );
    }

    #[test]
    fn strategy_panel_validates_order_and_instrument_keys() {
        let instrument_id = instrument("069500.KRX");
        let bar = |trading_date: &str| DailyBar {
            instrument_id: instrument_id.clone(),
            trading_date: date(trading_date),
            open: price("10000"),
            high: price("10100"),
            low: price("9900"),
            close: price("10050"),
            adj_close: price("10050"),
            volume: 100,
            trading_value: None,
        };
        assert!(
            StrategyPanel::new(BTreeMap::from([(
                instrument_id.clone(),
                vec![bar("2026-01-02"), bar("2026-01-05")]
            )]))
            .is_ok()
        );
        assert!(
            StrategyPanel::new(BTreeMap::from([(
                instrument_id.clone(),
                vec![bar("2026-01-05"), bar("2026-01-02")]
            )]))
            .is_err()
        );
        assert!(
            StrategyPanel::new(BTreeMap::from([(
                instrument_id.clone(),
                vec![bar("2026-01-02"), bar("2026-01-02")]
            )]))
            .is_err()
        );
        let mut mismatched = bar("2026-01-02");
        mismatched.instrument_id = instrument("102110.KRX");
        assert!(StrategyPanel::new(BTreeMap::from([(instrument_id, vec![mismatched])])).is_err());
    }

    #[test]
    fn compute_builtin_strategy_target_matches_etf11_target_for_all_six() {
        let (panel, etf11_panel, as_of) = synthetic_panel(300);
        for strategy in Etf11StrategyId::ALL {
            let expected = compute_etf11_target(strategy, &etf11_panel, as_of).unwrap();
            let actual = compute_builtin_strategy_target(strategy.as_str(), &panel, as_of).unwrap();
            assert_eq!(
                actual,
                expected,
                "builtin dispatch diverged for {}",
                strategy.as_str()
            );
            assert_eq!(
                actual.target_snapshot_sha256,
                expected.target_snapshot_sha256
            );
        }
        assert!(matches!(
            compute_builtin_strategy_target("missing", &panel, as_of),
            Err(RegistryError::UnknownStrategy(_))
        ));
    }

    #[test]
    fn validate_external_signal_json_accepts_valid_payload_and_hash() {
        let def = external_definition();
        let validated = validate_external_signal_json(&happy_external_signal(), &def).unwrap();
        assert_eq!(validated.strategy_id, "global_demo");
        assert_eq!(validated.strategy_version, "2.0.0");
        assert_eq!(validated.as_of, date("2026-12-23"));
        assert_eq!(validated.cash_ppm, 100_000);
        assert_eq!(validated.signal_source, SignalSource::ExternalSignal);
        assert_eq!(validated.snapshot.items.len(), 2);
        assert_eq!(
            validated.snapshot.items[0].instrument_id,
            instrument("069500.KRX")
        );
        assert_eq!(
            validated.snapshot.items[1].instrument_id,
            instrument("360750.KRX")
        );
        assert_eq!(validated.snapshot.items[1].target_weight_ppm.get(), 600_000);
        assert_eq!(validated.snapshot.items[1].rank, Some(1));
        assert_eq!(
            validated.snapshot.items[1].score_text.as_deref(),
            Some("0.75")
        );
        assert_eq!(validated.snapshot.portfolio_reasons.len(), 1);
        assert_eq!(
            validated.target_snapshot_sha256,
            validated.snapshot.recompute_hash().unwrap()
        );
        assert_eq!(
            validated.snapshot.target_snapshot_sha256,
            validated.target_snapshot_sha256
        );

        let mut with_hash = happy_external_signal();
        with_hash["target_snapshot_sha256"] =
            Value::String(validated.target_snapshot_sha256.as_str().to_owned());
        let validated_with_hash = validate_external_signal_json(&with_hash, &def).unwrap();
        assert_eq!(
            validated_with_hash.target_snapshot_sha256,
            validated.target_snapshot_sha256
        );

        let mut with_ai_source = happy_external_signal();
        with_ai_source["signal_source"] = Value::String("AI_PROPOSAL".to_owned());
        assert!(validate_external_signal_json(&with_ai_source, &def).is_err());
        let mut ai_def = def.clone();
        ai_def.strategy_family = StrategyFamily::AiSignal;
        let ai_validated = validate_external_signal_json(&with_ai_source, &ai_def).unwrap();
        assert_eq!(ai_validated.signal_source, SignalSource::AiProposal);
    }

    #[test]
    fn validate_external_signal_json_rejects_invalid_boundaries() {
        let def = external_definition();

        let mut credential = happy_external_signal();
        credential["nested"] = json!([{"app_secret": "leak"}]);
        assert!(
            validate_external_signal_json(&credential, &def).is_err(),
            "credential keys must be rejected"
        );

        let mut out_of_universe = happy_external_signal();
        out_of_universe["targets"][0]["instrument_id"] = Value::String("102110.KRX".to_owned());
        assert!(validate_external_signal_json(&out_of_universe, &def).is_err());

        let mut wrong_engine = def.clone();
        wrong_engine.engine_kind = StrategyEngineKind::RustBuiltin;
        assert!(matches!(
            validate_external_signal_json(&happy_external_signal(), &wrong_engine),
            Err(RegistryError::NotExternalSignal)
        ));

        let mut research = def.clone();
        research.status = StrategyStatus::Research;
        assert!(matches!(
            validate_external_signal_json(&happy_external_signal(), &research),
            Err(RegistryError::NotCollectible)
        ));

        let mut bad_tick = happy_external_signal();
        bad_tick["targets"][1]["close_krw"] = json!(2_003);
        assert!(validate_external_signal_json(&bad_tick, &def).is_err());

        let mut bad_weight = happy_external_signal();
        bad_weight["targets"][0]["target_weight_ppm"] = json!(500_000);
        assert!(validate_external_signal_json(&bad_weight, &def).is_err());

        let mut duplicate = happy_external_signal();
        duplicate["targets"][1]["instrument_id"] = Value::String("360750.KRX".to_owned());
        assert!(validate_external_signal_json(&duplicate, &def).is_err());

        let mut hash_mismatch = happy_external_signal();
        hash_mismatch["target_snapshot_sha256"] =
            Value::String(format!("sha256:{}", "0".repeat(64)));
        assert!(matches!(
            validate_external_signal_json(&hash_mismatch, &def),
            Err(RegistryError::HashMismatch)
        ));

        let mut wrong_strategy = happy_external_signal();
        wrong_strategy["strategy_id"] = Value::String("other".to_owned());
        assert!(validate_external_signal_json(&wrong_strategy, &def).is_err());

        let mut wrong_version = happy_external_signal();
        wrong_version["strategy_version"] = Value::String("1.0.0".to_owned());
        assert!(matches!(
            validate_external_signal_json(&wrong_version, &def),
            Err(RegistryError::InvalidExternalSignal(_))
        ));

        let mut unknown_reason = happy_external_signal();
        unknown_reason["portfolio_reasons"] = json!([{
            "code": "UNKNOWN_REASON_CODE",
            "params": {},
            "text_ko": "알 수 없음",
            "text_en": "Unknown"
        }]);
        assert!(matches!(
            validate_external_signal_json(&unknown_reason, &def),
            Err(RegistryError::InvalidExternalSignal(_))
        ));

        let mut above_single_cap = happy_external_signal();
        above_single_cap["targets"][0]["target_weight_ppm"] = json!(700_000);
        above_single_cap["cash_ppm"] = json!(0);
        assert!(matches!(
            validate_external_signal_json(&above_single_cap, &def),
            Err(RegistryError::InvalidExternalSignal(_))
        ));

        let mut too_many_active = def.clone();
        too_many_active.max_active_positions = 1;
        assert!(matches!(
            validate_external_signal_json(&happy_external_signal(), &too_many_active),
            Err(RegistryError::InvalidExternalSignal(_))
        ));
    }

    #[test]
    fn parse_allowed_symbols_and_targets_json_enforce_canonical_contract() {
        let symbols = parse_allowed_symbols_json(&json!(["069500.KRX", "102110.KRX"])).unwrap();
        assert_eq!(symbols.len(), 2);
        assert!(parse_allowed_symbols_json(&json!([])).is_err());
        assert!(parse_allowed_symbols_json(&json!(["069500"])).is_err());

        let targets = parse_targets_json(&json!({
            "targets": [{
                "instrument_id": "069500.KRX",
                "target_weight_ppm": 1_000_000,
                "close_krw": 10_000
            }]
        }))
        .unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].weight_ppm, 1_000_000);
        assert!(parse_targets_json(&json!([])).is_err());
        assert!(
            parse_targets_json(&json!([{
                "instrument_id": "069500.KRX",
                "target_weight_ppm": 1_000_001,
                "close_krw": 10_000
            }]))
            .is_err()
        );
        assert!(
            parse_targets_json(&json!([{
                "instrument_id": "069500.KRX",
                "target_weight_ppm": 1_000_000,
                "close_krw": 2_003
            }]))
            .is_err()
        );
    }

    #[test]
    fn single_order_cap_consistency_uses_ceiling_formula() {
        assert!(check_single_order_cap_consistency(
            1_500_000, 333_300, 500_000
        ));
        assert!(!check_single_order_cap_consistency(
            1_500_000, 495_000, 500_000
        ));
        assert!(check_single_order_cap_consistency(
            1_500_000, 495_000, 750_000
        ));
        assert!(!check_single_order_cap_consistency(0, 495_000, 750_000));
        assert!(!check_single_order_cap_consistency(1_500_000, 495_000, 0));
    }

    #[test]
    fn rebalance_due_handles_all_cadences_and_initial_deployment() {
        let as_of = date("2026-01-30");
        let next_month = date("2026-02-02");
        let same_month_as_of = date("2026-01-29");
        let same_month = date("2026-01-30");
        let same_week_later = date("2026-01-09");

        assert!(!is_rebalance_due(
            RebalanceCadence::MonthlyLastBday,
            as_of,
            as_of,
            None,
            "sha256:current",
            true,
            true
        ));
        assert!(!is_rebalance_due(
            RebalanceCadence::ManualOnly,
            as_of,
            next_month,
            None,
            "sha256:current",
            true,
            true
        ));

        for cadence in [
            RebalanceCadence::MonthlyLastBday,
            RebalanceCadence::WeeklyLastBday,
            RebalanceCadence::DailySignalChange,
        ] {
            assert!(
                is_rebalance_due(
                    cadence,
                    same_month_as_of,
                    same_month,
                    Some("sha256:current"),
                    "sha256:current",
                    true,
                    true
                ),
                "initial cash deployment should trigger for {cadence:?}"
            );
            assert!(
                !is_rebalance_due(
                    cadence,
                    same_month_as_of,
                    same_month,
                    Some("sha256:current"),
                    "sha256:current",
                    true,
                    false
                ),
                "no nonzero target should not trigger initial deployment"
            );
        }

        assert!(is_rebalance_due(
            RebalanceCadence::MonthlyLastBday,
            as_of,
            next_month,
            Some("sha256:prev"),
            "sha256:current",
            false,
            true
        ));
        assert!(!is_rebalance_due(
            RebalanceCadence::MonthlyLastBday,
            same_month_as_of,
            same_month,
            Some("sha256:prev"),
            "sha256:current",
            false,
            true
        ));
        assert!(is_rebalance_due(
            RebalanceCadence::MonthlyLastBday,
            date("2025-12-31"),
            date("2026-01-02"),
            Some("sha256:prev"),
            "sha256:current",
            false,
            true
        ));

        assert!(is_rebalance_due(
            RebalanceCadence::WeeklyLastBday,
            date("2026-01-02"),
            date("2026-01-05"),
            Some("sha256:prev"),
            "sha256:current",
            false,
            true
        ));
        assert!(!is_rebalance_due(
            RebalanceCadence::WeeklyLastBday,
            date("2026-01-05"),
            same_week_later,
            Some("sha256:prev"),
            "sha256:current",
            false,
            true
        ));

        assert!(is_rebalance_due(
            RebalanceCadence::DailySignalChange,
            as_of,
            next_month,
            None,
            "sha256:current",
            false,
            true
        ));
        assert!(is_rebalance_due(
            RebalanceCadence::DailySignalChange,
            as_of,
            next_month,
            Some("sha256:prev"),
            "sha256:current",
            false,
            true
        ));
        assert!(!is_rebalance_due(
            RebalanceCadence::DailySignalChange,
            as_of,
            next_month,
            Some("sha256:current"),
            "sha256:current",
            false,
            true
        ));
    }
}
