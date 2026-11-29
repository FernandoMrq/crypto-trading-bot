//! JSON-RPC endpoint pool for free, unreliable BSC nodes.
//!
//! Nothing a node returns is trusted blindly: a range counts as served only when the
//! response contains a log from an always-active canary pair. Range errors split the
//! range; any other failure fails over to the next endpoint.
//!
//! Log queries carry only a topic filter (free nodes cap address arrays at 10 or refuse
//! them), so the pool returns every matching log and the caller filters locally.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::http::HttpPost;

pub const BSC_CHAIN_ID: &str = "0x38";
const MAX_RANGES: [u64; 5] = [1_000, 500, 100, 25, 10];
const DEPTH_OFFSETS: [u64; 11] = [
    50_000, 200_000, 500_000, 1_000_000, 2_000_000, 3_000_000, 5_000_000, 6_000_000, 8_000_000,
    10_000_000, 15_000_000,
];
const FINALITY_FALLBACK_BLOCKS: u64 = 15;
const PROBE_WINDOW: u64 = 20;
const PROBE_TOP_MARGIN: u64 = 200;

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

pub fn probe_table(rows: &[ProbeRow]) -> String {
    let mut out = String::from("endpoint | usable | logs | max range | depth (blocks) | note");
    for r in rows {
        out.push_str(&format!(
            "\n{} | {} | {} | {} | {} | {}",
            r.url, r.usable, r.logs, r.max_range, r.depth_blocks, r.note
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
    logs: bool,
    max_range: u64,
    depth: u64,
}

impl Endpoint {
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
    canary: String,
    canary_min_blocks: u64,
    head: AtomicU64,
}

fn hex_quantity(n: u64) -> String {
    format!("{n:#x}")
}

pub fn parse_quantity(v: &Value) -> Option<u64> {
    u64::from_str_radix(v.as_str()?.strip_prefix("0x")?, 16).ok()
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
        canary: &str,
        canary_min_blocks: u64,
    ) -> Self {
        let eps = endpoints
            .iter()
            .map(|e| Endpoint {
                url: e.url.clone(),
                role: e.role,
                min_interval: Duration::from_millis(e.min_interval_ms),
                last: Mutex::new(None),
                logs: e.role == Role::Logs,
                max_range: MAX_RANGES[0],
                depth: u64::MAX,
            })
            .collect();
        Self {
            http,
            eps,
            canary: canary.to_ascii_lowercase(),
            canary_min_blocks,
            head: AtomicU64::new(0),
        }
    }

    /// `true` when no endpoint can serve logs.
    pub fn has_no_log_endpoint(&self) -> bool {
        !self.eps.iter().any(|e| e.logs)
    }

    /// Lets the pool skip endpoints whose proven depth does not reach a requested block.
    pub fn set_head(&self, head: u64) {
        self.head.store(head, Ordering::Relaxed);
    }

    /// Blocks back from the head that the deepest log endpoint served the canary for.
    pub fn max_depth(&self) -> u64 {
        self.eps
            .iter()
            .filter(|e| e.logs)
            .map(|e| e.depth)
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
        let v: Value = serde_json::from_slice(&r.body)
            .map_err(|_| CallError::Other(format!("http {} without json", r.status)))?;
        if let Some(err) = v.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("rpc error")
                .chars()
                .take(300)
                .collect::<String>();
            return Err(if is_range_error(&msg) {
                CallError::Range(msg)
            } else {
                CallError::Other(msg)
            });
        }
        if r.status != 200 {
            return Err(CallError::Other(format!("http {}", r.status)));
        }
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
                Err(e) => notes.push(format!("{}: {}", ep.url, e.message())),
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
                .range_once(f, t, topics, validate, &mut out.requests)
                .await
            {
                Ok(()) => {}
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

    /// `Err((reason, splittable))`: splitting the range could help.
    async fn range_once(
        &self,
        f: u64,
        t: u64,
        topics: &[&str],
        validate: &dyn Fn(&[Value]) -> Result<(), String>,
        reqs: &mut Vec<Request>,
    ) -> Result<(), (String, bool)> {
        let head = self.head.load(Ordering::Relaxed);
        let mut notes = Vec::new();
        let mut splittable = false;
        let mut order: Vec<&Endpoint> = self.eps.iter().filter(|e| e.logs).collect();
        order.sort_by_key(|e| std::cmp::Reverse(e.max_range));
        for ep in order {
            if head > 0 && head.saturating_sub(f) > ep.depth {
                notes.push(format!("{}: does not serve block {f}", ep.url));
                continue;
            }
            if t - f + 1 > ep.max_range {
                splittable = true;
                notes.push(format!(
                    "{}: range above its limit {}",
                    ep.url, ep.max_range
                ));
                continue;
            }
            let attempt = self.try_endpoint(ep, f, t, topics, validate).await;
            match attempt {
                Ok(req) => {
                    reqs.push(req);
                    return Ok(());
                }
                Err(failure) => {
                    let (e, req) = *failure;
                    reqs.push(req);
                    if let CallError::Range(m) = &e {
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
        req.canary_logs = logs
            .iter()
            .filter(|l| {
                l["address"]
                    .as_str()
                    .is_some_and(|a| a.eq_ignore_ascii_case(&self.canary))
            })
            .count();
        if t - f + 1 >= self.canary_min_blocks && req.canary_logs == 0 {
            return fail(
                req,
                CallError::Other("canary pair returned no logs; range not served".into()),
            );
        }
        if let Err(m) = validate(&logs) {
            return fail(req, CallError::Other(m));
        }
        req.accepted = true;
        req.logs = logs;
        Ok(req)
    }

    async fn canary_in_topic_query(&self, ep: &Endpoint, f: u64, t: u64, topics: &[&str]) -> bool {
        let filter = json!({
            "fromBlock": hex_quantity(f), "toBlock": hex_quantity(t), "topics": [topics],
        });
        match self.rpc(ep, "eth_getLogs", &json!([filter])).await {
            Ok(Value::Array(a)) => a.iter().any(|l| {
                l["address"]
                    .as_str()
                    .is_some_and(|x| x.eq_ignore_ascii_case(&self.canary))
            }),
            _ => false,
        }
    }

    /// Measures every endpoint. Wrong-chain endpoints are dropped; log endpoints without
    /// topic-only support stay in the pool for plain calls but are excluded from logs.
    pub async fn probe(&mut self, topics: &[&str]) -> Vec<ProbeRow> {
        let eps = std::mem::take(&mut self.eps);
        let mut rows = Vec::new();
        for mut ep in eps {
            let row = self.probe_one(&mut ep, topics).await;
            tracing::info!(
                url = %row.url, usable = row.usable, logs = row.logs, max_range = row.max_range,
                depth = row.depth_blocks, note = %row.note, "endpoint probe"
            );
            if row.usable {
                self.eps.push(ep);
            }
            rows.push(row);
        }
        rows
    }

    async fn probe_one(&self, ep: &mut Endpoint, topics: &[&str]) -> ProbeRow {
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
                return row;
            }
            Err(e) => {
                row.note = format!("dropped: eth_chainId failed: {}", e.message());
                return row;
            }
        }
        row.usable = true;
        ep.logs = false;
        if ep.role == Role::State {
            row.note = "state role".into();
            return row;
        }
        let head = match self.rpc(ep, "eth_blockNumber", &json!([])).await {
            Ok(v) => parse_quantity(&v),
            Err(_) => None,
        };
        let Some(head) = head else {
            row.note = "excluded from logs: eth_blockNumber failed".into();
            return row;
        };
        let top = head.saturating_sub(PROBE_TOP_MARGIN);
        ep.max_range = 0;
        for range in MAX_RANGES {
            if self
                .canary_in_topic_query(ep, top.saturating_sub(range - 1), top, topics)
                .await
            {
                ep.max_range = range;
                break;
            }
        }
        if ep.max_range == 0 {
            row.note = "excluded from logs: no topic-only eth_getLogs with the canary".into();
            return row;
        }
        ep.depth = PROBE_TOP_MARGIN;
        let window = PROBE_WINDOW.min(ep.max_range);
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
            ep.depth = offset;
        }
        ep.logs = true;
        row.logs = true;
        row.max_range = ep.max_range;
        row.depth_blocks = ep.depth;
        row
    }
}
