//! PancakeSwap V2 `PairCreated` and per-pair `Sync`/`Swap`/`Mint`/`Burn` logs from
//! free BSC RPC endpoints.
//!
//! Free nodes refuse or cap address-filtered log queries, so each cycle asks for every log
//! with one of the five topics and filters locally: `PairCreated` only from the factory,
//! pair events only for tracked pairs (WBNB side, `track_hours` after creation).
//!
//! Each cycle writes one `bsc-logs` raw segment. **bsc raw segments are filtered
//! responses**: they keep the factory `PairCreated` logs and the tracked pairs' logs, plus
//! per request the endpoint, params, total and canary log counts and the filter used. The
//! unfiltered stream is about 2.7 GB a day, and the normalizer only needs the kept logs, so
//! `rebuild` stays deterministic. A range that could not be proven served (see
//! [`crate::rpc_pool`]) is asked again against a new head, and becomes a `gap` segment only
//! after `gap_after_secs`, never "no events". A segment ends where the proof ends, so blocks
//! a log node does not have yet stay ahead of the resume point. Canary pairs are never
//! decoded. Near the head the follower waits for `canary_min_blocks` new blocks, so it
//! never asks for an unchecked range; `--once` leaves a shorter tail to the next run.
//! Segment cursors carry the block number in `seq`: `cursor_to.seq` of the last
//! `bsc-logs` segment is the last block collected, so resume needs no separate state file.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bot_core::{Amount, Cursor, Gap, Pair, PairEvent, PairEventKind, Table};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use store::{ManifestEntry, NormalizeError, NormalizedRows, Normalizer, SegmentMeta, Store};
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::Instant;

use crate::http::HttpPost;
use crate::rpc_pool::{EndpointConfig, LogsOutcome, Request, RpcPool, parse_quantity};
use crate::token_snapshot::{self, SnapshotConfig};
use crate::{CollectError, Result};

pub const SOURCE: &str = "bsc";
pub const KIND_LOGS: &str = "bsc-logs";
pub const KIND_GAP: &str = "gap";

pub const FACTORY: &str = "0xca143ce32fe78f1f7019d7d551a6402fc5350c73";
pub const WBNB: &str = "0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c";
pub const TOPIC_PAIR_CREATED: &str =
    "0x0d3648bd0f6ba80134a33ba9275ac585d9d315f0ad8355cddefde31afa28d0e9";
pub const TOPIC_SYNC: &str = "0x1c411e9a96e071241c2f21f7726b17ae89e3cab4c78be50e062b03a9fffbbad1";
pub const TOPIC_SWAP: &str = "0xd78ad95fa46c994b6551d0da85fc275fe613ce37657fb8d5e3d130840159d822";
pub const TOPIC_MINT: &str = "0x4c209b5fc8ad50758f13e2e1088ba56a560dff690a1c6fef26394f4c03821c4f";
pub const TOPIC_BURN: &str = "0xdccd412f0b1252819cb1fd330b93224ca42612892bb3f4f789976e6d81936496";
pub const ALL_TOPICS: [&str; 5] = [
    TOPIC_PAIR_CREATED,
    TOPIC_SYNC,
    TOPIC_SWAP,
    TOPIC_MINT,
    TOPIC_BURN,
];

