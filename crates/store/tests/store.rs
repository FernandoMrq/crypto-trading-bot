#![allow(clippy::unwrap_used)]

use bot_core::{
    Amount, Cursor, Gap, Kline, KlineSource, Pair, PairEvent, PairEventKind, Sellable, Table,
    TokenSnapshot,
};
use proptest::prelude::*;
use store::{
    ManifestEntry, NormalizeError, NormalizedRows, Normalizer, PartCache, SegmentMeta, Store,
    StoreError, StoreRow, Tail, newest_available_at, scan_range_at,
};
use tempfile::TempDir;

fn kline(i: i64, available_at_ms: i64, seq: u64) -> Kline {
    Kline {
        symbol: "BTCUSDT".into(),
        interval: "1m".into(),
        open_time_ms: i,
        close_time_ms: i + 59_999,
        open: "1.10".into(),
        high: "2.20".into(),
        low: "0.50".into(),
        close: "1.90".into(),
        volume: "12345.678".into(),
        quote_volume: "999.1".into(),
        trades: u64::MAX,
        source: KlineSource::Archive,
        event_time_ms: i,
        available_at_ms,
        seq,
    }
}

fn meta(source: &str, kind: &str) -> SegmentMeta {
    SegmentMeta {
        source: source.into(),
        kind: kind.into(),
        cursor_from: Cursor::new(1, 0),
        cursor_to: Cursor::new(2, 3),
        retrieved_at_ms: 1_700_000_000_000,
        source_revision: Some("rev-1".into()),
    }
}

fn sorted<R: StoreRow>(mut rows: Vec<R>) -> Vec<R> {
    rows.sort_by_cached_key(|r| (r.cursor(), r.key()));
    rows
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    #[test]
    fn scan_returns_exactly_rows_up_to_until(
        cursors in proptest::collection::vec((-3_000_000_000_000i64..3_000_000_000_000, 0u64..4), 0..24),
        cuts in proptest::collection::vec(0usize..24, 0..4),
        untils in proptest::collection::vec((-3_000_000_000_000i64..3_000_000_000_000, 0u64..5), 1..4),
    ) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let rows: Vec<Kline> = cursors
            .iter()
            .enumerate()
            .map(|(i, (a, s))| kline(i as i64, *a, *s))
            .collect();
        let mut bounds: Vec<usize> = cuts.iter().map(|c| c.min(&rows.len()).to_owned()).collect();
        bounds.push(rows.len());
        bounds.sort_unstable();
        let mut start = 0;
        for end in bounds {
            store.append(&rows[start..end]).unwrap();
            start = end;
        }
        for (a, s) in untils {
            let until = Cursor::new(a, s);
            let expected = sorted(rows.iter().filter(|r| r.cursor() <= until).cloned().collect());
            prop_assert_eq!(store.scan::<Kline>(until).unwrap(), expected);
        }
    }

    #[test]
    fn scan_range_returns_exactly_rows_in_the_half_open_range(
        cursors in proptest::collection::vec((-5i64 * DAY..5 * DAY, 0u64..3), 0..24),
        ranges in proptest::collection::vec(((-6i64 * DAY..6 * DAY, 0u64..4), (0i64..4 * DAY, 0u64..4)), 1..4),
    ) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let rows: Vec<Kline> = cursors
            .iter()
            .enumerate()
            .map(|(i, (a, s))| kline(i as i64, *a, *s))
            .collect();
        store.append(&rows).unwrap();
        for ((from, fs), (len, us)) in ranges {
            let after = Cursor::new(from, fs);
            let until = Cursor::new(from + len, us);
            let expected = sorted(
                rows.iter()
                    .filter(|r| r.cursor() > after && r.cursor() <= until)
                    .cloned()
                    .collect(),
            );
            prop_assert_eq!(store.scan_range::<Kline>(after, until).unwrap(), expected);
        }
    }
}

const DAY: i64 = 86_400_000;

