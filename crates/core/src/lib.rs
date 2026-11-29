//! Domain types shared by every crate. This crate performs no IO.

pub mod amount;
pub mod book;
pub mod context;
pub mod cursor;
pub mod event;
pub mod feed;
pub mod intent;
pub mod risk;
pub mod rows;
pub mod strategy;

pub use amount::{Amount, AmountError};
pub use book::{PendingOrder, Position, PositionBook};
pub use context::{Context, ContextConfig, LiquiditySummary, PairState};
pub use cursor::Cursor;
pub use event::Event;
pub use feed::{EventFeed, FeedError};
pub use intent::{OrderIntent, Side};
pub use risk::{Check, RejectReason, RiskConfig, RiskDecision, RiskEngine, RiskState};
pub use rows::{
    Gap, Kline, KlineSource, Pair, PairEvent, PairEventKind, Sellable, Table, TokenSnapshot,
};
pub use strategy::Strategy;
