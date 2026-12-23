#![allow(clippy::unwrap_used)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;

use arrow::array::{Array, Int64Array, StringArray};
use bot_core::{
    Amount, Cursor, Gap, Kline, KlineSource, OrderIntent, Pair, PairEvent, PairEventKind, Sellable,
    Side, Table, TokenSnapshot,
};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use sim::dataset::{
    BuildRequest, DatasetError, ExportColumn, ExportRequest, FeatureRow, build_dataset,
    collect_features, export_features, feature_set_from_toml, write_features,
};
use sim::holdout::HoldoutError;
use sim::labels::{LabelClass, ProbeBuild, classify};
use sim::splits::{Role, walk_forward};
use sim::{Fill, Outcome, Progress};
use store::Store;
use strategies::{ExitConfig, NewPair, NewPairConfig, OrderConfig};
use tempfile::TempDir;

const SEC: i64 = 1000;
const MIN: i64 = 60 * SEC;
/// 2026-11-27T00:00:00Z.
const D0: i64 = 20_419 * 24 * 60 * MIN;
const END: i64 = D0 + 240 * MIN;
const MAX_HOLD: i64 = 30 * MIN;
const BNB: u128 = 10u128.pow(18);

const FEATURES_TOML: &str = r#"
quote_token = "wbnb"
decision_ages_ms = [120000, 300000]
windows_ms = [60000]
market_symbols = ["BNBUSDT"]
kline_interval = "1m"
kline_windows = [5]
snapshot_methods = ["simulate_v1"]
"#;
const LABELS_TOML: &str = "settle_grace_ms = 60000\nfolds = 2\nembargo_extra_ms = 0\n";

fn sim_toml() -> String {
    let text = include_str!("../../../config/sim.toml");
    assert!(text.contains("min_sell_evidence = 3"));
    text.replace("min_sell_evidence = 3", "min_sell_evidence = 1")
}

/// Locks nothing the data touches unless a test says so.
fn holdout_toml(from_min: i64, to_min: i64) -> String {
    format!(
        "from = \"{}\"\nto = \"{}\"\n",
        D0 + from_min * MIN,
        D0 + to_min * MIN
    )
}

fn probe(min_age_ms: i64, max_age_ms: i64) -> Result<ProbeBuild, String> {
    let s = NewPair::buy_every(NewPairConfig {
        order: OrderConfig {
            quote_token: "wbnb".into(),
            max_spend_wei: BNB / 100,
            slippage_bps: 1500,
            expiry_ms: 30_000,
            unknown_tax_bps: 1000,
            tax_method: "simulate_v1".into(),
        },
        exits: ExitConfig {
            take_profit_bps: 5000,
            stop_loss_bps: 3000,
            max_hold_ms: MAX_HOLD,
            liquidity_drop_bps: 5000,
            retry_ms: 30_000,
        },
        min_age_ms,
        max_age_ms,
        max_data_age_ms: 15_000,
    });
    Ok(ProbeBuild {
        config_hash: s.config_hash().to_owned(),
        max_hold_ms: MAX_HOLD,
        strategy: Box::new(s),
    })
}

#[derive(Clone)]
struct Data {
    klines: Vec<Kline>,
    pairs: Vec<Pair>,
    events: Vec<PairEvent>,
    snapshots: Vec<TokenSnapshot>,
    gaps: Vec<Gap>,
}

fn block_of(ms: i64) -> u64 {
    1_000 + ((ms - D0) / 450) as u64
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
        block_hash: format!("0x{block:x}"),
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
        block_hash: format!("0x{block:x}"),
        tx_hash: format!("tx_{address}_{at}"),
        tx_index: 0,
        log_index,
        event_time_ms: event_time,
        available_at_ms: event_time + 999,
        seq,
    }
}

