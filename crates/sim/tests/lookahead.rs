#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use bot_core::{
    Amount, Context, ContextConfig, Cursor, Event, EventFeed, Gap, Kline, KlineSource, OrderIntent,
    Pair, PairEvent, PairEventKind, PairState, PositionBook, Sellable, Side, Strategy, Table,
    TokenSnapshot,
};
use sim::{ApproveAll, Decision, Fill, Outcome, ReplayFeed, ReplayOptions, SimConfig};
use store::Store;
use tempfile::TempDir;

const SEC: i64 = 1000;
const MIN: i64 = 60 * SEC;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;
/// 2026-11-27T00:00:00Z.
const D0: i64 = 20_419 * DAY;
const END: i64 = D0 + 2 * DAY - 1;
const GAP_FROM: i64 = D0 + 30 * HOUR;
const GAP_TO: i64 = D0 + 31 * HOUR;
const ARCHIVE_HOURS: i64 = 43;
const REST_FROM_HOUR: i64 = 38;

fn opts() -> ReplayOptions {
    ReplayOptions {
        tick_ms: MIN,
        ..ReplayOptions::default()
    }
}

/// Keeps every pair tracked for the whole dataset.
fn ctx_config() -> ContextConfig {
    ContextConfig {
        pair_retention_ms: 2 * DAY,
        ..ContextConfig::default()
    }
}

#[derive(Debug, Clone)]
struct Data {
    klines: Vec<Kline>,
    pairs: Vec<Pair>,
    events: Vec<PairEvent>,
    snapshots: Vec<TokenSnapshot>,
    gaps: Vec<Gap>,
}

/// One block per `block_ms` of `config/sim.toml`, so head estimates match the chain.
fn block_of(ms: i64) -> u64 {
    1_000 + ((ms - D0) / 450) as u64
}

fn sim_config() -> SimConfig {
    SimConfig {
        min_sell_evidence: 1,
        ..SimConfig::from_toml(include_str!("../../../config/sim.toml")).unwrap()
    }
}

fn chain_cursor(ms: i64, log_index: u64) -> (u64, i64, u64) {
    let block = block_of(ms);
    let event_time = ms - ms.rem_euclid(SEC);
    (block, event_time, (block << 20) | log_index)
}

fn pair_row(address: &str, at: i64) -> Pair {
    let (block, event_time, seq) = chain_cursor(at, 0);
    Pair {
        pair: address.into(),
        token0: format!("tok_{address}"),
        token1: "wbnb".into(),
        factory: "factory".into(),
        block_number: block,
        block_hash: format!("0x{block:x}"),
        tx_hash: format!("tx_{address}"),
        log_index: 0,
        event_time_ms: event_time,
        available_at_ms: event_time + 999,
        seq,
    }
}

fn event_row(address: &str, at: i64, log_index: u64, kind: PairEventKind) -> PairEvent {
    let (block, event_time, seq) = chain_cursor(at, log_index);
    PairEvent {
        pair: address.into(),
        kind,
        block_number: block,
        block_hash: format!("0x{block:x}"),
        tx_hash: format!("tx_{address}_{at}"),
        tx_index: 0,
        log_index,
        event_time_ms: event_time,
        available_at_ms: event_time + 999,
        seq,
    }
}

fn kline_row(hour: i64, source: KlineSource) -> Kline {
    let open = D0 + hour * HOUR;
    let tag = match source {
        KlineSource::Archive => "archive",
        KlineSource::Rest => "rest",
    };
    Kline {
        symbol: "BNBUSDT".into(),
        interval: "1h".into(),
        open_time_ms: open,
        close_time_ms: open + HOUR - 1,
        open: "600.0".into(),
        high: "610.0".into(),
        low: "590.0".into(),
        close: format!("{tag}-{hour}"),
        volume: "1".into(),
        quote_volume: "1".into(),
        trades: 1,
        source,
        event_time_ms: open,
        available_at_ms: open + HOUR,
        seq: 0,
    }
}

