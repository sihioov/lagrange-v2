//! Direct Arrow/Parquet Curated data root and read/write separation.
//!
//! No `polars` is used anywhere. Curated files use the exact `bars-v1` and
//! `adjusted-bars-v1` schemas from the Lagrange contract, with integer
//! `Decimal128` prices (scale 4) and adjustment factors (scale 8). There are
//! no floating-point columns.
//!
//! Partition layout:
//!
//! ```text
//! curated/bars/market=<m>/symbol=<instrument>/year=<yyyy>/version=<v>/bars.parquet
//! curated/bars/market=<m>/symbol=<instrument>/year=<yyyy>/version=<v>/adjusted_bars.parquet
//! ```
//!
//! A `version=<v>` directory is immutable: writers refuse to replace an
//! existing `bars.parquet` or `adjusted_bars.parquet` and publish through a
//! sibling `.tmp-<uuid>` file, `sync_all()`, and rename.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, Date32Array, Date32Builder, Decimal128Array, Decimal128Builder, Int64Array,
    Int64Builder, StringArray, StringBuilder, TimestampMicrosecondArray,
    TimestampMicrosecondBuilder,
};
use arrow::datatypes::{DataType, Field, Schema, TimeUnit};
use arrow::record_batch::RecordBatch;
use chrono::{DateTime, Datelike};
use lagrange_core::domain::{
    ContentHash, Currency, DailyBar, FixedPoint, InstrumentId, KR_ETF_CORE_INSTRUMENTS, Price,
    TradingDate, UtcTimestamp,
};
use parquet::arrow::ArrowWriter;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

pub use crate::raw::{
    FileEntry, ManifestAuditReport, ManifestEntry, RawBatchWrite, RawFileWrite, RawStoreError,
};

pub const BARS_SCHEMA_ID: &str = "bars-v1";
pub const ADJUSTED_BARS_SCHEMA_ID: &str = "adjusted-bars-v1";
pub const DECIMAL_PRECISION: u8 = 18;
pub const PRICE_DECIMAL_SCALE: i8 = 4;
pub const FACTOR_DECIMAL_SCALE: i8 = 8;

/// Stable adjustment series identifier (`split` | `total_return`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdjustmentKind {
    Split,
    TotalReturn,
}

impl AdjustmentKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Split => "split",
            Self::TotalReturn => "total_return",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "split" => Some(Self::Split),
            "total_return" => Some(Self::TotalReturn),
            _ => None,
        }
    }
}

impl std::fmt::Display for AdjustmentKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One `bars-v1` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CuratedBarRow {
    pub instrument_id: InstrumentId,
    pub trading_date: TradingDate,
    pub market_open_ts: UtcTimestamp,
    pub market_close_ts: UtcTimestamp,
    pub open: Price,
    pub high: Price,
    pub low: Price,
    pub close: Price,
    pub volume: i64,
    pub trading_value: Option<i64>,
    pub currency: Currency,
    pub source: String,
    pub ingested_at: UtcTimestamp,
    pub batch_id: String,
    pub raw_hash: ContentHash,
}

