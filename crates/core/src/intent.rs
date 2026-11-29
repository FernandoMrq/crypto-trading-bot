//! What a strategy asks for. There is no transfer variant: a strategy can only trade.

use crate::{Amount, Cursor};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderIntent {
    pub side: Side,
    pub pair: String,
    pub token: String,
    pub reason: String,
    pub strategy: String,
    pub strategy_version: String,
    pub config_hash: String,
    /// Cursor of the event the decision was made on.
    pub input_cursor: Cursor,
    pub expiry_ms: i64,
    /// WBNB wei for buys, token units for sells.
    pub max_spend: Amount,
    pub min_receive: Amount,
    pub risk_budget: Amount,
}

/// Prefix of the synthetic pair name of intents on a kline market (`kline:<symbol>:<interval>`).
/// No AMM pair carries it; the simulator cannot fill such an intent, and a report may
/// value it at bar closes instead.
pub const KLINE_PAIR_PREFIX: &str = "kline:";
