//! Point-in-time token facts and a simulated buy-then-sell round trip.
//!
//! A snapshot is taken at the head only (no free endpoint serves old state). Every JSON-RPC
//! request and response goes into one raw `token-snapshot` segment first; [`derive`] turns
//! that document into the `TokenSnapshot` row, both live and on `rebuild`.
//!
//! Sellability comes from `eth_simulateV1` on a fake funded EOA: round 1 buys with
//! `sim_spend_wei`, round 2 repeats the buy and sells the received amount, both pinned to
//! the same block. Anything that is not a clear answer stays `Unknown`, never `Yes`.
//! shortcut: a token that blocks selling in the block it was bought in (anti-bot) reads as
//! `No`; revisit if the data shows many such tokens.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bot_core::{Amount, Cursor, Pair, Sellable, Table, TokenSnapshot};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use store::{SegmentMeta, Store};
use tiny_keccak::{Hasher, Keccak};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::bsc_pairs::{GapDoc, SOURCE, WBNB, ingest};
use crate::http::HttpPost;
use crate::rpc_pool::{RpcPool, parse_quantity};
use crate::{CollectError, Result};

pub const KIND_SNAPSHOT: &str = "token-snapshot";
pub const METHOD_SIM: &str = "simulate_v1";
pub const METHOD_NONE: &str = "none";
pub const ROUTER: &str = "0x10ed43c718714eb63d5aa57b78b54704e256024e";
pub const FAKE_TRADER: &str = "0x00000000000000000000000000000000000b07b0";
const DEAD: &str = "0x000000000000000000000000000000000000dead";
const ZERO: &str = "0x0000000000000000000000000000000000000000";
const NAME_CAP: usize = 64;
const BNB: u128 = 1_000_000_000_000_000_000;
const MAX_SIM_ATTEMPTS: usize = 2;

pub const SEL_NAME: &str = "06fdde03";
pub const SEL_SYMBOL: &str = "95d89b41";
pub const SEL_DECIMALS: &str = "313ce567";
pub const SEL_TOTAL_SUPPLY: &str = "18160ddd";
pub const SEL_OWNER: &str = "8da5cb5b";
pub const SEL_BALANCE_OF: &str = "70a08231";
pub const SEL_GET_RESERVES: &str = "0902f1ac";
pub const SEL_APPROVE: &str = "095ea7b3";
pub const SEL_GET_AMOUNTS_OUT: &str = "d06ca61f";
pub const SEL_BUY: &str = "b6f9de95";
pub const SEL_SELL: &str = "5c11d795";

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SnapshotConfig {
    /// BNB spent on the simulated buy, in wei.
    pub sim_spend_wei: u64,
    pub snapshot_offsets_min: Vec<u64>,
    pub snapshot_every_min: u64,
    pub snapshot_max_lag_s: u64,
    /// Seconds between the simulated buy and the delayed sell check.
    pub delayed_sell_delay_s: u64,
}

impl Default for SnapshotConfig {
    fn default() -> Self {
        Self {
            sim_spend_wei: 10_000_000_000_000_000,
            snapshot_offsets_min: vec![1, 4, 14, 59],
            snapshot_every_min: 360,
            snapshot_max_lag_s: 120,
            delayed_sell_delay_s: 300,
        }
    }
}

impl SnapshotConfig {
    pub fn validate(&self) -> Result<()> {
        if self.sim_spend_wei == 0
            || self.snapshot_every_min == 0
            || self.snapshot_max_lag_s == 0
            || self.delayed_sell_delay_s == 0
        {
            return Err(CollectError::Config(
                "sim_spend_wei, snapshot_every_min, snapshot_max_lag_s and delayed_sell_delay_s must be positive".into(),
            ));
        }
        Ok(())
    }
}

fn parse_err(what: impl std::fmt::Display) -> CollectError {
    CollectError::Parse(what.to_string())
}

pub fn keccak256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut k = Keccak::v256();
    k.update(data);
    k.finalize(&mut out);
    out
}

// ---------------------------------------------------------------- ABI

fn uint_word(n: u128) -> [u8; 32] {
    let mut w = [0u8; 32];
    w[16..].copy_from_slice(&n.to_be_bytes());
    w
}

fn addr_word(a: &str) -> [u8; 32] {
    let mut w = [0u8; 32];
    if let Ok(b) = hex::decode(a.trim_start_matches("0x"))
        && b.len() == 20
    {
        w[12..].copy_from_slice(&b);
    }
    w
}

enum Arg<'a> {
    Word([u8; 32]),
    Path(&'a [&'a str]),
}

fn call_data(selector: &str, args: &[Arg]) -> String {
    let head_len = args.len() * 32;
    let (mut head, mut tail) = (Vec::new(), Vec::new());
    for a in args {
        match a {
            Arg::Word(w) => head.extend_from_slice(w),
            Arg::Path(p) => {
                head.extend_from_slice(&uint_word((head_len + tail.len()) as u128));
                tail.extend_from_slice(&uint_word(p.len() as u128));
                for x in *p {
                    tail.extend_from_slice(&addr_word(x));
                }
            }
        }
    }
    format!("0x{selector}{}{}", hex::encode(head), hex::encode(tail))
}

fn ret_bytes(v: &Value) -> Option<Vec<u8>> {
    hex::decode(v.as_str()?.strip_prefix("0x")?).ok()
}

fn word(b: &[u8], i: usize) -> Option<[u8; 32]> {
    b.get(i * 32..(i + 1) * 32)?.try_into().ok()
}

fn small(w: &[u8; 32]) -> Option<usize> {
    if w[..28].iter().any(|&b| b != 0) {
        return None;
    }
    usize::try_from(u32::from_be_bytes([w[28], w[29], w[30], w[31]])).ok()
}

fn halves(w: &[u8; 32]) -> (u128, u128) {
    let at = |i: usize| u128::from_be_bytes(w[i..i + 16].try_into().unwrap_or([0; 16]));
    (at(0), at(16))
}

fn as_u128(w: &[u8; 32]) -> Option<u128> {
    let (hi, lo) = halves(w);
    (hi == 0).then_some(lo)
}

/// ERC-20 `string` or legacy `bytes32` return, capped and stripped of control characters.
pub fn decode_text(b: &[u8]) -> Option<String> {
    let raw = match (word(b, 0).and_then(|w| small(&w)), b.len()) {
        (Some(off), len) if len >= 64 => {
            let n = small(&word(b.get(off..)?, 0)?)?;
            b.get(off.checked_add(32)?..off.checked_add(32)?.checked_add(n)?)?
        }
        (_, 32) => b,
        _ => return None,
    };
    let text = String::from_utf8_lossy(raw);
    Some(
        text.trim_end_matches('\0')
            .chars()
            .take(NAME_CAP)
            .map(|c| if c.is_control() { '\u{fffd}' } else { c })
            .collect(),
    )
}

