//! Live trading custody. Everything that can hold a key, sign or broadcast lives in this crate,
//! which `cryptobot` links only under its `live` cargo feature.

pub mod keystore;

pub use keystore::{
    Address, Password, ScryptCost, Wallet, WalletError, create, create_with_cost,
    default_keystore_dir, keystore_path, stored_address, unlock,
};
