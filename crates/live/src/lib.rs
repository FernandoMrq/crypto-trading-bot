//! Live trading custody. Everything that can hold a key, sign or broadcast lives in this crate,
//! which `cryptobot` links only under its `live` cargo feature.
//!
//! - [`keystore`]: the encrypted bot wallet.
//! - [`tx`], [`pancake`]: EIP-155 signing and the PancakeSwap V2 allowlisted calls.
//! - [`preflight`]: `config/live.toml` and every pre-signing check.
//! - [`executor`]: the one broadcast path, behind the live configuration and the operator's
//!   `gate_signature` over it ([`approve`]).
//! - [`nonce`], [`reconcile`]: the crash-safe journal and its recovery.
//! - [`chain`]: the JSON-RPC port the above talk through.

pub mod chain;
pub mod executor;
pub mod keystore;
pub mod nonce;
pub mod pancake;
pub mod preflight;
pub mod reconcile;
pub mod tx;

pub use chain::Rpc;
pub use executor::{Anchors, Executor, Order, SubmitError, Submitted};
pub use keystore::{
    Address, Password, ScryptCost, Wallet, WalletError, create, create_with_cost,
    default_keystore_dir, keystore_path, stored_address, unlock,
};
pub use nonce::{Journal, JournalError, State, intent_key};
pub use preflight::{LiveConfig, Refusal, Step, Submission, approve};
pub use reconcile::{Outcome, Report, positions, reconcile};
