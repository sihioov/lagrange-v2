//! Explicit `backfill-etf` orchestration: per-year idempotent resume with
//! split KSD queries and fail-closed corporate-action validation.

use std::cmp;
use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, Utc, Weekday};
use lagrange_core::domain::{ContentHash, InstrumentId, TradingDate, UtcTimestamp};
use lagrange_store::db::{CollectorRunRow, DbError, InstrumentCatalogRow, PgAppRepo};
use lagrange_store::parquet::{
    CuratedBarRow, ReadOnlyDataRoot, WritableDataRoot, bars_partition_path,
};
use lagrange_store::raw::RawBatchWrite;
use uuid::Uuid;

use crate::catchup::{
    CatchupError, KsdActionClass, ParsedBar, confirmed_etf11_as_of, error_run_fields,
    inspect_ksd_actions, latest_version, merge_and_write_curated_rows, parse_kis_daily_bars,
};
use crate::kis_read::{HttpTransport, KisReadClient};

const MAX_CALENDAR_STALENESS_DAYS: i64 = 14;

/// Repository surface required by the backfill orchestrator.
#[async_trait]
pub trait BackfillStore: Send + Sync {
    async fn list_instrument_catalog(&self) -> Result<Vec<InstrumentCatalogRow>, DbError>;

    /// Latest open trading date less than or equal to `before_or_on`, if the
    /// trading calendar has an entry for that window.
    async fn previous_open_trading_date(
        &self,
        before_or_on: NaiveDate,
    ) -> Result<Option<NaiveDate>, DbError>;

    async fn start_collector_run(
        &self,
        scope: &str,
        from_date: Option<NaiveDate>,
        to_date: Option<NaiveDate>,
    ) -> Result<CollectorRunRow, DbError>;

    async fn finish_collector_run(
        &self,
        run_id: Uuid,
        status: &str,
        kis_get_count: i32,
        ksd_halt_code: Option<&str>,
        error_code: Option<&str>,
    ) -> Result<CollectorRunRow, DbError>;
}

#[async_trait]
impl BackfillStore for PgAppRepo {
    async fn list_instrument_catalog(&self) -> Result<Vec<InstrumentCatalogRow>, DbError> {
        PgAppRepo::list_instrument_catalog(self).await
    }

    async fn previous_open_trading_date(
        &self,
        before_or_on: NaiveDate,
    ) -> Result<Option<NaiveDate>, DbError> {
        if self.is_open_trading_date(before_or_on).await? == Some(true) {
            Ok(Some(before_or_on))
        } else {
            PgAppRepo::previous_open_trading_date(self, before_or_on).await
        }
    }

    async fn start_collector_run(
        &self,
        scope: &str,
        from_date: Option<NaiveDate>,
        to_date: Option<NaiveDate>,
    ) -> Result<CollectorRunRow, DbError> {
        PgAppRepo::start_collector_run(self, scope, from_date, to_date).await
    }

