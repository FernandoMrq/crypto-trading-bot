#![allow(clippy::unwrap_used)]
//! `cryptobot real-check` against a node that answers on this machine: what it writes for
//! each approved order, and that it only ever reads.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bot_core::{Amount, after_tax, amount_out};
use serde_json::{Value, json};

const GOOD: &str = "0x1111111111111111111111111111111111111111";
/// Sorts after WBNB, so its reserves come the other way round.
const HIGH: &str = "0xdddddddddddddddddddddddddddddddddddddddd";
/// Its sell reverts.
const TRAP: &str = "0x3333333333333333333333333333333333333333";
/// The node fails to simulate it.
const DOWN: &str = "0x4444444444444444444444444444444444444444";
/// Its pool has lost the liquidity.
const RUG: &str = "0x5555555555555555555555555555555555555555";
const WBNB: &str = "0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c";

const SPEND: u128 = 10_000_000_000_000_000;
const EXPECTED: u128 = 1_000_000_000_000;
/// 5% buy tax.
const RECEIVED: u128 = 950_000_000_000;
const QUOTE: u128 = 9_000_000_000_000_000;
/// 10% sell tax.
const SELL_TAX_BPS: u32 = 1_000;
const TOKEN_RESERVE: u128 = 1_000_000_000_000_000;
const QUOTE_RESERVE: u128 = 10_000_000_000_000_000_000;
const FIRST_BLOCK: u64 = 100;

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn word(n: u128) -> String {
    format!("{n:064x}")
}

fn ret(n: u128) -> String {
    format!("0x{}", word(n))
}

fn amounts(a: u128, b: u128) -> String {
    format!("0x{}{}{}{}", word(32), word(2), word(a), word(b))
}

fn call(ok: bool, ret: &str) -> Value {
    json!({"status": if ok {"0x1"} else {"0x0"}, "returnData": ret, "gasUsed": "0x249f0"})
}

/// What the node was asked, and the head it reports (one block further at each request).
#[derive(Default)]
struct Node {
    methods: Vec<String>,
    head: u64,
    /// Block tags the simulations ran on.
    tags: Vec<String>,
    quoted: bool,
    /// The first head reported after a router quote.
    head_after_quote: Option<u64>,
}

fn answer(node: &Mutex<Node>, request: &Value) -> Value {
    let method = request["method"].as_str().unwrap().to_owned();
    let params = &request["params"];
    let text = params.to_string();
    let has = |token: &str| text.contains(&token[2..]);
    let mut node = node.lock().unwrap();
    node.methods.push(method.clone());
    let result = match method.as_str() {
        "eth_blockNumber" => {
            node.head += 1;
            let head = FIRST_BLOCK + node.head;
            if node.quoted {
                node.head_after_quote.get_or_insert(head);
            }
            json!(format!("{head:#x}"))
        }
        "eth_call" => {
            let data = params[0]["data"].as_str().unwrap();
            if data.starts_with("0x0902f1ac") {
                let pair = params[0]["to"].as_str().unwrap();
                // Each test pair is its token's address with the last digit changed to `a`.
                let token_first = pair[..41] < WBNB[..41];
                let quote = if pair.starts_with(&RUG[..41]) {
                    10_000_000_000_000_000
                } else {
                    QUOTE_RESERVE
                };
                let (r0, r1) = if token_first {
                    (TOKEN_RESERVE, quote)
                } else {
                    (quote, TOKEN_RESERVE)
                };
                json!(format!("0x{}{}{}", word(r0), word(r1), word(0)))
            } else {
                node.quoted = true;
                json!(amounts(SPEND, EXPECTED))
            }
        }
        "eth_simulateV1" => {
            if has(DOWN) {
                return json!({"jsonrpc": "2.0", "id": 1, "error": {"message": "internal error"}});
            }
            node.tags.push(params[1].as_str().unwrap().to_owned());
            let blocks = params[0]["blockStateCalls"].as_array().unwrap();
            if blocks.len() == 1 {
                json!([{"number": "0x65", "timestamp": "0x6b29723b", "calls": [
                    call(true, &amounts(SPEND, EXPECTED)),
                    call(true, "0x"),
                    call(true, &ret(RECEIVED)),
                ]}])
            } else {
                json!([
                    {"calls": [call(true, "0x"), call(true, "0x")]},
                    {"calls": [
                        call(true, &amounts(RECEIVED, QUOTE)),
                        call(!has(TRAP), "0x"),
                        call(true, &ret(QUOTE - QUOTE * u128::from(SELL_TAX_BPS) / 10_000)),
                    ]},
                ])
            }
        }
        other => panic!("unexpected method {other}"),
    };
    json!({"jsonrpc": "2.0", "id": 1, "result": result})
}

