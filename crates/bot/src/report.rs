//! `cryptobot data report`: coverage, gaps and disk usage of the local store.
//!
//! Read-only: the store is opened without repairs so the report can run beside a live
//! collector. Tables are read one at a time and one UTC day at a time.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

use bot_core::{Cursor, Gap, Kline, Pair, PairEvent, TokenSnapshot};
use store::tables::{date_dir, date_start_ms};
use store::{Store, StoreRow};

const DAY_MS: i64 = 86_400_000;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn stamp(ms: i64) -> String {
    let t = ms.rem_euclid(DAY_MS);
    format!(
        "{} {:02}:{:02}",
        date_dir(ms),
        t / 3_600_000,
        t % 3_600_000 / 60_000
    )
}

fn cursor(c: Cursor) -> String {
    format!("{} (seq {})", stamp(c.available_at_ms), c.seq)
}

fn dir_size(path: &Path) -> u64 {
    let Ok(read) = std::fs::read_dir(path) else {
        return 0;
    };
    read.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / 1_048_576.0)
}

/// Rows per UTC day for the last `days` days, plus the first and last cursor of the whole
/// table, found by reading only its first and last date partitions.
fn table_section<R: StoreRow>(
    store: &Store,
    days: u32,
    now_ms: i64,
    out: &mut String,
    mut visit: impl FnMut(&R),
) -> Res<()> {
    let table = R::TABLE.as_str();
    let dir = store.root().join("tables").join(table);
    let mut dates: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| date_start_ms(n).is_some())
        .collect();
    dates.sort();
    writeln!(out, "\n== {table} ({})", mib(dir_size(&dir)))?;
    let (Some(first), Some(last)) = (dates.first(), dates.last()) else {
        writeln!(out, "no rows")?;
        return Ok(());
    };
    let day_rows = |start: i64| -> Res<Vec<R>> {
        Ok(store.scan_range::<R>(
            Cursor::end_of(start - 1),
            Cursor::end_of(start + DAY_MS - 1),
        )?)
    };
    let first_rows = day_rows(date_start_ms(first).unwrap_or_default())?;
    let last_rows = day_rows(date_start_ms(last).unwrap_or_default())?;
    if let (Some(f), Some(l)) = (first_rows.first(), last_rows.last()) {
        writeln!(
            out,
            "first cursor {}\nlast cursor  {}",
            cursor(f.cursor()),
            cursor(l.cursor())
        )?;
    }
    let today = now_ms.div_euclid(DAY_MS) * DAY_MS;
    for back in (0..i64::from(days)).rev() {
        let start = today - back * DAY_MS;
        let rows = day_rows(start)?;
        rows.iter().for_each(&mut visit);
        writeln!(out, "{}  {} rows", date_dir(start), rows.len())?;
    }
    Ok(())
}

