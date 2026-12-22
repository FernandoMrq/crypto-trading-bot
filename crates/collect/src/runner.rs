//! One process for all collectors: the BSC head follower with its token snapshots and a
//! Binance tail task, sharing one [`Store`], plus the data-directory lock.
//!
//! The store's locks are in-process only, so two processes on one data directory would
//! corrupt it; [`DataDirLock`] refuses the second one.

use std::fs::{File, OpenOptions, TryLockError};
use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use store::Store;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::binance::{self, month_of_ms};
use crate::bsc_pairs::{self, CycleReport, Options};
use crate::http::{HttpGet, HttpPost, HttpResponse};
use crate::rpc_pool::RpcPool;
use crate::token_snapshot::{self, SnapshotSummary};
use crate::{CollectError, Result};

const LOCK_FILE: &str = ".lock";
const MAIN_EVERY: Duration = Duration::from_secs(60);

/// Exclusive advisory lock on `<data-dir>/.lock`, held until dropped. The kernel releases
/// it when the process dies, so a lock file left by a crashed process never blocks.
#[derive(Debug)]
pub struct DataDirLock {
    _file: File,
}

impl DataDirLock {
    pub fn acquire(root: &Path) -> Result<Self> {
        let io = |e: std::io::Error| CollectError::Config(format!("data dir lock: {e}"));
        std::fs::create_dir_all(root).map_err(io)?;
        let path = root.join(LOCK_FILE);
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(io)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let holder = std::fs::read_to_string(&path).unwrap_or_default();
                return Err(CollectError::Config(format!(
                    "another cryptobot process (pid {}) is using {}; stop it first",
                    holder.trim(),
                    root.display()
                )));
            }
            Err(TryLockError::Error(e)) => return Err(io(e)),
        }
        file.set_len(0).map_err(io)?;
        write!(file, "{}", std::process::id()).map_err(io)?;
        Ok(Self { _file: file })
    }
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub backfill_blocks: u64,
    /// First Binance month; default is the month of the oldest stored kline segment,
    /// or the current month on an empty store.
    pub binance_from: Option<(i32, u32)>,
    /// Minutes between fetches of the `extra` intervals; the main one is fetched every minute.
    pub binance_every_min: u64,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            backfill_blocks: 0,
            binance_from: None,
            binance_every_min: 15,
        }
    }
}

