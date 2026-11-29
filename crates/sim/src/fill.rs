//! Settlement: what a real transaction would most plausibly have done, erring against the bot.
//!
//! Rules (each one pessimistic where the logs cannot tell):
//! - **Price:** constant product with the 0.25% fee and the bot's own size, from the
//!   reserves at the start of the execution block (after the last `Sync` before it) and
//!   at its end (after its last `Sync`); the worse output of the two is used. Recorded
//!   reserves never include the bot's earlier trades, so a round trip pays its price
//!   impact twice.
//! - **Tax:** from the latest snapshot of the token whose `method` is
//!   `SimConfig::tax_method`, else `unknown_tax_bps` per side. Pair logs cannot reveal a
//!   transfer tax: a pair measures its input by balance delta, so its Swap amounts always
//!   match the constant product, whatever the token takes in transfer. Estimating tax from
//!   other traders' swaps is therefore not possible without token `Transfer` logs.
//! - **Sellability:** a sell is `Unsellable` (worth zero, position written off) when the
//!   latest snapshot says `Sellable::No`, or when fewer than `min_sell_evidence` swaps
//!   selling the token for the quote happened from the buy's execution block to the
//!   sell's execution block + `sell_evidence_window_blocks`, excluding swaps whose
//!   `sender` or `to` is the snapshot's creator or owner. No evidence means no exit.
//!   Router-mediated swaps hide the real seller, so a honeypot that whitelists a wallet
//!   other than its creator can still pass this rule.
//! - **Rug:** a sell settles at zero when the quote reserve at the start or end of the
//!   execution block is below `liquidity_floor_quote`.
//! - **Failure:** output below `min_receive`, or execution after `expiry_ms`, reverts:
//!   gas is paid and nothing else changes. Approval gas is charged with the first buy of
//!   a token that fills (the allowance is needed only to sell what was bought).

use std::collections::{BTreeMap, VecDeque};

use bot_core::{
    Amount, AmountError, Cursor, Event, OrderIntent, PairEventKind, PendingOrder, PositionBook,
    Sellable, Side, TokenSnapshot,
};

