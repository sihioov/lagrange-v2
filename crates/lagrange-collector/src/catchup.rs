//! One-shot idempotent EOD catch-up orchestration for ETF11 and Stock V2.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, FixedOffset, Timelike, Utc};
use lagrange_core::domain::{
    ContentHash, Currency, DailyBar, DomainError, FixedPoint, InstrumentId,
    KR_ETF_CORE_INSTRUMENTS, MINIMUM_OBSERVED_SESSIONS, Price, StockMembershipState, TradingDate,
    UtcTimestamp,
};
use lagrange_core::etf11::{
    Etf11Error, Etf11Panel, Etf11StrategyId, Etf11TargetSnapshot, Reason, compute_etf11_target,
};
use lagrange_core::registry::{
    RegistryError, StrategyDefinition, StrategyEngineKind, StrategyPanel, StrategyRegistry,
    StrategyStatus, compute_builtin_strategy_target, parse_allowed_symbols_json,
};
use lagrange_core::stock_v2::{StockV2AdmittedInput, StockV2Error, StockV2SignalSnapshot};
use lagrange_store::db::{
    DbError, NewEtf11Publication, PgAppRepo, StockUniverseRow, StrategyRegistryRow,
};
use lagrange_store::parquet::{
    CuratedBarRow, ReadOnlyDataRoot, StoreError, WritableDataRoot, bars_partition_path,
};
use lagrange_store::raw::{RawBatchWrite, RawStoreError};
use serde_json::Value;
use thiserror::Error;

use crate::kis_read::{HttpTransport, KisReadClient, KisReadError};
pub use crate::kis_read::{KsdActionClass, KsdPage};

const STOCK_V2_BACKFILL_CALENDAR_DAYS: i64 = 450;
const OVERLAP_CHANGED_CODE: &str = "INCREMENTAL_OVERLAP_CHANGED";

