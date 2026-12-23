//! Replay of stored data through the same contracts a live run uses.

mod costs;
pub mod dataset;
mod fill;
pub mod holdout;
pub mod labels;
mod replay_feed;
pub mod report;
mod risk_approver;
pub mod splits;

use std::collections::BTreeMap;
use std::fmt;

use bot_core::{
    AmountError, Context, ContextConfig, Cursor, EventFeed, FeedError, OrderIntent, PositionBook,
    RiskDecision, Side, Strategy,
};

pub use costs::{GasOp, GasUnits, SimConfig, after_tax, amount_out};
pub use fill::{Fill, Outcome};
pub use replay_feed::{Progress, ReplayFeed, ReplayOptions, read_window};
pub use risk_approver::{RiskApprover, risk_config_from_toml};

use fill::{Market, settle};

/// One intent and the cursor of the event it was decided on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub cursor: Cursor,
    pub intent: OrderIntent,
}

/// Gate between a strategy and execution; the risk engine plugs in here.
pub trait Approver {
    /// `Err(reason)` drops the intent before it is sent.
    fn review(
        &mut self,
        ctx: &Context,
        book: &PositionBook,
        intent: &OrderIntent,
    ) -> Result<(), String>;

    /// Decisions recorded since the last call, for the run `Report`.
    fn take_decisions(&mut self) -> Vec<(Cursor, RiskDecision)> {
        Vec::new()
    }
}

/// Approves everything: for tests of the simulator itself, never for a real run.
pub struct ApproveAll;

impl Approver for ApproveAll {
    fn review(&mut self, _: &Context, _: &PositionBook, _: &OrderIntent) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub decisions: Vec<Decision>,
    /// Settlements and rejections, in delivery order.
    pub fills: Vec<Fill>,
    /// Every risk decision with the cursor it was made at; empty for `ApproveAll`.
    pub risk_decisions: Vec<(Cursor, RiskDecision)>,
    /// Positions and still-pending orders when the feed ended.
    pub book: PositionBook,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimError {
    Feed(FeedError),
    Amount(AmountError),
}

impl fmt::Display for SimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SimError::Feed(e) => write!(f, "{e}"),
            SimError::Amount(e) => write!(f, "settlement math: {e}"),
        }
    }
}

impl std::error::Error for SimError {}

impl From<FeedError> for SimError {
    fn from(e: FeedError) -> Self {
        SimError::Feed(e)
    }
}

impl From<AmountError> for SimError {
    fn from(e: AmountError) -> Self {
        SimError::Amount(e)
    }
}

/// Drives `strategy` over `feed`. For each event, in this order:
///
/// 1. Orders whose execution block the event shows as passed are priced, and orders
///    whose settlement point it passes are settled into the book. Settlement uses only
///    events delivered before this one.
/// 2. The event is applied to the simulator's market state and to the `Context`.
/// 3. `strategy.on_event` sees the context and the book, and its intents go through
///    `approver`; an accepted intent decided at head block N becomes a pending order
///    executing at N + `latency_blocks`.
///
/// Context-first is not lookahead: the event is knowable at its own cursor, and that
/// cursor is the decision time recorded in `Decision::cursor`. Nothing with a later
/// cursor has been applied, and a decision can only affect blocks after it.
pub fn run(
    feed: &mut dyn EventFeed,
    strategy: &mut dyn Strategy,
    approver: &mut dyn Approver,
    config: &SimConfig,
    context: ContextConfig,
) -> Result<Report, SimError> {
    run_observed(feed, strategy, approver, config, context, &mut |_| {})
}

/// [`run`] that also hands every fill (settlement or rejection) to `on_fill` the moment it
/// is produced, so a long run can persist it before the feed ends. The observer cannot
/// change the run.
pub fn run_observed(
    feed: &mut dyn EventFeed,
    strategy: &mut dyn Strategy,
    approver: &mut dyn Approver,
    config: &SimConfig,
    context: ContextConfig,
    on_fill: &mut dyn FnMut(&Fill),
) -> Result<Report, SimError> {
    let mut ctx = Context::new(context);
    let mut market = Market::new(context.pair_retention_ms);
    let mut book = PositionBook::default();
    let mut priced = BTreeMap::new();
    let mut decisions = Vec::new();
    let mut fills = Vec::new();
    while let Some(event) = feed.next() {
        let event = event?;
        let cursor = event.cursor();
        if cursor < ctx.cursor() {
            return Err(FeedError::OutOfOrder {
                previous: ctx.cursor(),
                next: cursor,
            }
            .into());
        }

        let due: Vec<_> = book
            .pending()
            .iter()
            .map(|o| {
                let window = match o.intent.side {
                    Side::Buy => 0,
                    Side::Sell => config.sell_evidence_window_blocks,
                };
                (
                    o.id,
                    o.execute_block,
                    o.execute_block + window,
                    o.intent.pair.clone(),
                )
            })
            .collect();
        for (id, execute, settle_after, pair) in due {
            if !priced.contains_key(&id) && market.passed(execute, &event, config) {
                priced.insert(id, market.block_reserves(&pair, execute));
            }
            if priced.contains_key(&id) && market.passed(settle_after, &event, config) {
                let prices = priced.remove(&id).flatten();
                if let Some(order) = book.take_pending(id) {
                    let fill = settle(order, prices, &market, &mut book, config, cursor)?;
                    on_fill(&fill);
                    fills.push(fill);
                    if !book.is_involved(&pair) {
                        market.clear_evidence(&pair);
                    }
                }
            }
        }

        market.ingest(&event, &book);
        ctx.apply(&event)?;
        for intent in strategy.on_event(&ctx, &book, &event) {
            decisions.push(Decision {
                cursor,
                intent: intent.clone(),
            });
            let admitted = approver
                .review(&ctx, &book, &intent)
                .and_then(|()| market.check(&intent).map_err(str::to_owned))
                .and_then(|()| match intent.side {
                    Side::Sell if book.position(&intent.pair).is_none() => {
                        Err("no position to sell".to_owned())
                    }
                    _ => Ok(()),
                })
                .and_then(|()| {
                    market
                        .block_at(ctx.now_ms(), config)
                        .ok_or_else(|| "no block observed yet".to_owned())
                });
            match admitted {
                Ok(block) => {
                    book.add_pending(intent, block, block + config.latency_blocks);
                }
                Err(reason) => {
                    let fill = Fill::rejected(cursor, intent, &reason);
                    on_fill(&fill);
                    fills.push(fill);
                }
            }
        }
    }
    Ok(Report {
        decisions,
        fills,
        risk_decisions: approver.take_decisions(),
        book,
    })
}
