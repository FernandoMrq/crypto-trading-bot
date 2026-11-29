#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use bot_core::{
    Amount, Context, ContextConfig, Cursor, EntryGate, EntrySignal, Event, Kline, KlineSource,
    OrderIntent, Pair, PairEvent, PairEventKind, PositionBook, Sellable, Side, Strategy,
    TokenSnapshot, after_tax, amount_out,
};
use strategies::{
    ExitConfig, ExitInput, ExitReason, Filters, KlineMomentum, KlineMomentumConfig, NewPair,
    NewPairConfig, NoTrade, OrderConfig, config_hash,
};

const WBNB: &str = "0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c";
const T0: i64 = 1_800_000_000_000;
const SEC: i64 = 1000;
const BNB: u128 = 1_000_000_000_000_000_000;
/// 1,000,000 tokens against 1,000 BNB.
const TOKENS: u128 = 1_000_000 * BNB;
const QUOTE: u128 = 1_000 * BNB;

fn order() -> OrderConfig {
    OrderConfig {
        quote_token: WBNB.into(),
        max_spend_wei: BNB / 100,
        slippage_bps: 1500,
        expiry_ms: 30_000,
        unknown_tax_bps: 1000,
        tax_method: "simulate_v1".into(),
    }
}

fn exits() -> ExitConfig {
    ExitConfig {
        take_profit_bps: 5000,
        stop_loss_bps: 3000,
        max_hold_ms: 1_800_000,
        liquidity_drop_bps: 5000,
        retry_ms: 30_000,
    }
}

fn new_pair_config() -> NewPairConfig {
    NewPairConfig {
        order: order(),
        exits: exits(),
        min_age_ms: 120_000,
        max_age_ms: 600_000,
        max_data_age_ms: 15_000,
    }
}

fn filters() -> Filters {
    Filters {
        min_quote_liquidity_wei: 2 * BNB,
        max_tax_bps: 500,
        min_lp_burned_share_bps: 5000,
        min_observed_sells: 3,
    }
}

fn created(pair: &str, quote: &str, at: i64) -> Event {
    Event::PairCreated(Pair {
        pair: pair.into(),
        token0: format!("tok_{pair}"),
        token1: quote.into(),
        factory: "factory".into(),
        block_number: 100,
        block_hash: "0x64".into(),
        tx_hash: format!("create_{pair}"),
        log_index: 0,
        event_time_ms: at,
        available_at_ms: at,
        seq: 1,
    })
}

fn pair_event(pair: &str, at: i64, seq: u64, kind: PairEventKind) -> Event {
    Event::PairEvent(PairEvent {
        pair: pair.into(),
        kind,
        block_number: 100 + seq,
        block_hash: format!("0x{at}_{seq}"),
        tx_hash: format!("tx_{at}_{seq}"),
        tx_index: 0,
        log_index: seq,
        event_time_ms: at,
        available_at_ms: at,
        seq,
    })
}

fn sync(pair: &str, at: i64, token: u128, quote: u128) -> Event {
    pair_event(
        pair,
        at,
        10,
        PairEventKind::Sync {
            reserve0: Amount(token),
            reserve1: Amount(quote),
        },
    )
}

