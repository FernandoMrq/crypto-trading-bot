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

use bot_core::{Cursor, PairEvent, PairEventKind, Table};
use exec::{KillSwitch, PaperStatus, newest_run};
use store::{PartCache, Tail, newest_available_at, scan_range_at};

use crate::audit::{AuditTail, Ledger};
use crate::health::{AlertLine, Disk, Service, Snapshot};
use crate::live_gate::{self, Files};

pub const COLLECTOR_UNIT: &str = "cryptobot-collect.service";
pub const PAPER_UNIT: &str = "cryptobot-paper.service";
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
}

impl<S: System> Reader<S> {
    pub fn new(system: S, files: Files) -> Self {
        Self {
            system,
            files,
            tails: Default::default(),
            audits: BTreeMap::new(),
            total_differs_since: None,
        }
    }

    pub fn read(&mut self, now_ms: i64) -> Snapshot {
        let root = self.files.data.clone();
        let paper = root.join("paper");
        let run_dir = newest_run(&paper, now_ms);
        let services = show(&self.system, &[COLLECTOR_UNIT, PAPER_UNIT]).ok();
        let [events, candles, snapshots] = &mut self.tails;
        let newest = |table, tail| {
            newest_available_at(&root, table, now_ms, tail)
                .ok()
                .flatten()
        };
        // The status before the log: the bot writes the log first, so the log is never behind.
        let run = run_dir.as_deref().and_then(|d| PaperStatus::read(d).ok());
        let (runs, ledger) = read_runs(&mut self.audits, &paper, run_dir.as_deref());
        let gate = live_gate::requirements(&self.files, &runs, ledger.as_deref(), now_ms);
        let differs = run
            .as_ref()
            .zip(ledger.as_deref())
            .is_some_and(|(r, l)| r.today_result_wei.parse() != Ok(l.result_since(r.day_start_ms)));
        self.total_differs_since = differs.then(|| self.total_differs_since.unwrap_or(now_ms));
        Snapshot {
            run,
            ledger,
            total_differs_since: self.total_differs_since,
            read_ms: now_ms,
            newest_event_ms: newest(Table::PairEvents, events),
            newest_candle_ms: newest(Table::Klines, candles),
            newest_snapshot_ms: newest(Table::TokenSnapshots, snapshots),
            collector: service(services.as_deref(), COLLECTOR_UNIT),
            paper: service(services.as_deref(), PAPER_UNIT),
            disk: self.disk(),
            buys_paused: KillSwitch::new(&paper).is_set(),
            // `cryptobot stop` and `resume` write beside the runs, the run inside its folder.
            alerts: run_dir.and_then(|run| alerts(&[run, paper])),
            gate,
        }
    }

    fn disk(&self) -> Option<Disk> {
        let args = [
            OsStr::new("-B1"),
            OsStr::new("--output=avail,size"),
            OsStr::new("--"),
            self.files.data.as_os_str(),
        ];
        let text = self.system.output(DF, &args, READ_LIMIT).ok()?;
        let mut numbers = text.lines().nth(1)?.split_whitespace();
        Some(Disk {
            free: numbers.next()?.parse().ok()?,
            total: numbers.next()?.parse().ok()?,
        })
    }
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
