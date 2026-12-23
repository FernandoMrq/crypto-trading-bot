#![allow(clippy::unwrap_used)]

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;

use bot_core::{
    Amount, Cursor, Gap, Kline, KlineSource, Pair, PairEvent, PairEventKind, Sellable, Table,
    TokenSnapshot,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sim::Progress;
use sim::holdout::{HoldoutError, format_time_ms, parse_time_ms};
use sim::report::{
    ReplayRequest, ReportError, StrategyBuild, StrategyFactory, WalkForward, replay,
};
use store::{SegmentMeta, Store};
use strategies::{
    ExitConfig, Filters, KlineMomentum, KlineMomentumConfig, NewPair, NewPairConfig, NoTrade,
    OrderConfig,
};
use tempfile::TempDir;

const SEC: i64 = 1000;
const MIN: i64 = 60 * SEC;
const DAY: i64 = 24 * 60 * MIN;
/// 2026-11-27T00:00:00Z.
const D0: i64 = 20_784 * DAY;
const HOUR_END: i64 = D0 + 60 * MIN;
const BNB: u128 = 1_000_000_000_000_000_000;
const TOKENS: u128 = 1_000_000 * BNB;
const SIM_TOML: &str = include_str!("../../../config/sim.toml");
const RISK_TOML: &str = include_str!("../../../config/risk.toml");
/// The shipped placeholder: far in the future.
const HOLDOUT_TOML: &str = include_str!("../../../config/holdout.toml");
const LOCKED_TOML: &str = "from = \"2026-11-27T00:30:00Z\"\nto = \"2026-11-27T01:30:00Z\"\n";
const GOLDEN: &str = "tests/fixtures/golden_amm_metrics.json";

fn block_of(ms: i64) -> u64 {
    1_000 + ((ms - D0) / 450) as u64
}

/// Whole-second chain rows: knowable at the end of their second.
fn chain(ms: i64, log_index: u64) -> (u64, i64, i64, u64) {
    let block = block_of(ms);
    (block, ms, ms + 999, (block << 20) | log_index)
}

fn pair_row(pair: &str, ms: i64) -> Pair {
    let (block, event_time_ms, available_at_ms, seq) = chain(ms, 0);
    Pair {
        pair: pair.into(),
        token0: format!("tok_{pair}"),
        token1: "wbnb".into(),
        factory: "factory".into(),
        block_number: block,
        block_hash: format!("0x{block:x}"),
        tx_hash: format!("create_{pair}"),
        log_index: 0,
        event_time_ms,
        available_at_ms,
        seq,
    }
}

fn event_row(pair: &str, index: u64, ms: i64, kind: PairEventKind) -> PairEvent {
    let log_index = index * 10 + u64::from(matches!(kind, PairEventKind::Sync { .. }));
    let (block, event_time_ms, available_at_ms, seq) = chain(ms, log_index);
    PairEvent {
        pair: pair.into(),
        kind,
        block_number: block,
        block_hash: format!("0x{block:x}"),
        tx_hash: format!("tx_{pair}_{ms}"),
        tx_index: 0,
        log_index,
        event_time_ms,
        available_at_ms,
        seq,
    }
}

fn snapshot_row(pair: &str, ms: i64, sellable: Sellable) -> TokenSnapshot {
    TokenSnapshot {
        token: format!("tok_{pair}"),
        pair: pair.into(),
        block_number: block_of(ms),
        bytecode_hash: "0xcode".into(),
        name: "Token".into(),
        symbol: "TOK".into(),
        decimals: Some(18),
        total_supply: None,
        owner: None,
        creator: Some("creator".into()),
        reserve_token: Amount(TOKENS),
        reserve_quote: Amount(100 * BNB),
        lp_burned_share_bps: Some(10_000),
        sellable,
        buy_tax_bps: Some(100),
        sell_tax_bps: Some(100),
        method: "simulate_v1".into(),
        event_time_ms: ms,
        available_at_ms: ms,
        seq: 0,
    }
}

struct Scenario {
    pair: &'static str,
    created: i64,
    /// `None`: no snapshot, so the risk engine cannot measure the tax.
    sellable: Option<Sellable>,
    /// Quote reserve in BNB at an instant after creation.
    quote_bnb: fn(i64) -> u128,
}

fn flat(_: i64) -> u128 {
    100
}
/// +80% on the price at minute 6.
fn rises(ms: i64) -> u128 {
    if ms >= D0 + 6 * MIN { 180 } else { 100 }
}
/// Liquidity removed at minute 8, leaving 0.05 BNB.
fn rugs(ms: i64) -> u128 {
    if ms >= D0 + 8 * MIN { 0 } else { 100 }
}

const SCENARIOS: [Scenario; 5] = [
    Scenario {
        pair: "pair_a",
        created: D0 + MIN,
        sellable: Some(Sellable::Yes),
        quote_bnb: rises,
    },
    Scenario {
        pair: "pair_b",
        created: D0 + 90 * SEC,
        sellable: Some(Sellable::Yes),
        quote_bnb: rugs,
    },
    Scenario {
        pair: "pair_c",
        created: D0 + 2 * MIN,
        sellable: None,
        quote_bnb: flat,
    },
    Scenario {
        pair: "pair_d",
        created: D0 + 40 * MIN,
        sellable: Some(Sellable::Yes),
        quote_bnb: flat,
    },
    Scenario {
        pair: "pair_e",
        created: D0 + 41 * MIN,
        sellable: Some(Sellable::Unknown),
        quote_bnb: flat,
    },
];

fn write_amm_store(dir: &Path, with_gap: bool) -> Store {
    let store = Store::open(dir).unwrap();
    let (mut pairs, mut events, mut snapshots) = (Vec::new(), Vec::new(), Vec::new());
    for (n, s) in SCENARIOS.iter().enumerate() {
        let index = n as u64 + 1;
        pairs.push(pair_row(s.pair, s.created));
        if let Some(sellable) = s.sellable {
            snapshots.push(snapshot_row(s.pair, s.created + 10 * SEC, sellable));
        }
        let mut at = s.created + 5 * SEC;
        while at < HOUR_END {
            let quote = match (s.quote_bnb)(at) {
                0 => BNB / 20,
                bnb => bnb * BNB,
            };
            events.push(event_row(
                s.pair,
                index,
                at,
                PairEventKind::Sync {
                    reserve0: Amount(TOKENS),
                    reserve1: Amount(quote),
                },
            ));
            if (at - s.created) % (20 * SEC) == 5 * SEC {
                events.push(event_row(
                    s.pair,
                    index,
                    at,
                    PairEventKind::Swap {
                        sender: "router".into(),
                        to: format!("trader{}", at / SEC),
                        amount0_in: Amount(1_000),
                        amount1_in: Amount(0),
                        amount0_out: Amount(0),
                        amount1_out: Amount(1),
                    },
                ));
            }
            at += 10 * SEC;
        }
    }
    store.append(&pairs).unwrap();
    store.append(&events).unwrap();
    store.append(&snapshots).unwrap();
    if with_gap {
        store
            .append(&[Gap {
                source: "bsc".into(),
                table: Table::PairEvents,
                from_ms: D0 + 20 * MIN,
                to_ms: D0 + 25 * MIN,
                from_block: None,
                to_block: None,
                reason: "rpc exhausted".into(),
                event_time_ms: D0 + 20 * MIN,
                available_at_ms: D0 + 25 * MIN,
                seq: 1,
            }])
            .unwrap();
    }
    store
}

fn new_pair_config(slippage_bps: u32) -> NewPairConfig {
    NewPairConfig {
        order: OrderConfig {
            quote_token: "wbnb".into(),
            max_spend_wei: (BNB / 100),
            slippage_bps,
            expiry_ms: 30_000,
            unknown_tax_bps: 1000,
            tax_method: "simulate_v1".into(),
        },
        exits: ExitConfig {
            take_profit_bps: 5000,
            stop_loss_bps: 3000,
            max_hold_ms: 1_800_000,
            liquidity_drop_bps: 5000,
            retry_ms: 30_000,
        },
        min_age_ms: 120_000,
        max_age_ms: 600_000,
        max_data_age_ms: 15_000,
    }
}

fn kline_config() -> KlineMomentumConfig {
    KlineMomentumConfig {
        symbol: "BNBUSDT".into(),
        interval: "1m".into(),
        lookback: 5,
        hold_bars: 3,
        notional_wei: BNB / 100,
        cost_bps: 10,
        expiry_ms: 30_000,
    }
}

fn build(name: &str, slippage: Option<u32>) -> Result<StrategyBuild, String> {
    let slippage = slippage.unwrap_or(1500);
    let (strategy, config_hash): (Box<dyn bot_core::Strategy>, String) = match name {
        "no_trade" => {
            let s = NoTrade::new();
            let h = s.config_hash().to_owned();
            (Box::new(s), h)
        }
        "buy_every_new_pair" => {
            let s = NewPair::buy_every(new_pair_config(slippage));
            let h = s.config_hash().to_owned();
            (Box::new(s), h)
        }
        "filtered_new_pair" => {
            let s = NewPair::filtered(
                new_pair_config(slippage),
                Filters {
                    min_quote_liquidity_wei: 2 * BNB,
                    max_tax_bps: 500,
                    min_lp_burned_share_bps: 5000,
                    min_observed_sells: 3,
                },
            );
            let h = s.config_hash().to_owned();
            (Box::new(s), h)
        }
        "kline_momentum" => {
            let s = KlineMomentum::new(kline_config());
            let h = s.config_hash().to_owned();
            (Box::new(s), h)
        }
        other => return Err(format!("unknown strategy {other}")),
    };
    Ok(StrategyBuild {
        strategy,
        config_hash,
        kline_cost_bps: 10,
    })
}

fn request<'a>(
    store: &'a Store,
    factory: &'a StrategyFactory<'a>,
    runs_dir: &'a Path,
) -> ReplayRequest<'a> {
    ReplayRequest {
        store,
        factory,
        sim_toml: SIM_TOML,
        risk_toml: RISK_TOML,
        holdout_toml: HOLDOUT_TOML,
        from_ms: D0,
        to_ms: HOUR_END,
        seed: 7,
        latency_blocks: None,
        unlock_holdout: false,
        sweep: false,
        walk_forward: None,
        diagnostic_no_risk: false,
        runs_dir,
        now_ms: D0 + 123_456,
        progress: None,
    }
}