/// One `adjusted-bars-v1` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdjustedBarRow {
    pub instrument_id: InstrumentId,
    pub trading_date: TradingDate,
    pub market_open_ts: UtcTimestamp,
    pub market_close_ts: UtcTimestamp,
    pub open: Price,
    pub high: Price,
    pub low: Price,
    pub close: Price,
    pub volume: i64,
    pub trading_value: Option<i64>,
    pub adjustment_kind: AdjustmentKind,
    pub adjustment_factor: FixedPoint,
    pub adjustment_events: String,
    pub currency: Currency,
    pub source: String,
    pub ingested_at: UtcTimestamp,
    pub batch_id: String,
    pub raw_hash: ContentHash,
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error(transparent)]
    Raw(#[from] RawStoreError),
    #[error("i/o error during {context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    #[error("curated file not found: {path}")]
    NotFound { path: PathBuf },
    #[error("immutable curated partition already exists: {path}")]
    PartitionExists { path: PathBuf },
    #[error("invalid parquet at {path}: {detail}")]
    Parquet { path: PathBuf, detail: String },
    #[error("parquet schema mismatch at {path}: expected {expected}, got {actual}")]
    SchemaMismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    #[error("invalid curated row: {detail}")]
    InvalidRow { detail: String },
    #[error("invalid input {field}: {reason}")]
    InvalidInput { field: &'static str, reason: String },
    #[error("data root is not a directory: {path}")]
    InvalidRoot { path: PathBuf },
}

impl StoreError {
    fn invalid_row(detail: impl Into<String>) -> Self {
        Self::InvalidRow {
            detail: detail.into(),
        }
    }
}

fn io_err(context: impl Into<String>, source: std::io::Error) -> StoreError {
    StoreError::Io {
        context: context.into(),
        source,
    }
}

fn timestamp_type() -> DataType {
    DataType::Timestamp(TimeUnit::Microsecond, None)
}

fn price_type() -> DataType {
    DataType::Decimal128(DECIMAL_PRECISION, PRICE_DECIMAL_SCALE)
}

fn factor_type() -> DataType {
    DataType::Decimal128(DECIMAL_PRECISION, FACTOR_DECIMAL_SCALE)
}

/// Exact `bars-v1` Arrow schema.
pub fn bars_schema() -> Schema {
    Schema::new(vec![
        Field::new("instrument_id", DataType::Utf8, false),
        Field::new("trading_date", DataType::Date32, false),
        Field::new("market_open_ts", timestamp_type(), false),
        Field::new("market_close_ts", timestamp_type(), false),
        Field::new("open", price_type(), false),
        Field::new("high", price_type(), false),
        Field::new("low", price_type(), false),
        Field::new("close", price_type(), false),
        Field::new("volume", DataType::Int64, false),
        Field::new("trading_value", DataType::Int64, true),
        Field::new("currency", DataType::Utf8, false),
        Field::new("source", DataType::Utf8, false),
        Field::new("ingested_at", timestamp_type(), false),
        Field::new("batch_id", DataType::Utf8, false),
        Field::new("raw_hash", DataType::Utf8, false),
    ])
}

/// Exact `adjusted-bars-v1` Arrow schema.
pub fn adjusted_bars_schema() -> Schema {
    Schema::new(vec![
        Field::new("instrument_id", DataType::Utf8, false),
        Field::new("trading_date", DataType::Date32, false),
        Field::new("market_open_ts", timestamp_type(), false),
        Field::new("market_close_ts", timestamp_type(), false),
        Field::new("open", price_type(), false),
        Field::new("high", price_type(), false),
        Field::new("low", price_type(), false),
        Field::new("close", price_type(), false),
        Field::new("volume", DataType::Int64, false),
        Field::new("trading_value", DataType::Int64, true),
        Field::new("adjustment_kind", DataType::Utf8, false),
        Field::new("adjustment_factor", factor_type(), false),
        Field::new("adjustment_events", DataType::Utf8, false),
        Field::new("currency", DataType::Utf8, false),
        Field::new("source", DataType::Utf8, false),
        Field::new("ingested_at", timestamp_type(), false),
        Field::new("batch_id", DataType::Utf8, false),
        Field::new("raw_hash", DataType::Utf8, false),
    ])
}

fn validate_market(market: &str) -> Result<(), StoreError> {
    crate::raw::validate_scope_component("market", market)?;
    Ok(())
}

fn validate_year(year: i32) -> Result<(), StoreError> {
    if (1..=9999).contains(&year) {
        Ok(())
    } else {
        Err(StoreError::InvalidInput {
            field: "year",
            reason: format!("year {year} must be in 0001..=9999"),
        })
    }
}

fn partition_dir(
    root: &Path,
    market: &str,
    instrument: &InstrumentId,
    year: i32,
    version_display: &str,
) -> PathBuf {
    root.join("curated")
        .join("bars")
        .join(format!("market={market}"))
        .join(format!("symbol={}", instrument.canonical()))
        .join(format!("year={year:04}"))
        .join(format!("version={version_display}"))
}

/// `curated/bars/market={m}/symbol={instrument}/year={yyyy}/version={v}/bars.parquet`
pub fn bars_partition_path(
    root: &Path,
    market: &str,
    instrument: &InstrumentId,
    year: i32,
    version: u32,
) -> PathBuf {
    partition_dir(root, market, instrument, year, &version.to_string()).join("bars.parquet")
}

/// `curated/bars/market={m}/symbol={instrument}/year={yyyy}/version={v}/adjusted_bars.parquet`
pub fn adjusted_bars_partition_path(
    root: &Path,
    market: &str,
    instrument: &InstrumentId,
    year: i32,
    version: u32,
) -> PathBuf {
    partition_dir(root, market, instrument, year, &version.to_string())
        .join("adjusted_bars.parquet")
}

/// Read-only data root handle (the only root type `lagrange-api` may construct).
#[derive(Debug, Clone)]
pub struct ReadOnlyDataRoot {
    root: PathBuf,
}

impl ReadOnlyDataRoot {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        if !root.is_dir() {
            return Err(StoreError::InvalidRoot { path: root });
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn resolve(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        }
    }

    /// Reads any `bars-v1` Parquet file (absolute or relative to the data root).
    pub fn read_bars_file(&self, path: impl AsRef<Path>) -> Result<Vec<CuratedBarRow>, StoreError> {
        let path = self.resolve(path.as_ref());
        let batches = read_parquet_batches(&path, &bars_schema())?;
        decode_bars_batches(&path, batches)
    }

    /// Reads any `adjusted-bars-v1` Parquet file (absolute or relative to the data root).
    pub fn read_adjusted_bars_file(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<Vec<AdjustedBarRow>, StoreError> {
        let path = self.resolve(path.as_ref());
        let batches = read_parquet_batches(&path, &adjusted_bars_schema())?;
        decode_adjusted_bars_batches(&path, batches)
    }

    /// Reads one symbol/year/version `bars.parquet` partition.
    pub fn read_curated_symbol_bars(
        &self,
        market: &str,
        instrument: &InstrumentId,
        year: i32,
        version: u32,
    ) -> Result<Vec<CuratedBarRow>, StoreError> {
        validate_market(market)?;
        validate_year(year)?;
        let path = bars_partition_path(&self.root, market, instrument, year, version);
        self.read_bars_file(path)
    }

    /// Reads every fixed ETF11 symbol for one year/version partition.
    pub fn read_etf11_bars(
        &self,
        year: i32,
        version: u32,
    ) -> Result<Vec<CuratedBarRow>, StoreError> {
        validate_year(year)?;
        let mut rows = Vec::new();
        for symbol in KR_ETF_CORE_INSTRUMENTS {
            let instrument = InstrumentId::parse(symbol).map_err(|e| {
                StoreError::invalid_row(format!("invalid ETF11 symbol {symbol}: {e}"))
            })?;
            let mut part = self.read_curated_symbol_bars("kr", &instrument, year, version)?;
            rows.append(&mut part);
        }
        rows.sort_by(|a, b| {
            (a.trading_date, &a.instrument_id).cmp(&(b.trading_date, &b.instrument_id))
        });
        Ok(rows)
    }

    /// Reads all year partitions of a Stock V2 symbol for one generation.
    pub fn read_stock_v2_bars(
        &self,
        instrument: &InstrumentId,
        generation: u64,
    ) -> Result<Vec<DailyBar>, StoreError> {
        let symbol_dir = self
            .root
            .join("curated")
            .join("bars")
            .join("market=kr")
            .join(format!("symbol={}", instrument.canonical()));
        let entries = match fs::read_dir(&symbol_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound { path: symbol_dir });
            }
            Err(e) => return Err(io_err(format!("read {}", symbol_dir.display()), e)),
        };
        let mut years = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| io_err(format!("read {}", symbol_dir.display()), e))?;
            if !entry
                .file_type()
                .map_err(|e| io_err(format!("stat {}", entry.path().display()), e))?
                .is_dir()
            {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some(raw_year) = name.strip_prefix("year=")
                && let Ok(year) = raw_year.parse::<i32>()
            {
                years.push(year);
            }
        }
        years.sort_unstable();
        if years.is_empty() {
            return Err(StoreError::NotFound { path: symbol_dir });
        }

        let generation_display = generation.to_string();
        let mut bars = Vec::new();
        for year in years {
            let path = partition_dir(&self.root, "kr", instrument, year, &generation_display)
                .join("bars.parquet");
            let rows = self.read_bars_file(path)?;
            for row in rows {
                if row.instrument_id != *instrument || row.trading_date.as_naive().year() != year {
                    return Err(StoreError::invalid_row(format!(
                        "partition mismatch in year={year} for {instrument}: got {} on {}",
                        row.instrument_id, row.trading_date
                    )));
                }
                let volume = u64::try_from(row.volume).map_err(|_| {
                    StoreError::invalid_row(format!(
                        "negative volume {} for {} on {}",
                        row.volume, row.instrument_id, row.trading_date
                    ))
                })?;
                let trading_value = match row.trading_value {
                    Some(value) => Some(u64::try_from(value).map_err(|_| {
                        StoreError::invalid_row(format!(
                            "negative trading_value {value} for {} on {}",
                            row.instrument_id, row.trading_date
                        ))
                    })?),
                    None => None,
                };
                let adj_close = row.close;
                bars.push(DailyBar {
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
        bars.sort_by_key(|bar| bar.trading_date);
        Ok(bars)
    }

    /// Verifies every Raw file's SHA-256 against `manifest.jsonl` for one scope.
    pub fn verify_raw_manifest(
        &self,
        provider: &str,
        market: &str,
    ) -> Result<ManifestAuditReport, StoreError> {
        Ok(crate::raw::verify_raw_manifest(
            &self.root, provider, market,
        )?)
    }
}

/// Writable data root handle (only `lagrange-collector` constructs this).
#[derive(Debug, Clone)]
pub struct WritableDataRoot {
    root: PathBuf,
}

impl WritableDataRoot {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        fs::create_dir_all(&root)
            .map_err(|e| io_err(format!("create data root {}", root.display()), e))?;
        if !root.is_dir() {
            return Err(StoreError::InvalidRoot { path: root });
        }
        Ok(Self { root })
    }

    pub fn as_read_only(&self) -> ReadOnlyDataRoot {
        ReadOnlyDataRoot {
            root: self.root.clone(),
        }
    }

    /// Commits an immutable Raw batch and appends one JSONL manifest row.
    pub fn commit_raw_batch(&self, batch: RawBatchWrite) -> Result<ManifestEntry, StoreError> {
        Ok(crate::raw::commit_raw_batch(&self.root, batch)?)
    }

    /// Atomically writes `bars.parquet`; refuses to overwrite any existing file.
    pub fn write_bars_partition(
        &self,
        market: &str,
        instrument: &InstrumentId,
        year: i32,
        version: u32,
        rows: &[CuratedBarRow],
    ) -> Result<ContentHash, StoreError> {
        validate_market(market)?;
        validate_year(year)?;
        for row in rows {
            if row.instrument_id != *instrument || row.trading_date.as_naive().year() != year {
                return Err(StoreError::invalid_row(format!(
                    "row ({}, {}) does not match partition ({instrument}, year={year})",
                    row.instrument_id, row.trading_date
                )));
            }
        }
        let batch = bars_record_batch(rows)?;
        let dest = bars_partition_path(&self.root, market, instrument, year, version);
        write_curated_batch_atomic(&dest, bars_schema(), batch)
    }

    /// Atomically writes `adjusted_bars.parquet`; refuses to overwrite any existing file.
    pub fn write_adjusted_bars_partition(
        &self,
        market: &str,
        instrument: &InstrumentId,
        year: i32,
        version: u32,
        rows: &[AdjustedBarRow],
    ) -> Result<ContentHash, StoreError> {
        validate_market(market)?;
        validate_year(year)?;
        for row in rows {
            if row.instrument_id != *instrument || row.trading_date.as_naive().year() != year {
                return Err(StoreError::invalid_row(format!(
                    "row ({}, {}) does not match partition ({instrument}, year={year})",
                    row.instrument_id, row.trading_date
                )));
            }
        }
        let batch = adjusted_bars_record_batch(rows)?;
        let dest = adjusted_bars_partition_path(&self.root, market, instrument, year, version);
        write_curated_batch_atomic(&dest, adjusted_bars_schema(), batch)
    }
}

fn read_parquet_batches(path: &Path, expected: &Schema) -> Result<Vec<RecordBatch>, StoreError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(StoreError::NotFound {
                path: path.to_path_buf(),
            });
        }
        Err(e) => return Err(io_err(format!("open {}", path.display()), e)),
    };
    let builder =
        ParquetRecordBatchReaderBuilder::try_new(file).map_err(|e| StoreError::Parquet {
            path: path.to_path_buf(),
            detail: e.to_string(),
        })?;
    if builder.schema().as_ref() != expected {
        return Err(StoreError::SchemaMismatch {
            path: path.to_path_buf(),
            expected: format!("{expected:?}"),
            actual: format!("{:?}", builder.schema().as_ref()),
        });
    }
    let reader = builder.build().map_err(|e| StoreError::Parquet {
        path: path.to_path_buf(),
        detail: e.to_string(),
    })?;
    let mut batches = Vec::new();
    for batch in reader {
        batches.push(batch.map_err(|e| StoreError::Parquet {
            path: path.to_path_buf(),
            detail: e.to_string(),
        })?);
    }
    Ok(batches)
}

