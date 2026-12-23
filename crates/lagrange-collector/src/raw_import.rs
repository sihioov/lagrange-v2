//! Import an immutable KIS daily-range raw batch into curated Parquet without
//! making any KIS network calls.
//!
//! `batch.json` in the supplied batch directory records the files to verify and
//! the request query used for each file. Bars files are integrity-checked by
//! size and SHA-256, parsed with the same validator as live reads, merged with
//! the latest curated rows, and written as new immutable year versions.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use chrono::{Datelike, Duration};
use lagrange_core::domain::{
    ContentHash, DailyBar, InstrumentId, KR_ETF_CORE_INSTRUMENTS, TradingDate, UtcTimestamp,
};
use lagrange_store::parquet::{CuratedBarRow, WritableDataRoot};
use serde::Deserialize;

use crate::catchup::{
    CatchupError, ParsedBar, bars_equal, curated_row_to_daily, latest_version,
    load_latest_curated_rows, parse_kis_daily_bars, parsed_to_curated_row,
    write_curated_rows_for_version,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawHistoryImportSummary {
    pub batch_id: String,
    pub symbols: usize,
    pub files_verified: usize,
    pub bars_imported: usize,
    pub bars_added: usize,
    pub partitions_written: usize,
}

#[derive(Debug, Deserialize)]
struct RawBatchManifest {
    batch_id: String,
    retrieved_at: String,
    files: Vec<RawBatchFile>,
}

#[derive(Debug, Deserialize)]
struct RawBatchFile {
    kind: String,
    file_name: String,
    content_hash: String,
    size_bytes: u64,
    request: RawBatchRequest,
}

#[derive(Debug, Deserialize)]
struct RawBatchRequest {
    query: Vec<(String, String)>,
}

/// Imports one ETF11 daily-range raw batch into curated year partitions.
///
/// Existing curated rows win on overlapping dates after verifying their OHLCV
/// matches. Only years that gain at least one new date get a new immutable
/// version.
pub fn import_etf11_raw_history(
    root: &WritableDataRoot,
    batch_dir: &Path,
) -> Result<RawHistoryImportSummary, CatchupError> {
    let manifest_bytes = fs::read(batch_dir.join("batch.json"))
        .map_err(|_| CatchupError::Io("read raw batch manifest"))?;
    let manifest: RawBatchManifest =
        serde_json::from_slice(&manifest_bytes).map_err(|_| CatchupError::MalformedJson)?;
    if !is_valid_batch_id(&manifest.batch_id) {
        return Err(CatchupError::InvalidResponse("raw_history_batch_id"));
    }
    if manifest.files.is_empty() {
        return Err(CatchupError::MissingField("files"));
    }
    let ingested_at = UtcTimestamp::parse_rfc3339(&manifest.retrieved_at)?;
    let retrieved_kst_date =
        TradingDate::from_naive((ingested_at.as_datetime() + Duration::hours(9)).date_naive());

    let mut imported: BTreeMap<InstrumentId, BTreeMap<TradingDate, (ParsedBar, ContentHash)>> =
        BTreeMap::new();
    let mut files_verified = 0usize;
    let mut seen_files: BTreeSet<&str> = BTreeSet::new();

    for file in &manifest.files {
        if file.kind != "bars" {
            return Err(CatchupError::InvalidResponse("raw_history_file_kind"));
        }
        if !is_safe_file_name(&file.file_name) {
            return Err(CatchupError::InvalidResponse("raw_history_file_name"));
        }
        if !seen_files.insert(file.file_name.as_str()) {
            return Err(CatchupError::InvalidResponse("raw_history_duplicate_file"));
        }
        let bytes = fs::read(batch_dir.join(&file.file_name))
            .map_err(|_| CatchupError::Io("read raw history bars file"))?;
        if bytes.len() as u64 != file.size_bytes {
            return Err(CatchupError::InvalidResponse("raw_history_file_size"));
        }
        let raw_hash = ContentHash::from_bytes(&bytes);
        if raw_hash.as_str() != file.content_hash.as_str() {
            return Err(CatchupError::InvalidResponse("raw_history_file_hash"));
        }
        files_verified += 1;

        let query = parse_query_map(&file.request.query)?;
        require_query_value(&query, "FID_COND_MRKT_DIV_CODE", "J")?;
        require_query_value(&query, "FID_PERIOD_DIV_CODE", "D")?;
        require_query_value(&query, "FID_ORG_ADJ_PRC", "1")?;

        let symbol_text = *query
            .get("FID_INPUT_ISCD")
            .ok_or(CatchupError::MissingField("FID_INPUT_ISCD"))?;
        let instrument = InstrumentId::from_krx_symbol(symbol_text)?;
        let canonical = instrument.canonical();
        if !KR_ETF_CORE_INSTRUMENTS.contains(&canonical.as_str()) {
            return Err(CatchupError::InvalidResponse("raw_history_symbol"));
        }

        let date_1 = query
            .get("FID_INPUT_DATE_1")
            .map(|value| parse_query_date(value))
            .transpose()?;
        let date_2 = query
            .get("FID_INPUT_DATE_2")
            .map(|value| parse_query_date(value))
            .transpose()?;
        if let (Some(start), Some(end)) = (date_1, date_2)
            && start > end
        {
            return Err(CatchupError::InvalidResponse("raw_history_query_date"));
        }

        let bars = parse_kis_daily_bars(&instrument, &bytes)?;
        let symbol_bars = imported.entry(instrument.clone()).or_default();
        for bar in bars {
            if date_1.is_some_and(|start| bar.trading_date < start)
                || date_2.is_some_and(|end| bar.trading_date > end)
            {
                return Err(CatchupError::InvalidResponse(
                    "raw_history_bar_out_of_range",
                ));
            }
            if bar.trading_date > retrieved_kst_date {
                return Err(CatchupError::InvalidResponse("raw_history_future_bar"));
            }
            if let Some((existing, _)) = symbol_bars.get(&bar.trading_date) {
                let existing_daily = existing.as_daily_bar()?;
                let incoming_daily = bar.as_daily_bar()?;
                if !bars_equal_strict(&existing_daily, &incoming_daily) {
                    return Err(CatchupError::OverlapChanged {
                        symbol: instrument.canonical(),
                        date: bar.trading_date,
                    });
                }
                continue;
            }
            symbol_bars.insert(bar.trading_date, (bar, raw_hash.clone()));
        }
    }

    for symbol in KR_ETF_CORE_INSTRUMENTS {
        let instrument = InstrumentId::parse(symbol)?;
        let has_bars = imported
            .get(&instrument)
            .is_some_and(|bars| !bars.is_empty());
        if !has_bars {
            return Err(CatchupError::MissingData("raw_history_etf11_symbol"));
        }
    }

    let reader = root.as_read_only();
    let mut summary = RawHistoryImportSummary {
        batch_id: manifest.batch_id.clone(),
        symbols: KR_ETF_CORE_INSTRUMENTS.len(),
        files_verified,
        bars_imported: 0,
        bars_added: 0,
        partitions_written: 0,
    };

    let mut pending_writes: Vec<(InstrumentId, i32, Vec<CuratedBarRow>)> = Vec::new();

    for symbol in KR_ETF_CORE_INSTRUMENTS {
        let instrument = InstrumentId::parse(symbol)?;
        let imported_bars = imported
            .get(&instrument)
            .ok_or(CatchupError::MissingData("raw_history_etf11_symbol"))?;
        summary.bars_imported += imported_bars.len();

        let existing_rows = load_latest_curated_rows(&reader, &instrument)?;
        let mut existing_seen_dates = BTreeSet::new();
        for row in &existing_rows {
            if row.instrument_id != instrument {
                return Err(CatchupError::InvalidResponse("existing_curated_instrument"));
            }
            if !existing_seen_dates.insert(row.trading_date) {
                return Err(CatchupError::DuplicateBarDate);
            }
        }
        let existing_daily = existing_rows
            .iter()
            .map(curated_row_to_daily)
            .collect::<Result<Vec<_>, _>>()?;
        let incoming_daily = imported_bars
            .values()
            .map(|(bar, _)| bar.as_daily_bar())
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(date) = detect_strict_overlap_conflict(&existing_daily, &incoming_daily) {
            return Err(CatchupError::OverlapChanged {
                symbol: instrument.canonical(),
                date,
            });
        }

        let mut by_date: BTreeMap<TradingDate, CuratedBarRow> = existing_rows
            .into_iter()
            .map(|row| (row.trading_date, row))
            .collect();
        let mut affected_years = BTreeSet::new();
        for (date, (bar, raw_hash)) in imported_bars {
            if by_date.contains_key(date) {
                continue;
            }
            affected_years.insert(date.as_naive().year());
            by_date.insert(
                *date,
                parsed_to_curated_row(bar, raw_hash.clone(), &manifest.batch_id, ingested_at)?,
            );
            summary.bars_added += 1;
        }

        for year in affected_years {
            let year_rows = by_date
                .values()
                .filter(|row| row.trading_date.as_naive().year() == year)
                .cloned()
                .collect::<Vec<_>>();
            pending_writes.push((instrument.clone(), year, year_rows));
        }
    }

    for (instrument, year, year_rows) in pending_writes {
        let next_version = latest_version(reader.root(), &instrument, year)?
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(CatchupError::Arithmetic)?;
        write_curated_rows_for_version(root, &instrument, next_version, &year_rows)?;
        summary.partitions_written += 1;
    }

    Ok(summary)
}

fn is_valid_batch_id(batch_id: &str) -> bool {
    !batch_id.is_empty()
        && batch_id.len() <= 128
        && batch_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn is_safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "batch.json"
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.chars().any(char::is_control)
        && !name.ends_with('.')
        && !name.ends_with(' ')
}

fn parse_query_map(query: &[(String, String)]) -> Result<BTreeMap<&str, &str>, CatchupError> {
    let mut parsed = BTreeMap::new();
    for (key, value) in query {
        if parsed.insert(key.as_str(), value.as_str()).is_some() {
            return Err(CatchupError::InvalidResponse(
                "raw_history_duplicate_query_key",
            ));
        }
    }
    Ok(parsed)
}

fn require_query_value(
    query: &BTreeMap<&str, &str>,
    field: &'static str,
    expected: &str,
) -> Result<(), CatchupError> {
    let value = *query.get(field).ok_or(CatchupError::MissingField(field))?;
    if value != expected {
        return Err(CatchupError::InvalidResponse("raw_history_query"));
    }
    Ok(())
}

fn parse_query_date(value: &str) -> Result<TradingDate, CatchupError> {
    let bytes = value.as_bytes();
    if bytes.len() != 8 || !bytes.iter().all(u8::is_ascii_digit) {
        return Err(CatchupError::InvalidResponse("raw_history_query_date"));
    }
    let year = value[0..4]
        .parse::<i32>()
        .map_err(|_| CatchupError::InvalidResponse("raw_history_query_date"))?;
    let month = value[4..6]
        .parse::<u32>()
        .map_err(|_| CatchupError::InvalidResponse("raw_history_query_date"))?;
    let day = value[6..8]
        .parse::<u32>()
        .map_err(|_| CatchupError::InvalidResponse("raw_history_query_date"))?;
    TradingDate::from_ymd(year, month, day)
        .map_err(|_| CatchupError::InvalidResponse("raw_history_query_date"))
}

fn bars_equal_strict(left: &DailyBar, right: &DailyBar) -> bool {
    bars_equal(left, right) && left.trading_value == right.trading_value
}

fn detect_strict_overlap_conflict(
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
        if !bars_equal_strict(prior, bar)
            && conflict.is_none_or(|date: TradingDate| bar.trading_date < date)
        {
            conflict = Some(bar.trading_date);
        }
    }
    conflict
}