#[test]
fn scan_range_reads_only_the_date_partitions_it_can_match() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let rows = [
        kline(1, 10 * DAY - 1, 0),
        kline(2, 10 * DAY, 0),
        kline(3, 11 * DAY - 1, 0),
        kline(4, 11 * DAY, 0),
    ];
    store.append(&rows).unwrap();
    let klines = dir.path().join("tables/klines");
    for day in ["1970-01-10", "1970-01-12"] {
        let part = klines.join(day).join("part-0.parquet");
        assert!(part.exists(), "{day}");
        std::fs::write(part, b"not parquet").unwrap();
    }

    let got = store
        .scan_range::<Kline>(Cursor::end_of(10 * DAY - 1), Cursor::end_of(11 * DAY - 1))
        .unwrap();

    assert_eq!(got, rows[1..3]);
    assert!(
        store.scan::<Kline>(Cursor::MAX).is_err(),
        "corruption is visible to a full scan"
    );
}

#[test]
fn scan_bound_is_inclusive_and_exact() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let rows = [kline(1, 100, 0), kline(2, 100, 1), kline(3, 101, 0)];
    store.append(&rows).unwrap();
    assert_eq!(store.scan::<Kline>(Cursor::new(100, 0)).unwrap(), rows[..1]);
    assert_eq!(store.scan::<Kline>(Cursor::end_of(100)).unwrap(), rows[..2]);
    assert!(
        store
            .scan::<Kline>(Cursor::new(99, u64::MAX))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .scan_range::<Kline>(Cursor::new(100, 0), Cursor::new(101, 0))
            .unwrap(),
        rows[1..]
    );
}

#[test]
fn append_is_idempotent_across_batches_and_restarts() {
    let dir = TempDir::new().unwrap();
    let rows = vec![kline(1, 10, 0), kline(2, 20, 1), kline(2, 20, 1)];
    {
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.append(&rows).unwrap(), 2);
        assert_eq!(store.append(&rows).unwrap(), 0);
    }
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.append(&rows).unwrap(), 0);
    assert_eq!(store.append(&[kline(3, 30, 2)]).unwrap(), 1);
    assert_eq!(store.scan::<Kline>(Cursor::MAX).unwrap().len(), 3);
}

struct LineNormalizer;

impl Normalizer for LineNormalizer {
    fn normalize(
        &self,
        entry: &ManifestEntry,
        bytes: &[u8],
    ) -> Result<NormalizedRows, NormalizeError> {
        let mut out = NormalizedRows::default();
        for line in std::str::from_utf8(bytes)?.lines() {
            let (open, avail) = line.split_once(',').ok_or("bad line")?;
            let mut k = kline(open.parse()?, avail.parse()?, 0);
            k.symbol = entry.source.clone();
            out.klines.push(k);
        }
        Ok(out)
    }
}

#[test]
fn rebuild_reproduces_identical_table_hash() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    for (i, body) in ["1,100\n2,100\n3,5000000000\n", "4,200\n1,100\n"]
        .iter()
        .enumerate()
    {
        let id = store
            .write_raw(meta("src", &format!("k{i}")), body.as_bytes())
            .unwrap();
        let entry = store
            .segments()
            .into_iter()
            .find(|e| e.sha256 == id.sha256)
            .unwrap();
        let rows = LineNormalizer.normalize(&entry, body.as_bytes()).unwrap();
        store.append(&rows.klines).unwrap();
    }
    let before = store.table_hash(Table::Klines).unwrap();
    assert_eq!(store.scan::<Kline>(Cursor::MAX).unwrap().len(), 4);

    store.rebuild(&LineNormalizer).unwrap();
    assert_eq!(store.table_hash(Table::Klines).unwrap(), before);

    let reopened = Store::open(dir.path()).unwrap();
    assert_eq!(reopened.table_hash(Table::Klines).unwrap(), before);
    assert_eq!(
        reopened.table_hash(Table::Gaps).unwrap(),
        store.table_hash(Table::Gaps).unwrap()
    );
}

#[test]
fn raw_write_is_content_addressed() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let a = store.write_raw(meta("s", "k"), b"hello").unwrap();
    let b = store.write_raw(meta("s", "k"), b"hello").unwrap();
    assert_eq!(a, b);
    assert_eq!(store.segments().len(), 1);
    let entry = &store.segments()[0];
    assert_eq!(entry.bytes, 5);
    assert_eq!(entry.cursor_to, Cursor::new(2, 3));
    assert_eq!(entry.path, format!("raw/s/k/{}.bin", a.sha256));
    assert_eq!(store.read_raw(&a).unwrap(), b"hello");
    assert_eq!(
        Store::open(dir.path()).unwrap().segments(),
        store.segments()
    );
}

