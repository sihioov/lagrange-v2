//! Immutable Raw batch store and append-only JSONL manifest for `/var/lib/lagrange/data`.
//!
//! Layout:
//!
//! ```text
//! raw/provider=<p>/market=<m>/date=YYYY-MM-DD/batch=<uuid>/<file_name>
//! raw/provider=<p>/market=<m>/date=YYYY-MM-DD/batch=<uuid>/batch.json
//! raw/manifests/provider=<p>/market=<m>/manifest.jsonl
//! ```
//!
//! Raw bytes are never overwritten: every batch receives a fresh UUID
//! directory, and every file (including `batch.json`) is opened with
//! `create_new(true)`. Manifest writes are serialized with an exclusive lock
//! on the sibling `manifest.jsonl.lock` file before appending one JSONL line.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use fs2::FileExt;
use lagrange_core::domain::{ContentHash, TradingDate, UtcTimestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

/// A raw file to commit into an immutable batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFileWrite {
    pub file_name: String,
    pub bytes: Vec<u8>,
}

impl RawFileWrite {
    pub fn new(file_name: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            file_name: file_name.into(),
            bytes: bytes.into(),
        }
    }
}

/// The complete immutable batch request passed to [`commit_raw_batch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawBatchWrite {
    pub provider: String,
    pub market: String,
    pub date: TradingDate,
    pub files: Vec<RawFileWrite>,
}

impl RawBatchWrite {
    pub fn new(provider: impl Into<String>, market: impl Into<String>, date: TradingDate) -> Self {
        Self {
            provider: provider.into(),
            market: market.into(),
            date,
            files: Vec::new(),
        }
    }

    pub fn with_file(mut self, file_name: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        self.files.push(RawFileWrite::new(file_name, bytes));
        self
    }
}

/// One file record stored in `manifest.jsonl` and `batch.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub file_name: String,
    pub content_hash: ContentHash,
    pub size_bytes: u64,
}

/// One append-only manifest row (also serialized as `batch.json`).
///
/// The struct ignores unknown fields on deserialization so historical
/// `Lagrange` v0.1.0 manifest rows (which carried extra request metadata)
/// remain readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub batch_id: Uuid,
    pub provider: String,
    pub market: String,
    pub date: TradingDate,
    pub retrieved_at: UtcTimestamp,
    pub files: Vec<FileEntry>,
}

impl ManifestEntry {
    pub fn batch_json_file_name(&self) -> &'static str {
        "batch.json"
    }
}

/// Result of verifying every recorded file hash in one manifest scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestAuditReport {
    pub provider: String,
    pub market: String,
    pub manifest_path: PathBuf,
    pub manifest_sha256: ContentHash,
    pub entries_verified: usize,
    pub files_verified: usize,
    pub total_bytes: u64,
}

/// Fail-closed Raw storage error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeMismatchError {
    pub path: PathBuf,
    pub line: usize,
    pub expected_provider: String,
    pub expected_market: String,
    pub actual_provider: String,
    pub actual_market: String,
}

#[derive(Debug, Error)]
pub enum RawStoreError {
    #[error("i/o error during {context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    #[error("raw path already exists and is immutable: {path}")]
    FileExists { path: PathBuf },
    #[error("unsafe {component} name {value:?}: {reason}")]
    UnsafeName {
        component: &'static str,
        value: String,
        reason: String,
    },
    #[error("invalid raw batch: {reason}")]
    InvalidBatch { reason: String },
    #[error("raw manifest not found: {path}")]
    ManifestNotFound { path: PathBuf },
    #[error("corrupt manifest {path} at line {line}: {source}")]
    CorruptManifest {
        path: PathBuf,
        line: usize,
        #[source]
        source: serde_json::Error,
    },
    #[error(
        "manifest scope mismatch in {} at line {}: expected provider={} market={}, found provider={} market={}",
        .0.path.display(),
        .0.line,
        .0.expected_provider,
        .0.expected_market,
        .0.actual_provider,
        .0.actual_market
    )]
    ScopeMismatch(Box<ScopeMismatchError>),
    #[error("raw file is missing: {path}")]
    MissingFile { path: PathBuf },
    #[error("raw file hash mismatch for {path}: recorded {recorded}, actual {actual}")]
    ContentHashMismatch {
        path: PathBuf,
        recorded: String,
        actual: String,
    },
    #[error("raw file size mismatch for {path}: recorded {recorded}, actual {actual}")]
    SizeMismatch {
        path: PathBuf,
        recorded: u64,
        actual: u64,
    },
    #[error("serialization error during {context}: {source}")]
    Serialization {
        context: String,
        #[source]
        source: serde_json::Error,
    },
}

