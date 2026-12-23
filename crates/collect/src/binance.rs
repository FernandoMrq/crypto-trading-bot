//! Binance Spot klines from `data.binance.vision` archives, with the public REST
//! endpoint filling only the tail archives do not cover yet.
//!
//! Archive and REST rows for the same bar are both kept (`KlineSource::Archive`
//! and `KlineSource::Rest` are part of the row key); preferring the archive
//! version at read time belongs to a later plan, not to this collector.
//!
//! Time ranges are half-open `[from_ms, to_ms)`, in milliseconds.
//!
//! The run shares a task with the chain follower, so storing a segment parses it on a
//! blocking thread and yields after each day of bars.

use std::collections::HashSet;
use std::io::Read;

use bot_core::{Cursor, Gap, Kline, KlineSource, Table};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use store::{ManifestEntry, NormalizeError, NormalizedRows, Normalizer, SegmentMeta, Store};

use crate::http::HttpGet;
use crate::{CollectError, Result};

pub const SOURCE: &str = "binance";
pub const KIND_ARCHIVE: &str = "kline-archive-zip";
pub const KIND_REST: &str = "kline-rest-json";
pub const KIND_GAP: &str = "gap";

const ARCHIVE_BASE: &str = "https://data.binance.vision/data/spot";
const REST_BASE: &str = "https://data-api.binance.vision/api/v3/klines";
const REST_LIMIT: usize = 1000;
const DAY_MS: i64 = 86_400_000;
const MICROS_THRESHOLD: i64 = 100_000_000_000_000;
const MAX_CSV_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub symbols: Vec<String>,
    pub interval: String,
    /// Additional intervals of the same symbols, each with its own first month.
    #[serde(default)]
    pub extra: Vec<Extra>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Extra {
    pub interval: String,
    /// `YYYY-MM`.
    pub from: String,
}