use crate::costs::{GasOp, SimConfig, after_tax, amount_out};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Filled,
    /// Reverted on `min_receive`: gas paid, no position change.
    FailedSlippage,
    /// No evidence the token can be sold: gas paid, position written off.
    Unsellable,
    /// Liquidity removed: gas paid, position written off.
    Rugged,
    /// Executed after `expiry_ms`: gas paid, no position change.
    Expired,
    /// Never sent (approver, unknown pair, nothing to sell): no gas.
    Rejected(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fill {
    /// Cursor of the event at which the result was delivered to the book.
    pub cursor: Cursor,
    pub intent: OrderIntent,
    pub decided_block: Option<u64>,
    pub executed_block: Option<u64>,
    pub amount_in: Amount,
    pub amount_out: Amount,
    pub gas_wei: Amount,
    pub tax_bps_used: u32,
    pub outcome: Outcome,
}

impl Fill {
    pub(crate) fn rejected(cursor: Cursor, intent: OrderIntent, reason: &str) -> Fill {
        Fill {
            cursor,
            intent,
            decided_block: None,
            executed_block: None,
            amount_in: Amount::ZERO,
            amount_out: Amount::ZERO,
            gas_wei: Amount::ZERO,
            tax_bps_used: 0,
            outcome: Outcome::Rejected(reason.into()),
        }
    }
}

type Reserves = (Amount, Amount);

#[derive(Debug)]
struct PairMarket {
    token0: String,
    token1: String,
    /// End-of-block reserves of the last two blocks with a `Sync`, oldest first.
    prev: Option<(u64, Reserves)>,
    last: Option<(u64, Reserves)>,
    /// Blocks of sellability evidence, recorded only while the book is involved.
    evidence: Vec<u64>,
}

/// The simulator's ground truth: everything delivered so far, never shown to strategies.
#[derive(Debug)]
pub(crate) struct Market {
    pairs: BTreeMap<String, PairMarket>,
    snapshots: BTreeMap<String, TokenSnapshot>,
    created: VecDeque<(i64, String)>,
    retention_ms: i64,
    /// Highest delivered block and its timestamp.
    head: Option<(u64, i64)>,
}

impl Market {
    pub(crate) fn new(retention_ms: i64) -> Self {
        Self {
            pairs: BTreeMap::new(),
            snapshots: BTreeMap::new(),
            created: VecDeque::new(),
            retention_ms,
            head: None,
        }
    }

    pub(crate) fn ingest(&mut self, event: &Event, book: &PositionBook) {
        match event {
            Event::PairCreated(p) => {
                self.see_block(p.block_number, p.event_time_ms);
                self.created.push_back((p.available_at_ms, p.pair.clone()));
                self.pairs
                    .entry(p.pair.clone())
                    .or_insert_with(|| PairMarket {
                        token0: p.token0.clone(),
                        token1: p.token1.clone(),
                        prev: None,
                        last: None,
                        evidence: Vec::new(),
                    });
            }
            Event::PairEvent(e) => {
                self.see_block(e.block_number, e.event_time_ms);
                let Some(m) = self.pairs.get_mut(&e.pair) else {
                    return;
                };
                match &e.kind {
                    PairEventKind::Sync { reserve0, reserve1 } => {
                        let r = (*reserve0, *reserve1);
                        match m.last {
                            Some((b, _)) if b == e.block_number => m.last = Some((b, r)),
                            _ => {
                                m.prev = m.last;
                                m.last = Some((e.block_number, r));
                            }
                        }
                    }
                    PairEventKind::Swap {
                        sender,
                        to,
                        amount0_in,
                        amount1_in,
                        amount0_out,
                        amount1_out,
                    } => {
                        let Some(token) = involved_token(book, &e.pair) else {
                            return;
                        };
                        let sells = if m.token0 == token {
                            amount0_in.0 > 0 && amount1_out.0 > 0
                        } else {
                            amount1_in.0 > 0 && amount0_out.0 > 0
                        };
                        let insider = self.snapshots.get(token).is_some_and(|s| {
                            [&s.creator, &s.owner]
                                .into_iter()
                                .flatten()
                                .any(|a| a == sender || a == to)
                        });
                        if sells && !insider {
                            m.evidence.push(e.block_number);
                        }
                    }
                    PairEventKind::Mint { .. } | PairEventKind::Burn { .. } => {}
                }
            }
            Event::Snapshot(s) => {
                self.snapshots.insert(s.token.clone(), s.clone());
            }
            Event::Kline(_) | Event::Gap(_) | Event::Tick { .. } => {}
        }
        self.expire(event.cursor().available_at_ms, book);
    }

    fn see_block(&mut self, block: u64, time_ms: i64) {
        if self.head.is_none_or(|(b, _)| block > b) {
            self.head = Some((block, time_ms));
        }
    }

    fn expire(&mut self, now_ms: i64, book: &PositionBook) {
        while let Some((created_ms, _)) = self.created.front() {
            if now_ms < created_ms.saturating_add(self.retention_ms) {
                break;
            }
            let Some((_, pair)) = self.created.pop_front() else {
                break;
            };
            if book.is_involved(&pair) {
                self.created.push_back((now_ms, pair));
            } else if let Some(m) = self.pairs.remove(&pair) {
                self.snapshots.remove(&m.token0);
                self.snapshots.remove(&m.token1);
            }
        }
    }

    pub(crate) fn clear_evidence(&mut self, pair: &str) {
        if let Some(m) = self.pairs.get_mut(pair) {
            m.evidence.clear();
        }
    }

    /// Why an intent cannot be sent now, if it cannot.
    pub(crate) fn check(&self, intent: &OrderIntent) -> Result<(), &'static str> {
        let m = self.pairs.get(&intent.pair).ok_or("unknown pair")?;
        if intent.token != m.token0 && intent.token != m.token1 {
            return Err("token not in pair");
        }
        if m.last.is_none() {
            return Err("pair has no reserves yet");
        }
        Ok(())
    }

    /// Head block at `now_ms`: the highest delivered block, plus whole `block_ms` steps
    /// elapsed since that block became knowable (end of its timestamp second).
    pub(crate) fn block_at(&self, now_ms: i64, cfg: &SimConfig) -> Option<u64> {
        let (block, time_ms) = self.head?;
        let elapsed = now_ms.saturating_sub(time_ms + 999).max(0);
        Some(block + (elapsed / cfg.block_ms) as u64)
    }

    fn estimated_time(&self, block: u64, cfg: &SimConfig) -> i64 {
        self.head.map_or(i64::MAX, |(b, t)| {
            let ahead = i64::try_from(block.saturating_sub(b)).unwrap_or(i64::MAX);
            t.saturating_add(ahead.saturating_mul(cfg.block_ms))
        })
    }

    /// Whether every event of `block` has been delivered once `next` is: `next` is a chain
    /// row of a later block, or no event showed one and `next` is `settle_grace_ms` past
    /// the block's estimated time.
    pub(crate) fn passed(&self, block: u64, next: &Event, cfg: &SimConfig) -> bool {
        let next_block = match next {
            Event::PairCreated(p) => Some(p.block_number),
            Event::PairEvent(e) => Some(e.block_number),
            _ => None,
        };
        next_block.is_some_and(|b| b > block)
            || next.cursor().available_at_ms
                >= self
                    .estimated_time(block, cfg)
                    .saturating_add(cfg.settle_grace_ms)
    }

    /// `(start, end)` reserves of `block`; call only before any later block is ingested.
    pub(crate) fn block_reserves(&self, pair: &str, block: u64) -> Option<(Reserves, Reserves)> {
        let m = self.pairs.get(pair)?;
        let (last_block, end) = m.last?;
        if last_block < block {
            return Some((end, end));
        }
        if last_block > block {
            return None;
        }
        // A pair whose first Sync is in this block had no liquidity before it.
        let start = m.prev.map_or(end, |(_, r)| r);
        Some((start, end))
    }

    fn tax_bps(&self, token: &str, side: Side, cfg: &SimConfig) -> u32 {
        let measured = self
            .snapshots
            .get(token)
            .filter(|s| s.method == cfg.tax_method)
            .and_then(|s| match side {
                Side::Buy => s.buy_tax_bps,
                Side::Sell => s.sell_tax_bps,
            });
        measured.unwrap_or(cfg.unknown_tax_bps).min(10_000)
    }

    fn unsellable(&self, pair: &str, token: &str, from: u64, to: u64, cfg: &SimConfig) -> bool {
        if self
            .snapshots
            .get(token)
            .is_some_and(|s| s.sellable == Sellable::No)
        {
            return true;
        }
        let evidence = self.pairs.get(pair).map_or(0, |m| {
            m.evidence
                .iter()
                .filter(|b| (from..=to).contains(*b))
                .count()
        });
        evidence < cfg.min_sell_evidence
    }
}