fn metrics_of(dir: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("metrics.json")).unwrap()).unwrap()
}

fn sha256(path: &Path) -> String {
    Sha256::digest(std::fs::read(path).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn wei(v: &Value) -> i128 {
    v["wei"].as_str().unwrap().parse().unwrap()
}

#[test]
fn golden_metrics_on_the_fixture_dataset() {
    let data = TempDir::new().unwrap();
    let runs = TempDir::new().unwrap();
    let store = write_amm_store(data.path(), true);
    let factory = |s| build("buy_every_new_pair", s);

    let summary = replay(&request(&store, &factory, runs.path())).unwrap();

    let actual = std::fs::read_to_string(summary.dir.join("metrics.json")).unwrap();
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join(GOLDEN);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&golden, &actual).unwrap();
    }
    assert_eq!(actual, std::fs::read_to_string(&golden).unwrap());

    // The golden file is checked against the story the dataset tells, not only itself.
    let m = metrics_of(&summary.dir);
    assert_eq!(m["kind"], "amm_replay");
    // A sold at a profit; B was rugged; C failed the risk engine's tax rule; D and E
    // are still open at the end.
    assert_eq!(m["unsellable_or_rugged_positions"], 1);
    assert_eq!(
        m["unsellable_or_rugged_loss"]["wei"],
        (BNB / 100).to_string()
    );
    assert_eq!(m["rejected_orders"]["risk: HighTax"], 1);
    assert_eq!(m["open_positions"]["count"], 2);
    assert_eq!(m["closed_trades"], 2);
    assert_eq!(m["winning_trades"], 1);
    assert_eq!(m["win_rate"], "0.5000");
    assert_eq!(m["trade_count"], 5, "four buys and A's sell");
    // Net = realized - cost of open positions + headline mark; the headline marks only
    // D (a Yes snapshot) at reserves, E (Unknown) at zero.
    let open = &m["open_positions"];
    assert_eq!(wei(&open["cost"]), 2 * (BNB / 100) as i128);
    assert!(wei(&open["marked_headline"]) > 0);
    assert!(wei(&open["marked_headline"]) < wei(&open["marked_at_reserves"]));
    assert_eq!(wei(&open["marked_at_zero"]), 0);
    assert_eq!(
        wei(&m["net_result"]),
        wei(&m["realized_result"]) - wei(&open["cost"]) + wei(&open["marked_headline"])
    );
    assert_eq!(
        wei(&m["net_result_marked_at_zero"]),
        wei(&m["realized_result"]) - wei(&open["cost"])
    );
    // Gross adds back gas, fees and tax, so it is never below net.
    assert!(wei(&m["gross_result"]) > wei(&m["net_result"]));
    assert!(m["disclaimer"].as_str().unwrap().contains("not a forecast"));
}

