#![allow(clippy::unwrap_used, dead_code)]
//! A four-minute synthetic store around a UTC midnight: three pairs (two liquid, one thin),
//! a snapshot each, a sync and a swap every three seconds, and one collector gap.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bot_core::{
    Amount, Context, ContextConfig, Event, Gap, OrderIntent, Pair, PairEvent, PairEventKind,
    PositionBook, Sellable, Side, Strategy, Table, TokenSnapshot,
};
use exec::{
    Alerter, Clock, KillSwitch, LiveFeed, LiveOptions, PaperOptions, run_paper, stall_monitor,
};
use sim::{ReplayOptions, SimConfig, read_window, risk_config_from_toml};
use store::Store;

pub const SEC: i64 = 1000;
pub const DAY: i64 = 86_400 * SEC;
/// Two minutes before a UTC midnight, so the run crosses a day boundary.
pub const START: i64 = 20_420 * DAY - 120 * SEC;
pub const END: i64 = START + 240 * SEC;
/// Appears in the gap's reason; tests assert it never reaches an alert or a failure log.
pub const SECRET: &str = "123456789:AAEhBOweik9ai2o3rG2fdDsPHS3cQnnn5Ds";

pub fn sim_config() -> SimConfig {
    SimConfig {
        min_sell_evidence: 1,
        ..SimConfig::from_toml(include_str!("../../../../config/sim.toml")).unwrap()
    }
}

pub fn risk_config() -> bot_core::RiskConfig {
    risk_config_from_toml(include_str!("../../../../config/risk.toml")).unwrap()
}

fn block_of(ms: i64) -> u64 {
    1_000 + ((ms - START) / 450) as u64
}

fn chain(ms: i64, log_index: u64) -> (u64, i64, u64) {
    let block = block_of(ms);
    (block, ms - ms.rem_euclid(SEC), (block << 20) | log_index)
}

fn pair_row(address: &str, at: i64) -> Pair {
    let (block, event_time, seq) = chain(at, 0);
    Pair {
        pair: address.into(),
        token0: format!("tok_{address}"),
        token1: "wbnb".into(),
        factory: "factory".into(),
        block_number: block,
        block_hash: format!("0x{block:x}_{address}"),
        tx_hash: format!("tx_{address}"),
        log_index: 0,
        event_time_ms: event_time,
        available_at_ms: event_time + 999,
        seq,
    }
}

fn event_row(address: &str, at: i64, log_index: u64, kind: PairEventKind) -> PairEvent {
    let (block, event_time, seq) = chain(at, log_index);
    PairEvent {
        pair: address.into(),
        kind,
        block_number: block,
        block_hash: format!("0x{block:x}_{address}"),
        tx_hash: format!("tx_{address}_{at}_{log_index}"),
        tx_index: 0,
        log_index,
        event_time_ms: event_time,
        available_at_ms: event_time + 999,
        seq,
    }
}

fn snapshot_row(address: &str, at: i64) -> TokenSnapshot {
    TokenSnapshot {
        token: format!("tok_{address}"),
        pair: address.into(),
        block_number: block_of(at),
        bytecode_hash: "0xcode".into(),
        name: "Token".into(),
        symbol: "TKN".into(),
        decimals: Some(18),
        total_supply: Some("1000000000000000000000000".into()),
        owner: None,
        creator: Some("creator".into()),
        reserve_token: Amount(10u128.pow(24)),
        reserve_quote: Amount(10u128.pow(19)),
        lp_burned_share_bps: Some(10_000),
        sellable: Sellable::Yes,
        buy_tax_bps: Some(0),
        sell_tax_bps: Some(0),
        method: "simulate_v1".into(),
        event_time_ms: at,
        available_at_ms: at,
        seq: 0,
    }
}

pub fn write_store(dir: &Path) {
    let store = Store::open(dir).unwrap();
    let (mut pairs, mut events, mut snaps) = (Vec::new(), Vec::new(), Vec::new());
    for (address, quote_wei) in [
        ("pair_a", 10u128.pow(19)),
        ("pair_b", 10u128.pow(18)),
        ("pair_c", 10u128.pow(19)),
    ] {
        pairs.push(pair_row(address, START + 5 * SEC));
        snaps.push(snapshot_row(address, START + 8 * SEC));
        let mut at = START + 6 * SEC;
        let mut k = 0u128;
        while at < END {
            events.push(event_row(
                address,
                at,
                0,
                PairEventKind::Swap {
                    sender: "router".into(),
                    to: format!("trader{k}"),
                    amount0_in: Amount(50),
                    amount1_in: Amount(0),
                    amount0_out: Amount(0),
                    amount1_out: Amount(10u128.pow(14)),
                },
            ));
            events.push(event_row(
                address,
                at,
                1,
                PairEventKind::Sync {
                    reserve0: Amount(10u128.pow(24) - k * 1_000),
                    reserve1: Amount(quote_wei + k * 10u128.pow(15)),
                },
            ));
            at += 3 * SEC;
            k += 1;
        }
    }
    let gap = Gap {
        source: "bsc".into(),
        table: Table::PairEvents,
        from_ms: START + 90 * SEC,
        to_ms: START + 100 * SEC,
        from_block: None,
        to_block: None,
        reason: format!("rpc exhausted at https://rpc.example/{SECRET}"),
        event_time_ms: START + 90 * SEC,
        available_at_ms: START + 100 * SEC,
        seq: 7,
    };
    store.append(&pairs).unwrap();
    store.append(&events).unwrap();
    store.append(&snaps).unwrap();
    store.append(&[gap]).unwrap();
}