pub struct RunSummary {
    pub bsc: Result<bsc_pairs::Summary>,
    pub snapshots: Result<SnapshotSummary>,
    pub binance_runs: usize,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Month of the oldest stored Binance segment, else the current month.
pub fn default_binance_from(store: &Store, now_ms: i64) -> (i32, u32) {
    store
        .with_entries(|entries| {
            entries
                .iter()
                .filter(|e| e.source == binance::SOURCE && e.kind != binance::KIND_GAP)
                .map(|e| e.cursor_from.available_at_ms)
                .min()
        })
        .map_or_else(|| month_of_ms(now_ms), month_of_ms)
}

async fn sleep_until_stop(total: Duration, stop: &AtomicBool) {
    let end = Instant::now() + total;
    while !stop.load(Ordering::Relaxed) && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Resolves once `stop` is set while a request is in flight.
async fn wait_stop(stop: &AtomicBool, requesting: &AtomicBool) {
    while !(stop.load(Ordering::Relaxed) && requesting.load(Ordering::Relaxed)) {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Marks when a request is in flight: the only time a run may be dropped, because it also
/// yields between storing a segment and appending all its rows.
struct Requesting<'a, B> {
    http: &'a B,
    now: AtomicBool,
}

impl<B: HttpGet> HttpGet for Requesting<'_, B> {
    fn get(&self, url: &str) -> impl Future<Output = Result<HttpResponse>> + Send {
        // Only the flag is captured, so `B` does not have to be `Sync`.
        let (request, now) = (self.http.get(url), &self.now);
        async move {
            now.store(true, Ordering::Relaxed);
            let response = request.await;
            now.store(false, Ordering::Relaxed);
            response
        }
    }
}

/// Fetches the closed Binance tail of the main interval every minute, and of the `extra`
/// intervals every `every_min` minutes, until `stop`. Failures are logged and retried on the
/// next tick; `stop` only abandons a download, which loses nothing.
async fn binance_tail<B: HttpGet>(
    store: &Store,
    http: &B,
    cfg: &binance::Config,
    from: (i32, u32),
    every_min: u64,
    stop: &AtomicBool,
) -> usize {
    let http = Requesting {
        http,
        now: AtomicBool::new(false),
    };
    let main_only = binance::Config {
        extra: Vec::new(),
        ..cfg.clone()
    };
    let extra_every = Duration::from_secs(every_min.max(1) * 60);
    let mut extra_due = Instant::now();
    let mut runs = 0;
    while !stop.load(Ordering::Relaxed) {
        let started = Instant::now();
        let series = if started >= extra_due {
            extra_due = started + extra_every;
            cfg
        } else {
            &main_only
        };
        let fetch = binance::collect_binance(store, &http, series, from, now_ms());
        let outcome = tokio::select! {
            r = fetch => Some(r),
            () = wait_stop(stop, &http.now) => None,
        };
        match outcome {
            Some(Ok(s)) => {
                runs += 1;
                tracing::info!(
                    fetched = s.fetched,
                    skipped = s.skipped,
                    gaps = s.gaps,
                    rows = s.rows,
                    "binance tail"
                );
            }
            Some(Err(e)) => tracing::warn!(error = %e, "binance tail failed; retrying next tick"),
            None => break,
        }
        sleep_until_stop(MAIN_EVERY.saturating_sub(started.elapsed()), stop).await;
    }
    runs
}

/// Runs every collector until `stop` is set or the BSC collector ends (which also stops the
/// rest). Each task finishes its current unit of work; nothing is aborted mid-write.
#[allow(clippy::too_many_arguments)]
pub async fn run_all<H: HttpPost, B: HttpGet>(
    store: &Store,
    pool: &RpcPool<H>,
    bsc: &bsc_pairs::Config,
    binance_cfg: &binance::Config,
    binance_http: &B,
    opts: &RunOptions,
    stop: &AtomicBool,
    on_cycle: &mut dyn FnMut(&CycleReport),
) -> RunSummary {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let bsc_opts = Options {
        backfill_blocks: opts.backfill_blocks,
        once: false,
    };
    let from = opts
        .binance_from
        .unwrap_or_else(|| default_binance_from(store, now_ms()));
    let following = async {
        let r =
            bsc_pairs::collect_bsc_notify(store, pool, bsc, &bsc_opts, stop, on_cycle, Some(&tx))
                .await;
        stop.store(true, Ordering::Relaxed);
        r
    };
    let snapshotting = token_snapshot::run_snapshots(store, pool, bsc, &mut rx, stop);
    let tail = binance_tail(
        store,
        binance_http,
        binance_cfg,
        from,
        opts.binance_every_min,
        stop,
    );
    let (bsc, snapshots, binance_runs) = tokio::join!(following, snapshotting, tail);
    RunSummary {
        bsc,
        snapshots,
        binance_runs,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use bot_core::Kline;
    use sha2::{Digest, Sha256};

    use super::*;

    #[test]
    fn second_holder_is_refused_and_released_on_drop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = DataDirLock::acquire(dir.path()).expect("first lock");
        let err = DataDirLock::acquire(dir.path()).expect_err("second lock must fail");
        assert!(
            err.to_string().contains("another cryptobot process"),
            "{err}"
        );
        drop(first);
        DataDirLock::acquire(dir.path()).expect("lock is free again");
    }

    #[test]
    fn stale_lock_file_of_a_dead_process_does_not_block() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(LOCK_FILE), "999999").expect("write stale lock");
        DataDirLock::acquire(dir.path()).expect("stale file must not block");
    }

    type Respond<'a> = Box<dyn Fn(&str) -> (u16, Vec<u8>) + Send + Sync + 'a>;

