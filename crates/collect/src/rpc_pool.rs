//! JSON-RPC endpoint pool for free, unreliable BSC nodes.
//!
//! Nothing a node returns is trusted blindly. A range needs two proofs:
//!
//! - the node serves our topics: a log from any of the always-active canary pairs. A
//!   canary-empty range is accepted only when a second endpoint run by a different operator
//!   returns the same log set. Ranges under `canary_min_blocks` are too short to expect a
//!   canary and skip this; the follower never asks for one.
//! - the node has reached the end: a log, of any contract, in the last block asked for. A
//!   canary log alone does not show it, and a node behind the head answers with what it has.
//!
//! Within 20 blocks of the head, a range whose last block has no log is accepted only up to
//! the block of its newest log (`LogsOutcome::trimmed_to`), and the rest is asked for
//! again. An inner piece of a split cannot stop early, and an answer with no log at all is
//! never confirmed there: both fail over. Farther below the head, an empty last block goes
//! to the second endpoint.
//!
//! Range errors split a range longer than `canary_min_blocks`, and the pieces of a checked
//! range are checked too; any other failure fails over to the next endpoint.
//!
//! Log queries carry only a topic filter (free nodes cap address arrays at 10 or refuse
//! them), so the pool returns every matching log and the caller filters locally.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::http::HttpPost;

pub const BSC_CHAIN_ID: &str = "0x38";
const MAX_RANGES: [u64; 6] = [1_000, 500, 100, 50, 25, 10];
const DEPTH_OFFSETS: [u64; 11] = [
    50_000, 200_000, 500_000, 1_000_000, 2_000_000, 3_000_000, 5_000_000, 6_000_000, 8_000_000,
    10_000_000, 15_000_000,
];
const FINALITY_FALLBACK_BLOCKS: u64 = 15;
const PROBE_WINDOW: u64 = 20;
const PROBE_TOP_MARGIN: u64 = 200;
/// A range ending this close to the head may be beyond what a log node has.
const NEAR_HEAD_BLOCKS: u64 = 20;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Topic-only `eth_getLogs` is expected to work; probed at start.
    #[default]
    Logs,
    /// Used for chain id, head and plain calls only.
    State,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EndpointConfig {
    pub url: String,
    #[serde(default)]
    pub role: Role,
    #[serde(default = "default_min_interval_ms")]
    pub min_interval_ms: u64,
}

fn default_min_interval_ms() -> u64 {
    250
}

/// One `eth_getLogs` attempt. `logs` holds the logs the caller chose to keep; the pool
/// fills it with every log of an accepted response and the caller then filters it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub endpoint: String,
    pub params: Value,
    pub from_block: u64,
    pub to_block: u64,
    pub total_logs: Option<usize>,
    pub canary_logs: usize,
    /// Endpoint of another operator that returned the identical logs for a canary-empty range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_by: Option<String>,
    pub error: Option<String>,
    pub accepted: bool,
    pub filter: String,
    pub logs: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeRow {
    pub url: String,
    pub usable: bool,
    pub logs: bool,
    pub note: String,
    pub max_range: u64,
    pub depth_blocks: u64,
}

/// Scheme and host only: a path or query may carry an API token and must not reach logs.
pub fn redact_url(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.rsplit('@').next().unwrap_or_default();
    if scheme.is_empty() {
        host.to_owned()
    } else {
        format!("{scheme}://{host}")
    }
}