fn column<'a, T: Array + 'static>(batch: &'a RecordBatch, name: &str) -> Result<&'a T, StoreError> {
    let array = batch
        .column_by_name(name)
        .ok_or_else(|| StoreError::invalid_row(format!("missing column {name}")))?;
    array
        .as_any()
        .downcast_ref::<T>()
        .ok_or_else(|| StoreError::invalid_row(format!("column {name} has unexpected type")))
}

fn required_str<'a>(batch: &'a RecordBatch, name: &str, row: usize) -> Result<&'a str, StoreError> {
    let array = column::<StringArray>(batch, name)?;
    if array.is_null(row) {
        return Err(StoreError::invalid_row(format!(
            "column {name} is null at row {row}"
        )));
    }
    Ok(array.value(row))
}

fn optional_i64(batch: &RecordBatch, name: &str, row: usize) -> Result<Option<i64>, StoreError> {
    let array = column::<Int64Array>(batch, name)?;
    if array.is_null(row) {
        Ok(None)
    } else {
        Ok(Some(array.value(row)))
    }
}

fn required_i64(batch: &RecordBatch, name: &str, row: usize) -> Result<i64, StoreError> {
    let array = column::<Int64Array>(batch, name)?;
    if array.is_null(row) {
        return Err(StoreError::invalid_row(format!(
            "column {name} is null at row {row}"
        )));
    }
    Ok(array.value(row))
}

