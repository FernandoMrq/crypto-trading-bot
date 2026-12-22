#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use bot_core::{Amount, Cursor, Gap, Pair, PairEvent, PairEventKind, Table};
use collect::bsc_pairs::{
    self, ALL_TOPICS, BscNormalizer, Config, CycleReport, KIND_GAP, KIND_LOGS, Options, SOURCE,
    Summary, collect_bsc,
};
use collect::http::{HttpPost, HttpResponse};
use collect::rpc_pool::{RpcPool, probe_table};
use collect::{CombinedNormalizer, Result};
use serde_json::{Value, json};
use store::{ManifestEntry, Normalizer, Store};
use tiny_keccak::{Hasher, Keccak};

const CANARY: &str = "0x16b9a82891338f9ba80e2d6970fdda79d1eb0dae";
const WBNB_PAIR: &str = "0x7271b12f62c467b51b33f831d858d807fdd55c5d";
const USDT_PAIR: &str = "0xf65676fa863f485a9482f72a557af692c88d1119";
const FORK_FACTORY: &str = "0x1111111111111111111111111111111111111111";
const FIRST_BLOCK: u64 = 136_347_879;
const SPLIT_HEAD: u64 = 136_347_950;
const FULL_HEAD: u64 = 136_350_869;
const A: &str = "https://a.test";
const B: &str = "https://b.test";
const STATE: &str = "https://s.test";
const NO_TOPIC: &str = "https://n.test";
const SECOND_CANARY: &str = "0xd367228572ecef90256eff50ff9d854e9966bc0e";

