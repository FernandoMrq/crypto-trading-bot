#![allow(clippy::unwrap_used)]

use std::collections::VecDeque;

use bot_core::{
    Amount, Context, ContextConfig, Event, EventFeed, FeedError, OrderIntent, Pair, PairEvent,
    PairEventKind, PositionBook, Sellable, Side, Strategy, TokenSnapshot,
};
use sim::{Outcome, Report, RiskApprover, SimConfig, risk_config_from_toml};

const B0: u64 = 50_000_000;
const T0_MS: i64 = 1_800_000_000_000;
const WBNB: u128 = 1_000_000_000_000_000_000;
const RISK_TOML: &str = include_str!("../../../config/risk.toml");

fn ms(block: u64) -> i64 {
    T0_MS + (block - B0) as i64 * 1000
}

fn pair_event(block: u64, kind: PairEventKind) -> Event {
    Event::PairEvent(PairEvent {
        pair: "pair".into(),
        kind,
        block_number: block,
        block_hash: format!("0x{block:x}"),
        tx_hash: format!("tx{block}"),
        tx_index: 0,
        log_index: 1,
        event_time_ms: ms(block),
        available_at_ms: ms(block) + 999,
        seq: (block << 20) | 1,
    })
}

fn snapshot(sellable: Sellable) -> Event {
    Event::Snapshot(TokenSnapshot {
        token: "tok".into(),
        pair: "pair".into(),
        block_number: B0,
        bytecode_hash: "c".into(),
        name: "T".into(),
        symbol: "T".into(),
        decimals: Some(18),
        total_supply: None,
        owner: None,
        creator: Some("creator".into()),
        reserve_token: Amount(0),
        reserve_quote: Amount(0),
        lp_burned_share_bps: None,
        sellable,
        buy_tax_bps: Some(0),
        sell_tax_bps: Some(0),
        method: "simulate_v1".into(),
        event_time_ms: ms(B0) + 500,
        available_at_ms: ms(B0) + 1000,
        seq: 0,
    })
}

fn events(sellable: Sellable) -> Vec<Event> {
    let mut v = vec![Event::PairCreated(Pair {
        pair: "pair".into(),
        token0: "tok".into(),
        token1: "wbnb".into(),
        factory: "f".into(),
        block_number: B0,
        block_hash: format!("0x{B0:x}"),
        tx_hash: "create".into(),
        log_index: 0,
        event_time_ms: ms(B0),
        available_at_ms: ms(B0) + 999,
        seq: B0 << 20,
    })];
    v.push(snapshot(sellable));
    v.extend((B0..B0 + 30).map(|b| {
        pair_event(
            b,
            PairEventKind::Sync {
                reserve0: Amount(1_000_000 * WBNB),
                reserve1: Amount(1_000 * WBNB),
            },
        )
    }));
    v.push(Event::Tick {
        at_ms: ms(B0 + 5) + 999,
    });
    v.sort_by_cached_key(Event::order_key);
    v
}

struct VecFeed(VecDeque<Event>);

impl EventFeed for VecFeed {
    fn next(&mut self) -> Option<Result<Event, FeedError>> {
        self.0.pop_front().map(Ok)
    }
}

/// Buys once, on the tick.
struct BuyOnTick;

impl Strategy for BuyOnTick {
    fn name(&self) -> &str {
        "buy"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn on_event(&mut self, ctx: &Context, _: &PositionBook, event: &Event) -> Vec<OrderIntent> {
        let Event::Tick { at_ms } = event else {
            return Vec::new();
        };
        vec![OrderIntent {
            side: Side::Buy,
            pair: "pair".into(),
            token: "tok".into(),
            reason: "t".into(),
            strategy: "buy".into(),
            strategy_version: "1".into(),
            config_hash: "c".into(),
            input_cursor: ctx.cursor(),
            expiry_ms: at_ms + 30_000,
            max_spend: Amount(10_000_000_000_000_000),
            min_receive: Amount(1),
            risk_budget: Amount(10_000_000_000_000_000),
        }]
    }
}

fn run(sellable: Sellable) -> Report {
    let cfg = SimConfig {
        block_ms: 1000,
        ..SimConfig::from_toml(include_str!("../../../config/sim.toml")).unwrap()
    };
    let mut approver = RiskApprover::new(risk_config_from_toml(RISK_TOML).unwrap());
    sim::run(
        &mut VecFeed(events(sellable).into()),
        &mut BuyOnTick,
        &mut approver,
        &cfg,
        ContextConfig::default(),
    )
    .unwrap()
}

#[test]
fn rejected_intent_leaves_a_decision_and_no_order_or_gas() {
    let report = run(Sellable::Unknown);
    assert_eq!(report.decisions.len(), 1);
    assert_eq!(report.risk_decisions.len(), 1);
    let (cursor, d) = &report.risk_decisions[0];
    assert_eq!(*cursor, report.decisions[0].cursor);
    assert!(
        !d.approved
            && d.checks
                .iter()
                .any(|c| c.rule == "sell_evidence" && !c.pass)
    );
    assert_eq!(d.rule_version, "risk-2026-11-29");

    assert_eq!(report.fills.len(), 1);
    let f = &report.fills[0];
    assert!(matches!(&f.outcome, Outcome::Rejected(r) if r.starts_with("risk:")));
    assert_eq!(f.gas_wei, Amount::ZERO);
    assert!(report.book.pending().is_empty() && report.book.positions().next().is_none());
    assert_eq!(report.book.realized_since(0), 0);
}

#[test]
fn approved_intent_is_recorded_executes_and_realizes_its_gas() {
    let report = run(Sellable::Yes);
    assert_eq!(report.risk_decisions.len(), 1);
    assert!(report.risk_decisions[0].1.approved);
    let filled: Vec<_> = report
        .fills
        .iter()
        .filter(|f| f.outcome == Outcome::Filled)
        .collect();
    assert_eq!(filled.len(), 1);
    assert!(report.book.position("pair").is_some());
    let gas = i128::try_from(filled[0].gas_wei.0).unwrap();
    assert!(gas > 0);
    assert_eq!(report.book.realized_since(0), -gas);
}

#[test]
fn risk_toml_parses_and_rejects_unknown_fields() {
    let c = risk_config_from_toml(RISK_TOML).unwrap();
    assert_eq!(c.max_spend_per_trade_wei, 10_000_000_000_000_000);
    assert!(risk_config_from_toml(&format!("{RISK_TOML}\nsurprise = 1\n")).is_err());
    assert!(risk_config_from_toml(&RISK_TOML.replace("min_observed_sells = 3", "")).is_err());
    assert!(
        risk_config_from_toml(
            &RISK_TOML.replace("min_observed_sells = 3", "min_observed_sells = 0")
        )
        .is_err()
    );
}