#[test]
fn raw_rejects_path_traversal_in_names() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    for bad in ["", "..", "a/b", ".", "a\\b"] {
        assert!(matches!(
            store.write_raw(meta(bad, "k"), b"x"),
            Err(StoreError::InvalidName(_))
        ));
    }
}

#[test]
fn corrupted_segment_is_rejected() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let id = store.write_raw(meta("s", "k"), b"payload bytes").unwrap();
    let path = dir.path().join(&store.segments()[0].path);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[3] ^= 0xff;
    std::fs::write(&path, bytes).unwrap();
    assert!(matches!(
        store.read_raw(&id),
        Err(StoreError::ChecksumMismatch { .. })
    ));
}

#[test]
fn stray_temp_file_from_a_crash_is_harmless() {
    let dir = TempDir::new().unwrap();
    let id = {
        let store = Store::open(dir.path()).unwrap();
        store.write_raw(meta("s", "k"), b"first").unwrap()
    };
    let raw_dir = dir.path().join("raw/s/k");
    std::fs::write(raw_dir.join("deadbeef.bin.tmp"), b"half writ").unwrap();
    let sha = {
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.segments().len(), 1);
        let second = store.write_raw(meta("s", "k"), b"second").unwrap();
        assert_eq!(store.read_raw(&second).unwrap(), b"second");
        second.sha256
    };
    std::fs::write(raw_dir.join(format!("{sha}.bin.tmp")), b"junk").unwrap();
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.segments().len(), 2);
    assert_eq!(store.read_raw(&id).unwrap(), b"first");
}

#[test]
fn file_without_manifest_line_is_registered_by_a_later_write() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let id = store.write_raw(meta("s", "k"), b"data").unwrap();
    std::fs::remove_file(dir.path().join("manifest.jsonl")).unwrap();
    let store = Store::open(dir.path()).unwrap();
    assert!(store.segments().is_empty());
    assert_eq!(store.write_raw(meta("s", "k"), b"data").unwrap(), id);
    assert_eq!(store.segments().len(), 1);
}

#[test]
fn lookup_works_after_reopening_and_the_first_of_duplicate_lines_wins() {
    let dir = TempDir::new().unwrap();
    let (one, two) = {
        let store = Store::open(dir.path()).unwrap();
        (
            store.write_raw(meta("s", "k"), b"one").unwrap(),
            store.write_raw(meta("s", "k"), b"two").unwrap(),
        )
    };
    let path = dir.path().join("manifest.jsonl");
    let text = std::fs::read_to_string(&path).unwrap();
    let again = text.lines().next().unwrap().replace("rev-1", "rev-2");
    std::fs::write(&path, format!("{text}{again}\n")).unwrap();

    let store = Store::open(dir.path()).unwrap();
    let entry = store.entry(&one).unwrap();
    assert_eq!(entry.id(), one);
    assert_eq!(entry.source_revision.as_deref(), Some("rev-1"));
    assert_eq!(store.entry(&two).unwrap().id(), two);
    assert_eq!(store.read_raw(&two).unwrap(), b"two");
    assert_eq!(store.write_raw(meta("s", "k"), b"two").unwrap(), two);
    let three = store.write_raw(meta("s", "k"), b"three").unwrap();
    assert_eq!(store.entry(&three).unwrap().id(), three);
    assert_eq!(store.with_entries(<[ManifestEntry]>::len), 4);
}

#[test]
fn torn_manifest_line_is_dropped_on_open() {
    let dir = TempDir::new().unwrap();
    {
        let store = Store::open(dir.path()).unwrap();
        store.write_raw(meta("s", "k"), b"one").unwrap();
    }
    let path = dir.path().join("manifest.jsonl");
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("{\"source\":\"s\",\"ki");
    std::fs::write(&path, text).unwrap();
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.segments().len(), 1);
    store.write_raw(meta("s", "k"), b"two").unwrap();
    assert_eq!(Store::open(dir.path()).unwrap().segments().len(), 2);
}

