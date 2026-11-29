//! Domain types shared by every crate. This crate performs no IO.

pub mod amount;
pub mod cursor;

pub use amount::{Amount, AmountError};
pub use cursor::Cursor;
