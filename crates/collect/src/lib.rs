//! HTTP ingestion adapters. Everything they fetch lands in the store as a raw
//! segment first; tables are derived from segments by a `store::Normalizer`.

pub mod binance;
pub mod bsc_pairs;
pub mod http;
pub mod rpc_pool;
pub mod runner;
pub mod token_snapshot;

use store::{ManifestEntry, NormalizeError, NormalizedRows, Normalizer};

pub type Result<T> = std::result::Result<T, CollectError>;

#[derive(Debug, thiserror::Error)]
pub enum CollectError {
    #[error("http error: {0}")]
    Http(String),
    #[error("store error: {0}")]
    Store(#[from] store::StoreError),
    #[error("invalid config: {0}")]
    Config(String),
    #[error("cannot parse {0}")]
    Parse(String),
}

/// One normalizer for the whole store: dispatches on the segment's `source`.
pub struct CombinedNormalizer;

impl Normalizer for CombinedNormalizer {
    fn normalize(
        &self,
        entry: &ManifestEntry,
        bytes: &[u8],
    ) -> std::result::Result<NormalizedRows, NormalizeError> {
        match entry.source.as_str() {
            binance::SOURCE => binance::BinanceNormalizer.normalize(entry, bytes),
            bsc_pairs::SOURCE => bsc_pairs::BscNormalizer.normalize(entry, bytes),
            other => Err(format!("no normalizer for source {other}").into()),
        }
    }
}