fn involved_token<'a>(book: &'a PositionBook, pair: &str) -> Option<&'a str> {
    book.position(pair).map(|p| p.token.as_str()).or_else(|| {
        book.pending()
            .iter()
            .find(|o| o.intent.pair == pair)
            .map(|o| o.intent.token.as_str())
    })
}

/// Settles an order and records its realized result in the book: sell proceeds minus the
/// cost leaving the position (sold or written off), minus gas.
pub(crate) fn settle(
    order: PendingOrder,
    prices: Option<(Reserves, Reserves)>,
    market: &Market,
    book: &mut PositionBook,
    cfg: &SimConfig,
    cursor: Cursor,
) -> Result<Fill, AmountError> {
    let cost_of = |b: &PositionBook, pair: &str| b.position(pair).map_or(0, |p| p.cost.0);
    let before = cost_of(book, &order.intent.pair);
    let fill = settle_order(order, prices, market, book, cfg, cursor)?;
    let (proceeds, closed) = match fill.intent.side {
        Side::Sell => (
            fill.amount_out.0,
            before.saturating_sub(cost_of(book, &fill.intent.pair)),
        ),
        Side::Buy => (0, 0),
    };
    let pnl = i128::try_from(proceeds)
        .unwrap_or(i128::MAX)
        .saturating_sub(i128::try_from(closed).unwrap_or(i128::MAX))
        .saturating_sub(i128::try_from(fill.gas_wei.0).unwrap_or(i128::MAX));
    book.record_realized(cursor.available_at_ms, pnl);
    Ok(fill)
}

