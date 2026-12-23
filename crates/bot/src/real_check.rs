//! `cryptobot real-check`: what each approved order of a paper run would have delivered on
//! the real network, without sending anything. It follows the run's `audit.jsonl` and
//! appends one line per order to `real.jsonl` beside it. It holds no key and its only
//! requests are `eth_call`, `eth_blockNumber` and `eth_simulateV1`.
//!
//! **Rule.** When the order is seen, the router is asked for a quote; after the answer the
//! node is asked for its head, and the order is simulated on the state of the second block
//! after that head.
//!
//! **Measured:** the delay from the decision (the paper run's lag and poll wait included),
//! the node's response times, the pool's reserves and the token's tax on that state, and
//! whether a sell of the token goes through. `quote_ms` and `simulate_ms` are the time of
//! the HTTP requests alone; the wait for an endpoint's minimum interval and the wait for
//! the blocks are only in `delay_ms`.
//!
//! **Assumed:** the order is included two blocks after the quote's answer, on the state
//! those blocks end with; nobody reacts to it and nobody runs ahead of it; gas is what the
//! simulation used (the approval: `sim.toml`) at `sim.toml`'s price. An order past its
//! expiry before the quote is never sent (no gas); one whose block comes after it reverts.
//! A sell asks for the paper order's `min_receive` scaled to the tokens the checked buy
//! delivered, and costs a filled buy and nothing else.
//!
//! **What a sell misses:** the fake account does not hold the bought tokens, so the sell is
//! not run with them. Tax and success come from a round trip of the buy's size (buy, then
//! sell one block later with the clock moved by the time the tokens were held), and the
//! output is the constant product of the real reserves, which do not include our own buy. A
//! rule tied to the buying address, to a block count since the buy or to the exact amount
//! held is not seen.
//!
//! shortcut: a sell takes everything the checked buys of the pair delivered; every exit of
//! the current strategies sells the whole position.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bot_core::{Amount, after_tax, amount_out};
use collect::bsc_pairs::{self, WBNB};
use collect::http::{HttpPost, HttpResponse, ReqwestHttp};
use collect::rpc_pool::{RpcPool, parse_quantity, redact_url};
use collect::token_snapshot::{self as chain, DelayedSell, Round1};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim::{GasOp, SimConfig};
use tokio::sync::OwnedMutexGuard;
use tokio::task::JoinSet;

const NODE_TIMEOUT: Duration = Duration::from_secs(10);
/// Blocks after the quote's answer at which the order is taken as included.
const INCLUSION_BLOCKS: u64 = 2;
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the audit log is read; it adds up to this to `delay_ms`.
const POLL: Duration = Duration::from_millis(100);
/// An idle connection is closed by the other side after a while; a new one costs hundreds
/// of milliseconds, which a bot that trades would not pay.
const WARM_EVERY: Duration = Duration::from_secs(15);
/// Audit log read per poll; a longer line is not an order and is skipped.
const READ_CAP: u64 = 4 << 20;
/// A simulated gas figure above this is not believed.
const MAX_GAS: u64 = 30_000_000;
const DETAIL_CAP: usize = 200;

