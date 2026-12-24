//! Strategy simulation/comparison service: curated panel loading, tax catalog
//! parsing, typed error mapping, and DB-vs-core universe consistency checks.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::OnceLock;

use chrono::Datelike;
use lagrange_core::domain::{DailyBar, InstrumentId, TradingDate};
use lagrange_core::ledger::{AccountProfile, SimulationResult};
use lagrange_core::registry::{
    RegistryError, StrategyDefinition, StrategyPanel, StrategyRegistry, TaxClass,
    builtin_tax_classes,
};
use lagrange_core::walkforward::{
    MAX_COMPARE_STRATEGIES, StrategyComparisonReport, compare_builtin_strategies,
    simulate_builtin_strategy,
};
use lagrange_store::db::{InstrumentCatalogRow, StrategyRegistryRow};
use lagrange_store::parquet::{ReadOnlyDataRoot, StoreError};

use crate::routes::ApiError;

pub(crate) fn account_profile_from_id(profile_id: &str) -> Option<AccountProfile> {
    match profile_id {
        "isa_15bp_buf200" => Some(AccountProfile::isa_15bp_buf200()),
        "kr_individual_buf200" => Some(AccountProfile::kr_individual_buf200()),
        "illustrative_10bp" => Some(AccountProfile::illustrative_10bp()),
        "zero_cost" => Some(AccountProfile::zero_cost()),
        _ => None,
    }
}

pub(crate) fn tax_classes_for_catalog(
    catalog: &[InstrumentCatalogRow],
) -> Result<BTreeMap<InstrumentId, TaxClass>, ApiError> {
    let mut tax_classes = builtin_tax_classes();
    for row in catalog {
        let instrument =
            InstrumentId::parse(&row.instrument_id).map_err(|_| ApiError::internal())?;
        let tax_class = row
            .tax_class
            .parse::<TaxClass>()
            .map_err(|_| ApiError::internal())?;
        tax_classes.insert(instrument, tax_class);
    }
    Ok(tax_classes)
}

fn latest_version_for_year(
    data: &ReadOnlyDataRoot,
    instrument: &InstrumentId,
    year: i32,
) -> Result<Option<u32>, ApiError> {
    let dir = data
        .root()
        .join("curated")
        .join("bars")
        .join("market=kr")
        .join(format!("symbol={}", instrument.canonical()))
        .join(format!("year={year:04}"));
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ApiError::internal()),
    };
    let mut best: Option<u32> = None;
    for entry in entries {
        let entry = entry.map_err(|_| ApiError::internal())?;
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(version) = name
            .strip_prefix("version=")
            .and_then(|raw| raw.parse::<u32>().ok())
        {
            best = Some(best.map_or(version, |current| current.max(version)));
        }
    }
    Ok(best)
}

pub(crate) fn read_instrument_bars(
    data: &ReadOnlyDataRoot,
    instrument: &InstrumentId,
) -> Result<Option<Vec<DailyBar>>, ApiError> {
    let symbol_dir = data
        .root()
        .join("curated")
        .join("bars")
        .join("market=kr")
        .join(format!("symbol={}", instrument.canonical()));
    let entries = match fs::read_dir(&symbol_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ApiError::internal()),
    };
    let mut years: Vec<i32> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| ApiError::internal())?;
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(year) = name
            .strip_prefix("year=")
            .and_then(|raw| raw.parse::<i32>().ok())
        {
            years.push(year);
        }
    }
    years.sort_unstable();
    let mut series: Vec<DailyBar> = Vec::new();
    for year in years {
        let Some(version) = latest_version_for_year(data, instrument, year)? else {
            continue;
        };
        let rows = match data.read_curated_symbol_bars("kr", instrument, year, version) {
            Ok(rows) => rows,
            Err(StoreError::NotFound { .. }) => continue,
            Err(_) => return Err(ApiError::internal()),
        };
        for row in rows {
            let volume = u64::try_from(row.volume).map_err(|_| ApiError::internal())?;
            let trading_value = row
                .trading_value
                .map(u64::try_from)
                .transpose()
                .map_err(|_| ApiError::internal())?;
            let adj_close = row.close;
            series.push(DailyBar {
                instrument_id: row.instrument_id,
                trading_date: row.trading_date,
                open: row.open,
                high: row.high,
                low: row.low,
                close: row.close,
                adj_close,
                volume,
                trading_value,
            });
        }
    }
    if series.is_empty() {
        return Ok(None);
    }
    series.sort_by_key(|bar| bar.trading_date);
    Ok(Some(series))
}

