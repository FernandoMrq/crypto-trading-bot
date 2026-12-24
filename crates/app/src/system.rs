//! Everything the window reads: the data folder, the gate's files and two fixed commands.
//! Nothing here writes; what the window can change is in `controls`.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use bot_core::{Cursor, Kline, PairEvent, PairEventKind, Table, TokenSnapshot};
use exec::{KillSwitch, PaperStatus, newest_run};
use store::{PartCache, Tail, newest_available_at, scan_range_at};

use crate::audit::{AuditTail, Ledger, read_real};
use crate::health::{AlertLine, Disk, Pace, Service, Snapshot};
use crate::jobs;
use crate::live_gate::{self, Files};
use crate::money::{self, Amounts, PRICE_MAX_AGE_MS, Prices, Start};
use crate::robots::{self, ROBOTS};
use crate::wallet::{self, Book};

pub const COLLECTOR_UNIT: &str = "cryptobot-collect.service";
pub const PAPER_UNIT: &str = "cryptobot-paper.service";
/// Where the second run writes, beside `paper`: its log, status, `real.jsonl` and wallet.
pub const PROOF_DIR: &str = "paper-real";
/// The only two programs the window runs, by full path: nothing on `PATH` stands in.
pub const SYSTEMCTL: &str = "/usr/bin/systemctl";
pub const DF: &str = "/usr/bin/df";
/// `systemctl show` and `df` answer at once or something is stuck.
pub const READ_LIMIT: Duration = Duration::from_secs(10);
/// A start waits up to 300 s for the clock (`TimeoutStartSec=360`) and a restart stops
/// first (`TimeoutStopSec=120`): the units' own limits, and some slack.
pub const SERVICE_LIMIT: Duration = Duration::from_secs(500);
/// Only the end of an alert file is read, however long it grew.
const ALERT_TAIL_BYTES: u64 = 16 * 1024;
const ALERTS_SHOWN: usize = 3;
/// How much of the price history one step reads: a first reading of days is taken in
/// steps, so it never holds the screen.
const PRICE_STEP_MS: i64 = 6 * 60 * 60 * 1000;
/// The collector may store a row after newer ones; the paper feed waits 90 s for it. Now
/// and then this much of what arrived is read again, which costs too much to do each time.
const PRICE_LATE_MS: i64 = 2 * 60 * 1000;
const PRICE_SWEEP_MS: i64 = 30 * 1000;

/// Where a token's snapshot is looked for around its purchase.
const SNAPSHOT_BEFORE_MS: i64 = 10 * 60 * 1000;
const SNAPSHOT_AFTER_MS: i64 = 60 * 1000;
/// How far back the newest BNB candle is looked for without a history.
const PRICE_NOW_MS: i64 = 5 * 60 * 1000;

/// Runs a program and returns its stdout, or what it said went wrong, giving up after
/// `limit`; the one seam tests replace.
pub trait System {
    fn output(&self, program: &str, args: &[&OsStr], limit: Duration) -> Result<String, String>;
}

#[derive(Clone, Copy)]
pub struct Host;