/// `raw/` root below a data root.
pub fn raw_root(root: &Path) -> PathBuf {
    root.join("raw")
}

/// `raw/provider=<p>/market=<m>`
pub fn scope_dir(root: &Path, provider: &str, market: &str) -> PathBuf {
    raw_root(root)
        .join(format!("provider={provider}"))
        .join(format!("market={market}"))
}

/// `raw/provider=<p>/market=<m>/date=YYYY-MM-DD/batch=<uuid>`
pub fn batch_dir(
    root: &Path,
    provider: &str,
    market: &str,
    date: TradingDate,
    batch_id: Uuid,
) -> PathBuf {
    scope_dir(root, provider, market)
        .join(format!("date={date}"))
        .join(format!("batch={batch_id}"))
}

/// `raw/manifests/provider=<p>/market=<m>/manifest.jsonl`
pub fn manifest_path(root: &Path, provider: &str, market: &str) -> PathBuf {
    raw_root(root)
        .join("manifests")
        .join(format!("provider={provider}"))
        .join(format!("market={market}"))
        .join("manifest.jsonl")
}

pub(crate) fn validate_scope_component(component: &str, value: &str) -> Result<(), RawStoreError> {
    let base_ok = !value.is_empty()
        && value.len() <= 96
        && value != "."
        && !value.contains("..")
        && !value.ends_with('.')
        && !value.ends_with(' ')
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains('\0')
        && !value.bytes().any(|b| b.is_ascii_control());
    if base_ok {
        Ok(())
    } else {
        Err(RawStoreError::UnsafeName {
            component: if component == "provider" {
                "provider"
            } else {
                "market"
            },
            value: value.to_owned(),
            reason: "must be a bounded plain path component without traversal or separators"
                .to_owned(),
        })
    }
}

fn validate_file_name(name: &str) -> Result<(), RawStoreError> {
    let base_ok = !name.is_empty()
        && name.len() <= 255
        && name != "."
        && !name.contains("..")
        && name != "batch.json"
        && !name.ends_with('.')
        && !name.ends_with(' ')
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.bytes().any(|b| b.is_ascii_control());
    if base_ok {
        Ok(())
    } else {
        Err(RawStoreError::UnsafeName {
            component: "file_name",
            value: name.to_owned(),
            reason:
                "must be a plain file name without traversal, separators, or reserved batch.json"
                    .to_owned(),
        })
    }
}

pub(crate) fn validate_scope_and_files(
    provider: &str,
    market: &str,
    files: &[RawFileWrite],
) -> Result<(), RawStoreError> {
    validate_scope_component("provider", provider)?;
    validate_scope_component("market", market)?;
    if files.is_empty() {
        return Err(RawStoreError::InvalidBatch {
            reason: "a raw batch must contain at least one file".to_owned(),
        });
    }
    let mut seen = std::collections::BTreeSet::new();
    for file in files {
        validate_file_name(&file.file_name)?;
        if !seen.insert(file.file_name.as_str()) {
            return Err(RawStoreError::InvalidBatch {
                reason: format!("duplicate file name in batch: {}", file.file_name),
            });
        }
    }
    Ok(())
}

fn io_err(context: impl Into<String>, source: std::io::Error) -> RawStoreError {
    RawStoreError::Io {
        context: context.into(),
        source,
    }
}

fn sync_dir(path: &Path) -> Result<(), RawStoreError> {
    let dir = File::open(path).map_err(|e| io_err(format!("open dir {}", path.display()), e))?;
    dir.sync_all()
        .map_err(|e| io_err(format!("sync dir {}", path.display()), e))
}

fn hash_file(path: &Path) -> Result<(ContentHash, u64), RawStoreError> {
    let mut file = File::open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            RawStoreError::MissingFile {
                path: path.to_path_buf(),
            }
        } else {
            io_err(format!("open {}", path.display()), e)
        }
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| io_err(format!("read {}", path.display()), e))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        total = total
            .checked_add(read as u64)
            .ok_or_else(|| RawStoreError::InvalidBatch {
                reason: "file size overflow while hashing raw evidence".to_owned(),
            })?;
    }
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let hash =
        ContentHash::parse(&format!("sha256:{hex}")).map_err(|e| RawStoreError::InvalidBatch {
            reason: format!("failed to encode content hash: {e}"),
        })?;
    Ok((hash, total))
}