#[derive(Debug, Error)]
pub enum CatchupError {
    #[error(transparent)]
    KisRead(#[from] KisReadError),
    #[error("{0}")]
    Store(Box<StoreError>),
    #[error("{0}")]
    Db(Box<DbError>),
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error(transparent)]
    Etf11(#[from] Etf11Error),
    #[error(transparent)]
    StockV2(#[from] StockV2Error),
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error("halted non-cash corporate action {class} for {symbol}")]
    HaltedNonCashCorporateAction {
        class: KsdActionClass,
        symbol: String,
    },
    #[error("malformed JSON response")]
    MalformedJson,
    #[error("invalid response: {0}")]
    InvalidResponse(&'static str),
    #[error("missing response field: {0}")]
    MissingField(&'static str),
    #[error("broker rejected request")]
    BrokerRejected,
    #[error("invalid OHLCV envelope")]
    InvalidOhlcv,
    #[error("duplicate bar date")]
    DuplicateBarDate,
    #[error("incremental overlap changed for {symbol} on {date}")]
    OverlapChanged { symbol: String, date: TradingDate },
    #[error("missing required data: {0}")]
    MissingData(&'static str),
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),
    #[error("serialization error")]
    Serialization,
    #[error("arithmetic overflow")]
    Arithmetic,
    #[error("i/o error during {0}")]
    Io(&'static str),
}

impl From<StoreError> for CatchupError {
    fn from(error: StoreError) -> Self {
        Self::Store(Box::new(error))
    }
}

impl From<DbError> for CatchupError {
    fn from(error: DbError) -> Self {
        Self::Db(Box::new(error))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CatchUpScope {
    #[default]
    All,
    Etf11,
    StockV2,
}

impl CatchUpScope {
    pub const fn as_db_str(self) -> &'static str {
        match self {
            Self::All => "ALL",
            Self::Etf11 => "ETF11",
            Self::StockV2 => "STOCK_V2",
        }
    }

    pub const fn includes_etf11(self) -> bool {
        matches!(self, Self::All | Self::Etf11)
    }

    pub const fn includes_stock_v2(self) -> bool {
        matches!(self, Self::All | Self::StockV2)
    }
}

impl std::fmt::Display for CatchUpScope {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_db_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatchUpRequest {
    pub scope: CatchUpScope,
    pub as_of: Option<TradingDate>,
}

impl CatchUpRequest {
    pub const fn new(scope: CatchUpScope, as_of: Option<TradingDate>) -> Self {
        Self { scope, as_of }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatchUpSummary {
    pub scope: CatchUpScope,
    pub as_of: Option<TradingDate>,
    pub etf11_publications: usize,
    pub stock_v2_snapshot_published: bool,
    pub isolated_symbols: Vec<String>,
    pub skipped_unbackfilled_strategies: Vec<String>,
    pub kis_get_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBar {
    pub instrument_id: InstrumentId,
    pub trading_date: TradingDate,
    pub open: Price,
    pub high: Price,
    pub low: Price,
    pub close: Price,
    pub volume: u64,
    pub trading_value: Option<u64>,
}

impl ParsedBar {
    pub fn as_daily_bar(&self) -> Result<DailyBar, CatchupError> {
        Ok(DailyBar {
            instrument_id: self.instrument_id.clone(),
            trading_date: self.trading_date,
            open: self.open,
            high: self.high,
            low: self.low,
            close: self.close,
            adj_close: self.close,
            volume: self.volume,
            trading_value: self.trading_value,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KsdAuditOutcome {
    pub pages_inspected: usize,
    pub cash_dividend_rows: usize,
}

/// Parses KIS daily bars (`FHKST03010100`) from one `output2` response.
pub fn parse_kis_daily_bars(
    symbol: &InstrumentId,
    json_bytes: &[u8],
) -> Result<Vec<ParsedBar>, CatchupError> {
    let document = parse_json_value(json_bytes)?;
    let object = document
        .as_object()
        .ok_or(CatchupError::InvalidResponse("daily_bars"))?;
    match object.get("rt_cd").and_then(Value::as_str) {
        Some("0") => {}
        Some(_) => return Err(CatchupError::BrokerRejected),
        None => return Err(CatchupError::MissingField("rt_cd")),
    }
    let rows = object
        .get("output2")
        .and_then(Value::as_array)
        .ok_or(CatchupError::MissingField("output2"))?;
    let mut seen = BTreeSet::new();
    let mut bars = Vec::with_capacity(rows.len());
    for row in rows {
        let row = row
            .as_object()
            .ok_or(CatchupError::InvalidResponse("output2_row"))?;
        if row.is_empty() {
            continue;
        }
        let date_text = field_text(row, "stck_bsop_date")?;
        let trading_date = parse_compact_date(date_text)?;
        let open = parse_price_field(row, "stck_oprc")?;
        let high = parse_price_field(row, "stck_hgpr")?;
        let low = parse_price_field(row, "stck_lwpr")?;
        let close = parse_price_field(row, "stck_clpr")?;
        let volume = parse_u64_field(row, "acml_vol")?;
        let trading_value = match row.get("acml_tr_pbmn") {
            None | Some(Value::Null) => None,
            Some(value) => match scalar_text(value) {
                Some(text) if !text.is_empty() => Some(
                    text.replace(',', "")
                        .parse::<u64>()
                        .map_err(|_| CatchupError::InvalidResponse("acml_tr_pbmn"))?,
                ),
                _ => None,
            },
        };
        if low > high || open < low || open > high || close < low || close > high {
            return Err(CatchupError::InvalidOhlcv);
        }
        if !seen.insert(trading_date) {
            return Err(CatchupError::DuplicateBarDate);
        }
        bars.push(ParsedBar {
            instrument_id: symbol.clone(),
            trading_date,
            open,
            high,
            low,
            close,
            volume,
            trading_value,
        });
    }
    if !rows.is_empty() && bars.is_empty() {
        return Err(CatchupError::MissingData("daily_bars"));
    }
    bars.sort_by_key(|bar| bar.trading_date);
    Ok(bars)
}

/// Audit KSD pages under the `PRICE_RETURN_ONLY` boundary: cash-only dividend
/// rows are allowed, every other non-empty `output1` row halts fail-closed.
pub fn inspect_ksd_actions(pages: &[KsdPage]) -> Result<KsdAuditOutcome, CatchupError> {
    let mut outcome = KsdAuditOutcome::default();
    for page in pages {
        let document = parse_json_value(&page.body)?;
        let object = document
            .as_object()
            .ok_or(CatchupError::InvalidResponse("ksd_page"))?;
        match object.get("rt_cd").and_then(Value::as_str) {
            Some("0") => {}
            Some(_) => return Err(CatchupError::BrokerRejected),
            None => return Err(CatchupError::MissingField("rt_cd")),
        }
        let rows = ksd_output_rows(object)?;
        outcome.pages_inspected += 1;
        for row in rows {
            let row = row
                .as_object()
                .ok_or(CatchupError::InvalidResponse("ksd_row"))?;
            if row.is_empty() {
                continue;
            }
            if page.class != KsdActionClass::Dividend {
                return Err(CatchupError::HaltedNonCashCorporateAction {
                    class: page.class,
                    symbol: page.symbol.clone(),
                });
            }
            let rate = parse_dividend_stock_rate(row)?;
            if rate.is_positive() {
                return Err(CatchupError::HaltedNonCashCorporateAction {
                    class: page.class,
                    symbol: page.symbol.clone(),
                });
            }
            outcome.cash_dividend_rows += 1;
        }
    }
    Ok(outcome)
}

/// Returns the earliest overlapping trading date whose OHLCV differs.
pub fn detect_stock_v2_overlap_conflict(
    existing: &[DailyBar],
    incoming: &[DailyBar],
) -> Option<TradingDate> {
    let existing_by_date = existing
        .iter()
        .map(|bar| (bar.trading_date, bar))
        .collect::<BTreeMap<_, _>>();
    let mut conflict = None;
    for bar in incoming {
        let Some(prior) = existing_by_date.get(&bar.trading_date) else {
            continue;
        };
        if !bars_equal(prior, bar)
            && conflict.is_none_or(|date: TradingDate| bar.trading_date < date)
        {
            conflict = Some(bar.trading_date);
        }
    }
    conflict
}

/// Computes all six ETF11 strategy publications from the latest curated
/// version of each symbol/year partition.
pub fn compute_etf11_publications_from_root(
    root: &ReadOnlyDataRoot,
    as_of: TradingDate,
) -> Result<Vec<NewEtf11Publication>, CatchupError> {
    let mut bars = BTreeMap::new();
    for symbol in KR_ETF_CORE_INSTRUMENTS {
        let instrument = InstrumentId::parse(symbol)?;
        let rows = load_latest_curated_rows(root, &instrument)?;
        if rows.is_empty() {
            return Err(CatchupError::MissingData("etf11_curated_bars"));
        }
        let mut series = Vec::with_capacity(rows.len());
        for row in rows {
            if row.instrument_id != instrument {
                return Err(CatchupError::InvalidResponse("instrument_id"));
            }
            series.push(curated_row_to_daily(&row)?);
        }
        series.sort_by_key(|bar| bar.trading_date);
        if series
            .windows(2)
            .any(|pair| pair[0].trading_date >= pair[1].trading_date)
        {
            return Err(CatchupError::DuplicateBarDate);
        }
        bars.insert(instrument, series);
    }
    let panel = Etf11Panel::new(bars)?;
    let data_manifest_sha256 = match root.verify_raw_manifest("kis", "kr") {
        Ok(report) => report.manifest_sha256.as_str().to_owned(),
        Err(StoreError::Raw(RawStoreError::ManifestNotFound { .. })) => ContentHash::from_bytes(
            &serde_json::to_vec(panel.bars()).map_err(|_| CatchupError::Serialization)?,
        )
        .as_str()
        .to_owned(),
        Err(error) => return Err(error.into()),
    };

    let allowed_universe_sha256 = Some(
        ContentHash::from_bytes(
            &serde_json::to_vec(&KR_ETF_CORE_INSTRUMENTS)
                .map_err(|_| CatchupError::Serialization)?,
        )
        .as_str()
        .to_owned(),
    );
    let mut publications = Vec::with_capacity(Etf11StrategyId::ALL.len());
    for strategy in Etf11StrategyId::ALL {
        let snapshot = compute_etf11_target(strategy, &panel, as_of)?;
        let cash_weight_ppm =
            i32::try_from(snapshot.cash_weight_ppm.get()).map_err(|_| CatchupError::Arithmetic)?;
        publications.push(NewEtf11Publication {
            as_of: as_of.as_naive(),
            strategy_id: snapshot.strategy_id.clone(),
            strategy_version: snapshot.strategy_version.clone(),
            cash_weight_ppm,
            targets_json: etf11_targets_json(&snapshot),
            portfolio_reasons_json: etf11_reasons_json(&snapshot.portfolio_reasons),
            data_manifest_sha256: data_manifest_sha256.clone(),
            target_snapshot_sha256: snapshot.target_snapshot_sha256.as_str().to_owned(),
            signal_source: "RULE_ENGINE".to_owned(),
            allowed_universe_sha256: allowed_universe_sha256.clone(),
        });
    }
    Ok(publications)
}

/// Computes one publication per active registered `RUST_BUILTIN` strategy
/// from the same curated strategy panel.
pub fn compute_registered_publications_from_root(
    root: &ReadOnlyDataRoot,
    strategies: &[StrategyRegistryRow],
    as_of: TradingDate,
) -> Result<Vec<NewEtf11Publication>, CatchupError> {
    if strategies.is_empty() {
        return Ok(Vec::new());
    }
    let mut universe = BTreeSet::new();
    for row in strategies {
        for instrument in parse_allowed_symbols_json(&row.allowed_universe_json)? {
            universe.insert(instrument);
        }
    }
    let mut bars = BTreeMap::new();
    for instrument in universe {
        let rows = load_latest_curated_rows(root, &instrument)?;
        if rows.is_empty() {
            return Err(CatchupError::MissingData("strategy_curated_bars"));
        }
        let mut series = Vec::with_capacity(rows.len());
        for row in rows {
            if row.instrument_id != instrument {
                return Err(CatchupError::InvalidResponse("instrument_id"));
            }
            series.push(curated_row_to_daily(&row)?);
        }
        series.sort_by_key(|bar| bar.trading_date);
        if series
            .windows(2)
            .any(|pair| pair[0].trading_date >= pair[1].trading_date)
        {
            return Err(CatchupError::DuplicateBarDate);
        }
        bars.insert(instrument, series);
    }
    let panel = StrategyPanel::new(bars)?;
    let data_manifest_sha256 = match root.verify_raw_manifest("kis", "kr") {
        Ok(report) => report.manifest_sha256.as_str().to_owned(),
        Err(StoreError::Raw(RawStoreError::ManifestNotFound { .. })) => ContentHash::from_bytes(
            &serde_json::to_vec(panel.bars()).map_err(|_| CatchupError::Serialization)?,
        )
        .as_str()
        .to_owned(),
        Err(error) => return Err(error.into()),
    };

    let core_registry = StrategyRegistry::builtin();
    let mut publications = Vec::with_capacity(strategies.len());
    for row in strategies {
        let definition = row.to_definition()?;
        let core_definition = core_registry
            .definition(&row.strategy_id)
            .ok_or_else(|| RegistryError::UnknownStrategy(row.strategy_id.clone()))?;
        verify_strategy_universe_consistency(row, &definition, core_definition)?;
        let snapshot = compute_builtin_strategy_target(&row.strategy_id, &panel, as_of)?;
        let cash_weight_ppm =
            i32::try_from(snapshot.cash_weight_ppm.get()).map_err(|_| CatchupError::Arithmetic)?;
        publications.push(NewEtf11Publication {
            as_of: as_of.as_naive(),
            strategy_id: snapshot.strategy_id.clone(),
            strategy_version: snapshot.strategy_version.clone(),
            cash_weight_ppm,
            targets_json: etf11_targets_json(&snapshot),
            portfolio_reasons_json: etf11_reasons_json(&snapshot.portfolio_reasons),
            data_manifest_sha256: data_manifest_sha256.clone(),
            target_snapshot_sha256: snapshot.target_snapshot_sha256.as_str().to_owned(),
            signal_source: "RULE_ENGINE".to_owned(),
            allowed_universe_sha256: Some(row.allowed_universe_sha256.clone()),
        });
    }
    Ok(publications)
}

/// Offset-aware confirmed ETF11 date: after 16:35 KST today, otherwise yesterday.
pub fn confirmed_etf11_as_of(now_utc: DateTime<Utc>) -> TradingDate {
    let kst = kst_time(now_utc);
    let today = TradingDate::from_naive(kst.date_naive());
    let after_close = kst.hour() > 16 || (kst.hour() == 16 && kst.minute() >= 35);
    if after_close {
        today
    } else {
        today.checked_add_days(-1).unwrap_or(today)
    }
}

fn kst_time(now_utc: DateTime<Utc>) -> DateTime<FixedOffset> {
    let offset = FixedOffset::east_opt(9 * 3600).expect("valid KST offset");
    now_utc.with_timezone(&offset)
}

/// Fail-closed guard for `catch-up`: an active collectible strategy universe
/// must already have curated history from `backfill-etf` before any one-day
/// incremental fetch or publication is allowed to run.
pub(crate) fn ensure_initial_backfill_present(
    root: &ReadOnlyDataRoot,
    universe: &BTreeSet<InstrumentId>,
) -> Result<(), CatchupError> {
    for instrument in universe {
        if load_latest_curated_rows(root, instrument)?.is_empty() {
            return Err(CatchupError::MissingData("initial_backfill_required"));
        }
    }
    Ok(())
}

fn verify_strategy_universe_consistency(
    row: &StrategyRegistryRow,
    definition: &StrategyDefinition,
    core_definition: &StrategyDefinition,
) -> Result<(), CatchupError> {
    let expected = core_definition.allowed_universe_sha256();
    if row.allowed_universe_sha256 != expected.as_str()
        || definition.allowed_universe_sha256() != expected
    {
        return Err(RegistryError::UniverseMismatch {
            strategy_id: row.strategy_id.clone(),
        }
        .into());
    }
    Ok(())
}

#[derive(Debug)]
struct Etf11CatchupPlan {
    ready_strategies: Vec<StrategyRegistryRow>,
    universe: BTreeSet<InstrumentId>,
    skipped_unbackfilled_strategies: Vec<String>,
}

fn plan_etf11_catchup(
    root: &ReadOnlyDataRoot,
    registry_rows: &[StrategyRegistryRow],
) -> Result<Etf11CatchupPlan, CatchupError> {
    let mut active = Vec::new();
    for row in registry_rows {
        let definition = row.to_definition()?;
        if definition.engine_kind == StrategyEngineKind::RustBuiltin
            && definition.status.is_collectible()
        {
            active.push((row.clone(), definition));
        }
    }
    let had_collectible = !active.is_empty();
    let core_registry = StrategyRegistry::builtin();
    let mut curated_presence: BTreeMap<InstrumentId, bool> = BTreeMap::new();
    let mut ready_strategies = Vec::new();
    let mut universe = BTreeSet::new();
    let mut skipped_unbackfilled_strategies = Vec::new();
    for (row, definition) in active {
        let mut unbackfilled = false;
        for instrument in &definition.allowed_universe {
            let present = match curated_presence.get(instrument) {
                Some(present) => *present,
                None => {
                    let present = !load_latest_curated_rows(root, instrument)?.is_empty();
                    curated_presence.insert(instrument.clone(), present);
                    present
                }
            };
            if !present {
                unbackfilled = true;
            }
        }
        if unbackfilled {
            match definition.status {
                StrategyStatus::VtsEligible | StrategyStatus::LiveEligible => {
                    return Err(CatchupError::MissingData("initial_backfill_required"));
                }
                StrategyStatus::Shadow => {
                    skipped_unbackfilled_strategies.push(row.strategy_id.clone());
                }
                StrategyStatus::Research | StrategyStatus::Deprecated => {}
            }
            continue;
        }
        let core_definition = core_registry
            .definition(&row.strategy_id)
            .ok_or_else(|| RegistryError::UnknownStrategy(row.strategy_id.clone()))?;
        verify_strategy_universe_consistency(&row, &definition, core_definition)?;
        universe.extend(definition.allowed_universe.iter().cloned());
        ready_strategies.push(row);
    }
    if !had_collectible {
        for symbol in KR_ETF_CORE_INSTRUMENTS {
            universe.insert(InstrumentId::parse(symbol)?);
        }
    }
    ensure_initial_backfill_present(root, &universe)?;
    Ok(Etf11CatchupPlan {
        ready_strategies,
        universe,
        skipped_unbackfilled_strategies,
    })
}

pub async fn run_catchup<T: HttpTransport>(
    root: &WritableDataRoot,
    repo: &PgAppRepo,
    client: &KisReadClient<T>,
    request: CatchUpRequest,
) -> Result<CatchUpSummary, CatchupError> {
    let run_date = request.as_of.map(|date| date.as_naive());
    let run = repo
        .start_collector_run(request.scope.as_db_str(), run_date, run_date)
        .await?;
    match run_catchup_inner(root, repo, client, request).await {
        Ok(summary) => {
            let get_count = i32::try_from(summary.kis_get_count).unwrap_or(i32::MAX);
            repo.finish_collector_run(run.run_id, "SUCCEEDED", get_count, None, None)
                .await?;
            Ok(summary)
        }
        Err(error) => {
            let get_count = i32::try_from(client.kis_get_count()).unwrap_or(i32::MAX);
            let (status, halt_code, error_code) = error_run_fields(&error);
            let _ = repo
                .finish_collector_run(
                    run.run_id,
                    status,
                    get_count,
                    halt_code.as_deref(),
                    error_code.as_deref(),
                )
                .await;
            Err(error)
        }
    }
}

async fn run_catchup_inner<T: HttpTransport>(
    root: &WritableDataRoot,
    repo: &PgAppRepo,
    client: &KisReadClient<T>,
    request: CatchUpRequest,
) -> Result<CatchUpSummary, CatchupError> {
    let now = Utc::now();
    let today = TradingDate::from_naive(kst_time(now).date_naive());
    let requested_ceiling = request.as_of.unwrap_or_else(|| confirmed_etf11_as_of(now));
    let calendar_ceiling = if requested_ceiling > today {
        requested_ceiling
    } else {
        today
    };
    refresh_calendar_if_needed(root, repo, client, today, calendar_ceiling).await?;

    let etf11_as_of = repo
        .latest_open_trading_date(requested_ceiling.as_naive())
        .await?
        .map(TradingDate::from_naive)
        .ok_or(CatchupError::MissingData("etf11_as_of"))?;

    let mut summary = CatchUpSummary {
        scope: request.scope,
        as_of: Some(etf11_as_of),
        etf11_publications: 0,
        stock_v2_snapshot_published: false,
        isolated_symbols: Vec::new(),
        skipped_unbackfilled_strategies: Vec::new(),
        kis_get_count: 0,
    };

    if request.scope.includes_etf11() {
        run_etf11_phase(root, repo, client, etf11_as_of, &mut summary).await?;
    }
    if request.scope.includes_stock_v2() {
        let stock_ceiling = etf11_as_of.checked_add_days(-1)?;
        let stock_v2_as_of = repo
            .latest_open_trading_date(stock_ceiling.as_naive())
            .await?
            .map(TradingDate::from_naive)
            .ok_or(CatchupError::MissingData("stock_v2_as_of"))?;
        run_stock_v2_phase(root, repo, client, stock_v2_as_of, &mut summary).await?;
    }
    summary.kis_get_count = client.kis_get_count();
    Ok(summary)
}

async fn refresh_calendar_if_needed<T: HttpTransport>(
    root: &WritableDataRoot,
    repo: &PgAppRepo,
    client: &KisReadClient<T>,
    today: TradingDate,
    ceiling: TradingDate,
) -> Result<(), CatchupError> {
    let latest = repo.latest_calendar_date().await?;
    if latest.is_some_and(|date| date >= ceiling.as_naive()) {
        return Ok(());
    }
    // On a cold database, query starting 7 days before today so one single-page
    // `chk-holiday` response (~24 days) covers T-1 (Stock V2) as well as today.
    let base_date = if latest.is_none() {
        today.checked_add_days(-7)?
    } else {
        today
    };
    let reply = client.fetch_calendar_once(base_date).await?;
    let rows = parse_calendar_response(&reply.body)?;
    let raw_hash = ContentHash::from_bytes(&reply.body);
    let entry = root.commit_raw_batch(
        RawBatchWrite::new("kis", "kr", today).with_file("calendar.json", reply.body),
    )?;
    for (date, is_open) in rows {
        repo.upsert_trading_calendar_day(
            date.as_naive(),
            is_open,
            entry.batch_id,
            raw_hash.as_str(),
        )
        .await?;
    }
    Ok(())
}

async fn run_etf11_phase<T: HttpTransport>(
    root: &WritableDataRoot,
    repo: &PgAppRepo,
    client: &KisReadClient<T>,
    as_of: TradingDate,
    summary: &mut CatchUpSummary,
) -> Result<(), CatchupError> {
    let registry = repo.list_strategy_registry().await?;
    let plan = plan_etf11_catchup(&root.as_read_only(), &registry)?;
    summary
        .skipped_unbackfilled_strategies
        .extend(plan.skipped_unbackfilled_strategies);

    let mut need_fetch = Vec::new();
    for instrument in &plan.universe {
        let rows = load_latest_curated_rows(&root.as_read_only(), instrument)?;
        if rows.last().is_none_or(|row| row.trading_date < as_of) {
            need_fetch.push(instrument.clone());
        }
    }
    if !need_fetch.is_empty() {
        fetch_and_persist_symbol_bars(root, client, &need_fetch, as_of).await?;
    }

    let mut needs_publish = false;
    for row in &plan.ready_strategies {
        if repo
            .get_etf11_publication(&row.strategy_id, Some(as_of.as_naive()))
            .await?
            .is_none()
        {
            needs_publish = true;
            break;
        }
    }
    if needs_publish {
        let publications = compute_registered_publications_from_root(
            &root.as_read_only(),
            &plan.ready_strategies,
            as_of,
        )?;
        let published = repo.publish_etf11_batch(&publications).await?;
        summary.etf11_publications += published.len();
    }
    Ok(())
}

async fn fetch_and_persist_symbol_bars<T: HttpTransport>(
    root: &WritableDataRoot,
    client: &KisReadClient<T>,
    instruments: &[InstrumentId],
    latest: TradingDate,
) -> Result<(), CatchupError> {
    let mut raw_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut fetched: BTreeMap<InstrumentId, Vec<(ParsedBar, ContentHash)>> = BTreeMap::new();
    for instrument in instruments {
        let existing = load_latest_curated_rows(&root.as_read_only(), instrument)?;
        let earliest = match existing.last() {
            Some(row) => row.trading_date.checked_add_days(1)?,
            None => latest,
        };
        if earliest > latest {
            continue;
        }
        let symbol = instrument.canonical();
        let daily_replies = client
            .fetch_daily_bars(instrument, earliest, latest, "1")
            .await?;
        let ksd_pages = client
            .fetch_etf11_ksd_actions(instrument, earliest, latest)
            .await?;
        inspect_ksd_actions(&ksd_pages)?;
        let reference = client.fetch_reference_price(instrument).await?;

        let mut symbol_bars = Vec::new();
        for (index, reply) in daily_replies.into_iter().enumerate() {
            let raw_hash = ContentHash::from_bytes(&reply.body);
            for bar in parse_kis_daily_bars(instrument, &reply.body)? {
                if bar.trading_date >= earliest && bar.trading_date <= latest {
                    symbol_bars.push((bar, raw_hash.clone()));
                }
            }
            raw_files.push((format!("daily-{symbol}-{:02}.json", index + 1), reply.body));
        }
        raw_files.push((format!("reference-{symbol}.json"), reference.body));
        let mut class_counts: BTreeMap<KsdActionClass, usize> = BTreeMap::new();
        for page in ksd_pages {
            let count = class_counts.entry(page.class).or_insert(0);
            *count += 1;
            raw_files.push((
                format!("ksd-{}-{symbol}-{:02}.json", page.class.as_str(), *count),
                page.body,
            ));
        }
        fetched.insert(instrument.clone(), symbol_bars);
    }
    if raw_files.is_empty() {
        return Ok(());
    }

    let entry = {
        let mut batch = RawBatchWrite::new("kis", "kr", latest);
        for (name, bytes) in raw_files {
            batch = batch.with_file(name, bytes);
        }
        root.commit_raw_batch(batch)?
    };
    let batch_id = entry.batch_id.to_string();
    let ingested_at = UtcTimestamp::now();

    for (instrument, bars) in fetched {
        let existing = load_latest_curated_rows(&root.as_read_only(), &instrument)?;
        merge_and_write_curated_rows(root, &instrument, existing, &bars, &batch_id, ingested_at)?;
    }
    Ok(())
}

pub(crate) fn merge_and_write_curated_rows(
    root: &WritableDataRoot,
    instrument: &InstrumentId,
    existing: Vec<CuratedBarRow>,
    incoming: &[(ParsedBar, ContentHash)],
    batch_id: &str,
    ingested_at: UtcTimestamp,
) -> Result<usize, CatchupError> {
    let existing_daily = existing
        .iter()
        .map(curated_row_to_daily)
        .collect::<Result<Vec<_>, _>>()?;
    let incoming_daily = incoming
        .iter()
        .map(|(bar, _)| bar.as_daily_bar())
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(date) = detect_stock_v2_overlap_conflict(&existing_daily, &incoming_daily) {
        return Err(CatchupError::OverlapChanged {
            symbol: instrument.canonical(),
            date,
        });
    }
    let mut by_date = existing
        .into_iter()
        .map(|row| (row.trading_date, row))
        .collect::<BTreeMap<_, _>>();
    let mut affected_years = BTreeSet::new();
    let mut added_count = 0usize;
    for (bar, raw_hash) in incoming {
        if by_date.contains_key(&bar.trading_date) {
            continue;
        }
        affected_years.insert(bar.trading_date.as_naive().year());
        by_date.insert(
            bar.trading_date,
            parsed_to_curated_row(bar, raw_hash.clone(), batch_id, ingested_at)?,
        );
        added_count += 1;
    }
    for year in affected_years {
        let year_rows = by_date
            .values()
            .filter(|row| row.trading_date.as_naive().year() == year)
            .cloned()
            .collect::<Vec<_>>();
        let current_version =
            latest_version(root.as_read_only().root(), instrument, year)?.unwrap_or(0);
        let next_version = current_version
            .checked_add(1)
            .ok_or(CatchupError::Arithmetic)?;
        write_curated_rows_for_version(root, instrument, next_version, &year_rows)?;
    }
    Ok(added_count)
}

async fn run_stock_v2_phase<T: HttpTransport>(
    root: &WritableDataRoot,
    repo: &PgAppRepo,
    client: &KisReadClient<T>,
    as_of: TradingDate,
    summary: &mut CatchUpSummary,
) -> Result<(), CatchupError> {
    let stocks = repo.list_stock_universe().await?;
    for stock in stocks {
        if stock.state == "DISABLED" || stock.isolated_from_signals {
            continue;
        }
        let instrument = InstrumentId::parse(&stock.instrument_id)?;
        let current_generation =
            u64::try_from(stock.generation).map_err(|_| CatchupError::Arithmetic)?;
        let existing_rows =
            read_stock_v2_curated_rows(&root.as_read_only(), &instrument, current_generation)?;
        let had_existing = !existing_rows.is_empty();
        let existing_daily = existing_rows
            .iter()
            .map(curated_row_to_daily)
            .collect::<Result<Vec<_>, _>>()?;

        let (from, to) = if stock.state == "READY" {
            match stock.last_observed_date {
                Some(last) => {
                    if last >= as_of.as_naive() {
                        continue;
                    }
                    (TradingDate::from_naive(last), as_of)
                }
                None => (
                    as_of.checked_add_days(-STOCK_V2_BACKFILL_CALENDAR_DAYS)?,
                    as_of,
                ),
            }
        } else if stock.state == "FAILED" {
            continue;
        } else {
            (
                as_of.checked_add_days(-STOCK_V2_BACKFILL_CALENDAR_DAYS)?,
                as_of,
            )
        };
        if from > to {
            continue;
        }

        let daily_replies = client.fetch_daily_bars(&instrument, from, to, "1").await?;
        let reference = client.fetch_reference_price(&instrument).await?;
        let mut raw_files = Vec::new();
        let mut parsed_with_hash = Vec::new();
        for (index, reply) in daily_replies.into_iter().enumerate() {
            let raw_hash = ContentHash::from_bytes(&reply.body);
            for bar in parse_kis_daily_bars(&instrument, &reply.body)? {
                parsed_with_hash.push((bar, raw_hash.clone()));
            }
            raw_files.push((
                format!("daily-{}-{:02}.json", instrument.symbol(), index + 1),
                reply.body,
            ));
        }
        raw_files.push((
            format!("reference-{}.json", instrument.symbol()),
            reference.body,
        ));
        let entry = {
            let mut batch = RawBatchWrite::new("kis", "kr", as_of);
            for (name, bytes) in raw_files {
                batch = batch.with_file(name, bytes);
            }
            root.commit_raw_batch(batch)?
        };
        let batch_id = entry.batch_id.to_string();
        let raw_manifest_sha = ContentHash::from_bytes(
            &serde_json::to_vec(&entry).map_err(|_| CatchupError::Serialization)?,
        );
        let ingested_at = UtcTimestamp::now();
        let incoming_daily = parsed_with_hash
            .iter()
            .map(|(bar, _)| bar.as_daily_bar())
            .collect::<Result<Vec<_>, _>>()?;

        if stock.state == "READY"
            && !existing_daily.is_empty()
            && detect_stock_v2_overlap_conflict(&existing_daily, &incoming_daily).is_some()
        {
            repo.update_stock_state(
                &stock.instrument_id,
                &stock.state,
                stock.generation,
                stock.last_observed_date,
                stock.observed_sessions,
                true,
                Some(OVERLAP_CHANGED_CODE),
                true,
                stock.raw_manifest_sha256.as_deref(),
                stock.parquet_sha256.as_deref(),
            )
            .await?;
            summary.isolated_symbols.push(stock.instrument_id.clone());
            continue;
        }

        let mut by_date = existing_rows
            .into_iter()
            .map(|row| (row.trading_date, row))
            .collect::<BTreeMap<_, _>>();
        let mut added_new = false;
        for (bar, raw_hash) in &parsed_with_hash {
            if by_date.contains_key(&bar.trading_date) {
                continue;
            }
            by_date.insert(
                bar.trading_date,
                parsed_to_curated_row(bar, raw_hash.clone(), &batch_id, ingested_at)?,
            );
            added_new = true;
        }
        if !added_new {
            continue;
        }
        let merged_rows = by_date.values().cloned().collect::<Vec<_>>();
        let new_generation = if had_existing {
            current_generation
                .checked_add(1)
                .ok_or(CatchupError::Arithmetic)?
        } else {
            current_generation.max(1)
        };
        let version = u32::try_from(new_generation).map_err(|_| CatchupError::Arithmetic)?;
        let parquet_sha = write_curated_rows_for_version(root, &instrument, version, &merged_rows)?;
        let sessions = i32::try_from(merged_rows.len()).map_err(|_| CatchupError::Arithmetic)?;
        let state = if merged_rows.len() >= MINIMUM_OBSERVED_SESSIONS as usize {
            "READY"
        } else {
            "INSUFFICIENT_HISTORY"
        };
        let new_generation_i64 =
            i64::try_from(new_generation).map_err(|_| CatchupError::Arithmetic)?;
        let raw_manifest_sha_text = raw_manifest_sha.as_str().to_owned();
        repo.update_stock_state(
            &stock.instrument_id,
            state,
            new_generation_i64,
            merged_rows.last().map(|row| row.trading_date.as_naive()),
            sessions,
            false,
            None,
            true,
            Some(raw_manifest_sha_text.as_str()),
            Some(parquet_sha.as_str()),
        )
        .await?;
    }

    let universe = repo.list_stock_universe().await?;
    let mut inputs = Vec::with_capacity(universe.len());
    for row in &universe {
        let instrument = InstrumentId::parse(&row.instrument_id)?;
        let generation = u64::try_from(row.generation).map_err(|_| CatchupError::Arithmetic)?;
        let bars = match root
            .as_read_only()
            .read_stock_v2_bars(&instrument, generation)
        {
            Ok(bars) => bars,
            Err(StoreError::NotFound { .. }) => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        inputs.push(StockV2AdmittedInput {
            instrument_id: instrument,
            active: row.state != "DISABLED",
            state: parse_membership_state(&row.state)?,
            isolated_from_signals: row.isolated_from_signals,
            generation,
            bars,
        });
    }
    let snapshot = StockV2SignalSnapshot::compute(&inputs, as_of)?;
    let rows_json =
        serde_json::to_value(&snapshot.rows).map_err(|_| CatchupError::Serialization)?;
    let exclusions_json =
        serde_json::to_value(&snapshot.exclusions).map_err(|_| CatchupError::Serialization)?;
    repo.publish_stock_signal_snapshot(
        as_of.as_naive(),
        snapshot.universe_sha256.as_str(),
        snapshot.content_sha256.as_str(),
        &rows_json,
        &exclusions_json,
    )
    .await?;
    summary.stock_v2_snapshot_published = true;
    Ok(())
}

/// Writes immutable generation `generation + 1` Parquet for one stock and
/// clears `isolated_from_signals`.
pub async fn run_correct_generation(
    root: &WritableDataRoot,
    repo: &PgAppRepo,
    instrument: &InstrumentId,
    new_bars: &[CuratedBarRow],
) -> Result<StockUniverseRow, CatchupError> {
    let run = repo
        .start_collector_run("CORRECT_GENERATION", None, None)
        .await?;
    let outcome: Result<StockUniverseRow, CatchupError> = async {
        let universe = repo.list_stock_universe().await?;
        let current = universe
            .into_iter()
            .find(|row| row.instrument_id == instrument.canonical())
            .ok_or_else(|| CatchupError::from(DbError::NotFound))?;
        if new_bars.is_empty() {
            return Err(CatchupError::MissingData("correct_generation_bars"));
        }
        let new_generation = current
            .generation
            .checked_add(1)
            .ok_or(CatchupError::Arithmetic)?;
        let version = u32::try_from(new_generation).map_err(|_| CatchupError::Arithmetic)?;
        let mut sorted = new_bars.to_vec();
        for row in &sorted {
            if row.instrument_id != *instrument {
                return Err(CatchupError::InvalidResponse("instrument_id"));
            }
        }
        sorted.sort_by_key(|row| row.trading_date);
        if sorted
            .windows(2)
            .any(|pair| pair[0].trading_date >= pair[1].trading_date)
        {
            return Err(CatchupError::DuplicateBarDate);
        }
        let parquet_sha = write_curated_rows_for_version(root, instrument, version, &sorted)?;
        let sessions = i32::try_from(sorted.len()).map_err(|_| CatchupError::Arithmetic)?;
        let state = if sorted.len() >= MINIMUM_OBSERVED_SESSIONS as usize {
            "READY"
        } else {
            "INSUFFICIENT_HISTORY"
        };
        let updated = repo
            .update_stock_state(
                &instrument.canonical(),
                state,
                new_generation,
                sorted.last().map(|row| row.trading_date.as_naive()),
                sessions,
                false,
                None,
                true,
                current.raw_manifest_sha256.as_deref(),
                Some(parquet_sha.as_str()),
            )
            .await?;
        Ok(updated)
    }
    .await;
    match outcome {
        Ok(row) => {
            repo.finish_collector_run(run.run_id, "SUCCEEDED", 0, None, None)
                .await?;
            Ok(row)
        }
        Err(error) => {
            let _ = repo
                .finish_collector_run(
                    run.run_id,
                    "FAILED",
                    0,
                    None,
                    Some("CORRECT_GENERATION_FAILED"),
                )
                .await;
            Err(error)
        }
    }
}

/// Loads one stock generation's curated rows across every year partition.
pub fn read_stock_v2_curated_rows(
    root: &ReadOnlyDataRoot,
    instrument: &InstrumentId,
    generation: u64,
) -> Result<Vec<CuratedBarRow>, CatchupError> {
    let version = u32::try_from(generation).map_err(|_| CatchupError::Arithmetic)?;
    let mut rows = Vec::new();
    for year in discover_years(root.root(), instrument)? {
        let path = bars_partition_path(root.root(), "kr", instrument, year, version);
        if !path.exists() {
            continue;
        }
        let mut part = root.read_bars_file(&path)?;
        rows.append(&mut part);
    }
    rows.sort_by_key(|row| row.trading_date);
    Ok(rows)
}

pub(crate) fn error_run_fields(
    error: &CatchupError,
) -> (&'static str, Option<String>, Option<String>) {
    match error {
        CatchupError::HaltedNonCashCorporateAction { class, .. } => {
            let code = class.halt_code().to_owned();
            ("HALTED_KSD", Some(code.clone()), Some(code))
        }
        CatchupError::KisRead(KisReadError::KsdResultTruncated) => {
            let code = "KSD_RESULT_TRUNCATED".to_owned();
            ("HALTED_KSD", Some(code.clone()), Some(code))
        }
        other => ("FAILED", None, Some(error_code(other).to_owned())),
    }
}

fn error_code(error: &CatchupError) -> &'static str {
    match error {
        CatchupError::KisRead(error) => match error {
            KisReadError::HolidayQuotaExceeded => "KIS_HOLIDAY_QUOTA_EXCEEDED",
            KisReadError::KsdResultTruncated => "KSD_RESULT_TRUNCATED",
            KisReadError::UnexpectedContinuation => "KIS_UNEXPECTED_CONTINUATION",
            KisReadError::InvalidParameter(_) => "KIS_INVALID_PARAMETER",
            KisReadError::Transport(_) => "KIS_TRANSPORT_FAILED",
            KisReadError::HttpStatus(_) => "KIS_HTTP_STATUS",
            KisReadError::BrokerRejected => "KIS_BROKER_REJECTED",
            KisReadError::MalformedResponse => "KIS_MALFORMED_RESPONSE",
            KisReadError::MissingField(_) => "KIS_MISSING_FIELD",
            KisReadError::TokenRejected => "KIS_TOKEN_REJECTED",
            KisReadError::TokenMalformed => "KIS_TOKEN_MALFORMED",
        },
        CatchupError::Store(_) => "STORE_FAILED",
        CatchupError::Db(_) => "DB_FAILED",
        CatchupError::Domain(_) => "DOMAIN_INVALID",
        CatchupError::Etf11(_) => "ETF11_ENGINE_FAILED",
        CatchupError::StockV2(_) => "STOCK_V2_ENGINE_FAILED",
        CatchupError::Registry(_) => "STRATEGY_REGISTRY_FAILED",
        CatchupError::HaltedNonCashCorporateAction { class, .. } => class.halt_code(),
        CatchupError::MalformedJson => "MALFORMED_JSON",
        CatchupError::InvalidResponse(_) => "INVALID_RESPONSE",
        CatchupError::MissingField(_) => "MISSING_FIELD",
        CatchupError::BrokerRejected => "BROKER_REJECTED",
        CatchupError::InvalidOhlcv => "INVALID_OHLCV",
        CatchupError::DuplicateBarDate => "DUPLICATE_BAR_DATE",
        CatchupError::OverlapChanged { .. } => OVERLAP_CHANGED_CODE,
        CatchupError::MissingData(_) => "MISSING_DATA",
        CatchupError::InvalidInput(_) => "INVALID_INPUT",
        CatchupError::Serialization => "SERIALIZATION_FAILED",
        CatchupError::Arithmetic => "ARITHMETIC_OVERFLOW",
        CatchupError::Io(_) => "IO_FAILED",
    }
}

fn parse_json_value(bytes: &[u8]) -> Result<Value, CatchupError> {
    serde_json::from_slice(bytes).map_err(|_| CatchupError::MalformedJson)
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn field_text<'a>(
    row: &'a serde_json::Map<String, Value>,
    field: &'static str,
) -> Result<&'a str, CatchupError> {
    row.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or(CatchupError::MissingField(field))
}

fn parse_price_field(
    row: &serde_json::Map<String, Value>,
    field: &'static str,
) -> Result<Price, CatchupError> {
    let value = row.get(field).ok_or(CatchupError::MissingField(field))?;
    let text = scalar_text(value).ok_or(CatchupError::InvalidResponse(field))?;
    Price::parse(&text.replace(',', "")).map_err(|_| CatchupError::InvalidResponse(field))
}

fn parse_u64_field(
    row: &serde_json::Map<String, Value>,
    field: &'static str,
) -> Result<u64, CatchupError> {
    let value = row.get(field).ok_or(CatchupError::MissingField(field))?;
    let text = scalar_text(value).ok_or(CatchupError::InvalidResponse(field))?;
    text.replace(',', "")
        .parse::<u64>()
        .map_err(|_| CatchupError::InvalidResponse(field))
}

fn parse_compact_date(text: &str) -> Result<TradingDate, CatchupError> {
    let text = text.trim();
    let bytes = text.as_bytes();
    if bytes.len() == 8 && bytes.iter().all(u8::is_ascii_digit) {
        let year = text[0..4]
            .parse::<i32>()
            .map_err(|_| CatchupError::InvalidResponse("date"))?;
        let month = text[4..6]
            .parse::<u32>()
            .map_err(|_| CatchupError::InvalidResponse("date"))?;
        let day = text[6..8]
            .parse::<u32>()
            .map_err(|_| CatchupError::InvalidResponse("date"))?;
        TradingDate::from_ymd(year, month, day).map_err(|_| CatchupError::InvalidResponse("date"))
    } else {
        TradingDate::parse(text).map_err(|_| CatchupError::InvalidResponse("date"))
    }
}

fn ksd_output_rows(object: &serde_json::Map<String, Value>) -> Result<Vec<&Value>, CatchupError> {
    match object.get("output1") {
        Some(Value::Array(rows)) => Ok(rows.iter().collect()),
        Some(Value::Object(map)) if !map.is_empty() => {
            Ok(vec![object.get("output1").expect("checked existence")])
        }
        Some(Value::Object(_)) | Some(Value::Null) => Ok(Vec::new()),
        Some(_) => Err(CatchupError::InvalidResponse("output1")),
        None => Err(CatchupError::MissingField("output1")),
    }
}

fn parse_dividend_stock_rate(
    row: &serde_json::Map<String, Value>,
) -> Result<FixedPoint, CatchupError> {
    for field in ["stk_divi_rate", "stock_dividend_rate"] {
        if let Some(value) = row.get(field)
            && let Some(text) = scalar_text(value)
        {
            return FixedPoint::parse(&text.replace(',', ""))
                .map_err(|_| CatchupError::InvalidResponse("stk_divi_rate"));
        }
    }
    Err(CatchupError::MissingField("stk_divi_rate"))
}

fn parse_calendar_response(body: &[u8]) -> Result<Vec<(TradingDate, bool)>, CatchupError> {
    let document = parse_json_value(body)?;
    let object = document
        .as_object()
        .ok_or(CatchupError::InvalidResponse("calendar"))?;
    let output = object
        .get("output")
        .or_else(|| object.get("output1"))
        .ok_or(CatchupError::MissingField("output"))?;
    let rows = match output {
        Value::Array(rows) => rows.iter().collect::<Vec<_>>(),
        Value::Object(map) if !map.is_empty() => vec![output],
        _ => return Err(CatchupError::InvalidResponse("calendar_output")),
    };
    let mut parsed = Vec::new();
    for row in rows {
        let row = row
            .as_object()
            .ok_or(CatchupError::InvalidResponse("calendar_row"))?;
        let date = parse_compact_date(field_text(row, "bass_dt")?)?;
        let is_open = match field_text(row, "opnd_yn")? {
            "Y" => true,
            "N" => false,
            _ => return Err(CatchupError::InvalidResponse("opnd_yn")),
        };
        parsed.push((date, is_open));
    }
    if parsed.is_empty() {
        return Err(CatchupError::InvalidResponse("calendar_empty"));
    }
    Ok(parsed)
}

pub(crate) fn bars_equal(left: &DailyBar, right: &DailyBar) -> bool {
    left.open == right.open
        && left.high == right.high
        && left.low == right.low
        && left.close == right.close
        && left.volume == right.volume
}

pub(crate) fn curated_row_to_daily(row: &CuratedBarRow) -> Result<DailyBar, CatchupError> {
    let volume = u64::try_from(row.volume).map_err(|_| CatchupError::Arithmetic)?;
    let trading_value = row
        .trading_value
        .map(u64::try_from)
        .transpose()
        .map_err(|_| CatchupError::Arithmetic)?;
    Ok(DailyBar {
        instrument_id: row.instrument_id.clone(),
        trading_date: row.trading_date,
        open: row.open,
        high: row.high,
        low: row.low,
        close: row.close,
        adj_close: row.close,
        volume,
        trading_value,
    })
}

pub(crate) fn parsed_to_curated_row(
    bar: &ParsedBar,
    raw_hash: ContentHash,
    batch_id: &str,
    ingested_at: UtcTimestamp,
) -> Result<CuratedBarRow, CatchupError> {
    let open_ts = UtcTimestamp::parse_rfc3339(&format!("{}T00:00:00Z", bar.trading_date))?;
    let close_ts = UtcTimestamp::parse_rfc3339(&format!("{}T06:30:00Z", bar.trading_date))?;
    let volume = i64::try_from(bar.volume).map_err(|_| CatchupError::Arithmetic)?;
    let trading_value = bar
        .trading_value
        .map(i64::try_from)
        .transpose()
        .map_err(|_| CatchupError::Arithmetic)?;
    Ok(CuratedBarRow {
        instrument_id: bar.instrument_id.clone(),
        trading_date: bar.trading_date,
        market_open_ts: open_ts,
        market_close_ts: close_ts,
        open: bar.open,
        high: bar.high,
        low: bar.low,
        close: bar.close,
        volume,
        trading_value,
        currency: Currency::Krw,
        source: "kis".to_owned(),
        ingested_at,
        batch_id: batch_id.to_owned(),
        raw_hash,
    })
}

fn etf11_reasons_json(reasons: &[Reason]) -> Value {
    Value::Array(
        reasons
            .iter()
            .map(|reason| {
                serde_json::json!({
                    "code": reason.code(),
                    "params": reason.params(),
                    "text_ko": reason.text_ko(),
                    "text_en": reason.text_en(),
                })
            })
            .collect(),
    )
}

fn etf11_targets_json(snapshot: &Etf11TargetSnapshot) -> Value {
    Value::Array(
        snapshot
            .items
            .iter()
            .map(|item| {
                serde_json::json!({
                    "instrument_id": item.instrument_id.canonical(),
                    "rank": item.rank,
                    "score": &item.score_text,
                    "target_weight_ppm": item.target_weight_ppm.get(),
                    "close_krw": item.close_krw,
                    "reasons": etf11_reasons_json(&item.reasons),
                })
            })
            .collect(),
    )
}

fn parse_membership_state(value: &str) -> Result<StockMembershipState, CatchupError> {
    match value {
        "REQUESTED" => Ok(StockMembershipState::Requested),
        "VALIDATING" => Ok(StockMembershipState::Validating),
        "BACKFILLING" => Ok(StockMembershipState::Backfilling),
        "MATERIALIZING" => Ok(StockMembershipState::Materializing),
        "READY" => Ok(StockMembershipState::Ready),
        "INSUFFICIENT_HISTORY" => Ok(StockMembershipState::InsufficientHistory),
        "FAILED" => Ok(StockMembershipState::Failed),
        "DISABLED" => Ok(StockMembershipState::Disabled),
        _ => Err(CatchupError::InvalidResponse("state")),
    }
}

fn curated_symbol_dir(root: &Path, instrument: &InstrumentId) -> PathBuf {
    root.join("curated")
        .join("bars")
        .join("market=kr")
        .join(format!("symbol={}", instrument.canonical()))
}

fn discover_years(root: &Path, instrument: &InstrumentId) -> Result<Vec<i32>, CatchupError> {
    let dir = curated_symbol_dir(root, instrument);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(CatchupError::Io("read curated symbol directory")),
    };
    let mut years = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| CatchupError::Io("read curated year entry"))?;
        let file_type = entry
            .file_type()
            .map_err(|_| CatchupError::Io("stat curated year entry"))?;
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(raw) = name.strip_prefix("year=")
            && let Ok(year) = raw.parse::<i32>()
        {
            years.push(year);
        }
    }
    years.sort_unstable();
    Ok(years)
}

pub(crate) fn latest_version(
    root: &Path,
    instrument: &InstrumentId,
    year: i32,
) -> Result<Option<u32>, CatchupError> {
    let dir = curated_symbol_dir(root, instrument).join(format!("year={year:04}"));
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(CatchupError::Io("read curated year directory")),
    };
    let mut best: Option<u32> = None;
    for entry in entries {
        let entry = entry.map_err(|_| CatchupError::Io("read curated version entry"))?;
        let file_type = entry
            .file_type()
            .map_err(|_| CatchupError::Io("stat curated version entry"))?;
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(raw) = name.strip_prefix("version=")
            && let Ok(version) = raw.parse::<u32>()
            && bars_partition_path(root, "kr", instrument, year, version).exists()
        {
            best = Some(best.map_or(version, |current| current.max(version)));
        }
    }
    Ok(best)
}

pub(crate) fn load_latest_curated_rows(
    root: &ReadOnlyDataRoot,
    instrument: &InstrumentId,
) -> Result<Vec<CuratedBarRow>, CatchupError> {
    let mut rows = Vec::new();
    for year in discover_years(root.root(), instrument)? {
        if let Some(version) = latest_version(root.root(), instrument, year)? {
            let path = bars_partition_path(root.root(), "kr", instrument, year, version);
            let mut part = root.read_bars_file(&path)?;
            rows.append(&mut part);
        }
    }
    rows.sort_by_key(|row| row.trading_date);
    Ok(rows)
}

pub(crate) fn write_curated_rows_for_version(
    root: &WritableDataRoot,
    instrument: &InstrumentId,
    version: u32,
    rows: &[CuratedBarRow],
) -> Result<ContentHash, CatchupError> {
    if rows.is_empty() {
        return Err(CatchupError::MissingData("curated_rows"));
    }
    let mut by_year: BTreeMap<i32, Vec<CuratedBarRow>> = BTreeMap::new();
    for row in rows {
        if row.instrument_id != *instrument {
            return Err(CatchupError::InvalidResponse("instrument_id"));
        }
        by_year
            .entry(row.trading_date.as_naive().year())
            .or_default()
            .push(row.clone());
    }
    let reader = root.as_read_only();
    let mut hashes = Vec::new();
    for (year, mut year_rows) in by_year {
        year_rows.sort_by_key(|row| row.trading_date);
        if year_rows
            .windows(2)
            .any(|pair| pair[0].trading_date >= pair[1].trading_date)
        {
            return Err(CatchupError::DuplicateBarDate);
        }
        let dest = bars_partition_path(reader.root(), "kr", instrument, year, version);
        let file_hash = if dest.exists() {
            let existing = reader.read_bars_file(&dest)?;
            if existing != year_rows {
                return Err(StoreError::PartitionExists { path: dest }.into());
            }
            let bytes =
                fs::read(&dest).map_err(|_| CatchupError::Io("read curated partition bytes"))?;
            ContentHash::from_bytes(&bytes)
        } else {
            root.write_bars_partition("kr", instrument, year, version, &year_rows)?
        };
        hashes.push(format!("{year}:{}", file_hash.as_str()));
    }
    Ok(ContentHash::from_bytes(hashes.join("\n").as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kis_read::KIS_ACTION_SPECS;
    use serde_json::json;
    use tempfile::TempDir;

    fn instrument(symbol: &str) -> InstrumentId {
        InstrumentId::parse_flexible_krx(symbol).expect("instrument")
    }

    fn date(year: i32, month: u32, day: u32) -> TradingDate {
        TradingDate::from_ymd(year, month, day).expect("date")
    }

    fn daily_bar(instrument: &InstrumentId, day: TradingDate, close: i64, volume: u64) -> DailyBar {
        let price = Price::from_krw_int(close).expect("price");
        DailyBar {
            instrument_id: instrument.clone(),
            trading_date: day,
            open: price,
            high: price,
            low: price,
            close: price,
            adj_close: price,
            volume,
            trading_value: None,
        }
    }

    fn curated_row(
        instrument: &InstrumentId,
        day: TradingDate,
        price: &str,
        volume: i64,
    ) -> CuratedBarRow {
        CuratedBarRow {
            instrument_id: instrument.clone(),
            trading_date: day,
            market_open_ts: UtcTimestamp::parse_rfc3339(&format!("{day}T00:00:00Z"))
                .expect("open ts"),
            market_close_ts: UtcTimestamp::parse_rfc3339(&format!("{day}T06:30:00Z"))
                .expect("close ts"),
            open: Price::parse(price).expect("open"),
            high: Price::parse(price).expect("high"),
            low: Price::parse(price).expect("low"),
            close: Price::parse(price).expect("close"),
            volume,
            trading_value: Some(volume * 1_000),
            currency: Currency::Krw,
            source: "kis".to_owned(),
            ingested_at: UtcTimestamp::parse_rfc3339("2026-12-23T07:00:00Z").expect("ingested"),
            batch_id: "batch-1".to_owned(),
            raw_hash: ContentHash::from_bytes(b"raw"),
        }
    }

    #[test]
    fn parse_daily_bars_sorts_ascending_and_reads_all_fields() {
        let symbol = instrument("005930");
        let body = json!({
            "rt_cd": "0",
            "output1": {},
            "output2": [
                {
                    "stck_bsop_date": "20261223",
                    "stck_oprc": "101.5000",
                    "stck_hgpr": "102",
                    "stck_lwpr": "100.25",
                    "stck_clpr": "101.7500",
                    "acml_vol": "1234",
                    "acml_tr_pbmn": "125000"
                },
                {
                    "stck_bsop_date": "20261222",
                    "stck_oprc": "100",
                    "stck_hgpr": "101",
                    "stck_lwpr": "99",
                    "stck_clpr": "100.5",
                    "acml_vol": "1000",
                    "acml_tr_pbmn": "100000"
                }
            ]
        })
        .to_string();
        let bars = parse_kis_daily_bars(&symbol, body.as_bytes()).expect("bars");
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].trading_date, date(2026, 12, 22));
        assert_eq!(bars[1].trading_date, date(2026, 12, 23));
        assert_eq!(bars[1].open.to_string(), "101.5000");
        assert_eq!(bars[1].high.to_string(), "102.0000");
        assert_eq!(bars[1].low.to_string(), "100.2500");
        assert_eq!(bars[1].close.to_string(), "101.7500");
        assert_eq!(bars[1].volume, 1234);
        assert_eq!(bars[1].trading_value, Some(125_000));
        assert_eq!(bars[1].instrument_id, symbol);
    }

    #[test]
    fn parse_daily_bars_skips_empty_output2_object_rows() {
        let symbol = instrument("005930");
        let body = json!({
            "rt_cd": "0",
            "output1": {},
            "output2": [
                {},
                {
                    "stck_bsop_date": "20261223",
                    "stck_oprc": "100",
                    "stck_hgpr": "101",
                    "stck_lwpr": "99",
                    "stck_clpr": "100.5",
                    "acml_vol": "1000",
                    "acml_tr_pbmn": "100000"
                }
            ]
        })
        .to_string();
        let bars = parse_kis_daily_bars(&symbol, body.as_bytes()).expect("bars");
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].trading_date, date(2026, 12, 23));
    }

    #[test]
    fn parse_daily_bars_rejects_all_empty_output2_object_rows() {
        let symbol = instrument("005930");
        let body = json!({
            "rt_cd": "0",
            "output1": {},
            "output2": [{}]
        })
        .to_string();
        assert!(matches!(
            parse_kis_daily_bars(&symbol, body.as_bytes()),
            Err(CatchupError::MissingData("daily_bars"))
        ));
    }

    #[test]
    fn parse_daily_bars_rejects_invalid_envelope_broker_error_and_duplicates() {
        let symbol = instrument("005930");
        let bad_envelope = json!({
            "rt_cd": "0",
            "output2": [{
                "stck_bsop_date": "20261223",
                "stck_oprc": "110",
                "stck_hgpr": "105",
                "stck_lwpr": "100",
                "stck_clpr": "101",
                "acml_vol": "1"
            }]
        })
        .to_string();
        assert!(matches!(
            parse_kis_daily_bars(&symbol, bad_envelope.as_bytes()),
            Err(CatchupError::InvalidOhlcv)
        ));

        let duplicate = json!({
            "rt_cd": "0",
            "output2": [
                {"stck_bsop_date": "20261223", "stck_oprc": "1", "stck_hgpr": "1", "stck_lwpr": "1", "stck_clpr": "1", "acml_vol": "1"},
                {"stck_bsop_date": "20261223", "stck_oprc": "1", "stck_hgpr": "1", "stck_lwpr": "1", "stck_clpr": "1", "acml_vol": "1"}
            ]
        })
        .to_string();
        assert!(matches!(
            parse_kis_daily_bars(&symbol, duplicate.as_bytes()),
            Err(CatchupError::DuplicateBarDate)
        ));

        let rejected = r#"{"rt_cd":"1","msg1":"free text"}"#;
        assert!(matches!(
            parse_kis_daily_bars(&symbol, rejected.as_bytes()),
            Err(CatchupError::BrokerRejected)
        ));
    }

    fn ksd_page(class: KsdActionClass, body: Value) -> KsdPage {
        KsdPage::new(class, "069500", body.to_string().into_bytes())
    }

    #[test]
    fn cash_dividend_is_allowed_but_non_cash_and_other_actions_halt() {
        let pages = vec![
            ksd_page(
                KsdActionClass::PaidInSubscription,
                json!({"rt_cd": "0", "output1": []}),
            ),
            ksd_page(
                KsdActionClass::Dividend,
                json!({
                    "rt_cd": "0",
                    "output1": [{
                        "stk_shrn_iscd": "069500",
                        "stk_divi_rate": "0.00",
                        "record_date": "20261223"
                    }]
                }),
            ),
        ];
        let outcome = inspect_ksd_actions(&pages).expect("cash-only dividend");
        assert_eq!(outcome.pages_inspected, 2);
        assert_eq!(outcome.cash_dividend_rows, 1);

        let non_cash = vec![ksd_page(
            KsdActionClass::Dividend,
            json!({
                "rt_cd": "0",
                "output1": [{"stock_dividend_rate": "0.25"}]
            }),
        )];
        let error = inspect_ksd_actions(&non_cash).expect_err("non-cash halt");
        assert!(matches!(
            error,
            CatchupError::HaltedNonCashCorporateAction {
                class: KsdActionClass::Dividend,
                ref symbol,
            } if symbol.as_str() == "069500"
        ));

        for class in [
            KsdActionClass::PaidInSubscription,
            KsdActionClass::PaidInRecord,
            KsdActionClass::BonusIssue,
            KsdActionClass::MergerSplit,
            KsdActionClass::ReverseSplit,
            KsdActionClass::CapitalDecrease,
        ] {
            let pages = vec![ksd_page(
                class,
                json!({"rt_cd": "0", "output1": [{"record_date": "20261223"}]}),
            )];
            let error = inspect_ksd_actions(&pages).expect_err("non-cash action halts");
            assert!(matches!(
                error,
                CatchupError::HaltedNonCashCorporateAction {
                    class: halted,
                    symbol,
                } if halted == class && symbol == "069500"
            ));
        }
    }

    #[test]
    fn ksd_object_output_is_treated_as_a_single_row() {
        let empty = vec![ksd_page(
            KsdActionClass::BonusIssue,
            json!({"rt_cd": "0", "output1": {}}),
        )];
        assert_eq!(
            inspect_ksd_actions(&empty)
                .expect("empty object")
                .cash_dividend_rows,
            0
        );

        let non_empty = vec![ksd_page(
            KsdActionClass::BonusIssue,
            json!({"rt_cd": "0", "output1": {"record_date": "20261223"}}),
        )];
        assert!(matches!(
            inspect_ksd_actions(&non_empty),
            Err(CatchupError::HaltedNonCashCorporateAction {
                class: KsdActionClass::BonusIssue,
                ..
            })
        ));
    }

    #[test]
    fn overlap_conflict_returns_conflicting_date_and_isolates_only_one_stock() {
        let stock = instrument("000300");
        let other = instrument("000301");
        let start = date(2026, 1, 1);
        let existing = (0..121)
            .map(|offset| {
                daily_bar(
                    &stock,
                    start.checked_add_days(offset).expect("date"),
                    100 + offset,
                    1_000,
                )
            })
            .collect::<Vec<_>>();
        let same_incoming = existing.clone();
        assert_eq!(
            detect_stock_v2_overlap_conflict(&existing, &same_incoming),
            None
        );

        let mut changed = existing.clone();
        let conflict_day = changed[120].trading_date;
        changed[120].volume = 2_000;
        assert_eq!(
            detect_stock_v2_overlap_conflict(&existing, &changed),
            Some(conflict_day)
        );

        let conflict_isolated = detect_stock_v2_overlap_conflict(&existing, &changed).is_some();
        let other_bars = (0..121)
            .map(|offset| {
                daily_bar(
                    &other,
                    start.checked_add_days(offset).expect("date"),
                    100 + offset,
                    1_000,
                )
            })
            .collect::<Vec<_>>();
        let inputs = vec![
            StockV2AdmittedInput {
                instrument_id: stock.clone(),
                active: true,
                state: StockMembershipState::Ready,
                isolated_from_signals: conflict_isolated,
                generation: 1,
                bars: changed.clone(),
            },
            StockV2AdmittedInput {
                instrument_id: other.clone(),
                active: true,
                state: StockMembershipState::Ready,
                isolated_from_signals: false,
                generation: 1,
                bars: other_bars,
            },
        ];
        let snapshot = StockV2SignalSnapshot::compute(&inputs, conflict_day).expect("snapshot");
        assert_eq!(snapshot.rows.len(), 1);
        assert_eq!(snapshot.rows[0].instrument_id, other);
        assert!(snapshot.exclusions.iter().any(|exclusion| {
            exclusion.instrument_id == stock
                && exclusion.reason == lagrange_core::stock_v2::StockV2ExclusionReason::Isolated
        }));
        snapshot.verify().expect("verified");
    }

    #[test]
    fn compute_etf11_publications_runs_all_six_strategies_from_curated_root() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let base = date(2022, 1, 3);
        let count = 70usize;
        for symbol in KR_ETF_CORE_INSTRUMENTS {
            let instrument = instrument(symbol);
            let rows = (0..count)
                .map(|offset| {
                    let day = base.checked_add_days(offset as i64).expect("date");
                    let price = if offset % 2 == 0 {
                        "100.0000"
                    } else {
                        "101.0000"
                    };
                    curated_row(&instrument, day, price, 1_000)
                })
                .collect::<Vec<_>>();
            writer
                .write_bars_partition("kr", &instrument, 2022, 1, &rows)
                .expect("write");
        }
        let as_of = base.checked_add_days(count as i64 - 1).expect("as_of");
        let reader = writer.as_read_only();
        let publications =
            compute_etf11_publications_from_root(&reader, as_of).expect("publications");
        assert_eq!(publications.len(), 6);
        let ids = publications
            .iter()
            .map(|publication| publication.strategy_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            Etf11StrategyId::ALL
                .iter()
                .map(|strategy| strategy.as_str())
                .collect::<Vec<_>>()
        );
        for publication in &publications {
            assert_eq!(publication.as_of, as_of.as_naive());
            assert_eq!(publication.strategy_version, "1.0.0");
            assert!(publication.data_manifest_sha256.starts_with("sha256:"));
            assert!(publication.target_snapshot_sha256.starts_with("sha256:"));
            let targets = publication.targets_json.as_array().expect("targets array");
            assert_eq!(targets.len(), 11);
            assert!(publication.cash_weight_ppm >= 0);
        }
        let buy_and_hold = publications
            .iter()
            .find(|publication| publication.strategy_id == "buy_and_hold")
            .expect("buy_and_hold");
        assert_eq!(buy_and_hold.cash_weight_ppm, 0);
        let target_069500 = buy_and_hold
            .targets_json
            .as_array()
            .expect("array")
            .iter()
            .find(|item| item["instrument_id"].as_str() == Some("069500.KRX"))
            .expect("benchmark");
        assert_eq!(target_069500["target_weight_ppm"].as_u64(), Some(1_000_000));
    }

    #[test]
    fn catchup_rejects_unbackfilled_active_strategy_symbol() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let populated = instrument("069500.KRX");
        let unbackfilled = instrument("305080.KRX");
        let rows = vec![curated_row(&populated, date(2024, 1, 2), "100.0000", 1_000)];
        writer
            .write_bars_partition("kr", &populated, 2024, 1, &rows)
            .expect("write");
        let mut universe = BTreeSet::new();
        universe.insert(populated);
        universe.insert(unbackfilled);
        let error = ensure_initial_backfill_present(&writer.as_read_only(), &universe)
            .expect_err("unbackfilled symbol must fail closed");
        assert!(matches!(
            error,
            CatchupError::MissingData("initial_backfill_required")
        ));
    }

    fn registry_row_from_definition(
        definition: &StrategyDefinition,
        status: StrategyStatus,
    ) -> StrategyRegistryRow {
        let allowed_universe = definition
            .allowed_universe
            .iter()
            .map(InstrumentId::canonical)
            .collect::<Vec<_>>();
        let now = DateTime::<Utc>::from_timestamp(0, 0).expect("epoch");
        StrategyRegistryRow {
            strategy_id: definition.strategy_id.clone(),
            engine_kind: definition.engine_kind.as_str().to_owned(),
            strategy_family: definition.strategy_family.as_str().to_owned(),
            strategy_version: definition.strategy_version.clone(),
            display_name_ko: definition.display_name_ko.clone(),
            display_name_en: definition.display_name_en.clone(),
            status: status.as_str().to_owned(),
            rebalance_cadence: definition.rebalance_cadence.as_str().to_owned(),
            allowed_universe_json: json!(allowed_universe),
            allowed_universe_sha256: definition.allowed_universe_sha256().as_str().to_owned(),
            max_active_positions: i32::from(definition.max_active_positions),
            max_single_weight_ppm: i32::try_from(definition.max_single_weight_ppm)
                .expect("fits i32"),
            min_recommended_nav_krw: definition.min_recommended_nav_krw,
            return_basis: definition.return_basis.as_str().to_owned(),
            params_json: json!({}),
            created_at: now,
            updated_at: now,
        }
    }

    fn populate_curated_symbols(root: &WritableDataRoot, symbols: &[&str]) {
        for symbol in symbols {
            let instrument = instrument(symbol);
            let rows = vec![curated_row(
                &instrument,
                date(2024, 1, 2),
                "100.0000",
                1_000,
            )];
            root.write_bars_partition("kr", &instrument, 2024, 1, &rows)
                .expect("write curated row");
        }
    }

    #[test]
    fn catchup_skips_unbackfilled_shadow_without_blocking_vts_eligible() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        populate_curated_symbols(&writer, &KR_ETF_CORE_INSTRUMENTS);
        let definitions = lagrange_core::registry::builtin_strategy_definitions();
        let buy_and_hold = definitions
            .iter()
            .find(|definition| definition.strategy_id == "buy_and_hold")
            .expect("buy_and_hold definition");
        let shadow = definitions
            .iter()
            .find(|definition| definition.strategy_id == "vaa_g4_top2_kr")
            .expect("vaa_g4_top2_kr definition");
        let rows = vec![
            registry_row_from_definition(buy_and_hold, StrategyStatus::VtsEligible),
            registry_row_from_definition(shadow, StrategyStatus::Shadow),
        ];
        let plan = plan_etf11_catchup(&writer.as_read_only(), &rows)
            .expect("shadow strategy must not block catch-up");
        assert_eq!(plan.ready_strategies.len(), 1);
        assert_eq!(plan.ready_strategies[0].strategy_id, "buy_and_hold");
        assert_eq!(
            plan.skipped_unbackfilled_strategies,
            vec!["vaa_g4_top2_kr".to_owned()]
        );
        for symbol in KR_ETF_CORE_INSTRUMENTS {
            assert!(plan.universe.contains(&instrument(symbol)));
        }
        assert!(!plan.universe.contains(&instrument("195980.KRX")));
        assert!(!plan.universe.contains(&instrument("305080.KRX")));
    }

    #[test]
    fn catchup_fails_closed_when_vts_eligible_strategy_is_unbackfilled() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        populate_curated_symbols(&writer, &KR_ETF_CORE_INSTRUMENTS[..10]);
        let definition = lagrange_core::registry::builtin_strategy_definitions()
            .into_iter()
            .find(|definition| definition.strategy_id == "buy_and_hold")
            .expect("buy_and_hold definition");
        let rows = vec![registry_row_from_definition(
            &definition,
            StrategyStatus::VtsEligible,
        )];
        let error = plan_etf11_catchup(&writer.as_read_only(), &rows)
            .expect_err("unbackfilled VTS_ELIGIBLE must fail closed");
        assert!(matches!(
            error,
            CatchupError::MissingData("initial_backfill_required")
        ));
    }

    #[test]
    fn catchup_rejects_db_universe_hash_mismatch_before_publishing() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        populate_curated_symbols(&writer, &KR_ETF_CORE_INSTRUMENTS);
        let definition = lagrange_core::registry::builtin_strategy_definitions()
            .into_iter()
            .find(|definition| definition.strategy_id == "buy_and_hold")
            .expect("buy_and_hold definition");
        let mut row = registry_row_from_definition(&definition, StrategyStatus::VtsEligible);
        row.allowed_universe_sha256 = format!("sha256:{}", "f".repeat(64));
        let error = plan_etf11_catchup(&writer.as_read_only(), &[row])
            .expect_err("universe mismatch must fail closed");
        assert!(matches!(
            error,
            CatchupError::Registry(RegistryError::UniverseMismatch { ref strategy_id })
                if strategy_id == "buy_and_hold"
        ));
    }

    #[test]
    fn curated_version_write_is_immutable_but_idempotent_for_same_rows() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let stock = instrument("005930");
        let rows = vec![
            curated_row(&stock, date(2026, 12, 22), "100.0000", 10),
            curated_row(&stock, date(2026, 12, 23), "101.0000", 11),
        ];
        let first = write_curated_rows_for_version(&writer, &stock, 1, &rows).expect("first");
        let second = write_curated_rows_for_version(&writer, &stock, 1, &rows).expect("repeat");
        assert_eq!(first, second);
        let mut changed = rows.clone();
        changed[0].close = Price::parse("99.0000").expect("price");
        let error =
            write_curated_rows_for_version(&writer, &stock, 1, &changed).expect_err("immutable");
        assert!(matches!(
            error,
            CatchupError::Store(boxed)
                if matches!(boxed.as_ref(), StoreError::PartitionExists { .. })
        ));
    }