#[derive(Clone, Copy)]
enum Shape {
    /// Quote reserve 10 BNB, then 20 BNB from 200 s on; sells by others throughout.
    Wins,
    /// 10 BNB, then 6 BNB from 200 s on.
    Loses,
    /// Like `Loses`, but nobody else sells after 100 s: no evidence the token can be sold.
    Trapped,
    /// One `Sync`, then silence: no fresh reserves to buy against.
    Silent,
    /// Steady 10 BNB.
    Steady,
}

/// Pair events every 10 s from creation until 36 minutes after it.
/// `slot` keeps log indexes unique across pairs, as on a real chain (the store dedupes on
/// block hash and log index).
fn add_pair(data: &mut Data, slot: u64, address: &str, created_min: i64, shape: Shape) {
    let created = D0 + created_min * MIN;
    data.pairs.push(pair_row(address, created));
    let steps = if matches!(shape, Shape::Silent) {
        1
    } else {
        216
    };
    for k in 1..=steps {
        let at = created + k * 10 * SEC;
        let age = at - created;
        let quote = match shape {
            Shape::Wins if age >= 200 * SEC => 20 * BNB,
            Shape::Loses | Shape::Trapped if age >= 200 * SEC => 6 * BNB,
            _ => 10 * BNB,
        };
        let others_sell = !matches!(shape, Shape::Silent)
            && !(matches!(shape, Shape::Trapped) && age > 100 * SEC)
            && k % 2 == 0;
        if others_sell {
            data.events.push(event_row(
                address,
                at,
                slot * 2,
                PairEventKind::Swap {
                    sender: "router".into(),
                    to: format!("trader{k}"),
                    amount0_in: Amount(100_000_000),
                    amount1_in: Amount(0),
                    amount0_out: Amount(0),
                    amount1_out: Amount(100_000_000_000_000),
                },
            ));
        }
        data.events.push(event_row(
            address,
            at,
            slot * 2 + 1,
            PairEventKind::Sync {
                reserve0: Amount(1_000_000_000_000),
                reserve1: Amount(quote),
            },
        ));
    }
}