#[derive(clap::Args)]
pub struct RealCheckArgs {
    /// A paper run folder: its audit.jsonl is followed and real.jsonl is written beside it
    #[arg(long)]
    run_dir: PathBuf,
    /// The collector's endpoints; only those with `role = "state"` are asked
    #[arg(long, default_value = "config/rpc.toml")]
    rpc_config: PathBuf,
    /// Folder with sim.toml (gas price and units, block time, liquidity floor)
    #[arg(long, default_value = "config")]
    config_dir: PathBuf,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Decision {
    available_at_ms: i64,
    seq: u64,
}

/// One approved intent of the audit log.
struct Order {
    buy: bool,
    pair: String,
    token: String,
    decision: Decision,
    max_spend: u128,
    min_receive: u128,
    expiry_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Filled,
    FailedSlippage,
    Expired,
    Unsellable,
    Rugged,
    Unavailable,
}

/// One line of `real.jsonl`. Amounts are decimal strings of wei or token units; `null` is
/// something that was not measured.
#[derive(Debug, Serialize, Deserialize)]
struct RealOrder {
    kind: String,
    side: String,
    pair: String,
    token: String,
    decision: Decision,
    seen_ms: i64,
    done_ms: i64,
    delay_ms: i64,
    quote_ms: Option<u64>,
    simulate_ms: Option<u64>,
    block: Option<u64>,
    outcome: Outcome,
    amount_in: String,
    amount_out: String,
    gas_wei: String,
    tax_bps: Option<u32>,
    detail: Option<String>,
}

/// What the checked buys of a pair delivered and no checked sell has taken yet.
#[derive(Debug, Default)]
struct Holding {
    amount: u128,
    spend: u128,
    since_ms: i64,
}

impl Holding {
    fn apply(&mut self, r: &RealOrder) {
        match (r.side.as_str(), r.outcome) {
            ("buy", Outcome::Filled) => {
                if self.amount == 0 {
                    self.since_ms = r.done_ms;
                }
                let n = |s: &str| s.parse::<u128>().unwrap_or_default();
                self.amount = self.amount.saturating_add(n(&r.amount_out));
                self.spend = self.spend.saturating_add(n(&r.amount_in));
            }
            ("sell", Outcome::Filled | Outcome::Rugged | Outcome::Unsellable) => {
                *self = Holding::default();
            }
            _ => {}
        }
    }
}

type Holdings = HashMap<String, Arc<tokio::sync::Mutex<Holding>>>;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

tokio::task_local! {
    static NODE_TIME: Cell<Duration>;
}

/// Adds the time of each request to the caller's [`NODE_TIME`]: the node's answer time,
/// without the pool's wait for the endpoint's minimum interval.
struct Timed<H>(H);

impl<H: HttpPost + Sync> HttpPost for Timed<H> {
    async fn post_json(&self, url: &str, body: &[u8]) -> collect::Result<HttpResponse> {
        let sent = Instant::now();
        let answer = self.0.post_json(url, body).await;
        let _ = NODE_TIME.try_with(|t| t.set(t.get() + sent.elapsed()));
        answer
    }
}

struct Checker {
    pool: RpcPool<Timed<ReqwestHttp>>,
    endpoints: Vec<String>,
    sim: SimConfig,
    /// The endpoint that answered the last quote.
    preferred: AtomicUsize,
    /// Tokens whose approval a filled buy has already paid.
    approved: Mutex<HashSet<String>>,
}

/// Where the order is checked: the endpoint that quoted it and the block of its inclusion.
struct Included<'a> {
    url: &'a str,
    tag: String,
}

impl Checker {
    /// One request and the milliseconds the node took.
    async fn call(&self, url: &str, method: &str, params: Value) -> (Result<Value, String>, u64) {
        NODE_TIME
            .scope(Cell::new(Duration::ZERO), async {
                let answer =
                    tokio::time::timeout(NODE_TIMEOUT, self.pool.call_on(url, method, params))
                        .await
                        .unwrap_or_else(|_| Err("no answer in time".into()));
                let took = NODE_TIME.with(Cell::get).as_millis();
                (answer, u64::try_from(took).unwrap_or(u64::MAX))
            })
            .await
    }

    fn gas(&self, units: Option<u64>, op: GasOp) -> u128 {
        units
            .filter(|u| *u <= MAX_GAS)
            .map_or(self.sim.gas_wei(op).0, |u| {
                u128::from(u) * u128::from(self.sim.gas_price_wei)
            })
    }

