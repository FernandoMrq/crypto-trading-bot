#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use bot_core::{Cursor, Gap, Pair, Sellable, Table, TokenSnapshot};
use collect::bsc_pairs::{self, Config, SOURCE, WBNB};
use collect::http::{HttpPost, HttpResponse};
use collect::rpc_pool::{EndpointConfig, Role, RpcPool};
use collect::token_snapshot::{
    self as ts, Schedule, SnapshotConfig, SnapshotDoc, Snapshotter, Taken, Tracker, decode_text,
    loss_bps, u256_decimal,
};
use collect::{CollectError, CombinedNormalizer, Result};
use serde_json::{Value, json};
use store::Store;
use tiny_keccak::{Hasher, Keccak};

const TOKEN: &str = "0x1111111111111111111111111111111111111111";
const TOKEN_HIGH: &str = "0xdddddddddddddddddddddddddddddddddddddddd";
const PAIR: &str = "0x2222222222222222222222222222222222222222";
const PAIR2: &str = "0x6666666666666666666666666666666666666666";
const CREATOR: &str = "0x3333333333333333333333333333333333333333";
const OWNER: &str = "0x4444444444444444444444444444444444444444";
const S1: &str = "https://s1.test";
const S2: &str = "https://s2.test";
const SPEND: u128 = 10_000_000_000_000_000;
const MIN: i64 = 60_000;
const T0: i64 = 1_800_000_000_000;

fn keccak(s: &str) -> String {
    let mut out = [0u8; 32];
    let mut k = Keccak::v256();
    k.update(s.as_bytes());
    k.finalize(&mut out);
    hex::encode(out)
}

fn word(n: u128) -> String {
    format!("{n:064x}")
}

fn addr_word(a: &str) -> String {
    format!("{:0>64}", a.trim_start_matches("0x"))
}

fn abi_string(s: &str) -> String {
    let padded = format!(
        "{:0<width$}",
        hex::encode(s),
        width = s.len().div_ceil(32) * 64
    );
    format!("0x{}{}{padded}", word(32), word(s.len() as u128))
}

fn amounts(a: u128, b: u128) -> String {
    format!("0x{}{}{}{}", word(32), word(2), word(a), word(b))
}

fn ok(ret: &str) -> Value {
    json!({"status": "0x1", "returnData": ret, "logs": [], "gasUsed": "0x1"})
}

fn revert() -> Value {
    json!({"status": "0x0", "returnData": "0x", "error": {"code": 3, "message": "execution reverted"}})
}

fn block(calls: Vec<Value>) -> Value {
    json!([{"number": "0x65", "timestamp": "0x6b29723b", "calls": calls}])
}

const EXPECTED: u128 = 1_000_000_000_000;
const QUOTE: u128 = 9_000_000_000_000_000;

/// Simulate responses for a token with the given buy and sell tax in percent.
fn sims(buy_pct: u128, sell_pct: u128) -> (Value, Value) {
    let received = EXPECTED * (100 - buy_pct) / 100;
    let actual = QUOTE * (100 - sell_pct) / 100;
    let r1 = block(vec![
        ok(&amounts(SPEND, EXPECTED)),
        ok("0x"),
        ok(&format!("0x{}", word(received))),
    ]);
    let r2 = block(vec![
        ok("0x"),
        ok(&format!("0x{}", word(received))),
        ok(&format!("0x{}", word(1))),
        ok(&amounts(received, QUOTE)),
        ok("0x"),
        ok(&format!("0x{}", word(actual))),
    ]);
    (r1, r2)
}

/// Two simulated blocks for the delayed-sell check: `[buy, approve]`, then the sell calls
/// copied from round 2 so a passing delayed check matches the immediate tax.
fn delayed_sims(buy_pct: u128, sell_pct: u128) -> Value {
    let (_, r2) = sims(buy_pct, sell_pct);
    let calls = r2[0]["calls"].as_array().unwrap();
    json!([
        {"number": "0x65", "timestamp": "0x6b29723b", "calls": [ok("0x"), ok("0x")]},
        {"number": "0x66", "timestamp": "0x6b29723c",
         "calls": [calls[3].clone(), calls[4].clone(), calls[5].clone()]},
    ])
}

#[derive(Clone)]
struct World {
    code: &'static str,
    name: Option<String>,
    symbol: Option<String>,
    decimals: Option<String>,
    supply: Option<String>,
    owner: Option<String>,
    reserves: (u128, u128),
    lp: (u128, u128, u128),
    sim1: Value,
    sim2: Value,
    delayed: Value,
}

impl World {
    fn standard() -> World {
        let (sim1, sim2) = sims(5, 10);
        World {
            code: "0x6001",
            name: Some(abi_string("Test Token")),
            symbol: Some(abi_string("TST")),
            decimals: Some(format!("0x{}", word(9))),
            supply: Some(format!("0x{}", word(10u128.pow(27)))),
            owner: Some(format!("0x{}", addr_word(OWNER))),
            reserves: (EXPECTED * 10, 5_000_000_000_000_000_000),
            lp: (10_000, 4_000, 1_000),
            sim1,
            sim2,
            delayed: delayed_sims(5, 10),
        }
    }