fn gaps_section(store: &Store, out: &mut String) -> Res<()> {
    let gaps = store.scan::<Gap>(Cursor::MAX)?;
    writeln!(out, "\n== gap list ({})", gaps.len())?;
    let mut spans: BTreeMap<(String, &'static str), Vec<(i64, i64)>> = BTreeMap::new();
    for g in &gaps {
        let blocks = match (g.from_block, g.to_block) {
            (Some(a), Some(b)) => format!(" blocks {a}..{b}"),
            _ => String::new(),
        };
        writeln!(
            out,
            "{} {} {} .. {}{} : {}",
            g.source,
            g.table.as_str(),
            stamp(g.from_ms),
            stamp(g.to_ms),
            blocks,
            g.reason
        )?;
        spans
            .entry((g.source.clone(), g.table.as_str()))
            .or_default()
            .push((g.from_ms, g.to_ms));
    }
    for ((source, table), mut v) in spans {
        v.sort_unstable();
        let (mut total, mut reach) = (0i64, i64::MIN);
        for (from, to) in v {
            let from = from.max(reach);
            if to > from {
                total += to - from;
            }
            reach = reach.max(to);
        }
        writeln!(
            out,
            "total gap time {source}/{table}: {} min",
            total / 60_000
        )?;
    }
    Ok(())
}

pub fn render(store: &Store, days: u32, now_ms: i64) -> Res<String> {
    let mut out = String::new();
    writeln!(
        out,
        "data dir {}  (report at {})",
        store.root().display(),
        stamp(now_ms)
    )?;
    table_section::<Kline>(store, days, now_ms, &mut out, |_| {})?;
    table_section::<Pair>(store, days, now_ms, &mut out, |_| {})?;
    table_section::<PairEvent>(store, days, now_ms, &mut out, |_| {})?;
    let mut methods: BTreeMap<String, [u64; 3]> = BTreeMap::new();
    table_section::<TokenSnapshot>(store, days, now_ms, &mut out, |s: &TokenSnapshot| {
        let slot = match s.sellable {
            bot_core::Sellable::Yes => 0,
            bot_core::Sellable::No => 1,
            bot_core::Sellable::Unknown => 2,
        };
        methods.entry(s.method.clone()).or_default()[slot] += 1;
    })?;
    for (method, [yes, no, unknown]) in methods {
        let n = (yes + no + unknown) as f64;
        let pct = |c: u64| c as f64 * 100.0 / n;
        writeln!(
            out,
            "sellability by {method}: yes {yes} ({:.1}%), no {no} ({:.1}%), unknown {unknown} ({:.1}%)",
            pct(yes),
            pct(no),
            pct(unknown)
        )?;
    }
    table_section::<Gap>(store, days, now_ms, &mut out, |_| {})?;
    gaps_section(store, &mut out)?;

    let mut segments: BTreeMap<(String, String), (u64, u64)> = BTreeMap::new();
    for e in store.segments() {
        let slot = segments.entry((e.source, e.kind)).or_default();
        slot.0 += 1;
        slot.1 += e.bytes;
    }
    writeln!(
        out,
        "\n== raw segments ({} on disk)",
        mib(dir_size(&store.root().join("raw")))
    )?;
    for ((source, kind), (count, bytes)) in segments {
        writeln!(out, "{source}/{kind}: {count} segments, {}", mib(bytes))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::{KlineSource, Table};

    fn kline(open: i64, available_at_ms: i64) -> Kline {
        Kline {
            symbol: "BNBUSDT".into(),
            interval: "1m".into(),
            open_time_ms: open,
            close_time_ms: open + 59_999,
            open: "1".into(),
            high: "1".into(),
            low: "1".into(),
            close: "1".into(),
            volume: "1".into(),
            quote_volume: "1".into(),
            trades: 1,
            source: KlineSource::Archive,
            event_time_ms: open,
            available_at_ms,
            seq: 0,
        }
    }

    #[test]
    fn lists_rows_per_day_and_gaps() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Store::open(dir.path()).expect("open");
        let now: i64 = 1_700_000_000_000; // 2023-11-14
        let today = now.div_euclid(DAY_MS) * DAY_MS;
        let rows = [
            kline(1, today + 10),
            kline(2, today + 20),
            kline(3, today - DAY_MS + 5),
        ];
        store.append(&rows).expect("append");
        store
            .append(&[Gap {
                source: "bsc".into(),
                table: Table::Pairs,
                from_ms: today,
                to_ms: today + 600_000,
                from_block: Some(10),
                to_block: Some(20),
                reason: "all endpoints failed".into(),
                event_time_ms: today,
                available_at_ms: today + 1,
                seq: 0,
            }])
            .expect("gap");
        let text = render(&store, 3, now).expect("report");
        assert!(text.contains("2023-11-14  2 rows"), "{text}");
        assert!(text.contains("2023-11-13  1 rows"), "{text}");
        assert!(text.contains("2023-11-12  0 rows"), "{text}");
        assert!(
            text.contains("blocks 10..20 : all endpoints failed"),
            "{text}"
        );
        assert!(text.contains("total gap time bsc/pairs: 10 min"), "{text}");
        assert!(text.contains("first cursor 2023-11-13"), "{text}");
    }
}