fn intent(ctx: &Context, pair: &str, side: Side, amount: Amount) -> OrderIntent {
    OrderIntent {
        side,
        pair: pair.into(),
        token: format!("tok_{pair}"),
        reason: "scripted".into(),
        strategy: "scripted".into(),
        strategy_version: "1".into(),
        config_hash: "test".into(),
        input_cursor: ctx.cursor(),
        expiry_ms: ctx.now_ms() + 30 * SEC,
        max_spend: amount,
        min_receive: Amount(1),
        risk_budget: Amount(10u128.pow(16)),
    }
}

/// At +30 s buys pair_a and the thin pair_b; at +60 s buys pair_c and sells pair_a, after
/// setting `kill` (when given) just before, as an operator would.
pub struct Scripted {
    pub kill: Option<KillSwitch>,
    stage: u8,
}

impl Scripted {
    pub fn new(kill: Option<KillSwitch>) -> Self {
        Self { kill, stage: 0 }
    }
}

impl Strategy for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn version(&self) -> &str {
        "1"
    }

    fn on_event(&mut self, ctx: &Context, book: &PositionBook, event: &Event) -> Vec<OrderIntent> {
        let Event::Tick { .. } = event else {
            return Vec::new();
        };
        let t = ctx.now_ms() - START;
        let buy = |p: &str| intent(ctx, p, Side::Buy, Amount(10u128.pow(16)));
        if self.stage == 0 && t >= 30 * SEC {
            self.stage = 1;
            return vec![buy("pair_a"), buy("pair_b")];
        }
        if self.stage == 1 && t >= 60 * SEC {
            self.stage = 2;
            if let Some(k) = &self.kill {
                k.set(ctx.now_ms(), "test").unwrap();
            }
            let mut out = vec![buy("pair_c")];
            if let Some(p) = book.position("pair_a") {
                out.push(intent(ctx, "pair_a", Side::Sell, p.amount));
            }
            return out;
        }
        Vec::new()
    }
}

#[derive(Clone)]
pub struct FakeClock(pub Rc<Cell<i64>>);

impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.0.get()
    }

    fn sleep_ms(&self, ms: u64) {
        self.0.set(self.0.get() + ms as i64);
    }
}

/// Runs paper over the synthetic store with a fake clock that starts one minute into the
/// span, so the feed catches up in several windows and then follows "live".
pub fn paper_run(
    data: &Path,
    out: &Path,
    kill_dir: &Path,
    strategy: &mut dyn Strategy,
    alerter: &Rc<Alerter>,
) -> sim::Report {
    let store = Store::open_read_only(data).unwrap();
    let clock = FakeClock(Rc::new(Cell::new(START + 60 * SEC)));
    let mut feed = LiveFeed::new(
        move |a, b| read_window(&store, a, b, ReplayOptions::default()),
        Box::new(clock.clone()),
        LiveOptions {
            from_ms: START,
            until_ms: Some(END),
            lag_ms: SEC,
            poll_ms: SEC as u64,
            max_window_ms: 20 * SEC,
        },
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap()
    .on_window(stall_monitor(Rc::clone(alerter), 600 * SEC));
    let opts = PaperOptions {
        run_id: "test".into(),
        from_ms: START,
        out_dir: out.to_path_buf(),
        kill_switch: KillSwitch::new(kill_dir),
        status_every_ms: 0,
        reserve_blocks: 20,
    };
    run_paper(
        &mut feed,
        strategy,
        risk_config(),
        &sim_config(),
        ContextConfig::default(),
        &opts,
        alerter,
        &clock,
    )
    .unwrap()
}

pub fn replay_run(data: &Path, strategy: &mut dyn Strategy, from: i64, to: i64) -> sim::Report {
    let store = Store::open_read_only(data).unwrap();
    let mut feed = sim::ReplayFeed::new(&store, from, to, ReplayOptions::default()).unwrap();
    let mut approver = sim::RiskApprover::new(risk_config());
    sim::run(
        &mut feed,
        strategy,
        &mut approver,
        &sim_config(),
        ContextConfig::default(),
    )
    .unwrap()
}
