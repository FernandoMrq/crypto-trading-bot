//! Domain types shared by every crate. This crate performs no IO.

pub mod amount;
pub mod book;
pub mod context;
pub mod cursor;
pub mod event;
pub mod features;
pub mod feed;
pub mod intent;
pub mod pricing;
pub mod risk;
pub mod rows;
pub mod strategy;

pub use amount::{Amount, AmountError};
pub use book::{PendingOrder, Position, PositionBook};
pub use context::{Context, ContextConfig, CreatorPair, LiquiditySummary, PairOutcome, PairState};
pub use cursor::Cursor;
pub use event::Event;
pub use feed::{EventFeed, FeedError};
pub use intent::{KLINE_PAIR_PREFIX, OrderIntent, Side};
pub use pricing::{after_tax, amount_out};
pub use risk::{
    Check, RejectReason, RiskConfig, RiskDecision, RiskEngine, RiskState, SellEvidence,
    measured_tax_bps, sell_evidence,
};
pub use rows::{
    Gap, Kline, KlineSource, Pair, PairEvent, PairEventKind, Sellable, Table, TokenSnapshot,
};
pub use strategy::{EntryGate, EntrySignal, Strategy};
