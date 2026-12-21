#![allow(clippy::unwrap_used)]

use bot_core::features::{DecisionClock, FeatureConfig, FeatureSet};
use bot_core::{
    Amount, Context, ContextConfig, Event, Gap, Kline, KlineSource, Pair, PairEvent, PairEventKind,
    PairOutcome, Sellable, Table, TokenSnapshot,
};

const SEC: i64 = 1000;
const MIN: i64 = 60 * SEC;
const WBNB: &str = "wbnb";
/// Second 1200 (minute 20), so one-minute bars line up with it.
const T0: i64 = 1200;
const BNB: u128 = 10u128.pow(18);

fn config() -> FeatureConfig {
    FeatureConfig {
        quote_token: WBNB.into(),
        decision_ages_ms: vec![120 * SEC, 300 * SEC],
        windows_ms: vec![60 * SEC, 300 * SEC],
        market_symbols: vec!["BNBUSDT".into(), "BTCUSDT".into()],
        kline_interval: "1m".into(),
        kline_windows: vec![5],
        snapshot_methods: vec!["simulate_v1".into(), "eth_call".into()],
    }
}

fn pair_row(address: &str, at_s: i64) -> Pair {
    Pair {
        pair: address.into(),
        token0: format!("tok_{address}"),
        token1: WBNB.into(),
        factory: "f".into(),
        block_number: 100,
        block_hash: "h".into(),
        tx_hash: "tx".into(),
        log_index: 0,
        event_time_ms: at_s * SEC,
        available_at_ms: at_s * SEC + 999,
        seq: (at_s as u64) << 20,
    }
}

fn pair_event(address: &str, at_s: i64, log_index: u64, kind: PairEventKind) -> Event {
    Event::PairEvent(PairEvent {
        pair: address.into(),
        kind,
        block_number: 100 + ((at_s - T0) / 3).max(0) as u64,
        block_hash: format!("h{at_s}"),
        tx_hash: format!("tx{at_s}"),
        tx_index: 0,
        log_index,
        event_time_ms: at_s * SEC,
        available_at_ms: at_s * SEC + 999,
        seq: ((at_s as u64) << 20) | log_index,
    })
}

fn sync(address: &str, at_s: i64, token: u128, quote: u128) -> Event {
    pair_event(
        address,
        at_s,
        1,
        PairEventKind::Sync {
            reserve0: Amount(token),
            reserve1: Amount(quote),
        },
    )
}

fn buy(address: &str, at_s: i64, buyer: &str, quote_in: u128) -> Event {
    pair_event(
        address,
        at_s,
        0,
        PairEventKind::Swap {
            sender: "router".into(),
            to: buyer.into(),
            amount0_in: Amount(0),
            amount1_in: Amount(quote_in),
            amount0_out: Amount(5),
            amount1_out: Amount(0),
        },
    )
}

fn sell(address: &str, at_s: i64, quote_out: u128) -> Event {
    pair_event(
        address,
        at_s,
        0,
        PairEventKind::Swap {
            sender: "router".into(),
            to: "seller".into(),
            amount0_in: Amount(7),
            amount1_in: Amount(0),
            amount0_out: Amount(0),
            amount1_out: Amount(quote_out),
        },
    )
}

fn snapshot(address: &str, at_s: i64, creator: &str) -> Event {
    Event::Snapshot(TokenSnapshot {
        token: format!("tok_{address}"),
        pair: address.into(),
        block_number: 100,
        bytecode_hash: "c".into(),
        name: "n".into(),
        symbol: "s".into(),
        decimals: Some(18),
        total_supply: None,
        owner: None,
        creator: Some(creator.into()),
        reserve_token: Amount(1),
        reserve_quote: Amount(1),
        lp_burned_share_bps: Some(10_000),
        sellable: Sellable::Yes,
        buy_tax_bps: Some(100),
        sell_tax_bps: Some(200),
        method: "simulate_v1".into(),
        event_time_ms: at_s * SEC,
        available_at_ms: at_s * SEC,
        seq: 0,
    })
}