fn serve(mut stream: TcpStream, node: &Mutex<Node>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    loop {
        let mut length = 0;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            if line == "\r\n" {
                break;
            }
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = n.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let reply = answer(node, &serde_json::from_slice(&body).unwrap()).to_string();
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
            reply.len()
        );
        if stream.write_all((head + &reply).as_bytes()).is_err() {
            return;
        }
    }
}

fn start_node() -> (String, Arc<Mutex<Node>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let node = Arc::new(Mutex::new(Node::default()));
    let shared = Arc::clone(&node);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let node = Arc::clone(&shared);
            std::thread::spawn(move || serve(stream.unwrap(), &node));
        }
    });
    (url, node)
}

fn pair_of(token: &str) -> String {
    format!("{}a", &token[..41])
}

/// An audit `decision` line made now.
fn decision(
    side: &str,
    token: &str,
    seq: u64,
    min_receive: u128,
    expires_in_ms: i64,
    ok: bool,
) -> String {
    let at = now_ms();
    let max_spend = if side == "buy" { SPEND } else { RECEIVED };
    json!({
        "mode": "paper", "kind": "decision",
        "cursor": {"available_at_ms": at, "seq": seq},
        "intent": {"side": side, "pair": pair_of(token), "token": token,
            "max_spend": max_spend.to_string(), "min_receive": min_receive.to_string(),
            "expiry_ms": at + expires_in_ms},
        "risk": {"approved": ok},
    })
    .to_string()
}

struct Run {
    dir: tempfile::TempDir,
    node: Arc<Mutex<Node>>,
}

struct Checker(Child);

impl Drop for Checker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Run {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (url, node) = start_node();
        std::fs::write(
            dir.path().join("rpc.toml"),
            format!("[[endpoints]]\nurl = \"{url}\"\nrole = \"state\"\nmin_interval_ms = 1\n"),
        )
        .unwrap();
        Self { dir, node }
    }

    fn append(&self, line: &str) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.path().join("audit.jsonl"))
            .unwrap();
        writeln!(f, "{line}").unwrap();
    }

    /// Returns once the command is following the audit log.
    fn start(&self) -> Checker {
        let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config");
        let mut child = Command::new(env!("CARGO_BIN_EXE_cryptobot"))
            .arg("real-check")
            .arg("--run-dir")
            .arg(self.dir.path())
            .arg("--rpc-config")
            .arg(self.dir.path().join("rpc.toml"))
            .arg("--config-dir")
            .arg(config)
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut first = String::new();
        out.read_line(&mut first).unwrap();
        assert!(first.starts_with("real check of "), "{first:?}");
        // Keeps the pipe drained, so a later line never blocks the command.
        std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
        Checker(child)
    }

    fn results_path(&self) -> PathBuf {
        self.dir.path().join("real.jsonl")
    }

    /// The first `n` results, waiting for them.
    fn results(&self, n: usize) -> Vec<Value> {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let text = std::fs::read_to_string(self.results_path()).unwrap_or_default();
            if text.lines().count() >= n && text.ends_with('\n') {
                return text
                    .lines()
                    .map(|l| serde_json::from_str(l).unwrap())
                    .collect();
            }
            assert!(Instant::now() < until, "waiting for {n} results: {text:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn of<'a>(results: &'a [Value], side: &str, token: &str) -> &'a Value {
        results
            .iter()
            .find(|r| r["side"] == side && r["token"] == token)
            .unwrap_or_else(|| panic!("no {side} of {token} in {results:?}"))
    }
}

fn sell_output(amount: u128, tax_bps: u32) -> u128 {
    let net = after_tax(Amount(amount), tax_bps).unwrap();
    amount_out(net, Amount(TOKEN_RESERVE), Amount(QUOTE_RESERVE))
        .unwrap()
        .0
}

