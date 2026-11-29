#![allow(clippy::unwrap_used)]

use bot_core::{
    Amount, Context, ContextConfig, Cursor, Event, OrderIntent, Pair, PairEvent, PairEventKind,
    PositionBook, RejectReason, RiskConfig, RiskDecision, RiskEngine, RiskState, Sellable, Side,
    Table, TokenSnapshot,
};
use proptest::prelude::*;

const DAY: i64 = 86_400_000;
const DAY0: i64 = 20_833 * DAY;
const T0: i64 = DAY0 + 10 * 3_600_000;
const WBNB: u128 = 1_000_000_000_000_000_000;

fn config() -> RiskConfig {
    RiskConfig {
        rule_version: "test-1".into(),
        max_spend_per_trade_wei: 10_000,
        max_open_positions: 2,
        max_exposure_per_token_wei: 20_000,
        daily_loss_limit_wei: 5_000,
        max_data_age_ms: 15_000,
        min_quote_liquidity_wei: 2 * WBNB,
        max_tax_bps: 500,
        unknown_tax_bps: 1_000,
        tax_method: "simulate_v1".into(),
        min_observed_sells: 2,
        intent_expiry_max_ms: 60_000,
    }
}

fn pair_created(pair: &str, token: &str) -> Event {
    Event::PairCreated(Pair {
        pair: pair.into(),
        token0: token.into(),
        token1: "wbnb".into(),
        factory: "f".into(),
        block_number: 1,
        block_hash: "h".into(),
        tx_hash: "tx".into(),
        log_index: 0,
        event_time_ms: T0 - 1_000,
        available_at_ms: T0 - 1_000,
        seq: 0,
    })
}

fn pair_event(pair: &str, at_ms: i64, seq: u64, kind: PairEventKind) -> Event {
    Event::PairEvent(PairEvent {
        pair: pair.into(),
        kind,
        block_number: 2,
        block_hash: format!("h{seq}"),
        tx_hash: "tx".into(),
        tx_index: 0,
        log_index: seq,
        event_time_ms: at_ms,
        available_at_ms: at_ms,
        seq,
    })
}

fn sync(pair: &str, at_ms: i64, quote: u128) -> Event {
    pair_event(
        pair,
        at_ms,
        1,
        PairEventKind::Sync {
            reserve0: Amount(1_000_000 * WBNB),
            reserve1: Amount(quote),
        },
    )
}

fn sell_swap(pair: &str, at_ms: i64, seq: u64, sender: &str, to: &str) -> Event {
    pair_event(
        pair,
        at_ms,
        seq,
        PairEventKind::Swap {
            sender: sender.into(),
            to: to.into(),
            amount0_in: Amount(100),
            amount1_in: Amount(0),
            amount0_out: Amount(0),
            amount1_out: Amount(1),
        },
    )
}

fn snapshot(sellable: Sellable, buy: Option<u32>, sell: Option<u32>, method: &str) -> Event {
    Event::Snapshot(TokenSnapshot {
        token: "tok".into(),
        pair: "pair".into(),
        block_number: 2,
        bytecode_hash: "c".into(),
        name: "T".into(),
        symbol: "T".into(),
        decimals: Some(18),
        total_supply: None,
        owner: Some("Owner".into()),
        creator: Some("creator".into()),
        reserve_token: Amount(0),
        reserve_quote: Amount(0),
        lp_burned_share_bps: None,
        sellable,
        buy_tax_bps: buy,
        sell_tax_bps: sell,
        method: method.into(),
        event_time_ms: T0,
        available_at_ms: T0,
        seq: 5,
    })
}

fn ctx_of(events: &[Event], now: i64) -> Context {
    let mut ctx = Context::new(ContextConfig::default());
    for e in events {
        ctx.apply(e).unwrap();
    }
    ctx.apply(&Event::Tick { at_ms: now }).unwrap();
    ctx
}

/// A world a buy passes in: fresh liquid pair, a `Yes` snapshot with 2% tax.
fn good_events() -> Vec<Event> {
    vec![
        pair_created("pair", "tok"),
        sync("pair", T0, 10 * WBNB),
        snapshot(Sellable::Yes, Some(200), Some(200), "simulate_v1"),
    ]
}