fn sell_swap(pair: &str, at: i64, seq: u64, who: &str) -> Event {
    pair_event(
        pair,
        at,
        seq,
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

struct Snap {
    sellable: Sellable,
    tax: Option<u32>,
    burned: Option<u32>,
    method: &'static str,
}

fn snapshot(pair: &str, at: i64, s: Snap) -> Event {
    Event::Snapshot(TokenSnapshot {
        token: format!("tok_{pair}"),
        pair: pair.into(),
        block_number: 100,
        bytecode_hash: "0xcode".into(),
        name: "Tok".into(),
        symbol: "TOK".into(),
        decimals: Some(18),
        total_supply: None,
        owner: None,
        creator: Some("creator".into()),
        reserve_token: Amount(0),
        reserve_quote: Amount(0),
        lp_burned_share_bps: s.burned,
        sellable: s.sellable,
        buy_tax_bps: s.tax,
        sell_tax_bps: s.tax,
        method: s.method.into(),
        event_time_ms: at,
        available_at_ms: at,
        seq: 0,
    })
}

fn good_snapshot(pair: &str, at: i64) -> Event {
    snapshot(
        pair,
        at,
        Snap {
            sellable: Sellable::Yes,
            tax: Some(200),
            burned: Some(10_000),
            method: "simulate_v1",
        },
    )
}

fn tick(at: i64) -> Event {
    Event::Tick { at_ms: at }
}

/// A strategy, the context it sees and the book it is handed.
struct Harness<S> {
    strategy: S,
    ctx: Context,
    book: PositionBook,
}

impl<S: Strategy> Harness<S> {
    fn new(strategy: S) -> Self {
        Self {
            strategy,
            ctx: Context::new(ContextConfig::default()),
            book: PositionBook::default(),
        }
    }

    fn feed(&mut self, event: Event) -> Vec<OrderIntent> {
        self.ctx.apply(&event).unwrap();
        self.strategy.on_event(&self.ctx, &self.book, &event)
    }

    /// Delivers `events` in the feed's total order.
    fn feed_all(&mut self, events: impl IntoIterator<Item = Event>) -> Vec<(i64, OrderIntent)> {
        let mut events: Vec<Event> = events.into_iter().collect();
        events.sort_by_cached_key(Event::order_key);
        let mut out = Vec::new();
        for e in events {
            let at = e.cursor().available_at_ms;
            out.extend(self.feed(e).into_iter().map(|i| (at, i)));
        }
        out
    }
}

/// A pair created at `T0` with fresh reserves before the tick at `T0 + 120 s`.
fn pair_stream(pair: &str, quote: &str) -> Vec<Event> {
    vec![
        created(pair, quote, T0),
        sync(pair, T0 + 5 * SEC, TOKENS, QUOTE),
        tick(T0 + 60 * SEC),
        sync(pair, T0 + 115 * SEC, TOKENS, QUOTE),
        tick(T0 + 120 * SEC),
        tick(T0 + 123 * SEC),
    ]
}

fn expected_buy_floor(tax_bps: u32) -> Amount {
    let out = amount_out(Amount(BNB / 100), Amount(QUOTE), Amount(TOKENS)).unwrap();
    after_tax(out, tax_bps)
        .unwrap()
        .mul_div(8500, 10_000)
        .unwrap()
}

#[test]
fn no_trade_never_trades() {
    let mut h = Harness::new(NoTrade::new());
    let mut events = pair_stream("p", WBNB);
    events.push(good_snapshot("p", T0 + 30 * SEC));

    assert!(h.feed_all(events).is_empty());
    assert_eq!(h.strategy.name(), "no_trade");
}

#[test]
fn buy_every_new_pair_buys_once_at_min_age_with_a_capped_floor() {
    let mut h = Harness::new(NewPair::buy_every(new_pair_config()));
    let got = h.feed_all(pair_stream("p", WBNB));

    assert_eq!(got.len(), 1, "{got:?}");
    let (at, i) = &got[0];
    assert_eq!(*at, T0 + 120 * SEC);
    assert_eq!(
        (i.side, i.pair.as_str(), i.token.as_str()),
        (Side::Buy, "p", "tok_p")
    );
    assert_eq!(i.max_spend, Amount(BNB / 100));
    assert_eq!(i.risk_budget, i.max_spend);
    // Unmeasured tax counts as the unknown 1000 bps.
    assert_eq!(i.min_receive, expected_buy_floor(1000));
    assert_eq!(i.expiry_ms, T0 + 150 * SEC);
    assert_eq!(i.input_cursor, Cursor::end_of(T0 + 120 * SEC));
    assert_eq!(
        (i.strategy.as_str(), i.strategy_version.as_str()),
        ("buy_every_new_pair", "1")
    );
    assert_eq!(i.config_hash, h.strategy.config_hash());
}

#[test]
fn buy_every_new_pair_skips_other_quotes_stale_reserves_and_old_pairs() {
    // Not against WBNB.
    let mut h = Harness::new(NewPair::buy_every(new_pair_config()));
    assert!(h.feed_all(pair_stream("usdt", "0xusdt")).is_empty());

    // Latest Sync 100 s old at the first eligible tick; the next fresh one is past max age.
    let mut h = Harness::new(NewPair::buy_every(new_pair_config()));
    let stale = [
        created("p", WBNB, T0),
        sync("p", T0 + 20 * SEC, TOKENS, QUOTE),
        tick(T0 + 120 * SEC),
        tick(T0 + 700 * SEC),
        sync("p", T0 + 701 * SEC, TOKENS, QUOTE),
        tick(T0 + 702 * SEC),
    ];
    assert!(h.feed_all(stale).is_empty());

    // Fresh a bit later, still inside the window: bought on that tick.
    let mut h = Harness::new(NewPair::buy_every(new_pair_config()));
    let late = [
        created("p", WBNB, T0),
        sync("p", T0 + 20 * SEC, TOKENS, QUOTE),
        tick(T0 + 120 * SEC),
        sync("p", T0 + 300 * SEC, TOKENS, QUOTE),
        tick(T0 + 303 * SEC),
    ];
    let got = h.feed_all(late);
    assert_eq!(
        got.iter().map(|(at, _)| *at).collect::<Vec<_>>(),
        [T0 + 303 * SEC]
    );
}

#[test]
fn filtered_new_pair_rejects_unknown_sellability_without_observed_sells() {
    let mut h = Harness::new(NewPair::filtered(new_pair_config(), filters()));
    let mut events = vec![
        created("p", WBNB, T0),
        snapshot(
            "p",
            T0 + SEC,
            Snap {
                sellable: Sellable::Unknown,
                tax: Some(200),
                burned: Some(10_000),
                method: "simulate_v1",
            },
        ),
    ];
    events.extend(pair_stream("p", WBNB).into_iter().skip(1));
    // Two sells by others are one short of the three required.
    events.insert(2, sell_swap("p", T0 + 10 * SEC, 20, "a"));
    events.insert(3, sell_swap("p", T0 + 11 * SEC, 21, "b"));

    assert!(h.feed_all(events).is_empty());
}

#[test]
fn filtered_new_pair_buys_on_observed_sells_without_a_yes_snapshot() {
    let mut h = Harness::new(NewPair::filtered(new_pair_config(), filters()));
    let mut events = vec![
        created("p", WBNB, T0),
        snapshot(
            "p",
            T0 + SEC,
            Snap {
                sellable: Sellable::Unknown,
                tax: Some(200),
                burned: Some(10_000),
                method: "simulate_v1",
            },
        ),
    ];
    for (n, who) in ["a", "b", "c"].into_iter().enumerate() {
        events.push(sell_swap(
            "p",
            T0 + (10 + n as i64) * SEC,
            20 + n as u64,
            who,
        ));
    }
    events.extend(pair_stream("p", WBNB).into_iter().skip(1));

    let got = h.feed_all(events);

    assert_eq!(got.len(), 1);
    // Measured tax 200 bps replaces the unknown default in the floor.
    assert_eq!(got[0].1.min_receive, expected_buy_floor(200));
    assert_eq!(got[0].1.strategy, "filtered_new_pair");
}

#[test]
fn filtered_new_pair_enforces_each_threshold_inclusively() {
    let run = |quote: u128, tax: Option<u32>, burned: Option<u32>, method: &'static str| {
        let mut h = Harness::new(NewPair::filtered(new_pair_config(), filters()));
        let events = [
            created("p", WBNB, T0),
            snapshot(
                "p",
                T0 + SEC,
                Snap {
                    sellable: Sellable::Yes,
                    tax,
                    burned,
                    method,
                },
            ),
            sync("p", T0 + 115 * SEC, TOKENS, quote),
            tick(T0 + 120 * SEC),
        ];
        h.feed_all(events).len()
    };
    let ok = |q, t, b| run(q, t, b, "simulate_v1");

    assert_eq!(ok(2 * BNB, Some(500), Some(5000)), 1, "all at the limit");
    assert_eq!(ok(2 * BNB - 1, Some(500), Some(5000)), 0, "liquidity");
    assert_eq!(ok(2 * BNB, Some(501), Some(5000)), 0, "tax");
    assert_eq!(ok(2 * BNB, None, Some(5000)), 0, "unmeasured tax");
    assert_eq!(
        run(2 * BNB, Some(0), Some(5000), "other"),
        0,
        "tax of another method"
    );
    assert_eq!(ok(2 * BNB, Some(500), Some(4999)), 0, "burned share");
    assert_eq!(ok(2 * BNB, Some(500), None), 0, "unknown burned share");
}

#[test]
fn exit_rules_fire_exactly_at_their_thresholds() {
    let cfg = exits();
    // Value of 1e19 tokens in the pool below, close to 0.01 BNB less the fee.
    let amount = Amount(10 * BNB);
    let value = amount_out(amount, Amount(TOKENS), Amount(QUOTE)).unwrap().0;
    let input = |cost: u128, entry_quote: u128, held_ms: i64| ExitInput {
        amount,
        cost: Amount(cost),
        token_reserve: Amount(TOKENS),
        quote_reserve: Amount(QUOTE),
        entry_quote_reserve: Amount(entry_quote),
        held_ms,
    };
    let check = |cost, entry_quote, held| cfg.check(&input(cost, entry_quote, held));

    // Take profit: value >= cost * 1.5, i.e. cost <= value / 1.5.
    let tp_cost = value * 10_000 / 15_000;
    assert_eq!(check(tp_cost, QUOTE, 0), Some(ExitReason::TakeProfit));
    assert_eq!(check(tp_cost + 1, QUOTE, 0), None);
    // Stop loss: value <= cost * 0.7, i.e. cost >= value / 0.7.
    let sl_cost = value * 10_000 / 7_000 + 1;
    assert_eq!(check(sl_cost, QUOTE, 0), Some(ExitReason::StopLoss));
    assert_eq!(check(sl_cost - 2, QUOTE, 0), None);
    // Time limit.
    let flat = value;
    assert_eq!(check(flat, QUOTE, 1_799_999), None);
    assert_eq!(check(flat, QUOTE, 1_800_000), Some(ExitReason::TimeLimit));
    // Liquidity drop: quote reserve at most half of the entry level.
    assert_eq!(check(flat, 2 * QUOTE, 0), Some(ExitReason::LiquidityDrop));
    assert_eq!(check(flat, 2 * QUOTE - 1, 0), None);
    // A draining pool outranks a stop that fires with it, and the stop outranks the clock.
    assert_eq!(
        check(sl_cost, 2 * QUOTE, 9_999_999),
        Some(ExitReason::LiquidityDrop)
    );
    assert_eq!(check(sl_cost, QUOTE, 9_999_999), Some(ExitReason::StopLoss));
}

fn held(book: &mut PositionBook, cost: u128) {
    book.add_fill(
        "p",
        "tok_p",
        Amount(10 * BNB),
        Amount(cost),
        100,
        Cursor::new(T0, 0),
    );
}

#[test]
fn a_held_position_emits_one_sell_when_an_exit_fires_and_waits_to_repeat() {
    let mut h = Harness::new(NewPair::buy_every(new_pair_config()));
    h.feed_all([
        created("p", WBNB, T0),
        sync("p", T0 + 5 * SEC, TOKENS, QUOTE),
    ]);
    // The 1e19 tokens are worth about 0.00997 BNB: bought for 0.006, +66%.
    held(&mut h.book, 6_000_000_000_000_000);

    assert!(h.feed(tick(T0 + 6 * SEC)).len() == 1);
    let again = h.feed(tick(T0 + 20 * SEC));
    assert!(again.is_empty(), "inside the retry wait: {again:?}");
    let later = h.feed(tick(T0 + 40 * SEC));

    assert_eq!(later.len(), 1);
    let sell = &later[0];
    assert_eq!(
        (sell.side, sell.reason.as_str()),
        (Side::Sell, "exit:take_profit")
    );
    assert_eq!(sell.max_spend, Amount(10 * BNB));
    // 1000 bps unmeasured tax and the 1500 bps cap on the reserves' promise.
    let net = after_tax(Amount(10 * BNB), 1000).unwrap();
    let promised = amount_out(net, Amount(TOKENS), Amount(QUOTE)).unwrap();
    assert_eq!(sell.min_receive, promised.mul_div(8500, 10_000).unwrap());
    assert_eq!(sell.expiry_ms, T0 + 70 * SEC);
}

#[test]
fn no_exit_below_thresholds_and_none_while_a_sell_is_pending() {
    let mut h = Harness::new(NewPair::buy_every(new_pair_config()));
    h.feed_all([
        created("p", WBNB, T0),
        sync("p", T0 + 5 * SEC, TOKENS, QUOTE),
    ]);
    held(&mut h.book, 10_000_000_000_000_000);
    assert!(h.feed(tick(T0 + 6 * SEC)).is_empty());

    let mut h = Harness::new(NewPair::buy_every(new_pair_config()));
    h.feed_all([
        created("p", WBNB, T0),
        sync("p", T0 + 5 * SEC, TOKENS, QUOTE),
    ]);
    held(&mut h.book, 6_000_000_000_000_000);
    let first = h.feed(tick(T0 + 6 * SEC));
    h.book.add_pending(first[0].clone(), 100, 104);

    assert!(h.feed(tick(T0 + 100 * SEC)).is_empty());
}

fn bar(i: i64, high: &str, close: &str, volume: &str) -> Event {
    let open = T0 + i * 60_000;
    Event::Kline(Kline {
        symbol: "BNBUSDT".into(),
        interval: "1m".into(),
        open_time_ms: open,
        close_time_ms: open + 59_999,
        open: close.into(),
        high: high.into(),
        low: close.into(),
        close: close.into(),
        volume: volume.into(),
        quote_volume: "1".into(),
        trades: 1,
        source: KlineSource::Archive,
        event_time_ms: open,
        available_at_ms: open + 60_000,
        seq: 0,
    })
}

#[test]
fn kline_momentum_buys_the_breakout_and_sells_after_the_hold() {
    let cfg = KlineMomentumConfig {
        symbol: "BNBUSDT".into(),
        interval: "1m".into(),
        lookback: 5,
        hold_bars: 3,
        notional_wei: 10_000_000_000_000_000,
        cost_bps: 10,
        expiry_ms: 30_000,
    };
    let mut h = Harness::new(KlineMomentum::new(cfg));
    let mut events: Vec<Event> = (0..5).map(|i| bar(i, "100.5", "100.0", "10.0")).collect();
    // Close above every high but on average volume: no signal.
    events.push(bar(5, "101.5", "101.0", "10.0"));
    // Close equal to the highest high: no signal.
    events.push(bar(6, "101.5", "101.5", "50.0"));
    // Breakout on volume above the average of the previous five.
    events.push(bar(7, "103.0", "102.0", "50.0"));
    events.extend((8..11).map(|i| bar(i, "103.0", "102.5", "5.0")));

    let got = h.feed_all(events);

    let shape: Vec<_> = got
        .iter()
        .map(|(at, i)| (*at - T0, i.side, i.pair.as_str(), i.token.as_str()))
        .collect();
    assert_eq!(
        shape,
        [
            (8 * 60_000, Side::Buy, "kline:BNBUSDT:1m", "BNBUSDT"),
            (11 * 60_000, Side::Sell, "kline:BNBUSDT:1m", "BNBUSDT"),
        ]
    );
    assert_eq!(got[0].1.strategy, "kline_momentum");
    assert_eq!(got[0].1.config_hash, h.strategy.config_hash());
}

#[test]
fn configuration_hash_is_stable_and_follows_every_field() {
    let a = NewPair::buy_every(new_pair_config());
    let b = NewPair::buy_every(new_pair_config());
    let mut changed = new_pair_config();
    changed.exits.stop_loss_bps += 1;

    assert_eq!(a.config_hash(), b.config_hash());
    assert_ne!(a.config_hash(), NewPair::buy_every(changed).config_hash());
    assert_ne!(
        a.config_hash(),
        NewPair::filtered(new_pair_config(), filters()).config_hash()
    );
    assert_eq!(a.config_hash().len(), 64);
    assert_eq!(NoTrade::new().config_hash(), config_hash(&"no_trade"));
}

#[test]
fn strategies_depend_on_core_only() {
    let version = Command::new(env!("CARGO")).arg("-vV").output().unwrap();
    let host = String::from_utf8(version.stdout)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("host: ").map(str::to_owned))
        .unwrap();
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

    let all = closure("strategies");
    for banned in ["store", "collect", "sim", "tokio", "reqwest"] {
        assert!(
            !all.contains(banned),
            "strategies reaches {banned}: {all:?}"
        );
    }
    assert!(all.contains("bot-core"), "the check must see real edges");
    assert!(
        closure("sim").contains("store") && closure("collect").contains("reqwest"),
        "the check must see store and network crates"
    );
}