/// Three pairs (one created ten minutes before the day edge), a swap and a sync every
/// seven minutes each, a burn, a snapshot, a one-hour `pair_events` gap with no rows in
/// it, and hourly klines from both sources overlapping on hours 38..43.
fn dataset() -> Data {
    let mut data = Data {
        klines: Vec::new(),
        pairs: Vec::new(),
        events: Vec::new(),
        snapshots: Vec::new(),
        gaps: Vec::new(),
    };
    for (n, (address, created)) in [
        ("pair_a", D0 + HOUR),
        ("pair_b", D0 + 20 * HOUR),
        ("pair_c", D0 + 23 * HOUR + 50 * MIN),
    ]
    .into_iter()
    .enumerate()
    {
        data.pairs.push(pair_row(address, created));
        data.events.push(event_row(
            address,
            created + 30 * SEC,
            0,
            PairEventKind::Mint {
                sender: "creator".into(),
                amount0: Amount(1_000_000),
                amount1: Amount(10u128.pow(18)),
            },
        ));
        let mut at = created + MIN + n as i64 * 17 * SEC;
        let mut k = 0u128;
        while at <= END {
            if !(GAP_FROM..GAP_TO).contains(&at) {
                let sell = k.is_multiple_of(3);
                let pick = |yes: u128, no: u128| Amount(if sell { yes } else { no });
                data.events.push(event_row(
                    address,
                    at,
                    0,
                    PairEventKind::Swap {
                        sender: "router".into(),
                        to: format!("trader{k}"),
                        amount0_in: pick(50, 0),
                        amount1_in: pick(0, 10u128.pow(15) * (k % 5 + 1)),
                        amount0_out: pick(0, 1_000 + k),
                        amount1_out: pick(10u128.pow(14), 0),
                    },
                ));
                data.events.push(event_row(
                    address,
                    at,
                    1,
                    PairEventKind::Sync {
                        reserve0: Amount(1_000_000 - k * 7),
                        reserve1: Amount(10u128.pow(18) + k * 10u128.pow(15)),
                    },
                ));
            }
            at += 7 * MIN;
            k += 1;
        }
    }
    data.events.push(event_row(
        "pair_a",
        D0 + 40 * HOUR,
        2,
        PairEventKind::Burn {
            sender: "creator".into(),
            to: "creator".into(),
            amount0: Amount(10),
            amount1: Amount(10),
        },
    ));
    let snap_at = D0 + 20 * HOUR + 45 * SEC + 123;
    data.snapshots.push(TokenSnapshot {
        token: "tok_pair_b".into(),
        pair: "pair_b".into(),
        block_number: block_of(snap_at),
        bytecode_hash: "0xcode".into(),
        name: "Token B".into(),
        symbol: "TB".into(),
        decimals: Some(18),
        total_supply: Some("1000000000000000000000000".into()),
        owner: None,
        creator: Some("creator".into()),
        reserve_token: Amount(1_000_000),
        reserve_quote: Amount(10u128.pow(18)),
        lp_burned_share_bps: Some(10_000),
        sellable: Sellable::Yes,
        buy_tax_bps: Some(0),
        sell_tax_bps: Some(0),
        method: "eth_call".into(),
        event_time_ms: snap_at,
        available_at_ms: snap_at,
        seq: 0,
    });
    data.gaps.push(Gap {
        source: "bsc".into(),
        table: Table::PairEvents,
        from_ms: GAP_FROM,
        to_ms: GAP_TO,
        from_block: Some(block_of(GAP_FROM)),
        to_block: Some(block_of(GAP_TO) - 1),
        reason: "rpc exhausted".into(),
        event_time_ms: GAP_FROM,
        available_at_ms: GAP_TO,
        seq: block_of(GAP_FROM),
    });
    for hour in 0..48 {
        if hour < ARCHIVE_HOURS {
            data.klines.push(kline_row(hour, KlineSource::Archive));
        }
        if hour >= REST_FROM_HOUR {
            data.klines.push(kline_row(hour, KlineSource::Rest));
        }
    }
    data
}

fn known_by(c: Cursor, t: i64) -> bool {
    c <= Cursor::end_of(t)
}

impl Data {
    fn truncated(&self, t: i64) -> Data {
        let mut d = self.clone();
        d.klines.retain(|r| known_by(r.cursor(), t));
        d.pairs.retain(|r| known_by(r.cursor(), t));
        d.events.retain(|r| known_by(r.cursor(), t));
        d.snapshots.retain(|r| known_by(r.cursor(), t));
        d.gaps.retain(|r| known_by(r.cursor(), t));
        d
    }