    fn with_sims(mut self, s: (Value, Value)) -> World {
        (self.sim1, self.sim2) = s;
        self
    }

    fn with_delayed(mut self, delayed: Value) -> World {
        self.delayed = delayed;
        self
    }
}

#[derive(Clone, Default)]
struct Behavior {
    no_batch: bool,
    no_simulate: bool,
    down: bool,
    sim_error: bool,
    reject_delayed_override: bool,
}

struct Net {
    head: Mutex<u64>,
    behaviors: Mutex<HashMap<String, Behavior>>,
    world: Mutex<World>,
    posts: Mutex<Vec<(String, usize)>>,
}

impl Net {
    fn new(world: World) -> Net {
        Net {
            head: Mutex::new(100),
            behaviors: Mutex::new(
                [S1, S2]
                    .iter()
                    .map(|u| (u.to_string(), Behavior::default()))
                    .collect(),
            ),
            world: Mutex::new(world),
            posts: Mutex::new(Vec::new()),
        }
    }

    fn tune(&self, url: &str, f: impl FnOnce(&mut Behavior)) {
        f(self.behaviors.lock().unwrap().get_mut(url).unwrap());
    }

    fn call(&self, w: &World, params: &Value) -> Option<String> {
        let to = params[0]["to"].as_str().unwrap().to_ascii_lowercase();
        let data = params[0]["data"].as_str().unwrap();
        let sel = &data[2..10];
        let hex_of = |n: u128| Some(format!("0x{}", word(n)));
        if to == PAIR || to == PAIR2 {
            return match sel {
                ts::SEL_GET_RESERVES => Some(format!(
                    "0x{}{}{}",
                    word(w.reserves.0),
                    word(w.reserves.1),
                    word(1)
                )),
                ts::SEL_TOTAL_SUPPLY => hex_of(w.lp.0),
                _ if data.ends_with("dead") => hex_of(w.lp.1),
                _ => hex_of(w.lp.2),
            };
        }
        match sel {
            ts::SEL_NAME => w.name.clone(),
            ts::SEL_SYMBOL => w.symbol.clone(),
            ts::SEL_DECIMALS => w.decimals.clone(),
            ts::SEL_TOTAL_SUPPLY => w.supply.clone(),
            ts::SEL_OWNER => w.owner.clone(),
            _ => None,
        }
    }

    fn one(&self, b: &Behavior, req: &Value) -> Value {
        let id = req["id"].clone();
        let err =
            |m: &str| json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": m}});
        let result = |v: Value| json!({"jsonrpc": "2.0", "id": id, "result": v});
        let w = self.world.lock().unwrap().clone();
        let params = &req["params"];
        match req["method"].as_str().unwrap() {
            "eth_chainId" => result(json!("0x38")),
            "eth_blockNumber" => {
                let mut h = self.head.lock().unwrap();
                *h += 1;
                result(json!(format!("{:#x}", *h)))
            }
            "eth_getCode" => result(json!(w.code)),
            "eth_getTransactionByHash" => {
                result(json!({"from": CREATOR.to_uppercase().replace("0X", "0x")}))
            }
            "eth_call" => match self.call(&w, params) {
                Some(v) => result(json!(v)),
                None => err("execution reverted"),
            },
            "eth_simulateV1" if b.no_simulate => err("Only core evm requests are allowed"),
            "eth_simulateV1" if b.sim_error => err("header not found"),
            "eth_simulateV1" => {
                let blocks = params[0]["blockStateCalls"].as_array().unwrap();
                let calls = blocks[0]["calls"].as_array().unwrap();
                match (blocks.len(), calls.len()) {
                    (2, 2) if b.reject_delayed_override => err("blockOverrides are not supported"),
                    (2, 2) if blocks[1]["blockOverrides"]["time"].as_str().is_none() => {
                        err("missing block time override")
                    }
                    (2, 2) => result(w.delayed.clone()),
                    (_, 1) => result(block(vec![ok(&format!("0x{}", word(42)))])),
                    (_, 3) => result(w.sim1),
                    (_, 6) => result(w.sim2),
                    _ => err("unexpected"),
                }
            }
            other => err(&format!("unsupported {other}")),
        }
    }
}

impl HttpPost for &Net {
    async fn post_json(&self, url: &str, body: &[u8]) -> Result<HttpResponse> {
        let b = self.behaviors.lock().unwrap().get(url).cloned().unwrap();
        if b.down {
            return Err(CollectError::Http("connection refused".into()));
        }
        let req: Value = serde_json::from_slice(body).unwrap();
        let reply = match req.as_array() {
            Some(_) if b.no_batch => {
                json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": "batch not supported"}})
            }
            Some(items) => {
                self.posts
                    .lock()
                    .unwrap()
                    .push((url.to_owned(), items.len()));
                Value::Array(items.iter().map(|r| self.one(&b, r)).collect())
            }
            None => {
                self.posts.lock().unwrap().push((url.to_owned(), 1));
                self.one(&b, &req)
            }
        };
        Ok(HttpResponse {
            status: 200,
            body: serde_json::to_vec(&reply).unwrap(),
        })
    }
}