fn date_at(batch: &RecordBatch, name: &str, row: usize) -> Result<TradingDate, StoreError> {
    let array = column::<Date32Array>(batch, name)?;
    if array.is_null(row) {
        return Err(StoreError::invalid_row(format!(
            "column {name} is null at row {row}"
        )));
    }
    let days = array.value(row);
    TradingDate::from_days_since_unix_epoch(days)
        .map_err(|e| StoreError::invalid_row(format!("{name} at row {row}: {e}")))
}

fn timestamp_at(batch: &RecordBatch, name: &str, row: usize) -> Result<UtcTimestamp, StoreError> {
    let array = column::<TimestampMicrosecondArray>(batch, name)?;
    if array.is_null(row) {
        return Err(StoreError::invalid_row(format!(
            "column {name} is null at row {row}"
        )));
    }
    let micros = array.value(row);
    let dt = DateTime::from_timestamp_micros(micros).ok_or_else(|| {
        StoreError::invalid_row(format!(
            "{name} at row {row}: timestamp {micros} out of range"
        ))
    })?;
    Ok(UtcTimestamp::from_datetime(dt))
}

fn price_at(batch: &RecordBatch, name: &str, row: usize) -> Result<Price, StoreError> {
    let array = column::<Decimal128Array>(batch, name)?;
    if array.is_null(row) {
        return Err(StoreError::invalid_row(format!(
            "column {name} is null at row {row}"
        )));
    }
    let bits = array.value(row);
    let fixed = FixedPoint::from_i128(bits, PRICE_DECIMAL_SCALE as u8)
        .map_err(|e| StoreError::invalid_row(format!("{name} at row {row}: {e}")))?;
    Price::from_fixed(fixed)
        .map_err(|e| StoreError::invalid_row(format!("{name} at row {row}: {e}")))
}

fn factor_at(batch: &RecordBatch, name: &str, row: usize) -> Result<FixedPoint, StoreError> {
    let array = column::<Decimal128Array>(batch, name)?;
    if array.is_null(row) {
        return Err(StoreError::invalid_row(format!(
            "column {name} is null at row {row}"
        )));
    }
    let bits = array.value(row);
    FixedPoint::from_i128(bits, FACTOR_DECIMAL_SCALE as u8)
        .map_err(|e| StoreError::invalid_row(format!("{name} at row {row}: {e}")))
}

fn decode_bars_batches(
    path: &Path,
    batches: Vec<RecordBatch>,
) -> Result<Vec<CuratedBarRow>, StoreError> {
    let expected = bars_schema();
    let mut rows = Vec::new();
    for batch in batches {
        if batch.schema().as_ref() != &expected {
            return Err(StoreError::SchemaMismatch {
                path: path.to_path_buf(),
                expected: format!("{expected:?}"),
                actual: format!("{:?}", batch.schema().as_ref()),
            });
        }
        for i in 0..batch.num_rows() {
            let instrument_id = InstrumentId::parse(required_str(&batch, "instrument_id", i)?)
                .map_err(|e| StoreError::invalid_row(format!("instrument_id at row {i}: {e}")))?;
            let trading_date = date_at(&batch, "trading_date", i)?;
            let currency_code = required_str(&batch, "currency", i)?;
            let currency = match currency_code {
                "KRW" => Currency::Krw,
                other => {
                    return Err(StoreError::invalid_row(format!(
                        "currency at row {i}: unknown {other:?}"
                    )));
                }
            };
            let raw_hash = ContentHash::parse(required_str(&batch, "raw_hash", i)?)
                .map_err(|e| StoreError::invalid_row(format!("raw_hash at row {i}: {e}")))?;
            rows.push(CuratedBarRow {
                instrument_id,
                trading_date,
                market_open_ts: timestamp_at(&batch, "market_open_ts", i)?,
                market_close_ts: timestamp_at(&batch, "market_close_ts", i)?,
                open: price_at(&batch, "open", i)?,
                high: price_at(&batch, "high", i)?,
                low: price_at(&batch, "low", i)?,
                close: price_at(&batch, "close", i)?,
                volume: required_i64(&batch, "volume", i)?,
                trading_value: optional_i64(&batch, "trading_value", i)?,
                currency,
                source: required_str(&batch, "source", i)?.to_owned(),
                ingested_at: timestamp_at(&batch, "ingested_at", i)?,
                batch_id: required_str(&batch, "batch_id", i)?.to_owned(),
                raw_hash,
            });
        }
    }
    Ok(rows)
}