    /// Every row after `t` keeps its cursor and key but carries different values.
    fn poisoned(&self, t: i64) -> Data {
        let mut d = self.clone();
        let bad = Amount(123_456_789);
        for k in d.klines.iter_mut().filter(|r| !known_by(r.cursor(), t)) {
            k.close = "garbage".into();
        }
        for p in d.pairs.iter_mut().filter(|r| !known_by(r.cursor(), t)) {
            p.token0 = "garbage".into();
        }
        for e in d.events.iter_mut().filter(|r| !known_by(r.cursor(), t)) {
            e.kind = match &e.kind {
                PairEventKind::Sync { .. } => PairEventKind::Sync {
                    reserve0: bad,
                    reserve1: bad,
                },
                PairEventKind::Swap { sender, to, .. } => PairEventKind::Swap {
                    sender: sender.clone(),
                    to: to.clone(),
                    amount0_in: bad,
                    amount1_in: bad,
                    amount0_out: bad,
                    amount1_out: bad,
                },
                other => other.clone(),
            };
        }
        for s in d.snapshots.iter_mut().filter(|r| !known_by(r.cursor(), t)) {
            s.name = "garbage".into();
        }
        for g in d.gaps.iter_mut().filter(|r| !known_by(r.cursor(), t)) {
            g.from_ms = g.to_ms - DAY;
        }
        d
    }

    fn write(&self, dir: &Path) -> Store {
        let store = Store::open(dir).unwrap();
        store.append(&self.klines).unwrap();
        store.append(&self.pairs).unwrap();
        store.append(&self.events).unwrap();
        store.append(&self.snapshots).unwrap();
        store.append(&self.gaps).unwrap();
        store
    }
}

fn intent(ctx: &Context, p: &PairState, side: Side, reason: String, name: &str) -> OrderIntent {
    OrderIntent {
        side,
        pair: p.pair().pair.clone(),
        token: p.pair().token0.clone(),
        reason,
        strategy: name.into(),
        strategy_version: "1".into(),
        config_hash: "test".into(),
        input_cursor: ctx.cursor(),
        expiry_ms: ctx.now_ms() + MIN,
        max_spend: Amount(10u128.pow(16)),
        min_receive: Amount(1),
        risk_budget: Amount(10u128.pow(16)),
    }
}

/// Honest: on every tick, per tracked pair, buys when it has nothing there and sells
/// a position held for 30 minutes. Each reason prints the whole visible state (context
/// and book), so any change in what it saw changes its decisions.
struct Observer;