#[test]
fn a_run_writes_its_files_and_describes_its_inputs() {
    let data = TempDir::new().unwrap();
    let runs = TempDir::new().unwrap();
    let store = write_amm_store(data.path(), false);
    let factory = |s| build("filtered_new_pair", s);

    let dir = replay(&request(&store, &factory, runs.path())).unwrap().dir;

    for f in ["run.json", "trades.csv", "equity.csv", "metrics.json"] {
        assert!(dir.join(f).is_file(), "{f}");
    }
    let run: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("run.json")).unwrap()).unwrap();
    assert_eq!(run["strategy"], "filtered_new_pair");
    assert_eq!(run["strategy_version"], "1");
    assert_eq!(run["seed"], 7);
    assert_eq!(run["latency_blocks"], 4);
    assert_eq!(run["strategy_config_hash"].as_str().unwrap().len(), 64);
    assert_eq!(run["sim_config_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(run["risk_config_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(run["data_manifest_sha256"].as_str().unwrap().len(), 64);
    assert!(run.get("git_commit").is_some());
    let trades = std::fs::read_to_string(dir.join("trades.csv")).unwrap();
    assert!(trades.lines().count() > 1 && trades.contains(",filled,"));
    let m = metrics_of(&dir);
    assert!(m["win_rate"].is_string() || m["win_rate"].is_null());
    for word in ["profit", "guarantee", "will earn"] {
        let text = std::fs::read_to_string(dir.join("metrics.json")).unwrap();
        assert!(!text.to_lowercase().contains(word), "{word}");
    }
}

#[test]
fn identical_inputs_give_byte_identical_metrics() {
    let data = TempDir::new().unwrap();
    let store = write_amm_store(data.path(), true);
    let hashes: Vec<String> = (0..2)
        .map(|_| {
            let runs = TempDir::new().unwrap();
            let factory = |s| build("buy_every_new_pair", s);
            let dir = replay(&request(&store, &factory, runs.path())).unwrap().dir;
            sha256(&dir.join("metrics.json"))
        })
        .collect();

    assert_eq!(hashes[0], hashes[1]);

    // A different latency is a different run folder.
    let runs = TempDir::new().unwrap();
    let factory = |s| build("buy_every_new_pair", s);
    let base = replay(&request(&store, &factory, runs.path())).unwrap().dir;
    let mut req = request(&store, &factory, runs.path());
    req.latency_blocks = Some(20);
    assert_ne!(replay(&req).unwrap().dir, base);
}

#[test]
fn no_trade_has_no_trades_and_a_zero_result() {
    let data = TempDir::new().unwrap();
    let runs = TempDir::new().unwrap();
    let store = write_amm_store(data.path(), false);
    let factory = |s| build("no_trade", s);

    let m = replay(&request(&store, &factory, runs.path()))
        .unwrap()
        .metrics
        .unwrap();

    assert_eq!((m.trade_count, m.closed_trades, m.intents), (0, 0, 0));
    assert_eq!((m.net_result.wei.as_str(), m.win_rate), ("0", None));
    assert_eq!(m.net_result.bnb, "0.000000000000000000");
}

#[test]
fn gaps_in_the_range_are_flagged_with_their_total_time() {
    let runs = TempDir::new().unwrap();
    let factory = |s| build("no_trade", s);
    let (with, without) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let gapped = write_amm_store(with.path(), true);
    let clean = write_amm_store(without.path(), false);

    let g = replay(&request(&gapped, &factory, runs.path()))
        .unwrap()
        .metrics
        .unwrap()
        .gaps;
    let c = replay(&request(&clean, &factory, runs.path()))
        .unwrap()
        .metrics
        .unwrap()
        .gaps;

    assert!(g.flagged);
    assert_eq!((g.gaps_delivered, g.total_gap_ms), (1, 5 * MIN));
    assert_eq!(g.tables, ["pair_events"]);
    assert!(!c.flagged);
    assert_eq!((c.gaps_delivered, c.total_gap_ms), (0, 0));
}

#[test]
fn a_range_touching_the_holdout_is_refused_until_unlocked_and_logged() {
    let data = TempDir::new().unwrap();
    let runs = TempDir::new().unwrap();
    let store = write_amm_store(data.path(), false);
    let factory = |s| build("no_trade", s);
    let log = runs.path().join("holdout-access.log");
    let mut req = request(&store, &factory, runs.path());
    req.holdout_toml = LOCKED_TOML;

    let refused = replay(&req);
    assert!(
        matches!(
            refused,
            Err(ReportError::Holdout(HoldoutError::Locked { .. }))
        ),
        "{refused:?}"
    );
    assert!(!log.exists(), "a refusal logs nothing");
    assert_eq!(std::fs::read_dir(runs.path()).unwrap().count(), 0);

    // Touching only the last minute of the period is still touching it.
    req.from_ms = D0;
    req.to_ms = D0 + 30 * MIN + 1;
    assert!(replay(&req).is_err());
    // Ending exactly where the period starts is not.
    req.to_ms = D0 + 30 * MIN;
    assert!(replay(&req).is_ok());

    req.to_ms = HOUR_END;
    req.unlock_holdout = true;
    assert!(replay(&req).is_ok());
    assert!(replay(&req).is_ok());

    let text = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "one line per unlock: {text}");
    let line = lines[0];
    assert!(line.starts_with(
        "2026-11-27T00:02:03.456Z unlock range=2026-11-27T00:00:00.000Z..2026-11-27T01:00:00.000Z"
    ));
    for key in [
        "holdout=2026-11-27T00:30:00.000Z..2026-11-27T01:30:00.000Z",
        "strategy=no_trade",
        "strategy_config=",
        "sim_config=",
        "risk_config=",
        "holdout_config=",
    ] {
        assert!(line.contains(key), "{key} in {line}");
    }
}