#[cfg(test)]
mod tests {
    use super::*;
    use lagrange_core::domain::{Currency, Price};
    use serde_json::{Value, json};
    use tempfile::TempDir;

    const BATCH_ID: &str = "d746ef9f-7eed-5333-97db-cb064331bd06";
    const RETRIEVED_AT: &str = "2026-01-07T01:02:03Z";

    fn date(year: i32, month: u32, day: u32) -> TradingDate {
        TradingDate::from_ymd(year, month, day).expect("date")
    }

    fn instrument(canonical: &str) -> InstrumentId {
        InstrumentId::parse(canonical).expect("instrument")
    }

    fn daily_body(rows: &[(&str, &str, u64)]) -> Vec<u8> {
        let output2 = rows
            .iter()
            .map(|(day, price, volume)| {
                json!({
                    "stck_bsop_date": day,
                    "stck_oprc": price,
                    "stck_hgpr": price,
                    "stck_lwpr": price,
                    "stck_clpr": price,
                    "acml_vol": volume.to_string(),
                })
            })
            .collect::<Vec<_>>();
        serde_json::to_vec(&json!({
            "rt_cd": "0",
            "output1": {},
            "output2": output2,
        }))
        .expect("daily body")
    }

    fn daily_body_with_trading_value(rows: &[(&str, &str, u64, u64)]) -> Vec<u8> {
        let output2 = rows
            .iter()
            .map(|(day, price, volume, trading_value)| {
                json!({
                    "stck_bsop_date": day,
                    "stck_oprc": price,
                    "stck_hgpr": price,
                    "stck_lwpr": price,
                    "stck_clpr": price,
                    "acml_vol": volume.to_string(),
                    "acml_tr_pbmn": trading_value.to_string(),
                })
            })
            .collect::<Vec<_>>();
        serde_json::to_vec(&json!({
            "rt_cd": "0",
            "output1": {},
            "output2": output2,
        }))
        .expect("daily body")
    }

