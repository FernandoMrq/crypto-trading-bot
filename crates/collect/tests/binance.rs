#![allow(clippy::unwrap_used)]

use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use bot_core::{Cursor, Gap, Kline, KlineSource, Table};
use collect::Result;
use collect::binance::{BinanceNormalizer, Config, KIND_ARCHIVE, SOURCE, collect_binance};
use collect::http::{HttpGet, HttpResponse};
use sha2::{Digest, Sha256};
use store::{ManifestEntry, Normalizer, Store};

const FIXTURE: &str = "BNBUSDT-1m-2026-11-27.zip";
const DAY_START: i64 = 1_795_737_600_000;
const DAY_END: i64 = 1_795_824_000_000;
const ARCHIVE_URL: &str =
    "https://data.binance.vision/data/spot/daily/klines/BNBUSDT/1m/BNBUSDT-1m-2026-11-27.zip";

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/binance/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

#[derive(Default)]
struct Fake {
    responses: Mutex<HashMap<String, (u16, Vec<u8>)>>,
    requests: Mutex<Vec<String>>,
}

impl Fake {
    fn put(&self, url: &str, status: u16, body: Vec<u8>) {
        self.responses
            .lock()
            .unwrap()
            .insert(url.to_owned(), (status, body));
    }

    fn count(&self, url: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|u| *u == url)
            .count()
    }

    fn with_fixture() -> Fake {
        let f = Fake::default();
        f.put(ARCHIVE_URL, 200, fixture(FIXTURE));
        f.put(
            &format!("{ARCHIVE_URL}.CHECKSUM"),
            200,
            fixture(&format!("{FIXTURE}.CHECKSUM")),
        );
        f
    }
}

impl HttpGet for Fake {
    async fn get(&self, url: &str) -> Result<HttpResponse> {
        self.requests.lock().unwrap().push(url.to_owned());
        let (status, body) = self
            .responses
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .unwrap_or((404, Vec::new()));
        Ok(HttpResponse { status, body })
    }
}

fn config() -> Config {
    Config::from_toml("symbols = [\"BNBUSDT\"]\ninterval = \"1m\"").unwrap()
}

fn entry(kind: &str, revision: &str) -> ManifestEntry {
    ManifestEntry {
        source: SOURCE.into(),
        kind: kind.into(),
        path: String::new(),
        sha256: String::new(),
        bytes: 0,
        cursor_from: Cursor::MIN,
        cursor_to: Cursor::MIN,
        retrieved_at_ms: 0,
        source_revision: Some(revision.into()),
    }
}

fn zip_of(csv: &str) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    w.start_file("x.csv", zip::write::SimpleFileOptions::default())
        .unwrap();
    w.write_all(csv.as_bytes()).unwrap();
    w.finish().unwrap().into_inner()
}

fn csv_row(open_ms: i64) -> String {
    format!(
        "{open_ms},1.0,2.0,0.5,1.5,10.0,{},15.0,3,5.0,7.0,0\n",
        open_ms + 59_999
    )
}

fn klines(store: &Store, source: KlineSource) -> Vec<Kline> {
    let mut rows = store.scan::<Kline>(Cursor::MAX).unwrap();
    rows.retain(|k| k.source == source);
    rows
}

fn gaps(store: &Store) -> Vec<Gap> {
    store.scan::<Gap>(Cursor::MAX).unwrap()
}

#[test]
fn real_micro_fixture_normalizes_to_ms_klines_without_gaps() {
    let rows = BinanceNormalizer
        .normalize(&entry(KIND_ARCHIVE, FIXTURE), &fixture(FIXTURE))
        .unwrap();
    assert_eq!(rows.klines.len(), 1440);
    assert!(rows.gaps.is_empty());
    let (first, last) = (&rows.klines[0], &rows.klines[1439]);
    assert_eq!(first.open_time_ms, DAY_START);
    assert_eq!(first.event_time_ms, DAY_START);
    assert_eq!(last.close_time_ms, DAY_END - 1);
    assert_eq!(last.available_at_ms, DAY_END);
    assert_eq!(first.source, KlineSource::Archive);
}