fn pool<'a>(net: &'a Net, urls: &[&str]) -> RpcPool<&'a Net> {
    let eps: Vec<EndpointConfig> = urls
        .iter()
        .map(|u| EndpointConfig {
            url: (*u).to_owned(),
            role: Role::State,
            min_interval_ms: 0,
        })
        .collect();
    let canaries = ["0x16b9a82891338f9ba80e2d6970fdda79d1eb0dae".to_owned()];
    RpcPool::new(net, &eps, &canaries, 20)
}

fn ticking() -> impl Fn() -> i64 {
    let t = Arc::new(AtomicI64::new(T0 * 1000));
    move || t.fetch_add(1_000_000, Ordering::SeqCst)
}

fn open() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    (dir, store)
}

fn pair(token0: &str, token1: &str, created_ms: i64) -> Pair {
    Pair {
        pair: PAIR.into(),
        token0: token0.into(),
        token1: token1.into(),
        factory: bsc_pairs::FACTORY.into(),
        block_number: 1,
        block_hash: "0xaa".into(),
        tx_hash: "0xbb".into(),
        log_index: 0,
        event_time_ms: created_ms,
        available_at_ms: created_ms + 999,
        seq: 1,
    }
}

fn token_pair() -> Pair {
    pair(TOKEN, WBNB, T0)
}

async fn snapshot_with(world: World, tune: impl FnOnce(&Net)) -> (TokenSnapshot, Net) {
    let net = Net::new(world);
    tune(&net);
    let row = take_one(&net).await;
    (row, net)
}

async fn take_one(net: &Net) -> TokenSnapshot {
    let (_dir, store) = open();
    let cfg = SnapshotConfig::default();
    let pool = pool(net, &[S1, S2]);
    let mut snap = Snapshotter::new(&store, &pool, &cfg)
        .await
        .unwrap()
        .with_clock(ticking());
    match snap.take(&token_pair()).await.unwrap() {
        Taken::Row(r) => *r,
        Taken::Failed(why) => panic!("snapshot failed: {why}"),
    }
}

#[test]
fn selectors_and_topics_are_keccak_of_their_signatures() {
    let sels = [
        (ts::SEL_NAME, "name()"),
        (ts::SEL_SYMBOL, "symbol()"),
        (ts::SEL_DECIMALS, "decimals()"),
        (ts::SEL_TOTAL_SUPPLY, "totalSupply()"),
        (ts::SEL_OWNER, "owner()"),
        (ts::SEL_BALANCE_OF, "balanceOf(address)"),
        (ts::SEL_GET_RESERVES, "getReserves()"),
        (ts::SEL_APPROVE, "approve(address,uint256)"),
        (ts::SEL_GET_AMOUNTS_OUT, "getAmountsOut(uint256,address[])"),
        (
            ts::SEL_BUY,
            "swapExactETHForTokensSupportingFeeOnTransferTokens(uint256,address[],address,uint256)",
        ),
        (
            ts::SEL_SELL,
            "swapExactTokensForTokensSupportingFeeOnTransferTokens(uint256,uint256,address[],address,uint256)",
        ),
    ];
    for (sel, sig) in sels {
        assert_eq!(sel, &keccak(sig)[..8], "{sig}");
    }
    let topics = [
        (
            bsc_pairs::TOPIC_PAIR_CREATED,
            "PairCreated(address,address,address,uint256)",
        ),
        (bsc_pairs::TOPIC_SYNC, "Sync(uint112,uint112)"),
        (
            bsc_pairs::TOPIC_SWAP,
            "Swap(address,uint256,uint256,uint256,uint256,address)",
        ),
        (bsc_pairs::TOPIC_MINT, "Mint(address,uint256,uint256)"),
        (
            bsc_pairs::TOPIC_BURN,
            "Burn(address,uint256,uint256,address)",
        ),
    ];
    for (topic, sig) in topics {
        assert_eq!(topic, format!("0x{}", keccak(sig)), "{sig}");
    }
}

#[test]
fn decoders_and_tax_math() {
    let bytes = |s: &str| hex::decode(s.trim_start_matches("0x")).unwrap();
    assert_eq!(
        decode_text(&bytes(&abi_string("Wrapped"))).unwrap(),
        "Wrapped"
    );
    let mut b32 = [0u8; 32];
    b32[..3].copy_from_slice(b"MKR");
    assert_eq!(decode_text(&b32).unwrap(), "MKR");
    assert_eq!(
        decode_text(&bytes(&abi_string(&"A".repeat(100))))
            .unwrap()
            .len(),
        64
    );
    assert_eq!(
        decode_text(&bytes(&abi_string("a\nb\u{0}c"))).unwrap(),
        "a\u{fffd}b\u{fffd}c"
    );
    assert_eq!(decode_text(&[1, 2, 3]), None);
    assert_eq!(decode_text(&[]), None);

    let w = |n: u128| -> [u8; 32] { bytes(&format!("0x{}", word(n))).try_into().unwrap() };
    assert_eq!(loss_bps(&w(1000), &w(950)), Some(500));
    assert_eq!(loss_bps(&w(1000), &w(1000)), Some(0));
    assert_eq!(loss_bps(&w(1000), &w(2000)), Some(0));
    assert_eq!(loss_bps(&w(1000), &w(0)), Some(10_000));
    assert_eq!(loss_bps(&w(0), &w(5)), None);
    let mut big = [0u8; 32];
    big[6] = 1;
    let mut big_less = [0u8; 32];
    big_less[7] = 0xC0;
    assert_eq!(loss_bps(&big, &big_less), Some(2500));
    assert_eq!(
        u256_decimal(&big),
        "1606938044258990275541962092341162602522202993782792835301376"
    );
    assert_eq!(u256_decimal(&[0; 32]), "0");
}