fn bar(symbol: &str, minute: i64, close: &str) -> Event {
    let open = minute * MIN;
    Event::Kline(Kline {
        symbol: symbol.into(),
        interval: "1m".into(),
        open_time_ms: open,
        close_time_ms: open + MIN - 1,
        open: close.into(),
        high: close.into(),
        low: close.into(),
        close: close.into(),
        volume: "1".into(),
        quote_volume: "1".into(),
        trades: 1,
        source: KlineSource::Archive,
        event_time_ms: open,
        available_at_ms: open + MIN,
        seq: 0,
    })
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

fn tick(at_s: i64) -> Event {
    Event::Tick { at_ms: at_s * SEC }
}

fn feed(ctx: &mut Context, events: &[Event]) {
    for e in events {
        ctx.apply(e).unwrap();
    }
}

/// One pair with a mint-sized first sync, two buys and a sell, a snapshot, and six
/// one-minute bars of each market symbol that end just before the tick.
fn busy_pair_events() -> Vec<Event> {
    let mut events = vec![
        pair_row_event("p", T0),
        sync("p", T0 + 10, 1_000_000, BNB),
        snapshot("p", T0 + 60, "0xCreator"),
        buy("p", T0 + 100, "B1", BNB),
        sync("p", T0 + 100, 900_000, 2 * BNB),
        buy("p", T0 + 200, "B2", BNB / 2),
        sync("p", T0 + 200, 850_000, 5 * BNB / 2),
        sell("p", T0 + 250, BNB / 5),
        sync("p", T0 + 250, 860_000, 23 * BNB / 10),
    ];
    for (i, m) in (19..=24).enumerate() {
        events.push(bar("BNBUSDT", m, &format!("{}", 100 + i)));
        events.push(bar("BTCUSDT", m, if i == 5 { "220" } else { "200" }));
    }
    events.push(tick(T0 + 310));
    events
}

fn pair_row_event(address: &str, at_s: i64) -> Event {
    Event::PairCreated(pair_row(address, at_s))
}

fn by_name(
    set: &FeatureSet,
    values: &[Option<f64>],
) -> std::collections::BTreeMap<String, Option<f64>> {
    set.manifest()
        .names()
        .map(str::to_owned)
        .zip(values.iter().copied())
        .collect()
}

fn near(got: Option<f64>, want: f64) {
    let got = got.unwrap_or_else(|| panic!("missing, wanted {want}"));
    assert!((got - want).abs() < 1e-9, "{got} != {want}");
}

#[test]
fn fixed_fixture_gives_fixed_vector() {
    let set = FeatureSet::new(config()).unwrap();
    let mut ctx = Context::new(ContextConfig::default());
    let mut events = busy_pair_events();
    events.sort_by_key(|e| e.order_key());
    feed(&mut ctx, &events);

    let v = by_name(&set, &set.compute(&ctx, ctx.pair("p").unwrap()));

    near(v["liquidity_bnb"], 2.3);
    near(v["reserve_change_60s"], 2.3 / 2.5 - 1.0);
    assert_eq!(
        v["reserve_change_300s"], None,
        "no reserves before the window start"
    );
    near(v["buys_60s"], 0.0);
    near(v["sells_60s"], 1.0);
    near(v["sell_volume_bnb_60s"], 0.2);
    near(v["buys_300s"], 2.0);
    near(v["sells_300s"], 1.0);
    near(v["buy_volume_bnb_300s"], 1.5);
    near(v["unique_buyers"], 2.0);
    near(v["largest_buyer_share"], 1.0 / 1.5);
    near(v["avg_buy_bnb_since_creation"], 0.75);
    near(v["repeat_buyer_share"], 0.0);
    near(v["buyer_hhi"], 5.0 / 9.0);
    near(v["buy_tax_bps"], 100.0);
    near(v["sell_tax_bps"], 200.0);
    near(v["sellable"], 1.0);
    near(v["snapshot_method"], 0.0);
    near(v["lp_burned_share_bps"], 10_000.0);
    near(v["creator_prior_pairs"], 0.0);
    near(v["creator_known_outcomes"], 0.0);
    assert_eq!(v["creator_rug_share"], None);
    near(v["bnbusdt_ret_5b"], 105.0 / 100.0 - 1.0);
    let vol: f64 = [
        101.0f64 / 100.0,
        102.0 / 101.0,
        103.0 / 102.0,
        104.0 / 103.0,
        105.0 / 104.0,
    ]
    .iter()
    .map(|r| r.ln().powi(2))
    .sum::<f64>()
    .sqrt();
    near(v["bnbusdt_vol_5b"], vol);
    near(v["btcusdt_ret_5b"], 0.1);
}

#[test]
fn flow_and_buyer_features_count_repeated_buyers_case_insensitively() {
    let set = FeatureSet::new(config()).unwrap();
    let mut ctx = Context::new(ContextConfig::default());
    let mut events = vec![
        pair_row_event("p", T0),
        sync("p", T0 + 10, 1_000_000, 10 * BNB),
        buy("p", T0 + 100, "B1", BNB),
        buy("p", T0 + 150, "b1", BNB / 2),
        buy("p", T0 + 200, "B2", BNB),
        sell("p", T0 + 210, BNB / 10),
        tick(T0 + 250),
    ];
    events.sort_by_key(|e| e.order_key());
    feed(&mut ctx, &events);
    let v = by_name(&set, &set.compute(&ctx, ctx.pair("p").unwrap()));

    near(v["unique_buyers"], 2.0);
    near(v["avg_buy_bnb_since_creation"], 2.5 / 3.0);
    near(v["repeat_buyer_share"], 0.5);
    near(v["buyer_hhi"], 0.6_f64.powi(2) + 0.4_f64.powi(2));

    let manifest = set.manifest();
    for name in [
        "avg_buy_bnb_since_creation",
        "repeat_buyer_share",
        "buyer_hhi",
    ] {
        let spec = manifest
            .specs
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("missing spec {name}"));
        assert_eq!(spec.version, 1);
        assert!(
            spec.inputs.contains("since creation") && spec.inputs.contains("buyer = `to`"),
            "{name}: {}",
            spec.inputs
        );
    }
}