impl System for Host {
    fn output(&self, program: &str, args: &[&OsStr], limit: Duration) -> Result<String, String> {
        let failed = |e: std::io::Error| format!("{program}: {e}");
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(failed)?;
        // Read while it runs: a full pipe would stop it.
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().map_err(failed)? {
                break status;
            }
            if started.elapsed() >= limit {
                let _ = child.kill();
                // Reaped aside: a child stuck in the kernel does not die at once.
                std::thread::spawn(move || child.wait());
                return Err(format!(
                    "{program}: sem resposta em {} s; o comando foi encerrado",
                    limit.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // Bounded too: something the program started may still hold the pipe.
        let said = |pipe: Receiver<Vec<u8>>| {
            let bytes = pipe
                .recv_timeout(Duration::from_secs(1))
                .unwrap_or_default();
            String::from_utf8_lossy(&bytes).into_owned()
        };
        if status.success() {
            return Ok(said(stdout));
        }
        let said = said(stderr).trim().to_owned();
        Err(if said.is_empty() {
            format!("{program}: {status}")
        } else {
            said
        })
    }
}

/// The bytes of `pipe`, sent once it is closed.
fn drain(pipe: Option<impl Read + Send + 'static>) -> Receiver<Vec<u8>> {
    let (done, bytes) = mpsc::channel();
    std::thread::spawn(move || {
        let mut all = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut all);
        }
        // Nobody waits for a command that was given up on.
        let _ = done.send(all);
    });
    bytes
}

pub struct Reader<S> {
    system: S,
    files: Files,
    tails: [Tail; 3],
    /// One per run folder: the current one is on screen, all of them count for the gate.
    audits: BTreeMap<PathBuf, AuditTail>,
    total_differs_since: Option<i64>,
    candles: PartCache,
    history: Option<History>,
    newest_candle_ms: Option<i64>,
    pace: Pace,
    proof_audit: AuditTail,
    proof_pace: Pace,
    proof_differs_since: Option<i64>,
}

/// The BNB price over the current run, read once and then only what arrived since.
struct History {
    /// Oldest instant asked for.
    from_ms: i64,
    /// Candles that arrived up to here were read.
    read_ms: i64,
    /// When late ones were last looked for, on the same clock.
    swept_ms: i64,
    /// The first reading reached the present.
    complete: bool,
    prices: Prices,
}

impl<S: System> Reader<S> {
    pub fn new(system: S, files: Files) -> Self {
        Self {
            system,
            files,
            tails: Default::default(),
            audits: BTreeMap::new(),
            total_differs_since: None,
            candles: PartCache::default(),
            history: None,
            newest_candle_ms: None,
            pace: Pace::default(),
            proof_audit: AuditTail::default(),
            proof_pace: Pace::default(),
            proof_differs_since: None,
        }
    }

    pub fn read(&mut self, now_ms: i64) -> Snapshot {
        let root = self.files.data.clone();
        let paper = root.join("paper");
        let run_dir = newest_run(&paper, now_ms);
        let units: Vec<&str> = [COLLECTOR_UNIT]
            .into_iter()
            .chain(ROBOTS.iter().map(|robot| robot.unit))
            .collect();
        let services = show(&self.system, &units).ok();
        let [events, candles, snapshots] = &mut self.tails;
        let newest = |table, tail| {
            newest_available_at(&root, table, now_ms, tail)
                .ok()
                .flatten()
        };
        let newest_event_ms = newest(Table::PairEvents, events);
        let newest_candle_ms = newest(Table::Klines, candles);
        let newest_snapshot_ms = newest(Table::TokenSnapshots, snapshots);
        // The status before the log: the bot writes the log first, so the log is never behind.
        let run = run_dir.as_deref().and_then(|d| PaperStatus::read(d).ok());
        let (runs, ledger) = read_runs(&mut self.audits, &paper, run_dir.as_deref());
        let gate = live_gate::requirements(&self.files, &runs, ledger.as_deref(), now_ms);
        let paper_unit = service(services.as_deref(), PAPER_UNIT);
        let from_ms = ledger
            .as_deref()
            .and_then(|l| l.run.as_ref())
            .map(|r| r.from_ms);
        let rebuild = run
            .as_ref()
            .and_then(|r| self.pace.rebuild(r, paper_unit.as_ref(), from_ms, now_ms));
        let differs = rebuild.is_none() && differs(run.as_ref(), ledger.as_deref());
        self.newest_candle_ms = newest_candle_ms;
        let (amounts, book) = self.figures(ledger.as_deref(), &paper, run_dir.as_deref());
        self.total_differs_since = differs.then(|| self.total_differs_since.unwrap_or(now_ms));
        let robots = Arc::new(self.robots(services.as_deref(), now_ms));
        Snapshot {
            robots,
            run,
            ledger,
            total_differs_since: self.total_differs_since,
            rebuild,
            read_ms: now_ms,
            newest_event_ms,
            newest_candle_ms,
            newest_snapshot_ms,
            collector: service(services.as_deref(), COLLECTOR_UNIT),
            paper: paper_unit,
            amounts,
            book,
            disk: disk(&self.system, &self.files.data),
            jobs: jobs::read(&self.system, &root),
            buys_paused: KillSwitch::new(&paper).is_set(),
            // `cryptobot stop` and `resume` write beside the runs, the run inside its folder.
            alerts: run_dir.and_then(|run| alerts(&[run, paper])),
            gate,
            proof: self.proof(now_ms),
        }
    }