impl Strategy for Observer {
    fn name(&self) -> &str {
        "observer"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn on_event(&mut self, ctx: &Context, book: &PositionBook, event: &Event) -> Vec<OrderIntent> {
        let Event::Tick { at_ms } = event else {
            return Vec::new();
        };
        let kline = ctx
            .klines("BNBUSDT", "1h")
            .and_then(|w| w.back())
            .map(|k| k.close.clone());
        ctx.pairs()
            .filter_map(|p| {
                let address = &p.pair().pair;
                let held = book.position(address);
                let pending = book.pending().iter().any(|o| o.intent.pair == *address);
                let side = match held {
                    _ if pending => return None,
                    None => Side::Buy,
                    Some(h) if at_ms - h.opened_cursor.available_at_ms >= 30 * MIN => Side::Sell,
                    Some(_) => return None,
                };
                let reason = format!(
                    "held={held:?} age={} r={:?} swaps={} last={:?} liq={:?} snap={:?} stale={} kline={:?} block={:?} gap={:?}",
                    at_ms - p.pair().available_at_ms,
                    p.reserves(),
                    p.swaps().len(),
                    p.swaps().back().map(|s| &s.kind),
                    p.liquidity(),
                    p.snapshot().map(|s| &s.name),
                    p.is_stale(),
                    kline,
                    ctx.last_block(),
                    ctx.last_gap(Table::PairEvents).map(|g| g.from_ms),
                );
                let mut order = intent(ctx, p, side, reason, "observer");
                if let Some(h) = held {
                    order.max_spend = h.amount;
                }
                Some(order)
            })
            .collect()
    }
}

/// Cheats: built with the whole dataset, it buys when the next Sync, which it has not
/// been shown yet, raises the WBNB reserve.
struct Cheater {
    syncs: Vec<PairEvent>,
}

impl Cheater {
    fn new(store: &Store) -> Self {
        let syncs = store
            .scan::<PairEvent>(Cursor::MAX)
            .unwrap()
            .into_iter()
            .filter(|e| matches!(e.kind, PairEventKind::Sync { .. }))
            .collect();
        Self { syncs }
    }
}

impl Strategy for Cheater {
    fn name(&self) -> &str {
        "cheater"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn on_event(&mut self, ctx: &Context, _: &PositionBook, event: &Event) -> Vec<OrderIntent> {
        if !matches!(event, Event::Tick { .. }) {
            return Vec::new();
        }
        ctx.pairs()
            .map(|p| {
                let future = self
                    .syncs
                    .iter()
                    .find(|s| s.pair == p.pair().pair && s.available_at_ms > ctx.now_ms())
                    .map(|s| s.kind.clone());
                intent(ctx, p, Side::Buy, format!("next={future:?}"), "cheater")
            })
            .collect()
    }
}

type Make = dyn Fn(&Store) -> Box<dyn Strategy>;

/// Everything a run delivered: decisions and fills, both stamped with their cursor.
#[derive(Debug, PartialEq)]
struct Trace {
    decisions: Vec<Decision>,
    fills: Vec<Fill>,
}

fn decide(store: &Store, until_ms: i64, make: &Make) -> Trace {
    let mut feed = ReplayFeed::new(store, D0, until_ms, opts()).unwrap();
    let mut strategy = make(store);
    let report = sim::run(
        &mut feed,
        strategy.as_mut(),
        &mut ApproveAll,
        &sim_config(),
        ctx_config(),
    )
    .unwrap();
    Trace {
        decisions: report.decisions,
        fills: report.fills,
    }
}

fn up_to(trace: &Trace, t: i64) -> Trace {
    Trace {
        decisions: trace
            .decisions
            .iter()
            .filter(|d| known_by(d.cursor, t))
            .cloned()
            .collect(),
        fills: trace
            .fills
            .iter()
            .filter(|f| known_by(f.cursor, t))
            .cloned()
            .collect(),
    }
}

/// Canary 1: decisions up to `t` must not change when the world (store and feed) ends at `t`.
fn truncation_canary(data: &Data, ts: &[i64], make: &Make) -> Result<(), String> {
    let dir = TempDir::new().unwrap();
    let full = data.write(dir.path());
    let reference = decide(&full, END, make);
    for &t in ts {
        let expected = up_to(&reference, t);
        if expected.decisions.is_empty() {
            return Err(format!(
                "no decisions before {t}: the canary would be vacuous"
            ));
        }
        if decide(&full, t, make) != expected {
            return Err(format!(
                "decisions up to {t} change when the feed ends at {t}"
            ));
        }
        let cut = TempDir::new().unwrap();
        if decide(&data.truncated(t).write(cut.path()), t, make) != expected {
            return Err(format!(
                "decisions up to {t} change when the data ends at {t}"
            ));
        }
    }
    Ok(())
}

/// Canary 2: decisions up to `t` must not change when every row after `t` is garbage.
fn poisoning_canary(data: &Data, ts: &[i64], make: &Make) -> Result<(), String> {
    let dir = TempDir::new().unwrap();
    let reference = decide(&data.write(dir.path()), END, make);
    for &t in ts {
        let bad = TempDir::new().unwrap();
        let poisoned = decide(&data.poisoned(t).write(bad.path()), END, make);
        if up_to(&poisoned, t) != up_to(&reference, t) {
            return Err(format!(
                "decisions up to {t} change when rows after {t} are poisoned"
            ));
        }
    }
    Ok(())
}

const CUTS: [i64; 4] = [
    D0 + DAY - 1,
    D0 + DAY,
    GAP_FROM + 30 * MIN,
    D0 + 36 * HOUR + 17 * SEC,
];

fn observer(_: &Store) -> Box<dyn Strategy> {
    Box::new(Observer)
}

fn cheater(store: &Store) -> Box<dyn Strategy> {
    Box::new(Cheater::new(store))
}

fn drain(feed: &mut dyn EventFeed) -> Vec<Event> {
    std::iter::from_fn(|| feed.next())
        .map(Result::unwrap)
        .collect()
}

#[test]
fn lookahead_feed_orders_all_tables_and_ticks_across_chunk_edges() {
    let dir = TempDir::new().unwrap();
    let data = dataset();
    let store = data.write(dir.path());

    let events = drain(&mut ReplayFeed::new(&store, D0, END, opts()).unwrap());
    let odd_chunks = ReplayOptions {
        chunk_ms: 7 * MIN + 13,
        ..opts()
    };
    let rechunked = drain(&mut ReplayFeed::new(&store, D0, END, odd_chunks).unwrap());

    assert!(
        events
            .windows(2)
            .all(|w| w[0].order_key() < w[1].order_key())
    );
    assert_eq!(events, rechunked);
    let ticks: Vec<i64> = events
        .iter()
        .filter_map(|e| match e {
            Event::Tick { at_ms } => Some(*at_ms),
            _ => None,
        })
        .collect();
    assert_eq!(ticks.len() as i64, 2 * DAY / MIN);
    assert_eq!(ticks[0], D0);
    let pos = |pred: &dyn Fn(&Event) -> bool| events.iter().position(pred).unwrap();
    let edge_kline = pos(&|e| matches!(e, Event::Kline(k) if k.available_at_ms == D0 + DAY));
    let edge_tick = pos(&|e| *e == Event::Tick { at_ms: D0 + DAY });
    assert_eq!(
        edge_kline + 1,
        edge_tick,
        "a row known at a tick's ms precedes the tick"
    );
    let rows = events.len() - ticks.len();
    let duplicates = (ARCHIVE_HOURS - REST_FROM_HOUR) as usize;
    let known = data.truncated(END);
    assert_eq!(
        known.klines.len(),
        data.klines.len() - 1,
        "the last bar closes at END"
    );
    assert_eq!(
        rows,
        known.klines.len() - duplicates
            + known.pairs.len()
            + known.events.len()
            + known.snapshots.len()
            + known.gaps.len()
    );
}

#[test]
fn lookahead_feed_delivers_one_kline_per_bar_preferring_archive() {
    let dir = TempDir::new().unwrap();
    let store = dataset().write(dir.path());

    let events = drain(&mut ReplayFeed::new(&store, D0, END, opts()).unwrap());

    let bars: BTreeMap<i64, (KlineSource, String)> = events
        .iter()
        .filter_map(|e| match e {
            Event::Kline(k) => Some((k.open_time_ms, (k.source, k.close.clone()))),
            _ => None,
        })
        .collect();
    let kline_count = events
        .iter()
        .filter(|e| matches!(e, Event::Kline(_)))
        .count();
    // The 48th bar closes at END and becomes knowable only at END + 1.
    assert_eq!(kline_count, 47);
    assert_eq!(bars.len(), 47);
    for hour in 0..47 {
        let (source, close) = &bars[&(D0 + hour * HOUR)];
        let want = if hour < ARCHIVE_HOURS {
            KlineSource::Archive
        } else {
            KlineSource::Rest
        };
        assert_eq!(*source, want, "hour {hour}");
        assert_eq!(*close, kline_row(hour, want).close);
    }
}

#[test]
fn lookahead_feed_bounds_are_inclusive_by_available_at() {
    let dir = TempDir::new().unwrap();
    let store = dataset().write(dir.path());
    let created_b = pair_row("pair_b", D0 + 20 * HOUR).available_at_ms;

    let events = drain(&mut ReplayFeed::new(&store, created_b, created_b, opts()).unwrap());

    assert!(matches!(&events[..], [Event::PairCreated(p)] if p.pair == "pair_b"));
    assert!(
        ReplayFeed::new(
            &store,
            D0,
            END,
            ReplayOptions {
                tick_ms: 0,
                ..opts()
            }
        )
        .is_err()
    );
}

#[test]
fn lookahead_canary_1_truncation_invariance_holds_for_an_honest_strategy() {
    assert_eq!(truncation_canary(&dataset(), &CUTS, &observer), Ok(()));
}

#[test]
fn lookahead_canaries_cover_settled_buys_and_sells() {
    let dir = TempDir::new().unwrap();
    let trace = decide(&dataset().write(dir.path()), END, &observer);
    let settled = |side: Side| {
        trace
            .fills
            .iter()
            .filter(|f| f.intent.side == side && f.outcome == Outcome::Filled)
            .count()
    };

    assert!(settled(Side::Buy) > 10, "{}", settled(Side::Buy));
    assert!(settled(Side::Sell) > 10, "{}", settled(Side::Sell));
    for f in &trace.fills {
        if !matches!(f.outcome, Outcome::Rejected(_)) {
            assert!(
                f.cursor > f.intent.input_cursor,
                "a sent order settles after its decision"
            );
        }
    }
}

#[test]
fn lookahead_canary_2_future_poisoning_holds_for_an_honest_strategy() {
    assert_eq!(poisoning_canary(&dataset(), &CUTS, &observer), Ok(()));
}

#[test]
fn lookahead_canaries_catch_a_cheating_strategy() {
    let data = dataset();

    let truncation = truncation_canary(&data, &CUTS, &cheater);
    let poisoning = poisoning_canary(&data, &CUTS, &cheater);

    let caught = |r: Result<(), String>| r.is_err_and(|e| e.contains(" change when "));
    assert!(caught(truncation), "truncation canary missed the cheater");
    assert!(caught(poisoning), "poisoning canary missed the cheater");
}

#[test]
fn lookahead_canary_3_gap_is_delivered_and_marks_pairs_stale() {
    let dir = TempDir::new().unwrap();
    let store = dataset().write(dir.path());
    let mut feed = ReplayFeed::new(&store, D0, END, opts()).unwrap();
    let mut ctx = Context::new(ctx_config());
    let mut gaps = 0;
    let mut stale_seen = BTreeSet::new();
    let mut cleared = BTreeSet::new();

    while let Some(event) = feed.next() {
        let event = event.unwrap();
        ctx.apply(&event).unwrap();
        match &event {
            Event::Gap(g) => {
                gaps += 1;
                assert_eq!(event.cursor(), Cursor::new(GAP_TO, g.seq));
                assert_eq!(ctx.pairs().count(), 3);
                for p in ctx.pairs() {
                    assert!(p.is_stale(), "{}", p.pair().pair);
                    stale_seen.insert(p.pair().pair.clone());
                }
            }
            Event::PairEvent(e) if gaps == 1 => {
                let p = ctx.pair(&e.pair).unwrap();
                match e.kind {
                    PairEventKind::Sync { .. } => {
                        assert!(!p.is_stale());
                        cleared.insert(e.pair.clone());
                    }
                    _ => assert_eq!(p.is_stale(), !cleared.contains(&e.pair)),
                }
            }
            _ => {}
        }
    }

    assert_eq!(gaps, 1);
    assert_eq!(stale_seen.len(), 3);
    assert_eq!(cleared, stale_seen);
}

#[test]
fn lookahead_boundary_core_has_no_deps_and_sim_no_network_crates() {
    let version = Command::new(env!("CARGO")).arg("-vV").output().unwrap();
    let host = String::from_utf8(version.stdout)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("host: ").map(str::to_owned))
        .unwrap();
    // The host filter keeps `--offline` from needing crates only other platforms use.
    let out = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--offline"])
        .args(["--filter-platform", &host, "--manifest-path"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let names: BTreeMap<&str, &str> = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p["name"].as_str().unwrap()))
        .collect();
    let id_of = |name: &str| *names.iter().find(|(_, n)| **n == name).unwrap().0;
    // Non-dev edges only: dev-dependencies never reach the compiled crate.
    let edges: BTreeMap<&str, Vec<&str>> = meta["resolve"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            let deps = n["deps"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|d| {
                    d["dep_kinds"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|k| k["kind"].as_str() != Some("dev"))
                })
                .map(|d| d["pkg"].as_str().unwrap())
                .collect();
            (n["id"].as_str().unwrap(), deps)
        })
        .collect();
    let closure = |root: &str| {
        let mut seen = BTreeSet::new();
        let mut todo = vec![id_of(root)];
        while let Some(id) = todo.pop() {
            for dep in &edges[id] {
                if seen.insert(names[dep]) {
                    todo.push(dep);
                }
            }
        }
        seen
    };
    let network = ["reqwest", "tokio", "hyper", "ureq"];

    assert!(closure("bot-core").is_empty(), "{:?}", closure("bot-core"));
    let sim = closure("sim");
    assert!(network.iter().all(|n| !sim.contains(n)), "{sim:?}");
    assert!(
        closure("collect").contains("reqwest"),
        "the check must see network crates"
    );
}