#[test]
fn age_blocks_counts_from_creation_block() {
    let set = FeatureSet::new(config()).unwrap();
    let mut ctx = Context::new(ContextConfig::default());
    let mut events = busy_pair_events();
    events.sort_by_key(|e| e.order_key());
    feed(&mut ctx, &events);

    let v = by_name(&set, &set.compute(&ctx, ctx.pair("p").unwrap()));

    // The last chain row is the T0 + 250 s one: block 100 + 250 / 3.
    near(v["age_blocks"], (250 / 3) as f64);
}

#[test]
fn missing_stays_missing_never_zero() {
    let set = FeatureSet::new(config()).unwrap();
    let mut ctx = Context::new(ContextConfig::default());
    // Only creation, one sync and a tick at age 70 s; no snapshot, no klines.
    feed(
        &mut ctx,
        &[
            pair_row_event("p", T0),
            sync("p", T0 + 10, 1_000_000, BNB),
            tick(T0 + 70),
        ],
    );
    let v = by_name(&set, &set.compute(&ctx, ctx.pair("p").unwrap()));

    assert_eq!(v["buys_300s"], None, "window longer than the pair's life");
    assert_eq!(v["reserve_change_60s"], None, "no reserves a minute ago");
    assert_eq!(v["buy_tax_bps"], None);
    assert_eq!(v["sellable"], None);
    assert_eq!(v["avg_buy_bnb_since_creation"], None);
    assert_eq!(v["repeat_buyer_share"], None);
    assert_eq!(v["buyer_hhi"], None);
    assert_eq!(v["creator_prior_pairs"], None);
    assert_eq!(v["bnbusdt_ret_5b"], None);
    assert_eq!(v["bnbusdt_vol_5b"], None);
    near(v["liquidity_bnb"], 1.0);
}

#[test]
fn a_gap_in_pair_data_makes_pair_features_missing_but_not_snapshot_ones() {
    let set = FeatureSet::new(config()).unwrap();
    let mut ctx = Context::new(ContextConfig::default());
    let mut events = busy_pair_events();
    events.push(gap(Table::PairEvents, T0 + 260, T0 + 300));
    events.sort_by_key(|e| e.order_key());
    feed(&mut ctx, &events);

    let v = by_name(&set, &set.compute(&ctx, ctx.pair("p").unwrap()));

    assert_eq!(v["liquidity_bnb"], None, "stale after the gap");
    assert_eq!(v["buys_60s"], None);
    assert_eq!(v["unique_buyers"], None);
    assert_eq!(v["avg_buy_bnb_since_creation"], None);
    assert_eq!(v["repeat_buyer_share"], None);
    assert_eq!(v["buyer_hhi"], None);
    near(v["buy_tax_bps"], 100.0);
    near(v["bnbusdt_ret_5b"], 0.05);
}

#[test]
fn a_hole_in_the_bars_makes_market_features_missing() {
    let set = FeatureSet::new(config()).unwrap();
    let mut ctx = Context::new(ContextConfig::default());
    let mut events = vec![pair_row_event("p", T0), tick(T0 + 310)];
    events.extend([19, 20, 22, 23, 24].map(|m| bar("BNBUSDT", m, "100")));
    events.sort_by_key(|e| e.order_key());
    feed(&mut ctx, &events);

    let v = by_name(&set, &set.compute(&ctx, ctx.pair("p").unwrap()));

    assert_eq!(v["bnbusdt_ret_5b"], None);
}

