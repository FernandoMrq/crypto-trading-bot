//! The only state a strategy sees, built solely from events already delivered.
//!
//! There is no constructor that takes rows: a `Context` starts empty and changes only
//! through [`Context::apply`], which rejects an event older than the last one. So a
//! `Context` at cursor `c` is a pure function of the events with cursor `<= c`.

use std::collections::{BTreeMap, VecDeque};

use crate::{
    Amount, Cursor, Event, FeedError, Gap, Kline, Pair, PairEvent, PairEventKind, Table,
    TokenSnapshot,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextConfig {
    /// Swaps kept per pair, newest last.
    pub max_swaps: usize,
    /// Klines kept per `(symbol, interval)`, newest last.
    pub max_klines: usize,
    /// A pair is tracked while `now_ms < creation available_at_ms + pair_retention_ms`.
    pub pair_retention_ms: i64,
    /// Reserve points (one per `Sync`) kept per pair, newest last.
    pub max_reserve_points: usize,
    /// A pair's outcome is judged on events up to this long after its creation.
    pub outcome_horizon_ms: i64,
    /// A pair is `Rugged` when its liquidity value (`sqrt(reserve0 * reserve1)`, which
    /// swaps never lower) falls to this many bps below its peak inside the horizon.
    pub rug_drop_bps: u32,
    /// Creators remembered (first seen, first dropped) and pairs kept per creator.
    pub max_creators: usize,
    pub max_creator_pairs: usize,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            max_swaps: 256,
            max_klines: 512,
            pair_retention_ms: 24 * 3_600_000,
            max_reserve_points: 256,
            outcome_horizon_ms: 31 * 60_000,
            rug_drop_bps: 5000,
            max_creators: 10_000,
            max_creator_pairs: 32,
        }
    }
}

/// What the delivered events say happened to a pair's liquidity inside the horizon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairOutcome {
    /// The horizon has not closed yet.
    Pending,
    /// Closed, but a pair-data gap touched it, so nothing is claimed.
    Unknown,
    Rugged,
    Survived,
}

/// One earlier pair of a creator and what is known about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatorPair {
    pub pair: String,
    /// `available_at_ms` of the `PairCreated` row.
    pub created_ms: i64,
    pub outcome: PairOutcome,
}

#[derive(Debug, Clone)]
struct OutcomeTrack {
    peak_liquidity: f64,
    rugged: bool,
    tainted: bool,
    outcome: PairOutcome,
}