pub fn decode_uint(b: &[u8]) -> Option<[u8; 32]> {
    word(b, 0)
}

pub fn decode_address(b: &[u8]) -> Option<String> {
    let w = word(b, 0)?;
    w[..12]
        .iter()
        .all(|&x| x == 0)
        .then(|| format!("0x{}", hex::encode(&w[12..])))
}

/// Last element of a `uint256[]` return (the output of `getAmountsOut`).
fn decode_last_amount(b: &[u8]) -> Option<[u8; 32]> {
    let n = small(&word(b, 1)?)?;
    word(b, 1 + n.checked_sub(1)? + 1)
}

pub fn u256_decimal(w: &[u8; 32]) -> String {
    let mut n = *w;
    let mut digits = Vec::new();
    while n.iter().any(|&b| b != 0) {
        let mut rem = 0u32;
        for b in n.iter_mut() {
            let cur = rem * 256 + u32::from(*b);
            *b = (cur / 10) as u8;
            rem = cur % 10;
        }
        digits.push(b'0' + rem as u8);
    }
    if digits.is_empty() {
        digits.push(b'0');
    }
    digits.reverse();
    String::from_utf8_lossy(&digits).into_owned()
}

fn bit_len(w: &[u8; 32]) -> u32 {
    let (hi, lo) = halves(w);
    if hi > 0 {
        256 - hi.leading_zeros()
    } else {
        128 - lo.leading_zeros()
    }
}

fn shifted(w: &[u8; 32], s: u32) -> u128 {
    let (hi, lo) = halves(w);
    match s {
        0 => lo,
        1..=127 => (lo >> s) | (hi << (128 - s)),
        _ => hi >> (s - 128),
    }
}

/// `(expected - got) / expected` in basis points, 0 when `got >= expected`.
/// `None` when `expected` is zero. Both words are shifted equally first, so 256-bit
/// amounts keep a 100-bit precision instead of overflowing.
pub fn loss_bps(expected: &[u8; 32], got: &[u8; 32]) -> Option<u32> {
    if expected.iter().all(|&b| b == 0) {
        return None;
    }
    if got >= expected {
        return Some(0);
    }
    let s = bit_len(expected).saturating_sub(100);
    let (e, g) = (shifted(expected, s), shifted(got, s));
    if e == 0 {
        return None;
    }
    u32::try_from(((e - g) * 10_000 / e).min(10_000)).ok()
}

// ---------------------------------------------------------------- raw document

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Exchange {
    pub endpoint: String,
    pub label: String,
    pub request: Value,
    pub result: Option<Value>,
    pub error: Option<String>,
}

/// Everything one snapshot saw, in the order it asked.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotDoc {
    pub token: String,
    pub pair: String,
    pub token0: String,
    pub captured_at_us: i64,
    pub sim_spend_wei: u64,
    /// Missing in older documents; zero keeps their immediate-only verdict.
    #[serde(default)]
    pub delayed_sell_delay_s: u64,
    pub creator: Option<String>,
    pub exchanges: Vec<Exchange>,
}

impl SnapshotDoc {
    fn last(&self, label: &str) -> Option<&Exchange> {
        self.exchanges.iter().rev().find(|e| e.label == label)
    }

    fn result(&self, label: &str) -> Option<&Value> {
        self.last(label)?.result.as_ref()
    }

    fn ret(&self, label: &str) -> Option<Vec<u8>> {
        ret_bytes(self.result(label)?)
    }
}

struct SimCall {
    ok: bool,
    ret: Vec<u8>,
}

fn block_calls(block: &Value, want: usize) -> Option<Vec<SimCall>> {
    let calls = block["calls"].as_array().filter(|c| c.len() == want)?;
    calls
        .iter()
        .map(|c| {
            Some(SimCall {
                ok: match c["status"].as_str()? {
                    "0x1" => true,
                    "0x0" => false,
                    _ => return None,
                },
                ret: ret_bytes(&c["returnData"]).unwrap_or_default(),
            })
        })
        .collect()
}

/// `None` when the response is not a simulated block with exactly `want` calls.
fn sim_calls(result: &Value, want: usize) -> Option<(Option<u64>, Vec<SimCall>)> {
    let block = result.as_array()?.first()?;
    Some((parse_quantity(&block["number"]), block_calls(block, want)?))
}

/// Two simulated blocks: `[buy, approve]`, then `[quote_sell, sell, balance]`.
fn delayed_calls(result: &Value) -> Option<(Vec<SimCall>, Vec<SimCall>)> {
    let blocks = result.as_array().filter(|b| b.len() == 2)?;
    Some((block_calls(&blocks[0], 2)?, block_calls(&blocks[1], 3)?))
}

/// Timestamp (seconds) of the first simulated block.
pub fn sim_timestamp(result: &Value) -> Option<u64> {
    parse_quantity(&result.as_array()?.first()?["timestamp"])
}

/// Gas the simulation reports for one call of one of its blocks.
pub fn sim_gas(result: &Value, block: usize, call: usize) -> Option<u64> {
    parse_quantity(&result[block]["calls"][call]["gasUsed"])
}

/// The two reserves of a `getReserves` return, `token0`'s first.
pub fn read_reserves(ret: &Value) -> Option<([u8; 32], [u8; 32])> {
    let b = ret_bytes(ret)?;
    word(&b, 0).zip(word(&b, 1))
}