    async fn finish_collector_run(
        &self,
        run_id: Uuid,
        status: &str,
        kis_get_count: i32,
        ksd_halt_code: Option<&str>,
        error_code: Option<&str>,
    ) -> Result<CollectorRunRow, DbError> {
        PgAppRepo::finish_collector_run(
            self,
            run_id,
            status,
            kis_get_count,
            ksd_halt_code,
            error_code,
        )
        .await
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackfillRequest {
    pub symbol: String,
    pub from: TradingDate,
    pub to: Option<TradingDate>,
}

impl BackfillRequest {
    pub fn new(symbol: impl Into<String>, from: TradingDate, to: Option<TradingDate>) -> Self {
        Self {
            symbol: symbol.into(),
            from,
            to,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackfillSummary {
    pub symbol: String,
    pub from: TradingDate,
    pub to: TradingDate,
    pub years_fetched: usize,
    pub years_skipped: usize,
    pub rows_written: usize,
    pub kis_get_count: u32,
}

pub async fn run_backfill_etf<S, T>(
    root: &WritableDataRoot,
    store: &S,
    client: &KisReadClient<T>,
    request: BackfillRequest,
    now_utc: DateTime<Utc>,
) -> Result<BackfillSummary, CatchupError>
where
    S: BackfillStore,
    T: HttpTransport,
{
    let run = store
        .start_collector_run(
            "ETF11",
            Some(request.from.as_naive()),
            request.to.map(|date| date.as_naive()),
        )
        .await?;
    let start_get_count = client.kis_get_count();
    match run_backfill_etf_inner(root, store, client, request, now_utc).await {
        Ok(summary) => {
            let get_count = i32::try_from(summary.kis_get_count).unwrap_or(i32::MAX);
            store
                .finish_collector_run(run.run_id, "SUCCEEDED", get_count, None, None)
                .await?;
            Ok(summary)
        }
        Err(error) => {
            let get_count = i32::try_from(client.kis_get_count().saturating_sub(start_get_count))
                .unwrap_or(i32::MAX);
            let (status, halt_code, error_code) = error_run_fields(&error);
            let _ = store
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

async fn run_backfill_etf_inner<S, T>(
    root: &WritableDataRoot,
    store: &S,
    client: &KisReadClient<T>,
    request: BackfillRequest,
    now_utc: DateTime<Utc>,
) -> Result<BackfillSummary, CatchupError>
where
    S: BackfillStore,
    T: HttpTransport,
{
    let instrument = InstrumentId::parse_flexible_krx(&request.symbol)?;
    let symbol = instrument.canonical();
    let catalog = store.list_instrument_catalog().await?;
    let catalog_row = catalog
        .iter()
        .find(|row| row.instrument_id == symbol)
        .ok_or(CatchupError::MissingData("instrument_not_registered"))?;
    if !catalog_row.is_active {
        return Err(CatchupError::MissingData("instrument_inactive"));
    }
    if catalog_row.data_source != "KIS_READ_DAILY_KSD" {
        return Err(CatchupError::MissingData(
            "instrument_not_kis_read_daily_ksd",
        ));
    }

    let from = request.from;
    let to = match request.to {
        Some(to) => to,
        None => {
            let confirmed = confirmed_etf11_as_of(now_utc);
            let candidate = confirmed.as_naive();
            let previous = fresh_previous_open(
                store.previous_open_trading_date(candidate).await?,
                candidate,
            );
            previous.map(TradingDate::from_naive).unwrap_or(confirmed)
        }
    };
    if from > to {
        return Err(CatchupError::InvalidInput("date_range"));
    }

    let from_date = from.as_naive();
    let to_date = to.as_naive();
    let effective_final_end =
        match fresh_previous_open(store.previous_open_trading_date(to_date).await?, to_date) {
            Some(open_date) if open_date >= from_date => open_date,
            _ => clamp_weekend_back(to_date),
        };
    let from_year = from_date.year();
    let to_year = to_date.year();
    let start_get_count = client.kis_get_count();
    let mut years_fetched = 0usize;
    let mut years_skipped = 0usize;
    let mut rows_written = 0usize;
    let mut reference_body: Option<Vec<u8>> = None;

    for year in from_year..=to_year {
        let year_start = cmp::max(
            from_date,
            NaiveDate::from_ymd_opt(year, 1, 1).ok_or(CatchupError::Arithmetic)?,
        );
        let year_end = cmp::min(
            to_date,
            NaiveDate::from_ymd_opt(year, 12, 31).ok_or(CatchupError::Arithmetic)?,
        );
        let year_start_td = TradingDate::from_naive(year_start);
        let year_end_td = TradingDate::from_naive(year_end);
        let existing = load_latest_year_rows(&root.as_read_only(), &instrument, year)?;
        if year_is_complete(
            &existing,
            year_start,
            year_end,
            year == to_year,
            effective_final_end,
        ) {
            years_skipped += 1;
            continue;
        }

        let daily_replies = client
            .fetch_daily_bars(&instrument, year_start_td, year_end_td, "1")
            .await?;
        let ksd_pages = client
            .fetch_etf11_ksd_actions(&instrument, year_start_td, year_end_td)
            .await?;
        inspect_ksd_actions(&ksd_pages)?;

        let mut raw_files: Vec<(String, Vec<u8>)> = Vec::new();
        let mut parsed_by_date: BTreeMap<TradingDate, (ParsedBar, ContentHash)> = BTreeMap::new();
        for (index, reply) in daily_replies.into_iter().enumerate() {
            let raw_hash = ContentHash::from_bytes(&reply.body);
            for bar in parse_kis_daily_bars(&instrument, &reply.body)? {
                if bar.trading_date < year_start_td || bar.trading_date > year_end_td {
                    continue;
                }
                if parsed_by_date
                    .insert(bar.trading_date, (bar, raw_hash.clone()))
                    .is_some()
                {
                    return Err(CatchupError::DuplicateBarDate);
                }
            }
            raw_files.push((
                format!("daily-{symbol}-{year}-{:02}.json", index + 1),
                reply.body,
            ));
        }
        if parsed_by_date.is_empty() {
            return Err(CatchupError::MissingData("backfill_daily_bars"));
        }
        let mut class_counts: BTreeMap<KsdActionClass, usize> = BTreeMap::new();
        for page in ksd_pages {
            let count = class_counts.entry(page.class).or_insert(0);
            *count += 1;
            raw_files.push((
                format!(
                    "ksd-{}-{symbol}-{year}-{count:02}.json",
                    page.class.as_str()
                ),
                page.body,
            ));
        }

        if reference_body.is_none() {
            let reference = client.fetch_reference_price(&instrument).await?;
            reference_body = Some(reference.body);
        }
        raw_files.push((
            format!("reference-{symbol}.json"),
            reference_body.clone().expect("reference fetched above"),
        ));
        let entry = {
            let mut batch = RawBatchWrite::new("kis", "kr", year_end_td);
            for (name, bytes) in raw_files {
                batch = batch.with_file(name, bytes);
            }
            root.commit_raw_batch(batch)?
        };
        let batch_id = entry.batch_id.to_string();
        let ingested_at = UtcTimestamp::now();
        let incoming = parsed_by_date.into_values().collect::<Vec<_>>();
        let added_count = merge_and_write_curated_rows(
            root,
            &instrument,
            existing,
            &incoming,
            &batch_id,
            ingested_at,
        )?;
        years_fetched += 1;
        rows_written += added_count;
    }

    let kis_get_count = client.kis_get_count().saturating_sub(start_get_count);
    Ok(BackfillSummary {
        symbol,
        from,
        to,
        years_fetched,
        years_skipped,
        rows_written,
        kis_get_count,
    })
}

fn fresh_previous_open(previous: Option<NaiveDate>, target: NaiveDate) -> Option<NaiveDate> {
    previous.filter(|open_date| {
        *open_date <= target && (target - *open_date).num_days() <= MAX_CALENDAR_STALENESS_DAYS
    })
}

fn load_latest_year_rows(
    root: &ReadOnlyDataRoot,
    instrument: &InstrumentId,
    year: i32,
) -> Result<Vec<CuratedBarRow>, CatchupError> {
    let Some(version) = latest_version(root.root(), instrument, year)? else {
        return Ok(Vec::new());
    };
    let path = bars_partition_path(root.root(), "kr", instrument, year, version);
    let mut rows = root.read_bars_file(&path)?;
    rows.sort_by_key(|row| row.trading_date);
    Ok(rows)
}

fn year_is_complete(
    rows: &[CuratedBarRow],
    year_start: NaiveDate,
    year_end: NaiveDate,
    is_final_year: bool,
    effective_final_end: NaiveDate,
) -> bool {
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        return false;
    };
    let first_threshold = cmp::min(year_end, year_start + ChronoDuration::days(14));
    if first.trading_date.as_naive() > first_threshold {
        return false;
    }
    let last_threshold = if is_final_year {
        cmp::max(year_start, cmp::min(year_end, effective_final_end))
    } else {
        cmp::max(year_start, year_end - ChronoDuration::days(10))
    };
    if last.trading_date.as_naive() < last_threshold {
        return false;
    }
    !rows.windows(2).any(|pair| {
        (pair[1].trading_date.as_naive() - pair[0].trading_date.as_naive()).num_days() > 14
    })
}

fn clamp_weekend_back(mut date: NaiveDate) -> NaiveDate {
    while matches!(date.weekday(), Weekday::Sat | Weekday::Sun) {
        date -= ChronoDuration::days(1);
    }
    date
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration as StdDuration;

    use chrono::Datelike;
    use lagrange_core::domain::{Currency, Price, Secret};
    use lagrange_store::db::InstrumentCatalogRow;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::catchup::{load_latest_curated_rows, write_curated_rows_for_version};
    use crate::kis_read::{
        HttpMethod, KIS_ACTION_SPECS, ReadChannel, SafeHttpRequest, SafeHttpResponse, TOKEN_PATH,
        TransportError,
    };

    #[derive(Debug, Clone)]
    struct RecordedMockRequest {
        method: HttpMethod,
        path: String,
        query: Vec<(String, String)>,
    }

    #[derive(Clone)]
    struct MockTransport {
        requests: Arc<Mutex<Vec<RecordedMockRequest>>>,
        non_cash_path: Option<&'static str>,
        non_cash_year: Option<i32>,
        dividend_rows: usize,
    }

    impl MockTransport {
        fn new() -> Self {
            Self {
                requests: Arc::new(Mutex::new(Vec::new())),
                non_cash_path: None,
                non_cash_year: None,
                dividend_rows: 12,
            }
        }

        fn with_non_cash(path: &'static str, year: i32) -> Self {
            Self {
                non_cash_path: Some(path),
                non_cash_year: Some(year),
                ..Self::new()
            }
        }

        fn recorded(&self) -> Vec<RecordedMockRequest> {
            self.requests.lock().expect("mock lock").clone()
        }
    }

    #[async_trait]
    impl HttpTransport for MockTransport {
        async fn send(&self, request: SafeHttpRequest) -> Result<SafeHttpResponse, TransportError> {
            self.requests
                .lock()
                .expect("mock lock")
                .push(RecordedMockRequest {
                    method: request.method,
                    path: request.path.clone(),
                    query: request.query.clone(),
                });
            if request.method == HttpMethod::Post && request.path == TOKEN_PATH {
                return Ok(SafeHttpResponse {
                    status: 200,
                    headers: Vec::new(),
                    body: br#"{"access_token":"mock-token","expires_in":3600}"#.to_vec(),
                });
            }
            if request.method != HttpMethod::Get {
                return Ok(SafeHttpResponse {
                    status: 404,
                    headers: Vec::new(),
                    body: br#"{"rt_cd":"1"}"#.to_vec(),
                });
            }
            if request.path == ReadChannel::DailyItemChartPrice.path() {
                let from_text =
                    query_value(&request.query, "FID_INPUT_DATE_1").expect("daily from date");
                let to_text =
                    query_value(&request.query, "FID_INPUT_DATE_2").expect("daily to date");
                let from = parse_compact_query_date(from_text);
                let to = parse_compact_query_date(to_text);
                let rows = mock_weekday_bars(from, to)
                    .into_iter()
                    .map(|(day, price, volume)| {
                        json!({
                            "stck_bsop_date": day.format("%Y%m%d").to_string(),
                            "stck_oprc": price.to_string(),
                            "stck_hgpr": price.to_string(),
                            "stck_lwpr": price.to_string(),
                            "stck_clpr": price.to_string(),
                            "acml_vol": volume.to_string(),
                            "acml_tr_pbmn": (price * volume as i64).to_string(),
                        })
                    })
                    .collect::<Vec<_>>();
                return Ok(ok_json(json!({
                    "rt_cd": "0",
                    "output1": {},
                    "output2": rows,
                })));
            }
            if request.path == ReadChannel::InquirePrice.path() {
                return Ok(ok_json(json!({
                    "rt_cd": "0",
                    "output1": {"stck_prpr": "12345"},
                })));
            }
            let query_year = query_value(&request.query, "F_DT")
                .and_then(|value| value.get(0..4))
                .and_then(|value| value.parse::<i32>().ok());
            if Some(request.path.as_str()) == self.non_cash_path
                && self
                    .non_cash_year
                    .is_none_or(|year| Some(year) == query_year)
            {
                let record_date = query_year
                    .map(|year| format!("{year}0601"))
                    .unwrap_or_else(|| "20260101".to_owned());
                return Ok(ok_json(json!({
                    "rt_cd": "0",
                    "output1": [{"record_date": record_date}],
                })));
            }
            if request.path == ReadChannel::Dividend.path() {
                let from_text = query_value(&request.query, "F_DT").expect("ksd from date");
                let symbol = query_value(&request.query, "SHT_CD").expect("ksd symbol");
                let year = &from_text[0..4];
                let rows = (0..self.dividend_rows)
                    .map(|index| {
                        json!({
                            "stk_shrn_iscd": symbol,
                            "stk_divi_rate": "0.00",
                            "record_date": format!("{year}01{:02}", index + 1),
                        })
                    })
                    .collect::<Vec<_>>();
                return Ok(ok_json(json!({"rt_cd": "0", "output1": rows})));
            }
            if KIS_ACTION_SPECS
                .iter()
                .any(|spec| spec.channel.path() == request.path)
            {
                return Ok(ok_json(json!({"rt_cd": "0", "output1": []})));
            }
            Ok(SafeHttpResponse {
                status: 404,
                headers: Vec::new(),
                body: br#"{"rt_cd":"1"}"#.to_vec(),
            })
        }
    }

    struct MockStore {
        catalog: Vec<InstrumentCatalogRow>,
        calendar: Vec<NaiveDate>,
        runs: Mutex<Vec<CollectorRunRow>>,
    }

    impl MockStore {
        fn with_catalog(entries: &[(&str, bool, &str)]) -> Self {
            Self {
                catalog: entries
                    .iter()
                    .map(|(instrument_id, is_active, data_source)| {
                        catalog_row(instrument_id, *is_active, data_source)
                    })
                    .collect(),
                calendar: Vec::new(),
                runs: Mutex::new(Vec::new()),
            }
        }

        fn runs(&self) -> Vec<CollectorRunRow> {
            self.runs.lock().expect("runs lock").clone()
        }
    }

    #[async_trait]
    impl BackfillStore for MockStore {
        async fn list_instrument_catalog(&self) -> Result<Vec<InstrumentCatalogRow>, DbError> {
            Ok(self.catalog.clone())
        }

        async fn previous_open_trading_date(
            &self,
            before_or_on: NaiveDate,
        ) -> Result<Option<NaiveDate>, DbError> {
            Ok(self
                .calendar
                .iter()
                .rev()
                .copied()
                .find(|date| *date <= before_or_on))
        }

        async fn start_collector_run(
            &self,
            scope: &str,
            from_date: Option<NaiveDate>,
            to_date: Option<NaiveDate>,
        ) -> Result<CollectorRunRow, DbError> {
            let row = CollectorRunRow {
                run_id: Uuid::new_v4(),
                scope: scope.to_owned(),
                from_date,
                to_date,
                status: "RUNNING".to_owned(),
                kis_get_count: 0,
                ksd_halt_code: None,
                error_code: None,
                started_at: Utc::now(),
                finished_at: None,
            };
            self.runs.lock().expect("runs lock").push(row.clone());
            Ok(row)
        }

        async fn finish_collector_run(
            &self,
            run_id: Uuid,
            status: &str,
            kis_get_count: i32,
            ksd_halt_code: Option<&str>,
            error_code: Option<&str>,
        ) -> Result<CollectorRunRow, DbError> {
            let mut runs = self.runs.lock().expect("runs lock");
            let row = runs
                .iter_mut()
                .find(|row| row.run_id == run_id)
                .ok_or(DbError::NotFound)?;
            row.status = status.to_owned();
            row.kis_get_count = kis_get_count;
            row.ksd_halt_code = ksd_halt_code.map(str::to_owned);
            row.error_code = error_code.map(str::to_owned);
            row.finished_at = Some(Utc::now());
            Ok(row.clone())
        }
    }

    fn ok_json(value: Value) -> SafeHttpResponse {
        SafeHttpResponse {
            status: 200,
            headers: Vec::new(),
            body: value.to_string().into_bytes(),
        }
    }

    fn query_value<'a>(query: &'a [(String, String)], key: &str) -> Option<&'a str> {
        query
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    fn parse_compact_query_date(text: &str) -> NaiveDate {
        let year = text[0..4].parse::<i32>().expect("year");
        let month = text[4..6].parse::<u32>().expect("month");
        let day = text[6..8].parse::<u32>().expect("day");
        NaiveDate::from_ymd_opt(year, month, day).expect("valid query date")
    }

    fn mock_weekday_bars(from: NaiveDate, to: NaiveDate) -> Vec<(NaiveDate, i64, u64)> {
        let mut bars = Vec::new();
        let mut date = from;
        while date <= to {
            if !matches!(date.weekday(), Weekday::Sat | Weekday::Sun) {
                let ordinal = date.num_days_from_ce() as i64;
                let price = 10_000 + (ordinal % 500) * 10;
                let volume = 1_000 + (ordinal % 100) as u64;
                bars.push((date, price, volume));
            }
            date += ChronoDuration::days(1);
        }
        bars
    }

    fn mock_client(transport: MockTransport) -> KisReadClient<MockTransport> {
        KisReadClient::with_min_interval(
            transport,
            Secret::new("mock-app-key".to_owned()),
            Secret::new("mock-app-secret".to_owned()),
            StdDuration::ZERO,
        )
    }

    fn catalog_row(
        instrument_id: &str,
        is_active: bool,
        data_source: &str,
    ) -> InstrumentCatalogRow {
        let timestamp = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .expect("timestamp")
            .with_timezone(&Utc);
        InstrumentCatalogRow {
            instrument_id: instrument_id.to_owned(),
            display_name: "ETF".to_owned(),
            asset_class: "BOND_ETF".to_owned(),
            tax_class: "TAXABLE_NON_EQUITY_ETF".to_owned(),
            return_basis: "PRICE_RETURN_ONLY".to_owned(),
            data_source: data_source.to_owned(),
            is_active,
            created_at: timestamp,
            updated_at: timestamp,
        }
    }

    fn trading_date(year: i32, month: u32, day: u32) -> TradingDate {
        TradingDate::from_ymd(year, month, day).expect("trading date")
    }

    fn naive_date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("naive date")
    }

    fn fixed_now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-25T00:00:00Z")
            .expect("timestamp")
            .with_timezone(&Utc)
    }

    fn curated_row_for_mock(
        instrument: &InstrumentId,
        day: NaiveDate,
        price_krw: i64,
        volume: u64,
    ) -> CuratedBarRow {
        let trading_date = TradingDate::from_naive(day);
        let price = Price::from_krw_int(price_krw).expect("price");
        let volume_i64 = i64::try_from(volume).expect("volume");
        CuratedBarRow {
            instrument_id: instrument.clone(),
            trading_date,
            market_open_ts: UtcTimestamp::parse_rfc3339(&format!("{trading_date}T00:00:00Z"))
                .expect("open timestamp"),
            market_close_ts: UtcTimestamp::parse_rfc3339(&format!("{trading_date}T06:30:00Z"))
                .expect("close timestamp"),
            open: price,
            high: price,
            low: price,
            close: price,
            volume: volume_i64,
            trading_value: Some(price_krw * volume_i64),
            currency: Currency::Krw,
            source: "kis".to_owned(),
            ingested_at: UtcTimestamp::parse_rfc3339("2026-12-25T00:00:00Z")
                .expect("ingested timestamp"),
            batch_id: "seed-batch".to_owned(),
            raw_hash: ContentHash::from_bytes(b"seed-raw"),
        }
    }

    fn write_mock_year(root: &WritableDataRoot, instrument: &InstrumentId, year: i32) -> usize {
        let start = naive_date(year, 1, 1);
        let end = naive_date(year, 12, 31);
        let rows = mock_weekday_bars(start, end)
            .into_iter()
            .map(|(day, price, volume)| curated_row_for_mock(instrument, day, price, volume))
            .collect::<Vec<_>>();
        let count = rows.len();
        write_curated_rows_for_version(root, instrument, 1, &rows).expect("seed curated rows");
        count
    }

    fn get_recorded(requests: &[RecordedMockRequest]) -> Vec<&RecordedMockRequest> {
        requests
            .iter()
            .filter(|request| request.method == HttpMethod::Get)
            .collect()
    }

    #[tokio::test]
    async fn ten_year_monthly_dividend_backfill_uses_bounded_kis_gets() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let store = MockStore::with_catalog(&[("304660.KRX", true, "KIS_READ_DAILY_KSD")]);
        let transport = MockTransport::new();
        let observer = transport.clone();
        let client = mock_client(transport);
        let request = BackfillRequest::new(
            "304660",
            trading_date(2016, 1, 1),
            Some(trading_date(2025, 12, 31)),
        );
        let summary = run_backfill_etf(&writer, &store, &client, request, fixed_now())
            .await
            .expect("10-year backfill");
        assert_eq!(summary.symbol, "304660.KRX");
        assert_eq!(summary.years_fetched, 10);
        assert_eq!(summary.years_skipped, 0);
        assert_eq!(summary.kis_get_count, 111);
        let runs = store.runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].scope, "ETF11");
        assert_eq!(runs[0].status, "SUCCEEDED");
        assert_eq!(runs[0].kis_get_count, summary.kis_get_count as i32);
        assert!(runs[0].finished_at.is_some());
        assert!(summary.kis_get_count <= 125);
        let recorded = observer.recorded();
        assert_eq!(
            get_recorded(&recorded).len(),
            summary.kis_get_count as usize
        );
        let dividend_requests = recorded
            .iter()
            .filter(|request| request.path == ReadChannel::Dividend.path())
            .collect::<Vec<_>>();
        assert_eq!(dividend_requests.len(), 10);
        for request in &dividend_requests {
            let from = query_value(&request.query, "F_DT").expect("F_DT");
            let to = query_value(&request.query, "T_DT").expect("T_DT");
            assert!(from.ends_with("0101"));
            assert!(to.ends_with("1231"));
            assert_eq!(&from[0..4], &to[0..4]);
            assert_eq!(query_value(&request.query, "SHT_CD"), Some("304660"));
        }
        let expected_rows = (2016..=2025)
            .map(|year| mock_weekday_bars(naive_date(year, 1, 1), naive_date(year, 12, 31)).len())
            .sum::<usize>();
        assert_eq!(summary.rows_written, expected_rows);
        let instrument = InstrumentId::parse("304660.KRX").expect("instrument");
        let rows =
            load_latest_curated_rows(&writer.as_read_only(), &instrument).expect("curated rows");
        assert_eq!(rows.len(), expected_rows);
        assert_eq!(
            rows.first().expect("first").trading_date,
            trading_date(2016, 1, 1)
        );
        assert_eq!(
            rows.last().expect("last").trading_date,
            trading_date(2025, 12, 31)
        );
    }

    #[tokio::test]
    async fn second_run_skips_completed_years_with_zero_kis_gets() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let store = MockStore::with_catalog(&[("195980.KRX", true, "KIS_READ_DAILY_KSD")]);
        let transport = MockTransport::new();
        let observer = transport.clone();
        let client = mock_client(transport);
        let request = BackfillRequest::new(
            "195980",
            trading_date(2024, 1, 1),
            Some(trading_date(2024, 12, 31)),
        );
        let first = run_backfill_etf(&writer, &store, &client, request.clone(), fixed_now())
            .await
            .expect("first run");
        assert_eq!(first.years_fetched, 1);
        assert_eq!(first.years_skipped, 0);
        assert_eq!(first.kis_get_count, 12);
        let total_requests_after_first = observer.recorded().len();
        let second = run_backfill_etf(&writer, &store, &client, request, fixed_now())
            .await
            .expect("second run");
        assert_eq!(second.years_fetched, 0);
        assert_eq!(second.years_skipped, 1);
        assert_eq!(second.rows_written, 0);
        assert_eq!(second.kis_get_count, 0);
        assert_eq!(observer.recorded().len(), total_requests_after_first);
    }