    fn robots(&self, services: Option<&str>, now_ms: i64) -> robots::Reading {
        let folder = self.files.data.join("robots");
        let data = ROBOTS.each_ref().map(|robot| {
            if robot.is_new_coins() {
                robots::Data::default()
            } else {
                robots::read(&folder.join(robot.id))
            }
        });
        let priced = data.iter().any(|d| d.status.is_some());
        robots::Reading {
            services: ROBOTS.each_ref().map(|robot| service(services, robot.unit)),
            bnb: priced.then(|| self.bnb_price(now_ms)).flatten(),
            data,
        }
    }

    /// The newest BNB price no older than a day: from the history, or from the last minutes
    /// of candles while there is none.
    fn bnb_price(&self, now_ms: i64) -> Option<f64> {
        let history = self.history.as_ref().filter(|h| h.complete);
        if let Some(price) = history.and_then(|h| money::price_at(&h.prices, now_ms)) {
            return Some(price);
        }
        let newest = self.newest_candle_ms?;
        let after = newest.saturating_sub(PRICE_NOW_MS);
        let prices = self.scan_bnb(after, newest)?.into_iter().collect();
        money::price_at(&prices, now_ms)
    }

    /// BNB's 1 min closes that arrived in the span, each with its own time.
    fn scan_bnb(&self, after_ms: i64, to_ms: i64) -> Option<Vec<(i64, f64)>> {
        let candles = scan_range_at(
            &self.files.data,
            &self.candles,
            Cursor::end_of(after_ms),
            Cursor::end_of(to_ms),
            // There are 1 s candles too, sixty times as many.
            |k: &Kline| k.symbol == "BNBUSDT" && k.interval == "1m",
        )
        .ok()?;
        let priced = candles.into_iter().filter_map(|candle| {
            let price = candle.close.parse::<f64>().ok()?;
            (price.is_finite() && price > 0.0).then_some((candle.close_time_ms, price))
        });
        Some(priced.collect())
    }

    /// The second run, read as the first one is, under the wallet of its own folder.
    fn proof(&mut self, now_ms: i64) -> Option<Arc<Snapshot>> {
        let dir = self.files.data.join(PROOF_DIR);
        // The status before the log, as for the first run.
        let run = PaperStatus::read(&dir).ok()?;
        let ledger = self.proof_audit.read(&dir.join("audit.jsonl")).ok();
        let from_ms = ledger
            .as_deref()
            .and_then(|l| l.run.as_ref())
            .map(|r| r.from_ms);
        // Its unit is not read: a silent status says it stopped.
        let rebuild = self.proof_pace.rebuild(&run, None, from_ms, now_ms);
        let differs = rebuild.is_none() && differs(Some(&run), ledger.as_deref());
        self.proof_differs_since = differs.then(|| self.proof_differs_since.unwrap_or(now_ms));
        let (amounts, book) = self.figures(ledger.as_deref(), &dir, Some(&dir));
        Some(Arc::new(Snapshot {
            read_ms: now_ms,
            run: Some(run),
            ledger,
            amounts,
            book,
            total_differs_since: self.proof_differs_since,
            rebuild,
            buys_paused: KillSwitch::new(&self.files.data.join("paper")).is_set(),
            ..Snapshot::default()
        }))
    }

    /// The run's amounts as the bot holds them, and as the wallet kept in `folder` counts
    /// them, with the real check of `run_dir`.
    fn figures(
        &mut self,
        ledger: Option<&Ledger>,
        folder: &Path,
        run_dir: Option<&Path>,
    ) -> (Option<Arc<Amounts>>, Option<Arc<Book>>) {
        let stored = wallet::read(folder);
        let real = run_dir
            .and_then(|d| read_real(&d.join("real.jsonl")))
            .map(Arc::new);
        ledger
            .map(|ledger| {
                let prices = self.prices_for(ledger);
                let all = money::convert(ledger, prices, Start::default(), None);
                let book = wallet::book(ledger, stored, prices, real);
                (Arc::new(all), Arc::new(book))
            })
            .unzip()
    }