fn decode_adjusted_bars_batches(
    path: &Path,
    batches: Vec<RecordBatch>,
) -> Result<Vec<AdjustedBarRow>, StoreError> {
    let expected = adjusted_bars_schema();
    let mut rows = Vec::new();
    for batch in batches {
        if batch.schema().as_ref() != &expected {
            return Err(StoreError::SchemaMismatch {
                path: path.to_path_buf(),
                expected: format!("{expected:?}"),
                actual: format!("{:?}", batch.schema().as_ref()),
            });
        }
        for i in 0..batch.num_rows() {
            let instrument_id = InstrumentId::parse(required_str(&batch, "instrument_id", i)?)
                .map_err(|e| StoreError::invalid_row(format!("instrument_id at row {i}: {e}")))?;
            let trading_date = date_at(&batch, "trading_date", i)?;
            let kind_code = required_str(&batch, "adjustment_kind", i)?;
            let adjustment_kind = AdjustmentKind::parse(kind_code).ok_or_else(|| {
                StoreError::invalid_row(format!(
                    "adjustment_kind at row {i}: unknown {kind_code:?}"
                ))
            })?;
            let currency_code = required_str(&batch, "currency", i)?;
            let currency = match currency_code {
                "KRW" => Currency::Krw,
                other => {
                    return Err(StoreError::invalid_row(format!(
                        "currency at row {i}: unknown {other:?}"
                    )));
                }
            };
            let raw_hash = ContentHash::parse(required_str(&batch, "raw_hash", i)?)
                .map_err(|e| StoreError::invalid_row(format!("raw_hash at row {i}: {e}")))?;
            rows.push(AdjustedBarRow {
                instrument_id,
                trading_date,
                market_open_ts: timestamp_at(&batch, "market_open_ts", i)?,
                market_close_ts: timestamp_at(&batch, "market_close_ts", i)?,
                open: price_at(&batch, "open", i)?,
                high: price_at(&batch, "high", i)?,
                low: price_at(&batch, "low", i)?,
                close: price_at(&batch, "close", i)?,
                volume: required_i64(&batch, "volume", i)?,
                trading_value: optional_i64(&batch, "trading_value", i)?,
                adjustment_kind,
                adjustment_factor: factor_at(&batch, "adjustment_factor", i)?,
                adjustment_events: required_str(&batch, "adjustment_events", i)?.to_owned(),
                currency,
                source: required_str(&batch, "source", i)?.to_owned(),
                ingested_at: timestamp_at(&batch, "ingested_at", i)?,
                batch_id: required_str(&batch, "batch_id", i)?.to_owned(),
                raw_hash,
            });
        }
    }
    Ok(rows)
}

fn price_builder() -> Result<Decimal128Builder, StoreError> {
    Decimal128Builder::new()
        .with_precision_and_scale(DECIMAL_PRECISION, PRICE_DECIMAL_SCALE)
        .map_err(|e| StoreError::invalid_row(format!("price decimal builder: {e}")))
}

fn factor_builder() -> Result<Decimal128Builder, StoreError> {
    Decimal128Builder::new()
        .with_precision_and_scale(DECIMAL_PRECISION, FACTOR_DECIMAL_SCALE)
        .map_err(|e| StoreError::invalid_row(format!("factor decimal builder: {e}")))
}

fn bars_record_batch(rows: &[CuratedBarRow]) -> Result<RecordBatch, StoreError> {
    let mut instrument = StringBuilder::new();
    let mut trading_date = Date32Builder::new();
    let mut market_open = TimestampMicrosecondBuilder::new();
    let mut market_close = TimestampMicrosecondBuilder::new();
    let mut open = price_builder()?;
    let mut high = price_builder()?;
    let mut low = price_builder()?;
    let mut close = price_builder()?;
    let mut volume = Int64Builder::new();
    let mut trading_value = Int64Builder::new();
    let mut currency = StringBuilder::new();
    let mut source = StringBuilder::new();
    let mut ingested_at = TimestampMicrosecondBuilder::new();
    let mut batch_id = StringBuilder::new();
    let mut raw_hash = StringBuilder::new();

    for row in rows {
        instrument.append_value(row.instrument_id.to_string());
        trading_date.append_value(row.trading_date.days_since_unix_epoch());
        market_open.append_value(row.market_open_ts.as_datetime().timestamp_micros());
        market_close.append_value(row.market_close_ts.as_datetime().timestamp_micros());
        open.append_value(row.open.scale4_bits());
        high.append_value(row.high.scale4_bits());
        low.append_value(row.low.scale4_bits());
        close.append_value(row.close.scale4_bits());
        volume.append_value(row.volume);
        match row.trading_value {
            Some(value) => trading_value.append_value(value),
            None => trading_value.append_null(),
        }
        currency.append_value(row.currency.as_str());
        source.append_value(&row.source);
        ingested_at.append_value(row.ingested_at.as_datetime().timestamp_micros());
        batch_id.append_value(&row.batch_id);
        raw_hash.append_value(row.raw_hash.as_str());
    }

    let columns: Vec<ArrayRef> = vec![
        Arc::new(instrument.finish()),
        Arc::new(trading_date.finish()),
        Arc::new(market_open.finish()),
        Arc::new(market_close.finish()),
        Arc::new(open.finish()),
        Arc::new(high.finish()),
        Arc::new(low.finish()),
        Arc::new(close.finish()),
        Arc::new(volume.finish()),
        Arc::new(trading_value.finish()),
        Arc::new(currency.finish()),
        Arc::new(source.finish()),
        Arc::new(ingested_at.finish()),
        Arc::new(batch_id.finish()),
        Arc::new(raw_hash.finish()),
    ];
    RecordBatch::try_new(Arc::new(bars_schema()), columns)
        .map_err(|e| StoreError::invalid_row(format!("bars record batch: {e}")))
}