#[tokio::test]
async fn standard_token_decodes_and_prices_taxes() {
    let (row, _) = snapshot_with(World::standard(), |_| {}).await;
    assert_eq!(row.token, TOKEN);
    assert_eq!(row.pair, PAIR);
    assert_eq!(
        (row.name.as_str(), row.symbol.as_str()),
        ("Test Token", "TST")
    );
    assert_eq!(row.decimals, Some(9));
    assert_eq!(
        row.total_supply.as_deref(),
        Some("1000000000000000000000000000")
    );
    assert_eq!(row.owner.as_deref(), Some(OWNER));
    assert_eq!(row.creator.as_deref(), Some(CREATOR));
    assert_eq!(
        row.bytecode_hash,
        format!("0x{}", keccak_bytes(&[0x60, 0x01]))
    );
    assert_eq!(row.reserve_token.0, EXPECTED * 10);
    assert_eq!(row.reserve_quote.0, 5_000_000_000_000_000_000);
    assert_eq!(row.lp_burned_share_bps, Some(5000));
    assert_eq!(row.sellable, Sellable::Yes);
    assert_eq!(row.buy_tax_bps, Some(500));
    assert_eq!(row.sell_tax_bps, Some(1000));
    assert_eq!(row.method, "simulate_v1");
    assert!(row.block_number > 100);
    assert_eq!(row.available_at_ms, row.event_time_ms);
    assert_eq!(row.event_time_ms, T0);
}

fn keccak_bytes(b: &[u8]) -> String {
    let mut out = [0u8; 32];
    let mut k = Keccak::v256();
    k.update(b);
    k.finalize(&mut out);
    hex::encode(out)
}

#[tokio::test]
async fn non_standard_tokens_keep_unknowns_as_none() {
    let mut name32 = [0u8; 32];
    name32[..5].copy_from_slice(b"Maker");
    let mut huge = [0u8; 32];
    huge[6] = 1;
    let world = World {
        name: Some(format!("0x{}", hex::encode(name32))),
        owner: None,
        decimals: None,
        supply: Some(format!("0x{}", hex::encode(huge))),
        ..World::standard()
    };
    let (row, _) = snapshot_with(world, |_| {}).await;
    assert_eq!(row.name, "Maker");
    assert_eq!(row.owner, None);
    assert_eq!(row.decimals, None);
    assert_eq!(
        row.total_supply.as_deref(),
        Some("1606938044258990275541962092341162602522202993782792835301376")
    );
}

#[tokio::test]
async fn reserves_follow_the_token_side() {
    let net = Net::new(World::standard());
    let (_dir, store) = open();
    let cfg = SnapshotConfig::default();
    let pool = pool(&net, &[S1]);
    let mut snap = Snapshotter::new(&store, &pool, &cfg)
        .await
        .unwrap()
        .with_clock(ticking());
    let Taken::Row(row) = snap.take(&pair(WBNB, TOKEN_HIGH, T0)).await.unwrap() else {
        panic!("no row");
    };
    assert_eq!(row.token, TOKEN_HIGH);
    assert_eq!(row.reserve_token.0, 5_000_000_000_000_000_000);
    assert_eq!(row.reserve_quote.0, EXPECTED * 10);
}