fn intent(side: Side, spend: u128) -> OrderIntent {
    OrderIntent {
        side,
        pair: "pair".into(),
        token: "tok".into(),
        reason: "t".into(),
        strategy: "s".into(),
        strategy_version: "1".into(),
        config_hash: "c".into(),
        input_cursor: Cursor::new(T0, 0),
        expiry_ms: T0 + 30_000,
        max_spend: Amount(spend),
        min_receive: Amount(1),
        risk_budget: Amount(spend.max(10_000)),
    }
}

fn buy(spend: u128) -> OrderIntent {
    intent(Side::Buy, spend)
}

fn review(ctx: &Context, book: &PositionBook, i: &OrderIntent) -> RiskDecision {
    RiskEngine::new(config()).review(ctx, book, i, &RiskState::default())
}

fn reject_reason(d: &RiskDecision) -> RejectReason {
    assert!(!d.approved);
    d.reason.unwrap()
}

fn book_with_position(pair: &str, token: &str, cost: u128) -> PositionBook {
    let mut b = PositionBook::default();
    b.add_fill(
        pair,
        token,
        Amount(1_000),
        Amount(cost),
        1,
        Cursor::new(T0, 0),
    );
    b
}

#[test]
fn good_world_approves_and_lists_every_check() {
    let ctx = ctx_of(&good_events(), T0 + 1_000);
    let d = review(&ctx, &PositionBook::default(), &buy(10_000));
    assert!(d.approved, "{d:?}");
    assert_eq!(d.rule_version, "test-1");
    assert!(d.reason.is_none());
    let rules: Vec<_> = d.checks.iter().map(|c| c.rule).collect();
    for r in [
        "kill_switch",
        "daily_loss",
        "max_spend",
        "risk_budget",
        "intent_expiry",
        "max_open_positions",
        "token_exposure",
        "pair_fresh",
        "data_age_ms",
        "quote_liquidity",
        "max_tax_bps",
        "sell_evidence",
    ] {
        assert!(rules.contains(&r), "missing check {r}");
    }
    assert!(d.checks.iter().all(|c| c.pass && !c.value.is_empty()));
}

#[test]
fn max_spend_boundary() {
    let ctx = ctx_of(&good_events(), T0 + 1_000);
    let b = PositionBook::default();
    assert!(review(&ctx, &b, &buy(10_000)).approved);
    let over = intent(Side::Buy, 10_001);
    assert_eq!(
        reject_reason(&review(&ctx, &b, &over)),
        RejectReason::MaxSpend
    );
    let mut no_budget = buy(100);
    no_budget.risk_budget = Amount(99);
    assert_eq!(
        reject_reason(&review(&ctx, &b, &no_budget)),
        RejectReason::RiskBudget
    );
}

#[test]
fn open_positions_boundary_counts_pending() {
    let ctx = ctx_of(&good_events(), T0 + 1_000);
    let mut b = book_with_position("other1", "t1", 1);
    assert!(review(&ctx, &b, &buy(100)).approved); // second slot
    b.add_pending(
        OrderIntent {
            pair: "other2".into(),
            token: "t2".into(),
            ..buy(100)
        },
        1,
        5,
    );
    let d = review(&ctx, &b, &buy(100));
    assert_eq!(reject_reason(&d), RejectReason::MaxOpenPositions);
}

#[test]
fn token_exposure_boundary_includes_position_pending_and_intent() {
    let ctx = ctx_of(&good_events(), T0 + 1_000);
    let mut b = book_with_position("other", "tok", 5_000);
    b.add_pending(buy(5_000), 1, 5);
    // 5_000 held + 5_000 pending + 10_000 = 20_000: at the limit passes.
    assert!(review(&ctx, &b, &buy(10_000)).approved);
    // One wei more: the spend itself is within its own limit, the exposure is not.
    b.add_pending(buy(1), 1, 5);
    assert_eq!(
        reject_reason(&review(&ctx, &b, &buy(10_000))),
        RejectReason::TokenExposure
    );
}

#[test]
fn data_age_boundary() {
    let b = PositionBook::default();
    let at = review(&ctx_of(&good_events(), T0 + 15_000), &b, &intent_far());
    assert!(at.approved, "{at:?}");
    let over = review(&ctx_of(&good_events(), T0 + 15_001), &b, &intent_far());
    assert_eq!(reject_reason(&over), RejectReason::StaleData);
}