#[test]
fn each_approved_order_gets_what_the_chain_would_have_given() {
    let run = Run::new();
    // Made before the check started: never checked.
    run.append(&decision("buy", GOOD, 1, 1, -1, true));
    run.append(&decision("buy", GOOD, 2, 1, 30_000, true));
    let _checker = run.start();

    run.append(r#"{"mode":"paper","kind":"timing","think_us":5}"#);
    run.append("not json");
    run.append(&decision("buy", HIGH, 3, 1, 30_000, false));
    for (seq, token) in [(10, GOOD), (11, HIGH), (12, TRAP), (13, DOWN), (14, RUG)] {
        run.append(&decision("buy", token, seq, 1, 30_000, true));
    }
    let buys = run.results(5);
    let filled = Run::of(&buys, "buy", GOOD);
    assert_eq!(filled["kind"], "real_order");
    assert_eq!(filled["outcome"], "filled");
    assert_eq!(filled["pair"], pair_of(GOOD).as_str());
    assert_eq!(filled["decision"]["seq"], 10);
    assert_eq!(filled["amount_in"], SPEND.to_string());
    assert_eq!(filled["amount_out"], RECEIVED.to_string());
    assert_eq!(filled["tax_bps"], 500);
    // Swap gas as simulated plus the configured approval, at the configured price.
    assert_eq!(
        filled["gas_wei"],
        ((150_000u128 + 60_000) * 1_000_000_000).to_string()
    );
    assert_eq!(filled["detail"], Value::Null);
    let at = |key: &str| filled[key].as_i64().unwrap();
    assert!(at("done_ms") >= at("seen_ms"));
    assert_eq!(
        at("delay_ms"),
        at("done_ms") - filled["decision"]["available_at_ms"].as_i64().unwrap()
    );
    assert!(filled["quote_ms"].is_u64() && filled["simulate_ms"].is_u64());
    assert!(filled["block"].as_u64().unwrap() >= FIRST_BLOCK + 3);
    assert_eq!(Run::of(&buys, "buy", DOWN)["outcome"], "unavailable");
    assert_eq!(Run::of(&buys, "buy", DOWN)["amount_out"], "0");
    assert!(
        Run::of(&buys, "buy", DOWN)["detail"]
            .as_str()
            .unwrap()
            .contains("internal error")
    );

    for (seq, token) in [(20, GOOD), (21, HIGH), (22, TRAP), (23, DOWN), (24, RUG)] {
        run.append(&decision("sell", token, seq, 1, 30_000, true));
    }
    let all = run.results(10);
    for token in [GOOD, HIGH] {
        let sold = Run::of(&all, "sell", token);
        assert_eq!(sold["outcome"], "filled", "{sold}");
        assert_eq!(sold["amount_in"], RECEIVED.to_string());
        assert_eq!(
            sold["amount_out"],
            sell_output(RECEIVED, SELL_TAX_BPS).to_string()
        );
        assert_eq!(sold["tax_bps"], SELL_TAX_BPS);
        assert_eq!(sold["gas_wei"], (150_000u128 * 1_000_000_000).to_string());
    }
    assert_eq!(Run::of(&all, "sell", TRAP)["outcome"], "unsellable");
    assert_eq!(Run::of(&all, "sell", RUG)["outcome"], "rugged");
    // Its buy was not checked, so nothing is known to be held.
    assert_eq!(Run::of(&all, "sell", DOWN)["outcome"], "unavailable");
    assert_eq!(all.len(), 10);

    let node = run.node.lock().unwrap();
    for method in &node.methods {
        assert!(
            ["eth_blockNumber", "eth_call", "eth_simulateV1"].contains(&method.as_str()),
            "{method}"
        );
    }
    assert!(
        node.tags.iter().all(|t| t.starts_with("0x")),
        "{:?}",
        node.tags
    );
}

#[test]
fn a_restart_repeats_nothing_and_still_knows_what_the_checked_buys_hold() {
    let run = Run::new();
    let checker = run.start();
    run.append(&decision("buy", GOOD, 1, 1, 30_000, true));
    let first = run.results(1).remove(0);
    {
        // Two blocks after the head seen once the quote was in.
        let node = run.node.lock().unwrap();
        let seen = node.head_after_quote.unwrap();
        assert!(
            first["block"].as_u64().unwrap() >= seen + 2,
            "{first} {seen}"
        );
        assert_eq!(
            node.tags,
            [format!("{:#x}", first["block"].as_u64().unwrap())]
        );
    }
    drop(checker);
    // A crash in the middle of a line.
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(run.results_path())
        .unwrap();
    f.write_all(b"{\"kind\":\"real_or").unwrap();
    drop(f);

    let _checker = run.start();
    // Scaled from the paper's amount to the held one; one wei above what the pool gives.
    let floor = sell_output(RECEIVED, SELL_TAX_BPS) + 1;
    run.append(&decision("sell", GOOD, 2, floor, 30_000, true));
    run.append(&decision("buy", HIGH, 3, RECEIVED + 1, 30_000, true));
    // Too late for any block: nothing is delivered.
    run.append(&decision("buy", TRAP, 4, 1, 50, true));

    let until = Instant::now() + Duration::from_secs(30);
    let text = loop {
        let text = std::fs::read_to_string(run.results_path()).unwrap();
        if text.matches("\"kind\":\"real_order\"").count() >= 4 && text.ends_with('\n') {
            break text;
        }
        assert!(Instant::now() < until, "{text}");
        std::thread::sleep(Duration::from_millis(20));
    };
    let results: Vec<Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert_eq!(results.len(), 4, "{text}");
    assert_eq!(
        Run::of(&results, "sell", GOOD)["outcome"],
        "failed_slippage"
    );
    assert_eq!(
        Run::of(&results, "sell", GOOD)["amount_in"],
        RECEIVED.to_string()
    );
    assert_eq!(Run::of(&results, "buy", HIGH)["outcome"], "failed_slippage");
    assert_eq!(Run::of(&results, "buy", HIGH)["amount_out"], "0");
    assert_eq!(Run::of(&results, "buy", TRAP)["outcome"], "expired");
    assert_eq!(Run::of(&results, "buy", TRAP)["amount_out"], "0");
}
