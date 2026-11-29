#![allow(clippy::unwrap_used)]
//! Process-level checks of the paper commands: they coexist with a collector that holds
//! the data-dir lock, never write into the store, and the kill switch survives a restart.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use collect::runner::DataDirLock;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_cryptobot"))
}

fn config() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config")
}

/// Every file under `dir` with its length, so a write anywhere shows.
fn tree(dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            let meta = e.metadata().unwrap();
            if meta.is_dir() {
                todo.push(e.path());
            } else {
                out.push((e.path(), meta.len()));
            }
        }
    }
    out.sort();
    out
}

fn ok(out: &Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn paper_runs_beside_a_collector_holding_the_lock_and_writes_nothing_to_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let _held = DataDirLock::acquire(&data).unwrap();
    let before = tree(&data);
    let out_dir = dir.path().join("run");

    let out = bin()
        .args(["paper", "--strategy", "no_trade", "--data-dir"])
        .arg(&data)
        .arg("--out")
        .arg(&out_dir)
        .args(["--from", "2026-11-01", "--until", "2026-11-01T00:01:00Z"])
        .args(["--lag-secs", "0", "--config-dir"])
        .arg(config())
        .output()
        .unwrap();
    let stdout = ok(&out);

    assert!(stdout.contains("stopped:"), "{stdout}");
    assert_eq!(tree(&data), before, "the store folder must be untouched");
    assert!(out_dir.join("audit.jsonl").is_file());
    assert!(out_dir.join("status.json").is_file());
}

#[test]
fn stop_and_resume_set_and_clear_the_flag_and_status_shows_it() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let run = dir.path().join("run");
    let args = |cmd: &str| {
        let mut c = bin();
        c.arg(cmd).arg("--data-dir").arg(&data);
        c
    };
    ok(&bin()
        .args(["paper", "--strategy", "no_trade", "--data-dir"])
        .arg(&data)
        .arg("--out")
        .arg(&run)
        .args(["--from", "2026-11-01", "--until", "2026-11-01T00:00:30Z"])
        .args(["--lag-secs", "0", "--config-dir"])
        .arg(config())
        .output()
        .unwrap());
    let status = |c: &mut Command| ok(&c.arg("--run-dir").arg(&run).output().unwrap());

    assert!(status(&mut args("status")).contains("kill switch: clear"));
    let mut stop = args("stop");
    let said = ok(&stop.arg("--config-dir").arg(config()).output().unwrap());
    assert!(said.contains("kill switch set"), "{said}");
    assert!(data.join("paper/kill_switch.json").is_file());
    let shown = status(&mut args("status"));
    assert!(shown.contains("kill switch: SET"), "{shown}");
    assert!(shown.contains("mode: paper"), "{shown}");
    let mut resume = args("resume");
    ok(&resume.arg("--config-dir").arg(config()).output().unwrap());
    assert!(status(&mut args("status")).contains("kill switch: clear"));
    let alerts = std::fs::read_to_string(data.join("paper/alerts.log")).unwrap();
    assert!(alerts.contains("kill_switch") && alerts.contains("SET") && alerts.contains("CLEARED"));
}
