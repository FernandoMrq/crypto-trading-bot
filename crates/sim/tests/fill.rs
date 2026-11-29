#![allow(clippy::unwrap_used)]

use std::collections::VecDeque;

use bot_core::{
    Amount, Context, ContextConfig, Cursor, Event, EventFeed, FeedError, OrderIntent, Pair,
    PairEvent, PairEventKind, PositionBook, Sellable, Side, Strategy, TokenSnapshot,
};
use sim::{ApproveAll, Fill, GasOp, Outcome, Report, SimConfig, after_tax, amount_out};

const B0: u64 = 50_000_000;
const T0_MS: i64 = 1_800_000_000_000;
const WBNB: u128 = 1_000_000_000_000_000_000;

/// One block per second; block `b` is knowable at the end of its second.
fn ms(block: u64) -> i64 {
    T0_MS + (block - B0) as i64 * 1000
}

fn config() -> SimConfig {
    SimConfig {
        block_ms: 1000,
        min_sell_evidence: 1,
        ..SimConfig::from_toml(include_str!("../../../config/sim.toml")).unwrap()
    }
}

fn pair_event(block: u64, log_index: u64, kind: PairEventKind) -> Event {
    Event::PairEvent(PairEvent {
        pair: "pair".into(),
        kind,
        block_number: block,
        block_hash: format!("0x{block:x}"),
        tx_hash: format!("tx{block}_{log_index}"),
        tx_index: 0,
        log_index,
        event_time_ms: ms(block),
        available_at_ms: ms(block) + 999,
        seq: (block << 20) | log_index,
    })
}

/// `(token reserve, wbnb reserve)`; token0 is the token, token1 is WBNB.
fn sync(block: u64, log_index: u64, (tok, wbnb): (u128, u128)) -> Event {
    pair_event(
        block,
        log_index,
        PairEventKind::Sync {
            reserve0: Amount(tok),
            reserve1: Amount(wbnb),
        },
    )
}

fn sell_by(block: u64, who: &str) -> Event {
    pair_event(
        block,
        2,
        PairEventKind::Swap {
            sender: "router".into(),
            to: who.into(),
            amount0_in: Amount(1_000),
            amount1_in: Amount(0),
            amount0_out: Amount(0),
            amount1_out: Amount(1),
        },
    )
}

fn snapshot(block: u64, sellable: Sellable, buy: u32, sell: u32, method: &str) -> Event {
    Event::Snapshot(TokenSnapshot {
        token: "tok".into(),
        pair: "pair".into(),
        block_number: block,
        bytecode_hash: "0xcode".into(),
        name: "Tok".into(),
        symbol: "TOK".into(),
        decimals: Some(18),
        total_supply: None,
        owner: None,
        creator: Some("creator".into()),
        reserve_token: Amount(0),
        reserve_quote: Amount(0),
        lp_burned_share_bps: None,
        sellable,
        buy_tax_bps: Some(buy),
        sell_tax_bps: Some(sell),
        method: method.into(),
        event_time_ms: ms(block) + 500,
        available_at_ms: ms(block) + 500,
        seq: 0,
    })
}

/// The pair at `B0` and one `Sync` per block up to `last` with `reserves(block)`.
fn chain(last: u64, reserves: impl Fn(u64) -> (u128, u128)) -> Vec<Event> {
    let mut events = vec![Event::PairCreated(Pair {
        pair: "pair".into(),
        token0: "tok".into(),
        token1: "wbnb".into(),
        factory: "factory".into(),
        block_number: B0,
        block_hash: format!("0x{B0:x}"),
        tx_hash: "create".into(),
        log_index: 0,
        event_time_ms: ms(B0),
        available_at_ms: ms(B0) + 999,
        seq: B0 << 20,
    })];
    events.extend((B0..=last).map(|b| sync(b, 1, reserves(b))));
    events
}

const FLAT: (u128, u128) = (1_000_000 * WBNB, 1_000 * WBNB);