fn adjusted_bars_record_batch(rows: &[AdjustedBarRow]) -> Result<RecordBatch, StoreError> {
    let mut instrument = StringBuilder::new();
    let mut trading_date = Date32Builder::new();
    let mut market_open = TimestampMicrosecondBuilder::new();
    let mut market_close = TimestampMicrosecondBuilder::new();
    let mut open = price_builder()?;
    let mut high = price_builder()?;
    let mut low = price_builder()?;
    let mut close = price_builder()?;
    let mut volume = Int64Builder::new();
    let mut trading_value = Int64Builder::new();
    let mut adjustment_kind = StringBuilder::new();
    let mut adjustment_factor = factor_builder()?;
    let mut adjustment_events = StringBuilder::new();
    let mut currency = StringBuilder::new();
    let mut source = StringBuilder::new();
    let mut ingested_at = TimestampMicrosecondBuilder::new();
    let mut batch_id = StringBuilder::new();
    let mut raw_hash = StringBuilder::new();

    for row in rows {
        instrument.append_value(row.instrument_id.to_string());
        trading_date.append_value(row.trading_date.days_since_unix_epoch());
        market_open.append_value(row.market_open_ts.as_datetime().timestamp_micros());
        market_close.append_value(row.market_close_ts.as_datetime().timestamp_micros());
        open.append_value(row.open.scale4_bits());
        high.append_value(row.high.scale4_bits());
        low.append_value(row.low.scale4_bits());
        close.append_value(row.close.scale4_bits());
        volume.append_value(row.volume);
        match row.trading_value {
            Some(value) => trading_value.append_value(value),
            None => trading_value.append_null(),
        }
        adjustment_kind.append_value(row.adjustment_kind.as_str());
        let factor = row
            .adjustment_factor
            .with_scale(FACTOR_DECIMAL_SCALE as u8)
            .map_err(|e| {
                StoreError::invalid_row(format!(
                    "adjustment_factor for {} on {}: {e}",
                    row.instrument_id, row.trading_date
                ))
            })?;
        adjustment_factor.append_value(factor.bits());
        adjustment_events.append_value(&row.adjustment_events);
        currency.append_value(row.currency.as_str());
        source.append_value(&row.source);
        ingested_at.append_value(row.ingested_at.as_datetime().timestamp_micros());
        batch_id.append_value(&row.batch_id);
        raw_hash.append_value(row.raw_hash.as_str());
    }

    let columns: Vec<ArrayRef> = vec![
        Arc::new(instrument.finish()),
        Arc::new(trading_date.finish()),
        Arc::new(market_open.finish()),
        Arc::new(market_close.finish()),
        Arc::new(open.finish()),
        Arc::new(high.finish()),
        Arc::new(low.finish()),
        Arc::new(close.finish()),
        Arc::new(volume.finish()),
        Arc::new(trading_value.finish()),
        Arc::new(adjustment_kind.finish()),
        Arc::new(adjustment_factor.finish()),
        Arc::new(adjustment_events.finish()),
        Arc::new(currency.finish()),
        Arc::new(source.finish()),
        Arc::new(ingested_at.finish()),
        Arc::new(batch_id.finish()),
        Arc::new(raw_hash.finish()),
    ];
    RecordBatch::try_new(Arc::new(adjusted_bars_schema()), columns)
        .map_err(|e| StoreError::invalid_row(format!("adjusted bars record batch: {e}")))
}