    /// The history `ledger` is priced with, caught up; `None` while it is first read.
    fn prices_for(&mut self, ledger: &Ledger) -> Option<&Prices> {
        let started = ledger.run.as_ref()?.from_ms;
        let from_ms = started.saturating_sub(PRICE_MAX_AGE_MS);
        if self.history.as_ref().is_none_or(|h| from_ms < h.from_ms) {
            self.history = Some(History {
                from_ms,
                read_ms: from_ms,
                swept_ms: from_ms,
                complete: false,
                prices: Prices::new(),
            });
        }
        // What arrived since the last reading is little: read it before converting.
        if self.history.as_ref().is_some_and(|h| h.complete) {
            while self.read_prices() {}
        }
        self.history
            .as_ref()
            .filter(|h| h.complete)
            .map(|h| &h.prices)
    }

    /// One step of the price history; `true` while the next one should follow at once. The
    /// first reading is done this way, between snapshots, so none waits for it.
    pub fn read_prices(&mut self) -> bool {
        let Some(history) = &mut self.history else {
            return false;
        };
        let newest = self.newest_candle_ms.unwrap_or(history.read_ms);
        let first = !history.complete;
        if newest <= history.read_ms {
            history.complete = true;
            return first;
        }
        let to = newest.min(history.read_ms.saturating_add(PRICE_STEP_MS));
        let sweep = history.complete && to.saturating_sub(history.swept_ms) >= PRICE_SWEEP_MS;
        let after = if sweep {
            history.read_ms.saturating_sub(PRICE_LATE_MS)
        } else {
            history.read_ms
        };
        // A failed reading is tried again with the next snapshot.
        let Some(candles) = self.scan_bnb(after, to) else {
            return false;
        };
        let Some(history) = &mut self.history else {
            return false;
        };
        // Keyed by its own time: an old candle can arrive late.
        history.prices.extend(candles);
        if sweep {
            history.swept_ms = to;
        }
        history.read_ms = to;
        if to < newest {
            return true;
        }
        history.complete = true;
        first
    }
}

/// Free and total bytes of the file system holding `path`, from `df`.
pub fn disk<S: System>(system: &S, path: &Path) -> Option<Disk> {
    let args = [
        OsStr::new("-B1"),
        OsStr::new("--output=avail,size"),
        OsStr::new("--"),
        path.as_os_str(),
    ];
    let text = system.output(DF, &args, READ_LIMIT).ok()?;
    let mut numbers = text.lines().nth(1)?.split_whitespace();
    Some(Disk {
        free: numbers.next()?.parse().ok()?,
        total: numbers.next()?.parse().ok()?,
    })
}

/// The log's total of the day is not the one in the status.
fn differs(run: Option<&PaperStatus>, ledger: Option<&Ledger>) -> bool {
    run.zip(ledger)
        .is_some_and(|(r, l)| r.today_result_wei.parse() != Ok(l.result_since(r.day_start_ms)))
}

/// How many decimals `token` has, from a snapshot taken around its purchase.
///
/// shortcut: scans that stretch of snapshots, seconds on a busy day; index them if it grows.
pub fn token_decimals(root: &Path, cache: &PartCache, token: &str, bought_ms: i64) -> Option<u8> {
    // Snapshots are taken from the pair's creation, minutes before a buy.
    let from_ms = bought_ms.saturating_sub(SNAPSHOT_BEFORE_MS);
    let snapshots = scan_range_at(
        root,
        cache,
        Cursor::end_of(from_ms),
        Cursor::end_of(bought_ms.saturating_add(SNAPSHOT_AFTER_MS)),
        |s: &TokenSnapshot| s.token.eq_ignore_ascii_case(token) && s.decimals.is_some(),
    )
    .ok()?;
    snapshots.last()?.decimals
}

/// The `Sync`s of one pair over a span, oldest first, read without opening a `Store`.
pub fn pair_syncs(
    root: &Path,
    cache: &PartCache,
    pair: &str,
    (from_ms, to_ms): (i64, i64),
) -> Result<Vec<PairEvent>, String> {
    scan_range_at(
        root,
        cache,
        Cursor::end_of(from_ms),
        Cursor::end_of(to_ms),
        |e: &PairEvent| {
            matches!(e.kind, PairEventKind::Sync { .. }) && e.pair.eq_ignore_ascii_case(pair)
        },
    )
    .map_err(|e| e.to_string())
}

/// Every run's log read up to now, and the one of the run on screen.
fn read_runs(
    audits: &mut BTreeMap<PathBuf, AuditTail>,
    paper: &Path,
    current: Option<&Path>,
) -> (Vec<live_gate::Run>, Option<Arc<Ledger>>) {
    let folders = std::fs::read_dir(paper).into_iter().flatten();
    let (mut runs, mut shown, mut seen) = (Vec::new(), None, BTreeMap::new());
    for dir in folders.filter_map(Result::ok).map(|e| e.path()) {
        let mut tail = audits.remove(&dir).unwrap_or_default();
        let ledger = match tail.read(&dir.join("audit.jsonl")) {
            Ok(ledger) => ledger,
            // No log is no run; a log that cannot be read is said.
            Err(e) => {
                if e.kind() != ErrorKind::NotFound && e.kind() != ErrorKind::NotADirectory {
                    runs.push(live_gate::Run {
                        ledger: Arc::default(),
                        last_row_ms: None,
                        unreadable: true,
                    });
                    seen.insert(dir, tail);
                }
                continue;
            }
        };
        if current == Some(dir.as_path()) {
            shown = Some(Arc::clone(&ledger));
        }
        runs.push(live_gate::Run {
            ledger,
            last_row_ms: PaperStatus::read(&dir).ok().and_then(|s| s.last_row_ms),
            unreadable: false,
        });
        seen.insert(dir, tail);
    }
    *audits = seen;
    (runs, shown)
}

/// `systemctl --user show` of units named by the constants above.
pub fn show<S: System>(system: &S, units: &[&str]) -> Result<String, String> {
    let mut args = vec!["--user", "show"];
    args.extend(units);
    args.extend([
        "--timestamp=unix",
        "--property=Id,LoadState,ActiveState,SubState,Result,NRestarts,ActiveEnterTimestamp,UnitFileState",
    ]);
    let args: Vec<&OsStr> = args.into_iter().map(OsStr::new).collect();
    system.output(SYSTEMCTL, &args, READ_LIMIT)
}

/// The block of `unit` in the output of `systemctl show` over several units.
pub fn service(show: Option<&str>, unit: &str) -> Option<Service> {
    let block = show?
        .split("\n\n")
        .find(|block| block.lines().any(|l| l.strip_prefix("Id=") == Some(unit)))?;
    let get = |key: &str| {
        block
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .unwrap_or_default()
    };
    Some(Service {
        load_state: get("LoadState").into(),
        active_state: get("ActiveState").into(),
        sub_state: get("SubState").into(),
        result: get("Result").into(),
        restarts: get("NRestarts").parse().unwrap_or(0),
        since_ms: get("ActiveEnterTimestamp")
            .strip_prefix('@')
            .and_then(|s| s.parse::<i64>().ok())
            .map(|s| s.saturating_mul(1000)),
        unit_file_state: get("UnitFileState").into(),
    })
}

/// The newest alerts of the `alerts.log` in each folder, oldest first. A folder without the
/// file has raised none; `None` means a file exists but cannot be read.
fn alerts(dirs: &[PathBuf]) -> Option<Vec<AlertLine>> {
    let mut all = Vec::new();
    for dir in dirs {
        let text = match tail(&dir.join("alerts.log")) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        // A half-written or cut line does not parse and is left out.
        all.extend(text.lines().filter_map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).ok()?;
            Some(AlertLine {
                at_ms: v["at_ms"].as_i64()?,
                kind: v["kind"].as_str()?.into(),
                text: v["text"].as_str()?.into(),
                count: 1,
            })
        }));
    }
    all.sort_by_key(|a| a.at_ms);
    let mut grouped: Vec<AlertLine> = Vec::new();
    for alert in all {
        match grouped.last_mut() {
            Some(last) if last.kind == alert.kind && last.text == alert.text => {
                last.count += 1;
                last.at_ms = alert.at_ms;
            }
            _ => grouped.push(alert),
        }
    }
    grouped.drain(..grouped.len().saturating_sub(ALERTS_SHOWN));
    Some(grouped)
}