struct VecFeed(VecDeque<Event>);

impl EventFeed for VecFeed {
    fn next(&mut self) -> Option<Result<Event, FeedError>> {
        self.0.pop_front().map(Ok)
    }
}

/// Places each order on a tick at the end of its decision block's second, so the
/// decision block is exactly that block. Logs `(cursor, positions, pending)` per event.
struct Script {
    orders: Vec<(u64, Side, u128, u128)>,
    log: Vec<(Cursor, usize, usize)>,
}

impl Strategy for Script {
    fn name(&self) -> &str {
        "script"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn on_event(&mut self, ctx: &Context, book: &PositionBook, event: &Event) -> Vec<OrderIntent> {
        self.log
            .push((ctx.cursor(), book.positions().count(), book.pending().len()));
        let Event::Tick { at_ms } = event else {
            return Vec::new();
        };
        self.orders
            .iter()
            .filter(|(b, ..)| ms(*b) + 999 == *at_ms)
            .map(|&(_, side, spend, min)| OrderIntent {
                side,
                pair: "pair".into(),
                token: "tok".into(),
                reason: "script".into(),
                strategy: "script".into(),
                strategy_version: "1".into(),
                config_hash: "test".into(),
                input_cursor: ctx.cursor(),
                expiry_ms: i64::MAX,
                max_spend: Amount(spend),
                min_receive: Amount(min),
                risk_budget: Amount(spend),
            })
            .collect()
    }
}

fn simulate(
    mut events: Vec<Event>,
    orders: &[(u64, Side, u128, u128)],
    cfg: &SimConfig,
) -> (Report, Script) {
    events.extend(orders.iter().map(|(b, ..)| Event::Tick {
        at_ms: ms(*b) + 999,
    }));
    events.sort_by_cached_key(Event::order_key);
    events.dedup();
    let mut script = Script {
        orders: orders.to_vec(),
        log: Vec::new(),
    };
    let report = sim::run(
        &mut VecFeed(events.into()),
        &mut script,
        &mut ApproveAll,
        cfg,
        ContextConfig::default(),
    )
    .unwrap();
    (report, script)
}

fn sent(report: &Report) -> Vec<&Fill> {
    report
        .fills
        .iter()
        .filter(|f| !matches!(f.outcome, Outcome::Rejected(_)))
        .collect()
}

fn buy_out(spend: u128, (tok, wbnb): (u128, u128), tax_bps: u32) -> Amount {
    after_tax(
        amount_out(Amount(spend), Amount(wbnb), Amount(tok)).unwrap(),
        tax_bps,
    )
    .unwrap()
}

// --- reproduction ------------------------------------------------------------------

const TOPIC_SYNC: &str = "0x1c411e9a96e071241c2f21f7726b17ae89e3cab4c78be50e062b03a9fffbbad1";
const TOPIC_SWAP: &str = "0xd78ad95fa46c994b6551d0da85fc275fe613ce37657fb8d5e3d130840159d822";

fn words(log: &serde_json::Value) -> Vec<Amount> {
    let hex = log["data"].as_str().unwrap().trim_start_matches("0x");
    hex.as_bytes()
        .chunks(64)
        .map(|w| {
            let w = std::str::from_utf8(w).unwrap();
            assert!(w[..32].bytes().all(|c| c == b'0'), "word above u128");
            Amount(u128::from_str_radix(&w[32..], 16).unwrap())
        })
        .collect()
}

#[test]
fn fill_reproduces_real_swaps_exactly_to_the_wei() {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../collect/tests/fixtures/bsc/canary_logs.json"
    ))
    .unwrap();
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    let logs = doc["result"].as_array().unwrap();
    // A V2 swap emits its own Sync (post-swap reserves) right before the Swap, so the
    // reserves it traded against are those of the Sync before that one.
    let mut before = None;
    let mut after = None;
    let (mut reproduced, mut skipped, mut mismatches) = (0, 0, Vec::new());

    for log in logs {
        let topic = log["topics"][0].as_str().unwrap();
        let w = words(log);
        if topic == TOPIC_SYNC {
            before = after;
            after = Some((w[0], w[1]));
        } else if topic == TOPIC_SWAP {
            let Some((r0, r1)) = before else {
                skipped += 1;
                continue;
            };
            let (a0_in, a1_in, a0_out, a1_out) = (w[0], w[1], w[2], w[3]);
            let (expected, actual) = if a0_in.0 > 0 {
                (amount_out(a0_in, r0, r1).unwrap(), a1_out)
            } else {
                (amount_out(a1_in, r1, r0).unwrap(), a0_out)
            };
            let post = (
                Amount(r0.0 + a0_in.0 - a0_out.0),
                Amount(r1.0 + a1_in.0 - a1_out.0),
            );
            if expected == actual && Some(post) == after {
                reproduced += 1;
            } else {
                mismatches.push((log["logIndex"].clone(), expected, actual));
            }
        }
    }

    assert_eq!(mismatches, Vec::new());
    assert_eq!(skipped, 1, "only the first swap lacks its preceding Sync");
    assert!(reproduced >= 5, "{reproduced}");
}