/// What the answer to [`sim_buy_params`] says.
pub enum Round1 {
    Bought {
        expected: [u8; 32],
        received: [u8; 32],
        sim_block: Option<u64>,
    },
    Reverted(&'static str),
    Malformed,
}

pub fn round1(result: &Value) -> Round1 {
    let Some((sim_block, c)) = sim_calls(result, 3) else {
        return Round1::Malformed;
    };
    if !c[0].ok {
        return Round1::Reverted("buy quote reverted");
    }
    if !c[1].ok {
        return Round1::Reverted("buy reverted");
    }
    match (
        decode_last_amount(&c[0].ret),
        c[2].ok,
        decode_uint(&c[2].ret),
    ) {
        (Some(expected), true, Some(received)) => Round1::Bought {
            expected,
            received,
            sim_block,
        },
        _ => Round1::Malformed,
    }
}

struct Verdict {
    sellable: Sellable,
    buy_tax_bps: Option<u32>,
    sell_tax_bps: Option<u32>,
    method: &'static str,
    detail: String,
}

fn judge(doc: &SnapshotDoc) -> Verdict {
    let mut v = Verdict {
        sellable: Sellable::Unknown,
        buy_tax_bps: None,
        sell_tax_bps: None,
        method: METHOD_SIM,
        detail: String::new(),
    };
    let Some(buy) = doc.last("sim_buy") else {
        v.method = METHOD_NONE;
        v.detail = "no endpoint supports eth_simulateV1".into();
        return v;
    };
    let Some(result) = &buy.result else {
        v.detail = format!("round 1 failed: {}", buy.error.as_deref().unwrap_or("?"));
        return v;
    };
    let (expected, received) = match round1(result) {
        Round1::Bought {
            expected, received, ..
        } => (expected, received),
        Round1::Reverted(why) => {
            v.detail = why.into();
            return v;
        }
        Round1::Malformed => {
            v.detail = "round 1 malformed".into();
            return v;
        }
    };
    let Some(buy_tax) = loss_bps(&expected, &received) else {
        v.detail = "buy quote is zero".into();
        return v;
    };
    v.buy_tax_bps = Some(buy_tax);
    if received.iter().all(|&b| b == 0) {
        v.sellable = Sellable::No;
        v.detail = "buy delivered no tokens".into();
        return v;
    }
    let Some((_, c)) = doc.result("sim_sell").and_then(|r| sim_calls(r, 6)) else {
        v.detail = "round 2 missing or malformed".into();
        return v;
    };
    if !c[0].ok || !c[1].ok || decode_uint(&c[1].ret) != Some(received) {
        v.detail = "round 2 buy differs from round 1".into();
        return v;
    }
    if !c[2].ok || !c[4].ok {
        v.sellable = Sellable::No;
        v.detail = if c[2].ok {
            "sell reverted"
        } else {
            "approve reverted"
        }
        .into();
        return v;
    }
    let Some(actual) = c[5].ok.then(|| decode_uint(&c[5].ret)).flatten() else {
        v.detail = "round 2 balance unreadable".into();
        return v;
    };
    if actual.iter().all(|&b| b == 0) {
        v.sellable = Sellable::No;
        v.sell_tax_bps = Some(10_000);
        v.detail = "sell returned no BNB".into();
        return v;
    }
    v.sellable = Sellable::Yes;
    v.sell_tax_bps = c[3]
        .ok
        .then(|| decode_last_amount(&c[3].ret))
        .flatten()
        .and_then(|quoted| loss_bps(&quoted, &actual));
    apply_delayed_sell(doc, &mut v);
    v
}

/// Applies the delayed-sell check after an immediate round-trip that passed. An endpoint
/// that cannot run the override leaves the immediate verdict and says so; a delayed revert
/// vetoes sellability and a higher delayed tax becomes the worst sell tax.
fn apply_delayed_sell(doc: &SnapshotDoc, v: &mut Verdict) {
    if doc.delayed_sell_delay_s == 0 && doc.last("sim_delayed_sell").is_none() {
        return;
    }
    let Some(ex) = doc.last("sim_delayed_sell") else {
        return;
    };
    match ex
        .result
        .as_ref()
        .map_or(DelayedSell::Unsupported, read_delayed_sell)
    {
        DelayedSell::Unsupported => v.detail = "delayed sell unsupported".into(),
        DelayedSell::Reverted => {
            v.sellable = Sellable::No;
            v.detail = "delayed sell reverted".into();
        }
        DelayedSell::NoProceeds => {
            v.sellable = Sellable::No;
            v.sell_tax_bps = Some(10_000);
            v.detail = "delayed sell returned no BNB".into();
        }
        DelayedSell::Sold { tax_bps } => {
            if let Some(tax) = tax_bps {
                v.sell_tax_bps = Some(v.sell_tax_bps.map_or(tax, |cur| cur.max(tax)));
            }
        }
    }
}

/// What the answer to [`sim_delayed_sell_params`] says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelayedSell {
    /// The node did not run the two blocks as asked: nothing is known.
    Unsupported,
    Reverted,
    NoProceeds,
    /// `tax_bps` is `None` when the sell could not be quoted on the same state.
    Sold {
        tax_bps: Option<u32>,
    },
}

pub fn read_delayed_sell(result: &Value) -> DelayedSell {
    let Some((setup, sell)) = delayed_calls(result) else {
        return DelayedSell::Unsupported;
    };
    if !setup[0].ok {
        return DelayedSell::Unsupported;
    }
    if !setup[1].ok || !sell[1].ok {
        return DelayedSell::Reverted;
    }
    let Some(actual) = decode_uint(&sell[2].ret) else {
        return DelayedSell::Unsupported;
    };
    if actual.iter().all(|&b| b == 0) {
        return DelayedSell::NoProceeds;
    }
    let quoted = sell[0]
        .ok
        .then(|| decode_last_amount(&sell[0].ret))
        .flatten();
    DelayedSell::Sold {
        tax_bps: quoted.as_ref().and_then(|q| loss_bps(q, &actual)),
    }
}

/// Derives the row from the raw document; the same document always gives the same row.
pub fn derive(doc: &SnapshotDoc) -> Result<TokenSnapshot> {
    let missing = |what: &str| parse_err(format!("snapshot without {what}"));
    let block_number = doc
        .result("head")
        .and_then(parse_quantity)
        .ok_or_else(|| missing("head block"))?;
    let code = doc.ret("code").ok_or_else(|| missing("bytecode"))?;
    let reserves = doc.ret("reserves").ok_or_else(|| missing("reserves"))?;
    let (r0, r1) = word(&reserves, 0)
        .zip(word(&reserves, 1))
        .ok_or_else(|| missing("reserves"))?;
    let (token_side, quote_side) = if doc.token == doc.token0 {
        (r0, r1)
    } else {
        (r1, r0)
    };
    let amount = |w: &[u8; 32]| Amount::from_be_bytes32(w).map_err(parse_err);
    let text = |label: &str| doc.ret(label).and_then(|b| decode_text(&b));
    let uint = |label: &str| doc.ret(label).and_then(|b| decode_uint(&b));
    let lp_burned_share_bps = uint("lp_supply")
        .zip(uint("lp_dead"))
        .zip(uint("lp_zero"))
        .and_then(|((total, dead), zero)| {
            let (total, burned) = (as_u128(&total)?, as_u128(&dead)? + as_u128(&zero)?);
            (total > 0).then(|| u32::try_from((burned * 10_000 / total).min(10_000)).ok())?
        });
    let v = judge(doc);
    let at_us = doc.captured_at_us;
    Ok(TokenSnapshot {
        token: doc.token.clone(),
        pair: doc.pair.clone(),
        block_number,
        bytecode_hash: format!("0x{}", hex::encode(keccak256(&code))),
        name: text("name").unwrap_or_default(),
        symbol: text("symbol").unwrap_or_default(),
        decimals: uint("decimals")
            .and_then(|w| as_u128(&w))
            .and_then(|d| u8::try_from(d).ok()),
        total_supply: uint("total_supply").map(|w| u256_decimal(&w)),
        owner: doc.ret("owner").and_then(|b| decode_address(&b)),
        creator: doc.creator.clone(),
        reserve_token: amount(&token_side)?,
        reserve_quote: amount(&quote_side)?,
        lp_burned_share_bps,
        sellable: v.sellable,
        buy_tax_bps: v.buy_tax_bps,
        sell_tax_bps: v.sell_tax_bps,
        method: v.method.to_owned(),
        event_time_ms: at_us.div_euclid(1000),
        available_at_ms: at_us.div_euclid(1000),
        seq: u64::try_from(at_us).map_err(|_| parse_err("negative capture time"))?,
    })
}