fn tail(path: &Path) -> std::io::Result<String> {
    let mut file = exec::open_regular(path)?;
    let from = file.metadata()?.len().saturating_sub(ALERT_TAIL_BYTES);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(ALERT_TAIL_BYTES).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    struct Fake;

    impl System for Fake {
        fn output(
            &self,
            program: &str,
            args: &[&OsStr],
            limit: Duration,
        ) -> Result<String, String> {
            assert_eq!(limit, READ_LIMIT);
            match program {
                SYSTEMCTL => {
                    assert_eq!(args[..2], ["--user", "show"]);
                    Ok(format!(
                        "Id={PAPER_UNIT}\nActiveState=failed\n\nId={COLLECTOR_UNIT}\n\
                         LoadState=loaded\nActiveState=active\nNRestarts=2\n\
                         ActiveEnterTimestamp=@100\n"
                    ))
                }
                DF => Ok("Avail 1B-blocks\n5 9\n".into()),
                other => panic!("unexpected command {other}"),
            }
        }
    }

    fn files(dir: &Path) -> Files {
        Files {
            repo: dir.join("repo"),
            data: dir.to_path_buf(),
            keystore: dir.join("wallet.keystore.json"),
        }
    }

    #[test]
    fn an_empty_data_folder_reads_as_no_data() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Reader::new(Fake, files(dir.path())).read(1_000);
        assert_eq!(
            (s.newest_event_ms, s.newest_candle_ms, s.run, s.alerts),
            (None, None, None, None)
        );
        assert_eq!(s.disk, Some(Disk { free: 5, total: 9 }));
        let collector = s.collector.unwrap();
        assert_eq!((collector.restarts, collector.since_ms), (2, Some(100_000)));
        assert_eq!(s.paper.unwrap().active_state, "failed");
    }

    #[test]
    fn a_command_that_does_not_end_is_killed_at_its_limit() {
        let args = [OsStr::new("30")];
        let started = Instant::now();

        let said = Host.output("/usr/bin/sleep", &args, Duration::from_millis(200));

        assert!(said.unwrap_err().contains("encerrado"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_log_that_cannot_be_read_makes_the_counts_unreadable() {
        let dir = tempfile::TempDir::new().unwrap();
        let run = dir.path().join("paper/1-model_signal");
        // A folder where the log goes: there, and not a file.
        std::fs::create_dir_all(run.join("audit.jsonl")).unwrap();

        let s = Reader::new(Fake, files(dir.path())).read(1_000);

        for line in &s.gate[..2] {
            assert_eq!(line.met, live_gate::Met::Unreadable);
            assert!(line.value.contains("não pôde ser lido"), "{line:?}");
        }
    }

    #[test]
    fn the_price_history_is_read_once_and_takes_an_old_candle_that_arrives_late() {
        const HOUR: i64 = 60 * 60 * 1000;
        const BNB: i128 = 1_000_000_000_000_000_000;
        let from = 1_800_000_000_000;
        let dir = tempfile::tempdir().unwrap();
        let candle = |closed: i64, arrived: i64, interval: &str, close: &str| Kline {
            symbol: "BNBUSDT".into(),
            interval: interval.into(),
            open_time_ms: closed - 59_999,
            close_time_ms: closed,
            open: close.into(),
            high: close.into(),
            low: close.into(),
            close: close.into(),
            volume: "1".into(),
            quote_volume: "1".into(),
            trades: 1,
            source: bot_core::KlineSource::Rest,
            event_time_ms: closed,
            available_at_ms: arrived,
            seq: 0,
        };
        let store = store::Store::open(dir.path()).unwrap();
        let first = candle(from, from, "1m", "500");
        let seconds = candle(from + 1, from + 1, "1s", "1");
        let last = candle(from + 20 * HOUR, from + 20 * HOUR, "1m", "600");
        store.append(&[first, seconds, last]).unwrap();
        let mut ledger = Ledger::default();
        ledger.run = Some(crate::audit::RunStart {
            from_ms: from,
            ..Default::default()
        });
        ledger.results = vec![crate::audit::tests::settled(from + 10 * HOUR, BNB)];
        let mut reader = Reader::new(Fake, files(dir.path()));
        let converted = |reader: &mut Reader<Fake>, ledger: &Ledger| {
            reader.newest_candle_ms = newest_available_at(
                dir.path(),
                Table::Klines,
                from + 40 * HOUR,
                &mut Tail::default(),
            )
            .unwrap();
            let prices = reader.prices_for(ledger);
            money::convert(ledger, prices, Start::default(), None)
        };

        // Nothing waits for the history: the first answer says it is being read.
        assert_eq!(converted(&mut reader, &ledger).rates, money::Rates::Loading);
        let mut steps = 1;
        while reader.read_prices() {
            steps += 1;
        }
        assert!(steps > 3, "{steps}");
        let before = converted(&mut reader, &ledger);
        assert_eq!(before.rates, money::Rates::Ready);
        // The candle of 500, not the 1 s one and not the later one.
        assert_eq!(before.net.micro_usdt, 500_000_000);

        // Written a minute behind the newest row already read: the collector does that.
        let slow = candle(from + 8 * HOUR, from + 20 * HOUR - 60_000, "1m", "520");
        let next = candle(from + 20 * HOUR + 1, from + 20 * HOUR + 1, "1s", "1");
        store.append(&[slow, next]).unwrap();
        assert_eq!(converted(&mut reader, &ledger).net.micro_usdt, 520_000_000);

        // A candle of nine hours in, written long after.
        let late = candle(from + 9 * HOUR, from + 30 * HOUR, "1m", "550");
        store.append(&[late]).unwrap();
        assert_eq!(converted(&mut reader, &ledger).net.micro_usdt, 550_000_000);
    }

    #[test]
    fn half_written_files_are_skipped_not_fatal() {
        let dir = tempfile::TempDir::new().unwrap();
        let run = dir.path().join("paper/1-model_signal");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("status.json"), "{\"mode\": \"pap").unwrap();
        let line = |at: i64| format!("{{\"at_ms\":{at},\"kind\":\"data_gap\",\"text\":\"g\"}}\n");
        std::fs::write(
            run.join("alerts.log"),
            format!("{}{}{{\"at_ms\":3,\"ki", line(1), line(2)),
        )
        .unwrap();

        let s = Reader::new(Fake, files(dir.path())).read(1_000);

        assert_eq!(s.run, None);
        let alerts = s.alerts.unwrap();
        assert_eq!((alerts.len(), alerts[0].at_ms, alerts[0].count), (1, 2, 2));
    }

    #[test]
    fn a_day_total_that_stays_different_from_the_status_keeps_its_first_instant() {
        use crate::audit::tests::{FIXTURE, FIXTURE_DAY_START, FIXTURE_TODAY_WEI};

        let dir = tempfile::TempDir::new().unwrap();
        let run = dir.path().join("paper/1-filtered_new_pair");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("audit.jsonl"), FIXTURE).unwrap();
        let status = |wei: i128| {
            let json = format!(
                r#"{{"mode":"paper","run_id":"1","state":"stopped","strategy":"s",
                "strategy_version":"1","model":"none","started_ms":1,"updated_ms":1,
                "event_ms":null,"last_row_ms":null,"open_positions":[],
                "day_start_ms":{FIXTURE_DAY_START},"today_result_wei":"{wei}"}}"#
            );
            std::fs::write(run.join("status.json"), json).unwrap();
        };
        let mut reader = Reader::new(Fake, files(dir.path()));

        status(FIXTURE_TODAY_WEI);
        assert_eq!(reader.read(1_000).total_differs_since, None);
        status(1);
        assert_eq!(reader.read(2_000).total_differs_since, Some(2_000));
        assert_eq!(reader.read(9_000).total_differs_since, Some(2_000));
        status(FIXTURE_TODAY_WEI);
        assert_eq!(reader.read(10_000).total_differs_since, None);
    }
}