fn pair_event(kind: PairEventKind, log_index: u64) -> PairEvent {
    PairEvent {
        pair: "0xpair".into(),
        kind,
        block_number: 42,
        block_hash: "0xblock".into(),
        tx_hash: "0xtx".into(),
        tx_index: 7,
        log_index,
        event_time_ms: -5,
        available_at_ms: 1_700_000_000_000,
        seq: log_index,
    }
}

fn round_trip<R: StoreRow + std::fmt::Debug + PartialEq>(rows: Vec<R>) {
    let batch = R::to_batch(&rows).unwrap();
    assert_eq!(R::from_batch(&batch).unwrap(), rows);
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.append(&rows).unwrap(), rows.len());
    let back = Store::open(dir.path())
        .unwrap()
        .scan::<R>(Cursor::MAX)
        .unwrap();
    assert_eq!(back, sorted(rows));
}

#[test]
fn every_row_type_round_trips_through_parquet() {
    let big = Amount(u128::MAX);
    let mut k = kline(i64::MIN / 2, -1, 0);
    k.source = KlineSource::Rest;
    round_trip(vec![k, kline(5, i64::MAX / 4, u64::MAX)]);

    round_trip(vec![Pair {
        pair: "0xp".into(),
        token0: "0xa".into(),
        token1: "0xb".into(),
        factory: "0xf".into(),
        block_number: u64::MAX,
        block_hash: "0xh".into(),
        tx_hash: "0xt".into(),
        log_index: 3,
        event_time_ms: 1,
        available_at_ms: 2,
        seq: 3,
    }]);

    round_trip(vec![
        pair_event(
            PairEventKind::Sync {
                reserve0: big,
                reserve1: Amount(0),
            },
            0,
        ),
        pair_event(
            PairEventKind::Swap {
                sender: "0xs".into(),
                to: "0xt".into(),
                amount0_in: big,
                amount1_in: Amount(0),
                amount0_out: Amount(1),
                amount1_out: Amount(u128::MAX - 1),
            },
            1,
        ),
        pair_event(
            PairEventKind::Mint {
                sender: "0xs".into(),
                amount0: big,
                amount1: Amount(9),
            },
            2,
        ),
        pair_event(
            PairEventKind::Burn {
                sender: "0xs".into(),
                to: "0xt".into(),
                amount0: Amount(9),
                amount1: big,
            },
            3,
        ),
    ]);

    let snap = |some: bool, sellable| TokenSnapshot {
        token: "0xtok".into(),
        pair: "0xp".into(),
        block_number: if some { 10 } else { 11 },
        bytecode_hash: "0xcode".into(),
        name: "Name".into(),
        symbol: "SYM".into(),
        decimals: some.then_some(255),
        total_supply: some.then(|| {
            "115792089237316195423570985008687907853269984665640564039457584007913129639935".into()
        }),
        owner: some.then(|| "0xowner".into()),
        creator: some.then(|| "0xcreator".into()),
        reserve_token: big,
        reserve_quote: Amount(0),
        lp_burned_share_bps: some.then_some(10_000),
        sellable,
        buy_tax_bps: some.then_some(u32::MAX),
        sell_tax_bps: None,
        method: "m".into(),
        event_time_ms: 1,
        available_at_ms: 2,
        seq: if some { 1 } else { 2 },
    };
    round_trip(vec![
        snap(true, Sellable::Yes),
        snap(false, Sellable::Unknown),
        {
            let mut s = snap(true, Sellable::No);
            s.block_number = 12;
            s
        },
    ]);

    let gap = |from_block, to_block| Gap {
        source: "bsc".into(),
        table: Table::PairEvents,
        from_ms: -1,
        to_ms: i64::MAX,
        from_block,
        to_block,
        reason: if from_block.is_some() {
            "rpc down"
        } else {
            "archive missing"
        }
        .into(),
        event_time_ms: 1,
        available_at_ms: 2,
        seq: 0,
    };
    round_trip(vec![gap(Some(1), Some(u64::MAX)), gap(None, None)]);
}