// --- pricing ----------------------------------------------------------------------

/// Token price in WBNB rises every block.
fn rising(block: u64) -> (u128, u128) {
    let k = u128::from(block - B0);
    (
        1_000_000 * WBNB - k * 1_000 * WBNB,
        1_000 * WBNB + k * 10 * WBNB,
    )
}

#[test]
fn fill_latency_sweep_gives_monotonically_worse_buys_on_a_rising_market() {
    let mut outs = Vec::new();

    for latency in [2, 4, 8, 20] {
        let cfg = SimConfig {
            latency_blocks: latency,
            ..config()
        };
        let (report, _) = simulate(
            chain(B0 + 40, rising),
            &[(B0 + 5, Side::Buy, WBNB, 1)],
            &cfg,
        );
        let fill = sent(&report)[0].clone();
        assert_eq!(fill.outcome, Outcome::Filled);
        assert_eq!(fill.executed_block, Some(B0 + 5 + latency));
        assert_eq!(
            fill.amount_out,
            buy_out(WBNB, rising(B0 + 5 + latency), 1000)
        );
        outs.push(fill.amount_out);
    }

    assert!(outs.windows(2).all(|w| w[0] > w[1]), "{outs:?}");
}

#[test]
fn fill_prices_at_the_worse_of_execution_block_start_and_end() {
    let exec = B0 + 9;
    let start = FLAT;
    let worst_middle = (500_000 * WBNB, 2_000 * WBNB);
    for (end, expect_end) in [
        ((990_000 * WBNB, 1_010 * WBNB), true),
        ((1_010_000 * WBNB, 990 * WBNB), false),
    ] {
        let mut events = chain(B0 + 20, |b| if b < exec { start } else { end });
        events.retain(|e| e.cursor() != sync(exec, 1, end).cursor());
        events.extend([sync(exec, 1, worst_middle), sync(exec, 3, end)]);

        let (report, _) = simulate(events, &[(B0 + 5, Side::Buy, WBNB, 1)], &config());

        let fill = sent(&report)[0];
        assert_eq!(fill.executed_block, Some(exec));
        let want = if expect_end { end } else { start };
        assert_eq!(fill.amount_out, buy_out(WBNB, want, 1000));
        assert!(fill.amount_out < buy_out(WBNB, if expect_end { start } else { end }, 1000));
    }
}

// --- costs and failures -----------------------------------------------------------