#[tokio::test]
async fn sellability_verdicts() {
    #[allow(clippy::type_complexity)]
    let cases: Vec<(&str, World, Sellable, Option<u32>, Option<u32>)> = {
        let std_sims = sims(5, 10);
        let mut sell_revert = std_sims.1.clone();
        sell_revert[0]["calls"][4] = revert();
        let mut buy_revert = std_sims.0.clone();
        buy_revert[0]["calls"][1] = revert();
        let mut quote_revert = std_sims.0.clone();
        quote_revert[0]["calls"][0] = revert();
        let mut malformed = std_sims.0.clone();
        malformed[0]["calls"].as_array_mut().unwrap().pop();
        let mut zero_out = sims(0, 100);
        zero_out.1[0]["calls"][5] = ok(&format!("0x{}", word(0)));
        let mut approve_revert = std_sims.1.clone();
        approve_revert[0]["calls"][2] = revert();
        let mut differs = std_sims.1.clone();
        differs[0]["calls"][1] = ok(&format!("0x{}", word(1)));
        let mut no_quote = std_sims.1.clone();
        no_quote[0]["calls"][3] = revert();
        let mut delayed_no_quote = delayed_sims(5, 10);
        delayed_no_quote[1]["calls"][0] = revert();
        let w = World::standard();
        vec![
            (
                "5% buy, 10% sell",
                w.clone(),
                Sellable::Yes,
                Some(500),
                Some(1000),
            ),
            (
                "no tax",
                w.clone()
                    .with_sims(sims(0, 0))
                    .with_delayed(delayed_sims(0, 0)),
                Sellable::Yes,
                Some(0),
                Some(0),
            ),
            (
                "sell reverts",
                w.clone().with_sims((std_sims.0.clone(), sell_revert)),
                Sellable::No,
                Some(500),
                None,
            ),
            (
                "approve reverts",
                w.clone().with_sims((std_sims.0.clone(), approve_revert)),
                Sellable::No,
                Some(500),
                None,
            ),
            (
                "sell pays nothing",
                w.clone().with_sims(zero_out),
                Sellable::No,
                Some(0),
                Some(10_000),
            ),
            (
                "sell quote missing",
                w.clone()
                    .with_sims((std_sims.0.clone(), no_quote))
                    .with_delayed(delayed_no_quote),
                Sellable::Yes,
                Some(500),
                None,
            ),
            (
                "buy reverts",
                w.clone().with_sims((buy_revert, std_sims.1.clone())),
                Sellable::Unknown,
                None,
                None,
            ),
            (
                "buy quote reverts",
                w.clone().with_sims((quote_revert, std_sims.1.clone())),
                Sellable::Unknown,
                None,
                None,
            ),
            (
                "malformed round 1",
                w.clone().with_sims((malformed, std_sims.1.clone())),
                Sellable::Unknown,
                None,
                None,
            ),
            (
                "round 2 buys a different amount",
                w.clone().with_sims((std_sims.0.clone(), differs)),
                Sellable::Unknown,
                Some(500),
                None,
            ),
            (
                "round 2 is an error",
                w.with_sims((std_sims.0, json!("garbage"))),
                Sellable::Unknown,
                Some(500),
                None,
            ),
        ]
    };
    for (name, world, sellable, buy, sell) in cases {
        let (row, _) = snapshot_with(world, |_| {}).await;
        assert_eq!(
            (
                row.sellable,
                row.buy_tax_bps,
                row.sell_tax_bps,
                row.method.as_str()
            ),
            (sellable, buy, sell, "simulate_v1"),
            "{name}"
        );
    }
}

#[tokio::test]
async fn delayed_sell_revert_vetoes_a_passing_immediate_round_trip() {
    let mut delayed = delayed_sims(5, 10);
    delayed[1]["calls"][1] = revert();
    let (row, _) = snapshot_with(World::standard().with_delayed(delayed), |_| {}).await;
    assert_eq!(row.sellable, Sellable::No);
    assert_eq!(row.buy_tax_bps, Some(500));
    assert_eq!(row.method, "simulate_v1");
}

#[tokio::test]
async fn delayed_sell_higher_tax_becomes_the_worst_sell_tax() {
    let (row, _) = snapshot_with(World::standard().with_delayed(delayed_sims(5, 80)), |_| {}).await;
    assert_eq!(row.sellable, Sellable::Yes);
    assert_eq!(row.buy_tax_bps, Some(500));
    assert_eq!(row.sell_tax_bps, Some(8000));
}

#[tokio::test]
async fn unsupported_delayed_override_keeps_the_immediate_verdict() {
    let (row, net) = snapshot_with(World::standard(), |n| {
        for u in [S1, S2] {
            n.tune(u, |b| b.reject_delayed_override = true);
        }
    })
    .await;
    assert_eq!(
        (row.sellable, row.buy_tax_bps, row.sell_tax_bps),
        (Sellable::Yes, Some(500), Some(1000))
    );
    assert!(
        net.posts.lock().unwrap().len() >= 4,
        "fourth request is the rejected delayed-sell override"
    );
}

#[tokio::test]
async fn endpoint_errors_and_missing_support_never_become_yes() {
    let net = Net::new(World::standard());
    let (_dir, store) = open();
    let cfg = SnapshotConfig::default();
    let pool = pool(&net, &[S1, S2]);
    let mut snap = Snapshotter::new(&store, &pool, &cfg)
        .await
        .unwrap()
        .with_clock(ticking());
    net.tune(S1, |b| b.sim_error = true);
    net.tune(S2, |b| b.sim_error = true);
    let Taken::Row(row) = snap.take(&token_pair()).await.unwrap() else {
        panic!("no row");
    };
    assert_eq!(
        (row.sellable, row.method.as_str()),
        (Sellable::Unknown, "simulate_v1")
    );
    assert_eq!((row.buy_tax_bps, row.sell_tax_bps), (None, None));

    let (row, _) = snapshot_with(World::standard(), |n| {
        n.tune(S1, |b| b.no_simulate = true);
        n.tune(S2, |b| b.no_simulate = true);
    })
    .await;
    assert_eq!(
        (row.sellable, row.method.as_str()),
        (Sellable::Unknown, "none")
    );
    assert_eq!(row.name, "Test Token");
}