#[test]
fn loaded_date_sets_stay_bounded_and_append_stays_idempotent() {
    const DAY: i64 = 86_400_000;
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap().with_loaded_dates(2);
    let rows: Vec<Kline> = (0..10).map(|d| kline(d, d * DAY + 5, 0)).collect();
    for row in &rows {
        assert_eq!(store.append(std::slice::from_ref(row)).unwrap(), 1);
        assert!(store.loaded_date_sets() <= 2);
    }
    // Dates 0..8 were evicted: re-appending reloads their partition and writes nothing.
    assert_eq!(store.append(&rows).unwrap(), 0);
    assert!(store.loaded_date_sets() <= 2);
    assert_eq!(store.scan::<Kline>(Cursor::MAX).unwrap().len(), 10);
}

/// Ranges around every stored time, compared with the unbounded read filtered by hand.
fn assert_ranges_match_a_full_read(store: &Store, stored: usize) {
    let full = store.scan::<Kline>(Cursor::MAX).unwrap();
    assert_eq!(full.len(), stored);
    assert_eq!(full, sorted(full.clone()));
    let times = [
        0, 49, 50, 51, 100, 199, 200, 500, 700, 800, 900, 901, 1000, 1001, 5000, 6000,
    ];
    for from in times {
        for to in times {
            for (from_seq, until_seq) in [(0, 0), (0, u64::MAX), (u64::MAX, u64::MAX)] {
                let after = Cursor::new(from, from_seq);
                let until = Cursor::new(to, until_seq);
                let expected: Vec<Kline> = full
                    .iter()
                    .filter(|r| r.cursor() > after && r.cursor() <= until)
                    .cloned()
                    .collect();
                assert_eq!(
                    store.scan_range::<Kline>(after, until).unwrap(),
                    expected,
                    "({after:?}, {until:?}]"
                );
            }
        }
    }
}

#[test]
fn a_read_without_a_store_returns_the_rows_of_scan_range() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let cache = PartCache::default();
    let ranges = [
        (-1, 3 * DAY),
        (DAY - 1, DAY + 500),
        (DAY + 500, 2 * DAY),
        (5 * DAY, 9 * DAY),
    ];
    // Appended between reads through the same cache, over three UTC days.
    for round in 0..3 {
        let base = round * DAY;
        store
            .append(&[
                kline(10 * round + 1, base + 900, 0),
                kline(10 * round + 2, base + 10, 1),
            ])
            .unwrap();
        store
            .append(&[kline(10 * round + 3, base + 500, 0)])
            .unwrap();
        for (from, to) in ranges {
            let (after, until) = (Cursor::end_of(from), Cursor::end_of(to));
            let all = store.scan_range::<Kline>(after, until).unwrap();
            let read = |wanted: fn(&Kline) -> bool| {
                scan_range_at(dir.path(), &cache, after, until, wanted).unwrap()
            };
            assert_eq!(read(|_| true), all);
            let odd: Vec<Kline> = all
                .iter()
                .filter(|k| k.open_time_ms % 2 == 1)
                .cloned()
                .collect();
            assert_eq!(read(|k| k.open_time_ms % 2 == 1), odd);
        }
    }
}

#[test]
fn range_reads_equal_a_full_read_over_overlapping_unordered_and_single_row_parts() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let parts = [
        vec![kline(1, 500, 0), kline(2, 100, 0), kline(3, 900, 0)],
        vec![kline(4, 800, 0), kline(5, 200, 0)],
        vec![kline(6, 50, 0)],
        vec![kline(7, 1000, 1), kline(8, 1000, 0)],
        vec![kline(9, 500, 1)],
    ];
    for part in &parts {
        store.append(part).unwrap();
    }
    assert_ranges_match_a_full_read(&store, 9);

    store
        .append(&[kline(10, 700, 0), kline(11, 60, 0)])
        .unwrap();
    store.append(&[kline(12, 5000, 0)]).unwrap();
    assert_ranges_match_a_full_read(&store, 12);
}