fn fixture(name: &str) -> Vec<Value> {
    let bytes = std::fs::read(format!(
        "{}/tests/fixtures/bsc/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    doc["result"].as_array().unwrap().clone()
}

fn block_ts(block: u64) -> u64 {
    (1_795_921_725 + (block as i64 - FIRST_BLOCK as i64) * 9 / 20) as u64
}

fn block_of(log: &Value) -> u64 {
    u64::from_str_radix(
        log["blockNumber"]
            .as_str()
            .unwrap()
            .trim_start_matches("0x"),
        16,
    )
    .unwrap()
}

#[derive(Clone)]
struct Behavior {
    chain_id: &'static str,
    logs_fail: bool,
    empty: bool,
    no_canary: bool,
    topic_only: bool,
    reverse: bool,
    max_range: Option<u64>,
    range_msg: &'static str,
    depth: u64,
    /// The canary pair this node shows activity of.
    canary: &'static str,
    /// Blocks the node is behind the head; it answers with the logs it has.
    lag: u64,
    /// A node behind the requested end answers with a "range" error instead.
    ahead_errors: bool,
}

impl Default for Behavior {
    fn default() -> Self {
        Self {
            chain_id: "0x38",
            logs_fail: false,
            empty: false,
            no_canary: false,
            topic_only: true,
            reverse: false,
            max_range: None,
            range_msg: "query exceeds max block range 10000",
            depth: u64::MAX,
            canary: CANARY,
            lag: 0,
            ahead_errors: false,
        }
    }
}

struct Net {
    logs: Vec<Value>,
    head: Mutex<u64>,
    behaviors: Mutex<HashMap<String, Behavior>>,
    log_calls: Mutex<Vec<(String, u64)>>,
    /// Blocks of the chain without a single log.
    silent: Mutex<Vec<u64>>,
}

impl Net {
    /// `noise` adds a removed swap, a PairCreated emitted by a fork factory and a
    /// malformed log of an unrelated contract that shares the Mint topic.
    fn new(noise: bool) -> Net {
        let mut logs = fixture("paircreated.json");
        logs.extend(fixture("pair_wbnb_7271.json"));
        logs.extend(fixture("pair_usdt_f656.json"));
        if noise {
            let mut ghost = logs
                .iter()
                .find(|l| l["address"] == WBNB_PAIR && l["topics"][0] == bsc_pairs::TOPIC_SWAP)
                .unwrap()
                .clone();
            ghost["removed"] = json!(true);
            ghost["logIndex"] = json!("0x7ff");
            let mut fork = logs
                .iter()
                .find(|l| l["topics"][0] == bsc_pairs::TOPIC_PAIR_CREATED)
                .unwrap()
                .clone();
            fork["address"] = json!(FORK_FACTORY);
            fork["logIndex"] = json!("0x7fe");
            fork["data"] = json!(format!(
                "0x{}{}",
                "0".repeat(24) + &"2".repeat(40),
                "00".repeat(32)
            ));
            let mut junk = ghost.clone();
            junk["address"] = json!("0x3333333333333333333333333333333333333333");
            junk["topics"] = json!([bsc_pairs::TOPIC_MINT]);
            junk["data"] = json!("0x");
            junk["removed"] = json!(false);
            junk["logIndex"] = json!("0x7fd");
            logs.extend([ghost, fork, junk]);
        }
        let behaviors = [A, B, STATE, NO_TOPIC]
            .iter()
            .map(|u| (u.to_string(), Behavior::default()))
            .collect();
        Net {
            logs,
            head: Mutex::new(FULL_HEAD),
            behaviors: Mutex::new(behaviors),
            log_calls: Mutex::new(Vec::new()),
            silent: Mutex::new(Vec::new()),
        }
    }

    fn set_head(&self, head: u64) {
        *self.head.lock().unwrap() = head;
    }

    fn tune(&self, url: &str, f: impl FnOnce(&mut Behavior)) {
        f(self.behaviors.lock().unwrap().get_mut(url).unwrap());
    }

    fn block(n: u64) -> Value {
        json!({"number": format!("{n:#x}"), "timestamp": format!("{:#x}", block_ts(n))})
    }

    fn canary_log(block: u64, address: &str) -> Value {
        json!({
            "address": address, "topics": [bsc_pairs::TOPIC_SYNC],
            "data": format!("0x{}", "00".repeat(64)),
            "blockHash": format!("0x{block:064x}"), "blockNumber": format!("{block:#x}"),
            "blockTimestamp": format!("{:#x}", block_ts(block)),
            "transactionHash": format!("0x{block:064x}"), "transactionIndex": "0x0",
            "logIndex": "0x0", "removed": false,
        })
    }

    fn get_logs(
        &self,
        b: &Behavior,
        url: &str,
        filter: &Value,
    ) -> std::result::Result<Value, String> {
        let num = |k: &str| {
            u64::from_str_radix(filter[k].as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
        };
        let (from, to) = (num("fromBlock"), num("toBlock"));
        self.log_calls
            .lock()
            .unwrap()
            .push((url.to_owned(), to - from + 1));
        if !b.topic_only {
            return Err("Please specify an address in your request".into());
        }
        if b.max_range.is_some_and(|m| to - from + 1 > m) {
            return Err(b.range_msg.to_owned());
        }
        let head = *self.head.lock().unwrap();
        let tip = head.saturating_sub(b.lag);
        if b.ahead_errors && to > tip {
            return Err("block range extends beyond head block".into());
        }
        if b.empty || head + 15 - to > b.depth {
            return Ok(json!([]));
        }
        let to = to.min(tip);
        let topics: Vec<&str> = filter["topics"][0]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        let wanted = |l: &Value| topics.contains(&l["topics"][0].as_str().unwrap());
        let mut out: Vec<Value> = self
            .logs
            .iter()
            .filter(|l| (from..=to).contains(&block_of(l)) && wanted(l))
            .cloned()
            .collect();
        if !b.no_canary {
            out.extend(
                (from..=to)
                    .filter(|n| n % 2 == 0)
                    .map(|n| Net::canary_log(n, b.canary))
                    .filter(wanted),
            );
        }
        // Like the real chain, nearly every block has a log of some unrelated contract.
        out.extend(
            (from..=to)
                .map(|n| {
                    let mut filler =
                        Net::canary_log(n, "0x4444444444444444444444444444444444444444");
                    filler["logIndex"] = json!("0xffe");
                    filler
                })
                .filter(wanted),
        );
        let silent = self.silent.lock().unwrap();
        out.retain(|l| !silent.contains(&block_of(l)));
        if b.reverse {
            out.reverse();
        }
        Ok(Value::Array(out))
    }

    fn handle(&self, url: &str, req: &Value) -> Result<HttpResponse> {
        let b = self.behaviors.lock().unwrap().get(url).cloned().unwrap();
        let head = *self.head.lock().unwrap();
        let ok = |v: Value| json!({"jsonrpc": "2.0", "id": 1, "result": v});
        let err =
            |m: &str| json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": m}});
        let params = &req["params"];
        let body = match req["method"].as_str().unwrap_or_default() {
            "eth_chainId" => ok(json!(b.chain_id)),
            "eth_blockNumber" => ok(json!(format!("{:#x}", head + 15))),
            "eth_getBlockByNumber" => match params[0].as_str().unwrap() {
                "finalized" => ok(Net::block(head)),
                "latest" => ok(Net::block(head + 15)),
                _ => err("unknown block"),
            },
            "eth_getLogs" if b.logs_fail => {
                return Err(collect::CollectError::Http("connection refused".into()));
            }
            "eth_getLogs" => match self.get_logs(&b, url, &params[0]) {
                Ok(v) => ok(v),
                Err(m) => err(&m),
            },
            other => err(&format!("unsupported {other}")),
        };
        Ok(HttpResponse {
            status: 200,
            body: serde_json::to_vec(&body).unwrap(),
        })
    }
}

impl HttpPost for &Net {
    async fn post_json(&self, url: &str, body: &[u8]) -> Result<HttpResponse> {
        self.handle(url, &serde_json::from_slice(body).unwrap())
    }
}

fn config_with(extra: &str, endpoints: &[(&str, &str)]) -> Config {
    let mut toml = extra.to_owned();
    for (url, role) in endpoints {
        toml.push_str(&format!(
            "\n[[endpoints]]\nurl = \"{url}\"\nrole = \"{role}\"\nmin_interval_ms = 0\n"
        ));
    }
    Config::from_toml(&toml).unwrap()
}

fn config() -> Config {
    config_with(
        "gap_after_secs = 0",
        &[(STATE, "state"), (A, "logs"), (B, "logs")],
    )
}

async fn collect_with(
    cfg: &Config,
    store: &Store,
    net: &Net,
    backfill: u64,
    probe: bool,
) -> Result<Summary> {
    let mut pool = RpcPool::new(
        net,
        &cfg.endpoints,
        &cfg.canary_pairs,
        cfg.canary_min_blocks,
    );
    if probe {
        pool.probe(&ALL_TOPICS).await;
    }
    let opts = Options {
        backfill_blocks: backfill,
        once: true,
    };
    collect_bsc(
        store,
        &pool,
        cfg,
        &opts,
        &AtomicBool::new(false),
        &mut |_| {},
    )
    .await
}

async fn collect(store: &Store, net: &Net, backfill: u64, probe: bool) -> Summary {
    collect_with(&config(), store, net, backfill, probe)
        .await
        .unwrap()
}

fn open() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    (dir, store)
}

fn hashes(store: &Store) -> Vec<String> {
    [Table::Pairs, Table::PairEvents, Table::Gaps]
        .into_iter()
        .map(|t| store.table_hash(t).unwrap())
        .collect()
}

fn all<R: store::StoreRow>(store: &Store) -> Vec<R> {
    store.scan::<R>(Cursor::MAX).unwrap()
}

fn assert_contiguous(store: &Store) {
    let mut logs: Vec<_> = store
        .segments()
        .into_iter()
        .filter(|e| e.source == SOURCE && e.kind == KIND_LOGS)
        .collect();
    logs.sort_by_key(|e| e.cursor_to.seq);
    assert!(!logs.is_empty());
    for w in logs.windows(2) {
        assert_eq!(
            w[0].cursor_to.seq + 1,
            w[1].cursor_from.seq,
            "hole between segments"
        );
    }
}

fn entry(kind: &str) -> ManifestEntry {
    ManifestEntry {
        source: SOURCE.into(),
        kind: kind.into(),
        path: "p".into(),
        sha256: "s".into(),
        bytes: 0,
        cursor_from: Cursor::MIN,
        cursor_to: Cursor::MIN,
        retrieved_at_ms: 0,
        source_revision: None,
    }
}

fn logs_doc(logs: Vec<Value>, accepted: bool) -> Vec<u8> {
    let doc = json!({
        "canary": CANARY, "from_block": 0, "to_block": 0,
        "requests": [{
            "endpoint": "x", "params": null, "from_block": 0, "to_block": 0,
            "total_logs": logs.len(), "canary_logs": 0, "error": null,
            "accepted": accepted, "filter": "", "logs": logs,
        }],
    });
    serde_json::to_vec(&doc).unwrap()
}

fn normalize_logs(logs: Vec<Value>) -> store::NormalizedRows {
    BscNormalizer
        .normalize(&entry(KIND_LOGS), &logs_doc(logs, true))
        .unwrap()
}

fn keccak(signature: &str) -> String {
    let mut out = [0u8; 32];
    let mut k = Keccak::v256();
    k.update(signature.as_bytes());
    k.finalize(&mut out);
    format!("0x{}", hex::encode(out))
}

#[test]
fn topic_hashes_equal_keccak_of_signatures() {
    assert_eq!(
        keccak("PairCreated(address,address,address,uint256)"),
        bsc_pairs::TOPIC_PAIR_CREATED
    );
    assert_eq!(keccak("Sync(uint112,uint112)"), bsc_pairs::TOPIC_SYNC);
    assert_eq!(
        keccak("Swap(address,uint256,uint256,uint256,uint256,address)"),
        bsc_pairs::TOPIC_SWAP
    );
    assert_eq!(
        keccak("Mint(address,uint256,uint256)"),
        bsc_pairs::TOPIC_MINT
    );
    assert_eq!(
        keccak("Burn(address,uint256,uint256,address)"),
        bsc_pairs::TOPIC_BURN
    );
}

#[test]
fn decodes_real_paircreated_logs() {
    let rows = normalize_logs(fixture("paircreated.json"));
    assert_eq!(rows.pairs.len(), 125);
    assert!(rows.pair_events.is_empty());
    let p = rows.pairs.iter().find(|p| p.pair == WBNB_PAIR).unwrap();
    assert_eq!(p.token0, "0x8976a9181087ddd70bf699c9879542d053961a64");
    assert_eq!(p.token1, bsc_pairs::WBNB);
    assert_eq!(p.factory, bsc_pairs::FACTORY);
    assert_eq!(p.block_number, 136_347_879);
    assert_eq!(
        p.block_hash,
        "0x9b779c406618d0b3257ea17d6e72c56f048f1bd9762e76cb507fef6b20c8d669"
    );
    assert_eq!(
        p.tx_hash,
        "0x76c51dfa8e969fb60c855416ce8dc431a5359e79beac29bca4411d221901cca4"
    );
    assert_eq!(p.log_index, 257);
    assert_eq!(p.event_time_ms, 1_795_921_725_000);
    assert_eq!(p.available_at_ms, 1_795_921_725_999);
    assert_eq!(p.seq, (136_347_879 << 20) | 257);
}

#[test]
fn decodes_real_pair_events_exactly() {
    let rows = normalize_logs(fixture("pair_wbnb_7271.json"));
    assert_eq!(
        rows.pair_events.len(),
        40,
        "20 sync, 19 swap, 1 mint; transfers ignored"
    );
    let find = |log_index: u64| {
        rows.pair_events
            .iter()
            .find(|e| e.log_index == log_index)
            .unwrap()
    };
    let sync = find(0x107);
    assert_eq!(
        sync.kind,
        PairEventKind::Sync {
            reserve0: Amount(10_000_000_000_000_000_000),
            reserve1: Amount(120_000_000_000_000),
        }
    );
    assert_eq!(sync.pair, WBNB_PAIR);
    assert_eq!(sync.block_number, 0x82080e7);
    assert_eq!(sync.tx_index, 0x2b);
    assert_eq!(sync.seq, (0x82080e7 << 20) | 0x107);
    let swap = find(0x116);
    assert_eq!(
        swap.kind,
        PairEventKind::Swap {
            sender: "0x10ed43c718714eb63d5aa57b78b54704e256024e".into(),
            to: "0xc821ad7b1a0b6bd617a3c4032cfaec914bd39413".into(),
            amount0_in: Amount(0),
            amount1_in: Amount(100_000_000_000_000),
            amount0_out: Amount(4_539_249_146_757_679_180),
            amount1_out: Amount(0),
        }
    );
    assert_eq!(swap.event_time_ms, 1_795_921_727_000);
    assert_eq!(swap.available_at_ms, 1_795_921_727_999);
    assert!(matches!(
        rows.pair_events
            .iter()
            .find(|e| matches!(e.kind, PairEventKind::Mint { .. }))
            .unwrap()
            .kind,
        PairEventKind::Mint {
            amount0: Amount(10_000_000_000_000_000_000),
            ..
        }
    ));
    let usdt = normalize_logs(fixture("pair_usdt_f656.json"));
    assert_eq!(
        usdt.pair_events.len(),
        58,
        "29 sync, 28 swap, 1 mint; transfers and approvals ignored"
    );
}

#[test]
fn canary_logs_are_not_pair_events() {
    assert!(
        normalize_logs(fixture("canary_logs.json"))
            .pair_events
            .is_empty()
    );
}

#[test]
fn removed_logs_are_ignored_and_oversized_amounts_fail() {
    let mut logs = fixture("pair_wbnb_7271.json");
    logs.iter_mut().for_each(|l| l["removed"] = json!(true));
    let rows = normalize_logs(logs);
    assert!(rows.pair_events.is_empty() && rows.pairs.is_empty());

    let mut big = fixture("pair_wbnb_7271.json")
        .into_iter()
        .find(|l| l["topics"][0] == bsc_pairs::TOPIC_SYNC)
        .unwrap();
    big["data"] = json!(format!("0x01{}{}", "00".repeat(31), "00".repeat(32)));
    assert!(
        BscNormalizer
            .normalize(&entry(KIND_LOGS), &logs_doc(vec![big], true))
            .is_err()
    );
}

#[test]
fn unaccepted_requests_produce_no_rows() {
    let rows = BscNormalizer
        .normalize(
            &entry(KIND_LOGS),
            &logs_doc(fixture("paircreated.json"), false),
        )
        .unwrap();
    assert!(rows.pairs.is_empty());
    assert!(BscNormalizer.normalize(&entry("other"), b"{}").is_err());
    assert!(BscNormalizer.normalize(&entry(KIND_GAP), b"{}").is_err());
}

#[tokio::test]
async fn keeps_only_factory_pairs_and_tracked_pair_logs() {
    let (_d, store) = open();
    let net = Net::new(true);
    let s = collect(&store, &net, FULL_HEAD - FIRST_BLOCK, true).await;
    assert_eq!(s.head_block, FULL_HEAD);
    assert_eq!(s.start_block, Some(FIRST_BLOCK));
    assert_eq!(s.depth_reached, FULL_HEAD - FIRST_BLOCK);
    let pairs = all::<Pair>(&store);
    assert_eq!(
        pairs.len(),
        125,
        "the fork factory's PairCreated is ignored"
    );
    assert!(pairs.iter().all(|p| p.factory == bsc_pairs::FACTORY));
    let events = all::<PairEvent>(&store);
    assert_eq!(
        events.len(),
        40,
        "removed log and untracked USDT pair are not stored"
    );
    assert!(
        events
            .iter()
            .all(|e| e.pair == WBNB_PAIR && e.log_index != 0x7ff)
    );
    assert!(
        events
            .iter()
            .any(|e| e.block_number == FIRST_BLOCK && matches!(e.kind, PairEventKind::Sync { .. })),
        "logs after the creation in the same block and response are kept"
    );
    assert!(all::<Gap>(&store).is_empty());
    assert_contiguous(&store);

    let mut raw_requests = 0;
    for e in store.segments().iter().filter(|e| e.kind == KIND_LOGS) {
        let doc: Value = serde_json::from_slice(&store.read_raw(&e.id()).unwrap()).unwrap();
        for r in doc["requests"].as_array().unwrap() {
            raw_requests += 1;
            assert!(r["canary_logs"].as_u64().unwrap() > 0);
            assert!(
                r["total_logs"].as_u64().unwrap() >= r["logs"].as_array().unwrap().len() as u64
            );
            assert!(r["filter"].as_str().unwrap().contains("tracked_pairs="));
            for l in r["logs"].as_array().unwrap() {
                let a = l["address"].as_str().unwrap();
                assert!(
                    a == bsc_pairs::FACTORY || a == WBNB_PAIR,
                    "unexpected log from {a}"
                );
                assert_ne!(a, USDT_PAIR);
            }
        }
    }
    assert!(raw_requests > 0);
}

#[tokio::test]
async fn response_order_does_not_matter() {
    let (_d, ordered) = open();
    collect(&ordered, &Net::new(false), FULL_HEAD - FIRST_BLOCK, false).await;
    let (_d2, reversed) = open();
    let net = Net::new(false);
    for u in [A, B] {
        net.tune(u, |b| b.reverse = true);
    }
    collect(&reversed, &net, FULL_HEAD - FIRST_BLOCK, false).await;
    assert_eq!(hashes(&ordered), hashes(&reversed));
    assert!(!all::<PairEvent>(&reversed).is_empty());
}

#[tokio::test]
async fn empty_canary_confirmed_by_independent_endpoint_is_accepted() {
    let baseline = baseline_hashes(FULL_HEAD).await;
    let (_d, store) = open();
    let net = Net::new(false);
    for u in [A, B] {
        net.tune(u, |b| b.no_canary = true);
    }
    let s = collect(&store, &net, FULL_HEAD - FIRST_BLOCK, false).await;
    assert_eq!(s.gaps, 0);
    assert!(all::<Gap>(&store).is_empty());
    assert_eq!(hashes(&store), baseline);
    assert_contiguous(&store);
    let mut confirmed = 0;
    for e in store.segments().iter().filter(|e| e.kind == KIND_LOGS) {
        let doc: Value = serde_json::from_slice(&store.read_raw(&e.id()).unwrap()).unwrap();
        for r in doc["requests"].as_array().unwrap() {
            if r["accepted"] == true && r["canary_logs"] == 0 {
                assert!(r["confirmed_by"].as_str().is_some(), "{r}");
                confirmed += 1;
            }
        }
    }
    assert!(confirmed > 0);
}

#[tokio::test]
async fn empty_canary_confirmed_by_peer_in_another_log_order() {
    let baseline = baseline_hashes(FULL_HEAD).await;
    let (_d, store) = open();
    let net = Net::new(false);
    net.tune(A, |b| b.no_canary = true);
    net.tune(B, |b| {
        b.no_canary = true;
        b.reverse = true;
    });
    collect(&store, &net, FULL_HEAD - FIRST_BLOCK, false).await;
    assert!(all::<Gap>(&store).is_empty());
    assert_eq!(hashes(&store), baseline);
}

#[tokio::test]
async fn lying_empty_endpoint_fails_over_to_an_independent_peer() {
    let baseline = baseline_hashes(FULL_HEAD).await;
    let (_d, store) = open();
    let net = Net::new(false);
    net.tune(A, |b| b.empty = true);
    collect(&store, &net, FULL_HEAD - FIRST_BLOCK, false).await;
    assert!(all::<Gap>(&store).is_empty());
    assert_eq!(hashes(&store), baseline);
}

#[tokio::test]
async fn unconfirmed_canary_absent_answers_become_gaps_not_empty_ranges() {
    let (_d, store) = open();
    let net = Net::new(false);
    net.tune(A, |b| b.empty = true);
    net.tune(B, |b| b.logs_fail = true);
    collect(&store, &net, 200, false).await;
    assert!(all::<Pair>(&store).is_empty());
    assert!(all::<PairEvent>(&store).is_empty());
    let gaps = all::<Gap>(&store);
    for table in [Table::Pairs, Table::PairEvents] {
        let of: Vec<_> = gaps.iter().filter(|g| g.table == table).collect();
        assert!(!of.is_empty());
        assert!(of.iter().all(|g| g.reason.contains("canary")));
        let blocks: u64 = of
            .iter()
            .map(|g| g.to_block.unwrap() - g.from_block.unwrap() + 1)
            .sum();
        assert_eq!(blocks, 201);
    }
    assert_contiguous(&store);
}

#[tokio::test]
async fn conflicting_empty_canary_answers_become_gaps() {
    let (_d, store) = open();
    let net = Net::new(false);
    net.tune(A, |b| b.empty = true);
    net.tune(B, |b| b.no_canary = true);
    collect(&store, &net, 200, false).await;
    assert!(all::<Pair>(&store).is_empty());
    assert!(all::<PairEvent>(&store).is_empty());
    let gaps = all::<Gap>(&store);
    assert!(!gaps.is_empty());
    assert!(gaps.iter().all(|g| g.reason.contains("canary")));
    assert_contiguous(&store);
}

#[tokio::test]
async fn same_operator_endpoints_cannot_confirm_an_empty_canary() {
    const C: &str = "https://c.a.test";
    let (_d, store) = open();
    let net = Net::new(false);
    net.behaviors
        .lock()
        .unwrap()
        .insert(C.into(), Behavior::default());
    net.tune(A, |b| b.no_canary = true);
    net.tune(C, |b| b.no_canary = true);
    net.tune(B, |b| b.logs_fail = true);
    let cfg = config_with(
        "gap_after_secs = 0",
        &[(STATE, "state"), (A, "logs"), (C, "logs"), (B, "logs")],
    );
    collect_with(&cfg, &store, &net, 200, false).await.unwrap();
    let gaps = all::<Gap>(&store);
    assert!(!gaps.is_empty());
    assert!(gaps.iter().all(|g| g.reason.contains("canary")));
    assert_contiguous(&store);
}

async fn baseline_hashes(head: u64) -> Vec<String> {
    let (_d, store) = open();
    let net = Net::new(false);
    net.set_head(head);
    collect(&store, &net, head - FIRST_BLOCK, false).await;
    hashes(&store)
}

#[tokio::test]
async fn range_errors_split_the_range() {
    let baseline = baseline_hashes(FULL_HEAD).await;
    for (cap, msg) in [
        (500, "query exceeds max block range 10000"),
        (500, "limit exceeded"),
        (25, "log query range must not exceed 25 blocks"),
    ] {
        let (_d, store) = open();
        let net = Net::new(false);
        for u in [A, B] {
            net.tune(u, |b| {
                b.max_range = Some(cap);
                b.range_msg = msg;
            });
        }
        let s = collect(&store, &net, FULL_HEAD - FIRST_BLOCK, false).await;
        assert_eq!(s.gaps, 0, "{msg}");
        assert_eq!(hashes(&store), baseline, "{msg}");
        let calls = net.log_calls.lock().unwrap();
        assert!(
            calls.iter().any(|(_, n)| *n > cap),
            "{msg}: no oversized try"
        );
        assert!(calls.iter().any(|(_, n)| *n <= cap));
    }
}

#[tokio::test]
async fn failing_endpoint_fails_over_and_total_failure_is_a_gap() {
    let baseline = baseline_hashes(FULL_HEAD).await;
    let (_d, store) = open();
    let net = Net::new(false);
    net.tune(A, |b| b.logs_fail = true);
    let s = collect(&store, &net, FULL_HEAD - FIRST_BLOCK, false).await;
    assert_eq!(s.gaps, 0);
    assert_eq!(hashes(&store), baseline);
    assert!(net.log_calls.lock().unwrap().iter().all(|(u, _)| u == B));

    let (_d, store) = open();
    let net = Net::new(false);
    for u in [A, B] {
        net.tune(u, |b| b.logs_fail = true);
    }
    let s = collect(&store, &net, 100, false).await;
    assert!(s.gaps > 0);
    assert!(all::<PairEvent>(&store).is_empty() && all::<Pair>(&store).is_empty());
    assert_contiguous(&store);
}

#[tokio::test]
async fn second_run_resumes_without_duplicates_or_holes() {
    let baseline = baseline_hashes(FULL_HEAD).await;
    let (_d, store) = open();
    let net = Net::new(false);
    net.set_head(SPLIT_HEAD);
    let first = collect(&store, &net, SPLIT_HEAD - FIRST_BLOCK, true).await;
    assert_eq!(first.start_block, Some(FIRST_BLOCK));
    assert!(!all::<PairEvent>(&store).is_empty());
    net.set_head(FULL_HEAD);
    let second = collect(&store, &net, 5, true).await;
    assert_eq!(
        second.start_block,
        Some(SPLIT_HEAD + 1),
        "backfill is ignored when resuming"
    );
    assert_contiguous(&store);
    assert_eq!(hashes(&store), baseline);
    let third = collect(&store, &net, 5, true).await;
    assert_eq!(third.cycles, 0);
    assert_eq!(hashes(&store), baseline);
}

#[tokio::test]
async fn concurrent_backfill_writes_in_block_order_with_the_same_rows() {
    let baseline = baseline_hashes(FULL_HEAD).await;
    let cfg = config_with(
        "backfill_cycle_blocks = 300\nbackfill_concurrency = 4",
        &[(STATE, "state"), (A, "logs"), (B, "logs")],
    );
    let (_d, store) = open();
    let s = collect_with(
        &cfg,
        &store,
        &Net::new(false),
        FULL_HEAD - FIRST_BLOCK,
        false,
    )
    .await
    .unwrap();
    assert!(s.cycles >= 10);
    assert_contiguous(&store);
    assert_eq!(hashes(&store), baseline);
}

#[tokio::test]
async fn rebuild_reproduces_pairs_events_and_gaps() {
    let (_d, store) = open();
    let net = Net::new(false);
    net.set_head(SPLIT_HEAD);
    collect(&store, &net, SPLIT_HEAD - FIRST_BLOCK, false).await;
    net.set_head(FULL_HEAD);
    for u in [A, B] {
        net.tune(u, |b| b.logs_fail = true);
    }
    collect(&store, &net, 0, false).await;
    let gap_tables: Vec<Table> = all::<Gap>(&store).iter().map(|g| g.table).collect();
    assert!(gap_tables.contains(&Table::Pairs) && gap_tables.contains(&Table::PairEvents));
    let before = hashes(&store);
    store.rebuild(&CombinedNormalizer).unwrap();
    assert_eq!(hashes(&store), before);
}

#[tokio::test]
async fn probe_drops_foreign_chains_and_excludes_endpoints_without_topic_support() {
    let net = Net::new(false);
    net.tune(A, |b| b.chain_id = "0x1");
    net.tune(B, |b| {
        b.max_range = Some(25);
        b.range_msg = "log query range must not exceed 25 blocks";
        b.depth = 600_000;
    });
    net.tune(NO_TOPIC, |b| b.topic_only = false);
    let cfg = config_with(
        "",
        &[
            (STATE, "state"),
            (A, "logs"),
            (B, "logs"),
            (NO_TOPIC, "logs"),
        ],
    );
    let mut pool = RpcPool::new(
        &net,
        &cfg.endpoints,
        &cfg.canary_pairs,
        cfg.canary_min_blocks,
    );
    let rows = pool.probe(&ALL_TOPICS).await;
    assert!(rows[0].usable && !rows[0].logs, "state role serves no logs");
    assert!(!rows[1].usable && rows[1].note.contains("chain id"));
    assert!(rows[2].usable && rows[2].logs);
    assert_eq!((rows[2].max_range, rows[2].depth_blocks), (25, 500_000));
    assert!(rows[3].usable && !rows[3].logs && rows[3].note.contains("excluded from logs"));
    assert_eq!(pool.max_depth(), 500_000);
    assert!(probe_table(&rows).contains("https://b.test"));
    assert!(
        pool.head().await.is_ok(),
        "excluded endpoints still answer plain calls"
    );
}

#[tokio::test]
async fn probe_measures_the_50_block_tier() {
    let net = Net::new(false);
    net.tune(A, |b| {
        b.max_range = Some(50);
        b.range_msg = "query exceeds max block range 50";
        b.depth = 600_000;
    });
    let cfg = config_with("", &[(A, "logs")]);
    let mut pool = RpcPool::new(
        &net,
        &cfg.endpoints,
        &cfg.canary_pairs,
        cfg.canary_min_blocks,
    );
    let rows = pool.probe(&ALL_TOPICS).await;
    assert!(rows[0].usable && rows[0].logs);
    assert_eq!((rows[0].max_range, rows[0].depth_blocks), (50, 500_000));
}

#[test]
fn rpc_config_lists_the_deep_log_endpoints() {
    let cfg = Config::from_toml(include_str!("../../../config/rpc.toml")).unwrap();
    let logs: Vec<&str> = cfg
        .endpoints
        .iter()
        .filter(|e| e.role == collect::rpc_pool::Role::Logs)
        .map(|e| e.url.as_str())
        .collect();
    assert!(logs.contains(&"https://1rpc.io/bnb"), "{logs:?}");
    assert!(logs.contains(&"https://bsc.api.pocket.network"), "{logs:?}");
}

#[tokio::test]
async fn collecting_without_a_topic_capable_endpoint_is_an_error() {
    let net = Net::new(false);
    net.tune(NO_TOPIC, |b| b.topic_only = false);
    let cfg = config_with("", &[(STATE, "state"), (NO_TOPIC, "logs")]);
    let (_d, store) = open();
    assert!(collect_with(&cfg, &store, &net, 10, true).await.is_err());
}

#[test]
fn combined_normalizer_rejects_unknown_sources() {
    let mut e = entry(KIND_LOGS);
    e.source = "nope".into();
    assert!(CombinedNormalizer.normalize(&e, b"{}").is_err());
}

#[tokio::test]
async fn corrupt_log_of_a_tracked_pair_becomes_a_gap() {
    let (_d, store) = open();
    let mut net = Net::new(false);
    let mut bad = net
        .logs
        .iter()
        .find(|l| l["address"] == WBNB_PAIR && l["topics"][0] == bsc_pairs::TOPIC_SYNC)
        .unwrap()
        .clone();
    bad["data"] = json!("0x00");
    bad["logIndex"] = json!("0x7fc");
    net.logs.push(bad);
    let s = collect(&store, &net, FULL_HEAD - FIRST_BLOCK, false).await;
    assert!(s.gaps > 0);
    assert!(
        all::<Gap>(&store)
            .iter()
            .all(|g| g.reason.contains("undecodable"))
    );
    assert_contiguous(&store);
}

#[tokio::test]
async fn new_wbnb_pairs_are_announced_once_their_cycle_is_stored() {
    let (_d, store) = open();
    let net = Net::new(false);
    let cfg = config();
    let mut pool = RpcPool::new(
        &net,
        &cfg.endpoints,
        &cfg.canary_pairs,
        cfg.canary_min_blocks,
    );
    pool.probe(&ALL_TOPICS).await;
    let opts = Options {
        backfill_blocks: FULL_HEAD - FIRST_BLOCK,
        once: true,
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    bsc_pairs::collect_bsc_notify(
        &store,
        &pool,
        &cfg,
        &opts,
        &AtomicBool::new(false),
        &mut |_| {},
        Some(&tx),
    )
    .await
    .unwrap();
    let mut announced = Vec::new();
    while let Ok(p) = rx.try_recv() {
        announced.push(p.pair);
    }
    let stored: Vec<String> = all::<Pair>(&store)
        .into_iter()
        .filter(|p| p.token0 == bsc_pairs::WBNB || p.token1 == bsc_pairs::WBNB)
        .map(|p| p.pair)
        .collect();
    assert_eq!(announced, stored);
    assert!(
        announced.contains(&WBNB_PAIR.to_owned()) && !announced.contains(&USDT_PAIR.to_owned())
    );
}

// ---- outage handling, re-probe and restarts ----

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn cfg_gap_after(secs: u64) -> Config {
    config_with(
        &format!("gap_after_secs = {secs}"),
        &[(STATE, "state"), (A, "logs"), (B, "logs")],
    )
}

fn once(backfill: u64) -> Options {
    Options {
        backfill_blocks: backfill,
        once: true,
    }
}

/// Transport that stops answering after `left` requests, so a timeout can drop the
/// collector future in the middle of a run.
struct Killer<'a> {
    net: &'a Net,
    left: AtomicUsize,
}

impl HttpPost for &Killer<'_> {
    async fn post_json(&self, url: &str, body: &[u8]) -> Result<HttpResponse> {
        let alive = self
            .left
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if !alive {
            std::future::pending::<()>().await;
        }
        self.net.handle(url, &serde_json::from_slice(body).unwrap())
    }
}

#[tokio::test]
async fn flaky_depth_probe_does_not_jump_or_gap_on_resume() {
    let baseline = baseline_hashes(FULL_HEAD).await;
    let (_d, store) = open();
    let net = Net::new(false);
    net.set_head(SPLIT_HEAD);
    collect(&store, &net, SPLIT_HEAD - FIRST_BLOCK, true).await;
    net.set_head(FULL_HEAD);
    for u in [A, B] {
        net.tune(u, |b| b.depth = 200);
    }
    let cfg = config();
    let mut pool = RpcPool::new(
        &net,
        &cfg.endpoints,
        &cfg.canary_pairs,
        cfg.canary_min_blocks,
    );
    pool.probe(&ALL_TOPICS).await;
    assert_eq!(pool.max_depth(), 200);
    for u in [A, B] {
        net.tune(u, |b| b.depth = u64::MAX);
    }
    let s = collect_bsc(
        &store,
        &pool,
        &cfg,
        &once(0),
        &AtomicBool::new(false),
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(s.start_block, Some(SPLIT_HEAD + 1));
    assert_eq!(s.gaps, 0);
    assert!(all::<Gap>(&store).is_empty());
    assert_contiguous(&store);
    assert_eq!(hashes(&store), baseline);
}

#[tokio::test(start_paused = true)]
async fn outage_shorter_than_gap_after_waits_and_loses_nothing() {
    let baseline = baseline_hashes(FULL_HEAD).await;
    let (_d, store) = open();
    let net = Net::new(false);
    for u in [A, B] {
        net.tune(u, |b| b.logs_fail = true);
    }
    let cfg = cfg_gap_after(3600);
    let driver = async {
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert!(store.segments().is_empty(), "cursor advanced during outage");
        assert!(all::<Gap>(&store).is_empty());
        for u in [A, B] {
            net.tune(u, |b| b.logs_fail = false);
        }
    };
    let (s, ()) = tokio::join!(
        collect_with_cfg(&cfg, &store, &net, FULL_HEAD - FIRST_BLOCK),
        driver
    );
    assert_eq!(s.gaps, 0);
    assert!(all::<Gap>(&store).is_empty());
    assert_contiguous(&store);
    assert_eq!(hashes(&store), baseline);
}

async fn collect_with_cfg(cfg: &Config, store: &Store, net: &Net, backfill: u64) -> Summary {
    collect_with(cfg, store, net, backfill, false)
        .await
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn outage_longer_than_gap_after_records_exactly_one_gap() {
    let (_d, store) = open();
    let net = Net::new(false);
    for u in [A, B] {
        net.tune(u, |b| b.logs_fail = true);
    }
    let cfg = cfg_gap_after(60);
    let pool = RpcPool::new(
        &net,
        &cfg.endpoints,
        &cfg.canary_pairs,
        cfg.canary_min_blocks,
    );
    let stop = AtomicBool::new(false);
    collect_bsc(&store, &pool, &cfg, &once(100), &stop, &mut |r| {
        if r.gaps > 0 {
            stop.store(true, Ordering::Relaxed);
        }
    })
    .await
    .unwrap();
    let gaps = all::<Gap>(&store);
    for table in [Table::Pairs, Table::PairEvents] {
        assert_eq!(gaps.iter().filter(|g| g.table == table).count(), 1);
    }
    assert_contiguous(&store);
}

#[tokio::test]
async fn reprobe_restores_an_endpoint_a_bad_probe_sidelined() {
    let net = Net::new(false);
    net.tune(A, |b| b.topic_only = false);
    let cfg = config_with("", &[(STATE, "state"), (A, "logs")]);
    let mut pool = RpcPool::new(
        &net,
        &cfg.endpoints,
        &cfg.canary_pairs,
        cfg.canary_min_blocks,
    );
    pool.probe(&ALL_TOPICS).await;
    assert!(pool.has_no_log_endpoint());
    net.tune(A, |b| b.topic_only = true);
    let rows = pool.reprobe(&ALL_TOPICS).await;
    assert!(rows.iter().any(|r| r.url == A && r.logs));
    assert!(!pool.has_no_log_endpoint());
}

#[tokio::test(start_paused = true)]
async fn killed_collector_restarts_without_duplicates_or_holes() {
    let baseline = baseline_hashes(FULL_HEAD).await;
    let backfill = FULL_HEAD - FIRST_BLOCK;
    let cfg = config();
    let (_d, store) = open();
    let net = Net::new(false);
    // Kill between cycles: the transport goes silent and the timeout drops the future.
    let killer = Killer {
        net: &net,
        left: AtomicUsize::new(2),
    };
    let pool = RpcPool::new(
        &killer,
        &cfg.endpoints,
        &cfg.canary_pairs,
        cfg.canary_min_blocks,
    );
    let killed = tokio::time::timeout(
        Duration::from_secs(5),
        collect_bsc(
            &store,
            &pool,
            &cfg,
            &once(backfill),
            &AtomicBool::new(false),
            &mut |_| {},
        ),
    )
    .await;
    assert!(killed.is_err(), "collector was not interrupted");
    let partial = store.segments().len();
    assert!(partial > 0);

    // Kill between write_raw and append: the next cycle's segment is registered, its
    // rows are not. Segments come from a complete reference run.
    let (_rd, reference) = open();
    collect(&reference, &net, backfill, false).await;
    let last = store
        .segments()
        .iter()
        .filter(|e| e.kind == KIND_LOGS)
        .map(|e| e.cursor_to.seq)
        .max()
        .unwrap();
    let next = reference
        .segments()
        .into_iter()
        .find(|e| e.kind == KIND_LOGS && e.cursor_from.seq == last + 1)
        .unwrap();
    let bytes = reference.read_raw(&next.id()).unwrap();
    store
        .write_raw(
            store::SegmentMeta {
                source: next.source.clone(),
                kind: next.kind.clone(),
                cursor_from: next.cursor_from,
                cursor_to: next.cursor_to,
                retrieved_at_ms: next.retrieved_at_ms,
                source_revision: next.source_revision.clone(),
            },
            &bytes,
        )
        .unwrap();

    // Restart on the same store (and a fresh Store handle, as after a process restart).
    drop(store);
    let store = Store::open(_d.path()).unwrap();
    let s = collect(&store, &net, backfill, false).await;
    assert!(s.cycles > 0);
    assert_contiguous(&store);
    assert!(all::<Gap>(&store).is_empty());
    assert_eq!(hashes(&store), baseline);
    let again = collect(&store, &net, backfill, false).await;
    assert_eq!(again.cycles, 0);
    assert_eq!(hashes(&store), baseline);
}

// ---- cadence: short ranges near the head, and a Binance run beside the follower ----

fn cfg_short() -> Config {
    config_with(
        "gap_after_secs = 0\ncanary_min_blocks = 4\nloop_sleep_secs = 2",
        &[(STATE, "state"), (A, "logs"), (B, "logs")],
    )
}

fn logged_ranges(net: &Net) -> Vec<u64> {
    net.log_calls
        .lock()
        .unwrap()
        .iter()
        .map(|(_, n)| *n)
        .collect()
}

/// Follows the head (`once: false`) while `driver` moves the fake chain.
async fn follow(cfg: &Config, store: &Store, net: &Net, driver: impl Future<Output = ()>) {
    let pool = RpcPool::new(
        net,
        &cfg.endpoints,
        &cfg.canary_pairs,
        cfg.canary_min_blocks,
    );
    let stop = AtomicBool::new(false);
    let opts = Options::default();
    let mut on_cycle = |_: &CycleReport| {};
    let following = collect_bsc(store, &pool, cfg, &opts, &stop, &mut on_cycle);
    let driving = async {
        driver.await;
        stop.store(true, Ordering::Relaxed);
    };
    let (summary, ()) = tokio::join!(following, driving);
    summary.unwrap();
}

async fn secs(n: u64) {
    tokio::time::sleep(Duration::from_secs(n)).await;
}

#[tokio::test(start_paused = true)]
async fn near_the_head_the_follower_waits_for_the_minimum_blocks() {
    let cfg = cfg_short();
    let (_d, store) = open();
    let net = Net::new(false);
    net.set_head(SPLIT_HEAD);
    collect_with_cfg(&cfg, &store, &net, SPLIT_HEAD - FIRST_BLOCK).await;
    net.log_calls.lock().unwrap().clear();

    follow(&cfg, &store, &net, async {
        net.set_head(SPLIT_HEAD + 2);
        secs(5).await;
        assert_eq!(logged_ranges(&net), Vec::<u64>::new(), "asked too early");
        net.set_head(SPLIT_HEAD + 4);
        secs(5).await;
    })
    .await;

    assert_eq!(logged_ranges(&net), vec![4]);
    assert_covered(&store, FIRST_BLOCK, SPLIT_HEAD + 4);
}

// ---- nodes behind the head: a canary log does not prove the end of a range ----

/// Block ranges of the accepted requests, in order.
fn accepted(store: &Store) -> Vec<(u64, u64, Value)> {
    let mut out: Vec<(u64, u64, Value)> = store
        .segments()
        .iter()
        .filter(|e| e.kind == KIND_LOGS)
        .flat_map(|e| {
            let doc: Value = serde_json::from_slice(&store.read_raw(&e.id()).unwrap()).unwrap();
            doc["requests"].as_array().unwrap().clone()
        })
        .filter(|r| r["accepted"] == true)
        .map(|r| {
            let n = |k: &str| r[k].as_u64().unwrap();
            (n("from_block"), n("to_block"), r.clone())
        })
        .collect();
    out.sort_by_key(|r| r.0);
    out
}

/// Every block of `[from, to]` is in exactly one accepted request, and nothing beyond.
fn assert_covered(store: &Store, from: u64, to: u64) {
    let ranges = accepted(store);
    let mut next = from;
    for (f, t, _) in &ranges {
        assert_eq!(*f, next, "hole or overlap at {next}");
        next = t + 1;
    }
    assert_eq!(next, to + 1, "covered up to the wrong block");
    assert_contiguous(store);
}

/// The last block with a log of the tracked pair: what a lagging node would drop.
fn last_event_block(net: &Net) -> u64 {
    net.logs
        .iter()
        .filter(|l| l["address"] == WBNB_PAIR)
        .map(block_of)
        .max()
        .unwrap()
}

fn cfg_lag() -> Config {
    config_with(
        "canary_min_blocks = 4\nloop_sleep_secs = 2",
        &[(STATE, "state"), (A, "logs"), (B, "logs")],
    )
}

#[tokio::test(start_paused = true)]
async fn a_node_behind_the_head_loses_nothing_once_it_catches_up() {
    let top = last_event_block(&Net::new(false));
    let expected = baseline_hashes(top + 4).await;
    for lag in 1..=3 {
        let (_d, store) = open();
        let net = Net::new(false);
        net.set_head(top - 4);
        collect_with_cfg(&cfg_lag(), &store, &net, top - 4 - FIRST_BLOCK).await;
        net.set_head(top);
        for u in [A, B] {
            net.tune(u, |b| b.lag = lag);
        }
        follow(&cfg_lag(), &store, &net, async {
            secs(1).await;
            assert_covered(&store, FIRST_BLOCK, top - lag);
            for u in [A, B] {
                net.tune(u, |b| b.lag = 0);
            }
            net.set_head(top + 4);
            secs(10).await;
        })
        .await;
        assert_covered(&store, FIRST_BLOCK, top + 4);
        assert!(all::<Gap>(&store).is_empty(), "lag {lag}");
        assert_eq!(hashes(&store), expected, "lag {lag}");
    }
}

#[tokio::test(start_paused = true)]
async fn two_operators_that_both_lag_never_store_no_events() {
    let top = last_event_block(&Net::new(false));
    let expected = baseline_hashes(top).await;
    let (_d, store) = open();
    let net = Net::new(false);
    net.set_head(top - 4);
    collect_with_cfg(&cfg_lag(), &store, &net, top - 4 - FIRST_BLOCK).await;
    net.set_head(top);
    for u in [A, B] {
        net.tune(u, |b| b.lag = 6);
    }
    let before = store.segments().len();
    follow(&cfg_lag(), &store, &net, async {
        secs(1).await;
        assert_eq!(store.segments().len(), before, "an empty answer was stored");
        for u in [A, B] {
            net.tune(u, |b| b.lag = 0);
        }
        secs(10).await;
    })
    .await;
    assert_covered(&store, FIRST_BLOCK, top);
    assert_eq!(hashes(&store), expected);
}

#[tokio::test(start_paused = true)]
async fn a_node_that_stays_behind_makes_a_gap_only_after_gap_after_secs() {
    let cfg = config_with(
        "gap_after_secs = 60\ncanary_min_blocks = 4\nloop_sleep_secs = 2",
        &[(STATE, "state"), (A, "logs"), (B, "logs")],
    );
    let (_d, store) = open();
    let net = Net::new(false);
    for u in [A, B] {
        net.tune(u, |b| b.lag = 10);
    }
    follow(&cfg, &store, &net, async {
        secs(50).await;
        assert!(store.segments().is_empty(), "stored before gap_after_secs");
        secs(700).await;
    })
    .await;
    let gaps = all::<Gap>(&store);
    assert_eq!(gaps[0].from_block, Some(FULL_HEAD - 3), "{gaps:?}");
}

#[tokio::test(start_paused = true)]
async fn the_stall_timer_keeps_its_start_while_the_head_moves() {
    let cfg = config_with(
        "gap_after_secs = 60\ncanary_min_blocks = 4\nloop_sleep_secs = 2",
        &[(STATE, "state"), (A, "logs"), (B, "logs")],
    );
    let (_d, store) = open();
    let net = Net::new(false);
    for u in [A, B] {
        net.tune(u, |b| b.logs_fail = true);
    }
    follow(&cfg, &store, &net, async {
        for step in 1..=5 {
            secs(10).await;
            net.set_head(FULL_HEAD + step * 10);
        }
        assert!(store.segments().is_empty(), "stored before gap_after_secs");
        secs(700).await;
    })
    .await;
    let gaps = all::<Gap>(&store);
    assert_eq!(gaps[0].from_block, Some(FULL_HEAD - 3), "{gaps:?}");
}

#[tokio::test(start_paused = true)]
async fn an_empty_last_block_does_not_stall_the_follower() {
    let (_d, store) = open();
    let net = Net::new(false);
    net.silent.lock().unwrap().push(FULL_HEAD);
    follow(&cfg_lag(), &store, &net, async {
        secs(1).await;
        assert_covered(&store, FULL_HEAD - 3, FULL_HEAD - 1);
        net.set_head(FULL_HEAD + 4);
        secs(10).await;
    })
    .await;
    assert_covered(&store, FULL_HEAD - 3, FULL_HEAD + 4);
    assert!(all::<Gap>(&store).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_failed_range_is_retried_against_a_new_head() {
    let (_d, store) = open();
    let net = Net::new(false);
    net.set_head(FULL_HEAD - 9);
    collect_with_cfg(&cfg_lag(), &store, &net, 0).await;
    net.set_head(FULL_HEAD);
    for u in [A, B] {
        net.tune(u, |b| b.max_range = Some(5));
    }
    // The split of the 9 new blocks ends an inner piece on a block without logs.
    net.silent.lock().unwrap().push(FULL_HEAD - 4);
    follow(&cfg_lag(), &store, &net, async {
        secs(1).await;
        net.set_head(FULL_HEAD + 6);
        secs(60).await;
    })
    .await;
    assert_covered(&store, FULL_HEAD - 12, FULL_HEAD + 6);
    assert!(all::<Gap>(&store).is_empty());
}

#[tokio::test]
async fn an_inner_piece_near_the_head_is_not_trimmed() {
    let top = last_event_block(&Net::new(false));
    let expected = baseline_hashes(top).await;
    let (_d, store) = open();
    let net = Net::new(false);
    net.set_head(top - 9);
    collect_with_cfg(&cfg_lag(), &store, &net, top - 9 - FIRST_BLOCK).await;
    net.set_head(top);
    net.tune(A, |b| {
        b.max_range = Some(5);
        b.lag = 6;
    });
    collect_with_cfg(&cfg_lag(), &store, &net, 0).await;
    assert_covered(&store, FIRST_BLOCK, top);
    assert_eq!(hashes(&store), expected);
    let inner = accepted(&store)
        .into_iter()
        .find(|r| (r.0, r.1) == (top - 8, top - 4))
        .expect("the inner piece is stored whole");
    assert_eq!(inner.2["endpoint"], B);
}

#[tokio::test]
async fn far_below_the_head_an_empty_last_block_needs_the_quorum() {
    let (_d, store) = open();
    let net = Net::new(false);
    net.silent.lock().unwrap().push(FULL_HEAD - 61);
    collect_with_cfg(&cfg_lag(), &store, &net, 100).await;
    assert_covered(&store, FULL_HEAD - 100, FULL_HEAD);
    assert!(all::<Gap>(&store).is_empty());
    let chunk = &accepted(&store)[0];
    assert_eq!((chunk.0, chunk.1), (FULL_HEAD - 100, FULL_HEAD - 61));
    assert_eq!(chunk.2["confirmed_by"], B);
}

#[tokio::test]
async fn a_run_after_a_trimmed_range_continues_at_the_right_block() {
    let top = last_event_block(&Net::new(false));
    let expected = baseline_hashes(top + 2).await;
    let (dir, store) = open();
    let net = Net::new(false);
    net.set_head(top - 4);
    collect_with_cfg(&cfg_lag(), &store, &net, top - 4 - FIRST_BLOCK).await;
    net.set_head(top);
    for u in [A, B] {
        net.tune(u, |b| b.lag = 2);
    }
    collect_with_cfg(&cfg_lag(), &store, &net, 0).await;
    assert_covered(&store, FIRST_BLOCK, top - 2);

    drop(store);
    let store = Store::open(dir.path()).unwrap();
    for u in [A, B] {
        net.tune(u, |b| b.lag = 0);
    }
    net.set_head(top + 2);
    collect_with_cfg(&cfg_lag(), &store, &net, 0).await;
    assert_covered(&store, FIRST_BLOCK, top + 2);
    assert_eq!(hashes(&store), expected);
}

#[tokio::test]
async fn once_on_an_empty_store_collects_the_minimum() {
    let (_d, store) = open();
    let s = collect_with_cfg(&cfg_lag(), &store, &Net::new(false), 0).await;
    assert_eq!((s.cycles, s.blocks), (1, 4));
    assert_covered(&store, FULL_HEAD - 3, FULL_HEAD);
}

#[tokio::test]
async fn a_range_error_on_a_short_range_fails_over_instead_of_splitting() {
    let (_d, store) = open();
    let net = Net::new(false);
    net.tune(A, |b| {
        b.lag = 2;
        b.ahead_errors = true;
    });
    let s = collect_with_cfg(&cfg_short(), &store, &net, 3).await;
    assert_eq!(s.gaps, 0);
    assert_eq!(
        *net.log_calls.lock().unwrap(),
        vec![(A.to_owned(), 4), (B.to_owned(), 4)]
    );
    assert_covered(&store, FULL_HEAD - 3, FULL_HEAD);
}

#[tokio::test]
async fn a_backfill_in_parallel_leaves_a_short_remainder_unasked() {
    let cfg = config_with(
        "backfill_cycle_blocks = 300\nbackfill_concurrency = 4\ncanary_min_blocks = 4",
        &[(STATE, "state"), (A, "logs"), (B, "logs")],
    );
    let (_d, store) = open();
    let net = Net::new(false);
    // Two chunks of 300 and one block left over.
    let s = collect_with_cfg(&cfg, &store, &net, 600).await;
    assert_eq!(s.blocks, 600);
    assert!(logged_ranges(&net).iter().all(|n| *n >= 4));
    assert_covered(&store, FULL_HEAD - 600, FULL_HEAD - 1);
}

#[tokio::test]
async fn old_segments_of_a_pair_that_is_now_a_canary_rebuild_to_the_same_rows() {
    let (_d, store) = open();
    let net = Net::new(false);
    net.set_head(SPLIT_HEAD);
    collect(&store, &net, SPLIT_HEAD - FIRST_BLOCK, false).await;
    let before = hashes(&store);
    assert!(all::<PairEvent>(&store).iter().any(|e| e.pair == WBNB_PAIR));

    let mut cfg = config();
    cfg.canary_pairs.push(WBNB_PAIR.into());
    net.set_head(SPLIT_HEAD + 8);
    collect_with_cfg(&cfg, &store, &net, 0).await;
    let after = hashes(&store);
    store.rebuild(&CombinedNormalizer).unwrap();
    assert_eq!(hashes(&store), after);
    assert!(
        all::<PairEvent>(&store)
            .iter()
            .any(|e| e.pair == WBNB_PAIR && e.block_number <= SPLIT_HEAD),
        "old events of {before:?} were dropped"
    );
}

#[tokio::test]
async fn once_leaves_a_tail_below_the_minimum_for_the_next_run() {
    let cfg = cfg_short();
    let (_d, store) = open();
    let net = Net::new(false);
    net.set_head(SPLIT_HEAD);
    collect_with_cfg(&cfg, &store, &net, SPLIT_HEAD - FIRST_BLOCK).await;
    let asked = logged_ranges(&net).len();

    net.set_head(SPLIT_HEAD + 3);
    let short = collect_with_cfg(&cfg, &store, &net, 0).await;
    assert_eq!(short.cycles, 0);
    assert_eq!(logged_ranges(&net).len(), asked);

    net.set_head(SPLIT_HEAD + 4);
    let enough = collect_with_cfg(&cfg, &store, &net, 0).await;
    assert_eq!((enough.cycles, enough.blocks), (1, 4));
    assert_contiguous(&store);
}

#[tokio::test]
async fn halves_of_a_split_range_need_the_same_proof() {
    let (_d, store) = open();
    let net = Net::new(false);
    net.tune(A, |b| {
        b.max_range = Some(3);
        b.no_canary = true;
    });
    let cfg = config_with(
        "gap_after_secs = 0\ncanary_min_blocks = 4",
        &[(STATE, "state"), (A, "logs")],
    );
    let s = collect_with_cfg(&cfg, &store, &net, 4).await;
    assert!(s.gaps > 0);
    assert!(
        all::<Gap>(&store)
            .iter()
            .all(|g| g.reason.contains("canary"))
    );
    assert!(all::<PairEvent>(&store).is_empty());
}

struct SlowBinance;

impl collect::http::HttpGet for SlowBinance {
    async fn get(&self, _url: &str) -> Result<HttpResponse> {
        tokio::time::sleep(Duration::from_secs(60)).await;
        Ok(HttpResponse {
            status: 404,
            body: Vec::new(),
        })
    }
}

#[tokio::test(start_paused = true)]
async fn chain_cycles_continue_while_binance_is_fetching() {
    let (_d, store) = open();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let current = collect::binance::month_of_ms(now_ms);
    for (year, month) in (2019..=current.0).flat_map(|y| (1..=12).map(move |m| (y, m))) {
        if (year, month) >= current {
            break;
        }
        let file = format!("BNBUSDT-1m-{year:04}-{month:02}.zip");
        let meta = store::SegmentMeta {
            source: collect::binance::SOURCE.into(),
            kind: collect::binance::KIND_ARCHIVE.into(),
            cursor_from: Cursor::MIN,
            cursor_to: Cursor::MIN,
            retrieved_at_ms: 0,
            source_revision: Some(file.clone()),
        };
        store.write_raw(meta, file.as_bytes()).unwrap();
    }
    let cfg = cfg_short();
    let net = Net::new(false);
    let pool = RpcPool::new(
        &net,
        &cfg.endpoints,
        &cfg.canary_pairs,
        cfg.canary_min_blocks,
    );
    let binance =
        collect::binance::Config::from_toml("symbols = [\"BNBUSDT\"]\ninterval = \"1m\"").unwrap();
    let opts = collect::runner::RunOptions {
        binance_from: Some((2019, 1)),
        // Enough for a first cycle; every cycle then moves the head past the minimum.
        backfill_blocks: 10,
        ..Default::default()
    };
    let stop = AtomicBool::new(false);
    let mut cycles = 0;
    let started = tokio::time::Instant::now();
    let r = collect::runner::run_all(
        &store,
        &pool,
        &cfg,
        &binance,
        &SlowBinance,
        &opts,
        &stop,
        &mut |_| {
            cycles += 1;
            net.set_head(FULL_HEAD + cycles * 10);
            if cycles == 10 {
                stop.store(true, Ordering::Relaxed);
            }
        },
    )
    .await;
    assert_eq!(r.bsc.unwrap().cycles, 10);
    assert_eq!(r.binance_runs, 0, "the first Binance run is still waiting");
    assert!(started.elapsed() < Duration::from_secs(30));
}

// ---- canary list ----

/// One log endpoint, so a quiet canary has no peer to reach a quorum with.
fn cfg_alone(extra: &str) -> Config {
    config_with(
        &format!("gap_after_secs = 0\n{extra}"),
        &[(STATE, "state"), (A, "logs")],
    )
}

fn requests(store: &Store) -> Vec<Value> {
    store
        .segments()
        .iter()
        .filter(|e| e.kind == KIND_LOGS)
        .flat_map(|e| {
            let doc: Value = serde_json::from_slice(&store.read_raw(&e.id()).unwrap()).unwrap();
            assert_eq!(doc["canary"], CANARY, "one address per segment, the first");
            doc["requests"].as_array().unwrap().clone()
        })
        .collect()
}

#[tokio::test]
async fn a_short_range_is_proven_by_any_canary_pair() {
    let (_d, store) = open();
    let net = Net::new(false);
    net.tune(A, |b| b.canary = SECOND_CANARY);
    let s = collect_with_cfg(&cfg_alone(""), &store, &net, 3).await;
    assert_eq!((s.blocks, s.gaps), (4, 0));
    let requests = requests(&store);
    assert_eq!(requests.len(), 1);
    assert!(requests[0]["canary_logs"].as_u64().unwrap() > 0);
    assert!(requests[0]["confirmed_by"].is_null());
    assert!(all::<PairEvent>(&store).is_empty());
}

#[tokio::test]
async fn a_short_range_without_any_canary_log_goes_to_the_quorum() {
    let (_d, store) = open();
    let net = Net::new(false);
    for u in [A, B] {
        net.tune(u, |b| b.no_canary = true);
    }
    let s = collect_with_cfg(&config(), &store, &net, 3).await;
    assert_eq!((s.blocks, s.gaps), (4, 0));
    assert!(requests(&store)[0]["confirmed_by"].as_str().is_some());

    let (_d, store) = open();
    let s = collect_with_cfg(&cfg_alone(""), &store, &net, 3).await;
    assert!(s.gaps > 0);
}

#[tokio::test]
async fn no_canary_pair_is_decoded_as_an_event() {
    let (_d, store) = open();
    let mut cfg = config();
    cfg.canary_pairs.push(WBNB_PAIR.into());
    let net = Net::new(false);
    collect_with_cfg(&cfg, &store, &net, FULL_HEAD - FIRST_BLOCK).await;
    // The only tracked pair with logs in the fixtures is a canary here, so no event is left.
    assert!(all::<Pair>(&store).iter().any(|p| p.pair == WBNB_PAIR));
    assert!(all::<PairEvent>(&store).is_empty());
    let before = hashes(&store);
    store.rebuild(&CombinedNormalizer).unwrap();
    assert_eq!(hashes(&store), before);
}

#[test]
fn rpc_config_protects_short_ranges() {
    let cfg = Config::from_toml(include_str!("../../../config/rpc.toml")).unwrap();
    assert_eq!((cfg.loop_sleep_secs, cfg.canary_min_blocks), (2, 4));
    assert_eq!(cfg.canary_pairs, Config::default().canary_pairs);
    assert_eq!(cfg.canary_pairs.len(), 4);
    assert_eq!(cfg.canary_pairs[..2], [CANARY, SECOND_CANARY]);
}

#[test]
fn a_config_that_would_run_unprotected_is_rejected() {
    let endpoint = "\n[[endpoints]]\nurl = \"https://a.test\"\nrole = \"logs\"\n";
    let error = |settings: String| {
        Config::from_toml(&format!("{settings}{endpoint}"))
            .unwrap_err()
            .to_string()
    };
    let old = error(format!("canary_pair = \"{CANARY}\""));
    assert!(old.contains("unknown field `canary_pair`"), "{old}");
    assert!(old.contains("canary_pairs"), "{old}");
    assert!(error("canary_pairs = []".into()).contains("canary_pairs"));
    let second_is_bad = error(format!("canary_pairs = [\"{CANARY}\", \"0x12\"]"));
    assert!(second_is_bad.contains("canary_pairs"), "{second_is_bad}");
    assert!(error("canary_min_blocks = 0".into()).contains("positive"));
    assert!(error("cycle_blocks = 3".into()).contains("must not exceed cycle_blocks"));
}

#[tokio::test]
async fn chunks_fetched_past_a_trimmed_one_are_dropped() {
    let cfg = config_with(
        "backfill_cycle_blocks = 40\nbackfill_concurrency = 5\ncanary_min_blocks = 4",
        &[(STATE, "state"), (A, "logs"), (B, "logs")],
    );
    let (_d, store) = open();
    let net = Net::new(false);
    // Five chunks over 170 blocks: the fourth ends near the head on a block without logs.
    net.silent.lock().unwrap().push(FULL_HEAD - 10);
    collect_with_cfg(&cfg, &store, &net, 169).await;
    assert_covered(&store, FULL_HEAD - 169, FULL_HEAD - 11);
    assert!(
        logged_ranges(&net).contains(&10),
        "the fifth chunk was fetched"
    );
}

/// Few public nodes serve long ranges, so the second opinion needs a shorter one.
#[tokio::test]
async fn a_quorum_no_peer_can_serve_splits_the_range_until_one_can() {
    let (_d, store) = open();
    let net = Net::new(false);
    net.tune(B, |b| {
        b.max_range = Some(25);
        b.range_msg = "log query range must not exceed 25 blocks";
    });
    net.silent.lock().unwrap().push(FULL_HEAD - 61);
    collect_with(&cfg_lag(), &store, &net, 100, true)
        .await
        .unwrap();
    assert!(all::<Gap>(&store).is_empty());
    assert_covered(&store, FULL_HEAD - 100, FULL_HEAD);
    let piece = accepted(&store)
        .into_iter()
        .find(|r| r.1 == FULL_HEAD - 61)
        .unwrap();
    assert!(piece.0 > FULL_HEAD - 100, "the range was split");
    assert!(piece.2["confirmed_by"].is_string());
}