    /// Quotes the order and waits for the second block. `None` when the order expired.
    async fn include(
        &self,
        order: &Order,
        amount: u128,
        rec: &mut RealOrder,
    ) -> Result<Option<Included<'_>>, String> {
        if now_ms() > order.expiry_ms {
            rec.detail = Some("expired before it could be sent".into());
            return Ok(None);
        }
        let quote = if order.buy {
            chain::quote_buy(&order.token, amount)
        } else {
            chain::quote_sell(&order.token, Amount(amount).to_be_bytes32())
        };
        let first = self.preferred.load(Ordering::Relaxed);
        let mut notes = Vec::new();
        let mut quoted = None;
        for i in (first..first + self.endpoints.len()).map(|i| i % self.endpoints.len()) {
            let url = &self.endpoints[i];
            let (answer, ms) = self.call(url, "eth_call", json!([quote, "latest"])).await;
            match answer {
                // A revert is the router's answer too: the simulation shows what it means.
                Err(e) if !chain::is_revert(&e) => {
                    notes.push(format!("{}: {e}", redact_url(url)));
                }
                _ => {
                    self.preferred.store(i, Ordering::Relaxed);
                    rec.quote_ms = Some(ms);
                    quoted = Some(url.as_str());
                    break;
                }
            }
        }
        let Some(url) = quoted else {
            return Err(format!("no quote: {}", notes.join("; ")));
        };
        let block = self.wait_blocks(url).await?;
        rec.block = Some(block);
        if now_ms() > order.expiry_ms {
            let op = if order.buy { GasOp::Buy } else { GasOp::Sell };
            rec.gas_wei = self.sim.gas_wei(op).0.to_string();
            rec.detail = Some("expired before its block".into());
            return Ok(None);
        }
        Ok(Some(Included {
            url,
            tag: format!("{block:#x}"),
        }))
    }

    async fn head(&self, url: &str) -> Result<u64, String> {
        let (answer, _) = self.call(url, "eth_blockNumber", json!([])).await;
        parse_quantity(&answer.map_err(|e| format!("head: {e}"))?)
            .ok_or_else(|| "head: not a number".into())
    }

    async fn wait_blocks(&self, url: &str) -> Result<u64, String> {
        let target = self.head(url).await?.saturating_add(INCLUSION_BLOCKS);
        let pause = Duration::from_millis(u64::try_from(self.sim.block_ms / 2).unwrap_or(1));
        let since = Instant::now();
        while since.elapsed() < HEAD_TIMEOUT {
            tokio::time::sleep(pause).await;
            let head = self.head(url).await?;
            if head >= target {
                return Ok(head);
            }
        }
        Err("the head did not advance".into())
    }

    /// One `eth_simulateV1`, adding the node's time to `simulate_ms`.
    async fn simulate(
        &self,
        at: &Included<'_>,
        params: Value,
        rec: &mut RealOrder,
    ) -> Result<Value, String> {
        let (answer, ms) = self.call(at.url, "eth_simulateV1", params).await;
        rec.simulate_ms = Some(rec.simulate_ms.unwrap_or(0).saturating_add(ms));
        answer.map_err(|e| format!("simulation: {e}"))
    }

    async fn buy(&self, order: &Order, rec: &mut RealOrder) -> Result<Outcome, String> {
        let spend = order.max_spend;
        let Some(at) = self.include(order, spend, rec).await? else {
            return Ok(Outcome::Expired);
        };
        let params = chain::sim_buy_params(&order.token, spend, &at.tag);
        let result = self.simulate(&at, params, rec).await?;
        let swap_gas = self.gas(chain::sim_gas(&result, 0, 1), GasOp::Buy);
        match chain::round1(&result) {
            Round1::Malformed => Err("simulation: unreadable answer".into()),
            Round1::Reverted(why) => {
                rec.gas_wei = swap_gas.to_string();
                rec.detail = Some(why.into());
                Ok(Outcome::FailedSlippage)
            }
            Round1::Bought {
                expected, received, ..
            } => {
                rec.tax_bps = chain::loss_bps(&expected, &received);
                rec.gas_wei = swap_gas.to_string();
                let got = Amount::from_be_bytes32(&received)
                    .map_err(|e| format!("simulation: {e}"))?
                    .0;
                if got == 0 || got < order.min_receive {
                    rec.detail = Some(format!("the buy would deliver {got}"));
                    return Ok(Outcome::FailedSlippage);
                }
                let mut approved = self.approved.lock().unwrap_or_else(PoisonError::into_inner);
                if approved.insert(order.token.clone()) {
                    let approval = self.sim.gas_wei(GasOp::Approve).0;
                    rec.gas_wei = swap_gas.saturating_add(approval).to_string();
                }
                rec.amount_out = got.to_string();
                Ok(Outcome::Filled)
            }
        }
    }

    async fn sell(
        &self,
        order: &Order,
        holding: &Holding,
        rec: &mut RealOrder,
    ) -> Result<Outcome, String> {
        let held = holding.amount;
        if held == 0 {
            return Err("no checked buy holds tokens of this pair".into());
        }
        let Some(at) = self.include(order, held, rec).await? else {
            return Ok(Outcome::Expired);
        };
        let call = json!({"to": order.pair, "data": format!("0x{}", chain::SEL_GET_RESERVES)});
        let (answer, _) = self.call(at.url, "eth_call", json!([call, at.tag])).await;
        let answer = answer.map_err(|e| format!("reserves: {e}"))?;
        let (r0, r1) = chain::read_reserves(&answer).ok_or("reserves: unreadable answer")?;
        // PancakeSwap V2 keeps the lower address as token0.
        let (token_side, quote_side) = if order.token.as_str() < WBNB {
            (r0, r1)
        } else {
            (r1, r0)
        };
        let amount = |w| Amount::from_be_bytes32(&w).map_err(|e| format!("reserves: {e}"));
        let (token_side, quote_side) = (amount(token_side)?, amount(quote_side)?);
        rec.gas_wei = self.sim.gas_wei(GasOp::Sell).0.to_string();
        if quote_side.0 < u128::from(self.sim.liquidity_floor_quote) {
            rec.detail = Some(format!("{quote_side} wei of quote left in the pool"));
            return Ok(Outcome::Rugged);
        }

        let params = chain::sim_buy_params(&order.token, holding.spend, &at.tag);
        let result = self.simulate(&at, params, rec).await?;
        let received = match chain::round1(&result) {
            Round1::Bought { received, .. } if received != [0; 32] => received,
            _ => return Err("the round-trip buy failed, so the sell could not be tried".into()),
        };
        let time = chain::sim_timestamp(&result).ok_or("simulation: no block time")?;
        let held_secs = u64::try_from((now_ms() - holding.since_ms) / 1000).unwrap_or(0);
        let params = chain::sim_delayed_sell_params(
            &order.token,
            received,
            holding.spend,
            &at.tag,
            time.saturating_add(held_secs.max(1)),
        );
        let result = self.simulate(&at, params, rec).await?;
        rec.gas_wei = self
            .gas(chain::sim_gas(&result, 1, 1), GasOp::Sell)
            .to_string();
        let tax = match chain::read_delayed_sell(&result) {
            DelayedSell::Unsupported => return Err("the node did not run the round trip".into()),
            DelayedSell::Reverted => {
                rec.detail = Some("the sell reverts".into());
                return Ok(Outcome::Unsellable);
            }
            DelayedSell::NoProceeds => {
                rec.tax_bps = Some(10_000);
                rec.detail = Some("the sell returns no BNB".into());
                return Ok(Outcome::Unsellable);
            }
            DelayedSell::Sold { tax_bps } => tax_bps.ok_or("the sell tax was not measured")?,
        };
        rec.tax_bps = Some(tax);
        let out = after_tax(Amount(held), tax)
            .and_then(|net| amount_out(net, token_side, quote_side))
            .map_err(|e| format!("price: {e}"))?;
        // The same slippage tolerance, on what is really held.
        let floor = Amount(order.min_receive)
            .mul_div(held, order.max_spend.max(1))
            .map_err(|e| format!("price: {e}"))?;
        if out < floor {
            rec.detail = Some(format!("the sell would deliver {out}, under {floor}"));
            return Ok(Outcome::FailedSlippage);
        }
        rec.amount_out = out.to_string();
        Ok(Outcome::Filled)
    }

    async fn check(
        self: Arc<Self>,
        order: Order,
        holding: impl Future<Output = OwnedMutexGuard<Holding>>,
        seen_ms: i64,
    ) -> RealOrder {
        let mut holding = holding.await;
        let amount_in = if order.buy {
            order.max_spend
        } else {
            holding.amount
        };
        let mut rec = RealOrder {
            kind: "real_order".into(),
            side: if order.buy { "buy" } else { "sell" }.into(),
            pair: order.pair.clone(),
            token: order.token.clone(),
            decision: order.decision,
            seen_ms,
            done_ms: 0,
            delay_ms: 0,
            quote_ms: None,
            simulate_ms: None,
            block: None,
            outcome: Outcome::Unavailable,
            amount_in: amount_in.to_string(),
            amount_out: "0".into(),
            gas_wei: "0".into(),
            tax_bps: None,
            detail: None,
        };
        let outcome = if order.buy {
            self.buy(&order, &mut rec).await
        } else {
            self.sell(&order, &holding, &mut rec).await
        };
        match outcome {
            Ok(o) => rec.outcome = o,
            Err(why) => {
                rec.gas_wei = "0".into();
                rec.detail = Some(why);
            }
        }
        // Node messages are untrusted text.
        rec.detail = rec.detail.map(|d| d.chars().take(DETAIL_CAP).collect());
        rec.done_ms = now_ms();
        rec.delay_ms = rec.done_ms - order.decision.available_at_ms;
        holding.apply(&rec);
        rec
    }
}