#[tokio::test]
async fn simulate_support_is_probed_per_endpoint_and_requests_are_batched() {
    let net = Net::new(World::standard());
    net.tune(S1, |b| b.no_simulate = true);
    net.tune(S2, |b| b.no_batch = true);
    let (_dir, store) = open();
    let cfg = SnapshotConfig::default();
    let pool = pool(&net, &[S1, S2]);
    let mut snap = Snapshotter::new(&store, &pool, &cfg)
        .await
        .unwrap()
        .with_clock(ticking());
    let caps: Vec<_> = snap
        .caps()
        .iter()
        .map(|c| (c.url.as_str(), c.batch, c.simulate))
        .collect();
    assert_eq!(caps, [(S1, true, false), (S2, false, true)]);

    net.posts.lock().unwrap().clear();
    let Taken::Row(row) = snap.take(&token_pair()).await.unwrap() else {
        panic!("no row");
    };
    assert_eq!(row.sellable, Sellable::Yes);
    let posts = net.posts.lock().unwrap().clone();
    assert_eq!(
        posts,
        [
            (S1.into(), 12),
            (S2.into(), 1),
            (S2.into(), 1),
            (S2.into(), 1)
        ],
        "one facts batch, then the immediate rounds and the delayed-sell round"
    );
    assert_eq!(snap.requests, 4);

    net.posts.lock().unwrap().clear();
    let Taken::Row(_) = snap.take(&token_pair()).await.unwrap() else {
        panic!("no row");
    };
    let posts = net.posts.lock().unwrap().clone();
    assert_eq!(
        posts.len(),
        11 + 3,
        "S2 has no batch: sequential facts, no creator refetch"
    );
    assert!(posts.iter().all(|(u, _)| u == S2));
}

#[tokio::test]
async fn failed_endpoint_fails_over_and_total_failure_records_a_gap() {
    let net = Net::new(World::standard());
    let (_dir, store) = open();
    let cfg = SnapshotConfig::default();
    let pool = pool(&net, &[S1, S2]);
    let mut snap = Snapshotter::new(&store, &pool, &cfg)
        .await
        .unwrap()
        .with_clock(ticking());
    net.tune(S1, |b| b.down = true);
    let Taken::Row(row) = snap.take(&token_pair()).await.unwrap() else {
        panic!("failover should serve the snapshot");
    };
    assert_eq!(row.sellable, Sellable::Yes);

    net.tune(S2, |b| b.down = true);
    let Taken::Failed(why) = snap.take(&token_pair()).await.unwrap() else {
        panic!("expected a failure");
    };
    assert!(why.contains("no state endpoint served"));
    assert_eq!(store.scan::<TokenSnapshot>(Cursor::MAX).unwrap().len(), 1);
    let gaps = store.scan::<Gap>(Cursor::MAX).unwrap();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].table, Table::TokenSnapshots);
    assert!(gaps[0].reason.contains(PAIR));
}