const SEQ_LOG_BITS: u32 = 20;
// shortcut: constant 0.45 s/block, used only to date gaps and the tracking window; replace
// with header timestamps if the window edge ever needs to be exact.
const BLOCK_MS_ESTIMATE: i64 = 450;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub endpoints: Vec<EndpointConfig>,
    /// A log from any of these proves a range was served.
    pub canary_pairs: Vec<String>,
    /// Shortest range that is checked, and the shortest the follower asks for.
    pub canary_min_blocks: u64,
    pub track_hours: u64,
    pub cycle_blocks: u64,
    pub backfill_cycle_blocks: u64,
    /// Cycles fetched at once while backfilling; results are still written in block order.
    pub backfill_concurrency: usize,
    pub loop_sleep_secs: u64,
    /// A range that keeps failing on every endpoint is retried with backoff and recorded
    /// as a gap only after this many seconds.
    pub gap_after_secs: u64,
    /// Log endpoints are probed again this often (minutes); 0 disables it.
    pub reprobe_min: u64,
    pub snapshots: SnapshotConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            endpoints: Vec::new(),
            canary_pairs: [
                "0x16b9a82891338f9ba80e2d6970fdda79d1eb0dae",
                "0xd367228572ecef90256eff50ff9d854e9966bc0e",
                "0xcaaf3c41a40103a23eeaa4bba468af3cf5b0e0d8",
                "0x721548d23f766a38800dd147e5289327cc6f825a",
            ]
            .map(String::from)
            .to_vec(),
            canary_min_blocks: 4,
            track_hours: 72,
            cycle_blocks: 40,
            backfill_cycle_blocks: 1000,
            backfill_concurrency: 1,
            loop_sleep_secs: 2,
            gap_after_secs: 21_600,
            reprobe_min: 15,
            snapshots: SnapshotConfig::default(),
        }
    }
}