fn is_address(s: &str) -> bool {
    s.strip_prefix("0x")
        .is_some_and(|h| h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The order of an approved `decision` line; `None` for any other line.
fn order_of(line: &str) -> Option<Order> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v["kind"] != "decision" || v["risk"]["approved"] != true {
        return None;
    }
    let intent = &v["intent"];
    let address = |key: &str| {
        let a = intent[key].as_str()?.to_ascii_lowercase();
        is_address(&a).then_some(a)
    };
    let amount = |key: &str| intent[key].as_str()?.parse::<u128>().ok();
    Some(Order {
        buy: match intent["side"].as_str()? {
            "buy" => true,
            "sell" => false,
            _ => return None,
        },
        pair: address("pair")?,
        token: address("token")?,
        decision: serde_json::from_value(v["cursor"].clone()).ok()?,
        max_spend: amount("max_spend")?,
        min_receive: amount("min_receive")?,
        expiry_ms: intent["expiry_ms"].as_i64()?,
    })
}

/// The complete lines appended to `path` since `offset`, which moves past them.
fn new_lines(path: &Path, offset: &mut u64) -> std::io::Result<String> {
    let mut file = match exec::open_regular(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    if len < *offset {
        // Replaced or truncated: what is in it now is not new.
        *offset = len;
    }
    file.seek(SeekFrom::Start(*offset))?;
    let mut bytes = Vec::new();
    file.take(READ_CAP).read_to_end(&mut bytes)?;
    let end = match bytes.iter().rposition(|&b| b == b'\n') {
        Some(i) => i + 1,
        None if bytes.len() as u64 == READ_CAP => bytes.len(),
        None => 0,
    };
    *offset += end as u64;
    Ok(String::from_utf8_lossy(&bytes[..end]).into_owned())
}

fn holding(holdings: &mut Holdings, pair: &str) -> Arc<tokio::sync::Mutex<Holding>> {
    Arc::clone(holdings.entry(pair.to_owned()).or_default())
}

/// What earlier sessions left in `real.jsonl`: holdings and paid approvals. A line cut
/// short by a crash is ignored, and ended so that the next one starts clean.
fn resume(path: &Path) -> std::io::Result<(Holdings, HashSet<String>)> {
    let (mut held, mut approved) = (HashMap::<String, Holding>::new(), HashSet::new());
    match exec::open_regular(path) {
        Ok(file) => {
            for line in BufReader::new(file).split(b'\n') {
                let Ok(r) = serde_json::from_slice::<RealOrder>(&line?) else {
                    continue;
                };
                if r.side == "buy" && r.outcome == Outcome::Filled {
                    approved.insert(r.token.clone());
                }
                held.entry(r.pair.clone()).or_default().apply(&r);
            }
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .append(true)
                .open(path)?;
            if file.seek(SeekFrom::End(0))? > 0 {
                file.seek(SeekFrom::End(-1))?;
                let mut last = [0];
                file.read_exact(&mut last)?;
                if last != *b"\n" {
                    file.write_all(b"\n")?;
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let held = held
        .into_iter()
        .map(|(pair, h)| (pair, Arc::new(tokio::sync::Mutex::new(h))))
        .collect();
    Ok((held, approved))
}

fn append(path: &Path, rec: &RealOrder) -> Result<(), String> {
    let line = serde_json::to_string(rec).map_err(|e| e.to_string())?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    println!(
        "{} {} {:?} after {} ms{}",
        rec.side,
        rec.pair,
        rec.outcome,
        rec.delay_ms,
        rec.detail
            .as_deref()
            .map_or_else(String::new, |d| format!(": {}", d.escape_debug()))
    );
    Ok(())
}

pub async fn run(args: RealCheckArgs, stop: Arc<AtomicBool>) -> Result<(), String> {
    let read = |path: PathBuf| {
        std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
    };
    let rpc =
        bsc_pairs::Config::from_toml(&read(args.rpc_config.clone())?).map_err(|e| e.to_string())?;
    let sim = SimConfig::from_toml(&read(args.config_dir.join("sim.toml"))?)?;
    // No retry: a repeated request would hide in the response time.
    let http = ReqwestHttp::new()
        .map_err(|e| e.to_string())?
        .with_min_interval(Duration::ZERO)
        .with_retries(0);
    let pool = RpcPool::new(
        Timed(http),
        &rpc.endpoints,
        &rpc.canary_pairs,
        rpc.canary_min_blocks,
    );
    let endpoints = pool.state_endpoints();
    if endpoints.is_empty() {
        return Err("no endpoint with role = \"state\"".into());
    }

    let audit = args.run_dir.join("audit.jsonl");
    let results = args.run_dir.join("real.jsonl");
    let started_ms = now_ms();
    // Only orders written from now on: a restart repeats none.
    let mut offset = std::fs::metadata(&audit).map_or(0, |m| m.len());
    let (mut holdings, approved) =
        resume(&results).map_err(|e| format!("{}: {e}", results.display()))?;
    let checker = Arc::new(Checker {
        pool,
        endpoints,
        sim,
        preferred: AtomicUsize::new(0),
        approved: Mutex::new(approved),
    });
    println!(
        "real check of {} (nothing is sent), results in {}",
        audit.display(),
        results.display()
    );

    let mut tasks = JoinSet::new();
    let mut contact: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        let lines =
            new_lines(&audit, &mut offset).map_err(|e| format!("{}: {e}", audit.display()))?;
        for order in lines.lines().filter_map(order_of) {
            // Already dead when this check started: the run is catching up on old data.
            if order.expiry_ms < started_ms {
                continue;
            }
            let lock = holding(&mut holdings, &order.pair).lock_owned();
            tasks.spawn(Arc::clone(&checker).check(order, lock, now_ms()));
            contact = Some(Instant::now());
        }
        if contact.is_none_or(|at| at.elapsed() >= WARM_EVERY) {
            contact = Some(Instant::now());
            let checker = Arc::clone(&checker);
            tokio::spawn(async move {
                let i = checker.preferred.load(Ordering::Relaxed);
                let _ = checker.head(&checker.endpoints[i]).await;
            });
        }
        while let Some(done) = tasks.try_join_next() {
            append(&results, &done.map_err(|e| e.to_string())?)?;
        }
        tokio::time::sleep(POLL).await;
    }
    while let Some(done) = tasks.join_next().await {
        append(&results, &done.map_err(|e| e.to_string())?)?;
    }
    Ok(())
}