/// Signals `pair` on every tick at or after `from_ms`, whatever the strategy does with it.
struct FakeGate {
    pair: &'static str,
    from_ms: i64,
    tag: &'static str,
}

impl EntryGate for FakeGate {
    fn identity(&self) -> String {
        self.tag.into()
    }

    fn entries(&mut self, ctx: &Context, event: &Event) -> Vec<EntrySignal> {
        let due = matches!(event, Event::Tick { .. }) && ctx.now_ms() >= self.from_ms;
        due.then(|| EntrySignal {
            pair: self.pair.into(),
            reason: "gate says yes".into(),
        })
        .into_iter()
        .collect()
    }
}

fn gated(pair: &'static str, from_ms: i64, tag: &'static str) -> NewPair {
    NewPair::gated(new_pair_config(), Box::new(FakeGate { pair, from_ms, tag }))
}

#[test]
fn a_gated_strategy_buys_what_the_gate_signals_once_with_the_standard_order() {
    let mut h = Harness::new(gated("p", T0 + 60 * SEC, "gate-a"));
    let got = h.feed_all(pair_stream("p", WBNB));

    // Signalled on three ticks; the reserves of the first are 55 s old, so it is bought on
    // the second, once, and the third signal is ignored.
    assert_eq!(got.len(), 1, "{got:?}");
    let (at, i) = &got[0];
    assert_eq!(*at, T0 + 120 * SEC);
    assert_eq!((i.side, i.pair.as_str()), (Side::Buy, "p"));
    assert_eq!(i.reason, "gate says yes");
    assert_eq!(i.max_spend, Amount(BNB / 100));
    assert_eq!(i.min_receive, expected_buy_floor(1000));
    assert_eq!(
        (i.strategy.as_str(), i.config_hash.as_str()),
        ("model_signal", h.strategy.config_hash())
    );
}