/// Rebuild entry point for a `token-snapshot` segment.
pub fn normalize(bytes: &[u8]) -> Result<TokenSnapshot> {
    derive(&serde_json::from_slice(bytes).map_err(parse_err)?)
}

// ---------------------------------------------------------------- schedule

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub offset_ms: i64,
    pub early: bool,
}

/// The snapshot times of one pair, relative to its creation.
#[derive(Debug, Clone)]
pub struct Schedule {
    pub slots: Vec<Slot>,
    max_lag_ms: i64,
}

impl Schedule {
    pub fn new(cfg: &SnapshotConfig, track_hours: u64) -> Self {
        let window = track_hours as i64 * 3_600_000;
        let mut offsets = cfg.snapshot_offsets_min.clone();
        offsets.sort_unstable();
        offsets.dedup();
        let mut slots: Vec<Slot> = offsets
            .iter()
            .map(|m| Slot {
                offset_ms: *m as i64 * 60_000,
                early: true,
            })
            .filter(|s| s.offset_ms <= window)
            .collect();
        let last = slots.last().map_or(0, |s| s.offset_ms);
        let every = cfg.snapshot_every_min as i64 * 60_000;
        let mut t = every;
        while t <= window {
            if t > last {
                slots.push(Slot {
                    offset_ms: t,
                    early: false,
                });
            }
            t += every;
        }
        Self {
            slots,
            max_lag_ms: cfg.snapshot_max_lag_s as i64 * 1000,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Job {
    pub pair: Pair,
    pub slot: usize,
    pub due_ms: i64,
    pub early: bool,
}

struct Tracked {
    pair: Pair,
    next: usize,
}

/// Which snapshot of which pair is due. Stale slots are dropped and counted, never taken late.
pub struct Tracker {
    schedule: Schedule,
    pairs: HashMap<String, Tracked>,
    /// Slots already past when the pair was first seen (backfill or restart).
    pub skipped_passed: u64,
    /// Slots dropped because a backlog held them longer than `snapshot_max_lag_s`.
    pub dropped_lag: u64,
}

impl Tracker {
    pub fn new(schedule: Schedule) -> Self {
        Self {
            schedule,
            pairs: HashMap::new(),
            skipped_passed: 0,
            dropped_lag: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.pairs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    fn due_ms(&self, pair: &Pair, slot: usize) -> i64 {
        pair.event_time_ms + self.schedule.slots[slot].offset_ms
    }

    /// `last_taken_ms`: capture time of the newest stored snapshot of this pair, if any.
    pub fn register(&mut self, pair: Pair, last_taken_ms: Option<i64>, now_ms: i64) {
        if self.pairs.contains_key(&pair.pair) {
            return;
        }
        let mut next = 0;
        while next < self.schedule.slots.len() {
            let due = self.due_ms(&pair, next);
            if last_taken_ms.is_some_and(|t| due <= t) {
                next += 1;
            } else if due + self.schedule.max_lag_ms < now_ms {
                self.skipped_passed += 1;
                next += 1;
            } else {
                break;
            }
        }
        if next < self.schedule.slots.len() {
            self.pairs.insert(pair.pair.clone(), Tracked { pair, next });
        }
    }

    /// The most urgent due job: early offsets before periodic ones, then the oldest due.
    pub fn next_job(&mut self, now_ms: i64) -> Option<Job> {
        let lag = self.schedule.max_lag_ms;
        let mut dropped = 0;
        let mut best: Option<Job> = None;
        let schedule = &self.schedule;
        self.pairs.retain(|_, t| {
            while let Some(slot) = schedule.slots.get(t.next) {
                let due = t.pair.event_time_ms + slot.offset_ms;
                if due + lag < now_ms {
                    dropped += 1;
                    tracing::warn!(pair = %t.pair.pair, slot = t.next, "snapshot dropped: backlog over the lag limit");
                    t.next += 1;
                    continue;
                }
                if due <= now_ms {
                    let job = Job {
                        pair: t.pair.clone(),
                        slot: t.next,
                        due_ms: due,
                        early: slot.early,
                    };
                    let better = best
                        .as_ref()
                        .is_none_or(|b| (!job.early, job.due_ms) < (!b.early, b.due_ms));
                    if better {
                        best = Some(job);
                    }
                }
                break;
            }
            t.next < schedule.slots.len()
        });
        self.dropped_lag += dropped;
        best
    }

    pub fn complete(&mut self, job: &Job) {
        if let Some(t) = self.pairs.get_mut(&job.pair.pair)
            && t.next == job.slot
        {
            t.next += 1;
            if t.next >= self.schedule.slots.len() {
                self.pairs.remove(&job.pair.pair);
            }
        }
    }
}

// ---------------------------------------------------------------- capture

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caps {
    pub url: String,
    pub batch: bool,
    pub simulate: bool,
}

#[derive(Debug)]
pub enum Taken {
    Row(Box<TokenSnapshot>),
    /// No row could be built; a gap was recorded with this reason.
    Failed(String),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SnapshotSummary {
    pub taken: u64,
    pub failed: u64,
    pub skipped_passed: u64,
    pub dropped_lag: u64,
    pub yes: u64,
    pub no: u64,
    pub unknown: u64,
    pub requests: u64,
}

fn wall_clock_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as i64)
}

/// A node error that is the chain's answer (the call reverted), not a failure of the node.
pub fn is_revert(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    ["revert", "invalid opcode", "out of gas"]
        .iter()
        .any(|k| m.contains(k))
}

type Clock<'a> = Box<dyn Fn() -> i64 + 'a>;
type Item = (&'static str, &'static str, Value);

pub struct Snapshotter<'a, H> {
    store: &'a Store,
    pool: &'a RpcPool<H>,
    cfg: &'a SnapshotConfig,
    caps: Vec<Caps>,
    turn: usize,
    creators: HashMap<String, String>,
    clock: Clock<'a>,
    pub requests: u64,
}

impl<'a, H: HttpPost> Snapshotter<'a, H> {
    /// Probes every state endpoint for batch and `eth_simulateV1` support.
    pub async fn new(
        store: &'a Store,
        pool: &'a RpcPool<H>,
        cfg: &'a SnapshotConfig,
    ) -> Result<Self> {
        let mut caps = Vec::new();
        for url in pool.state_endpoints() {
            let batch = pool
                .batch_on(
                    &url,
                    &[("eth_chainId", json!([])), ("eth_blockNumber", json!([]))],
                )
                .await
                .is_ok_and(|items| items.iter().all(|r| r.is_ok()));
            let simulate = pool
                .call_on(&url, "eth_simulateV1", probe_params())
                .await
                .ok()
                .and_then(|r| sim_calls(&r, 1))
                .is_some_and(|(_, c)| decode_uint(&c[0].ret).and_then(|w| as_u128(&w)) == Some(42));
            tracing::info!(%url, batch, simulate, "state endpoint capabilities");
            caps.push(Caps {
                url,
                batch,
                simulate,
            });
        }
        if caps.is_empty() {
            return Err(CollectError::Config(
                "no state endpoint for snapshots".into(),
            ));
        }
        Ok(Self {
            store,
            pool,
            cfg,
            caps,
            turn: 0,
            creators: HashMap::new(),
            clock: Box::new(wall_clock_us),
            requests: 0,
        })
    }

    pub fn caps(&self) -> &[Caps] {
        &self.caps
    }

    /// Capture time source in microseconds; tests inject a deterministic one.
    pub fn with_clock(mut self, clock: impl Fn() -> i64 + 'a) -> Self {
        self.clock = Box::new(clock);
        self
    }

    pub fn remember_creator(&mut self, pair: &str, creator: &str) {
        self.creators.insert(pair.to_owned(), creator.to_owned());
    }

    fn rotation(&self, only_simulate: bool) -> Vec<usize> {
        let n = self.caps.len();
        (0..n)
            .map(|i| (self.turn + i) % n)
            .filter(|&i| !only_simulate || self.caps[i].simulate)
            .collect()
    }

    fn fact_items(&self, pair: &Pair, token: &str, creator_known: bool) -> Vec<Item> {
        let at = |to: &str, data: String| json!([{"to": to, "data": data}, "latest"]);
        let plain = |sel: &str| format!("0x{sel}");
        let balance = |holder: &str| call_data(SEL_BALANCE_OF, &[Arg::Word(addr_word(holder))]);
        let mut items: Vec<Item> = vec![
            ("head", "eth_blockNumber", json!([])),
            ("code", "eth_getCode", json!([token, "latest"])),
            ("name", "eth_call", at(token, plain(SEL_NAME))),
            ("symbol", "eth_call", at(token, plain(SEL_SYMBOL))),
            ("decimals", "eth_call", at(token, plain(SEL_DECIMALS))),
            (
                "total_supply",
                "eth_call",
                at(token, plain(SEL_TOTAL_SUPPLY)),
            ),
            ("owner", "eth_call", at(token, plain(SEL_OWNER))),
            (
                "reserves",
                "eth_call",
                at(&pair.pair, plain(SEL_GET_RESERVES)),
            ),
            (
                "lp_supply",
                "eth_call",
                at(&pair.pair, plain(SEL_TOTAL_SUPPLY)),
            ),
            ("lp_dead", "eth_call", at(&pair.pair, balance(DEAD))),
            ("lp_zero", "eth_call", at(&pair.pair, balance(ZERO))),
        ];
        if !creator_known {
            items.push((
                "creator_tx",
                "eth_getTransactionByHash",
                json!([pair.tx_hash]),
            ));
        }
        items
    }

    async fn batch(
        &mut self,
        url: &str,
        batch: bool,
        items: &[Item],
    ) -> std::result::Result<Vec<std::result::Result<Value, String>>, String> {
        if batch {
            self.requests += 1;
            let calls: Vec<(&str, Value)> = items.iter().map(|(_, m, p)| (*m, p.clone())).collect();
            return self.pool.batch_on(url, &calls).await;
        }
        let mut out = Vec::new();
        for (_, m, p) in items {
            self.requests += 1;
            out.push(self.pool.call_on(url, m, p.clone()).await);
        }
        Ok(out)
    }

    /// One endpoint's answers to every fact request; `Err` when it failed at anything but a
    /// contract revert.
    async fn facts(
        &mut self,
        idx: usize,
        items: &[Item],
    ) -> std::result::Result<Vec<Exchange>, String> {
        let (url, batch) = (self.caps[idx].url.clone(), self.caps[idx].batch);
        let answers = self.batch(&url, batch, items).await?;
        items
            .iter()
            .zip(answers)
            .map(|((label, method, params), answer)| {
                if let Err(msg) = &answer
                    && !is_revert(msg)
                {
                    return Err(format!("{label}: {msg}"));
                }
                let (result, error) = match answer {
                    Ok(v) => (Some(v), None),
                    Err(e) => (None, Some(e)),
                };
                Ok(Exchange {
                    endpoint: url.clone(),
                    label: (*label).to_owned(),
                    request: json!({"method": method, "params": params}),
                    result,
                    error,
                })
            })
            .collect()
    }

    async fn simulate(
        &mut self,
        url: &str,
        label: &str,
        params: Value,
        out: &mut Vec<Exchange>,
    ) -> Option<Value> {
        self.requests += 1;
        let answer = self
            .pool
            .call_on(url, "eth_simulateV1", params.clone())
            .await;
        let (result, error) = match answer {
            Ok(v) => (Some(v), None),
            Err(e) => (None, Some(e)),
        };
        out.push(Exchange {
            endpoint: url.to_owned(),
            label: label.to_owned(),
            request: json!({"method": "eth_simulateV1", "params": params}),
            result: result.clone(),
            error,
        });
        result
    }

    /// Round 1 and 2 on the first simulate endpoint that answers both well-formed.
    async fn sellability(&mut self, token: &str, out: &mut Vec<Exchange>) {
        let spend = u128::from(self.cfg.sim_spend_wei);
        for idx in self
            .rotation(true)
            .into_iter()
            .take(MAX_SIM_ATTEMPTS)
            .collect::<Vec<_>>()
        {
            let url = self.caps[idx].url.clone();
            let params = sim_buy_params(token, spend, "latest");
            let Some(r1) = self.simulate(&url, "sim_buy", params, out).await else {
                continue;
            };
            let (received, sim_block) = match round1(&r1) {
                Round1::Malformed => continue,
                Round1::Reverted(_) => return,
                Round1::Bought {
                    received,
                    sim_block,
                    ..
                } => (received, sim_block),
            };
            // The simulated block is head + 1; pinning round 2 to the head keeps both rounds
            // on the same state.
            let tag = sim_block.map_or_else(
                || "latest".to_owned(),
                |b| format!("{:#x}", b.saturating_sub(1)),
            );
            let calls = [
                buy(token, spend),
                balance_of(token, FAKE_TRADER),
                call(
                    token,
                    call_data(
                        SEL_APPROVE,
                        &[Arg::Word(addr_word(ROUTER)), Arg::Word(received)],
                    ),
                ),
                quote_sell(token, received),
                sell(token, received),
                balance_of(WBNB, FAKE_TRADER),
            ];
            let params = sim_params(&calls, &tag, spend);
            let Some(r2) = self.simulate(&url, "sim_sell", params, out).await else {
                continue;
            };
            let Some((_, calls)) = sim_calls(&r2, 6) else {
                continue;
            };
            let immediate_ok = calls[0].ok
                && calls[1].ok
                && decode_uint(&calls[1].ret) == Some(received)
                && calls[2].ok
                && calls[4].ok
                && decode_uint(&calls[5].ret).is_some_and(|b| b.iter().any(|x| *x != 0));
            if immediate_ok {
                self.delayed_sell(&url, token, received, &tag, spend, &r1, out)
                    .await;
            }
            return;
        }
    }

    /// After a passing immediate round trip, buys in one simulated block and sells in the
    /// next one with its timestamp moved forward by `delayed_sell_delay_s`.
    #[allow(clippy::too_many_arguments)]
    async fn delayed_sell(
        &mut self,
        url: &str,
        token: &str,
        received: [u8; 32],
        tag: &str,
        spend: u128,
        r1: &Value,
        out: &mut Vec<Exchange>,
    ) {
        let Some(ts) = sim_timestamp(r1) else {
            out.push(Exchange {
                endpoint: url.to_owned(),
                label: "sim_delayed_sell".into(),
                request: json!(null),
                result: None,
                error: Some("simulated block has no timestamp".into()),
            });
            return;
        };
        let time = ts.saturating_add(self.cfg.delayed_sell_delay_s);
        let params = sim_delayed_sell_params(token, received, spend, tag, time);
        self.simulate(url, "sim_delayed_sell", params, out).await;
    }

    /// Takes one snapshot of `pair` (WBNB side), writes its raw segment and row. A snapshot
    /// no endpoint could serve is recorded as a gap instead.
    pub async fn take(&mut self, pair: &Pair) -> Result<Taken> {
        let token = if pair.token0 == WBNB {
            pair.token1.clone()
        } else {
            pair.token0.clone()
        };
        let creator_known = self.creators.contains_key(&pair.pair);
        let items = self.fact_items(pair, &token, creator_known);
        let mut doc = SnapshotDoc {
            token: token.clone(),
            pair: pair.pair.clone(),
            token0: pair.token0.clone(),
            captured_at_us: 0,
            sim_spend_wei: self.cfg.sim_spend_wei,
            delayed_sell_delay_s: self.cfg.delayed_sell_delay_s,
            creator: self.creators.get(&pair.pair).cloned(),
            exchanges: Vec::new(),
        };
        let mut notes = Vec::new();
        let mut served = false;
        for idx in self.rotation(false) {
            match self.facts(idx, &items).await {
                Ok(exchanges) => {
                    doc.exchanges = exchanges;
                    let creator = doc
                        .result("creator_tx")
                        .and_then(|t| t["from"].as_str())
                        .map(str::to_ascii_lowercase);
                    if creator.is_some() {
                        doc.creator = creator;
                    }
                    match derive(&doc) {
                        Ok(_) => {
                            served = true;
                            break;
                        }
                        Err(e) => notes.push(format!("{}: {e}", self.caps[idx].url)),
                    }
                }
                Err(e) => notes.push(format!("{}: {e}", self.caps[idx].url)),
            }
        }
        self.turn += 1;
        if !served {
            let why = format!(
                "no state endpoint served the snapshot: {}",
                notes.join("; ")
            );
            self.record_gap(pair, &why)?;
            return Ok(Taken::Failed(why));
        }
        let mut sims = Vec::new();
        self.sellability(&token, &mut sims).await;
        doc.exchanges.extend(sims);
        doc.captured_at_us = (self.clock)();
        let row = derive(&doc)?;
        let bytes = serde_json::to_vec(&doc).map_err(parse_err)?;
        if let Some(c) = &doc.creator {
            self.creators.insert(pair.pair.clone(), c.clone());
        }
        let cursor = Cursor::new(row.available_at_ms, row.seq);
        let meta = SegmentMeta {
            source: SOURCE.into(),
            kind: KIND_SNAPSHOT.into(),
            cursor_from: cursor,
            cursor_to: cursor,
            retrieved_at_ms: row.available_at_ms,
            source_revision: Some(pair.pair.clone()),
        };
        if ingest(self.store, meta, &bytes)?.snapshots == 0 {
            tracing::warn!(token = %row.token, block = row.block_number, "snapshot row already stored");
        }
        tracing::info!(
            token = %row.token, block = row.block_number, sellable = row.sellable.as_str(),
            buy_tax_bps = ?row.buy_tax_bps, sell_tax_bps = ?row.sell_tax_bps,
            lp_burned_bps = ?row.lp_burned_share_bps, detail = %judge(&doc).detail, "token snapshot"
        );
        Ok(Taken::Row(Box::new(row)))
    }

    fn record_gap(&self, pair: &Pair, why: &str) -> Result<()> {
        let now_ms = (self.clock)().div_euclid(1000);
        let gap = GapDoc {
            table: Table::TokenSnapshots.as_str().into(),
            from_block: pair.block_number,
            to_block: pair.block_number,
            from_ms: now_ms,
            to_ms: now_ms,
            reason: format!("snapshot of pair {} failed: {why}", pair.pair),
        };
        let cursor = Cursor::new(now_ms, pair.block_number);
        let meta = SegmentMeta {
            source: SOURCE.into(),
            kind: crate::bsc_pairs::KIND_GAP.into(),
            cursor_from: cursor,
            cursor_to: cursor,
            retrieved_at_ms: now_ms,
            source_revision: Some(pair.pair.clone()),
        };
        ingest(
            self.store,
            meta,
            &serde_json::to_vec(&gap).map_err(parse_err)?,
        )?;
        tracing::warn!(pair = %pair.pair, %why, "token snapshot failed");
        Ok(())
    }
}

fn probe_params() -> Value {
    let probe = "0x000000000000000000000000000000000000c0de";
    let mut overrides = Map::new();
    overrides.insert(probe.into(), json!({"code": "0x602a60005260206000f3"}));
    json!([{"blockStateCalls": [{"stateOverrides": overrides, "calls": [{"to": probe, "data": "0x"}]}]}, "latest"])
}

fn call(to: &str, data: String) -> Value {
    json!({"from": FAKE_TRADER, "to": to, "data": data})
}

fn balance_of(token: &str, holder: &str) -> Value {
    call(
        token,
        call_data(SEL_BALANCE_OF, &[Arg::Word(addr_word(holder))]),
    )
}

const DEADLINE: u128 = u64::MAX as u128;

/// The router quote of a buy of `spend` wei, as an `eth_call` object.
pub fn quote_buy(token: &str, spend: u128) -> Value {
    call(
        ROUTER,
        call_data(
            SEL_GET_AMOUNTS_OUT,
            &[Arg::Word(uint_word(spend)), Arg::Path(&[WBNB, token])],
        ),
    )
}

fn buy(token: &str, spend: u128) -> Value {
    let mut c = call(
        ROUTER,
        call_data(
            SEL_BUY,
            &[
                Arg::Word(uint_word(0)),
                Arg::Path(&[WBNB, token]),
                Arg::Word(addr_word(FAKE_TRADER)),
                Arg::Word(uint_word(DEADLINE)),
            ],
        ),
    );
    c["value"] = json!(format!("{spend:#x}"));
    c
}

/// The router quote of a sell of `amount` tokens, as an `eth_call` object.
pub fn quote_sell(token: &str, amount: [u8; 32]) -> Value {
    call(
        ROUTER,
        call_data(
            SEL_GET_AMOUNTS_OUT,
            &[Arg::Word(amount), Arg::Path(&[token, WBNB])],
        ),
    )
}

fn sell(token: &str, amount: [u8; 32]) -> Value {
    call(
        ROUTER,
        call_data(
            SEL_SELL,
            &[
                Arg::Word(amount),
                Arg::Word(uint_word(0)),
                Arg::Path(&[token, WBNB]),
                Arg::Word(addr_word(FAKE_TRADER)),
                Arg::Word(uint_word(DEADLINE)),
            ],
        ),
    )
}

fn sim_params(calls: &[Value], tag: &str, spend: u128) -> Value {
    let mut overrides = Map::new();
    overrides.insert(
        FAKE_TRADER.into(),
        json!({"balance": format!("{:#x}", BNB + spend)}),
    );
    json!([{"blockStateCalls": [{"stateOverrides": overrides, "calls": calls}]}, tag])
}

fn sim_params_delayed(setup: &[Value], sell: &[Value], tag: &str, spend: u128, time: u64) -> Value {
    let mut overrides = Map::new();
    overrides.insert(
        FAKE_TRADER.into(),
        json!({"balance": format!("{:#x}", BNB + spend)}),
    );
    json!([{
        "blockStateCalls": [
            {"stateOverrides": overrides, "calls": setup},
            {"blockOverrides": {"time": format!("{time:#x}")}, "calls": sell},
        ]
    }, tag])
}

/// `eth_simulateV1` parameters of a buy of `spend` wei of `token` by a funded fake account
/// on the state of `tag`: `[quote, buy, balance]`, read by [`round1`].
pub fn sim_buy_params(token: &str, spend: u128, tag: &str) -> Value {
    let calls = [
        quote_buy(token, spend),
        buy(token, spend),
        balance_of(token, FAKE_TRADER),
    ];
    sim_params(&calls, tag, spend)
}

/// A buy of `spend` wei and, one simulated block later with its timestamp at `time`, the
/// sell of the `received` tokens: a token that only refuses a sell right after its buy
/// (cooldown) is not mistaken for one that never lets go. Read by [`read_delayed_sell`].
pub fn sim_delayed_sell_params(
    token: &str,
    received: [u8; 32],
    spend: u128,
    tag: &str,
    time: u64,
) -> Value {
    let approve = call(
        token,
        call_data(
            SEL_APPROVE,
            &[Arg::Word(addr_word(ROUTER)), Arg::Word(received)],
        ),
    );
    let setup = [buy(token, spend), approve];
    let sell_calls = [
        quote_sell(token, received),
        sell(token, received),
        balance_of(WBNB, FAKE_TRADER),
    ];
    sim_params_delayed(&setup, &sell_calls, tag, spend, time)
}

// ---------------------------------------------------------------- run loop

fn now_ms() -> i64 {
    wall_clock_us().div_euclid(1000)
}

/// Takes snapshots for every tracked pair until `stop`: pairs already in the store are
/// registered first, new ones arrive on `new_pairs`.
pub async fn run_snapshots<H: HttpPost>(
    store: &Store,
    pool: &RpcPool<H>,
    cfg: &crate::bsc_pairs::Config,
    new_pairs: &mut UnboundedReceiver<Pair>,
    stop: &AtomicBool,
) -> Result<SnapshotSummary> {
    let mut snap = Snapshotter::new(store, pool, &cfg.snapshots).await?;
    if !snap.caps().iter().any(|c| c.simulate) {
        tracing::warn!("no state endpoint supports eth_simulateV1: sellability stays unknown");
    }
    let mut tracker = Tracker::new(Schedule::new(&cfg.snapshots, cfg.track_hours));
    let mut last_taken: HashMap<String, i64> = HashMap::new();
    // Only snapshots taken within the lag window can change which slot is still due;
    // older rows are skipped as passed anyway. Reading only those date partitions keeps
    // startup from scanning the whole snapshot table (tens of GB and millions of parts)
    // synchronously, which used to block the collector beside it for many minutes.
    let now = now_ms();
    let lag_ms = i64::try_from(cfg.snapshots.snapshot_max_lag_s)
        .unwrap_or(i64::MAX)
        .saturating_mul(1000);
    let cutoff = now.saturating_sub(lag_ms.saturating_add(60_000));
    for row in store.scan_range::<TokenSnapshot>(Cursor::end_of(cutoff), Cursor::MAX)? {
        if let Some(c) = &row.creator {
            snap.remember_creator(&row.pair, c);
        }
        let t = last_taken.entry(row.pair).or_insert(i64::MIN);
        *t = (*t).max(row.available_at_ms);
    }
    let window_ms = cfg.track_hours as i64 * 3_600_000;
    // Only tracked pairs from the creation window can be scheduled. Bounding this scan as
    // well keeps startup from reading every historical pair partition.
    let window_start = now.saturating_sub(window_ms).saturating_sub(1000);
    for pair in store.scan_range::<Pair>(Cursor::end_of(window_start), Cursor::MAX)? {
        if (pair.token0 == WBNB || pair.token1 == WBNB) && pair.event_time_ms + window_ms >= now {
            let taken = last_taken.get(&pair.pair).copied();
            tracker.register(pair, taken, now);
        }
    }
    let mut summary = SnapshotSummary::default();
    while !stop.load(Ordering::Relaxed) {
        while let Ok(pair) = new_pairs.try_recv() {
            tracker.register(pair, None, now_ms());
        }
        let Some(job) = tracker.next_job(now_ms()) else {
            tokio::time::sleep(Duration::from_millis(500)).await;
            continue;
        };
        match snap.take(&job.pair).await? {
            Taken::Row(row) => {
                summary.taken += 1;
                match row.sellable {
                    Sellable::Yes => summary.yes += 1,
                    Sellable::No => summary.no += 1,
                    Sellable::Unknown => summary.unknown += 1,
                }
            }
            Taken::Failed(_) => summary.failed += 1,
        }
        tracker.complete(&job);
    }
    summary.skipped_passed = tracker.skipped_passed;
    summary.dropped_lag = tracker.dropped_lag;
    summary.requests = snap.requests;
    Ok(summary)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const SPEND: u128 = 10_000_000_000_000_000;
    const EXPECTED: u128 = 1_000_000_000_000;
    const QUOTE: u128 = 9_000_000_000_000_000;

    fn word(n: u128) -> String {
        format!("0x{}", hex::encode(uint_word(n)))
    }

    fn amounts(a: u128, b: u128) -> String {
        format!(
            "0x{}{}{}{}",
            hex::encode(uint_word(32)),
            hex::encode(uint_word(2)),
            hex::encode(uint_word(a)),
            hex::encode(uint_word(b))
        )
    }

    fn call(ok: bool, ret: &str) -> Value {
        json!({"status": if ok {"0x1"} else {"0x0"}, "returnData": ret})
    }

    fn block(number: &str, timestamp: &str, calls: Vec<Value>) -> Value {
        json!({"number": number, "timestamp": timestamp, "calls": calls})
    }

    fn verdict_doc(delayed: Option<Vec<Value>>) -> SnapshotDoc {
        let received = EXPECTED * 95 / 100;
        let actual = QUOTE * 90 / 100;
        let buy = Value::Array(vec![block(
            "0x65",
            "0x6b29723b",
            vec![
                call(true, &amounts(SPEND, EXPECTED)),
                call(true, "0x"),
                call(true, &word(received)),
            ],
        )]);
        let sell = Value::Array(vec![block(
            "0x65",
            "0x6b29723b",
            vec![
                call(true, "0x"),
                call(true, &word(received)),
                call(true, "0x"),
                call(true, &amounts(received, QUOTE)),
                call(true, "0x"),
                call(true, &word(actual)),
            ],
        )]);
        let mut exchanges = vec![
            Exchange {
                endpoint: "https://s.test".into(),
                label: "sim_buy".into(),
                request: json!(null),
                result: Some(buy),
                error: None,
            },
            Exchange {
                endpoint: "https://s.test".into(),
                label: "sim_sell".into(),
                request: json!(null),
                result: Some(sell),
                error: None,
            },
        ];
        if let Some(blocks) = delayed {
            exchanges.push(Exchange {
                endpoint: "https://s.test".into(),
                label: "sim_delayed_sell".into(),
                request: json!(null),
                result: Some(Value::Array(blocks)),
                error: None,
            });
        }
        SnapshotDoc {
            token: "0x1111111111111111111111111111111111111111".into(),
            pair: "0x2222222222222222222222222222222222222222".into(),
            token0: "0x1111111111111111111111111111111111111111".into(),
            captured_at_us: 0,
            sim_spend_wei: SPEND as u64,
            delayed_sell_delay_s: 300,
            creator: None,
            exchanges,
        }
    }

    fn delayed_blocks(sell_ok: bool) -> Vec<Value> {
        let received = EXPECTED * 95 / 100;
        let actual = QUOTE * 90 / 100;
        vec![
            block(
                "0x65",
                "0x6b29723b",
                vec![call(true, "0x"), call(true, "0x")],
            ),
            block(
                "0x66",
                "0x6b297e67",
                vec![
                    call(true, &amounts(received, QUOTE)),
                    call(sell_ok, "0x"),
                    call(true, &word(actual)),
                ],
            ),
        ]
    }

    #[test]
    fn delayed_revert_and_unsupported_details_are_honest() {
        let reverted = judge(&verdict_doc(Some(delayed_blocks(false))));
        assert_eq!(reverted.sellable, Sellable::No);
        assert_eq!(reverted.detail, "delayed sell reverted");

        let mut doc = verdict_doc(None);
        doc.exchanges.push(Exchange {
            endpoint: "https://s.test".into(),
            label: "sim_delayed_sell".into(),
            request: json!(null),
            result: None,
            error: Some("blockOverrides are not supported".into()),
        });
        let unsupported = judge(&doc);
        assert_eq!(unsupported.sellable, Sellable::Yes);
        assert_eq!(unsupported.detail, "delayed sell unsupported");
        assert_eq!(unsupported.sell_tax_bps, Some(1000));

        let normal = judge(&verdict_doc(Some(delayed_blocks(true))));
        assert_eq!(normal.sellable, Sellable::Yes);
        assert_eq!(normal.detail, "");
        assert_eq!(normal.sell_tax_bps, Some(1000));

        // A legacy raw document has no delayed-sell field or exchange.
        let old = serde_json::to_value(verdict_doc(None)).unwrap();
        let mut old = old;
        old.as_object_mut().unwrap().remove("delayed_sell_delay_s");
        let old: SnapshotDoc = serde_json::from_value(old).unwrap();
        assert_eq!(old.delayed_sell_delay_s, 0);
        let legacy = judge(&old);
        assert_eq!(legacy.sellable, Sellable::Yes);
        assert_eq!(legacy.detail, "");
        assert_eq!(legacy.sell_tax_bps, Some(1000));
    }
}
