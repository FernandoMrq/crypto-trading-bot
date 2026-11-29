//! HTTP ingestion adapters. Everything they fetch lands in the store as a raw
//! segment first; tables are derived from segments by a `store::Normalizer`.

pub mod binance;
pub mod http;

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