#[test]
fn a_gated_strategy_ignores_the_age_window_and_signals_without_a_buy_possible() {
    // Signalled at 3 s of age, outside the 2 to 10 minute window: still bought.
    let mut h = Harness::new(gated("p", T0, "gate-a"));
    let early = [
        created("p", WBNB, T0),
        sync("p", T0 + SEC, TOKENS, QUOTE),
        tick(T0 + 3 * SEC),
    ];
    assert_eq!(h.feed_all(early).len(), 1);

    // No reserves yet, stale reserves, an unknown pair, another quote token: nothing.
    let mut h = Harness::new(gated("p", T0, "gate-a"));
    let blocked = [
        created("p", WBNB, T0),
        tick(T0 + 3 * SEC),
        sync("p", T0 + 4 * SEC, TOKENS, QUOTE),
        tick(T0 + 60 * SEC),
    ];
    assert!(h.feed_all(blocked).is_empty());
    let mut h = Harness::new(gated("p", T0, "gate-a"));
    assert!(h.feed_all(pair_stream("usdt", "0xusdt")).is_empty());
    let mut h = Harness::new(gated("p", T0, "gate-a"));
    assert!(h.feed_all(pair_stream("p", "0xusdt")).is_empty());
}

#[test]
fn a_gated_strategy_decides_the_same_way_every_time_and_hashes_its_gate() {
    let run = || Harness::new(gated("p", T0, "gate-a")).feed_all(pair_stream("p", WBNB));
    assert_eq!(run(), run());

    let (a, b) = (gated("p", T0, "gate-a"), gated("p", T0, "gate-b"));
    assert_ne!(a.config_hash(), b.config_hash());
    assert_ne!(
        a.config_hash(),
        NewPair::buy_every(new_pair_config()).config_hash()
    );
}