pub fn probe_table(rows: &[ProbeRow]) -> String {
    let mut out = String::from("endpoint | usable | logs | max range | depth (blocks) | note");
    for r in rows {
        out.push_str(&format!(
            "\n{} | {} | {} | {} | {} | {}",
            redact_url(&r.url),
            r.usable,
            r.logs,
            r.max_range,
            r.depth_blocks,
            r.note
        ));
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedRange {
    pub from: u64,
    pub to: u64,
    pub reason: String,
}

/// Accepted requests are in ascending block order; failed attempts are interleaved
/// with `accepted == false` as evidence.
#[derive(Debug, Default)]
pub struct LogsOutcome {
    pub requests: Vec<Request>,
    pub failed: Vec<FailedRange>,
    /// Set when only the blocks up to here were proven: the rest must be asked for again.
    pub trimmed_to: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// Highest block safe to ingest.
    pub number: u64,
    /// A block with a known time, to estimate times of nearby blocks.
    pub anchor_block: u64,
    pub anchor_ms: i64,
    pub finalized: bool,
}

#[derive(Debug)]
enum CallError {
    Range(String),
    Other(String),
}

impl CallError {
    fn message(&self) -> &str {
        match self {
            CallError::Range(m) | CallError::Other(m) => m,
        }
    }
}

struct Endpoint {
    url: String,
    role: Role,
    min_interval: Duration,
    last: Mutex<Option<Instant>>,
    /// Whether this endpoint may serve logs (role and probe agree).
    logs: AtomicBool,
    max_range: AtomicU64,
    /// Soft preference only: endpoints whose probed depth covers a block are tried first.
    depth: AtomicU64,
    /// No requests before this instant after a rate-limit answer.
    cooldown_until: std::sync::Mutex<Option<Instant>>,
    rate_hits: AtomicU64,
}

const RATE_COOLDOWN_START_SECS: u64 = 5;
const RATE_COOLDOWN_CAP_SECS: u64 = 300;

impl Endpoint {
    fn logs(&self) -> bool {
        self.logs.load(Ordering::Relaxed)
    }

    fn max_range(&self) -> u64 {
        self.max_range.load(Ordering::Relaxed)
    }

    fn depth(&self) -> u64 {
        self.depth.load(Ordering::Relaxed)
    }

    fn cooling(&self) -> bool {
        let guard = self
            .cooldown_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.is_some_and(|t| Instant::now() < t)
    }

    /// Exponential cooldown (5 s doubling, 5 min cap) after a rate-limit answer.
    fn rate_limited(&self) {
        let hits = self.rate_hits.fetch_add(1, Ordering::Relaxed).min(10);
        let secs = (RATE_COOLDOWN_START_SECS << hits).min(RATE_COOLDOWN_CAP_SECS);
        *self
            .cooldown_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Instant::now() + Duration::from_secs(secs));
        tracing::warn!(endpoint = %redact_url(&self.url), secs, "rate limited, backing off");
    }

    fn served(&self) {
        self.rate_hits.store(0, Ordering::Relaxed);
    }

    async fn pace(&self) {
        let mut last = self.last.lock().await;
        if let Some(at) = *last {
            tokio::time::sleep_until(at + self.min_interval).await;
        }
        *last = Some(Instant::now());
    }
}

pub struct RpcPool<H> {
    http: H,
    eps: Vec<Endpoint>,
    canaries: Vec<String>,
    canary_min_blocks: u64,
    head: AtomicU64,
}

fn hex_quantity(n: u64) -> String {
    format!("{n:#x}")
}

pub fn parse_quantity(v: &Value) -> Option<u64> {
    u64::from_str_radix(v.as_str()?.strip_prefix("0x")?, 16).ok()
}

fn is_rate_limit(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.contains("rate") || m.contains("too many requests") || m.contains("429")
}

fn host_of(url: &str) -> &str {
    let (_, rest) = url.split_once("://").unwrap_or(("", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next().unwrap_or_default()
    } else {
        host_port.split(':').next().unwrap_or_default()
    }
}

/// Operator identity used for quorum: two URLs sharing the last two host labels belong to
/// the same provider (`rpc-bsc.48.club` and `0.48.club`), so they never confirm each other.
fn operator_of(url: &str) -> String {
    let host = host_of(url).to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').filter(|l| !l.is_empty()).collect();
    let ipv4 = !labels.is_empty()
        && labels
            .iter()
            .all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit()));
    if labels.len() <= 2 || ipv4 {
        host
    } else {
        format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1])
    }
}

/// Fields that identify a log, normalized so two providers' responses compare equal
/// regardless of key order, hex case, extra fields or array order.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct LogKey {
    block_number: Option<u64>,
    log_index: Option<u64>,
    block_timestamp: Option<u64>,
    transaction_index: Option<u64>,
    block_hash: String,
    transaction_hash: String,
    address: String,
    topics: Vec<String>,
    data: String,
    removed: bool,
}

fn canonical_logs(logs: &[Value]) -> Vec<LogKey> {
    let lower = |v: &Value| v.as_str().unwrap_or_default().to_ascii_lowercase();
    let mut keys: Vec<LogKey> = logs
        .iter()
        .map(|l| LogKey {
            block_number: parse_quantity(&l["blockNumber"]),
            log_index: parse_quantity(&l["logIndex"]),
            block_timestamp: parse_quantity(&l["blockTimestamp"]),
            transaction_index: parse_quantity(&l["transactionIndex"]),
            block_hash: lower(&l["blockHash"]),
            transaction_hash: lower(&l["transactionHash"]),
            address: lower(&l["address"]),
            topics: l["topics"]
                .as_array()
                .map(|a| a.iter().map(lower).collect())
                .unwrap_or_default(),
            data: lower(&l["data"]),
            removed: l["removed"].as_bool().unwrap_or(false),
        })
        .collect();
    keys.sort();
    keys
}