#[test]
fn the_shipped_holdout_is_a_future_placeholder() {
    let h = sim::holdout::Holdout::from_toml(HOLDOUT_TOML).unwrap();

    assert_eq!(h.from_ms, parse_time_ms("2027-06-01").unwrap());
    assert!(h.intersects(
        parse_time_ms("2027-06-30").unwrap(),
        parse_time_ms("2027-08-01").unwrap()
    ));
    assert!(!h.intersects(D0, HOUR_END));
    assert!(
        sim::holdout::Holdout::from_toml("from = \"2027-07-01\"\nto = \"2027-06-01\"").is_err()
    );
}

#[test]
fn times_parse_from_rfc3339_dates_and_milliseconds() {
    assert_eq!(parse_time_ms("2026-11-27T00:00:00Z").unwrap(), D0);
    assert_eq!(parse_time_ms("2026-11-27T01:00:00+01:00").unwrap(), D0);
    assert_eq!(parse_time_ms("2026-11-27").unwrap(), D0);
    assert_eq!(parse_time_ms(&D0.to_string()).unwrap(), D0);
    assert!(parse_time_ms("yesterday").is_err());
    assert_eq!(format_time_ms(D0 + 1), "2026-11-27T00:00:00.001Z");
}

#[test]
fn the_sweep_has_one_row_per_latency_and_slippage_combination() {
    let data = TempDir::new().unwrap();
    let runs = TempDir::new().unwrap();
    let store = write_amm_store(data.path(), false);
    let factory = |s| build("buy_every_new_pair", s);
    let mut req = request(&store, &factory, runs.path());
    req.sweep = true;

    let dir = replay(&req).unwrap().dir;

    let text = std::fs::read_to_string(dir.join("sweep.csv")).unwrap();
    let mut lines = text.lines();
    assert!(
        lines
            .next()
            .unwrap()
            .starts_with("latency_blocks,slippage_bps,net_result_wei")
    );
    let keys: Vec<(String, String)> = lines
        .map(|l| {
            let c: Vec<&str> = l.split(',').collect();
            (c[0].to_owned(), c[1].to_owned())
        })
        .collect();
    let expected: Vec<(String, String)> = ["2", "4", "8", "20"]
        .iter()
        .flat_map(|l| ["500", "1500", "3000"].map(|s| ((*l).to_owned(), s.to_owned())))
        .collect();
    assert_eq!(keys, expected);
    assert_eq!(keys.iter().collect::<BTreeSet<_>>().len(), 12);
    assert!(
        dir.join("metrics.json").is_file(),
        "the base run is still written"
    );
}