fn intent_far() -> OrderIntent {
    OrderIntent {
        expiry_ms: T0 + 60_000,
        ..buy(100)
    }
}

#[test]
fn expiry_must_be_in_the_future_and_within_max() {
    let ctx = ctx_of(&good_events(), T0 + 1_000);
    let b = PositionBook::default();
    let mut i = buy(100);
    i.expiry_ms = T0 + 1_000 + 60_000;
    assert!(review(&ctx, &b, &i).approved);
    i.expiry_ms += 1;
    assert_eq!(reject_reason(&review(&ctx, &b, &i)), RejectReason::Expiry);
    i.expiry_ms = T0 + 1_000;
    assert_eq!(reject_reason(&review(&ctx, &b, &i)), RejectReason::Expiry);
}

#[test]
fn stale_pair_rejects() {
    let mut events = good_events();
    events.push(Event::Gap(bot_core::Gap {
        source: "bsc".into(),
        table: Table::PairEvents,
        from_ms: T0,
        to_ms: T0 + 500,
        from_block: None,
        to_block: None,
        reason: "rpc".into(),
        event_time_ms: T0,
        available_at_ms: T0 + 500,
        seq: 9,
    }));
    let ctx = ctx_of(&events, T0 + 1_000);
    let d = review(&ctx, &PositionBook::default(), &buy(100));
    assert_eq!(reject_reason(&d), RejectReason::StaleData);
}

#[test]
fn missing_pair_or_reserves_reject() {
    let b = PositionBook::default();
    let none = ctx_of(&[], T0);
    assert_eq!(
        reject_reason(&review(&none, &b, &buy(100))),
        RejectReason::MissingData
    );
    let no_reserves = ctx_of(&[pair_created("pair", "tok")], T0);
    let d = review(&no_reserves, &b, &buy(100));
    assert_eq!(reject_reason(&d), RejectReason::MissingData);
    assert!(d.checks.iter().any(|c| c.rule == "reserves" && !c.pass));
}

#[test]
fn liquidity_boundary() {
    let b = PositionBook::default();
    let ok = |q| {
        let ctx = ctx_of(
            &[
                pair_created("pair", "tok"),
                sync("pair", T0, q),
                snapshot(Sellable::Yes, Some(0), Some(0), "simulate_v1"),
            ],
            T0 + 1,
        );
        review(&ctx, &b, &buy(100))
    };
    assert!(ok(2 * WBNB).approved);
    assert_eq!(reject_reason(&ok(2 * WBNB - 1)), RejectReason::LowLiquidity);
}

#[test]
fn tax_boundary_and_unknown_tax_is_pessimistic() {
    let b = PositionBook::default();
    let with = |buy_tax, sell_tax, method: &str| {
        let ctx = ctx_of(
            &[
                pair_created("pair", "tok"),
                sync("pair", T0, 10 * WBNB),
                snapshot(Sellable::Yes, buy_tax, sell_tax, method),
            ],
            T0 + 1,
        );
        review(&ctx, &b, &buy(100))
    };
    assert!(with(Some(500), Some(0), "simulate_v1").approved);
    assert_eq!(
        reject_reason(&with(Some(0), Some(501), "simulate_v1")),
        RejectReason::HighTax
    );
    // No measured tax: the 1000 bps default is compared and rejects.
    assert_eq!(
        reject_reason(&with(None, None, "simulate_v1")),
        RejectReason::HighTax
    );
    // A snapshot from another method is not a measurement.
    assert_eq!(
        reject_reason(&with(Some(0), Some(0), "other")),
        RejectReason::HighTax
    );
}

fn observed(sells: &[(&str, &str)], sellable: Sellable) -> RiskDecision {
    let mut events = vec![
        pair_created("pair", "tok"),
        sync("pair", T0, 10 * WBNB),
        snapshot(sellable, Some(0), Some(0), "simulate_v1"),
    ];
    for (i, (sender, to)) in sells.iter().enumerate() {
        events.push(sell_swap("pair", T0, 10 + i as u64, sender, to));
    }
    review(
        &ctx_of(&events, T0 + 1),
        &PositionBook::default(),
        &buy(100),
    )
}

