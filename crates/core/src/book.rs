//! The bot's own orders and positions as known now.
//!
//! An order is `pending` from its decision until its settlement is delivered; only then
//! does a buy become a `Position`. A strategy receives `&PositionBook`, so the mutating
//! methods are for the executor (simulator, paper, live) only.

use std::collections::{BTreeMap, BTreeSet};

use crate::{Amount, Cursor, OrderIntent};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    pub pair: String,
    pub token: String,
    /// Token units held, after buy tax.
    pub amount: Amount,
    /// Quote units spent on the amount still held, gas excluded.
    pub cost: Amount,
    /// Execution block of the first buy.
    pub opened_block: u64,
    pub opened_cursor: Cursor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOrder {
    pub id: u64,
    pub intent: OrderIntent,
    pub decided_block: u64,
    pub execute_block: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PositionBook {
    positions: BTreeMap<String, Position>,
    pending: Vec<PendingOrder>,
    approved: BTreeSet<String>,
    next_id: u64,
    /// `(delivered at ms, signed wei)` per settled order, in delivery order.
    realized: Vec<(i64, i128)>,
}

impl PositionBook {
    /// Sum of realized profit and loss of orders settled at or after `from_ms`:
    /// sell proceeds minus the cost of what was sold or written off, minus gas.
    pub fn realized_since(&self, from_ms: i64) -> i128 {
        self.realized
            .iter()
            .filter(|(at, _)| *at >= from_ms)
            .map(|(_, pnl)| pnl)
            .sum()
    }

    /// Records one settled order's result; executor only.
    pub fn record_realized(&mut self, at_ms: i64, pnl_wei: i128) {
        self.realized.push((at_ms, pnl_wei));
    }

    /// Open position on a pair, keyed by pair address.
    pub fn position(&self, pair: &str) -> Option<&Position> {
        self.positions.get(pair)
    }

    pub fn positions(&self) -> impl Iterator<Item = &Position> {
        self.positions.values()
    }

    /// Orders decided but not settled yet, in decision order.
    pub fn pending(&self) -> &[PendingOrder] {
        &self.pending
    }

    /// Whether the router allowance for selling `token` was already paid for.
    pub fn is_approved(&self, token: &str) -> bool {
        self.approved.contains(token)
    }

    /// Pair has an open position or a pending order.
    pub fn is_involved(&self, pair: &str) -> bool {
        self.positions.contains_key(pair) || self.pending.iter().any(|o| o.intent.pair == pair)
    }

    pub fn add_pending(
        &mut self,
        intent: OrderIntent,
        decided_block: u64,
        execute_block: u64,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.push(PendingOrder {
            id,
            intent,
            decided_block,
            execute_block,
        });
        id
    }

    pub fn take_pending(&mut self, id: u64) -> Option<PendingOrder> {
        let i = self.pending.iter().position(|o| o.id == id)?;
        Some(self.pending.remove(i))
    }

    /// Adds a filled buy to the pair's position, opening it if needed.
    pub fn add_fill(
        &mut self,
        pair: &str,
        token: &str,
        amount: Amount,
        cost: Amount,
        block: u64,
        cursor: Cursor,
    ) {
        let p = self
            .positions
            .entry(pair.to_owned())
            .or_insert_with(|| Position {
                pair: pair.to_owned(),
                token: token.to_owned(),
                amount: Amount::ZERO,
                cost: Amount::ZERO,
                opened_block: block,
                opened_cursor: cursor,
            });
        p.amount = Amount(p.amount.0.saturating_add(amount.0));
        p.cost = Amount(p.cost.0.saturating_add(cost.0));
    }

    /// Removes `amount` tokens and the matching share of cost; closes the position at zero.
    pub fn reduce(&mut self, pair: &str, amount: Amount) {
        let Some(p) = self.positions.get_mut(pair) else {
            return;
        };
        let sold = amount.0.min(p.amount.0);
        let cost_sold = p.cost.mul_div(sold, p.amount.0).unwrap_or(p.cost);
        p.amount = Amount(p.amount.0 - sold);
        p.cost = Amount(p.cost.0.saturating_sub(cost_sold.0));
        if p.amount == Amount::ZERO {
            self.positions.remove(pair);
        }
    }

    /// Drops a position that can no longer be sold; it is worth zero.
    pub fn write_off(&mut self, pair: &str) -> Option<Position> {
        self.positions.remove(pair)
    }

    pub fn mark_approved(&mut self, token: &str) {
        self.approved.insert(token.to_owned());
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::Side;

    fn intent(pair: &str) -> OrderIntent {
        OrderIntent {
            side: Side::Buy,
            pair: pair.into(),
            token: "t".into(),
            reason: "r".into(),
            strategy: "s".into(),
            strategy_version: "1".into(),
            config_hash: "c".into(),
            input_cursor: Cursor::new(1, 0),
            expiry_ms: 10,
            max_spend: Amount(100),
            min_receive: Amount(1),
            risk_budget: Amount(100),
        }
    }

    #[test]
    fn pending_orders_settle_into_positions_and_reduce_proportionally() {
        let mut book = PositionBook::default();
        let a = book.add_pending(intent("p"), 1, 5);
        let b = book.add_pending(intent("q"), 1, 5);
        assert!(book.is_involved("p") && book.position("p").is_none());

        assert_eq!(book.take_pending(a).unwrap().id, a);
        assert!(book.take_pending(a).is_none());
        book.add_fill("p", "t", Amount(1_000), Amount(300), 5, Cursor::new(6, 0));
        book.add_fill("p", "t", Amount(1_000), Amount(100), 7, Cursor::new(8, 0));
        book.reduce("p", Amount(500));

        let p = book.position("p").unwrap();
        assert_eq!(
            (p.amount, p.cost, p.opened_block),
            (Amount(1_500), Amount(300), 5)
        );
        assert_eq!(book.pending().len(), 1);
        assert_eq!(book.pending()[0].id, b);
        book.reduce("p", Amount(9_999));
        assert!(book.position("p").is_none());
    }
}