/// Minutes after `D0`. w, l, u, n train fold 1 of the first fold pair; e and the fillers f1..f6
/// sit in embargo and validation; g (175) is hit by the gap at 190-195; w2 (100) and x (140)
/// are clean; late (230) has no closed horizon.
fn world() -> Data {
    let mut data = Data {
        klines: Vec::new(),
        pairs: Vec::new(),
        events: Vec::new(),
        snapshots: Vec::new(),
        gaps: Vec::new(),
    };
    for (slot, (name, minute, shape)) in [
        ("w", 10, Shape::Wins),
        ("l", 20, Shape::Loses),
        ("u", 30, Shape::Trapped),
        ("n", 40, Shape::Silent),
        ("e", 55, Shape::Steady),
        ("f1", 62, Shape::Steady),
        ("f2", 64, Shape::Steady),
        ("f3", 66, Shape::Steady),
        ("f4", 68, Shape::Steady),
        ("f5", 70, Shape::Steady),
        ("f6", 72, Shape::Steady),
        ("w2", 100, Shape::Wins),
        ("x", 140, Shape::Wins),
        ("g", 175, Shape::Steady),
        ("late", 230, Shape::Steady),
    ]
    .into_iter()
    .enumerate()
    {
        add_pair(&mut data, slot as u64 + 1, name, minute, shape);
    }
    let (from, to) = (D0 + 190 * MIN, D0 + 195 * MIN);
    data.gaps.push(Gap {
        source: "bsc".into(),
        table: Table::PairEvents,
        from_ms: from,
        to_ms: to,
        from_block: None,
        to_block: None,
        reason: "rpc exhausted".into(),
        event_time_ms: from,
        available_at_ms: to,
        seq: 0,
    });
    for minute in 0..=241 {
        let open = D0 + minute * MIN;
        data.klines.push(Kline {
            symbol: "BNBUSDT".into(),
            interval: "1m".into(),
            open_time_ms: open,
            close_time_ms: open + MIN - 1,
            open: "600".into(),
            high: "601".into(),
            low: "599".into(),
            close: format!("{}", 600 + minute % 7),
            volume: "1".into(),
            quote_volume: "1".into(),
            trades: 1,
            source: KlineSource::Archive,
            event_time_ms: open,
            available_at_ms: open + MIN,
            seq: 0,
        });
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

fn bits(rows: &[FeatureRow]) -> Vec<(String, usize, i64, Vec<Option<u64>>)> {
    rows.iter()
        .map(|r| {
            (
                r.pair.clone(),
                r.age_index,
                r.decision_ms,
                r.values.iter().map(|v| v.map(f64::to_bits)).collect(),
            )
        })
        .collect()
}

#[test]
fn features_before_t_are_identical_when_the_store_is_cut_at_t() {
    let set = feature_set_from_toml(FEATURES_TOML).unwrap();
    let data = world();
    let dir = TempDir::new().unwrap();
    let full = collect_features(&data.write(dir.path()), &set, (D0, END)).unwrap();

    for t in [D0 + 14 * MIN, D0 + 40 * MIN, D0 + 101 * MIN, D0 + 123 * MIN] {
        let expected: Vec<_> = full
            .iter()
            .filter(|r| r.decision_ms <= t)
            .cloned()
            .collect();
        assert!(
            expected
                .iter()
                .any(|r| r.values.iter().flatten().count() > 3),
            "the canary would be vacuous before {t}"
        );
        let cut_dir = TempDir::new().unwrap();
        let cut_store = data.truncated(t).write(cut_dir.path());
        let cut: Vec<_> = collect_features(&cut_store, &set, (D0, t + 1))
            .unwrap()
            .into_iter()
            .filter(|r| r.decision_ms <= t)
            .collect();
        assert_eq!(bits(&cut), bits(&expected), "features before {t} changed");
    }
}

fn labelled_classes(data: &Data) -> BTreeMap<(String, usize), String> {
    let dir = TempDir::new().unwrap();
    let out = TempDir::new().unwrap();
    let store = data.write(dir.path());
    let summary = build(&store, out.path(), (D0, END), false).unwrap();
    let file = std::fs::File::open(summary.dir.join("labels.parquet")).unwrap();
    let batches = ParquetRecordBatchReaderBuilder::try_new(file)
        .unwrap()
        .build()
        .unwrap();
    let classes: Vec<String> = batches
        .flat_map(|b| {
            let b = b.unwrap();
            let col = b.column(1).as_any().downcast_ref::<StringArray>().unwrap();
            (0..col.len())
                .map(|i| col.value(i).to_owned())
                .collect::<Vec<_>>()
        })
        .collect();
    let set = feature_set_from_toml(FEATURES_TOML).unwrap();
    let rows = collect_features(&store, &set, (D0, END)).unwrap();
    rows.iter()
        .zip(classes)
        .map(|(r, c)| ((r.pair.clone(), r.age_index), c))
        .collect()
}

fn build(
    store: &Store,
    out: &Path,
    (from_ms, to_ms): (i64, i64),
    unlock: bool,
) -> Result<sim::dataset::BuildSummary, DatasetError> {
    build_with(
        store,
        out,
        (from_ms, to_ms),
        unlock,
        &holdout_toml(1_000, 1_010),
        FEATURES_TOML,
    )
}

fn build_with(
    store: &Store,
    out: &Path,
    (from_ms, to_ms): (i64, i64),
    unlock: bool,
    holdout: &str,
    features: &str,
) -> Result<sim::dataset::BuildSummary, DatasetError> {
    build_dataset(&BuildRequest {
        store,
        features_toml: features,
        labels_toml: LABELS_TOML,
        sim_toml: &sim_toml(),
        holdout_toml: holdout,
        probe: &probe,
        from_ms,
        to_ms,
        unlock_holdout: unlock,
        out_dir: out,
        runs_dir: out,
        now_ms: D0,
        progress: None,
    })
}

#[test]
fn labels_follow_the_fill_model_and_the_shared_exits() {
    let classes = labelled_classes(&world());
    let at = |pair: &str, age: usize| classes[&(pair.to_owned(), age)].as_str();

    assert_eq!(at("w", 0), "win", "bought at 2 min, sold into a 2x pool");
    assert_eq!(
        at("w", 1),
        "loss",
        "bought at 5 min after the jump: fees and gas only"
    );
    assert_eq!(at("l", 0), "loss");
    assert_eq!(at("u", 0), "unsellable", "no other seller after the buy");
    assert_eq!(at("n", 0), "no_fill", "no fresh reserves to buy against");
    assert_eq!(at("w2", 0), "win");
    assert_eq!(at("x", 0), "win");
    assert_eq!(
        at("g", 0),
        "unknown",
        "a pair-data gap sits inside its horizon"
    );
    assert_eq!(
        at("late", 0),
        "unknown",
        "its horizon closes after the data ends"
    );
}

fn fill(side: Side, outcome: Outcome, amount_in: u128, amount_out: u128, at: i64) -> Fill {
    Fill {
        cursor: Cursor::end_of(at),
        intent: OrderIntent {
            side,
            pair: "p".into(),
            token: "t".into(),
            reason: String::new(),
            strategy: "probe".into(),
            strategy_version: "1".into(),
            config_hash: "h".into(),
            input_cursor: Cursor::end_of(at),
            expiry_ms: at + 1,
            max_spend: Amount(amount_in),
            min_receive: Amount(0),
            risk_budget: Amount(amount_in),
        },
        decided_block: Some(1),
        executed_block: Some(1),
        amount_in: Amount(amount_in),
        amount_out: Amount(amount_out),
        gas_wei: Amount(10),
        tax_bps_used: 0,
        outcome,
    }
}

#[test]
fn a_label_is_refused_before_its_horizon_closed_even_if_the_trade_finished() {
    let fills = [
        fill(Side::Buy, Outcome::Filled, 100, 50, 1_000),
        fill(Side::Sell, Outcome::Filled, 50, 300, 2_000),
    ];
    let refs: Vec<&Fill> = fills.iter().collect();

    let open = classify(1_000, 10_000, 9_999, &[], &refs);
    let closed = classify(1_000, 10_000, 10_000, &[], &refs);
    let gapped = classify(1_000, 10_000, 20_000, &[(5_000, 6_000)], &refs);
    let clear_gap = classify(1_000, 10_000, 20_000, &[(10_001, 11_000)], &refs);

    assert_eq!(open.class, LabelClass::Unknown);
    assert_eq!(
        (closed.class, closed.net_wei),
        (LabelClass::Win, 300 - 100 - 20)
    );
    assert_eq!(gapped.class, LabelClass::Unknown);
    assert_eq!(clear_gap.class, LabelClass::Win);
}

#[test]
fn a_sell_after_the_horizon_does_not_count() {
    let fills = [
        fill(Side::Buy, Outcome::Filled, 100, 50, 1_000),
        fill(Side::Sell, Outcome::Filled, 50, 300, 10_500),
    ];
    let refs: Vec<&Fill> = fills.iter().collect();

    let label = classify(1_000, 10_000, 20_000, &[], &refs);

    assert_eq!(label.class, LabelClass::Unsellable);
    assert_eq!(label.net_wei, -100 - 10);
}

#[test]
fn the_embargo_keeps_every_training_label_closed_before_validation_starts() {
    let horizon = 31 * MIN;
    let times: Vec<i64> = (0..12).map(|i| D0 + i * 20 * MIN).collect();
    let folds = walk_forward(&times, 2, horizon, horizon).unwrap();

    for f in &folds {
        // The latest training decision still closes its label before validation.
        assert!(f.train_until_ms + horizon <= f.valid_from_ms);
        assert!(f.role(f.train_until_ms).is_some());
        assert!(
            f.role(f.train_until_ms + 1).is_none(),
            "embargo rows belong to no side"
        );
        assert!(f.role(f.valid_from_ms).is_some());
        let mut trained = times.iter().filter(|t| f.role(**t) == Some(Role::Train));
        assert!(trained.clone().count() > 0);
        assert!(trained.all(|t| t + horizon <= f.valid_from_ms));
    }
    assert_eq!(folds[0].valid_to_ms, folds[1].valid_from_ms);
    assert_eq!(folds[1].valid_to_ms, i64::MAX);
    assert!(
        folds[1].valid_from_ms > folds[0].valid_from_ms,
        "folds move forward in time"
    );
    assert!(walk_forward(&times, 2, horizon, horizon - 1).is_err());
    assert!(walk_forward(&times, 0, horizon, horizon).is_err());
    assert!(walk_forward(&times[..2], 2, horizon, horizon).is_err());
}

#[test]
fn build_progress_counts_every_pass_and_changes_no_file() {
    let dir = TempDir::new().unwrap();
    let store = world().write(dir.path());
    let (quiet_out, loud_out) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let lines = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&lines);
    let progress = Progress::new(move |l| sink.borrow_mut().push(l.to_owned()));

    let quiet = build(&store, quiet_out.path(), (D0, END), false).unwrap();
    let loud = build_dataset(&BuildRequest {
        store: &store,
        features_toml: FEATURES_TOML,
        labels_toml: LABELS_TOML,
        sim_toml: &sim_toml(),
        holdout_toml: &holdout_toml(1_000, 1_010),
        probe: &probe,
        from_ms: D0,
        to_ms: END,
        unlock_holdout: false,
        out_dir: loud_out.path(),
        runs_dir: loud_out.path(),
        now_ms: D0,
        progress: Some(&progress),
    })
    .unwrap();

    assert_eq!(quiet.dataset_id, loud.dataset_id);
    for name in [
        "features.parquet",
        "text.parquet",
        "labels.parquet",
        "folds.parquet",
    ] {
        assert_eq!(
            std::fs::read(quiet.dir.join(name)).unwrap(),
            std::fs::read(loud.dir.join(name)).unwrap(),
            "{name}"
        );
    }
    // Four hours of data: one pass for the features and one per decision age.
    let expected: Vec<String> = (1..=12u32)
        .map(|d| {
            format!(
                r#"{{"step":{},"steps":3,"done":{d},"total":12}}"#,
                d.div_ceil(4)
            )
        })
        .collect();
    assert_eq!(*lines.borrow(), expected);
}

#[test]
fn build_reports_folds_embargo_and_a_stable_identifier() {
    let dir = TempDir::new().unwrap();
    let store = world().write(dir.path());
    let (a, b) = (TempDir::new().unwrap(), TempDir::new().unwrap());

    let first = build(&store, a.path(), (D0, END), false).unwrap();
    let again = build(&store, b.path(), (D0, END), false).unwrap();
    let other = build_with(
        &store,
        b.path(),
        (D0, END),
        false,
        &holdout_toml(1_000, 1_010),
        &FEATURES_TOML.replace("[60000]", "[120000]"),
    )
    .unwrap();

    assert_eq!(first.dataset_id, again.dataset_id);
    assert_ne!(first.dataset_id, other.dataset_id);
    assert_eq!(first.embargo_ms, 31 * MIN);
    assert_eq!(first.horizon_ms, 31 * MIN);
    assert_eq!(first.folds.len(), 2);
    for f in &first.folds {
        assert!(f.train.values().sum::<u64>() > 0 && f.valid.values().sum::<u64>() > 0);
        assert_eq!(
            f.train["unknown"] + f.valid["unknown"],
            0,
            "unknown is no fold member"
        );
    }
    assert_eq!(first.classes["unknown"], 4, "g and late, two ages each");
    assert_eq!(
        std::fs::read(first.dir.join("features.parquet")).unwrap(),
        std::fs::read(again.dir.join("features.parquet")).unwrap()
    );
    assert_eq!(
        std::fs::read(first.dir.join("text.parquet")).unwrap(),
        std::fs::read(again.dir.join("text.parquet")).unwrap()
    );
    for name in [
        "labels.parquet",
        "folds.parquet",
        "text.parquet",
        "summary.json",
    ] {
        assert!(first.dir.join(name).exists(), "{name}");
    }
}

fn text_snapshot(pair: &str, at_ms: i64, block: u64, name: &str, symbol: &str) -> TokenSnapshot {
    TokenSnapshot {
        token: format!("tok_{pair}"),
        pair: pair.into(),
        block_number: block,
        bytecode_hash: "0xcode".into(),
        name: name.into(),
        symbol: symbol.into(),
        decimals: Some(18),
        total_supply: None,
        owner: None,
        creator: Some("0xcreator".into()),
        reserve_token: Amount(1),
        reserve_quote: Amount(1),
        lp_burned_share_bps: Some(10_000),
        sellable: Sellable::Yes,
        buy_tax_bps: Some(0),
        sell_tax_bps: Some(0),
        method: "simulate_v1".into(),
        event_time_ms: at_ms - 1000,
        available_at_ms: at_ms,
        seq: block,
    }
}

type TextRows = Vec<(i64, Option<String>, Option<String>)>;

fn read_text(dir: &Path) -> TextRows {
    let file = std::fs::File::open(dir.join("text.parquet")).unwrap();
    let batches = ParquetRecordBatchReaderBuilder::try_new(file)
        .unwrap()
        .build()
        .unwrap();
    let mut out = Vec::new();
    for batch in batches {
        let batch = batch.unwrap();
        let id = batch
            .column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        let name = batch
            .column(1)
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();
        let symbol = batch
            .column(2)
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();
        for i in 0..batch.num_rows() {
            out.push((
                id.value(i),
                (!name.is_null(i)).then(|| name.value(i).to_owned()),
                (!symbol.is_null(i)).then(|| symbol.value(i).to_owned()),
            ));
        }
    }
    out
}

#[test]
fn text_sidecar_uses_only_snapshots_delivered_by_the_decision_time() {
    let dir = TempDir::new().unwrap();
    let mut data = world();
    let store_probe = data.clone().write(dir.path());
    let set = feature_set_from_toml(FEATURES_TOML).unwrap();
    let rows = collect_features(&store_probe, &set, (D0, END)).unwrap();
    let w0 = rows
        .iter()
        .enumerate()
        .find(|(_, r)| r.pair == "w" && r.age_index == 0)
        .unwrap();
    let w1 = rows
        .iter()
        .enumerate()
        .find(|(_, r)| r.pair == "w" && r.age_index == 1)
        .unwrap();
    let (w0_id, w0_at) = (w0.0, w0.1.decision_ms);
    let (w1_id, w1_at) = (w1.0, w1.1.decision_ms);
    // At the exact decision time: visible. Between the two decisions: newest for age 1.
    // After the last decision: future, never visible.
    data.snapshots
        .push(text_snapshot("w", w0_at, 1, "Old Name", "OLD"));
    data.snapshots
        .push(text_snapshot("w", w0_at + 1, 2, "New Name", "NEW"));
    data.snapshots
        .push(text_snapshot("w", w1_at + 1, 3, "Future", "FUT"));

    let out = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let store = data.write(store_dir.path());
    let summary = build(&store, out.path(), (D0, END), false).unwrap();
    let text = read_text(&summary.dir);
    assert_eq!(text.len(), rows.len());
    assert_eq!(
        text[w0_id],
        (w0_id as i64, Some("Old Name".into()), Some("OLD".into()))
    );
    assert_eq!(
        text[w1_id],
        (w1_id as i64, Some("New Name".into()), Some("NEW".into()))
    );
    assert!(text.iter().any(|(_, n, s)| n.is_none() && s.is_none()));
    assert!(
        text.iter()
            .all(|(_, n, s)| n.as_deref() != Some("Future") && s.as_deref() != Some("FUT"))
    );
}

#[test]
fn text_sidecar_is_deterministic_and_cut_at_t_leaves_earlier_rows_unchanged() {
    let mut data = world();
    let probe_dir = TempDir::new().unwrap();
    let probe_store = data.clone().write(probe_dir.path());
    let set = feature_set_from_toml(FEATURES_TOML).unwrap();
    let rows = collect_features(&probe_store, &set, (D0, END)).unwrap();
    let early = rows
        .iter()
        .find(|r| r.pair == "x" && r.age_index == 0)
        .unwrap();
    let cut = early.decision_ms;
    // Delivered before the cut; a much later snapshot is cut away.
    data.snapshots
        .push(text_snapshot("x", cut - 1, 1, "Early", "EAR"));
    data.snapshots
        .push(text_snapshot("x", cut + 1, 2, "Late", "LATE"));
    let dir = TempDir::new().unwrap();
    let store = data.write(dir.path());
    let (out_a, out_b, out_cut) = (
        TempDir::new().unwrap(),
        TempDir::new().unwrap(),
        TempDir::new().unwrap(),
    );
    let first = build(&store, out_a.path(), (D0, END), false).unwrap();
    let again = build(&store, out_b.path(), (D0, END), false).unwrap();
    assert_eq!(
        std::fs::read(first.dir.join("text.parquet")).unwrap(),
        std::fs::read(again.dir.join("text.parquet")).unwrap()
    );
    let full = read_text(&first.dir);
    let early_id = rows.iter().position(|r| r == early).unwrap() as i64;
    assert_eq!(
        full.iter().find(|(id, _, _)| *id == early_id),
        Some(&(early_id, Some("Early".into()), Some("EAR".into())))
    );
    // Name only before cut; the Late snapshot after cut does not reach earlier rows.
    let before_cut: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.decision_ms <= cut)
        .map(|(i, _)| i)
        .collect();
    assert!(
        full.iter()
            .filter(|(id, _, _)| before_cut.contains(&(*id as usize)))
            .all(|(_, n, s)| n.as_deref() != Some("Late") && s.as_deref() != Some("LATE"))
    );

    let cut_dir = TempDir::new().unwrap();
    let cut_store = data.truncated(cut).write(cut_dir.path());
    let cut_summary = build(&cut_store, out_cut.path(), (D0, END), false).unwrap();
    let cut_text = read_text(&cut_summary.dir);
    for (id, name, symbol) in &full {
        if before_cut.contains(&(*id as usize)) {
            assert!(
                cut_text.contains(&(*id, name.clone(), symbol.clone())),
                "row {id} changed after cutting at {cut}"
            );
        }
    }
}