    #[test]
    fn calendar_response_parses_open_and_closed_days() {
        let body = json!({
            "rt_cd": "0",
            "output": [
                {"bass_dt": "20261223", "opnd_yn": "Y"},
                {"bass_dt": "20261225", "opnd_yn": "N"}
            ]
        })
        .to_string();
        let rows = parse_calendar_response(body.as_bytes()).expect("calendar");
        assert_eq!(
            rows,
            vec![(date(2026, 12, 23), true), (date(2026, 12, 25), false)]
        );
    }

    #[test]
    fn confirmed_as_of_respects_kst_close_time() {
        let before_close =
            DateTime::parse_from_rfc3339("2026-12-23T07:30:00Z").expect("timestamp with offset");
        let before_close = before_close.with_timezone(&Utc);
        assert_eq!(confirmed_etf11_as_of(before_close), date(2026, 12, 22));
        let after_close =
            DateTime::parse_from_rfc3339("2026-12-23T07:36:00Z").expect("timestamp with offset");
        let after_close = after_close.with_timezone(&Utc);
        assert_eq!(confirmed_etf11_as_of(after_close), date(2026, 12, 23));
    }

    #[test]
    fn ksd_specs_only_reference_allowed_channels() {
        for spec in KIS_ACTION_SPECS {
            assert_eq!(
                ReadChannelAlias::checked(spec.channel.path()),
                Some(spec.channel.tr_id())
            );
            assert!(spec.class.halt_code().len() <= 64);
            assert!(
                spec.class
                    .halt_code()
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
            );
        }
    }

    struct ReadChannelAlias;

    impl ReadChannelAlias {
        fn checked(path: &str) -> Option<&'static str> {
            crate::kis_read::ReadChannel::ALL
                .into_iter()
                .find(|channel| channel.path() == path)
                .map(|channel| channel.tr_id())
        }
    }
}