/// Commits a new immutable Raw batch and appends one manifest row.
pub fn commit_raw_batch(root: &Path, write: RawBatchWrite) -> Result<ManifestEntry, RawStoreError> {
    let batch_id = Uuid::new_v4();
    commit_raw_batch_with_id(root, write, batch_id)
}

fn commit_raw_batch_with_id(
    root: &Path,
    write: RawBatchWrite,
    batch_id: Uuid,
) -> Result<ManifestEntry, RawStoreError> {
    validate_scope_and_files(&write.provider, &write.market, &write.files)?;
    let dir = batch_dir(root, &write.provider, &write.market, write.date, batch_id);
    if dir.exists() {
        return Err(RawStoreError::FileExists { path: dir });
    }
    let date_dir = dir
        .parent()
        .ok_or_else(|| RawStoreError::InvalidBatch {
            reason: "batch directory has no parent".to_owned(),
        })?
        .to_path_buf();
    fs::create_dir_all(&date_dir)
        .map_err(|e| io_err(format!("create {}", date_dir.display()), e))?;
    match fs::create_dir(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(RawStoreError::FileExists { path: dir });
        }
        Err(e) => return Err(io_err(format!("create {}", dir.display()), e)),
    }

    let retrieved_at = UtcTimestamp::now();
    let mut file_entries = Vec::with_capacity(write.files.len());
    let prepared = (|| -> Result<ManifestEntry, RawStoreError> {
        for file in &write.files {
            let path = dir.join(&file.file_name);
            let mut out = match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(RawStoreError::FileExists { path });
                }
                Err(e) => return Err(io_err(format!("create {}", path.display()), e)),
            };
            out.write_all(&file.bytes)
                .map_err(|e| io_err(format!("write {}", path.display()), e))?;
            out.sync_all()
                .map_err(|e| io_err(format!("sync {}", path.display()), e))?;
            file_entries.push(FileEntry {
                file_name: file.file_name.clone(),
                content_hash: ContentHash::from_bytes(&file.bytes),
                size_bytes: file.bytes.len() as u64,
            });
        }

        let entry = ManifestEntry {
            batch_id,
            provider: write.provider.clone(),
            market: write.market.clone(),
            date: write.date,
            retrieved_at,
            files: file_entries,
        };
        let metadata =
            serde_json::to_vec_pretty(&entry).map_err(|source| RawStoreError::Serialization {
                context: "batch.json serialize".to_owned(),
                source,
            })?;
        let metadata_path = dir.join(entry.batch_json_file_name());
        let mut meta = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&metadata_path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(RawStoreError::FileExists {
                    path: metadata_path,
                });
            }
            Err(e) => return Err(io_err(format!("create {}", metadata_path.display()), e)),
        };
        meta.write_all(&metadata)
            .map_err(|e| io_err(format!("write {}", metadata_path.display()), e))?;
        meta.sync_all()
            .map_err(|e| io_err(format!("sync {}", metadata_path.display()), e))?;
        sync_dir(&dir)?;
        sync_dir(&date_dir)?;
        Ok(entry)
    })()
    .inspect_err(|_| {
        let _ = fs::remove_dir_all(&dir);
    })?;

    append_manifest_locked(root, &write.provider, &write.market, &prepared)?;
    Ok(prepared)
}

fn append_manifest_locked(
    root: &Path,
    provider: &str,
    market: &str,
    entry: &ManifestEntry,
) -> Result<(), RawStoreError> {
    let path = manifest_path(root, provider, market);
    let parent = path.parent().ok_or_else(|| RawStoreError::InvalidBatch {
        reason: "manifest path has no parent".to_owned(),
    })?;
    fs::create_dir_all(parent).map_err(|e| io_err(format!("create {}", parent.display()), e))?;
    let lock_path = path.with_file_name("manifest.jsonl.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| io_err(format!("open {}", lock_path.display()), e))?;
    FileExt::lock_exclusive(&lock)
        .map_err(|e| io_err(format!("lock {}", lock_path.display()), e))?;

    let result = (|| -> Result<(), RawStoreError> {
        let mut line =
            serde_json::to_vec(entry).map_err(|source| RawStoreError::Serialization {
                context: "manifest entry serialize".to_owned(),
                source,
            })?;
        line.push(b'\n');
        let mut manifest = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| io_err(format!("open {}", path.display()), e))?;
        manifest
            .write_all(&line)
            .map_err(|e| io_err(format!("append {}", path.display()), e))?;
        manifest
            .sync_all()
            .map_err(|e| io_err(format!("sync {}", path.display()), e))?;
        sync_dir(parent)?;
        Ok(())
    })();

    let unlock =
        FileExt::unlock(&lock).map_err(|e| io_err(format!("unlock {}", lock_path.display()), e));
    result?;
    unlock
}