#[test]
fn millisecond_archive_is_left_unscaled() {
    let csv: String = (0..3).map(|i| csv_row(DAY_START + i * 60_000)).collect();
    let rows = BinanceNormalizer
        .normalize(
            &entry(KIND_ARCHIVE, "BNBUSDT-1m-2026-11-27.zip"),
            &zip_of(&csv),
        )
        .unwrap();
    assert_eq!(rows.klines[0].open_time_ms, DAY_START);
    assert_eq!(rows.klines[0].close_time_ms, DAY_START + 59_999);
}

#[test]
fn missing_minutes_inside_a_file_become_exact_gaps() {
    let csv: String = (0..1440)
        .filter(|i| !(10..15).contains(i))
        .map(|i| csv_row(DAY_START + i * 60_000))
        .collect();
    let rows = BinanceNormalizer
        .normalize(&entry(KIND_ARCHIVE, FIXTURE), &zip_of(&csv))
        .unwrap();
    assert_eq!(rows.klines.len(), 1435);
    assert_eq!(rows.gaps.len(), 1);
    assert_eq!(rows.gaps[0].from_ms, DAY_START + 10 * 60_000);
    assert_eq!(rows.gaps[0].to_ms, DAY_START + 15 * 60_000);
    assert_eq!(rows.gaps[0].table, Table::Klines);
}

#[tokio::test]
async fn collects_fixture_and_records_missing_days_as_404_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let fake = Fake::with_fixture();
    let summary = collect_binance(&store, &fake, &config(), (2026, 11), DAY_END)
        .await
        .unwrap();

    assert_eq!(summary.fetched, 1);
    assert_eq!(klines(&store, KlineSource::Archive).len(), 1440);
    let gaps = gaps(&store);
    assert_eq!(gaps.len(), 26);
    assert!(gaps.iter().all(|g| g.reason.contains("404")));
}

#[tokio::test]
async fn checksum_mismatch_stores_no_klines_and_one_gap() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let fake = Fake::with_fixture();
    fake.put(
        &format!("{ARCHIVE_URL}.CHECKSUM"),
        200,
        format!("{}  {FIXTURE}", "0".repeat(64)).into_bytes(),
    );
    collect_binance(&store, &fake, &config(), (2026, 11), DAY_END)
        .await
        .unwrap();

    assert!(klines(&store, KlineSource::Archive).is_empty());
    let bad: Vec<_> = gaps(&store)
        .into_iter()
        .filter(|g| g.reason.contains("checksum"))
        .collect();
    assert_eq!(bad.len(), 1);
    assert_eq!(bad[0].from_ms, DAY_START);
    assert_eq!(bad[0].to_ms, DAY_END);
}

#[tokio::test]
async fn resume_downloads_each_archive_once_and_appends_no_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let fake = Fake::with_fixture();
    collect_binance(&store, &fake, &config(), (2026, 11), DAY_END)
        .await
        .unwrap();
    let gaps_before = gaps(&store).len();
    let second = collect_binance(&store, &fake, &config(), (2026, 11), DAY_END)
        .await
        .unwrap();

    assert_eq!(fake.count(ARCHIVE_URL), 1);
    assert_eq!(fake.count(&format!("{ARCHIVE_URL}.CHECKSUM")), 1);
    assert_eq!(second.skipped, 1);
    assert_eq!(second.rows, 0);
    assert_eq!(klines(&store, KlineSource::Archive).len(), 1440);
    assert_eq!(gaps(&store).len(), gaps_before);
}

#[tokio::test]
async fn rebuild_reproduces_kline_and_gap_tables() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let fake = Fake::with_fixture();
    collect_binance(&store, &fake, &config(), (2026, 11), DAY_END)
        .await
        .unwrap();
    let klines_hash = store.table_hash(Table::Klines).unwrap();
    let gaps_hash = store.table_hash(Table::Gaps).unwrap();

    store.rebuild(&BinanceNormalizer).unwrap();

    assert_eq!(store.table_hash(Table::Klines).unwrap(), klines_hash);
    assert_eq!(store.table_hash(Table::Gaps).unwrap(), gaps_hash);
}