#[test]
fn unknown_sellability_rejects_and_yes_approves() {
    assert_eq!(
        reject_reason(&observed(&[], Sellable::Unknown)),
        RejectReason::NoSellEvidence
    );
    assert!(observed(&[], Sellable::Yes).approved);
    // `No` is never overridden by observed sells.
    let sells = [("router", "a"), ("router", "b"), ("router", "c")];
    assert_eq!(
        reject_reason(&observed(&sells, Sellable::No)),
        RejectReason::NoSellEvidence
    );
}

#[test]
fn observed_sells_count_only_from_other_addresses() {
    let by_others = [("router", "alice"), ("router", "bob")];
    assert!(observed(&by_others, Sellable::Unknown).approved);
    // One short of the minimum.
    assert_eq!(
        reject_reason(&observed(&by_others[..1], Sellable::Unknown)),
        RejectReason::NoSellEvidence
    );
    // The creator and the owner (case-insensitive) do not count.
    let by_insiders = [
        ("router", "creator"),
        ("router", "owner"),
        ("router", "alice"),
    ];
    assert_eq!(
        reject_reason(&observed(&by_insiders, Sellable::Unknown)),
        RejectReason::NoSellEvidence
    );
}

#[test]
fn buys_into_the_token_do_not_count_as_sell_evidence() {
    let buy_swap = pair_event(
        "pair",
        T0,
        10,
        PairEventKind::Swap {
            sender: "router".into(),
            to: "alice".into(),
            amount0_in: Amount(0),
            amount1_in: Amount(5),
            amount0_out: Amount(100),
            amount1_out: Amount(0),
        },
    );
    let events = vec![
        pair_created("pair", "tok"),
        sync("pair", T0, 10 * WBNB),
        snapshot(Sellable::Unknown, Some(0), Some(0), "simulate_v1"),
        buy_swap.clone(),
        buy_swap,
    ];
    let d = review(
        &ctx_of(&events, T0 + 1),
        &PositionBook::default(),
        &buy(100),
    );
    assert_eq!(reject_reason(&d), RejectReason::NoSellEvidence);
}

#[test]
fn kill_switch_blocks_buys_and_allows_sells() {
    let ctx = ctx_of(&good_events(), T0 + 1_000);
    let book = book_with_position("pair", "tok", 100);
    let mut engine = RiskEngine::new(config());
    let state = RiskState { kill_switch: true };
    let d = engine.review(&ctx, &book, &buy(100), &state);
    assert_eq!(reject_reason(&d), RejectReason::KillSwitch);
    let sell = engine.review(&ctx, &book, &intent(Side::Sell, 1_000), &state);
    assert!(sell.approved, "{sell:?}");
}

#[test]
fn daily_loss_locks_buys_until_the_next_utc_day() {
    let mut engine = RiskEngine::new(config());
    let state = RiskState::default();
    let mut book = PositionBook::default();
    let ctx = ctx_of(&good_events(), T0 + 1_000);
    assert!(engine.review(&ctx, &book, &buy(100), &state).approved);

    book.record_realized(T0, -4_999);
    assert!(engine.review(&ctx, &book, &buy(100), &state).approved);
    book.record_realized(T0 + 1, -1); // exactly at the limit locks
    let d = engine.review(&ctx, &book, &buy(100), &state);
    assert_eq!(reject_reason(&d), RejectReason::DailyLossLock);

    // A later win does not unlock the same day.
    book.record_realized(T0 + 2, 10_000);
    let d = engine.review(&ctx, &book, &buy(100), &state);
    assert_eq!(reject_reason(&d), RejectReason::DailyLossLock);

    // Next UTC day, with fresh data: unlocked.
    let next = DAY0 + DAY + 1_000;
    let events = [
        pair_created("pair", "tok"),
        snapshot(Sellable::Yes, Some(0), Some(0), "simulate_v1"),
        sync("pair", next - 500, 10 * WBNB),
    ];
    let mut fresh = Context::new(ContextConfig::default());
    for e in &events {
        fresh.apply(e).unwrap();
    }
    fresh.apply(&Event::Tick { at_ms: next }).unwrap();
    let mut i = buy(100);
    i.expiry_ms = next + 10_000;
    let d = engine.review(&fresh, &book, &i, &state);
    assert!(d.approved, "{d:?}");
}

#[test]
fn losses_before_the_day_start_do_not_count() {
    let ctx = ctx_of(&good_events(), T0 + 1_000);
    let mut book = PositionBook::default();
    book.record_realized(DAY0 - 1, -1_000_000);
    assert!(review(&ctx, &book, &buy(100)).approved);
}

