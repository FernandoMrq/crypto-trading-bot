//! One process for all collectors: the BSC head follower with its token snapshots and a
//! Binance tail task, sharing one [`Store`], plus the data-directory lock.
//!
//! The store's locks are in-process only, so two processes on one data directory would
//! corrupt it; [`DataDirLock`] refuses the second one.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use store::Store;
use tokio::sync::mpsc;

use crate::binance::{self, month_of_ms};
use crate::bsc_pairs::{self, CycleReport, Options};
use crate::http::{HttpGet, HttpPost};
use crate::rpc_pool::RpcPool;
use crate::token_snapshot::{self, SnapshotSummary};
use crate::{CollectError, Result};

const LOCK_FILE: &str = ".lock";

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
        .segments()
        .iter()
        .filter(|e| e.source == binance::SOURCE && e.kind != binance::KIND_GAP)
        .map(|e| e.cursor_from.available_at_ms)
        .min()
        .map_or_else(|| month_of_ms(now_ms), month_of_ms)
}

async fn sleep_until_stop(total: Duration, stop: &AtomicBool) {
    let end = tokio::time::Instant::now() + total;
    while !stop.load(Ordering::Relaxed) && tokio::time::Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn wait_stop(stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Fetches the closed Binance tail now and then every `every_min` until `stop`. Failures are
/// logged and retried on the next tick; a segment is written atomically, so abandoning a
/// download when `stop` is set loses nothing.
async fn binance_tail<B: HttpGet>(
    store: &Store,
    http: &B,
    cfg: &binance::Config,
    from: (i32, u32),
    every_min: u64,
    stop: &AtomicBool,
) -> usize {
    let mut runs = 0;
    while !stop.load(Ordering::Relaxed) {
        let fetch = binance::collect_binance(store, http, cfg, from, now_ms());
        let outcome = tokio::select! {
            r = fetch => Some(r),
            () = wait_stop(stop) => None,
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
        sleep_until_stop(Duration::from_secs(every_min.max(1) * 60), stop).await;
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
}