/// Runs `req` with and without progress; returns `file` of both runs and the lines.
fn with_progress(req: &mut ReplayRequest, file: &str) -> (String, String, Vec<Value>) {
    let read = |dir: std::path::PathBuf| std::fs::read_to_string(dir.join(file)).unwrap();
    let quiet = read(replay(req).unwrap().dir);
    let lines = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&lines);
    let progress = Progress::new(move |l| sink.borrow_mut().push(l.to_owned()));
    let loud_runs = TempDir::new().unwrap();
    let loud = read(
        replay(&ReplayRequest {
            progress: Some(&progress),
            runs_dir: loud_runs.path(),
            ..*req
        })
        .unwrap()
        .dir,
    );
    let lines = lines
        .borrow()
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    (quiet, loud, lines)
}

fn counts(lines: &[Value]) -> Vec<[u64; 4]> {
    lines
        .iter()
        .map(|l| ["step", "steps", "done", "total"].map(|k| l[k].as_u64().unwrap()))
        .collect()
}

#[test]
fn progress_counts_the_hours_of_every_pass_and_changes_no_result() {
    let data = TempDir::new().unwrap();
    let runs = TempDir::new().unwrap();
    let store = write_amm_store(data.path(), false);
    let factory = |s| build("buy_every_new_pair", s);
    let mut req = request(&store, &factory, runs.path());
    req.to_ms = D0 + 90 * MIN;
    req.sweep = true;

    let (quiet, loud, lines) = with_progress(&mut req, "sweep.csv");

    assert_eq!(quiet, loud);
    // The base run and 12 variants, each one full hour and one partial one.
    let expected: Vec<[u64; 4]> = (1..=26u64).map(|d| [d.div_ceil(2), 13, d, 26]).collect();
    assert_eq!(counts(&lines), expected);

    req.sweep = false;
    req.to_ms = D0 + 3 * DAY;
    req.walk_forward = Some(WalkForward {
        window_days: 1,
        step_days: 1,
    });

    let (quiet, loud, lines) = with_progress(&mut req, "walk_forward.csv");

    assert_eq!(quiet, loud);
    let expected: Vec<[u64; 4]> = (1..=48u64).map(|d| [d.div_ceil(24), 2, d, 48]).collect();
    assert_eq!(counts(&lines), expected);
}