fn write_curated_batch_atomic(
    dest: &Path,
    schema: Schema,
    batch: RecordBatch,
) -> Result<ContentHash, StoreError> {
    let parent = dest.parent().ok_or_else(|| StoreError::InvalidInput {
        field: "path",
        reason: "destination path has no parent".to_owned(),
    })?;
    fs::create_dir_all(parent).map_err(|e| io_err(format!("create {}", parent.display()), e))?;
    if dest.exists() {
        return Err(StoreError::PartitionExists {
            path: dest.to_path_buf(),
        });
    }
    let tmp = parent.join(format!(".tmp-{}", Uuid::new_v4()));
    let result = (|| -> Result<ContentHash, StoreError> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| io_err(format!("create {}", tmp.display()), e))?;
        let writer_file = file
            .try_clone()
            .map_err(|e| io_err(format!("clone {}", tmp.display()), e))?;
        let mut writer =
            ArrowWriter::try_new(writer_file, Arc::new(schema), None).map_err(|e| {
                StoreError::Parquet {
                    path: tmp.clone(),
                    detail: e.to_string(),
                }
            })?;
        writer.write(&batch).map_err(|e| StoreError::Parquet {
            path: tmp.clone(),
            detail: e.to_string(),
        })?;
        writer.close().map_err(|e| StoreError::Parquet {
            path: tmp.clone(),
            detail: e.to_string(),
        })?;
        file.sync_all()
            .map_err(|e| io_err(format!("sync {}", tmp.display()), e))?;
        let bytes = fs::read(&tmp).map_err(|e| io_err(format!("read {}", tmp.display()), e))?;
        let content_hash = ContentHash::from_bytes(&bytes);
        // Atomic link(2) fails with AlreadyExists without TOCTOU overwrite of an immutable version.
        if let Err(e) = fs::hard_link(&tmp, dest) {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(StoreError::PartitionExists {
                    path: dest.to_path_buf(),
                });
            }
            return Err(io_err(
                format!("link {} -> {}", tmp.display(), dest.display()),
                e,
            ));
        }
        fs::remove_file(&tmp).map_err(|e| io_err(format!("unlink {}", tmp.display()), e))?;
        let parent_dir =
            File::open(parent).map_err(|e| io_err(format!("open dir {}", parent.display()), e))?;
        parent_dir
            .sync_all()
            .map_err(|e| io_err(format!("sync dir {}", parent.display()), e))?;
        Ok(content_hash)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_bars(instrument: &InstrumentId) -> Vec<CuratedBarRow> {
        vec![
            CuratedBarRow {
                instrument_id: instrument.clone(),
                trading_date: TradingDate::from_ymd(2026, 12, 22).expect("date"),
                market_open_ts: UtcTimestamp::parse_rfc3339("2026-12-22T00:00:00Z").expect("ts"),
                market_close_ts: UtcTimestamp::parse_rfc3339("2026-12-22T06:30:00Z").expect("ts"),
                open: Price::parse("12345.6789").expect("price"),
                high: Price::parse("12350.0001").expect("price"),
                low: Price::parse("12340.9999").expect("price"),
                close: Price::parse("12345.6789").expect("price"),
                volume: 123_456_789,
                trading_value: Some(987_654_321),
                currency: Currency::Krw,
                source: "kis".to_owned(),
                ingested_at: UtcTimestamp::parse_rfc3339("2026-12-22T07:00:00Z").expect("ts"),
                batch_id: "batch-1".to_owned(),
                raw_hash: ContentHash::from_bytes(b"raw-bars-1"),
            },
            CuratedBarRow {
                instrument_id: instrument.clone(),
                trading_date: TradingDate::from_ymd(2026, 12, 23).expect("date"),
                market_open_ts: UtcTimestamp::parse_rfc3339("2026-12-23T00:00:00Z").expect("ts"),
                market_close_ts: UtcTimestamp::parse_rfc3339("2026-12-23T06:30:00Z").expect("ts"),
                open: Price::parse("12345.6789").expect("price"),
                high: Price::parse("12350.0001").expect("price"),
                low: Price::parse("12340.9999").expect("price"),
                close: Price::parse("12345.6789").expect("price"),
                volume: 42,
                trading_value: None,
                currency: Currency::Krw,
                source: "kis".to_owned(),
                ingested_at: UtcTimestamp::parse_rfc3339("2026-12-23T07:00:00Z").expect("ts"),
                batch_id: "batch-2".to_owned(),
                raw_hash: ContentHash::from_bytes(b"raw-bars-2"),
            },
        ]
    }

    fn sample_adjusted(instrument: &InstrumentId) -> Vec<AdjustedBarRow> {
        sample_bars(instrument)
            .into_iter()
            .map(|bar| AdjustedBarRow {
                instrument_id: bar.instrument_id,
                trading_date: bar.trading_date,
                market_open_ts: bar.market_open_ts,
                market_close_ts: bar.market_close_ts,
                open: bar.open,
                high: bar.high,
                low: bar.low,
                close: bar.close,
                volume: bar.volume,
                trading_value: bar.trading_value,
                adjustment_kind: AdjustmentKind::Split,
                adjustment_factor: FixedPoint::parse("1.23456789").expect("factor"),
                adjustment_events: "split:2:1:ex=2026-12-23".to_owned(),
                currency: bar.currency,
                source: bar.source,
                ingested_at: bar.ingested_at,
                batch_id: bar.batch_id,
                raw_hash: bar.raw_hash,
            })
            .collect()
    }

    fn assert_no_float_columns(schema: &Schema) {
        for field in schema.fields() {
            assert!(
                !matches!(
                    field.data_type(),
                    DataType::Float16 | DataType::Float32 | DataType::Float64
                ),
                "float column {} is forbidden",
                field.name()
            );
        }
    }

    #[test]
    fn schemas_match_exact_contract_field_order_and_types() {
        let bars = bars_schema();
        let names: Vec<_> = bars.fields().iter().map(|f| f.name().as_str()).collect();
        assert_eq!(
            names,
            vec![
                "instrument_id",
                "trading_date",
                "market_open_ts",
                "market_close_ts",
                "open",
                "high",
                "low",
                "close",
                "volume",
                "trading_value",
                "currency",
                "source",
                "ingested_at",
                "batch_id",
                "raw_hash",
            ]
        );
        assert_eq!(bars.field(4).data_type(), &DataType::Decimal128(18, 4));
        assert!(bars.field(9).is_nullable());
        assert_no_float_columns(&bars);

        let adjusted = adjusted_bars_schema();
        let adj_names: Vec<_> = adjusted
            .fields()
            .iter()
            .map(|f| f.name().as_str())
            .collect();
        assert_eq!(
            adj_names,
            vec![
                "instrument_id",
                "trading_date",
                "market_open_ts",
                "market_close_ts",
                "open",
                "high",
                "low",
                "close",
                "volume",
                "trading_value",
                "adjustment_kind",
                "adjustment_factor",
                "adjustment_events",
                "currency",
                "source",
                "ingested_at",
                "batch_id",
                "raw_hash",
            ]
        );
        assert_eq!(adjusted.field(11).data_type(), &DataType::Decimal128(18, 8));
        assert_no_float_columns(&adjusted);
    }

    #[test]
    fn bars_round_trip_preserves_decimal_scale_4_bits() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let instrument = InstrumentId::parse("069500.KRX").expect("instrument");
        let rows = sample_bars(&instrument);
        let hash = writer
            .write_bars_partition("kr", &instrument, 2026, 1, &rows)
            .expect("write");
        assert!(hash.as_str().starts_with("sha256:"));

        let reader = writer.as_read_only();
        let direct = adjusted_bars_partition_path(reader.root(), "kr", &instrument, 2026, 1);
        assert!(!direct.exists());
        let bars_path = bars_partition_path(reader.root(), "kr", &instrument, 2026, 1);
        assert_eq!(reader.read_bars_file(&bars_path).expect("direct"), rows);
        let decoded = reader
            .read_curated_symbol_bars("kr", &instrument, 2026, 1)
            .expect("read");
        assert_eq!(decoded, rows);
        assert_eq!(decoded[0].open.scale4_bits(), 123_456_789);
        assert_eq!(decoded[0].close.to_string(), "12345.6789");
        assert_eq!(decoded[0].trading_value, Some(987_654_321));
        assert_eq!(decoded[1].trading_value, None);
    }

    #[test]
    fn adjusted_bars_round_trip_preserves_factor_scale_8() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let instrument = InstrumentId::parse("069500.KRX").expect("instrument");
        let rows = sample_adjusted(&instrument);
        writer
            .write_adjusted_bars_partition("kr", &instrument, 2026, 1, &rows)
            .expect("write");

        let reader = writer.as_read_only();
        let path = adjusted_bars_partition_path(reader.root(), "kr", &instrument, 2026, 1);
        let direct = reader.read_adjusted_bars_file(&path).expect("direct");
        assert_eq!(direct, rows);
        assert_eq!(direct[0].adjustment_factor.bits(), 123_456_789);
        assert_eq!(direct[0].adjustment_factor.to_string(), "1.23456789");
        assert_eq!(direct[0].adjustment_kind, AdjustmentKind::Split);
        assert_eq!(direct[0].adjustment_events, "split:2:1:ex=2026-12-23");
    }

    #[test]
    fn existing_version_is_immutable_and_never_overwritten() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let instrument = InstrumentId::parse("069500.KRX").expect("instrument");
        let rows = sample_bars(&instrument);
        writer
            .write_bars_partition("kr", &instrument, 2026, 1, &rows)
            .expect("first write");
        let path = bars_partition_path(dir.path(), "kr", &instrument, 2026, 1);
        let original = fs::read(&path).expect("bytes");

        let mut changed = rows.clone();
        changed[0].open = Price::parse("100.0001").expect("price");
        let error = writer
            .write_bars_partition("kr", &instrument, 2026, 1, &changed)
            .expect_err("must refuse overwrite");
        assert!(matches!(error, StoreError::PartitionExists { .. }));
        assert_eq!(fs::read(&path).expect("bytes"), original);
        let decoded = writer
            .as_read_only()
            .read_curated_symbol_bars("kr", &instrument, 2026, 1)
            .expect("read");
        assert_eq!(decoded, rows);

        let version_dir = path.parent().expect("version dir");
        for entry in fs::read_dir(version_dir).expect("read dir") {
            let name = entry.expect("entry").file_name();
            assert!(
                !name.to_string_lossy().starts_with(".tmp-"),
                "temporary file left behind: {name:?}"
            );
        }
    }

    #[test]
    fn stock_v2_reads_all_year_partitions_and_etf11_reads_universe() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let stock = InstrumentId::parse("005930.KRX").expect("stock");
        let rows_2025 = vec![CuratedBarRow {
            trading_date: TradingDate::from_ymd(2025, 12, 30).expect("date"),
            ..sample_bars(&stock)[0].clone()
        }];
        let rows_2026 = sample_bars(&stock);
        writer
            .write_bars_partition("kr", &stock, 2025, 1, &rows_2025)
            .expect("write 2025");
        writer
            .write_bars_partition("kr", &stock, 2026, 1, &rows_2026)
            .expect("write 2026");
        let daily = writer
            .as_read_only()
            .read_stock_v2_bars(&stock, 1)
            .expect("stock bars");
        assert_eq!(daily.len(), 3);
        assert_eq!(daily[0].trading_date, rows_2025[0].trading_date);
        assert_eq!(daily[2].close, rows_2026[1].close);
        assert_eq!(daily[2].volume, 42);

        for symbol in KR_ETF_CORE_INSTRUMENTS {
            let instrument = InstrumentId::parse(symbol).expect("etf");
            let rows = vec![CuratedBarRow {
                trading_date: TradingDate::from_ymd(2026, 12, 23).expect("date"),
                ..sample_bars(&instrument)[0].clone()
            }];
            writer
                .write_bars_partition("kr", &instrument, 2026, 1, &rows)
                .expect("write etf");
        }
        let etf = writer
            .as_read_only()
            .read_etf11_bars(2026, 1)
            .expect("etf bars");
        assert_eq!(etf.len(), KR_ETF_CORE_INSTRUMENTS.len());
    }

    #[test]
    fn writable_root_commits_raw_and_read_only_verifies_manifest() {
        let dir = TempDir::new().expect("tempdir");
        let writer = WritableDataRoot::open(dir.path()).expect("open");
        let date = TradingDate::from_ymd(2026, 12, 23).expect("date");
        let entry = writer
            .commit_raw_batch(
                RawBatchWrite::new("kis", "kr", date)
                    .with_file("raw.json", b"{\"rows\":1}".to_vec()),
            )
            .expect("commit");
        assert_eq!(entry.files.len(), 1);
        let report = writer
            .as_read_only()
            .verify_raw_manifest("kis", "kr")
            .expect("verify");
        assert_eq!(report.entries_verified, 1);
        assert_eq!(report.files_verified, 1);
    }
}