#[test]
fn sells_ignore_market_rules_but_need_a_position_within_amount() {
    // Illiquid, untaxed-unknown, no evidence, loss-locked, over-exposed: a sell still passes.
    let ctx = ctx_of(
        &[pair_created("pair", "tok"), sync("pair", T0, 1)],
        T0 + 10 * 60_000,
    );
    let mut book = book_with_position("pair", "tok", 1_000_000);
    book.record_realized(T0, -1_000_000);
    let mut engine = RiskEngine::new(config());
    let st = RiskState { kill_switch: true };
    let d = engine.review(&ctx, &book, &intent(Side::Sell, 1_000), &st);
    assert!(d.approved, "{d:?}");
    let d = engine.review(&ctx, &book, &intent(Side::Sell, 1_001), &st);
    assert_eq!(reject_reason(&d), RejectReason::SellTooLarge);
    let d = engine.review(&ctx, &PositionBook::default(), &intent(Side::Sell, 1), &st);
    assert_eq!(reject_reason(&d), RejectReason::NoPosition);
}

proptest! {
    /// An approved buy never exceeds any limit of the config it was reviewed under.
    #[test]
    fn approved_buy_never_exceeds_a_limit(
        max_spend in 1u128..50_000,
        max_exposure in 1u128..100_000,
        max_open in 1usize..4,
        loss_limit in 1u128..20_000,
        max_tax in 0u32..2_000,
        min_liq in 0u128..20,
        min_sells in 1usize..4,
        spend in 0u128..60_000,
        held in 0u128..60_000,
        pending in 0u128..60_000,
        others in 0usize..4,
        loss in 0i128..30_000,
        quote in 0u128..30,
        tax in proptest::option::of(0u32..2_500),
        sellable in 0u8..3,
        sells in 0usize..5,
        age in 0i64..40_000,
    ) {
        let cfg = RiskConfig {
            max_spend_per_trade_wei: max_spend,
            max_exposure_per_token_wei: max_exposure,
            max_open_positions: max_open,
            daily_loss_limit_wei: loss_limit,
            max_tax_bps: max_tax,
            min_quote_liquidity_wei: min_liq * WBNB,
            min_observed_sells: min_sells,
            ..config()
        };
        let sellable = [Sellable::Yes, Sellable::No, Sellable::Unknown][usize::from(sellable)];
        let mut events = vec![
            pair_created("pair", "tok"),
            sync("pair", T0, quote * WBNB),
            snapshot(sellable, tax, tax, "simulate_v1"),
        ];
        for i in 0..sells {
            events.push(sell_swap("pair", T0, 10 + i as u64, "router", &format!("u{i}")));
        }
        let ctx = ctx_of(&events, T0 + age);
        let mut book = PositionBook::default();
        if held > 0 {
            book.add_fill("pair", "tok", Amount(1), Amount(held), 1, Cursor::new(T0, 0));
        }
        for n in 0..others {
            book.add_fill(&format!("o{n}"), "x", Amount(1), Amount(1), 1, Cursor::new(T0, 0));
        }
        if pending > 0 {
            book.add_pending(buy(pending), 1, 5);
        }
        book.record_realized(T0, -loss);
        let i = OrderIntent { expiry_ms: T0 + age + 1_000, ..buy(spend) };
        let d = RiskEngine::new(cfg.clone()).review(&ctx, &book, &i, &RiskState::default());
        if d.approved {
            prop_assert!(spend <= cfg.max_spend_per_trade_wei);
            prop_assert!(held + pending + spend <= cfg.max_exposure_per_token_wei);
            prop_assert!(loss.unsigned_abs() < cfg.daily_loss_limit_wei);
            prop_assert!(age <= cfg.max_data_age_ms);
            prop_assert!(quote * WBNB >= cfg.min_quote_liquidity_wei);
            prop_assert!(tax.unwrap_or(cfg.unknown_tax_bps) <= cfg.max_tax_bps);
            prop_assert!(sellable != Sellable::No);
            prop_assert!(sellable == Sellable::Yes || sells >= cfg.min_observed_sells);
            prop_assert!(d.checks.iter().all(|c| c.pass));
        }
    }
}
