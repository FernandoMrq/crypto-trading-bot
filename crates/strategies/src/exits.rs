//! Exit rules shared by every strategy that holds a position.
//!
//! All four are evaluated on the pair's current reserves, not on a price feed: the value
//! of a position is what its token amount would fetch from the pool now (constant product,
//! 0.25% fee, no token tax), compared with the quote spent on it.

use bot_core::{Amount, amount_out};

const BPS: u128 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitConfig {
    /// Sell when value is at least `cost * (1 + take_profit_bps / 10000)`.
    pub take_profit_bps: u32,
    /// Sell when value is at most `cost * (1 - stop_loss_bps / 10000)`.
    pub stop_loss_bps: u32,
    /// Sell when the position has been held this long.
    pub max_hold_ms: i64,
    /// Sell when the pair's quote reserve fell this much below its level at entry.
    pub liquidity_drop_bps: u32,
    /// Wait this long after a sell intent before another one for the same pair.
    pub retry_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    LiquidityDrop,
    StopLoss,
    TakeProfit,
    TimeLimit,
}

impl ExitReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ExitReason::LiquidityDrop => "liquidity_drop",
            ExitReason::StopLoss => "stop_loss",
            ExitReason::TakeProfit => "take_profit",
            ExitReason::TimeLimit => "time_limit",
        }
    }
}

/// What the rules look at for one open position.
#[derive(Debug, Clone, Copy)]
pub struct ExitInput {
    /// Tokens held.
    pub amount: Amount,
    /// Quote spent on them.
    pub cost: Amount,
    pub token_reserve: Amount,
    pub quote_reserve: Amount,
    /// Quote reserve when the position was first seen.
    pub entry_quote_reserve: Amount,
    pub held_ms: i64,
}

impl ExitConfig {
    /// The first rule that fires, in the order of how much it protects: a draining pool,
    /// then the stop, then the target, then the clock. Every threshold is inclusive.
    pub fn check(&self, i: &ExitInput) -> Option<ExitReason> {
        let cut = |bps: u32| BPS.saturating_sub(u128::from(bps));
        if i.quote_reserve.0.saturating_mul(BPS)
            <= i.entry_quote_reserve
                .0
                .saturating_mul(cut(self.liquidity_drop_bps))
        {
            return Some(ExitReason::LiquidityDrop);
        }
        // An overflowing price is not a reason to sell.
        if let Ok(value) = amount_out(i.amount, i.token_reserve, i.quote_reserve) {
            let scaled = value.0.saturating_mul(BPS);
            if scaled <= i.cost.0.saturating_mul(cut(self.stop_loss_bps)) {
                return Some(ExitReason::StopLoss);
            }
            if scaled
                >= i.cost
                    .0
                    .saturating_mul(BPS + u128::from(self.take_profit_bps))
            {
                return Some(ExitReason::TakeProfit);
            }
        }
        (i.held_ms >= self.max_hold_ms).then_some(ExitReason::TimeLimit)
    }
}