#[test]
fn fill_slippage_and_expiry_pay_gas_open_nothing_and_approval_is_charged_once() {
    let cfg = config();
    let buy = cfg.gas_wei(GasOp::Buy);
    let approve = cfg.gas_wei(GasOp::Approve);
    let orders = [
        (B0 + 2, Side::Buy, WBNB, u128::MAX),
        (B0 + 10, Side::Buy, WBNB, 1),
        (B0 + 20, Side::Buy, WBNB, 1),
    ];

    let (report, _) = simulate(chain(B0 + 40, |_| FLAT), &orders, &cfg);

    let fills = sent(&report);
    assert_eq!(fills.len(), 3);
    assert_eq!(fills[0].outcome, Outcome::FailedSlippage);
    assert_eq!((fills[0].gas_wei, fills[0].amount_out), (buy, Amount::ZERO));
    assert_eq!(fills[1].outcome, Outcome::Filled);
    assert_eq!(fills[1].gas_wei, Amount(buy.0 + approve.0));
    assert_eq!(
        (fills[2].outcome.clone(), fills[2].gas_wei),
        (Outcome::Filled, buy)
    );
    let held = report.book.position("pair").unwrap();
    assert_eq!(
        held.amount,
        Amount(fills[1].amount_out.0 + fills[2].amount_out.0)
    );
    assert_eq!(held.opened_block, B0 + 14);

    let only_failed = simulate(chain(B0 + 40, |_| FLAT), &orders[..1], &cfg).0;
    assert!(only_failed.book.positions().next().is_none());
}

#[test]
fn fill_expired_intent_pays_gas() {
    let mut events = chain(B0 + 20, |_| FLAT);
    events.push(Event::Tick {
        at_ms: ms(B0 + 2) + 999,
    });
    events.sort_by_cached_key(Event::order_key);
    struct Hasty;
    impl Strategy for Hasty {
        fn name(&self) -> &str {
            "hasty"
        }
        fn version(&self) -> &str {
            "1"
        }
        fn on_event(&mut self, ctx: &Context, _: &PositionBook, event: &Event) -> Vec<OrderIntent> {
            if !matches!(event, Event::Tick { .. }) {
                return Vec::new();
            }
            vec![OrderIntent {
                side: Side::Buy,
                pair: "pair".into(),
                token: "tok".into(),
                reason: "r".into(),
                strategy: "hasty".into(),
                strategy_version: "1".into(),
                config_hash: "c".into(),
                input_cursor: ctx.cursor(),
                expiry_ms: ctx.now_ms() + 1_000,
                max_spend: Amount(WBNB),
                min_receive: Amount(1),
                risk_budget: Amount(WBNB),
            }]
        }
    }
    let cfg = config();

    let report = sim::run(
        &mut VecFeed(events.into()),
        &mut Hasty,
        &mut ApproveAll,
        &cfg,
        ContextConfig::default(),
    )
    .unwrap();

    assert_eq!(report.fills[0].outcome, Outcome::Expired);
    assert_eq!(report.fills[0].gas_wei, cfg.gas_wei(GasOp::Buy));
    assert!(report.book.positions().next().is_none());
}

#[test]
fn fill_applies_measured_buy_and_sell_tax_and_the_default_otherwise() {
    let cfg = config();
    let orders = [
        (B0 + 5, Side::Buy, WBNB, 1),
        (B0 + 20, Side::Sell, u128::MAX, 1),
    ];
    let mut events = chain(B0 + 60, |_| FLAT);
    events.extend([
        snapshot(B0 + 1, Sellable::Yes, 500, 700, "simulate_v1"),
        sell_by(B0 + 22, "trader"),
    ]);

    let (report, _) = simulate(events, &orders, &cfg);

    let fills = sent(&report);
    assert_eq!((fills[0].tax_bps_used, fills[1].tax_bps_used), (500, 700));
    assert_eq!(fills[0].amount_out, buy_out(WBNB, FLAT, 500));
    let net = after_tax(fills[0].amount_out, 700).unwrap();
    assert_eq!(fills[1].outcome, Outcome::Filled);
    assert_eq!(
        fills[1].amount_out,
        amount_out(net, Amount(FLAT.0), Amount(FLAT.1)).unwrap()
    );
    assert!(report.book.position("pair").is_none());

    let mut guessed = chain(B0 + 60, |_| FLAT);
    guessed.push(snapshot(B0 + 1, Sellable::Unknown, 0, 0, "observed"));
    let (report, _) = simulate(guessed, &orders[..1], &cfg);
    assert_eq!(sent(&report)[0].tax_bps_used, cfg.unknown_tax_bps);
}