#[test]
fn creator_outcome_is_known_only_after_its_horizon_closed() {
    let set = FeatureSet::new(config()).unwrap();
    let horizon = ContextConfig::default().outcome_horizon_ms / SEC;
    let mut ctx = Context::new(ContextConfig::default());
    // A rugs inside its horizon; B, from the same creator, is created before A's closes.
    feed(
        &mut ctx,
        &[
            pair_row_event("a", T0),
            snapshot("a", T0 + 10, "0xC"),
            sync("a", T0 + 20, 1_000_000, BNB),
            sync("a", T0 + 100, 1_000_000, BNB / 10),
            pair_row_event("b", T0 + 600),
            snapshot("b", T0 + 610, "0xc"),
            tick(T0 + 620),
        ],
    );
    let before = by_name(&set, &set.compute(&ctx, ctx.pair("b").unwrap()));
    assert_eq!(ctx.pair("a").unwrap().outcome(), PairOutcome::Pending);
    near(before["creator_prior_pairs"], 1.0);
    near(before["creator_known_outcomes"], 0.0);
    assert_eq!(before["creator_rug_share"], None);

    // At the horizon's own instant nothing is settled; one tick later it is.
    ctx.apply(&tick(T0 + horizon)).unwrap();
    assert_eq!(ctx.pair("a").unwrap().outcome(), PairOutcome::Pending);
    ctx.apply(&tick(T0 + horizon + 1)).unwrap();
    let after = by_name(&set, &set.compute(&ctx, ctx.pair("b").unwrap()));
    assert_eq!(ctx.pair("a").unwrap().outcome(), PairOutcome::Rugged);
    near(after["creator_known_outcomes"], 1.0);
    near(after["creator_rug_share"], 1.0);
}

#[test]
fn a_rug_after_the_horizon_is_never_part_of_the_outcome() {
    let horizon = ContextConfig::default().outcome_horizon_ms / SEC;
    let mut ctx = Context::new(ContextConfig::default());
    feed(
        &mut ctx,
        &[
            pair_row_event("a", T0),
            snapshot("a", T0 + 10, "0xc"),
            sync("a", T0 + 20, 1_000_000, BNB),
            tick(T0 + horizon + 5),
        ],
    );
    assert_eq!(ctx.pair("a").unwrap().outcome(), PairOutcome::Survived);

    ctx.apply(&sync("a", T0 + horizon + 10, 1_000_000, BNB / 100))
        .unwrap();

    assert_eq!(ctx.pair("a").unwrap().outcome(), PairOutcome::Survived);
    let entries: Vec<_> = ctx.creator_pairs("0xc").map(|e| e.outcome).collect();
    assert_eq!(entries, [PairOutcome::Survived]);
}

#[test]
fn a_pair_data_gap_inside_the_horizon_leaves_the_outcome_unknown() {
    let horizon = ContextConfig::default().outcome_horizon_ms / SEC;
    let mut ctx = Context::new(ContextConfig::default());
    feed(
        &mut ctx,
        &[
            pair_row_event("a", T0),
            snapshot("a", T0 + 10, "0xc"),
            gap(Table::PairEvents, T0 + 100, T0 + 200),
            tick(T0 + horizon + 5),
        ],
    );

    assert_eq!(ctx.pair("a").unwrap().outcome(), PairOutcome::Unknown);
}

#[test]
fn decision_clock_fires_once_per_age_on_the_first_tick_at_or_after_it() {
    let cfg = config();
    let mut clock = DecisionClock::new(&cfg);
    let mut ctx = Context::new(ContextConfig::default());
    let mut fired = Vec::new();
    ctx.apply(&pair_row_event("p", T0)).unwrap();
    for at in (T0 + 30..T0 + 400).step_by(30) {
        let e = tick(at);
        ctx.apply(&e).unwrap();
        for d in clock.due(&ctx, &e) {
            fired.push((at - T0, d.age_index));
        }
    }

    // Created at T0 + 0.999 s: age 120 s is first reached at T0 + 150, 300 s at T0 + 330.
    assert_eq!(fired, [(150, 0), (330, 1)]);
}

#[test]
fn the_manifest_changes_when_the_configuration_does() {
    let a = FeatureSet::new(config()).unwrap();
    let b = FeatureSet::new(FeatureConfig {
        windows_ms: vec![60 * SEC, 600 * SEC],
        ..config()
    })
    .unwrap();

    assert_ne!(a.manifest().canonical(), b.manifest().canonical());
    assert!(a.manifest().names().any(|n| n == "creator_rug_share"));
    assert!(
        FeatureSet::new(FeatureConfig {
            windows_ms: vec![],
            ..config()
        })
        .is_err()
    );
}

#[test]
fn a_pool_without_any_sync_has_zero_liquidity_unless_a_gap_hides_its_history() {
    let set = FeatureSet::new(config()).unwrap();
    let liquidity = |gap_inside: bool| {
        let mut ctx = Context::new(ContextConfig::default());
        let mut events = vec![pair_row_event("p", T0), tick(T0 + 150)];
        if gap_inside {
            events.push(gap(Table::PairEvents, T0 + 20, T0 + 30));
        }
        events.sort_by_key(|e| e.order_key());
        feed(&mut ctx, &events);
        by_name(&set, &set.compute(&ctx, ctx.pair("p").unwrap()))["liquidity_bnb"]
    };

    assert_eq!(liquidity(false), Some(0.0));
    assert_eq!(liquidity(true), None);
}