    #[tokio::test]
    async fn resume_skips_prepopulated_complete_years_without_kis_calls() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let instrument = InstrumentId::parse("305080.KRX").expect("instrument");
        write_mock_year(&writer, &instrument, 2020);
        write_mock_year(&writer, &instrument, 2021);
        let store = MockStore::with_catalog(&[("305080.KRX", true, "KIS_READ_DAILY_KSD")]);
        let transport = MockTransport::new();
        let observer = transport.clone();
        let client = mock_client(transport);
        let request = BackfillRequest::new(
            "305080",
            trading_date(2020, 1, 1),
            Some(trading_date(2023, 12, 31)),
        );
        let summary = run_backfill_etf(&writer, &store, &client, request, fixed_now())
            .await
            .expect("resumed backfill");
        assert_eq!(summary.years_skipped, 2);
        assert_eq!(summary.years_fetched, 2);
        let expected_rows = [2022, 2023]
            .into_iter()
            .map(|year| mock_weekday_bars(naive_date(year, 1, 1), naive_date(year, 12, 31)).len())
            .sum::<usize>();
        assert_eq!(summary.rows_written, expected_rows);
        assert_eq!(summary.kis_get_count, 23);
        let recorded = observer.recorded();
        assert_eq!(
            get_recorded(&recorded).len(),
            summary.kis_get_count as usize
        );
        for request in get_recorded(&recorded) {
            for key in ["F_DT", "FID_INPUT_DATE_1", "FID_INPUT_DATE_2"] {
                if let Some(value) = query_value(&request.query, key) {
                    assert!(
                        !value.starts_with("2020") && !value.starts_with("2021"),
                        "completed year was queried again: {key}={value}"
                    );
                }
            }
        }
        for year in [2020, 2021, 2022, 2023] {
            assert!(
                latest_version(writer.as_read_only().root(), &instrument, year)
                    .expect("latest version")
                    .is_some(),
                "missing curated partition for {year}"
            );
        }
    }

    #[tokio::test]
    async fn non_cash_ksd_action_halts_without_writing_curated_for_that_year() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let instrument = InstrumentId::parse("305080.KRX").expect("instrument");
        let store = MockStore::with_catalog(&[("305080.KRX", true, "KIS_READ_DAILY_KSD")]);
        let transport = MockTransport::with_non_cash(ReadChannel::BonusIssue.path(), 2021);
        let client = mock_client(transport);
        let request = BackfillRequest::new(
            "305080",
            trading_date(2020, 1, 1),
            Some(trading_date(2021, 12, 31)),
        );
        let error = run_backfill_etf(&writer, &store, &client, request, fixed_now())
            .await
            .expect_err("non-cash action must halt");
        assert!(matches!(
            error,
            CatchupError::HaltedNonCashCorporateAction {
                class: KsdActionClass::BonusIssue,
                ref symbol,
            } if symbol == "305080"
        ));
        let runs = store.runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "HALTED_KSD");
        assert_eq!(runs[0].ksd_halt_code.as_deref(), Some("BONUS_ISSUE"));
        assert_eq!(runs[0].error_code.as_deref(), Some("BONUS_ISSUE"));
        assert!(runs[0].finished_at.is_some());
        assert_eq!(
            latest_version(writer.as_read_only().root(), &instrument, 2020).expect("2020 version"),
            Some(1)
        );
        assert_eq!(
            latest_version(writer.as_read_only().root(), &instrument, 2021).expect("2021 version"),
            None
        );
        let rows =
            load_latest_curated_rows(&writer.as_read_only(), &instrument).expect("curated rows");
        assert!(!rows.is_empty());
        assert!(
            rows.iter()
                .all(|row| row.trading_date.as_naive().year() == 2020)
        );
    }

    #[tokio::test]
    async fn overlapping_price_mismatch_returns_overlap_changed() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let instrument = InstrumentId::parse("195980.KRX").expect("instrument");
        let conflict_day = naive_date(2024, 1, 1);
        let mock_price = mock_weekday_bars(conflict_day, conflict_day)[0].1;
        assert_ne!(mock_price, 12_345);
        let conflicting = vec![curated_row_for_mock(
            &instrument,
            conflict_day,
            12_345,
            1_000,
        )];
        write_curated_rows_for_version(&writer, &instrument, 1, &conflicting)
            .expect("seed conflict row");
        let store = MockStore::with_catalog(&[("195980.KRX", true, "KIS_READ_DAILY_KSD")]);
        let transport = MockTransport::new();
        let client = mock_client(transport);
        let request = BackfillRequest::new(
            "195980",
            trading_date(2024, 1, 1),
            Some(trading_date(2024, 12, 31)),
        );
        let error = run_backfill_etf(&writer, &store, &client, request, fixed_now())
            .await
            .expect_err("overlap change must fail");
        assert!(matches!(
            error,
            CatchupError::OverlapChanged { ref symbol, date }
                if symbol == "195980.KRX" && date == trading_date(2024, 1, 1)
        ));
        assert_eq!(
            latest_version(writer.as_read_only().root(), &instrument, 2024)
                .expect("latest version"),
            Some(1)
        );
        let rows =
            load_latest_curated_rows(&writer.as_read_only(), &instrument).expect("curated rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].close,
            Price::from_krw_int(12_345).expect("seeded price")
        );
    }

    #[tokio::test]
    async fn unregistered_inactive_and_non_kis_symbols_are_rejected_without_kis_calls() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let store = MockStore::with_catalog(&[
            ("261240.KRX", false, "KIS_READ_DAILY_KSD"),
            ("192090.KRX", true, "KIS_PLUS_OPENDART"),
        ]);
        let transport = MockTransport::new();
        let observer = transport.clone();
        let client = mock_client(transport);
        for (symbol, expected) in [
            ("305080", "instrument_not_registered"),
            ("261240", "instrument_inactive"),
            ("192090", "instrument_not_kis_read_daily_ksd"),
        ] {
            let request = BackfillRequest::new(
                symbol,
                trading_date(2024, 1, 1),
                Some(trading_date(2024, 12, 31)),
            );
            let error = run_backfill_etf(&writer, &store, &client, request, fixed_now())
                .await
                .expect_err("precondition must reject symbol");
            assert!(
                matches!(error, CatchupError::MissingData(code) if code == expected),
                "unexpected error for {symbol}: {error:?}"
            );
        }
        let request = BackfillRequest::new(
            "not-a-symbol",
            trading_date(2024, 1, 1),
            Some(trading_date(2024, 12, 31)),
        );
        assert!(matches!(
            run_backfill_etf(&writer, &store, &client, request, fixed_now()).await,
            Err(CatchupError::Domain(_))
        ));
        let store = MockStore::with_catalog(&[("305080.KRX", true, "KIS_READ_DAILY_KSD")]);
        let request = BackfillRequest::new(
            "305080",
            trading_date(2024, 12, 31),
            Some(trading_date(2024, 1, 1)),
        );
        let error = run_backfill_etf(&writer, &store, &client, request, fixed_now())
            .await
            .expect_err("inverted range must fail");
        assert!(matches!(error, CatchupError::InvalidInput("date_range")));
        assert!(observer.recorded().is_empty());
        assert_eq!(client.kis_get_count(), 0);
    }

    #[test]
    fn year_is_complete_rejects_interior_may_to_nov_gap() {
        let instrument = InstrumentId::parse("304660.KRX").expect("instrument");
        let mut dates = Vec::new();
        for (start, end) in [
            (naive_date(2024, 1, 2), naive_date(2024, 5, 31)),
            (naive_date(2024, 11, 1), naive_date(2024, 12, 31)),
        ] {
            let mut day = start;
            while day <= end {
                if !matches!(day.weekday(), Weekday::Sat | Weekday::Sun) {
                    dates.push(day);
                }
                day += ChronoDuration::days(1);
            }
        }
        let rows = dates
            .into_iter()
            .map(|day| curated_row_for_mock(&instrument, day, 10_000, 1_000))
            .collect::<Vec<_>>();
        assert!(!year_is_complete(
            &rows,
            naive_date(2024, 1, 1),
            naive_date(2024, 12, 31),
            false,
            naive_date(2024, 12, 31)
        ));
        let complete_rows = mock_weekday_bars(naive_date(2024, 1, 1), naive_date(2024, 12, 31))
            .into_iter()
            .map(|(day, price, volume)| curated_row_for_mock(&instrument, day, price, volume))
            .collect::<Vec<_>>();
        assert!(year_is_complete(
            &complete_rows,
            naive_date(2024, 1, 1),
            naive_date(2024, 12, 31),
            false,
            naive_date(2024, 12, 31)
        ));
    }

    #[test]
    fn fresh_previous_open_ignores_stale_and_future_calendar_dates() {
        let target = naive_date(2026, 12, 24);
        assert_eq!(
            fresh_previous_open(Some(naive_date(2026, 12, 24)), target),
            Some(naive_date(2026, 12, 24))
        );
        assert_eq!(
            fresh_previous_open(Some(naive_date(2026, 12, 10)), target),
            Some(naive_date(2026, 12, 10))
        );
        assert_eq!(
            fresh_previous_open(Some(naive_date(2026, 12, 9)), target),
            None
        );
        assert_eq!(
            fresh_previous_open(Some(naive_date(2026, 12, 25)), target),
            None
        );
        assert_eq!(fresh_previous_open(None, target), None);
    }

    #[tokio::test]
    async fn stale_trading_calendar_beyond_14_days_is_ignored_for_default_to() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let mut store = MockStore::with_catalog(&[("305080.KRX", true, "KIS_READ_DAILY_KSD")]);
        store.calendar = vec![naive_date(2020, 1, 2)];
        let transport = MockTransport::new();
        let client = mock_client(transport);
        let request = BackfillRequest::new("305080", trading_date(2026, 12, 20), None);
        let summary = run_backfill_etf(&writer, &store, &client, request, fixed_now())
            .await
            .expect("stale calendar should be ignored");
        assert_eq!(summary.to, trading_date(2026, 12, 24));
        assert_eq!(store.runs()[0].status, "SUCCEEDED");
    }

    #[tokio::test]
    async fn backfill_refetches_year_with_interior_gap_instead_of_skipping() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let instrument = InstrumentId::parse("304660.KRX").expect("instrument");
        let rows = mock_weekday_bars(naive_date(2024, 1, 1), naive_date(2024, 12, 31))
            .into_iter()
            .filter(|(day, _, _)| {
                let month = day.month();
                !(6..=10).contains(&month)
            })
            .map(|(day, price, volume)| curated_row_for_mock(&instrument, day, price, volume))
            .collect::<Vec<_>>();
        write_curated_rows_for_version(&writer, &instrument, 1, &rows).expect("seed gap year");
        assert_eq!(
            latest_version(writer.as_read_only().root(), &instrument, 2024).expect("version"),
            Some(1)
        );
        let store = MockStore::with_catalog(&[("304660.KRX", true, "KIS_READ_DAILY_KSD")]);
        let transport = MockTransport::new();
        let client = mock_client(transport);
        let request = BackfillRequest::new(
            "304660",
            trading_date(2024, 1, 1),
            Some(trading_date(2024, 12, 31)),
        );
        let summary = run_backfill_etf(&writer, &store, &client, request, fixed_now())
            .await
            .expect("gap year should be fetched");
        assert_eq!(summary.years_fetched, 1);
        assert_eq!(summary.years_skipped, 0);
        assert!(summary.rows_written > 0);
        assert_eq!(
            latest_version(writer.as_read_only().root(), &instrument, 2024).expect("version"),
            Some(2)
        );
    }
}