#[test]
fn walk_forward_windows_are_chronological_and_their_tests_never_overlap() {
    let wf = WalkForward {
        window_days: 3,
        step_days: 2,
    };
    let windows = wf.windows(D0, D0 + 10 * DAY);

    assert_eq!(windows.len(), 3);
    for w in &windows {
        assert_eq!(w.train.1, w.test.0, "test follows its history");
        assert_eq!(w.train.1 - w.train.0, 3 * DAY);
        assert_eq!(w.test.1 - w.test.0, 2 * DAY);
    }
    for pair in windows.windows(2) {
        assert!(pair[0].test.1 <= pair[1].test.0, "no overlap");
        assert!(pair[0].test.0 < pair[1].test.0, "chronological");
    }
    assert!(windows.last().unwrap().test.1 <= D0 + 10 * DAY);
    assert!(wf.windows(D0, D0 + 5 * DAY - 1).is_empty());
}

#[test]
fn walk_forward_replays_each_test_portion_and_writes_one_row_per_window() {
    let data = TempDir::new().unwrap();
    let runs = TempDir::new().unwrap();
    let store = write_amm_store(data.path(), false);
    let factory = |s| build("no_trade", s);
    let mut req = request(&store, &factory, runs.path());
    req.to_ms = D0 + 4 * DAY;
    req.walk_forward = Some(WalkForward {
        window_days: 1,
        step_days: 1,
    });

    let summary = replay(&req).unwrap();

    assert!(summary.metrics.is_none());
    let text = std::fs::read_to_string(summary.dir.join("walk_forward.csv")).unwrap();
    let rows: Vec<Vec<&str>> = text
        .lines()
        .skip(1)
        .map(|l| l.split(',').collect())
        .collect();
    assert_eq!(rows.len(), 3);
    let tests: Vec<(i64, i64)> = rows
        .iter()
        .map(|c| (c[3].parse().unwrap(), c[4].parse().unwrap()))
        .collect();
    assert_eq!(
        tests,
        [
            (D0 + DAY, D0 + 2 * DAY),
            (D0 + 2 * DAY, D0 + 3 * DAY),
            (D0 + 3 * DAY, D0 + 4 * DAY)
        ]
    );
    let mut short = request(&store, &factory, runs.path());
    short.walk_forward = Some(WalkForward {
        window_days: 5,
        step_days: 5,
    });
    assert!(matches!(replay(&short), Err(ReportError::Config(_))));
    req.sweep = true;
    assert!(matches!(replay(&req), Err(ReportError::Config(_))));
}