/// Settles one order whose execution block reserves were captured as `prices`, updating
/// `book`. `cursor` is the event at which the result becomes known.
fn settle_order(
    order: PendingOrder,
    prices: Option<(Reserves, Reserves)>,
    market: &Market,
    book: &mut PositionBook,
    cfg: &SimConfig,
    cursor: Cursor,
) -> Result<Fill, AmountError> {
    let block = order.execute_block;
    let mut fill = Fill {
        cursor,
        decided_block: Some(order.decided_block),
        executed_block: Some(block),
        ..Fill::rejected(cursor, order.intent, "")
    };
    let intent = fill.intent.clone();
    let (Some(m), Some((start, end))) = (market.pairs.get(&intent.pair), prices) else {
        fill.outcome = Outcome::Rejected("execution block reserves unavailable".into());
        return Ok(fill);
    };
    let token_is_0 = intent.token == m.token0;
    // (token reserve, quote reserve)
    let orient = |(r0, r1): Reserves| if token_is_0 { (r0, r1) } else { (r1, r0) };
    let ((start_t, start_q), (end_t, end_q)) = (orient(start), orient(end));
    let expired = market.estimated_time(block, cfg) > intent.expiry_ms;

    match intent.side {
        Side::Buy => {
            fill.amount_in = intent.max_spend;
            fill.gas_wei = cfg.gas_wei(GasOp::Buy);
            if expired {
                fill.outcome = Outcome::Expired;
                return Ok(fill);
            }
            fill.tax_bps_used = market.tax_bps(&intent.token, Side::Buy, cfg);
            let gross = amount_out(intent.max_spend, start_q, start_t)?.min(amount_out(
                intent.max_spend,
                end_q,
                end_t,
            )?);
            fill.amount_out = after_tax(gross, fill.tax_bps_used)?;
            if fill.amount_out < intent.min_receive {
                fill.amount_out = Amount::ZERO;
                fill.outcome = Outcome::FailedSlippage;
                return Ok(fill);
            }
            if !book.is_approved(&intent.token) {
                fill.gas_wei = Amount(fill.gas_wei.0 + cfg.gas_wei(GasOp::Approve).0);
                book.mark_approved(&intent.token);
            }
            book.add_fill(
                &intent.pair,
                &intent.token,
                fill.amount_out,
                intent.max_spend,
                block,
                cursor,
            );
            fill.outcome = Outcome::Filled;
        }
        Side::Sell => {
            let Some(held) = book.position(&intent.pair) else {
                fill.outcome = Outcome::Rejected("no position to sell".into());
                return Ok(fill);
            };
            let opened_block = held.opened_block;
            fill.amount_in = intent.max_spend.min(held.amount);
            fill.gas_wei = cfg.gas_wei(GasOp::Sell);
            fill.outcome = if expired {
                Outcome::Expired
            } else if start_q.min(end_q) < Amount(u128::from(cfg.liquidity_floor_quote)) {
                Outcome::Rugged
            } else if market.unsellable(
                &intent.pair,
                &intent.token,
                opened_block,
                block + cfg.sell_evidence_window_blocks,
                cfg,
            ) {
                Outcome::Unsellable
            } else {
                fill.tax_bps_used = market.tax_bps(&intent.token, Side::Sell, cfg);
                let net = after_tax(fill.amount_in, fill.tax_bps_used)?;
                fill.amount_out =
                    amount_out(net, start_t, start_q)?.min(amount_out(net, end_t, end_q)?);
                if fill.amount_out < intent.min_receive {
                    fill.amount_out = Amount::ZERO;
                    Outcome::FailedSlippage
                } else {
                    Outcome::Filled
                }
            };
            match fill.outcome {
                Outcome::Filled => book.reduce(&intent.pair, fill.amount_in),
                Outcome::Rugged | Outcome::Unsellable => {
                    book.write_off(&intent.pair);
                }
                _ => {}
            }
        }
    }
    Ok(fill)
}
