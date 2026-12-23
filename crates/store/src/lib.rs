//! Local immutable event store: checksummed raw segments, Parquet tables derived
//! from them, and a point-in-time read path.

mod codec;
pub mod manifest;
pub mod raw;
pub mod scan;
pub mod tables;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use bot_core::{Cursor, Gap, Kline, Pair, PairEvent, Table, TokenSnapshot};
use sha2::{Digest, Sha256};

pub use manifest::ManifestEntry;
pub use raw::{SegmentId, SegmentMeta};
pub use scan::scan_range_at;
pub use tables::{PartCache, StoreRow, Tail, newest_available_at};

pub type Result<T> = std::result::Result<T, StoreError>;
pub type NormalizeError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("manifest json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("arrow error: {0}")]
    Arrow(#[from] arrow::error::ArrowError),
    #[error("parquet error: {0}")]
    Parquet(#[from] parquet::errors::ParquetError),
    #[error("checksum mismatch for {path}: manifest {expected}, bytes {actual}")]
    ChecksumMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    #[error("segment {0} is not in the manifest")]
    UnknownSegment(String),
    #[error("invalid source or kind name: {0:?}")]
    InvalidName(String),
    #[error("unexpected table content: {0}")]
    Schema(String),
    #[error("normalizer failed: {0}")]
    Normalize(NormalizeError),
    #[error("neither CRYPTOBOT_DATA_DIR nor HOME is set")]
    NoDataRoot,
}

/// Rows derived from one raw segment.
#[derive(Debug, Default)]
pub struct NormalizedRows {
    pub klines: Vec<Kline>,
    pub pairs: Vec<Pair>,
    pub pair_events: Vec<PairEvent>,
    pub token_snapshots: Vec<TokenSnapshot>,
    pub gaps: Vec<Gap>,
}

/// Turns one raw segment into rows; the same bytes must always give the same rows.
pub trait Normalizer {
    fn normalize(
        &self,
        entry: &ManifestEntry,
        bytes: &[u8],
    ) -> std::result::Result<NormalizedRows, NormalizeError>;
}

fn data_root(set: Option<OsString>, home: Option<OsString>) -> Result<PathBuf> {
    let used = |value: Option<OsString>| value.filter(|v| !v.is_empty()).map(PathBuf::from);
    used(set)
        .or_else(|| used(home).map(|home| home.join(".local/share/cryptobot")))
        .ok_or(StoreError::NoDataRoot)
}

pub struct Store {
    root: PathBuf,
    manifest: Mutex<raw::Manifest>,
    keys: Mutex<tables::KeyIndex>,
    ranges: PartCache,
}

impl Store {
    /// `$CRYPTOBOT_DATA_DIR`, else `~/.local/share/cryptobot`. An empty variable is unset.
    pub fn default_root() -> Result<PathBuf> {
        data_root(
            std::env::var_os("CRYPTOBOT_DATA_DIR"),
            std::env::var_os("HOME"),
        )
    }

    /// `~/.local/share/cryptobot`: the data folder of the installed services.
    pub fn home_root() -> Option<PathBuf> {
        data_root(None, std::env::var_os("HOME")).ok()
    }

    pub fn open(root: &Path) -> Result<Store> {
        std::fs::create_dir_all(root)?;
        Ok(Store {
            root: root.to_path_buf(),
            manifest: Mutex::new(raw::Manifest::new(manifest::load(root, true)?)),
            keys: Mutex::new(tables::KeyIndex::new(tables::DEFAULT_LOADED_DATES)),
            ranges: PartCache::default(),
        })
    }

    /// For readers (reports) that may run beside a live writer: creates nothing and never
    /// repairs the manifest. Do not append through it.
    pub fn open_read_only(root: &Path) -> Result<Store> {
        Ok(Store {
            root: root.to_path_buf(),
            manifest: Mutex::new(raw::Manifest::new(manifest::load(root, false)?)),
            keys: Mutex::new(tables::KeyIndex::new(tables::DEFAULT_LOADED_DATES)),
            ranges: PartCache::default(),
        })
    }

    /// Keeps the dedupe keys of at most `n` UTC dates per table in memory (default 3).
    pub fn with_loaded_dates(self, n: usize) -> Store {
        lock(&self.keys).keep = n.max(1);
        self
    }

    /// Date key sets currently held in memory, over all tables.
    pub fn loaded_date_sets(&self) -> usize {
        lock(&self.keys).sets.values().map(HashMap::len).sum()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Drops every table and re-derives it from the raw segments, in manifest order.
    /// Rows that exist only in tables (not in any segment) are lost.
    pub fn rebuild(&self, normalizer: &dyn Normalizer) -> Result<()> {
        {
            let mut keys = lock(&self.keys);
            let tables = self.root.join("tables");
            if tables.exists() {
                std::fs::remove_dir_all(&tables)?;
                manifest::sync_dir(&self.root)?;
            }
            keys.sets.clear();
            self.ranges.clear();
        }
        for entry in self.segments() {
            let bytes = self.read_raw(&entry.id())?;
            let rows = normalizer
                .normalize(&entry, &bytes)
                .map_err(StoreError::Normalize)?;
            self.append(&rows.klines)?;
            self.append(&rows.pairs)?;
            self.append(&rows.pair_events)?;
            self.append(&rows.token_snapshots)?;
            self.append(&rows.gaps)?;
        }
        Ok(())
    }

    /// SHA-256 over the sorted rows, not the file bytes, so it ignores part layout.
    pub fn table_hash(&self, table: Table) -> Result<String> {
        match table {
            Table::Klines => self.hash_rows::<Kline>(),
            Table::Pairs => self.hash_rows::<Pair>(),
            Table::PairEvents => self.hash_rows::<PairEvent>(),
            Table::TokenSnapshots => self.hash_rows::<TokenSnapshot>(),
            Table::Gaps => self.hash_rows::<Gap>(),
        }
    }

    fn hash_rows<R: StoreRow>(&self) -> Result<String> {
        let mut hasher = Sha256::new();
        for row in self.scan::<R>(Cursor::MAX)? {
            // Derived Debug prints every field, so it is a complete canonical form.
            hasher.update(format!("{row:?}\n"));
        }
        Ok(hex::encode(hasher.finalize()))
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn an_empty_data_variable_counts_as_unset() {
        let root = |set: &str, home: &str| {
            data_root(Some(set.into()), Some(home.into()))
                .map(|p| p.display().to_string())
                .ok()
        };

        assert_eq!(root("", "/h"), Some("/h/.local/share/cryptobot".into()));
        assert_eq!(root("/elsewhere", "/h"), Some("/elsewhere".into()));
        assert_eq!(root("", ""), None);
    }
}