    struct Fake<'a> {
        urls: Mutex<Vec<String>>,
        respond: Respond<'a>,
    }

    impl<'a> Fake<'a> {
        fn new(respond: impl Fn(&str) -> (u16, Vec<u8>) + Send + Sync + 'a) -> Self {
            Self {
                urls: Mutex::new(Vec::new()),
                respond: Box::new(respond),
            }
        }

        fn rest_calls(&self, interval: &str) -> usize {
            let query = format!("interval={interval}&");
            let urls = self.urls.lock().expect("urls");
            urls.iter().filter(|u| u.contains(&query)).count()
        }
    }

    impl HttpGet for Fake<'_> {
        async fn get(&self, url: &str) -> Result<HttpResponse> {
            self.urls.lock().expect("urls").push(url.to_owned());
            let (status, body) = (self.respond)(url);
            Ok(HttpResponse { status, body })
        }
    }

    /// Runs the tail for `minutes` of paused time with `--binance-every-min 15`.
    async fn tail_for(minutes: u64, toml: &str, http: &Fake<'_>) -> usize {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Store::open(dir.path()).expect("store");
        let cfg = binance::Config::from_toml(toml).expect("config");
        let stop = AtomicBool::new(false);
        let tail = binance_tail(&store, http, &cfg, month_of_ms(now_ms()), 15, &stop);
        let driver = async {
            tokio::time::sleep(Duration::from_secs(minutes * 60 + 1)).await;
            stop.store(true, Ordering::Relaxed);
        };
        tokio::join!(tail, driver).0
    }

    #[tokio::test(start_paused = true)]
    async fn main_interval_runs_every_minute_and_extras_every_n() {
        let http = Fake::new(|_| (404, Vec::new()));
        let toml = "symbols = [\"BNBUSDT\"]\ninterval = \"1m\"\n\
                    [[extra]]\ninterval = \"1s\"\nfrom = \"2026-12\"";
        let runs = tail_for(14, toml, &http).await;
        assert!((14..=15).contains(&runs), "{runs} runs");
        assert_eq!(http.rest_calls("1m"), runs);
        assert_eq!(http.rest_calls("1s"), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failing_run_waits_before_the_next_one() {
        // A REST bar that passes the close-time filter and cannot be parsed fails the run.
        let bad = br#"[[0,"1","1","1","1","1",1,"1","x","1","1","0"]]"#;
        let http = Fake::new(|url| match url.contains("interval=1m&") {
            true => (200, bad.to_vec()),
            false => (404, Vec::new()),
        });
        let runs = tail_for(5, "symbols = [\"BNBUSDT\"]\ninterval = \"1m\"", &http).await;
        assert_eq!(runs, 0, "every run failed");
        let calls = http.rest_calls("1m");
        assert!((1..=6).contains(&calls), "{calls} attempts in 5 minutes");
    }

    #[tokio::test(start_paused = true)]
    async fn stop_never_leaves_a_stored_segment_without_its_rows() {
        let csv: String = (0..5)
            .map(|day| {
                let open = 1_793_491_200_000_i64 + day * 86_400_000;
                format!("{open},1,2,0.5,1.5,10,{},15,3,5,7,0\n", open + 59_999)
            })
            .collect();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("x.csv", zip::write::SimpleFileOptions::default())
            .expect("zip entry");
        zip.write_all(csv.as_bytes()).expect("zip body");
        let zip = zip.finish().expect("zip").into_inner();
        let sum = hex::encode(Sha256::digest(&zip));

        let (year, month) = month_of_ms(now_ms());
        let previous = match month {
            1 => (year - 1, 12),
            m => (year, m - 1),
        };
        let file = format!("BNBUSDT-1m-{:04}-{:02}.zip", previous.0, previous.1);
        let stop = AtomicBool::new(false);
        let http = Fake::new(|url| {
            if url.ends_with(&file) {
                (200, zip.clone())
            } else if url.ends_with(&format!("{file}.CHECKSUM")) {
                stop.store(true, Ordering::Relaxed);
                (200, sum.clone().into_bytes())
            } else {
                (404, Vec::new())
            }
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Store::open(dir.path()).expect("store");
        let cfg = binance::Config::from_toml("symbols = [\"BNBUSDT\"]\ninterval = \"1m\"")
            .expect("config");

        let done = AtomicBool::new(false);
        let tail = async {
            binance_tail(&store, &http, &cfg, previous, 15, &stop).await;
            done.store(true, Ordering::Relaxed);
        };
        // Moves the clock during the ingest, so the stop watcher wakes in the middle of it.
        let clock = async {
            while !done.load(Ordering::Relaxed) {
                tokio::time::advance(Duration::from_millis(300)).await;
            }
        };
        tokio::join!(tail, clock);

        let rows = store.scan::<Kline>(bot_core::Cursor::MAX).expect("klines");
        assert_eq!(rows.len(), 5);
    }
}