pub(crate) fn read_strategy_panel(
    data: &ReadOnlyDataRoot,
    instruments: &BTreeSet<InstrumentId>,
) -> Result<StrategyPanel, ApiError> {
    let mut bars: BTreeMap<InstrumentId, Vec<DailyBar>> = BTreeMap::new();
    for instrument in instruments {
        if let Some(series) = read_instrument_bars(data, instrument)? {
            bars.insert(instrument.clone(), series);
        }
    }
    Ok(StrategyPanel { bars })
}

pub(crate) fn common_trading_sessions(
    panel: &StrategyPanel,
    instruments: &[InstrumentId],
) -> Vec<TradingDate> {
    let mut intersection: Option<BTreeSet<TradingDate>> = None;
    for instrument in instruments {
        let Some(series) = panel.bars.get(instrument) else {
            return Vec::new();
        };
        let dates: BTreeSet<TradingDate> = series.iter().map(|bar| bar.trading_date).collect();
        intersection = Some(match intersection {
            None => dates,
            Some(previous) => previous.intersection(&dates).copied().collect(),
        });
    }
    intersection
        .map(|dates| dates.into_iter().collect())
        .unwrap_or_default()
}

pub(crate) fn monthly_inflow_dates(
    eval_dates: &[TradingDate],
    monthly_inflow_krw: i64,
) -> BTreeSet<TradingDate> {
    let mut inflow_dates = BTreeSet::new();
    if monthly_inflow_krw <= 0 {
        return inflow_dates;
    }
    let mut seen_months: BTreeSet<(i32, u32)> = BTreeSet::new();
    for date in eval_dates {
        let naive = date.as_naive();
        if seen_months.insert((naive.year(), naive.month())) {
            inflow_dates.insert(*date);
        }
    }
    inflow_dates
}

pub(crate) fn universe_mismatch_error() -> ApiError {
    ApiError::conflict(
        "UNIVERSE_MISMATCH",
        "strategy allowed universe differs from the core builtin definition",
    )
}

pub(crate) fn too_many_strategies_error() -> ApiError {
    static MESSAGE: OnceLock<String> = OnceLock::new();
    let message = MESSAGE.get_or_init(|| {
        format!("strategy comparison supports at most {MAX_COMPARE_STRATEGIES} strategies")
    });
    ApiError::bad_request("INVALID_COMPARE_REQUEST", message.as_str())
}

pub(crate) fn verify_registered_strategy_universe(
    row: &StrategyRegistryRow,
    definition: &StrategyDefinition,
) -> Result<(), ApiError> {
    let registry = StrategyRegistry::builtin();
    let Some(core_definition) = registry.definition(&definition.strategy_id) else {
        return Ok(());
    };
    let expected = core_definition.allowed_universe_sha256();
    if row.allowed_universe_sha256.as_str() != expected.as_str()
        || definition.allowed_universe_sha256() != expected
    {
        return Err(universe_mismatch_error());
    }
    Ok(())
}

pub(crate) fn map_simulation_error(error: RegistryError) -> ApiError {
    match error {
        RegistryError::UnknownStrategy(_) | RegistryError::NotRustBuiltin(_) => {
            ApiError::bad_request(
                "STRATEGY_NOT_SIMULATABLE",
                "strategy is not a supported rust builtin",
            )
        }
        RegistryError::UniverseMismatch { .. } => universe_mismatch_error(),
        _ => ApiError::bad_request(
            "SIMULATION_FAILED",
            "simulation failed for the requested inputs",
        ),
    }
}

