//! Domain types shared by every crate. This crate performs no IO.

pub mod amount;
pub mod cursor;
pub mod rows;

pub use amount::{Amount, AmountError};
pub use cursor::Cursor;
pub use rows::{
    Gap, Kline, KlineSource, Pair, PairEvent, PairEventKind, Sellable, Table, TokenSnapshot,
};