impl Config {
    pub fn from_toml(text: &str) -> Result<Config> {
        let cfg: Config = toml::from_str(text).map_err(|e| CollectError::Config(e.to_string()))?;
        if interval_ms(&cfg.interval).is_none() {
            return Err(CollectError::Config(format!(
                "unsupported interval {:?}",
                cfg.interval
            )));
        }
        if let Some(bad) = cfg
            .extra
            .iter()
            .find(|e| interval_ms(&e.interval).is_none() || parse_month(&e.from).is_none())
        {
            return Err(CollectError::Config(format!("invalid extra {bad:?}")));
        }
        // Symbols end up in URLs and file names.
        if let Some(bad) = cfg.symbols.iter().find(|s| {
            s.is_empty()
                || !s
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        }) {
            return Err(CollectError::Config(format!("invalid symbol {bad:?}")));
        }
        Ok(cfg)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Summary {
    pub fetched: usize,
    pub skipped: usize,
    pub gaps: usize,
    pub rows: usize,
}

pub fn interval_ms(interval: &str) -> Option<i64> {
    let unit = interval.chars().last()?;
    let n: i64 = interval[..interval.len() - 1].parse().ok()?;
    let unit_ms = match unit {
        's' => 1_000,
        'm' => 60_000,
        'h' => 3_600_000,
        'd' => DAY_MS,
        _ => return None,
    };
    (n > 0).then_some(n * unit_ms)
}

pub fn parse_month(s: &str) -> Option<(i32, u32)> {
    let (y, m) = s.split_once('-')?;
    let (y, m) = (y.parse().ok()?, m.parse().ok()?);
    (1..=12).contains(&m).then_some((y, m))
}

// Howard Hinnant's civil-date algorithms; avoids a date crate for two conversions.
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (yoe + era * 400) as i32 + i32::from(m <= 2);
    (y, m, d)
}

/// UTC `(year, month)` of a Unix-millisecond time.
pub fn month_of_ms(ms: i64) -> (i32, u32) {
    let (y, m, _) = civil_from_days(ms.div_euclid(DAY_MS));
    (y, m)
}

fn month_start_ms(y: i32, m: u32) -> i64 {
    days_from_civil(y, m, 1) * DAY_MS
}

fn next_month(y: i32, m: u32) -> (i32, u32) {
    if m == 12 { (y + 1, 1) } else { (y, m + 1) }
}

struct Archive {
    symbol: String,
    file: String,
    url: String,
    from_ms: i64,
    to_ms: i64,
}

fn plan_archives(symbol: &str, interval: &str, from: (i32, u32), until_ms: i64) -> Vec<Archive> {
    let (cy, cm, _) = civil_from_days(until_ms.div_euclid(DAY_MS));
    let mut out = Vec::new();
    let mut month = from;
    while month <= (cy, cm) {
        let (y, m) = month;
        let (start, end) = (month_start_ms(y, m), {
            let (ny, nm) = next_month(y, m);
            month_start_ms(ny, nm)
        });
        let archive = |period: String, kind: &str, from_ms: i64, to_ms: i64| {
            let file = format!("{symbol}-{interval}-{period}.zip");
            Archive {
                symbol: symbol.to_owned(),
                url: format!("{ARCHIVE_BASE}/{kind}/klines/{symbol}/{interval}/{file}"),
                file,
                from_ms,
                to_ms,
            }
        };
        if month < (cy, cm) {
            out.push(archive(format!("{y:04}-{m:02}"), "monthly", start, end));
        } else {
            let mut day = start;
            while day + DAY_MS <= until_ms {
                let (_, _, d) = civil_from_days(day / DAY_MS);
                out.push(archive(
                    format!("{y:04}-{m:02}-{d:02}"),
                    "daily",
                    day,
                    day + DAY_MS,
                ));
                day += DAY_MS;
            }
        }
        month = next_month(y, m);
    }
    out
}

pub async fn collect_binance<H: HttpGet>(
    store: &Store,
    http: &H,
    config: &Config,
    from_month: (i32, u32),
    until_ms: i64,
) -> Result<Summary> {
    let mut series = vec![(config.interval.as_str(), from_month)];
    for e in &config.extra {
        let from = parse_month(&e.from)
            .ok_or_else(|| CollectError::Config(format!("invalid month {}", e.from)))?;
        series.push((e.interval.as_str(), from));
    }
    let mut summary = Summary::default();
    // One pass over the manifest for the run; one per archive would stall the other collectors.
    let mut archived: HashSet<String> = store.with_entries(|entries| {
        entries
            .iter()
            .filter(|e| e.source == SOURCE && e.kind == KIND_ARCHIVE)
            .filter_map(|e| e.source_revision.clone())
            .collect()
    });
    for (interval, from_month) in series {
        let step = interval_ms(interval)
            .ok_or_else(|| CollectError::Config(format!("unsupported interval {interval}")))?;
        for symbol in &config.symbols {
            for archive in plan_archives(symbol, interval, from_month, until_ms) {
                fetch_archive(
                    store,
                    http,
                    &archive,
                    interval,
                    until_ms,
                    &mut archived,
                    &mut summary,
                )
                .await?;
            }
            let floor = month_start_ms(from_month.0, from_month.1);
            collect_tail(
                store,
                http,
                symbol,
                interval,
                step,
                floor,
                until_ms,
                &mut summary,
            )
            .await?;
        }
    }
    Ok(summary)
}

async fn fetch_archive<H: HttpGet>(
    store: &Store,
    http: &H,
    a: &Archive,
    interval: &str,
    now_ms: i64,
    archived: &mut HashSet<String>,
    summary: &mut Summary,
) -> Result<()> {
    if archived.contains(&a.file) {
        summary.skipped += 1;
        return Ok(());
    }
    match download_verified(http, &a.url).await {
        Ok(zip) => {
            let meta = SegmentMeta {
                source: SOURCE.into(),
                kind: KIND_ARCHIVE.into(),
                cursor_from: Cursor::new(a.from_ms, 0),
                cursor_to: Cursor::new(a.to_ms, 0),
                retrieved_at_ms: now_ms,
                source_revision: Some(a.file.clone()),
            };
            ingest(store, summary, meta, zip).await?;
            archived.insert(a.file.clone());
            summary.fetched += 1;
        }
        Err(reason) => {
            record_gap(
                store, summary, &a.symbol, interval, a.from_ms, a.to_ms, reason, &a.file, now_ms,
            )
            .await?;
        }
    }
    Ok(())
}

/// `Err` carries the human-readable gap reason.
async fn download_verified<H: HttpGet>(
    http: &H,
    url: &str,
) -> std::result::Result<Vec<u8>, String> {
    let zip = http
        .get(url)
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    if zip.status != 200 {
        return Err(format!("http {}", zip.status));
    }
    let sum = http
        .get(&format!("{url}.CHECKSUM"))
        .await
        .map_err(|e| format!("checksum request failed: {e}"))?;
    if sum.status != 200 {
        return Err(format!("checksum http {}", sum.status));
    }
    let expected = String::from_utf8_lossy(&sum.body)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if hex::encode(Sha256::digest(&zip.body)) != expected {
        return Err("checksum mismatch".into());
    }
    Ok(zip.body)
}

#[derive(Serialize, Deserialize)]
struct GapSpec {
    symbol: String,
    interval: String,
    from_ms: i64,
    to_ms: i64,
    reason: String,
}

#[allow(clippy::too_many_arguments)]
async fn record_gap(
    store: &Store,
    summary: &mut Summary,
    symbol: &str,
    interval: &str,
    from_ms: i64,
    to_ms: i64,
    reason: String,
    revision: &str,
    now_ms: i64,
) -> Result<()> {
    let spec = GapSpec {
        symbol: symbol.to_owned(),
        interval: interval.to_owned(),
        from_ms,
        to_ms,
        reason,
    };
    let bytes = serde_json::to_vec(&spec).map_err(|e| CollectError::Parse(e.to_string()))?;
    let meta = SegmentMeta {
        source: SOURCE.into(),
        kind: KIND_GAP.into(),
        cursor_from: Cursor::new(from_ms, 0),
        cursor_to: Cursor::new(to_ms, 0),
        retrieved_at_ms: now_ms,
        source_revision: Some(revision.to_owned()),
    };
    ingest(store, summary, meta, bytes).await
}

/// Writes the raw segment, then derives and appends its rows so tables stay current.
async fn ingest(
    store: &Store,
    summary: &mut Summary,
    meta: SegmentMeta,
    bytes: Vec<u8>,
) -> Result<()> {
    let id = store.write_raw(meta, &bytes)?;
    let entry = store
        .entry(&id)
        .ok_or_else(|| CollectError::Parse("segment missing from manifest".into()))?;
    // Unzipping and parsing a monthly 1s file takes seconds.
    let rows = tokio::task::spawn_blocking(move || normalize_entry(&entry, &bytes))
        .await
        .map_err(|e| CollectError::Parse(format!("parser task: {e}")))??;
    // One append per date partition writes the same parts as a single one.
    for day in rows
        .klines
        .chunk_by(|a, b| a.available_at_ms / DAY_MS == b.available_at_ms / DAY_MS)
    {
        summary.rows += store.append(day)?;
        tokio::task::yield_now().await;
    }
    summary.gaps += store.append(&rows.gaps)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn collect_tail<H: HttpGet>(
    store: &Store,
    http: &H,
    symbol: &str,
    interval: &str,
    step: i64,
    floor_ms: i64,
    until_ms: i64,
    summary: &mut Summary,
) -> Result<()> {
    let prefix = format!("{symbol}-{interval}-");
    let covered = store
        .with_entries(|entries| {
            entries
                .iter()
                .filter(|e| e.source == SOURCE && (e.kind == KIND_ARCHIVE || e.kind == KIND_REST))
                .filter(|e| {
                    e.source_revision
                        .as_deref()
                        .is_some_and(|r| r.starts_with(&prefix))
                })
                .map(|e| e.cursor_to.available_at_ms)
                .max()
        })
        .unwrap_or(floor_ms);
    // Bars opening before `end` have closed by `until_ms`.
    let end = until_ms.div_euclid(step) * step;
    let mut start = covered;
    let mut bars: Vec<Value> = Vec::new();
    let mut failure = None;
    while start < end {
        let url = format!(
            "{REST_BASE}?symbol={symbol}&interval={interval}&startTime={start}&endTime={}&limit={REST_LIMIT}",
            end - 1
        );
        let page = match http.get(&url).await {
            Err(e) => Err(format!("rest request failed: {e}")),
            Ok(r) if r.status != 200 => Err(format!("rest http {}", r.status)),
            Ok(r) => serde_json::from_slice::<Vec<Vec<Value>>>(&r.body)
                .map_err(|e| format!("rest invalid json: {e}")),
        };
        let page = match page {
            Ok(p) => p,
            Err(reason) => {
                failure = Some(reason);
                break;
            }
        };
        let received = page.len();
        let closed: Vec<Vec<Value>> = page
            .into_iter()
            .filter(|b| {
                b.get(6)
                    .and_then(Value::as_i64)
                    .is_some_and(|c| c < until_ms)
            })
            .collect();
        let Some(last_open) = closed.iter().filter_map(|b| b.first()?.as_i64()).max() else {
            break;
        };
        start = last_open + step;
        bars.extend(closed.into_iter().map(Value::Array));
        if received < REST_LIMIT {
            break;
        }
    }
    if let Some(last_close) = bars.last().and_then(|b| b.get(6)?.as_i64()) {
        let meta = SegmentMeta {
            source: SOURCE.into(),
            kind: KIND_REST.into(),
            cursor_from: Cursor::new(covered, 0),
            cursor_to: Cursor::new(last_close + 1, 0),
            retrieved_at_ms: until_ms,
            source_revision: Some(format!("{prefix}rest-{covered}")),
        };
        let bytes = serde_json::to_vec(&bars).map_err(|e| CollectError::Parse(e.to_string()))?;
        ingest(store, summary, meta, bytes).await?;
        summary.fetched += 1;
    }
    if let Some(reason) = failure {
        let revision = format!("{prefix}rest-{start}");
        record_gap(
            store, summary, symbol, interval, start, end, reason, &revision, until_ms,
        )
        .await?;
    }
    Ok(())
}

pub struct BinanceNormalizer;

impl Normalizer for BinanceNormalizer {
    fn normalize(
        &self,
        entry: &ManifestEntry,
        bytes: &[u8],
    ) -> std::result::Result<NormalizedRows, NormalizeError> {
        Ok(normalize_entry(entry, bytes)?)
    }
}

fn normalize_entry(entry: &ManifestEntry, bytes: &[u8]) -> Result<NormalizedRows> {
    let revision = entry
        .source_revision
        .as_deref()
        .ok_or_else(|| CollectError::Parse("segment without source_revision".into()))?;
    match entry.kind.as_str() {
        KIND_GAP => {
            let g: GapSpec =
                serde_json::from_slice(bytes).map_err(|e| CollectError::Parse(e.to_string()))?;
            Ok(NormalizedRows {
                gaps: vec![gap_row(
                    &g.symbol,
                    &g.interval,
                    g.from_ms,
                    g.to_ms,
                    g.reason,
                )],
                ..Default::default()
            })
        }
        KIND_ARCHIVE | KIND_REST => {
            let mut parts = revision.splitn(3, '-');
            let (symbol, interval) = (
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default(),
            );
            let step = interval_ms(interval)
                .ok_or_else(|| CollectError::Parse(format!("interval in {revision}")))?;
            let (fields, source, expected) = if entry.kind == KIND_ARCHIVE {
                (
                    archive_fields(bytes)?,
                    KlineSource::Archive,
                    expected_range(revision),
                )
            } else {
                (rest_fields(bytes)?, KlineSource::Rest, None)
            };
            let mut klines = fields
                .iter()
                .map(|f| kline(symbol, interval, source, f))
                .collect::<Result<Vec<_>>>()?;
            klines.sort_by_key(|k| k.open_time_ms);
            klines.dedup_by_key(|k| k.open_time_ms);
            let opens: Vec<i64> = klines.iter().map(|k| k.open_time_ms).collect();
            let gaps = missing_ranges(&opens, step, expected)
                .into_iter()
                .map(|(from, to)| {
                    gap_row(
                        symbol,
                        interval,
                        from,
                        to,
                        format!("missing bars in {revision}"),
                    )
                })
                .collect();
            Ok(NormalizedRows {
                klines,
                gaps,
                ..Default::default()
            })
        }
        other => Err(CollectError::Parse(format!("unknown segment kind {other}"))),
    }
}

fn gap_row(symbol: &str, interval: &str, from_ms: i64, to_ms: i64, reason: String) -> Gap {
    Gap {
        source: format!("{SOURCE}:{symbol}:{interval}"),
        table: Table::Klines,
        from_ms,
        to_ms,
        from_block: None,
        to_block: None,
        reason,
        event_time_ms: from_ms,
        available_at_ms: to_ms,
        seq: 0,
    }
}

/// The span an archive file name promises: `SYM-INT-YYYY-MM.zip` or `...-YYYY-MM-DD.zip`.
fn expected_range(revision: &str) -> Option<(i64, i64)> {
    let period = revision.strip_suffix(".zip")?.splitn(3, '-').nth(2)?;
    let mut p = period.split('-');
    let (y, m) = (p.next()?.parse().ok()?, p.next()?.parse().ok()?);
    match p.next() {
        Some(d) => {
            let day = days_from_civil(y, m, d.parse().ok()?) * DAY_MS;
            Some((day, day + DAY_MS))
        }
        None => {
            let (ny, nm) = next_month(y, m);
            Some((month_start_ms(y, m), month_start_ms(ny, nm)))
        }
    }
}

/// `opens` is sorted and unique. Without `expected`, only holes between bars count.
fn missing_ranges(opens: &[i64], step: i64, expected: Option<(i64, i64)>) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    let Some(mut cursor) = expected.map(|e| e.0).or(opens.first().copied()) else {
        return out;
    };
    for &open in opens {
        if open > cursor {
            out.push((cursor, open));
        }
        cursor = cursor.max(open + step);
    }
    if let Some((_, end)) = expected
        && cursor < end
    {
        out.push((cursor, end));
    }
    out
}

fn archive_fields(zip_bytes: &[u8]) -> Result<Vec<Vec<String>>> {
    let parse = |e: &dyn std::fmt::Display| CollectError::Parse(format!("zip archive: {e}"));
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes)).map_err(|e| parse(&e))?;
    let file = zip.by_index(0).map_err(|e| parse(&e))?;
    let mut text = String::new();
    file.take(MAX_CSV_BYTES)
        .read_to_string(&mut text)
        .map_err(|e| parse(&e))?;
    Ok(text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.split(',').map(str::to_owned).collect())
        .collect())
}