#[test]
fn the_holdout_is_refused_without_the_unlock_and_logged_with_it() {
    let dir = TempDir::new().unwrap();
    let store = world().write(dir.path());
    let out = TempDir::new().unwrap();
    let locked = holdout_toml(150, 160);
    let features = FEATURES_TOML;

    let refused = build_with(&store, out.path(), (D0, END), false, &locked, features);
    let before = build_with(
        &store,
        out.path(),
        (D0, D0 + 140 * MIN),
        false,
        &locked,
        features,
    );
    let log = out.path().join("holdout-access.log");
    let clean_log = !log.exists();
    let unlocked = build_with(&store, out.path(), (D0, END), true, &locked, features);

    assert!(matches!(
        refused,
        Err(DatasetError::Holdout(HoldoutError::Locked { .. }))
    ));
    assert!(before.is_ok());
    assert!(clean_log, "a range clear of the holdout logs nothing");
    assert!(unlocked.is_ok());
    let text = std::fs::read_to_string(log).unwrap();
    assert!(text.contains(" unlock range="), "{text}");
    assert!(text.contains("feature_manifest="), "{text}");
}

#[test]
fn a_column_known_only_after_its_decision_time_fails_the_export() {
    let set = feature_set_from_toml(FEATURES_TOML).unwrap();
    let rows = vec![FeatureRow {
        pair: "p".into(),
        age_index: 0,
        decision_ms: 1_000,
        input_ms: 1_000,
        values: vec![None; set.manifest().specs.len()],
    }];
    let column = |at: i64| ExportColumn {
        name: "future".into(),
        values: vec![Some(1.0)],
        available_at_ms: vec![at],
    };
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("f.parquet");

    let late = write_features(&path, &set, &rows, &[column(1_001)]);
    let on_time = write_features(&path, &set, &rows, &[column(1_000)]);
    let mut stale_input = rows.clone();
    stale_input[0].input_ms = 1_001;

    assert!(matches!(
        late,
        Err(DatasetError::FutureColumn { ref column, row: 0 }) if column == "future"
    ));
    assert!(on_time.is_ok());
    assert!(matches!(
        write_features(&path, &set, &stale_input, &[]),
        Err(DatasetError::FutureColumn { .. })
    ));
}