/// Verifies every file named by `manifest.jsonl` against its recorded SHA-256.
pub fn verify_raw_manifest(
    root: &Path,
    provider: &str,
    market: &str,
) -> Result<ManifestAuditReport, RawStoreError> {
    validate_scope_component("provider", provider)?;
    validate_scope_component("market", market)?;
    let path = manifest_path(root, provider, market);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(RawStoreError::ManifestNotFound { path });
        }
        Err(e) => return Err(io_err(format!("read {}", path.display()), e)),
    };
    let manifest_sha256 = ContentHash::from_bytes(&bytes);
    let unterminated_tail = !bytes.is_empty() && !bytes.ends_with(b"\n");
    let segments: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
    let segment_count = segments.len();

    let mut entries_verified = 0usize;
    let mut files_verified = 0usize;
    let mut total_bytes = 0u64;

    for (index, line) in segments.into_iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        let line_number = index + 1;
        let is_unterminated_last = unterminated_tail && index + 1 == segment_count;
        let entry: ManifestEntry = match serde_json::from_slice(line) {
            Ok(entry) => entry,
            Err(source) if is_unterminated_last && source.is_eof() => continue,
            Err(source) => {
                return Err(RawStoreError::CorruptManifest {
                    path,
                    line: line_number,
                    source,
                });
            }
        };
        if entry.provider != provider || entry.market != market {
            return Err(RawStoreError::ScopeMismatch(Box::new(ScopeMismatchError {
                path,
                line: line_number,
                expected_provider: provider.to_owned(),
                expected_market: market.to_owned(),
                actual_provider: entry.provider,
                actual_market: entry.market,
            })));
        }
        validate_scope_component("provider", &entry.provider)?;
        validate_scope_component("market", &entry.market)?;
        let dir = batch_dir(root, provider, market, entry.date, entry.batch_id);
        let batch_meta_path = dir.join("batch.json");
        let batch_meta_bytes = match fs::read(&batch_meta_path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(RawStoreError::MissingFile {
                    path: batch_meta_path,
                });
            }
            Err(e) => return Err(io_err(format!("read {}", batch_meta_path.display()), e)),
        };
        let batch_meta: ManifestEntry =
            serde_json::from_slice(&batch_meta_bytes).map_err(|source| {
                RawStoreError::CorruptManifest {
                    path: batch_meta_path.clone(),
                    line: 1,
                    source,
                }
            })?;
        if batch_meta != entry {
            return Err(RawStoreError::InvalidBatch {
                reason: format!(
                    "batch.json disagrees with manifest at {}",
                    batch_meta_path.display()
                ),
            });
        }
        for file in &entry.files {
            validate_file_name(&file.file_name)?;
            let file_path = dir.join(&file.file_name);
            let (actual_hash, actual_size) = hash_file(&file_path)?;
            if actual_hash != file.content_hash {
                return Err(RawStoreError::ContentHashMismatch {
                    path: file_path,
                    recorded: file.content_hash.to_string(),
                    actual: actual_hash.to_string(),
                });
            }
            if actual_size != file.size_bytes {
                return Err(RawStoreError::SizeMismatch {
                    path: file_path,
                    recorded: file.size_bytes,
                    actual: actual_size,
                });
            }
            files_verified += 1;
            total_bytes = total_bytes.checked_add(actual_size).ok_or_else(|| {
                RawStoreError::InvalidBatch {
                    reason: "total raw bytes overflow".to_owned(),
                }
            })?;
        }
        entries_verified += 1;
    }

    Ok(ManifestAuditReport {
        provider: provider.to_owned(),
        market: market.to_owned(),
        manifest_path: path,
        manifest_sha256,
        entries_verified,
        files_verified,
        total_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_write() -> RawBatchWrite {
        RawBatchWrite::new(
            "kis",
            "kr",
            TradingDate::from_ymd(2026, 12, 23).expect("valid date"),
        )
        .with_file("bars.json", b"{\"ok\":true}".to_vec())
        .with_file("calendar.json", b"[]".to_vec())
    }

    #[test]
    fn commit_writes_batch_and_manifest_and_verifies() {
        let dir = TempDir::new().expect("tempdir");
        let entry = commit_raw_batch(dir.path(), sample_write()).expect("commit");
        assert_eq!(entry.provider, "kis");
        assert_eq!(entry.market, "kr");
        assert_eq!(entry.files.len(), 2);
        let batch_dir = batch_dir(dir.path(), "kis", "kr", entry.date, entry.batch_id);
        assert!(batch_dir.join("bars.json").exists());
        assert!(batch_dir.join("batch.json").exists());
        let manifest = manifest_path(dir.path(), "kis", "kr");
        let text = fs::read_to_string(&manifest).expect("manifest");
        assert_eq!(text.lines().count(), 1);

        let report = verify_raw_manifest(dir.path(), "kis", "kr").expect("verify");
        assert_eq!(report.entries_verified, 1);
        assert_eq!(report.files_verified, 2);
        assert_eq!(report.total_bytes, 11 + 2);
        assert!(report.manifest_sha256.as_str().starts_with("sha256:"));
    }

    #[test]
    fn tampering_with_raw_bytes_is_detected() {
        let dir = TempDir::new().expect("tempdir");
        let entry = commit_raw_batch(dir.path(), sample_write()).expect("commit");
        let target =
            batch_dir(dir.path(), "kis", "kr", entry.date, entry.batch_id).join("bars.json");
        fs::write(&target, b"{\"ok\":false}").expect("tamper");
        let error = verify_raw_manifest(dir.path(), "kis", "kr").expect_err("must fail");
        assert!(matches!(
            error,
            RawStoreError::ContentHashMismatch { .. } | RawStoreError::SizeMismatch { .. }
        ));
    }

    #[test]
    fn existing_batch_is_never_overwritten() {
        let dir = TempDir::new().expect("tempdir");
        let write = sample_write();
        let batch_id = Uuid::new_v4();
        let first =
            commit_raw_batch_with_id(dir.path(), write.clone(), batch_id).expect("first commit");
        let path = batch_dir(dir.path(), "kis", "kr", first.date, first.batch_id).join("bars.json");
        let original = fs::read(&path).expect("original bytes");

        let mut changed = write;
        changed.files[0].bytes = b"replacement".to_vec();
        let error = commit_raw_batch_with_id(dir.path(), changed, batch_id)
            .expect_err("must reject duplicate batch");
        assert!(matches!(error, RawStoreError::FileExists { .. }));
        assert_eq!(fs::read(&path).expect("bytes"), original);
        let manifest =
            fs::read_to_string(manifest_path(dir.path(), "kis", "kr")).expect("manifest");
        assert_eq!(manifest.lines().count(), 1);
    }

    #[test]
    fn consecutive_commits_get_distinct_batch_ids_and_append_lines() {
        let dir = TempDir::new().expect("tempdir");
        let first = commit_raw_batch(dir.path(), sample_write()).expect("first");
        let second = commit_raw_batch(dir.path(), sample_write()).expect("second");
        assert_ne!(first.batch_id, second.batch_id);
        let report = verify_raw_manifest(dir.path(), "kis", "kr").expect("verify");
        assert_eq!(report.entries_verified, 2);
        assert_eq!(report.files_verified, 4);
    }

    #[test]
    fn path_traversal_and_unsafe_names_are_rejected() {
        let dir = TempDir::new().expect("tempdir");
        let date = TradingDate::from_ymd(2026, 12, 23).expect("date");
        let bad = [
            "",
            ".",
            "..",
            "../escape",
            "a/b",
            "a\\b",
            "nul\0byte",
            "trailing.",
        ];
        for value in bad {
            let write =
                RawBatchWrite::new(value, "kr", date).with_file("bars.json", b"{}".to_vec());
            assert!(
                commit_raw_batch(dir.path(), write).is_err(),
                "provider {value:?} must be rejected"
            );
            let write =
                RawBatchWrite::new("kis", value, date).with_file("bars.json", b"{}".to_vec());
            assert!(
                commit_raw_batch(dir.path(), write).is_err(),
                "market {value:?} must be rejected"
            );
            let write = RawBatchWrite::new("kis", "kr", date).with_file(value, b"{}".to_vec());
            assert!(
                commit_raw_batch(dir.path(), write).is_err(),
                "file_name {value:?} must be rejected"
            );
        }
        let reserved =
            RawBatchWrite::new("kis", "kr", date).with_file("batch.json", b"{}".to_vec());
        assert!(commit_raw_batch(dir.path(), reserved).is_err());
        assert!(!raw_root(dir.path()).exists());
    }
}
