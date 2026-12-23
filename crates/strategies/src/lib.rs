//! Rule-based baseline strategies: the bar a model has to beat.
//!
//! This crate depends on `bot-core` only (plus `sha2` for configuration hashes), so a
//! strategy can see nothing but the `Context` and `PositionBook` it is handed. Parsing
//! of `config/strategies.toml` lives in the composition root.

mod btc_trend;
pub mod exits;
mod kline_momentum;
mod new_pair;

use std::fmt::Debug;

use bot_core::{
    Amount, Context, Event, OrderIntent, PairState, PositionBook, Side, Strategy, after_tax,
    amount_out,
};
use sha2::{Digest, Sha256};

pub use btc_trend::{HORIZONS, MIN_CLOSES, Trend, btc_trend};
pub use exits::{ExitConfig, ExitInput, ExitReason};
pub use kline_momentum::{KlineMomentum, KlineMomentumConfig};
pub use new_pair::{Filters, NewPair, NewPairConfig};

pub const NO_TRADE: &str = "no_trade";
pub const BUY_EVERY_NEW_PAIR: &str = "buy_every_new_pair";
pub const FILTERED_NEW_PAIR: &str = "filtered_new_pair";
pub const KLINE_MOMENTUM: &str = "kline_momentum";
pub const MODEL_SIGNAL: &str = "model_signal";

const BPS: u128 = 10_000;

/// SHA-256 of the derived `Debug` text of `config` (hex): a complete canonical form, so
/// any field change changes the hash. Callers include the strategy name in `config`.
pub fn config_hash(config: &impl Debug) -> String {
    let digest = Sha256::digest(format!("{config:#?}").as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Never trades: the zero line every other result is compared with.
pub struct NoTrade {
    config_hash: String,
}

impl NoTrade {
    pub fn new() -> Self {
        Self {
            config_hash: config_hash(&NO_TRADE),
        }
    }

    pub fn config_hash(&self) -> &str {
        &self.config_hash
    }
}

impl Default for NoTrade {
    fn default() -> Self {
        Self::new()
    }
}

impl Strategy for NoTrade {
    fn name(&self) -> &str {
        NO_TRADE
    }

    fn version(&self) -> &str {
        "1"
    }

    fn on_event(&mut self, _: &Context, _: &PositionBook, _: &Event) -> Vec<OrderIntent> {
        Vec::new()
    }
}

/// How an AMM order is sized and protected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderConfig {
    /// Quote (WBNB) token address; only pairs against it are traded.
    pub quote_token: String,
    /// Wei spent per buy; keep within `config/risk.toml` `max_spend_per_trade_wei`.
    pub max_spend_wei: u128,
    /// `min_receive` sits this far below the output the current reserves promise.
    pub slippage_bps: u32,
    /// An intent expires this long after its decision.
    pub expiry_ms: i64,
    /// Tax assumed per side when no snapshot of `tax_method` measured it.
    pub unknown_tax_bps: u32,
    pub tax_method: String,
}

/// Name, version and configuration hash stamped on every intent.
pub(crate) struct Identity {
    pub name: &'static str,
    pub version: &'static str,
    pub config_hash: String,
}

impl Identity {
    pub(crate) fn intent(
        &self,
        side: Side,
        (pair, token): (&str, &str),
        reason: String,
        event: &Event,
        expiry_ms: i64,
        (max_spend, min_receive): (Amount, Amount),
    ) -> OrderIntent {
        let cursor = event.cursor();
        OrderIntent {
            side,
            pair: pair.to_owned(),
            token: token.to_owned(),
            reason,
            strategy: self.name.to_owned(),
            strategy_version: self.version.to_owned(),
            config_hash: self.config_hash.clone(),
            input_cursor: cursor,
            expiry_ms: cursor.available_at_ms.saturating_add(expiry_ms),
            max_spend,
            min_receive,
            risk_budget: max_spend,
        }
    }
}

/// A pair seen from the traded token's side.
pub(crate) struct Oriented {
    pub token: String,
    pub token_is_0: bool,
    pub token_reserve: Amount,
    pub quote_reserve: Amount,
}

/// `None` when the pair is not against `quote` or has no reserves yet.
pub(crate) fn oriented(state: &PairState, quote: &str) -> Option<Oriented> {
    let (r0, r1) = state.reserves()?;
    let pair = state.pair();
    if pair.token1.eq_ignore_ascii_case(quote) {
        Some(Oriented {
            token: pair.token0.clone(),
            token_is_0: true,
            token_reserve: r0,
            quote_reserve: r1,
        })
    } else if pair.token0.eq_ignore_ascii_case(quote) {
        Some(Oriented {
            token: pair.token1.clone(),
            token_is_0: false,
            token_reserve: r1,
            quote_reserve: r0,
        })
    } else {
        None
    }
}

/// What the reserves promise for `amount_in` of `side`, minus tax, minus the slippage cap.
pub(crate) fn min_receive(
    side: Side,
    amount_in: Amount,
    o: &Oriented,
    tax_bps: u32,
    slippage_bps: u32,
) -> Amount {
    let expected = match side {
        Side::Buy => amount_out(amount_in, o.quote_reserve, o.token_reserve)
            .and_then(|t| after_tax(t, tax_bps)),
        Side::Sell => after_tax(amount_in, tax_bps)
            .and_then(|t| amount_out(t, o.token_reserve, o.quote_reserve)),
    };
    // An unpriceable order gets no floor; the fill model still prices it.
    expected
        .and_then(|e| e.mul_div(BPS.saturating_sub(u128::from(slippage_bps)), BPS))
        .unwrap_or(Amount::ZERO)
}