fn rest_fields(bytes: &[u8]) -> Result<Vec<Vec<String>>> {
    let bars: Vec<Vec<Value>> = serde_json::from_slice(bytes)
        .map_err(|e| CollectError::Parse(format!("rest json: {e}")))?;
    Ok(bars
        .iter()
        .map(|b| {
            b.iter()
                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                .collect()
        })
        .collect())
}

/// Archives from 2025 on carry microseconds; no real millisecond stamp reaches 1e14.
fn to_ms(raw: i64) -> i64 {
    if raw > MICROS_THRESHOLD {
        raw / 1000
    } else {
        raw
    }
}

fn kline(symbol: &str, interval: &str, source: KlineSource, f: &[String]) -> Result<Kline> {
    let bad = || CollectError::Parse(format!("kline row {f:?}"));
    if f.len() < 9 {
        return Err(bad());
    }
    let open_time_ms = to_ms(f[0].parse().map_err(|_| bad())?);
    let close_time_ms = to_ms(f[6].parse().map_err(|_| bad())?);
    Ok(Kline {
        symbol: symbol.to_owned(),
        interval: interval.to_owned(),
        open_time_ms,
        close_time_ms,
        open: f[1].clone(),
        high: f[2].clone(),
        low: f[3].clone(),
        close: f[4].clone(),
        volume: f[5].clone(),
        quote_volume: f[7].clone(),
        trades: f[8].parse().map_err(|_| bad())?,
        source,
        event_time_ms: open_time_ms,
        // A bar is knowable once it has closed.
        available_at_ms: close_time_ms + 1,
        seq: 0,
    })
}