fn bar(i: i64, high: &str, close: &str, volume: &str) -> Kline {
    let open = D0 + i * MIN;
    Kline {
        symbol: "BNBUSDT".into(),
        interval: "1m".into(),
        open_time_ms: open,
        close_time_ms: open + MIN - 1,
        open: close.into(),
        high: high.into(),
        low: close.into(),
        close: close.into(),
        volume: volume.into(),
        quote_volume: "1".into(),
        trades: 1,
        source: KlineSource::Archive,
        event_time_ms: open,
        available_at_ms: open + MIN,
        seq: 0,
    }
}

#[test]
fn kline_momentum_is_valued_at_bar_closes_and_labelled_as_an_engine_check() {
    let data = TempDir::new().unwrap();
    let runs = TempDir::new().unwrap();
    let store = Store::open(data.path()).unwrap();
    let mut bars: Vec<Kline> = (0..5).map(|i| bar(i, "100.5", "100.0", "10.0")).collect();
    bars.push(bar(5, "103.0", "102.00000000", "50.0"));
    bars.extend([
        bar(6, "103.0", "102.5", "5.0"),
        bar(7, "103.0", "102.7", "5.0"),
        bar(8, "103.1", "103.02000000", "5.0"),
    ]);
    store.append(&bars).unwrap();
    let factory = |s| build("kline_momentum", s);

    let m = replay(&request(&store, &factory, runs.path()))
        .unwrap()
        .metrics
        .unwrap();

    assert_eq!(m.kind, "kline_engine_check");
    assert!(m.label.contains("Not a tradable result"));
    // Entry 102.00, exit 103.02: +100 bps, minus 10 bps on each side, on 0.01 BNB.
    assert_eq!(m.realized_result.wei, "80000000000000");
    assert_eq!(m.net_result.wei, "80000000000000");
    assert_eq!(
        (m.trade_count, m.closed_trades, m.win_rate.as_deref()),
        (2, 1, Some("1.0000"))
    );
    assert_eq!(m.gas.wei, "0");
    assert_eq!(m.dex_fee_estimate.wei, "20000000000000");
    assert_eq!(m.gross_result.wei, "100000000000000");
}

fn segment(store: &Store, tag: u8, from_ms: i64, to_ms: i64) {
    store
        .write_raw(
            SegmentMeta {
                source: "test".into(),
                kind: "rows".into(),
                cursor_from: Cursor::new(from_ms, 0),
                cursor_to: Cursor::new(to_ms, 0),
                retrieved_at_ms: 0,
                source_revision: None,
            },
            &[tag],
        )
        .unwrap();
}

fn manifest_of(store: &Store, runs: &Path) -> (String, u64) {
    let factory = |s| build("no_trade", s);
    let dir = replay(&request(store, &factory, runs)).unwrap().dir;
    let run: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("run.json")).unwrap()).unwrap();
    (
        run["data_manifest_sha256"].as_str().unwrap().to_owned(),
        run["data_manifest_segments"].as_u64().unwrap(),
    )
}

#[test]
fn the_manifest_hash_covers_only_segments_that_intersect_the_range() {
    let data = TempDir::new().unwrap();
    let runs = TempDir::new().unwrap();
    let store = write_amm_store(data.path(), false);
    segment(&store, 1, D0 + 10 * MIN, D0 + 20 * MIN);
    let (inside, n) = manifest_of(&store, runs.path());
    assert_eq!(n, 1);

    segment(&store, 2, D0 + 2 * DAY, D0 + 3 * DAY);
    segment(&store, 3, D0 - 3 * DAY, D0 - 1);
    assert_eq!(manifest_of(&store, runs.path()), (inside.clone(), 1));

    // Starting exactly at the range end counts as outside (the end is exclusive).
    segment(&store, 4, HOUR_END, HOUR_END + MIN);
    assert_eq!(manifest_of(&store, runs.path()).1, 1);

    segment(&store, 5, D0 - DAY, D0 + MIN);
    let (after, n) = manifest_of(&store, runs.path());
    assert_eq!(n, 2);
    assert_ne!(after, inside);
}