#[test]
fn export_writes_the_manifest_hash_into_the_file_metadata() {
    let dir = TempDir::new().unwrap();
    let store = world().write(dir.path());
    let out = TempDir::new().unwrap();
    let path = out.path().join("features.parquet");

    let summary = export_features(&ExportRequest {
        store: &store,
        features_toml: FEATURES_TOML,
        holdout_toml: &holdout_toml(1_000, 1_010),
        from_ms: D0,
        to_ms: END,
        unlock_holdout: false,
        out: &path,
        runs_dir: out.path(),
        now_ms: D0,
    })
    .unwrap();

    let reader =
        ParquetRecordBatchReaderBuilder::try_new(std::fs::File::open(&path).unwrap()).unwrap();
    let meta = reader
        .metadata()
        .file_metadata()
        .key_value_metadata()
        .unwrap();
    let hash = meta
        .iter()
        .find(|kv| kv.key == "cryptobot.feature_manifest_sha256")
        .and_then(|kv| kv.value.clone());
    assert_eq!(
        hash.as_deref(),
        Some(summary.feature_manifest_sha256.as_str())
    );
    assert_eq!(summary.rows, 30, "fifteen pairs, two ages each");
    assert_eq!(reader.metadata().file_metadata().num_rows(), 30);
}

#[test]
fn features_before_t_ignore_what_the_rows_after_t_say() {
    let set = feature_set_from_toml(FEATURES_TOML).unwrap();
    let data = world();
    let t = D0 + 101 * MIN;
    let mut poisoned = data.clone();
    for e in poisoned
        .events
        .iter_mut()
        .filter(|e| !known_by(e.cursor(), t))
    {
        e.kind = PairEventKind::Sync {
            reserve0: Amount(7),
            reserve1: Amount(7),
        };
    }
    for k in poisoned
        .klines
        .iter_mut()
        .filter(|k| !known_by(k.cursor(), t))
    {
        k.close = "garbage".into();
    }
    let (a, b) = (TempDir::new().unwrap(), TempDir::new().unwrap());

    let clean = collect_features(&data.write(a.path()), &set, (D0, END)).unwrap();
    let dirty = collect_features(&poisoned.write(b.path()), &set, (D0, END)).unwrap();

    let before = |rows: &[FeatureRow]| -> Vec<_> {
        bits(
            &rows
                .iter()
                .filter(|r| r.decision_ms <= t)
                .cloned()
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(before(&clean), before(&dirty));
    assert_ne!(
        bits(&clean),
        bits(&dirty),
        "the poison must reach later rows"
    );
}

#[test]
fn shipped_feature_and_label_configs_parse() {
    let set = feature_set_from_toml(include_str!("../../../config/features.toml")).unwrap();
    let labels =
        sim::labels::LabelConfig::from_toml(include_str!("../../../config/labels.toml")).unwrap();

    assert_eq!(
        set.config().decision_ages_ms,
        [120_000, 300_000, 900_000, 3_600_000]
    );
    assert_eq!(set.manifest().specs.len(), 42);
    assert!(
        set.manifest()
            .specs
            .iter()
            .all(|s| s.version >= 1 && !s.inputs.is_empty())
    );
    assert!(labels.folds >= 1);
}