const TICKER_URL: &str = "https://data-api.binance.vision/api/v3/ticker/bookTicker";

/// Completed daily candles of `symbol` among the newest `limit`, in the order the API
/// sent them. For a caller that reads the answer directly and keeps nothing in the store.
pub async fn recent_daily_klines<H: HttpGet>(
    http: &H,
    symbol: &str,
    limit: usize,
    until_ms: i64,
) -> Result<Vec<Kline>> {
    let url = format!("{REST_BASE}?symbol={symbol}&interval=1d&limit={limit}");
    let body = ok_body(http, &url).await?;
    let mut klines = Vec::new();
    for fields in rest_fields(&body)? {
        let bar = kline(symbol, "1d", KlineSource::Rest, &fields)?;
        if bar.close_time_ms < until_ms {
            klines.push(bar);
        }
    }
    Ok(klines)
}

/// Best bid and best ask of `symbol`, as the API wrote them.
pub async fn best_bid_ask<H: HttpGet>(http: &H, symbol: &str) -> Result<(String, String)> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct BookTicker {
        bid_price: String,
        ask_price: String,
    }
    let body = ok_body(http, &format!("{TICKER_URL}?symbol={symbol}")).await?;
    let ticker: BookTicker = serde_json::from_slice(&body)
        .map_err(|e| CollectError::Parse(format!("book ticker: {e}")))?;
    Ok((ticker.bid_price, ticker.ask_price))
}

async fn ok_body<H: HttpGet>(http: &H, url: &str) -> Result<Vec<u8>> {
    let response = http.get(url).await?;
    if response.status != 200 {
        return Err(CollectError::Http(format!("http {}", response.status)));
    }
    Ok(response.body)
}