impl OutcomeTrack {
    fn close(&mut self) {
        self.outcome = match (self.tainted, self.rugged) {
            (true, _) => PairOutcome::Unknown,
            (false, true) => PairOutcome::Rugged,
            (false, false) => PairOutcome::Survived,
        };
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiquiditySummary {
    pub mints: u64,
    pub burns: u64,
    pub last_mint_ms: Option<i64>,
    pub last_burn_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct PairState {
    pair: Pair,
    reserves: Option<(Amount, Amount)>,
    reserves_cursor: Option<Cursor>,
    swaps: VecDeque<PairEvent>,
    liquidity: LiquiditySummary,
    snapshot: Option<TokenSnapshot>,
    stale_until_ms: Option<i64>,
    /// `(available_at_ms, reserve0, reserve1)` per `Sync`, oldest first.
    reserve_points: VecDeque<(i64, Amount, Amount)>,
    /// `available_at_ms` of the newest swap dropped for space.
    swaps_evicted_ms: Option<i64>,
    /// Lowercased creator, known once a snapshot names it.
    creator: Option<String>,
    track: OutcomeTrack,
}

impl PairState {
    /// Creator named by the first snapshot that had one.
    pub fn creator(&self) -> Option<&str> {
        self.creator.as_deref()
    }

    pub fn outcome(&self) -> PairOutcome {
        self.track.outcome
    }

    /// Reserves as of `ms`: the latest `Sync` with `available_at_ms <= ms`, if still kept.
    pub fn reserves_at(&self, ms: i64) -> Option<(Amount, Amount)> {
        self.reserve_points
            .iter()
            .rev()
            .find(|(at, _, _)| *at <= ms)
            .map(|(_, r0, r1)| (*r0, *r1))
    }

    /// Whether every swap delivered after `since_ms` is still kept.
    pub fn swaps_complete_since(&self, since_ms: i64) -> bool {
        self.swaps_evicted_ms.is_none_or(|e| e <= since_ms)
    }

    /// The `PairCreated` row that started tracking.
    pub fn pair(&self) -> &Pair {
        &self.pair
    }

    /// `(reserve0, reserve1)` from the latest delivered `Sync`.
    pub fn reserves(&self) -> Option<(Amount, Amount)> {
        self.reserves
    }

    pub fn reserves_cursor(&self) -> Option<Cursor> {
        self.reserves_cursor
    }

    /// The most recent swaps, oldest first, at most `ContextConfig::max_swaps`.
    pub fn swaps(&self) -> &VecDeque<PairEvent> {
        &self.swaps
    }

    pub fn liquidity(&self) -> LiquiditySummary {
        self.liquidity
    }

    pub fn snapshot(&self) -> Option<&TokenSnapshot> {
        self.snapshot.as_ref()
    }

    /// True after a delivered `pairs` or `pair_events` gap, until a `Sync` of this pair
    /// whose `event_time_ms` is at or after the gap's `to_ms` (reserves are absolute
    /// again). Swaps and mint/burn counts inside the hole stay missing even then.
    pub fn is_stale(&self) -> bool {
        self.stale_until_ms.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct Context {
    config: ContextConfig,
    cursor: Cursor,
    last_block: Option<u64>,
    pairs: BTreeMap<String, PairState>,
    /// Creation order, which is delivery order, so expiry pops from the front.
    created: VecDeque<(i64, String)>,
    /// `(close_ms, pair)` in creation order; the horizon is constant, so close order too.
    closing: VecDeque<(i64, String)>,
    klines: BTreeMap<(String, String), VecDeque<Kline>>,
    last_gaps: Vec<Gap>,
    /// Gaps delivered within the retention period, in delivery order.
    gaps: VecDeque<Gap>,
    creators: BTreeMap<String, VecDeque<CreatorPair>>,
    creator_order: VecDeque<String>,
}

impl Context {
    pub fn new(config: ContextConfig) -> Self {
        Self {
            config,
            cursor: Cursor::MIN,
            last_block: None,
            pairs: BTreeMap::new(),
            created: VecDeque::new(),
            closing: VecDeque::new(),
            klines: BTreeMap::new(),
            last_gaps: Vec::new(),
            gaps: VecDeque::new(),
            creators: BTreeMap::new(),
            creator_order: VecDeque::new(),
        }
    }

    /// Folds one delivered event in. Fails, changing nothing, if the event is older
    /// than the last applied one. Events about untracked pairs (created before the
    /// feed started, or already expired) only move the clock.
    pub fn apply(&mut self, event: &Event) -> Result<(), FeedError> {
        let cursor = event.cursor();
        if cursor < self.cursor {
            return Err(FeedError::OutOfOrder {
                previous: self.cursor,
                next: cursor,
            });
        }
        self.cursor = cursor;
        self.expire();
        self.close_due();
        match event {
            Event::Kline(k) => {
                let window = self
                    .klines
                    .entry((k.symbol.clone(), k.interval.clone()))
                    .or_default();
                push_bounded(window, k.clone(), self.config.max_klines);
            }
            Event::PairCreated(p) => {
                self.see_block(p.block_number);
                if !self.pairs.contains_key(&p.pair) && self.is_live(p.available_at_ms) {
                    let close_ms = p
                        .available_at_ms
                        .saturating_add(self.config.outcome_horizon_ms);
                    self.created.push_back((p.available_at_ms, p.pair.clone()));
                    self.closing.push_back((close_ms, p.pair.clone()));
                    self.pairs.insert(
                        p.pair.clone(),
                        PairState {
                            pair: p.clone(),
                            reserves: None,
                            reserves_cursor: None,
                            swaps: VecDeque::new(),
                            liquidity: LiquiditySummary::default(),
                            snapshot: None,
                            stale_until_ms: None,
                            reserve_points: VecDeque::new(),
                            swaps_evicted_ms: None,
                            creator: None,
                            track: OutcomeTrack {
                                peak_liquidity: 0.0,
                                rugged: false,
                                tainted: false,
                                outcome: PairOutcome::Pending,
                            },
                        },
                    );
                }
            }
            Event::PairEvent(e) => {
                self.see_block(e.block_number);
                let (max_swaps, max_points, rug_bps) = (
                    self.config.max_swaps,
                    self.config.max_reserve_points,
                    self.config.rug_drop_bps,
                );
                if let Some(state) = self.pairs.get_mut(&e.pair) {
                    match &e.kind {
                        PairEventKind::Sync { reserve0, reserve1 } => {
                            state.reserves = Some((*reserve0, *reserve1));
                            state.reserves_cursor = Some(cursor);
                            if state.stale_until_ms.is_some_and(|t| e.event_time_ms >= t) {
                                state.stale_until_ms = None;
                            }
                            push_tracked(
                                &mut state.reserve_points,
                                (e.available_at_ms, *reserve0, *reserve1),
                                max_points,
                            );
                            let t = &mut state.track;
                            if t.outcome == PairOutcome::Pending {
                                let liquidity = (reserve0.0 as f64 * reserve1.0 as f64).sqrt();
                                t.peak_liquidity = t.peak_liquidity.max(liquidity);
                                let floor = t.peak_liquidity
                                    * f64::from(10_000 - rug_bps.min(10_000))
                                    / 10_000.0;
                                t.rugged |= liquidity <= floor;
                            }
                        }
                        PairEventKind::Swap { .. } => {
                            if let Some(old) = push_tracked(&mut state.swaps, e.clone(), max_swaps)
                            {
                                state.swaps_evicted_ms = Some(old.available_at_ms);
                            }
                        }
                        PairEventKind::Mint { .. } => {
                            state.liquidity.mints += 1;
                            state.liquidity.last_mint_ms = Some(e.event_time_ms);
                        }
                        PairEventKind::Burn { .. } => {
                            state.liquidity.burns += 1;
                            state.liquidity.last_burn_ms = Some(e.event_time_ms);
                        }
                    }
                }
            }
            Event::Snapshot(s) => {
                let creator = s.creator.as_deref().map(str::to_lowercase);
                let mut named = None;
                if let Some(state) = self.pairs.get_mut(&s.pair) {
                    state.snapshot = Some(s.clone());
                    if let (None, Some(c)) = (&state.creator, creator) {
                        state.creator = Some(c.clone());
                        named = Some((c, state.pair.available_at_ms, state.track.outcome));
                    }
                }
                if let Some((creator, created_ms, outcome)) = named {
                    self.remember_creator(creator, s.pair.clone(), created_ms, outcome);
                }
            }
            Event::Gap(g) => {
                if matches!(g.table, Table::Pairs | Table::PairEvents) {
                    for state in self.pairs.values_mut() {
                        state.stale_until_ms =
                            Some(state.stale_until_ms.map_or(g.to_ms, |t| t.max(g.to_ms)));
                        // Anything still inside its horizon lost part of its history.
                        if state.track.outcome == PairOutcome::Pending
                            && g.to_ms > state.pair.available_at_ms
                        {
                            state.track.tainted = true;
                        }
                    }
                }
                self.last_gaps.retain(|old| old.table != g.table);
                self.last_gaps.push(g.clone());
                let oldest = self.now_ms().saturating_sub(self.config.pair_retention_ms);
                self.gaps.retain(|old| old.to_ms >= oldest);
                self.gaps.push_back(g.clone());
            }
            Event::Tick { .. } => {}
        }
        Ok(())
    }

    /// Cursor of the last applied event; `Cursor::MIN` before any.
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    pub fn now_ms(&self) -> i64 {
        self.cursor.available_at_ms
    }

    /// Highest block number among delivered chain rows.
    pub fn last_block(&self) -> Option<u64> {
        self.last_block
    }

    pub fn pair(&self, address: &str) -> Option<&PairState> {
        self.pairs.get(address)
    }

    /// Tracked pairs in address order, so iteration is deterministic.
    pub fn pairs(&self) -> impl Iterator<Item = &PairState> {
        self.pairs.values()
    }

    /// The most recent klines of a series, oldest first.
    pub fn klines(&self, symbol: &str, interval: &str) -> Option<&VecDeque<Kline>> {
        self.klines.get(&(symbol.to_owned(), interval.to_owned()))
    }

    /// The latest delivered gap of a table.
    pub fn last_gap(&self, table: Table) -> Option<&Gap> {
        self.last_gaps.iter().find(|g| g.table == table)
    }

    /// Whether a gap delivered so far in `tables` overlaps `[from_ms, to_ms]`. Only gaps
    /// of the last `pair_retention_ms` are kept, which bounds how far back it can answer.
    pub fn gap_overlaps(&self, tables: &[Table], from_ms: i64, to_ms: i64) -> bool {
        self.gaps
            .iter()
            .any(|g| tables.contains(&g.table) && g.from_ms <= to_ms && g.to_ms >= from_ms)
    }

    /// Earlier pairs of a creator (lowercase address), oldest first, with what is known of
    /// each by now. Built from delivered events only.
    pub fn creator_pairs(&self, creator: &str) -> impl Iterator<Item = &CreatorPair> {
        self.creators.get(creator).into_iter().flatten()
    }

    fn remember_creator(&mut self, creator: String, pair: String, created_ms: i64, o: PairOutcome) {
        if !self.creators.contains_key(&creator) {
            self.creator_order.push_back(creator.clone());
            while self.creator_order.len() > self.config.max_creators {
                if let Some(old) = self.creator_order.pop_front() {
                    self.creators.remove(&old);
                }
            }
        }
        let max = self.config.max_creator_pairs;
        let list = self.creators.entry(creator).or_default();
        push_tracked(
            list,
            CreatorPair {
                pair,
                created_ms,
                outcome: o,
            },
            max,
        );
    }

    /// Settles a pair's outcome: from the events up to its horizon (all that were applied,
    /// because this runs before the first later event), or `Unknown` if it left early.
    fn settle_outcome(&mut self, pair: &str, early: bool) {
        let Some(state) = self.pairs.get_mut(pair) else {
            return;
        };
        if state.track.outcome != PairOutcome::Pending {
            return;
        }
        state.track.tainted |= early;
        state.track.close();
        let (creator, outcome) = (state.creator.clone(), state.track.outcome);
        if let Some(entry) = creator
            .and_then(|c| self.creators.get_mut(&c))
            .and_then(|l| l.iter_mut().find(|e| e.pair == pair))
        {
            entry.outcome = outcome;
        }
    }

    /// Settles every pair whose horizon ended strictly before now, so an event stamped
    /// exactly at the close still counts and nothing later does.
    fn close_due(&mut self) {
        while let Some((close_ms, _)) = self.closing.front() {
            if *close_ms >= self.now_ms() {
                break;
            }
            if let Some((_, pair)) = self.closing.pop_front() {
                self.settle_outcome(&pair, false);
            }
        }
    }

    fn see_block(&mut self, block: u64) {
        self.last_block = Some(self.last_block.map_or(block, |b| b.max(block)));
    }

    fn is_live(&self, created_ms: i64) -> bool {
        self.now_ms() < created_ms.saturating_add(self.config.pair_retention_ms)
    }

    fn expire(&mut self) {
        while let Some((created_ms, _)) = self.created.front() {
            if self.is_live(*created_ms) {
                break;
            }
            if let Some((_, pair)) = self.created.pop_front() {
                self.settle_outcome(&pair, true);
                self.pairs.remove(&pair);
            }
        }
    }
}

/// Pushes and returns the newest item dropped to stay within `max`, if any.
fn push_tracked<T>(window: &mut VecDeque<T>, item: T, max: usize) -> Option<T> {
    window.push_back(item);
    let mut dropped = None;
    while window.len() > max {
        dropped = window.pop_front();
    }
    dropped
}

fn push_bounded<T>(window: &mut VecDeque<T>, item: T, max: usize) {
    push_tracked(window, item, max);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const SEC: i64 = 1000;

    fn pair(address: &str, at_s: i64) -> Event {
        Event::PairCreated(Pair {
            pair: address.into(),
            token0: "t0".into(),
            token1: "wbnb".into(),
            factory: "f".into(),
            block_number: at_s as u64,
            block_hash: "h".into(),
            tx_hash: "tx".into(),
            log_index: 0,
            event_time_ms: at_s * SEC,
            available_at_ms: at_s * SEC + 999,
            seq: (at_s as u64) << 20,
        })
    }

    fn pair_event(address: &str, at_s: i64, log_index: u64, kind: PairEventKind) -> Event {
        Event::PairEvent(PairEvent {
            pair: address.into(),
            kind,
            block_number: at_s as u64,
            block_hash: format!("h{at_s}"),
            tx_hash: "tx".into(),
            tx_index: 0,
            log_index,
            event_time_ms: at_s * SEC,
            available_at_ms: at_s * SEC + 999,
            seq: ((at_s as u64) << 20) | log_index,
        })
    }

    fn sync(address: &str, at_s: i64, r1: u128) -> Event {
        pair_event(
            address,
            at_s,
            1,
            PairEventKind::Sync {
                reserve0: Amount(1),
                reserve1: Amount(r1),
            },
        )
    }

    fn swap(address: &str, at_s: i64) -> Event {
        pair_event(
            address,
            at_s,
            0,
            PairEventKind::Swap {
                sender: "s".into(),
                to: "t".into(),
                amount0_in: Amount(1),
                amount1_in: Amount(0),
                amount0_out: Amount(0),
                amount1_out: Amount(1),
            },
        )
    }

    fn gap(table: Table, from_s: i64, to_s: i64) -> Event {
        Event::Gap(Gap {
            source: "bsc".into(),
            table,
            from_ms: from_s * SEC,
            to_ms: to_s * SEC,
            from_block: None,
            to_block: None,
            reason: "rpc".into(),
            event_time_ms: from_s * SEC,
            available_at_ms: to_s * SEC,
            seq: 0,
        })
    }

    fn apply_all(ctx: &mut Context, events: &[Event]) {
        for e in events {
            ctx.apply(e).unwrap();
        }
    }

    #[test]
    fn tracks_reserves_swaps_and_liquidity_of_created_pairs_only() {
        let mut ctx = Context::new(ContextConfig {
            max_swaps: 2,
            ..ContextConfig::default()
        });
        let mint = pair_event(
            "p",
            11,
            2,
            PairEventKind::Mint {
                sender: "s".into(),
                amount0: Amount(5),
                amount1: Amount(6),
            },
        );

        apply_all(
            &mut ctx,
            &[
                sync("unknown", 9, 1),
                pair("p", 10),
                mint,
                swap("p", 12),
                swap("p", 13),
                swap("p", 14),
                sync("p", 14, 77),
            ],
        );

        let p = ctx.pair("p").unwrap();
        assert!(ctx.pair("unknown").is_none());
        assert_eq!(p.reserves(), Some((Amount(1), Amount(77))));
        assert_eq!(p.swaps().len(), 2);
        assert_eq!(p.swaps()[0].event_time_ms, 13 * SEC);
        assert_eq!(p.liquidity().mints, 1);
        assert_eq!(ctx.last_block(), Some(14));
        assert_eq!(ctx.now_ms(), 14 * SEC + 999);
    }

    #[test]
    fn rejects_an_event_older_than_the_last_applied_one() {
        let mut ctx = Context::new(ContextConfig::default());
        ctx.apply(&Event::Tick { at_ms: 50 * SEC }).unwrap();

        let err = ctx.apply(&pair("p", 10)).unwrap_err();

        assert!(matches!(err, FeedError::OutOfOrder { .. }));
        assert!(ctx.pair("p").is_none());
    }

    #[test]
    fn gap_marks_pairs_stale_until_a_sync_after_the_hole() {
        let mut ctx = Context::new(ContextConfig::default());
        apply_all(&mut ctx, &[pair("p", 10), sync("p", 11, 1)]);

        ctx.apply(&gap(Table::Klines, 20, 30)).unwrap();
        assert!(!ctx.pair("p").unwrap().is_stale());

        ctx.apply(&gap(Table::PairEvents, 20, 30)).unwrap();
        assert!(ctx.pair("p").unwrap().is_stale());
        assert_eq!(ctx.last_gap(Table::PairEvents).unwrap().to_ms, 30 * SEC);

        apply_all(&mut ctx, &[swap("p", 31)]);
        assert!(
            ctx.pair("p").unwrap().is_stale(),
            "a swap does not restore reserves"
        );

        apply_all(&mut ctx, &[sync("p", 31, 2)]);
        assert!(!ctx.pair("p").unwrap().is_stale());
    }

    #[test]
    fn drops_pairs_whose_retention_ended() {
        let mut ctx = Context::new(ContextConfig {
            pair_retention_ms: 100 * SEC,
            ..ContextConfig::default()
        });

        for i in 0..10_000 {
            ctx.apply(&pair(&format!("p{i:05}"), i)).unwrap();
            assert!(ctx.pairs().count() <= 101);
        }

        assert_eq!(ctx.pairs().count(), 100);
        assert!(ctx.pair("p09899").is_none());
        assert!(ctx.pair("p09900").is_some());
        ctx.apply(&sync("p00000", 10_000, 1)).unwrap();
        assert!(ctx.pair("p00000").is_none());
    }
}