fn is_range_error(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    !m.contains("rate")
        && [
            "range",
            "limit exceeded",
            "too many",
            "exceed",
            "too large",
            "more than",
        ]
        .iter()
        .any(|k| m.contains(k))
}

impl<H: HttpPost> RpcPool<H> {
    /// Endpoints start unprobed with optimistic limits; call [`RpcPool::probe`] to measure them.
    pub fn new(
        http: H,
        endpoints: &[EndpointConfig],
        canaries: &[String],
        canary_min_blocks: u64,
    ) -> Self {
        let eps = endpoints
            .iter()
            .map(|e| Endpoint {
                url: e.url.clone(),
                role: e.role,
                min_interval: Duration::from_millis(e.min_interval_ms),
                last: Mutex::new(None),
                logs: AtomicBool::new(e.role == Role::Logs),
                max_range: AtomicU64::new(MAX_RANGES[0]),
                depth: AtomicU64::new(u64::MAX),
                cooldown_until: std::sync::Mutex::new(None),
                rate_hits: AtomicU64::new(0),
            })
            .collect();
        Self {
            http,
            eps,
            canaries: canaries.iter().map(|c| c.to_ascii_lowercase()).collect(),
            canary_min_blocks,
            head: AtomicU64::new(0),
        }
    }

    fn is_canary(&self, log: &Value) -> bool {
        log["address"]
            .as_str()
            .is_some_and(|a| self.canaries.iter().any(|c| a.eq_ignore_ascii_case(c)))
    }

    /// `true` when no endpoint can serve logs.
    pub fn has_no_log_endpoint(&self) -> bool {
        !self.eps.iter().any(|e| e.logs())
    }

    /// Lets the pool skip endpoints whose proven depth does not reach a requested block.
    pub fn set_head(&self, head: u64) {
        self.head.store(head, Ordering::Relaxed);
    }

    /// Blocks back from the head that the deepest log endpoint served the canary for.
    pub fn max_depth(&self) -> u64 {
        self.eps
            .iter()
            .filter(|e| e.logs())
            .map(|e| e.depth())
            .max()
            .unwrap_or(0)
    }