impl Config {
    pub fn from_toml(text: &str) -> Result<Config> {
        let mut cfg: Config =
            toml::from_str(text).map_err(|e| CollectError::Config(e.to_string()))?;
        let bad = |what: &str| Err(CollectError::Config(what.to_owned()));
        if cfg.endpoints.is_empty() {
            return bad("no endpoints");
        }
        cfg.canary_pairs
            .iter_mut()
            .for_each(|c| c.make_ascii_lowercase());
        let is_address = |c: &String| {
            c.strip_prefix("0x")
                .is_some_and(|h| h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        if cfg.canary_pairs.is_empty() || !cfg.canary_pairs.iter().all(is_address) {
            return bad("canary_pairs must be a non-empty list of addresses");
        }
        if cfg.canary_min_blocks == 0 || cfg.cycle_blocks == 0 || cfg.track_hours == 0 {
            return bad("canary_min_blocks, cycle_blocks and track_hours must be positive");
        }
        if cfg.canary_min_blocks > cfg.cycle_blocks {
            return bad("canary_min_blocks must not exceed cycle_blocks");
        }
        if cfg.backfill_concurrency == 0 || cfg.backfill_cycle_blocks < cfg.cycle_blocks {
            return bad(
                "backfill_concurrency must be >= 1 and backfill_cycle_blocks >= cycle_blocks",
            );
        }
        cfg.snapshots.validate()?;
        Ok(cfg)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Start this many blocks behind the head on an empty store; ignored when resuming.
    pub backfill_blocks: u64,
    pub once: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CycleReport {
    pub from_block: u64,
    pub to_block: u64,
    pub new_pairs: usize,
    pub events: usize,
    pub gaps: usize,
    pub endpoints: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Summary {
    pub cycles: usize,
    pub blocks: u64,
    pub pairs: usize,
    pub events: usize,
    pub gaps: usize,
    pub start_block: Option<u64>,
    pub head_block: u64,
    /// Blocks between the first collected block and the head of this run.
    pub depth_reached: u64,
    /// Deepest block distance any log endpoint proved it serves; backfill is capped by it.
    pub depth_cap: u64,
}

#[derive(Serialize, Deserialize)]
struct LogsDoc {
    canary: String,
    from_block: u64,
    to_block: u64,
    requests: Vec<Request>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct GapDoc {
    pub(crate) table: String,
    pub(crate) from_block: u64,
    pub(crate) to_block: u64,
    pub(crate) from_ms: i64,
    pub(crate) to_ms: i64,
    pub(crate) reason: String,
}

enum Decoded {
    Pair(Pair),
    Event(PairEvent),
}

fn parse_err(what: impl std::fmt::Display) -> CollectError {
    CollectError::Parse(what.to_string())
}

fn text<'a>(log: &'a Value, field: &str) -> Result<&'a str> {
    log[field]
        .as_str()
        .ok_or_else(|| parse_err(format!("log field {field}")))
}

fn quantity(log: &Value, field: &str) -> Result<u64> {
    parse_quantity(&log[field]).ok_or_else(|| parse_err(format!("log field {field}")))
}

fn hex_bytes(s: &str) -> Result<Vec<u8>> {
    hex::decode(s.strip_prefix("0x").unwrap_or(s)).map_err(parse_err)
}

fn address_of(word: &[u8]) -> String {
    format!("0x{}", hex::encode(&word[12..32]))
}

fn amount_at(data: &[u8], i: usize) -> Result<Amount> {
    let word: &[u8; 32] = data
        .get(i * 32..(i + 1) * 32)
        .and_then(|w| w.try_into().ok())
        .ok_or_else(|| parse_err("log data too short"))?;
    Amount::from_be_bytes32(word).map_err(parse_err)
}

fn is_canary(address: &str, canaries: &[String]) -> bool {
    canaries.iter().any(|c| address.eq_ignore_ascii_case(c))
}

/// `Ok(None)` for logs this collector ignores: removed, canary, unknown topics.
fn decode_log(log: &Value, canaries: &[String]) -> Result<Option<Decoded>> {
    if log["removed"].as_bool() == Some(true) {
        return Ok(None);
    }
    let address = text(log, "address")?.to_ascii_lowercase();
    let topics = log["topics"]
        .as_array()
        .ok_or_else(|| parse_err("log topics"))?
        .iter()
        .map(|t| {
            let b = hex_bytes(t.as_str().unwrap_or_default())?;
            if b.len() == 32 {
                Ok(b)
            } else {
                Err(parse_err("topic is not 32 bytes"))
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let Some(first) = topics.first() else {
        return Ok(None);
    };
    let topic0 = format!("0x{}", hex::encode(first));
    if !ALL_TOPICS.contains(&topic0.as_str()) {
        return Ok(None);
    }
    let is_creation = topic0 == TOPIC_PAIR_CREATED;
    if is_canary(&address, canaries) || is_creation != (address == FACTORY) {
        return Ok(None);
    }
    let topic = |i: usize| {
        topics
            .get(i)
            .ok_or_else(|| parse_err("log has too few topics"))
    };
    let data = hex_bytes(text(log, "data")?)?;
    let block_number = quantity(log, "blockNumber")?;
    let log_index = quantity(log, "logIndex")?;
    if log_index >> SEQ_LOG_BITS != 0 || block_number >> (64 - SEQ_LOG_BITS) != 0 {
        return Err(parse_err("block or log index out of range"));
    }
    let event_time_ms = i64::try_from(quantity(log, "blockTimestamp")?)
        .ok()
        .and_then(|s| s.checked_mul(1000))
        .ok_or_else(|| parse_err("blockTimestamp"))?;
    // Block times are whole seconds, so an event is knowable only at the end of its second.
    let available_at_ms = event_time_ms + 999;
    let seq = (block_number << SEQ_LOG_BITS) | log_index;
    let block_hash = text(log, "blockHash")?.to_ascii_lowercase();
    let tx_hash = text(log, "transactionHash")?.to_ascii_lowercase();

    if is_creation {
        let word = data
            .get(..32)
            .ok_or_else(|| parse_err("log data too short"))?;
        return Ok(Some(Decoded::Pair(Pair {
            pair: address_of(word),
            token0: address_of(topic(1)?),
            token1: address_of(topic(2)?),
            factory: address,
            block_number,
            block_hash,
            tx_hash,
            log_index,
            event_time_ms,
            available_at_ms,
            seq,
        })));
    }
    let kind = match topic0.as_str() {
        TOPIC_SYNC => PairEventKind::Sync {
            reserve0: amount_at(&data, 0)?,
            reserve1: amount_at(&data, 1)?,
        },
        TOPIC_SWAP => PairEventKind::Swap {
            sender: address_of(topic(1)?),
            to: address_of(topic(2)?),
            amount0_in: amount_at(&data, 0)?,
            amount1_in: amount_at(&data, 1)?,
            amount0_out: amount_at(&data, 2)?,
            amount1_out: amount_at(&data, 3)?,
        },
        TOPIC_MINT => PairEventKind::Mint {
            sender: address_of(topic(1)?),
            amount0: amount_at(&data, 0)?,
            amount1: amount_at(&data, 1)?,
        },
        _ => PairEventKind::Burn {
            sender: address_of(topic(1)?),
            to: address_of(topic(2)?),
            amount0: amount_at(&data, 0)?,
            amount1: amount_at(&data, 1)?,
        },
    };
    Ok(Some(Decoded::Event(PairEvent {
        pair: address,
        kind,
        block_number,
        block_hash,
        tx_hash,
        tx_index: quantity(log, "transactionIndex")?,
        log_index,
        event_time_ms,
        available_at_ms,
        seq,
    })))
}

pub struct BscNormalizer;

impl Normalizer for BscNormalizer {
    fn normalize(
        &self,
        entry: &ManifestEntry,
        bytes: &[u8],
    ) -> std::result::Result<NormalizedRows, NormalizeError> {
        Ok(normalize_entry(entry, bytes)?)
    }
}

fn normalize_entry(entry: &ManifestEntry, bytes: &[u8]) -> Result<NormalizedRows> {
    let mut rows = NormalizedRows::default();
    match entry.kind.as_str() {
        KIND_GAP => {
            let g: GapDoc = serde_json::from_slice(bytes).map_err(parse_err)?;
            rows.gaps.push(Gap {
                source: SOURCE.into(),
                table: Table::parse(&g.table).ok_or_else(|| parse_err("gap table"))?,
                from_ms: g.from_ms,
                to_ms: g.to_ms,
                from_block: Some(g.from_block),
                to_block: Some(g.to_block),
                reason: g.reason,
                event_time_ms: g.from_ms,
                available_at_ms: g.to_ms,
                seq: g.from_block,
            });
        }
        KIND_LOGS => {
            let doc: LogsDoc = serde_json::from_slice(bytes).map_err(parse_err)?;
            for log in doc
                .requests
                .iter()
                .filter(|r| r.accepted)
                .flat_map(|r| &r.logs)
            {
                // Every canary was left out of the kept logs when the segment was written.
                match decode_log(log, std::slice::from_ref(&doc.canary))? {
                    Some(Decoded::Pair(p)) => rows.pairs.push(p),
                    Some(Decoded::Event(e)) => rows.pair_events.push(e),
                    None => {}
                }
            }
        }
        token_snapshot::KIND_SNAPSHOT => {
            rows.token_snapshots.push(token_snapshot::normalize(bytes)?)
        }
        other => return Err(parse_err(format!("unknown segment kind {other}"))),
    }
    Ok(rows)
}

#[derive(Default)]
pub(crate) struct Counts {
    pairs: usize,
    events: usize,
    gaps: usize,
    pub(crate) snapshots: usize,
}

fn apply(store: &Store, entry: &ManifestEntry, bytes: &[u8]) -> Result<Counts> {
    let rows = normalize_entry(entry, bytes)?;
    Ok(Counts {
        pairs: store.append(&rows.pairs)?,
        events: store.append(&rows.pair_events)?,
        gaps: store.append(&rows.gaps)?,
        snapshots: store.append(&rows.token_snapshots)?,
    })
}

/// Writes the raw segment, then derives and appends its rows so tables stay current.
pub(crate) fn ingest(store: &Store, meta: SegmentMeta, bytes: &[u8]) -> Result<Counts> {
    let id = store.write_raw(meta, bytes)?;
    let entry = store
        .entry(&id)
        .ok_or_else(|| parse_err("segment missing from manifest"))?;
    apply(store, &entry, bytes)
}

/// A crash between `write_raw` and `append` leaves rows missing from tables; `append`
/// dedups by key, so re-applying the last cycle's segments is safe.
fn repair(store: &Store) -> Result<()> {
    let segs: Vec<ManifestEntry> = store.with_entries(|entries| {
        let is_logs = |e: &ManifestEntry| e.source == SOURCE && e.kind == KIND_LOGS;
        let Some(last) = entries.iter().rposition(is_logs) else {
            return Vec::new();
        };
        let first = entries[..last]
            .iter()
            .rposition(is_logs)
            .map_or(0, |i| i + 1);
        entries[first..=last]
            .iter()
            .filter(|e| e.source == SOURCE)
            .cloned()
            .collect()
    });
    for e in &segs {
        apply(store, e, &store.read_raw(&e.id())?)?;
    }
    Ok(())
}

fn next_block(store: &Store) -> Option<u64> {
    store.with_entries(|entries| {
        entries
            .iter()
            .filter(|e| e.source == SOURCE && e.kind == KIND_LOGS)
            .map(|e| e.cursor_to.seq + 1)
            .max()
    })
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The cursor sits on a range that no endpoint could serve yet.
struct Stall {
    from: u64,
    since: Instant,
    attempts: u32,
}

/// 5 s, doubling, capped at 10 min.
fn backoff(attempts: u32) -> Duration {
    Duration::from_secs((5u64 << attempts.min(10)).min(600))
}

async fn sleep_unless_stopped(total: Duration, stop: &AtomicBool) {
    let end = Instant::now() + total;
    while !stop.load(Ordering::Relaxed) {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        tokio::time::sleep(left.min(Duration::from_secs(1))).await;
    }
}

struct Clock {
    block: u64,
    ms: i64,
}

impl Clock {
    fn est(&self, block: u64) -> i64 {
        self.ms + (block as i64 - self.block as i64) * BLOCK_MS_ESTIMATE
    }
}

struct Collector<'a> {
    store: &'a Store,
    cfg: &'a Config,
    /// WBNB-quoted pairs inside their tracking window: pair address to creation time.
    tracked: HashMap<String, i64>,
    clock: Clock,
    /// Tracked pairs found in the cycle being processed, announced once it is stored.
    fresh: Vec<Pair>,
    notify: Option<&'a UnboundedSender<Pair>>,
}

/// Topic-only queries also return logs of unrelated contracts that share a topic, so only
/// factory logs are decoded strictly here; tracked pairs are decoded in `process`.
fn validator(canaries: Vec<String>) -> impl Fn(&[Value]) -> std::result::Result<(), String> {
    move |logs| {
        logs.iter()
            .filter(|l| {
                l["address"]
                    .as_str()
                    .is_some_and(|a| a.eq_ignore_ascii_case(FACTORY))
            })
            .try_for_each(|l| decode_log(l, &canaries).map(drop))
            .map_err(|e| e.to_string())
    }
}

impl Collector<'_> {
    fn gap_docs(&self, from: u64, to: u64, reason: &str) -> [GapDoc; 2] {
        [Table::Pairs, Table::PairEvents].map(|t| GapDoc {
            table: t.as_str().into(),
            from_block: from,
            to_block: to,
            from_ms: self.clock.est(from),
            to_ms: self.clock.est(to) + 999,
            reason: reason.to_owned(),
        })
    }

    /// Filters a fetched cycle locally and writes it. Logs are processed in
    /// `(block, log_index)` order so a pair created in a block is tracked for its own
    /// later logs in that block.
    fn process(&mut self, from: u64, to: u64, outcome: LogsOutcome) -> Result<CycleReport> {
        let LogsOutcome {
            mut requests,
            failed,
            trimmed_to: _,
        } = outcome;
        let canaries = self.cfg.canary_pairs.as_slice();
        let gaps: Vec<GapDoc> = failed
            .iter()
            .flat_map(|f| self.gap_docs(f.from, f.to, &f.reason))
            .collect();

        let newest = requests
            .iter()
            .filter(|r| r.accepted)
            .flat_map(|r| &r.logs)
            .filter(|l| {
                l["address"]
                    .as_str()
                    .is_some_and(|a| is_canary(a, canaries))
            })
            .filter_map(|l| {
                Some((
                    parse_quantity(&l["blockNumber"])?,
                    parse_quantity(&l["blockTimestamp"])?,
                ))
            })
            .max();
        if let Some((block, secs)) = newest {
            self.clock = Clock {
                block,
                ms: secs as i64 * 1000,
            };
        }

        let track_ms = (self.cfg.track_hours * 3_600_000) as i64;
        let mut undecodable = Vec::new();
        for req in requests.iter_mut().filter(|r| r.accepted) {
            let mut logs = std::mem::take(&mut req.logs);
            logs.sort_by_key(|l| {
                (
                    parse_quantity(&l["blockNumber"]),
                    parse_quantity(&l["logIndex"]),
                )
            });
            let tracked_before = self.tracked.len();
            let mut kept = Vec::new();
            let mut found = Vec::new();
            let mut bad = None;
            for log in logs {
                let address = log["address"]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if address != FACTORY && !self.tracked.contains_key(&address) {
                    continue;
                }
                match decode_log(&log, canaries) {
                    Ok(Some(Decoded::Pair(p))) => {
                        if p.token0 == WBNB || p.token1 == WBNB {
                            self.tracked.insert(p.pair.clone(), p.event_time_ms);
                            found.push(p);
                        }
                        kept.push(log);
                    }
                    Ok(Some(Decoded::Event(e))) => {
                        let created = self.tracked.get(&e.pair).copied();
                        if created.is_some_and(|c| e.event_time_ms <= c + track_ms) {
                            kept.push(log);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        bad = Some(e.to_string());
                        break;
                    }
                }
            }
            if let Some(why) = bad {
                req.accepted = false;
                req.error = Some(format!("undecodable log: {why}"));
                undecodable.push((req.from_block, req.to_block, why));
                continue;
            }
            self.fresh.extend(found);
            req.filter = format!(
                "factory={FACTORY}; tracked_pairs={tracked_before}; rule=wbnb-side pairs, {}h from creation; kept={}",
                self.cfg.track_hours,
                kept.len()
            );
            req.logs = kept;
        }
        let mut gaps = gaps;
        for (f, t, why) in undecodable {
            gaps.extend(self.gap_docs(
                f,
                t,
                &format!("undecodable log from a tracked pair: {why}"),
            ));
        }
        if let Some((_, secs)) = newest {
            let now_ms = secs as i64 * 1000;
            self.tracked
                .retain(|_, created| *created + track_ms >= now_ms);
        }

        let mut endpoints: Vec<String> = requests
            .iter()
            .filter(|r| r.accepted)
            .map(|r| r.endpoint.clone())
            .collect();
        endpoints.sort();
        endpoints.dedup();
        let gap_count = gaps.len() / 2;
        let counts = self.write_cycle(from, to, requests, gaps)?;
        for pair in self.fresh.drain(..) {
            if let Some(tx) = self.notify {
                let _ = tx.send(pair);
            }
        }
        Ok(CycleReport {
            from_block: from,
            to_block: to,
            new_pairs: counts.pairs,
            events: counts.events,
            gaps: gap_count,
            endpoints,
        })
    }

    /// Gap segments first, the `bsc-logs` segment last: only the latter moves the resume
    /// point, so a crash in between redoes the cycle instead of losing a gap.
    fn write_cycle(
        &self,
        from: u64,
        to: u64,
        requests: Vec<Request>,
        gaps: Vec<GapDoc>,
    ) -> Result<Counts> {
        let now = now_ms();
        let meta = |kind: &str, from: u64, to: u64| SegmentMeta {
            source: SOURCE.into(),
            kind: kind.into(),
            cursor_from: Cursor::new(self.clock.est(from), from),
            cursor_to: Cursor::new(self.clock.est(to), to),
            retrieved_at_ms: now,
            source_revision: Some(format!("{from}-{to}")),
        };
        let mut total = Counts::default();
        for g in &gaps {
            let bytes = serde_json::to_vec(g).map_err(parse_err)?;
            total.gaps +=
                ingest(self.store, meta(KIND_GAP, g.from_block, g.to_block), &bytes)?.gaps;
        }
        let doc = LogsDoc {
            // One address, as stored segments have it; see `normalize_entry`.
            canary: self.cfg.canary_pairs.first().cloned().unwrap_or_default(),
            from_block: from,
            to_block: to,
            requests,
        };
        let bytes = serde_json::to_vec(&doc).map_err(parse_err)?;
        let c = ingest(self.store, meta(KIND_LOGS, from, to), &bytes)?;
        total.pairs = c.pairs;
        total.events = c.events;
        Ok(total)
    }
}

/// While backfilling (far from the head) cycles are large and may be fetched concurrently.
fn is_backfill(cfg: &Config, remaining: u64) -> bool {
    remaining > cfg.cycle_blocks * 4
}

fn cycle_size(cfg: &Config, remaining: u64) -> u64 {
    if is_backfill(cfg, remaining) {
        cfg.backfill_cycle_blocks.min(remaining)
    } else {
        cfg.cycle_blocks.min(remaining)
    }
}

/// Collects up to the finalized head, then (unless `once`) keeps following it until
/// `stop` is set. Returns after finishing the cycles in progress.
pub async fn collect_bsc<H: HttpPost>(
    store: &Store,
    pool: &RpcPool<H>,
    cfg: &Config,
    opts: &Options,
    stop: &AtomicBool,
    on_cycle: &mut dyn FnMut(&CycleReport),
) -> Result<Summary> {
    collect_bsc_notify(store, pool, cfg, opts, stop, on_cycle, None).await
}

/// [`collect_bsc`] that also sends every new tracked pair to `notify` once its cycle is stored.
pub async fn collect_bsc_notify<H: HttpPost>(
    store: &Store,
    pool: &RpcPool<H>,
    cfg: &Config,
    opts: &Options,
    stop: &AtomicBool,
    on_cycle: &mut dyn FnMut(&CycleReport),
    notify: Option<&UnboundedSender<Pair>>,
) -> Result<Summary> {
    if pool.has_no_log_endpoint() {
        return Err(CollectError::Config(
            "no endpoint with topic-only eth_getLogs support".into(),
        ));
    }
    repair(store)?;
    let tracked = store
        .scan::<Pair>(Cursor::MAX)?
        .into_iter()
        .filter(|p| p.token0 == WBNB || p.token1 == WBNB)
        .map(|p| (p.pair, p.event_time_ms))
        .collect();
    let mut run = Collector {
        store,
        cfg,
        tracked,
        clock: Clock { block: 0, ms: 0 },
        fresh: Vec::new(),
        notify,
    };
    let validate = validator(cfg.canary_pairs.clone());
    let mut summary = Summary::default();
    let mut stall: Option<Stall> = None;
    let mut head_failures = 0u32;
    let mut last_probe = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if cfg.reprobe_min > 0 && last_probe.elapsed() >= Duration::from_secs(cfg.reprobe_min * 60)
        {
            pool.reprobe(&ALL_TOPICS).await;
            last_probe = Instant::now();
        }
        let head = match pool.head().await {
            Ok(h) => h,
            Err(e) if opts.once => return Err(CollectError::Http(e)),
            Err(e) => {
                tracing::warn!(error = %e, "no endpoint answered for the head; retrying");
                sleep_unless_stopped(backoff(head_failures), stop).await;
                head_failures += 1;
                continue;
            }
        };
        head_failures = 0;
        pool.set_head(head.number);
        run.clock = Clock {
            block: head.anchor_block,
            ms: head.anchor_ms,
        };
        summary.head_block = head.number;
        let depth = pool.max_depth();
        summary.depth_cap = depth;
        // Never skip forward: probed depth is only an endpoint preference when resuming.
        // An empty store keeps its first start while it waits, instead of moving with the head.
        let mut next = match next_block(store).or(summary.start_block) {
            Some(n) => n,
            None => {
                if opts.backfill_blocks > depth {
                    tracing::warn!(
                        requested = opts.backfill_blocks,
                        depth,
                        "backfill limited to the proven canary depth"
                    );
                }
                // Back far enough that a whole minimum range can be asked for at once.
                let back = opts.backfill_blocks.min(depth);
                head.number
                    .saturating_sub(back.max(cfg.canary_min_blocks.saturating_sub(1)))
            }
        };
        summary.start_block.get_or_insert(next);
        // A shorter range would be accepted without a canary, so it waits for more blocks.
        let ready = |from: u64| from + cfg.canary_min_blocks <= head.number + 1;
        let mut failed = false;
        while ready(next) && !stop.load(Ordering::Relaxed) {
            let parallel = if is_backfill(cfg, head.number - next + 1) {
                cfg.backfill_concurrency
            } else {
                1
            };
            let mut plan = Vec::new();
            let mut start = next;
            while plan.len() < parallel && ready(start) {
                let to = start + cycle_size(cfg, head.number - start + 1) - 1;
                plan.push((start, to));
                start = to + 1;
            }
            let fetched = futures_util::future::join_all(
                plan.iter()
                    .map(|&(f, t)| pool.fetch_logs(f, t, &ALL_TOPICS, &validate)),
            )
            .await;
            let mut retry = None;
            let mut trimmed = false;
            for ((f, t), outcome) in plan.into_iter().zip(fetched) {
                if !outcome.failed.is_empty() {
                    let s = match stall.take() {
                        Some(s) if s.from == f => s,
                        _ => Stall {
                            from: f,
                            since: Instant::now(),
                            attempts: 0,
                        },
                    };
                    if s.since.elapsed() < Duration::from_secs(cfg.gap_after_secs) {
                        tracing::warn!(
                            from = f,
                            to = t,
                            attempts = s.attempts + 1,
                            "range failed on every endpoint; waiting"
                        );
                        retry = Some(s);
                        break;
                    }
                }
                stall = None;
                let end = outcome.trimmed_to.unwrap_or(t);
                let report = run.process(f, end, outcome)?;
                summary.cycles += 1;
                summary.blocks += end - f + 1;
                summary.pairs += report.new_pairs;
                summary.events += report.events;
                summary.gaps += report.gaps;
                on_cycle(&report);
                next = end + 1;
                // Chunks fetched past a trimmed end would leave a hole.
                if end < t {
                    trimmed = true;
                    break;
                }
            }
            if let Some(mut s) = retry {
                s.attempts += 1;
                let attempts = s.attempts;
                stall = Some(s);
                if attempts % 3 == 0 {
                    pool.reprobe(&ALL_TOPICS).await;
                    last_probe = Instant::now();
                }
                sleep_unless_stopped(backoff(attempts - 1), stop).await;
                failed = true;
                break;
            }
            if trimmed {
                break;
            }
        }
        // A failed range is asked again against a new head, so it can grow past what failed.
        if failed {
            continue;
        }
        if opts.once {
            break;
        }
        sleep_unless_stopped(Duration::from_secs(cfg.loop_sleep_secs), stop).await;
    }
    summary.depth_reached = summary
        .start_block
        .map_or(0, |s| summary.head_block.saturating_sub(s));
    Ok(summary)
}