// --- exits ------------------------------------------------------------------------

fn sell_outcome(extra: Vec<Event>, reserves: impl Fn(u64) -> (u128, u128)) -> (Fill, Report) {
    let orders = [
        (B0 + 5, Side::Buy, WBNB, 1),
        (B0 + 20, Side::Sell, u128::MAX, 1),
    ];
    let mut events = chain(B0 + 60, reserves);
    events.extend(extra);
    let (report, _) = simulate(events, &orders, &config());
    let fill = sent(&report)[1].clone();
    (fill, report)
}

#[test]
fn fill_rug_settles_the_sell_at_zero() {
    let drained = |b: u64| {
        if b < B0 + 22 {
            FLAT
        } else {
            (FLAT.0, WBNB / 100)
        }
    };

    let (fill, report) = sell_outcome(vec![sell_by(B0 + 23, "trader")], drained);

    assert_eq!(fill.outcome, Outcome::Rugged);
    assert_eq!(fill.amount_out, Amount::ZERO);
    assert_eq!(fill.gas_wei, config().gas_wei(GasOp::Sell));
    assert!(report.book.position("pair").is_none());
}

#[test]
fn fill_sell_without_evidence_of_sellability_is_worth_zero() {
    let cases = [
        (vec![], Outcome::Unsellable),
        (
            vec![
                sell_by(B0 + 22, "creator"),
                snapshot(B0 + 1, Sellable::Unknown, 0, 0, "x"),
            ],
            Outcome::Unsellable,
        ),
        (
            vec![
                sell_by(B0 + 22, "trader"),
                snapshot(B0 + 21, Sellable::No, 0, 0, "simulate_v1"),
            ],
            Outcome::Unsellable,
        ),
        (vec![sell_by(B0 + 4, "trader")], Outcome::Unsellable),
        (vec![sell_by(B0 + 44, "trader")], Outcome::Filled),
        (vec![sell_by(B0 + 45, "trader")], Outcome::Unsellable),
    ];

    for (i, (extra, want)) in cases.into_iter().enumerate() {
        let (fill, report) = sell_outcome(extra, |_| FLAT);

        assert_eq!(fill.outcome, want, "case {i}");
        assert!(report.book.position("pair").is_none(), "case {i}");
        if want == Outcome::Unsellable {
            assert_eq!(fill.amount_out, Amount::ZERO);
        }
    }
}

// --- delivery ---------------------------------------------------------------------

#[test]
fn fill_position_appears_only_after_its_settlement_is_delivered() {
    let (report, script) = simulate(
        chain(B0 + 20, |_| FLAT),
        &[(B0 + 5, Side::Buy, WBNB, 1)],
        &config(),
    );

    let fill = sent(&report)[0];
    let settled_at = sync(B0 + 10, 1, FLAT).cursor();
    assert_eq!(fill.executed_block, Some(B0 + 9));
    assert_eq!(
        fill.cursor, settled_at,
        "first event of the block after execution"
    );
    let decided = Cursor::end_of(ms(B0 + 5) + 999);
    for &(cursor, positions, pending) in &script.log {
        let state = (positions, pending);
        if cursor <= decided {
            assert_eq!(state, (0, 0), "{cursor:?}");
        } else if cursor < settled_at {
            assert_eq!(state, (0, 1), "{cursor:?}");
        } else {
            assert_eq!(state, (1, 0), "{cursor:?}");
        }
    }
}