pub(crate) fn map_compare_error(error: RegistryError) -> ApiError {
    match error {
        RegistryError::MissingBenchmark => ApiError::not_found(
            "BENCHMARK_DATA_NOT_FOUND",
            "risk-free benchmark curated data is not available",
        ),
        RegistryError::NoReadyStrategies => ApiError::not_found(
            "STRATEGY_DATA_NOT_FOUND",
            "no strategies have curated data available",
        ),
        RegistryError::EmptyCommonRange => ApiError::bad_request(
            "EMPTY_RANGE",
            "no common trading sessions in requested range",
        ),
        RegistryError::TooManyStrategies { .. } => ApiError::bad_request(
            "INVALID_COMPARE_REQUEST",
            "too many strategies requested for comparison",
        ),
        RegistryError::UniverseMismatch { .. } => universe_mismatch_error(),
        RegistryError::UnknownStrategy(_) | RegistryError::NotRustBuiltin(_) => {
            ApiError::bad_request(
                "COMPARISON_FAILED",
                "strategy comparison failed for the requested inputs",
            )
        }
        _ => ApiError::bad_request(
            "COMPARISON_FAILED",
            "strategy comparison failed for the requested inputs",
        ),
    }
}

pub(crate) fn run_builtin_simulation(
    data: &ReadOnlyDataRoot,
    strategy_id: &str,
    allowed_universe: &[InstrumentId],
    profile: &AccountProfile,
    tax_classes: &BTreeMap<InstrumentId, TaxClass>,
    start: Option<TradingDate>,
    end: Option<TradingDate>,
) -> Result<SimulationResult, ApiError> {
    let instruments: BTreeSet<InstrumentId> = allowed_universe.iter().cloned().collect();
    let panel = read_strategy_panel(data, &instruments)?;
    if allowed_universe
        .iter()
        .any(|instrument| panel.bars.get(instrument).is_none_or(Vec::is_empty))
    {
        return Err(ApiError::not_found(
            "ETF11_DATA_NOT_FOUND",
            "curated panel data is not available for the strategy universe",
        ));
    }
    let eval_dates: Vec<TradingDate> = common_trading_sessions(&panel, allowed_universe)
        .into_iter()
        .filter(|date| start.is_none_or(|value| *date >= value))
        .filter(|date| end.is_none_or(|value| *date <= value))
        .collect();
    if eval_dates.is_empty() {
        return Err(ApiError::bad_request(
            "EMPTY_RANGE",
            "no trading sessions in requested range",
        ));
    }
    let inflow_dates = monthly_inflow_dates(&eval_dates, profile.monthly_inflow_krw);
    simulate_builtin_strategy(
        strategy_id,
        &panel,
        &eval_dates,
        &inflow_dates,
        profile,
        tax_classes,
    )
    .map_err(map_simulation_error)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_strategy_comparison(
    data: &ReadOnlyDataRoot,
    candidate_ids: &[String],
    metadata_overrides: &BTreeMap<String, StrategyDefinition>,
    benchmark: &InstrumentId,
    instruments: &BTreeSet<InstrumentId>,
    profile: &AccountProfile,
    tax_classes: &BTreeMap<InstrumentId, TaxClass>,
    start: Option<TradingDate>,
    end: Option<TradingDate>,
    include_walk_forward: bool,
) -> Result<StrategyComparisonReport, ApiError> {
    let panel = read_strategy_panel(data, instruments)?;
    if panel.bars.get(benchmark).is_none_or(|bars| bars.is_empty()) {
        return Err(ApiError::not_found(
            "BENCHMARK_DATA_NOT_FOUND",
            "risk-free benchmark curated data is not available",
        ));
    }
    compare_builtin_strategies(
        candidate_ids,
        &panel,
        profile,
        tax_classes,
        start,
        end,
        include_walk_forward,
        Some(metadata_overrides),
    )
    .map_err(map_compare_error)
}