#[cfg(unix)]
#[test]
fn a_range_read_does_not_reopen_parts_outside_the_window() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let rows = [kline(1, 100, 0), kline(2, 200, 0), kline(3, 300, 0)];
    for row in &rows {
        store.append(std::slice::from_ref(row)).unwrap();
    }
    let window = || {
        store
            .scan_range::<Kline>(Cursor::end_of(150), Cursor::end_of(250))
            .unwrap()
    };
    assert_eq!(window(), rows[1..2]);

    for part in ["part-0.parquet", "part-2.parquet"] {
        let path = dir.path().join("tables/klines/1970-01-01").join(part);
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
    }

    assert_eq!(window(), rows[1..2]);
}

#[test]
fn a_part_without_statistics_is_read_normally() {
    use parquet::arrow::ArrowWriter;
    use parquet::file::properties::{EnabledStatistics, WriterProperties};

    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.append(&[kline(1, 100, 0)]).unwrap();
    let bare = [kline(2, 200, 0)];
    let batch = Kline::to_batch(&bare).unwrap();
    let props = WriterProperties::builder()
        .set_statistics_enabled(EnabledStatistics::None)
        .build();
    let path = dir.path().join("tables/klines/1970-01-01/part-1.parquet");
    let file = std::fs::File::create(path).unwrap();
    let mut writer = ArrowWriter::try_new(file, batch.schema(), Some(props)).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();

    for _ in 0..2 {
        let got = store
            .scan_range::<Kline>(Cursor::end_of(150), Cursor::end_of(250))
            .unwrap();
        assert_eq!(got, bare);
    }
}

/// [`LineNormalizer`] with every row moved later, so a rebuild reuses part names for
/// other times.
struct Later(i64);

impl Normalizer for Later {
    fn normalize(
        &self,
        entry: &ManifestEntry,
        bytes: &[u8],
    ) -> Result<NormalizedRows, NormalizeError> {
        let mut out = LineNormalizer.normalize(entry, bytes)?;
        for k in &mut out.klines {
            k.available_at_ms += self.0;
        }
        Ok(out)
    }
}

#[test]
fn a_rebuild_is_seen_by_this_handle_and_by_a_reader_that_was_already_open() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.write_raw(meta("src", "k"), b"1,100\n").unwrap();
    store.rebuild(&Later(0)).unwrap();
    let reader = Store::open_read_only(dir.path()).unwrap();
    let times = |s: &Store| {
        s.scan_range::<Kline>(Cursor::end_of(1000), Cursor::end_of(2000))
            .unwrap()
            .iter()
            .map(|k| k.available_at_ms)
            .collect::<Vec<_>>()
    };
    assert!(times(&store).is_empty() && times(&reader).is_empty());

    // Longer than the file system's timestamp step.
    std::thread::sleep(std::time::Duration::from_millis(20));
    store.rebuild(&Later(1000)).unwrap();

    assert_eq!(times(&store), [1100]);
    assert_eq!(times(&reader), [1100]);
}

#[test]
fn newest_available_at_follows_new_parts_across_the_utc_day() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut tail = Tail::default();
    let mut newest =
        |now: i64| newest_available_at(dir.path(), Table::Klines, now, &mut tail).unwrap();
    assert_eq!(newest(10 * DAY), None);

    store.append(&[kline(1, 10 * DAY + 50, 0)]).unwrap();
    store.append(&[kline(2, 10 * DAY + 20, 0)]).unwrap();
    assert_eq!(newest(10 * DAY + 60), Some(10 * DAY + 50));
    store.append(&[kline(3, 10 * DAY + 70, 0)]).unwrap();
    assert_eq!(newest(10 * DAY + 80), Some(10 * DAY + 70));

    // Midnight: nothing for the new day yet, then its first part.
    assert_eq!(newest(11 * DAY + 5), Some(10 * DAY + 70));
    store.append(&[kline(4, 11 * DAY + 10, 0)]).unwrap();
    assert_eq!(newest(11 * DAY + 20), Some(11 * DAY + 10));

    // A folder dated in the future (wrong clock) is not the newest data.
    store.append(&[kline(5, 30 * DAY, 0)]).unwrap();
    let mut fresh = Tail::default();
    assert_eq!(
        newest_available_at(dir.path(), Table::Klines, 11 * DAY + 30, &mut fresh).unwrap(),
        Some(11 * DAY + 10)
    );
}