#[tokio::test]
async fn rest_tail_never_stores_an_unclosed_bar() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let fake = Fake::with_fixture();
    let until = DAY_END + 5 * 60_000 + 30_000;
    let bar = |i: i64| {
        let open = DAY_END + i * 60_000;
        format!(
            "[{open},\"1.0\",\"2.0\",\"0.5\",\"1.5\",\"10.0\",{},\"15.0\",3,\"5.0\",\"7.0\",\"0\"]",
            open + 59_999
        )
    };
    // The server ignores endTime here, so the client must drop the open bar itself.
    let body = format!("[{}]", (0..6).map(bar).collect::<Vec<_>>().join(","));
    fake.put(
        &format!(
            "https://data-api.binance.vision/api/v3/klines?symbol=BNBUSDT&interval=1m&startTime={DAY_END}&endTime={}&limit=1000",
            DAY_END + 5 * 60_000 - 1
        ),
        200,
        body.into_bytes(),
    );
    collect_binance(&store, &fake, &config(), (2026, 11), until)
        .await
        .unwrap();

    let rest = klines(&store, KlineSource::Rest);
    assert_eq!(rest.len(), 5);
    assert!(rest.iter().all(|k| k.close_time_ms < until));
    assert_eq!(klines(&store, KlineSource::Archive).len(), 1440);
}

#[tokio::test]
async fn extra_interval_is_collected_from_its_own_month() {
    let cfg = Config::from_toml(
        "symbols = [\"BNBUSDT\"]\ninterval = \"1m\"\n[[extra]]\ninterval = \"1s\"\nfrom = \"2025-02\"",
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let http = Fake::default();
    // 2025-03-01T00:00:00Z
    collect_binance(&store, &http, &cfg, (2025, 1), 1_740_787_200_000)
        .await
        .unwrap();
    let base = "https://data.binance.vision/data/spot/monthly/klines/BNBUSDT";
    assert_eq!(http.count(&format!("{base}/1m/BNBUSDT-1m-2025-01.zip")), 1);
    assert_eq!(http.count(&format!("{base}/1s/BNBUSDT-1s-2025-02.zip")), 1);
    assert_eq!(http.count(&format!("{base}/1s/BNBUSDT-1s-2025-01.zip")), 0);
    assert!(
        Config::from_toml(
            "symbols = []\ninterval = \"1m\"\n[[extra]]\ninterval = \"1s\"\nfrom = \"x\""
        )
        .is_err()
    );
}

#[tokio::test]
async fn ingesting_an_archive_yields_to_the_other_collectors() {
    const NOV: i64 = DAY_START - 26 * 86_400_000; // 2026-11-01
    let zip = zip_of(
        &(0..3)
            .map(|day| csv_row(NOV + day * 86_400_000))
            .collect::<String>(),
    );
    let url =
        "https://data.binance.vision/data/spot/monthly/klines/BNBUSDT/1m/BNBUSDT-1m-2026-11.zip";
    let fake = Fake::default();
    let sum = hex::encode(Sha256::digest(&zip));
    fake.put(&format!("{url}.CHECKSUM"), 200, sum.into_bytes());
    fake.put(url, 200, zip);
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    let done = AtomicBool::new(false);
    let run = async {
        let s = collect_binance(&store, &fake, &config(), (2026, 11), NOV + 30 * 86_400_000)
            .await
            .unwrap();
        done.store(true, Ordering::Relaxed);
        s
    };
    let other = async {
        let mut seen = BTreeSet::new();
        while !done.load(Ordering::Relaxed) {
            seen.insert(klines(&store, KlineSource::Archive).len());
            tokio::task::yield_now().await;
        }
        seen
    };
    // `biased` always polls the run first, so the other collector only gets turns the run
    // gives up, one after each of them.
    let (summary, seen) = tokio::join!(biased; run, other);

    assert_eq!(summary.rows, 3);
    assert!(
        seen.is_superset(&BTreeSet::from([1, 2])),
        "no turn between the days: {seen:?}"
    );
}