    async fn rpc(&self, ep: &Endpoint, method: &str, params: &Value) -> Result<Value, CallError> {
        ep.pace().await;
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let r = self
            .http
            .post_json(&ep.url, body.to_string().as_bytes())
            .await
            .map_err(|e| CallError::Other(format!("transport: {e}")))?;
        let v: Value = match serde_json::from_slice(&r.body) {
            Ok(v) => v,
            Err(_) => {
                if r.status == 429 {
                    ep.rate_limited();
                }
                return Err(CallError::Other(format!("http {} without json", r.status)));
            }
        };
        if let Some(err) = v.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("rpc error")
                .chars()
                .take(300)
                .collect::<String>();
            if is_range_error(&msg) {
                return Err(CallError::Range(msg));
            }
            if is_rate_limit(&msg) {
                ep.rate_limited();
            }
            return Err(CallError::Other(msg));
        }
        if r.status != 200 {
            if r.status == 429 {
                ep.rate_limited();
            }
            return Err(CallError::Other(format!("http {}", r.status)));
        }
        ep.served();
        v.get("result")
            .cloned()
            .ok_or_else(|| CallError::Other("response without result".into()))
    }

    /// Plain call with failover; the first endpoint that answers wins.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut notes = Vec::new();
        for ep in &self.eps {
            match self.rpc(ep, method, &params).await {
                Ok(v) => return Ok(v),
                Err(e) => notes.push(format!("{}: {}", redact_url(&ep.url), e.message())),
            }
        }
        Err(format!("all endpoints failed: {}", notes.join("; ")))
    }

    /// URLs of the endpoints meant for plain state calls (`role = "state"`).
    pub fn state_endpoints(&self) -> Vec<String> {
        self.eps
            .iter()
            .filter(|e| e.role == Role::State)
            .map(|e| e.url.clone())
            .collect()
    }

    /// One call on one named endpoint, without failover.
    pub async fn call_on(&self, url: &str, method: &str, params: Value) -> Result<Value, String> {
        let ep = self.endpoint(url)?;
        self.rpc(ep, method, &params)
            .await
            .map_err(|e| e.message().to_owned())
    }

    /// One JSON-RPC batch request on one named endpoint. The outer `Err` means the endpoint
    /// did not answer as a batch; each item keeps its own result or error message.
    pub async fn batch_on(
        &self,
        url: &str,
        calls: &[(&str, Value)],
    ) -> Result<Vec<Result<Value, String>>, String> {
        let ep = self.endpoint(url)?;
        ep.pace().await;
        let body: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(i, (m, p))| json!({"jsonrpc": "2.0", "id": i, "method": m, "params": p}))
            .collect();
        let r = self
            .http
            .post_json(&ep.url, Value::Array(body).to_string().as_bytes())
            .await
            .map_err(|e| format!("transport: {e}"))?;
        let v: Value = serde_json::from_slice(&r.body)
            .map_err(|_| format!("http {} without json", r.status))?;
        let items = v
            .as_array()
            .filter(|a| r.status == 200 && a.len() == calls.len())
            .ok_or_else(|| format!("http {} is not a batch response", r.status))?;
        let mut out: Vec<Option<Result<Value, String>>> = vec![None; calls.len()];
        for item in items {
            let slot = item["id"]
                .as_u64()
                .and_then(|i| out.get_mut(usize::try_from(i).ok()?))
                .ok_or("batch item with an unknown id")?;
            *slot = Some(match item.get("result") {
                Some(res) if item.get("error").is_none() => Ok(res.clone()),
                _ => Err(item["error"]["message"]
                    .as_str()
                    .unwrap_or("rpc error")
                    .chars()
                    .take(300)
                    .collect()),
            });
        }
        out.into_iter()
            .map(|o| o.ok_or_else(|| "batch response misses an id".to_owned()))
            .collect()
    }

    fn endpoint(&self, url: &str) -> Result<&Endpoint, String> {
        self.eps
            .iter()
            .find(|e| e.url == url)
            .ok_or_else(|| format!("unknown endpoint {url}"))
    }

    async fn block(&self, tag: &str) -> Result<(u64, i64), String> {
        let b = self
            .call("eth_getBlockByNumber", json!([tag, false]))
            .await?;
        let number = parse_quantity(&b["number"]).ok_or("block without number")?;
        let ts = parse_quantity(&b["timestamp"]).ok_or("block without timestamp")?;
        Ok((number, i64::try_from(ts).map_err(|e| e.to_string())? * 1000))
    }

    /// The `finalized` block, or `latest - 15` when no endpoint supports the tag.
    pub async fn head(&self) -> Result<Head, String> {
        match self.block("finalized").await {
            Ok((n, ms)) => {
                tracing::info!(block = n, "head from the finalized tag");
                Ok(Head {
                    number: n,
                    anchor_block: n,
                    anchor_ms: ms,
                    finalized: true,
                })
            }
            Err(why) => {
                let (n, ms) = self.block("latest").await?;
                tracing::warn!(%why, latest = n, "finalized tag unavailable, using latest - 15");
                Ok(Head {
                    number: n.saturating_sub(FINALITY_FALLBACK_BLOCKS),
                    anchor_block: n,
                    anchor_ms: ms,
                    finalized: false,
                })
            }
        }
    }

    /// Every log of `topics[0]` in `[from, to]`, topic filter only, validated per endpoint.
    /// Failed sub-ranges are reported, never turned into empty results.
    pub async fn fetch_logs(
        &self,
        from: u64,
        to: u64,
        topics: &[&str],
        validate: &dyn Fn(&[Value]) -> Result<(), String>,
    ) -> LogsOutcome {
        let mut out = LogsOutcome::default();
        let mut work = vec![(from, to)];
        while let Some((f, t)) = work.pop() {
            match self
                .range_once(f, t, (from, to), topics, validate, &mut out.requests)
                .await
            {
                // Only the last piece can stop early, so this never leaves a hole.
                Ok(end) => out.trimmed_to = (end < t).then_some(end),
                Err((reason, true)) if t > f => {
                    tracing::debug!(from = f, to = t, %reason, "splitting range");
                    let mid = f + (t - f) / 2;
                    work.push((mid + 1, t));
                    work.push((f, mid));
                }
                Err((reason, split_exhausted)) => {
                    out.failed.push(FailedRange {
                        from: f,
                        to: t,
                        reason: reason.clone(),
                    });
                    if split_exhausted {
                        // A single block failed for size reasons; the rest would only repeat it.
                        for (rf, rt) in work.drain(..) {
                            out.failed.push(FailedRange {
                                from: rf,
                                to: rt,
                                reason: reason.clone(),
                            });
                        }
                    }
                }
            }
        }
        out
    }

    /// `Ok` is the last block accepted for `[f, t]`, a piece of the `asked` range.
    /// `Err((reason, splittable))`: splitting the range could help.
    async fn range_once(
        &self,
        f: u64,
        t: u64,
        asked: (u64, u64),
        topics: &[&str],
        validate: &dyn Fn(&[Value]) -> Result<(), String>,
        reqs: &mut Vec<Request>,
    ) -> Result<u64, (String, bool)> {
        let head = self.head.load(Ordering::Relaxed);
        let mut notes = Vec::new();
        let mut splittable = false;
        let mut order: Vec<&Endpoint> = self.eps.iter().filter(|e| e.logs()).collect();
        // Endpoints whose probed depth covers the range come first, but none is skipped:
        // a probe can be wrong.
        let covers = |e: &Endpoint| head == 0 || head.saturating_sub(f) <= e.depth();
        order.sort_by_key(|e| (!covers(e), std::cmp::Reverse(e.max_range())));
        for ep in order {
            if ep.cooling() {
                notes.push(format!("{}: cooling down after a rate limit", ep.url));
                continue;
            }
            if t - f + 1 > ep.max_range() {
                splittable = true;
                notes.push(format!(
                    "{}: range above its limit {}",
                    ep.url,
                    ep.max_range()
                ));
                continue;
            }
            let attempt = self.try_endpoint(ep, f, t, asked, topics, validate).await;
            match attempt {
                Ok(req) => {
                    let end = req.to_block;
                    reqs.push(req);
                    return Ok(end);
                }
                Err(failure) => {
                    let (e, req) = *failure;
                    reqs.push(req);
                    // A range error on a few blocks is not about size (a node behind the
                    // head says this too), so the next endpoint is asked instead.
                    if let CallError::Range(m) = &e
                        && t - f + 1 > self.canary_min_blocks
                    {
                        return Err((format!("{}: {m}", ep.url), true));
                    }
                    notes.push(format!("{}: {}", ep.url, e.message()));
                }
            }
        }
        Err((notes.join("; "), splittable))
    }

    async fn try_endpoint(
        &self,
        ep: &Endpoint,
        f: u64,
        t: u64,
        asked: (u64, u64),
        topics: &[&str],
        validate: &dyn Fn(&[Value]) -> Result<(), String>,
    ) -> Result<Request, Box<(CallError, Request)>> {
        let filter = json!({
            "fromBlock": hex_quantity(f), "toBlock": hex_quantity(t), "topics": [topics],
        });
        let mut req = Request {
            endpoint: ep.url.clone(),
            params: filter.clone(),
            from_block: f,
            to_block: t,
            total_logs: None,
            canary_logs: 0,
            confirmed_by: None,
            error: None,
            accepted: false,
            filter: String::new(),
            logs: Vec::new(),
        };
        let fail = |mut req: Request, e: CallError| {
            req.error = Some(e.message().to_owned());
            Err(Box::new((e, req)))
        };
        let result = match self.rpc(ep, "eth_getLogs", &json!([filter])).await {
            Ok(v) => v,
            Err(e) => return fail(req, e),
        };
        let Value::Array(logs) = result else {
            return fail(req, CallError::Other("result is not an array".into()));
        };
        req.total_logs = Some(logs.len());
        req.canary_logs = logs.iter().filter(|l| self.is_canary(l)).count();
        // Decided on the asked range: halves of a split are proven like the range.
        let quiet = asked.1 - asked.0 + 1 >= self.canary_min_blocks && req.canary_logs == 0;
        // A canary log shows the node serves our topics, not that it has reached the end of
        // the range: that takes a log, of any contract, in the last block asked for.
        let newest = logs
            .iter()
            .filter_map(|l| parse_quantity(&l["blockNumber"]))
            .filter(|n| (f..=t).contains(n))
            .max();
        let near_head = self.head.load(Ordering::Relaxed).saturating_sub(t) <= NEAR_HEAD_BLOCKS;
        let mut end = t;
        let mut quorum = quiet;
        if newest != Some(t) {
            if !near_head {
                quorum = true;
            } else {
                match newest {
                    // Stopping early leaves a hole unless this is the end of what was asked.
                    Some(n) if t == asked.1 => end = n,
                    Some(_) => {
                        return fail(
                            req,
                            CallError::Other(
                                "no log in the last block of an inner piece near the head".into(),
                            ),
                        );
                    }
                    None => {
                        return fail(
                            req,
                            CallError::Other(
                                "no canary or any other log, too near the head to confirm".into(),
                            ),
                        );
                    }
                }
            }
        }
        if quorum {
            match self
                .confirm_by_quorum(ep, f, t, topics, &logs, validate)
                .await
            {
                Some(peer) => {
                    tracing::info!(
                        from = f,
                        to = t,
                        endpoint = %redact_url(&ep.url),
                        peer = %redact_url(&peer),
                        "range not proven alone; independent endpoint returned the same logs"
                    );
                    req.confirmed_by = Some(peer);
                }
                None => {
                    let missing = if quiet {
                        "no canary pair returned logs"
                    } else {
                        "no log in the last block"
                    };
                    return fail(
                        req,
                        CallError::Other(format!(
                            "{missing}; no independent endpoint confirmed the range"
                        )),
                    );
                }
            }
        }
        if let Err(m) = validate(&logs) {
            return fail(req, CallError::Other(m));
        }
        req.to_block = end;
        req.accepted = true;
        req.logs = logs;
        Ok(req)
    }

    /// Confirms an answer that does not prove itself (quiet canary, or an empty last block
    /// far below the head) by asking another endpoint, run by a different operator, for the
    /// same range. Accepted only when both return the same canonical log set: alone, a quiet
    /// range and a node that silently drops logs look identical.
    async fn confirm_by_quorum(
        &self,
        ep: &Endpoint,
        f: u64,
        t: u64,
        topics: &[&str],
        logs: &[Value],
        validate: &dyn Fn(&[Value]) -> Result<(), String>,
    ) -> Option<String> {
        let filter = json!({
            "fromBlock": hex_quantity(f), "toBlock": hex_quantity(t), "topics": [topics],
        });
        let mine = canonical_logs(logs);
        let own_operator = operator_of(&ep.url);
        let head = self.head.load(Ordering::Relaxed);
        let mut peers: Vec<&Endpoint> = self
            .eps
            .iter()
            .filter(|p| {
                p.logs()
                    && p.url != ep.url
                    && operator_of(&p.url) != own_operator
                    && !p.cooling()
                    && t - f < p.max_range()
            })
            .collect();
        peers.sort_by_key(|p| {
            (
                head != 0 && head.saturating_sub(f) > p.depth(),
                std::cmp::Reverse(p.max_range()),
                std::cmp::Reverse(p.depth()),
            )
        });
        for peer in peers {
            match self.rpc(peer, "eth_getLogs", &json!([filter])).await {
                Ok(Value::Array(other)) => {
                    if validate(&other).is_err() {
                        continue;
                    }
                    if canonical_logs(&other) == mine {
                        return Some(peer.url.clone());
                    }
                    tracing::warn!(
                        from = f,
                        to = t,
                        endpoint = %redact_url(&ep.url),
                        peer = %redact_url(&peer.url),
                        "independent endpoint returned different logs; rejecting range"
                    );
                    return None;
                }
                Ok(_) => continue,
                Err(e) => {
                    tracing::debug!(
                        peer = %redact_url(&peer.url),
                        error = e.message(),
                        "quorum peer failed; trying the next one"
                    );
                }
            }
        }
        None
    }

    async fn canary_in_topic_query(&self, ep: &Endpoint, f: u64, t: u64, topics: &[&str]) -> bool {
        let filter = json!({
            "fromBlock": hex_quantity(f), "toBlock": hex_quantity(t), "topics": [topics],
        });
        match self.rpc(ep, "eth_getLogs", &json!([filter])).await {
            Ok(Value::Array(a)) => a.iter().any(|l| self.is_canary(l)),
            _ => false,
        }
    }

    /// Measures every endpoint. Wrong-chain endpoints are dropped; log endpoints without
    /// topic-only support stay in the pool for plain calls but are excluded from logs.
    pub async fn probe(&mut self, topics: &[&str]) -> Vec<ProbeRow> {
        let eps = std::mem::take(&mut self.eps);
        let mut rows = Vec::new();
        for ep in eps {
            let (row, measured) = self.probe_one(&ep, topics).await;
            tracing::info!(
                url = %redact_url(&row.url), usable = row.usable, logs = row.logs, max_range = row.max_range,
                depth = row.depth_blocks, note = %row.note, "endpoint probe"
            );
            ep.logs.store(measured.is_some(), Ordering::Relaxed);
            if let Some((range, depth)) = measured {
                ep.max_range.store(range, Ordering::Relaxed);
                ep.depth.store(depth, Ordering::Relaxed);
            }
            if row.usable {
                self.eps.push(ep);
            }
            rows.push(row);
        }
        rows
    }

    /// Probes again while the pool is in use. It only ever upgrades: an endpoint that probes
    /// as a log endpoint is enabled with the fresh measurements, one that fails keeps its
    /// previous state, so a single bad probe cannot sideline an endpoint for a whole run.
    pub async fn reprobe(&self, topics: &[&str]) -> Vec<ProbeRow> {
        let mut rows = Vec::new();
        for ep in self.eps.iter().filter(|e| e.role == Role::Logs) {
            let (row, measured) = self.probe_one(ep, topics).await;
            if let Some((range, depth)) = measured {
                ep.max_range.store(range, Ordering::Relaxed);
                ep.depth.store(depth, Ordering::Relaxed);
                ep.logs.store(true, Ordering::Relaxed);
            }
            tracing::info!(
                url = %redact_url(&row.url), logs = row.logs, max_range = row.max_range,
                depth = row.depth_blocks, "endpoint re-probe"
            );
            rows.push(row);
        }
        rows
    }

    /// The row plus `(max_range, depth)` when the endpoint serves topic-only logs.
    async fn probe_one(&self, ep: &Endpoint, topics: &[&str]) -> (ProbeRow, Option<(u64, u64)>) {
        let mut row = ProbeRow {
            url: ep.url.clone(),
            usable: false,
            logs: false,
            note: String::new(),
            max_range: 0,
            depth_blocks: 0,
        };
        match self.rpc(ep, "eth_chainId", &json!([])).await {
            Ok(v) if v.as_str() == Some(BSC_CHAIN_ID) => {}
            Ok(v) => {
                row.note = format!("dropped: chain id {v}");
                return (row, None);
            }
            Err(e) => {
                row.note = format!("dropped: eth_chainId failed: {}", e.message());
                return (row, None);
            }
        }
        row.usable = true;
        if ep.role == Role::State {
            row.note = "state role".into();
            return (row, None);
        }
        let head = match self.rpc(ep, "eth_blockNumber", &json!([])).await {
            Ok(v) => parse_quantity(&v),
            Err(_) => None,
        };
        let Some(head) = head else {
            row.note = "excluded from logs: eth_blockNumber failed".into();
            return (row, None);
        };
        let top = head.saturating_sub(PROBE_TOP_MARGIN);
        let mut max_range = 0;
        for range in MAX_RANGES {
            if self
                .canary_in_topic_query(ep, top.saturating_sub(range - 1), top, topics)
                .await
            {
                max_range = range;
                break;
            }
        }
        if max_range == 0 {
            row.note = "excluded from logs: no topic-only eth_getLogs with the canary".into();
            return (row, None);
        }
        let mut depth = PROBE_TOP_MARGIN;
        let window = PROBE_WINDOW.min(max_range);
        for offset in DEPTH_OFFSETS {
            let hi = head.saturating_sub(offset);
            if hi < window {
                break;
            }
            // One retry: a transient error must not cut the measured depth short.
            let lo = hi - window + 1;
            if !self.canary_in_topic_query(ep, lo, hi, topics).await
                && !self.canary_in_topic_query(ep, lo, hi, topics).await
            {
                break;
            }
            depth = offset;
        }
        row.logs = true;
        row.max_range = max_range;
        row.depth_blocks = depth;
        (row, Some((max_range, depth)))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::http::HttpResponse;

    struct Failing;

    impl HttpPost for Failing {
        async fn post_json(&self, _url: &str, _body: &[u8]) -> crate::Result<HttpResponse> {
            Ok(HttpResponse {
                status: 200,
                body: br#"{"jsonrpc":"2.0","id":1,"error":{"message":"execution reverted"}}"#
                    .to_vec(),
            })
        }
    }

    #[tokio::test]
    async fn call_errors_name_endpoints_without_their_path_or_query() {
        let eps = [
            EndpointConfig {
                url: "https://rpc.example/v1/FAKEKEY123".into(),
                role: Role::State,
                min_interval_ms: 0,
            },
            EndpointConfig {
                url: "https://user:FAKEPW@rpc2.example/?key=FAKEKEY456".into(),
                role: Role::State,
                min_interval_ms: 0,
            },
        ];
        let pool = RpcPool::new(Failing, &eps, &["0x00".to_owned()], 1);

        let err = pool.call("eth_chainId", json!([])).await.unwrap_err();

        assert!(!err.contains("FAKE"), "{err}");
        assert!(
            err.contains("https://rpc.example") && err.contains("https://rpc2.example"),
            "{err}"
        );
    }

    #[test]
    fn operator_groups_subdomains_of_one_provider_but_not_distinct_hosts() {
        assert_eq!(
            operator_of("https://rpc-bsc.48.club/"),
            operator_of("https://0.48.club?key=x")
        );
        assert_ne!(
            operator_of("https://bsc.blockrazor.xyz"),
            operator_of("https://bsc.api.pocket.network")
        );
        assert_ne!(
            operator_of("https://127.0.0.1:8545"),
            operator_of("https://127.0.0.2:8545")
        );
        assert_eq!(operator_of("https://user:pw@bsc.drpc.org/path"), "drpc.org");
    }

    #[test]
    fn canonical_logs_ignore_array_order_and_hex_case_but_not_used_fields() {
        let a = json!([
            {"blockNumber": "0x2", "logIndex": "0x0", "blockTimestamp": "0x10", "transactionIndex": "0x1", "address": "0xAA", "topics": ["0xBB"], "data": "0xCC", "blockHash": "0xDD", "transactionHash": "0xEE", "removed": false},
            {"blockNumber": "0x1", "logIndex": "0x1", "blockTimestamp": "0x0F", "transactionIndex": "0x2", "address": "0xAA", "topics": ["0xBB"], "data": "0xCC", "blockHash": "0xDD", "transactionHash": "0xEF", "removed": false},
        ]);
        let b = json!([
            {"blockNumber": "0x1", "logIndex": "0x1", "blockTimestamp": "0xf", "transactionIndex": "0x2", "address": "0xaa", "topics": ["0xbb"], "data": "0xcc", "blockHash": "0xdd", "transactionHash": "0xef", "removed": false, "extra": 1},
            {"blockNumber": "0x2", "logIndex": "0x0", "blockTimestamp": "0x10", "transactionIndex": "0x1", "address": "0xaa", "topics": ["0xbb"], "data": "0xcc", "blockHash": "0xdd", "transactionHash": "0xee", "removed": false},
        ]);
        assert_eq!(
            canonical_logs(a.as_array().unwrap()),
            canonical_logs(b.as_array().unwrap())
        );

        let mut different_ts = b.clone();
        different_ts[0]["blockTimestamp"] = json!("0x10");
        assert_ne!(
            canonical_logs(a.as_array().unwrap()),
            canonical_logs(different_ts.as_array().unwrap())
        );
        let mut different_tx_index = b;
        different_tx_index[0]["transactionIndex"] = json!("0x3");
        assert_ne!(
            canonical_logs(a.as_array().unwrap()),
            canonical_logs(different_tx_index.as_array().unwrap())
        );
    }

    #[test]
    fn request_confirmed_by_is_optional_for_old_and_normal_documents() {
        let legacy = json!({
            "endpoint": "https://a.test",
            "params": {"fromBlock": "0x1", "toBlock": "0x2", "topics": [["0xaa"]]},
            "from_block": 1,
            "to_block": 2,
            "total_logs": 0,
            "canary_logs": 0,
            "error": null,
            "accepted": true,
            "filter": "factory=0x; kept=0",
            "logs": [],
        });
        let req: Request = serde_json::from_value(legacy).unwrap();
        assert_eq!(req.confirmed_by, None);
        let encoded = serde_json::to_value(&req).unwrap();
        assert!(encoded.get("confirmed_by").is_none());

        let confirmed = Request {
            confirmed_by: Some("https://b.test".into()),
            ..req
        };
        let encoded = serde_json::to_value(&confirmed).unwrap();
        assert_eq!(encoded["confirmed_by"], "https://b.test");
    }
}