    fn manifest_file(file_name: &str, bytes: &[u8], symbol: &str) -> Value {
        let content_hash = ContentHash::from_bytes(bytes);
        json!({
            "kind": "bars",
            "file_name": file_name,
            "content_hash": content_hash.as_str(),
            "size_bytes": bytes.len() as u64,
            "request": {
                "query": [
                    ["FID_COND_MRKT_DIV_CODE", "J"],
                    ["FID_INPUT_ISCD", symbol],
                    ["FID_INPUT_DATE_1", "20160829"],
                    ["FID_INPUT_DATE_2", "20260828"],
                    ["FID_PERIOD_DIV_CODE", "D"],
                    ["FID_ORG_ADJ_PRC", "1"]
                ]
            }
        })
    }

    fn write_symbol_file(
        batch_dir: &Path,
        file_name: &str,
        symbol: &str,
        rows: &[(&str, &str, u64)],
    ) -> Value {
        let bytes = daily_body(rows);
        fs::write(batch_dir.join(file_name), &bytes).expect("write bars file");
        manifest_file(file_name, &bytes, symbol)
    }

    fn write_manifest(batch_dir: &Path, batch_id: &str, retrieved_at: &str, entries: &[Value]) {
        let manifest = json!({
            "batch_id": batch_id,
            "retrieved_at": retrieved_at,
            "files": entries,
        });
        fs::write(
            batch_dir.join("batch.json"),
            serde_json::to_vec(&manifest).expect("manifest json"),
        )
        .expect("write manifest");
    }