#[tokio::test]
async fn snapshots_are_immutable_rows_that_rebuild_reproduces() {
    let net = Net::new(World::standard());
    let (_dir, store) = open();
    let cfg = SnapshotConfig::default();
    let pool = pool(&net, &[S1, S2]);
    let mut snap = Snapshotter::new(&store, &pool, &cfg)
        .await
        .unwrap()
        .with_clock(ticking());
    let Taken::Row(first) = snap.take(&token_pair()).await.unwrap() else {
        panic!("no row");
    };
    net.world.lock().unwrap().reserves = (7, 8);
    let Taken::Row(second) = snap.take(&token_pair()).await.unwrap() else {
        panic!("no row");
    };

    let rows = store.scan::<TokenSnapshot>(Cursor::MAX).unwrap();
    assert_eq!(rows, [*first.clone(), *second.clone()]);
    assert!(first.seq < second.seq && first.block_number < second.block_number);
    assert_eq!(
        rows[0].reserve_token.0,
        EXPECTED * 10,
        "the first row is not updated in place"
    );
    assert_eq!(rows[1].reserve_token.0, 7);
    let segments = store.segments();
    assert_eq!(
        segments
            .iter()
            .filter(|e| e.source == SOURCE && e.kind == ts::KIND_SNAPSHOT)
            .count(),
        2
    );

    let before = store.table_hash(Table::TokenSnapshots).unwrap();
    store.rebuild(&CombinedNormalizer).unwrap();
    assert_eq!(store.table_hash(Table::TokenSnapshots).unwrap(), before);
    assert_eq!(store.scan::<TokenSnapshot>(Cursor::MAX).unwrap(), rows);

    let entry = segments
        .iter()
        .find(|e| e.kind == ts::KIND_SNAPSHOT)
        .unwrap();
    let doc: SnapshotDoc = serde_json::from_slice(&store.read_raw(&entry.id()).unwrap()).unwrap();
    let methods: Vec<&str> = doc
        .exchanges
        .iter()
        .map(|e| e.request["method"].as_str().unwrap())
        .collect();
    assert!(methods.contains(&"eth_simulateV1") && methods.contains(&"eth_getTransactionByHash"));
    let sell = doc
        .exchanges
        .iter()
        .find(|e| e.label == "sim_sell")
        .unwrap();
    assert_eq!(
        sell.request["params"][1], "0x64",
        "round 2 is pinned to the head, not latest"
    );
    let sell_call = sell.request["params"][0]["blockStateCalls"][0]["calls"][4]["data"]
        .as_str()
        .unwrap();
    assert!(sell_call.starts_with(&format!("0x{}", ts::SEL_SELL)));
    assert_eq!(
        sell_call.len(),
        2 + 8 + 64 * 8,
        "five head words, path length and two path entries"
    );
    let delayed = doc
        .exchanges
        .iter()
        .find(|e| e.label == "sim_delayed_sell")
        .unwrap();
    let blocks = delayed.request["params"][0]["blockStateCalls"]
        .as_array()
        .unwrap();
    assert_eq!(blocks.len(), 2);
    let time = blocks[1]["blockOverrides"]["time"].as_str().unwrap();
    assert_eq!(
        u64::from_str_radix(time.trim_start_matches("0x"), 16).unwrap(),
        u64::from_str_radix("6b29723b", 16).unwrap() + 300,
        "delayed sell moves the second block timestamp forward by the configured delay"
    );

    // An old raw document has no delayed_sell_delay_s field and no delayed exchange.
    let mut old: Value = serde_json::from_slice(&store.read_raw(&entry.id()).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("delayed_sell_delay_s");
    old["exchanges"]
        .as_array_mut()
        .unwrap()
        .retain(|e| e["label"] != "sim_delayed_sell");
    let old_doc: SnapshotDoc = serde_json::from_value(old).unwrap();
    assert_eq!(old_doc.delayed_sell_delay_s, 0);
    assert_eq!(ts::derive(&old_doc).unwrap(), *first);
}

#[tokio::test]
async fn creator_is_fetched_once_per_pair() {
    let net = Net::new(World::standard());
    let (_dir, store) = open();
    let cfg = SnapshotConfig::default();
    let pool = pool(&net, &[S1]);
    let mut snap = Snapshotter::new(&store, &pool, &cfg)
        .await
        .unwrap()
        .with_clock(ticking());
    snap.take(&token_pair()).await.unwrap();
    snap.take(&token_pair()).await.unwrap();
    let rows = store.scan::<TokenSnapshot>(Cursor::MAX).unwrap();
    assert!(rows.iter().all(|r| r.creator.as_deref() == Some(CREATOR)));
    let with_fetch = store
        .segments()
        .iter()
        .filter(|e| e.kind == ts::KIND_SNAPSHOT)
        .filter(|e| {
            let doc: SnapshotDoc =
                serde_json::from_slice(&store.read_raw(&e.id()).unwrap()).unwrap();
            doc.exchanges.iter().any(|x| x.label == "creator_tx")
        })
        .count();
    assert_eq!(with_fetch, 1);
}

fn tracker() -> Tracker {
    Tracker::new(Schedule::new(&SnapshotConfig::default(), 72))
}

#[test]
fn schedule_has_offsets_then_periodic_slots() {
    let s = Schedule::new(&SnapshotConfig::default(), 72);
    let early: Vec<i64> = s
        .slots
        .iter()
        .filter(|s| s.early)
        .map(|s| s.offset_ms / MIN)
        .collect();
    let periodic: Vec<i64> = s
        .slots
        .iter()
        .filter(|s| !s.early)
        .map(|s| s.offset_ms / MIN)
        .collect();
    assert_eq!(early, [1, 4, 14, 59]);
    assert_eq!(periodic, (1..=12).map(|k| k * 360).collect::<Vec<_>>());
}

#[test]
fn fresh_pair_gets_its_offsets_on_time() {
    let mut t = tracker();
    t.register(token_pair(), None, T0 + 5_000);
    assert_eq!(t.skipped_passed, 0);
    assert!(t.next_job(T0 + MIN - 1).is_none());
    let job = t.next_job(T0 + MIN + 30_000).unwrap();
    assert_eq!((job.slot, job.early, job.due_ms), (0, true, T0 + MIN));
    assert!(
        t.next_job(T0 + MIN + 31_000).is_some(),
        "not completed yet, still due"
    );
    t.complete(&job);
    assert!(t.next_job(T0 + MIN + 31_000).is_none());
    assert_eq!(t.next_job(T0 + 4 * MIN).unwrap().slot, 1);
}

#[test]
fn backfilled_pair_skips_passed_offsets() {
    let mut t = tracker();
    t.register(token_pair(), None, T0 + 30 * MIN);
    assert_eq!(
        t.skipped_passed, 3,
        "1, 4 and 14 minutes are not taken late"
    );
    assert!(t.next_job(T0 + 30 * MIN).is_none());
    assert_eq!(t.next_job(T0 + 59 * MIN).unwrap().slot, 3);

    let mut t = tracker();
    t.register(token_pair(), None, T0 + 400 * MIN);
    assert_eq!(t.skipped_passed, 5, "four offsets and the 6 h slot");
    assert_eq!(t.next_job(T0 + 720 * MIN).unwrap().slot, 5);

    let mut t = tracker();
    t.register(token_pair(), None, T0 + 80 * 3_600_000);
    assert!(t.is_empty(), "a pair past its window is not tracked");
    assert_eq!(t.skipped_passed, 16);
}

#[test]
fn stored_snapshots_are_not_repeated_after_a_restart() {
    let mut t = tracker();
    t.register(token_pair(), Some(T0 + 5 * MIN), T0 + 5 * MIN + 10_000);
    assert_eq!(t.skipped_passed, 0);
    assert_eq!(t.next_job(T0 + 14 * MIN).unwrap().slot, 2);
}

#[test]
fn backlog_beyond_the_lag_limit_is_dropped_and_counted() {
    let mut t = tracker();
    t.register(token_pair(), None, T0 + 5_000);
    let job = t.next_job(T0 + 10 * MIN);
    assert!(
        job.is_none(),
        "the 1 and 4 minute jobs are stale and the 14 minute one is not due"
    );
    assert_eq!(t.dropped_lag, 2);
    assert_eq!(t.skipped_passed, 0);
    assert_eq!(t.next_job(T0 + 14 * MIN + 60_000).unwrap().slot, 2);
}

#[test]
fn early_offsets_beat_periodic_ones() {
    let mut t = tracker();
    let mut old = token_pair();
    old.pair = "0x5555555555555555555555555555555555555555".into();
    old.event_time_ms = T0 - 360 * MIN + 1000;
    t.register(old.clone(), None, T0 - 360 * MIN + 1000);
    let fresh = token_pair();
    t.register(fresh.clone(), None, T0);
    let now = T0 + MIN + 1000;
    let job = t.next_job(now).unwrap();
    assert_eq!(
        job.pair.pair, fresh.pair,
        "the periodic job is due earlier but the early one goes first"
    );
    assert!(job.early);
    t.complete(&job);
    let job = t.next_job(now).unwrap();
    assert_eq!((job.pair.pair, job.early), (old.pair, false));
}

#[test]
fn snapshot_config_comes_from_the_snapshots_table() {
    let base = "[[endpoints]]\nurl = \"https://a.test\"\n";
    let c = Config::from_toml(base).unwrap().snapshots;
    assert_eq!(
        (
            c.sim_spend_wei,
            c.snapshot_offsets_min.clone(),
            c.snapshot_every_min,
            c.snapshot_max_lag_s,
            c.delayed_sell_delay_s
        ),
        (10_000_000_000_000_000, vec![1, 4, 14, 59], 360, 120, 300)
    );
    let text = format!(
        "[snapshots]\nsim_spend_wei = 5\nsnapshot_offsets_min = [2]\nsnapshot_every_min = 30\nsnapshot_max_lag_s = 9\ndelayed_sell_delay_s = 7\n{base}"
    );
    let c = Config::from_toml(&text).unwrap().snapshots;
    assert_eq!(
        (
            c.sim_spend_wei,
            c.snapshot_offsets_min,
            c.snapshot_every_min,
            c.snapshot_max_lag_s,
            c.delayed_sell_delay_s
        ),
        (5, vec![2], 30, 9, 7)
    );
    assert!(Config::from_toml(&format!("[snapshots]\nsim_spend_wei = 0\n{base}")).is_err());
    assert!(Config::from_toml(&format!("[snapshots]\ndelayed_sell_delay_s = 0\n{base}")).is_err());
    assert!(Config::from_toml(&format!("[snapshots]\nspend = 1\n{base}")).is_err());
}

#[tokio::test]
async fn run_loop_snapshots_stored_pairs_and_new_ones() {
    let net = Net::new(World::standard());
    let (_dir, store) = open();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    store
        .append(&[pair(TOKEN, WBNB, now - MIN - 1000)])
        .unwrap();
    let mut cfg =
        Config::from_toml("[[endpoints]]\nurl = \"https://s1.test\"\nrole = \"state\"\n").unwrap();
    cfg.endpoints[0].min_interval_ms = 0;
    let pool = pool(&net, &[S1]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut late = pair(TOKEN_HIGH, WBNB, now - MIN - 1000);
    late.pair = PAIR2.into();
    tx.send(late).unwrap();
    let stop = AtomicBool::new(false);
    let (summary, ()) = tokio::join!(
        async {
            ts::run_snapshots(&store, &pool, &cfg, &mut rx, &stop)
                .await
                .unwrap()
        },
        async {
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            stop.store(true, Ordering::Relaxed);
        }
    );
    assert_eq!(
        (
            summary.taken,
            summary.failed,
            summary.skipped_passed,
            summary.dropped_lag
        ),
        (2, 0, 0, 0)
    );
    assert_eq!((summary.yes, summary.requests), (2, 8));
    assert_eq!(store.scan::<TokenSnapshot>(Cursor::MAX).unwrap().len(), 2);
}

#[tokio::test]
async fn startup_ignores_snapshot_partitions_older_than_the_lag_window() {
    let net = Net::new(World::standard());
    let (dir, store) = open();
    // Reading every snapshot partition (the old startup scan) would try to parse this
    // corrupt old part and fail; only recent partitions may be touched.
    let old = dir
        .path()
        .join("tables")
        .join(Table::TokenSnapshots.as_str())
        .join("2000-01-01");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("part-0.parquet"), b"not parquet").unwrap();
    let old_pairs = dir
        .path()
        .join("tables")
        .join(Table::Pairs.as_str())
        .join("2000-01-01");
    std::fs::create_dir_all(&old_pairs).unwrap();
    std::fs::write(old_pairs.join("part-0.parquet"), b"not parquet").unwrap();
    let mut cfg =
        Config::from_toml("[[endpoints]]\nurl = \"https://s1.test\"\nrole = \"state\"\n").unwrap();
    cfg.endpoints[0].min_interval_ms = 0;
    let pool = pool(&net, &[S1]);
    let (_tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let summary = ts::run_snapshots(&store, &pool, &cfg, &mut rx, &AtomicBool::new(true))
        .await
        .unwrap();
    assert_eq!((summary.taken, summary.failed), (0, 0));
}
