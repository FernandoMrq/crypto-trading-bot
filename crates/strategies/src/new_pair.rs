//! `buy_every_new_pair` and `filtered_new_pair`: one engine, the second adds entry filters.
//!
//! Both act on ticks only. An entry is attempted at most once per pair, on the first tick
//! where the pair is old enough, not too old, and its reserves are fresh; a pair that
//! never gets fresh reserves in that window is skipped. Positions leave through the shared
//! exit rules.

use std::collections::{BTreeMap, BTreeSet};

use bot_core::{
    Amount, Context, Event, OrderIntent, PairState, PositionBook, Side, Strategy, measured_tax_bps,
    sell_evidence,
};

use crate::exits::{ExitConfig, ExitInput};
use crate::{
    BUY_EVERY_NEW_PAIR, FILTERED_NEW_PAIR, Identity, OrderConfig, Oriented, config_hash,
    min_receive, oriented,
};

/// Evidence thresholds of `filtered_new_pair`; the sellability rule is the risk engine's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filters {
    pub min_quote_liquidity_wei: u128,
    pub max_tax_bps: u32,
    pub min_lp_burned_share_bps: u32,
    pub min_observed_sells: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPairConfig {
    pub order: OrderConfig,
    pub exits: ExitConfig,
    /// A pair is bought no sooner than this after its creation became known.
    pub min_age_ms: i64,
    /// ...and no later than this.
    pub max_age_ms: i64,
    /// Latest `Sync` must be at most this old at the decision.
    pub max_data_age_ms: i64,
}

pub struct NewPair {
    id: Identity,
    cfg: NewPairConfig,
    filters: Option<Filters>,
    tried: BTreeSet<String>,
    entry_quote: BTreeMap<String, Amount>,
    last_exit_ms: BTreeMap<String, i64>,
}

impl NewPair {
    pub fn buy_every(cfg: NewPairConfig) -> Self {
        Self::build(BUY_EVERY_NEW_PAIR, cfg, None)
    }

    pub fn filtered(cfg: NewPairConfig, filters: Filters) -> Self {
        Self::build(FILTERED_NEW_PAIR, cfg, Some(filters))
    }

    fn build(name: &'static str, cfg: NewPairConfig, filters: Option<Filters>) -> Self {
        Self {
            id: Identity {
                name,
                version: "1",
                config_hash: config_hash(&(name, &cfg, &filters)),
            },
            cfg,
            filters,
            tried: BTreeSet::new(),
            entry_quote: BTreeMap::new(),
            last_exit_ms: BTreeMap::new(),
        }
    }

    pub fn config_hash(&self) -> &str {
        &self.id.config_hash
    }

    fn exits(&mut self, ctx: &Context, book: &PositionBook, event: &Event) -> Vec<OrderIntent> {
        let now = ctx.now_ms();
        let mut out = Vec::new();
        for pos in book.positions() {
            let pending = book.pending().iter().any(|o| o.intent.pair == pos.pair);
            let Some(state) = ctx.pair(&pos.pair) else {
                continue;
            };
            let Some(o) = oriented(state, &self.cfg.order.quote_token) else {
                continue;
            };
            let entry = *self
                .entry_quote
                .entry(pos.pair.clone())
                .or_insert(o.quote_reserve);
            let waiting = self
                .last_exit_ms
                .get(&pos.pair)
                .is_some_and(|t| now - t < self.cfg.exits.retry_ms);
            if pending || waiting {
                continue;
            }
            let Some(reason) = self.cfg.exits.check(&ExitInput {
                amount: pos.amount,
                cost: pos.cost,
                token_reserve: o.token_reserve,
                quote_reserve: o.quote_reserve,
                entry_quote_reserve: entry,
                held_ms: now - pos.opened_cursor.available_at_ms,
            }) else {
                continue;
            };
            let order = &self.cfg.order;
            let (tax, _) = measured_tax_bps(state, &order.tax_method, order.unknown_tax_bps);
            let floor = min_receive(Side::Sell, pos.amount, &o, tax, order.slippage_bps);
            self.last_exit_ms.insert(pos.pair.clone(), now);
            out.push(self.id.intent(
                Side::Sell,
                (&pos.pair, &pos.token),
                format!("exit:{}", reason.as_str()),
                event,
                order.expiry_ms,
                (pos.amount, floor),
            ));
        }
        self.entry_quote.retain(|p, _| book.position(p).is_some());
        self.last_exit_ms.retain(|p, _| book.position(p).is_some());
        out
    }

    fn entries(&mut self, ctx: &Context, book: &PositionBook, event: &Event) -> Vec<OrderIntent> {
        let now = ctx.now_ms();
        let mut out = Vec::new();
        for state in ctx.pairs() {
            let addr = &state.pair().pair;
            let age = now - state.pair().available_at_ms;
            if self.tried.contains(addr)
                || book.is_involved(addr)
                || !(self.cfg.min_age_ms..=self.cfg.max_age_ms).contains(&age)
                || state.is_stale()
            {
                continue;
            }
            let fresh = state
                .reserves_cursor()
                .is_some_and(|c| now - c.available_at_ms <= self.cfg.max_data_age_ms);
            let Some(o) = oriented(state, &self.cfg.order.quote_token).filter(|_| fresh) else {
                continue;
            };
            if !self.passes_filters(ctx, state, &o) {
                continue;
            }
            self.tried.insert(addr.clone());
            let order = &self.cfg.order;
            let (tax, _) = measured_tax_bps(state, &order.tax_method, order.unknown_tax_bps);
            let spend = Amount(order.max_spend_wei);
            let floor = min_receive(Side::Buy, spend, &o, tax, order.slippage_bps);
            out.push(self.id.intent(
                Side::Buy,
                (addr, &o.token),
                format!("new_pair age_ms={age}"),
                event,
                order.expiry_ms,
                (spend, floor),
            ));
        }
        out
    }

    fn passes_filters(&self, ctx: &Context, state: &PairState, o: &Oriented) -> bool {
        let Some(f) = &self.filters else {
            return true;
        };
        let order = &self.cfg.order;
        let (tax, measured) = measured_tax_bps(state, &order.tax_method, order.unknown_tax_bps);
        // Unmeasured tax is the unknown default, which fails any sensible `max_tax_bps`:
        // the same pessimism as the risk engine, spelled out so it does not depend on it.
        let burned = state.snapshot().and_then(|s| s.lp_burned_share_bps);
        o.quote_reserve.0 >= f.min_quote_liquidity_wei
            && measured
            && tax <= f.max_tax_bps
            && burned.is_some_and(|b| b >= f.min_lp_burned_share_bps)
            && sell_evidence(ctx, state, o.token_is_0, f.min_observed_sells).enough
    }
}

impl Strategy for NewPair {
    fn name(&self) -> &str {
        self.id.name
    }

    fn version(&self) -> &str {
        self.id.version
    }

    fn on_event(&mut self, ctx: &Context, book: &PositionBook, event: &Event) -> Vec<OrderIntent> {
        if !matches!(event, Event::Tick { .. }) {
            return Vec::new();
        }
        let mut out = self.exits(ctx, book, event);
        out.extend(self.entries(ctx, book, event));
        out
    }
}