    fn all_symbol_entries(batch_dir: &Path, rows: &[(&str, &str, u64)]) -> Vec<Value> {
        KR_ETF_CORE_INSTRUMENTS
            .iter()
            .map(|canonical| {
                let symbol = instrument(canonical).symbol().to_owned();
                let file_name = format!("daily-{symbol}-01.json");
                write_symbol_file(batch_dir, &file_name, &symbol, rows)
            })
            .collect::<Vec<_>>()
    }

    fn write_all_symbols_batch(batch_dir: &Path, rows: &[(&str, &str, u64)]) {
        let entries = all_symbol_entries(batch_dir, rows);
        write_manifest(batch_dir, BATCH_ID, RETRIEVED_AT, &entries);
    }

    fn set_query_value(entry: &mut Value, key: &str, value: &str) {
        let query = entry["request"]["query"]
            .as_array_mut()
            .expect("query array");
        for pair in query.iter_mut() {
            let pair = pair.as_array_mut().expect("query pair");
            if pair[0].as_str() == Some(key) {
                pair[1] = json!(value);
                return;
            }
        }
        query.push(json!([key, value]));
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
            trading_value: None,
            currency: Currency::Krw,
            source: "kis".to_owned(),
            ingested_at: UtcTimestamp::parse_rfc3339("2026-01-01T00:00:00Z").expect("ingested"),
            batch_id: "existing-batch".to_owned(),
            raw_hash: ContentHash::from_bytes(b"existing"),
        }
    }

    fn write_existing_2026_rows(root: &WritableDataRoot, day: TradingDate, price: &str) {
        for canonical in KR_ETF_CORE_INSTRUMENTS {
            let instrument = instrument(canonical);
            let rows = vec![curated_row(&instrument, day, price, 1_000)];
            root.write_bars_partition("kr", &instrument, 2026, 1, &rows)
                .expect("write existing partition");
        }
    }

    #[test]
    fn multi_year_import_creates_new_versions_without_overwriting_existing() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        write_existing_2026_rows(&root, date(2026, 1, 5), "100.0000");
        write_all_symbols_batch(
            batch.path(),
            &[
                ("20251229", "90.0000", 900),
                ("20251230", "91.0000", 910),
                ("20260106", "101.0000", 1_010),
            ],
        );

        let summary = import_etf11_raw_history(&root, batch.path()).expect("import");
        assert_eq!(summary.batch_id, BATCH_ID);
        assert_eq!(summary.symbols, 11);
        assert_eq!(summary.files_verified, 11);
        assert_eq!(summary.bars_imported, 33);
        assert_eq!(summary.bars_added, 33);
        assert_eq!(summary.partitions_written, 22);

        let reader = root.as_read_only();
        let expected_ingested = UtcTimestamp::parse_rfc3339(RETRIEVED_AT).expect("timestamp");
        for canonical in KR_ETF_CORE_INSTRUMENTS {
            let instrument = instrument(canonical);
            let rows_2025 = reader
                .read_curated_symbol_bars("kr", &instrument, 2025, 1)
                .expect("2025 version 1");
            assert_eq!(rows_2025.len(), 2);
            assert_eq!(rows_2025[0].trading_date, date(2025, 12, 29));
            assert_eq!(rows_2025[1].trading_date, date(2025, 12, 30));
            assert!(rows_2025.iter().all(|row| row.batch_id == BATCH_ID));
            assert!(
                rows_2025
                    .iter()
                    .all(|row| row.ingested_at == expected_ingested)
            );

            let rows_2026_v1 = reader
                .read_curated_symbol_bars("kr", &instrument, 2026, 1)
                .expect("2026 version 1");
            assert_eq!(rows_2026_v1.len(), 1);
            assert_eq!(rows_2026_v1[0].trading_date, date(2026, 1, 5));
            assert_eq!(rows_2026_v1[0].batch_id, "existing-batch");

            let rows_2026_v2 = reader
                .read_curated_symbol_bars("kr", &instrument, 2026, 2)
                .expect("2026 version 2");
            assert_eq!(rows_2026_v2.len(), 2);
            assert_eq!(rows_2026_v2[0].trading_date, date(2026, 1, 5));
            assert_eq!(rows_2026_v2[0].batch_id, "existing-batch");
            assert_eq!(rows_2026_v2[1].trading_date, date(2026, 1, 6));
            assert_eq!(rows_2026_v2[1].batch_id, BATCH_ID);
            assert_eq!(rows_2026_v2[1].ingested_at, expected_ingested);
        }
    }

    #[test]
    fn second_import_is_idempotent() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        write_existing_2026_rows(&root, date(2026, 1, 5), "100.0000");
        write_all_symbols_batch(
            batch.path(),
            &[
                ("20251229", "90.0000", 900),
                ("20260106", "101.0000", 1_010),
            ],
        );

        let first = import_etf11_raw_history(&root, batch.path()).expect("first import");
        assert!(first.bars_added > 0);
        assert!(first.partitions_written > 0);

        let second = import_etf11_raw_history(&root, batch.path()).expect("second import");
        assert_eq!(second.bars_added, 0);
        assert_eq!(second.partitions_written, 0);
        assert_eq!(second.bars_imported, 22);
        assert_eq!(second.files_verified, 11);
    }

    #[test]
    fn hash_mismatch_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let mut entries = KR_ETF_CORE_INSTRUMENTS
            .iter()
            .map(|canonical| {
                let symbol = instrument(canonical).symbol().to_owned();
                let file_name = format!("daily-{symbol}-01.json");
                write_symbol_file(
                    batch.path(),
                    &file_name,
                    &symbol,
                    &[("20251229", "90.0000", 900)],
                )
            })
            .collect::<Vec<_>>();
        entries[0]["content_hash"] =
            json!("sha256:0000000000000000000000000000000000000000000000000000000000000000");
        write_manifest(batch.path(), BATCH_ID, RETRIEVED_AT, &entries);

        let error = import_etf11_raw_history(&root, batch.path()).expect_err("hash mismatch");
        assert!(matches!(
            error,
            CatchupError::InvalidResponse("raw_history_file_hash")
        ));
    }

    #[test]
    fn path_traversal_file_name_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let temp = TempDir::new().expect("batch parent");
        let batch_dir = temp.path().join("batch");
        fs::create_dir_all(&batch_dir).expect("create batch dir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let bytes = daily_body(&[("20251229", "90.0000", 900)]);
        fs::write(temp.path().join("evil.json"), &bytes).expect("write traversal target");
        let entry = manifest_file("../evil.json", &bytes, "069500");
        write_manifest(&batch_dir, BATCH_ID, RETRIEVED_AT, &[entry]);

        let error = import_etf11_raw_history(&root, &batch_dir).expect_err("path traversal");
        assert!(matches!(
            error,
            CatchupError::InvalidResponse("raw_history_file_name")
        ));
    }

    #[test]
    fn overlapping_ohlcv_conflict_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let conflict_day = date(2026, 1, 5);
        write_existing_2026_rows(&root, conflict_day, "100.0000");
        write_all_symbols_batch(batch.path(), &[("20260105", "200.0000", 1_000)]);

        let error = import_etf11_raw_history(&root, batch.path()).expect_err("overlap conflict");
        match error {
            CatchupError::OverlapChanged { symbol, date } => {
                assert_eq!(symbol, "069500.KRX");
                assert_eq!(date, conflict_day);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn missing_etf11_symbol_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let entries = KR_ETF_CORE_INSTRUMENTS
            .iter()
            .take(10)
            .map(|canonical| {
                let symbol = instrument(canonical).symbol().to_owned();
                let file_name = format!("daily-{symbol}-01.json");
                write_symbol_file(
                    batch.path(),
                    &file_name,
                    &symbol,
                    &[("20251229", "90.0000", 900)],
                )
            })
            .collect::<Vec<_>>();
        write_manifest(batch.path(), BATCH_ID, RETRIEVED_AT, &entries);

        let error = import_etf11_raw_history(&root, batch.path()).expect_err("missing symbol");
        assert!(matches!(
            error,
            CatchupError::MissingData("raw_history_etf11_symbol")
        ));
    }

    #[test]
    fn invalid_batch_id_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let mut batch_ids = vec![
            String::new(),
            "bad id".to_owned(),
            "bad/id".to_owned(),
            "bad.id".to_owned(),
        ];
        batch_ids.push("a".repeat(129));

        for batch_id in batch_ids {
            let batch = TempDir::new().expect("batch tempdir");
            let entries = all_symbol_entries(batch.path(), &[("20251229", "90.0000", 900)]);
            write_manifest(batch.path(), &batch_id, RETRIEVED_AT, &entries);

            let error = import_etf11_raw_history(&root, batch.path()).expect_err("bad batch id");
            assert!(matches!(
                error,
                CatchupError::InvalidResponse("raw_history_batch_id")
            ));
        }
    }

    #[test]
    fn unsafe_file_names_fail_closed() {
        let data = TempDir::new().expect("data tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let bytes = daily_body(&[("20251229", "90.0000", 900)]);
        let mut bad_names = [
            "",
            "batch.json",
            ".",
            "..",
            "a..b",
            "dir/file",
            "dir\\file",
            "trail.",
            "trail ",
            "ctrl\u{1}",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
        bad_names.push("a".repeat(256));

        for name in bad_names {
            let batch = TempDir::new().expect("batch tempdir");
            let entry = manifest_file(&name, &bytes, "069500");
            write_manifest(batch.path(), BATCH_ID, RETRIEVED_AT, &[entry]);

            let error =
                import_etf11_raw_history(&root, batch.path()).expect_err("unsafe file name");
            assert!(matches!(
                error,
                CatchupError::InvalidResponse("raw_history_file_name")
            ));
        }
    }

    #[test]
    fn unknown_file_kind_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let mut entries = all_symbol_entries(batch.path(), &[("20251229", "90.0000", 900)]);
        entries[0]["kind"] = json!("quotes");
        write_manifest(batch.path(), BATCH_ID, RETRIEVED_AT, &entries);

        let error = import_etf11_raw_history(&root, batch.path()).expect_err("unknown kind");
        assert!(matches!(
            error,
            CatchupError::InvalidResponse("raw_history_file_kind")
        ));
    }

    #[test]
    fn duplicate_file_name_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let mut entries = all_symbol_entries(batch.path(), &[("20251229", "90.0000", 900)]);
        let duplicate = entries[0].clone();
        entries.push(duplicate);
        write_manifest(batch.path(), BATCH_ID, RETRIEVED_AT, &entries);

        let error = import_etf11_raw_history(&root, batch.path()).expect_err("duplicate file");
        assert!(matches!(
            error,
            CatchupError::InvalidResponse("raw_history_duplicate_file")
        ));
    }

    #[test]
    fn duplicate_query_key_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let mut entries = all_symbol_entries(batch.path(), &[("20251229", "90.0000", 900)]);
        entries[0]["request"]["query"]
            .as_array_mut()
            .expect("query array")
            .push(json!(["FID_PERIOD_DIV_CODE", "D"]));
        write_manifest(batch.path(), BATCH_ID, RETRIEVED_AT, &entries);

        let error = import_etf11_raw_history(&root, batch.path()).expect_err("duplicate query key");
        assert!(matches!(
            error,
            CatchupError::InvalidResponse("raw_history_duplicate_query_key")
        ));
    }

    #[test]
    fn query_validation_rejects_wrong_market_period_and_adjustment_codes() {
        for (key, value) in [
            ("FID_COND_MRKT_DIV_CODE", "X"),
            ("FID_PERIOD_DIV_CODE", "W"),
            ("FID_ORG_ADJ_PRC", "0"),
        ] {
            let data = TempDir::new().expect("data tempdir");
            let batch = TempDir::new().expect("batch tempdir");
            let root = WritableDataRoot::open(data.path()).expect("open root");
            let mut entries = all_symbol_entries(batch.path(), &[("20251229", "90.0000", 900)]);
            set_query_value(&mut entries[0], key, value);
            write_manifest(batch.path(), BATCH_ID, RETRIEVED_AT, &entries);

            let error = import_etf11_raw_history(&root, batch.path()).expect_err("bad query");
            assert!(matches!(
                error,
                CatchupError::InvalidResponse("raw_history_query")
            ));
        }
    }

    #[test]
    fn bar_date_outside_query_range_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        write_all_symbols_batch(batch.path(), &[("20160828", "90.0000", 900)]);

        let error = import_etf11_raw_history(&root, batch.path()).expect_err("out of range");
        assert!(matches!(
            error,
            CatchupError::InvalidResponse("raw_history_bar_out_of_range")
        ));
    }

    #[test]
    fn future_bar_after_retrieved_kst_date_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        write_all_symbols_batch(batch.path(), &[("20260108", "90.0000", 900)]);

        let error = import_etf11_raw_history(&root, batch.path()).expect_err("future bar");
        assert!(matches!(
            error,
            CatchupError::InvalidResponse("raw_history_future_bar")
        ));
    }

    #[test]
    fn retrieved_kst_date_uses_utc_plus_nine_offset() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let entries = all_symbol_entries(batch.path(), &[("20260108", "90.0000", 900)]);
        write_manifest(batch.path(), BATCH_ID, "2026-01-07T16:00:00Z", &entries);

        let summary = import_etf11_raw_history(&root, batch.path()).expect("kst next day");
        assert_eq!(summary.bars_added, 11);
    }

    #[test]
    fn duplicate_existing_curated_date_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let stock = instrument("069500.KRX");
        let row = curated_row(&stock, date(2026, 1, 5), "100.0000", 1_000);
        root.write_bars_partition("kr", &stock, 2026, 1, &[row.clone(), row])
            .expect("write duplicate existing rows");
        write_all_symbols_batch(batch.path(), &[("20251229", "90.0000", 900)]);

        let error = import_etf11_raw_history(&root, batch.path()).expect_err("duplicate existing");
        assert!(matches!(error, CatchupError::DuplicateBarDate));
    }

    #[test]
    fn mismatched_existing_curated_instrument_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let other = instrument("005930.KRX");
        let rows = vec![curated_row(&other, date(2026, 1, 5), "100.0000", 1_000)];
        root.write_bars_partition("kr", &other, 2026, 1, &rows)
            .expect("write other symbol partition");
        let symbol_root = data.path().join("curated/bars/market=kr");
        fs::rename(
            symbol_root.join("symbol=005930.KRX"),
            symbol_root.join("symbol=069500.KRX"),
        )
        .expect("move mismatched partition");
        write_all_symbols_batch(batch.path(), &[("20251229", "90.0000", 900)]);

        let error = import_etf11_raw_history(&root, batch.path()).expect_err("mismatched existing");
        assert!(matches!(
            error,
            CatchupError::InvalidResponse("existing_curated_instrument")
        ));
    }

    #[test]
    fn trading_value_overlap_conflict_with_existing_curated_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let conflict_day = date(2026, 1, 5);
        for canonical in KR_ETF_CORE_INSTRUMENTS {
            let instrument = instrument(canonical);
            let mut row = curated_row(&instrument, conflict_day, "100.0000", 1_000);
            row.trading_value = Some(1_000);
            root.write_bars_partition("kr", &instrument, 2026, 1, &[row])
                .expect("write existing partition");
        }
        let bytes = daily_body_with_trading_value(&[("20260105", "100.0000", 1_000, 2_000)]);
        let entries = KR_ETF_CORE_INSTRUMENTS
            .iter()
            .map(|canonical| {
                let symbol = instrument(canonical).symbol().to_owned();
                let file_name = format!("daily-{symbol}-01.json");
                fs::write(batch.path().join(&file_name), &bytes).expect("write bars file");
                manifest_file(&file_name, &bytes, &symbol)
            })
            .collect::<Vec<_>>();
        write_manifest(batch.path(), BATCH_ID, RETRIEVED_AT, &entries);

        let error = import_etf11_raw_history(&root, batch.path())
            .expect_err("trading value overlap conflict");
        match error {
            CatchupError::OverlapChanged { symbol, date } => {
                assert_eq!(symbol, "069500.KRX");
                assert_eq!(date, conflict_day);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn trading_value_intrabatch_conflict_fails_closed() {
        let data = TempDir::new().expect("data tempdir");
        let batch = TempDir::new().expect("batch tempdir");
        let root = WritableDataRoot::open(data.path()).expect("open root");
        let mut entries = all_symbol_entries(batch.path(), &[("20251229", "90.0000", 900)]);
        let bytes = daily_body_with_trading_value(&[("20251229", "90.0000", 900, 999)]);
        let file_name = "daily-069500-02.json";
        fs::write(batch.path().join(file_name), &bytes).expect("write second bars file");
        entries.push(manifest_file(file_name, &bytes, "069500"));
        write_manifest(batch.path(), BATCH_ID, RETRIEVED_AT, &entries);

        let error = import_etf11_raw_history(&root, batch.path())
            .expect_err("intra-batch trading value conflict");
        match error {
            CatchupError::OverlapChanged {
                symbol,
                date: conflict_date,
            } => {
                assert_eq!(symbol, "069500.KRX");
                assert_eq!(conflict_date, date(2025, 12, 29));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
}
