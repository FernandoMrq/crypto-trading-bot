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

/// The fixture ONNX graph with its card patched to the shipped feature manifest, so tests
/// exercise `model_signal` loading without a trained model artifact.
fn model_fixture(dir: &Path) -> PathBuf {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../model/tests/fixtures");
    let features = std::fs::read_to_string(config().join("features.toml")).unwrap();
    let set = sim::dataset::feature_set_from_toml(&features).unwrap();
    let sha = sim::dataset::feature_manifest_sha256(set.manifest());
    std::fs::create_dir_all(dir).unwrap();
    std::fs::copy(fixture.join("model.onnx"), dir.join("model.onnx")).unwrap();
    let mut card: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture.join("model.json")).unwrap()).unwrap();
    card["features"] = serde_json::json!(set.manifest().names().collect::<Vec<_>>());
    card["feature_manifest_sha256"] = serde_json::json!(sha);
    card["required_features"] = serde_json::json!(["age_blocks", "liquidity_bnb"]);
    card["input_range"] = serde_json::json!({});
    card["model_id"] = serde_json::json!("gbt-fixture-f1-c0fe8113");
    std::fs::write(
        dir.join("model.json"),
        serde_json::to_vec_pretty(&card).unwrap(),
    )
    .unwrap();
    dir.to_path_buf()
}

#[test]
fn paper_model_signal_loads_the_model_and_reports_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let model = model_fixture(&dir.path().join("model"));
    let run = dir.path().join("run");

    let out = bin()
        .args(["paper", "--strategy", "model_signal", "--data-dir"])
        .arg(&data)
        .arg("--out")
        .arg(&run)
        .arg("--model-dir")
        .arg(&model)
        .arg("--laya-url")
        .arg("http://127.0.0.1:9")
        .arg("--laya-revision")
        .arg("rev-test")
        .args(["--from", "2026-11-01", "--until", "2026-11-01T00:01:00Z"])
        .args(["--lag-secs", "0", "--config-dir"])
        .arg(config())
        .output()
        .unwrap();
    let stdout = ok(&out);
    assert!(stdout.contains("stopped:"), "{stdout}");

    let status: serde_json::Value =
        serde_json::from_slice(&std::fs::read(run.join("status.json")).unwrap()).unwrap();
    assert_eq!(status["strategy"], "model_signal");
    assert_eq!(status["model"], "gbt-fixture-f1-c0fe8113");

    let audit = std::fs::read_to_string(run.join("audit.jsonl")).unwrap();
    let start: serde_json::Value = serde_json::from_str(audit.lines().next().unwrap()).unwrap();
    assert_eq!(start["kind"], "run_start");
    assert_eq!(start["model"], "gbt-fixture-f1-c0fe8113");
}

#[test]
fn paper_model_signal_requires_a_model_dir() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let out = bin()
        .args(["paper", "--strategy", "model_signal", "--data-dir"])
        .arg(&data)
        .args(["--from", "2026-11-01", "--until", "2026-11-01T00:01:00Z"])
        .args(["--lag-secs", "0", "--config-dir"])
        .arg(config())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("model_signal needs --model-dir"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn paper_model_signal_validates_laya_advisor_flags() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let model = model_fixture(&dir.path().join("model"));
    let base = || {
        let mut cmd = bin();
        cmd.args(["paper", "--strategy", "model_signal", "--data-dir"])
            .arg(&data)
            .arg("--model-dir")
            .arg(&model)
            .args(["--from", "2026-11-01", "--until", "2026-11-01T00:01:00Z"])
            .args(["--lag-secs", "0", "--config-dir"])
            .arg(config());
        cmd
    };

    let no_revision = base()
        .arg("--laya-url")
        .arg("http://127.0.0.1:9")
        .output()
        .unwrap();
    assert!(!no_revision.status.success());
    assert!(
        String::from_utf8_lossy(&no_revision.stderr).contains("--laya-url needs --laya-revision"),
        "{}",
        String::from_utf8_lossy(&no_revision.stderr)
    );

    let bad_url = base()
        .args(["--laya-url", "ftp://127.0.0.1:9", "--laya-revision", "rev"])
        .output()
        .unwrap();
    assert!(!bad_url.status.success());
    assert!(
        String::from_utf8_lossy(&bad_url.stderr).contains("must start with http://"),
        "{}",
        String::from_utf8_lossy(&bad_url.stderr)
    );
}

#[test]
fn paper_compare_model_signal_uses_the_model_dir() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let model = model_fixture(&dir.path().join("model"));
    let run = dir.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let audit = concat!(
        "{\"mode\":\"paper\",\"kind\":\"run_start\",\"from_ms\":1000,",
        "\"strategy\":\"model_signal\"}\n",
        "{\"mode\":\"paper\",\"kind\":\"run_end\",\"last_event_ms\":1000,\"ok\":true}\n"
    );
    std::fs::write(run.join("audit.jsonl"), audit).unwrap();

    let missing = bin()
        .args(["paper-compare", "--run-dir"])
        .arg(&run)
        .arg("--data-dir")
        .arg(&data)
        .arg("--config-dir")
        .arg(config())
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("model_signal needs --model-dir"),
        "{}",
        String::from_utf8_lossy(&missing.stderr)
    );

    let out = bin()
        .args(["paper-compare", "--run-dir"])
        .arg(&run)
        .arg("--data-dir")
        .arg(&data)
        .arg("--model-dir")
        .arg(&model)
        .arg("--laya-url")
        .arg("http://127.0.0.1:9")
        .arg("--laya-revision")
        .arg("rev-test")
        .arg("--config-dir")
        .arg(config())
        .output()
        .unwrap();
    let stdout = ok(&out);
    assert!(stdout.contains("no differences"), "{stdout}");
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

#[test]
fn status_prefers_the_running_run_over_a_stopped_one_with_a_future_name() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let write = |run_id: &str, state: &str, updated_ms: i64| {
        let run = data.join("paper").join(run_id);
        std::fs::create_dir_all(&run).unwrap();
        let status = serde_json::json!({
            "mode": "paper", "run_id": run_id, "state": state, "strategy": "no_trade",
            "strategy_version": "1", "model": "none", "started_ms": 0, "updated_ms": updated_ms,
            "event_ms": null, "last_row_ms": null, "open_positions": [], "day_start_ms": 0,
            "today_result_wei": "0",
        });
        std::fs::write(run.join("status.json"), status.to_string()).unwrap();
    };
    let status = || {
        ok(&bin()
            .args(["status", "--data-dir"])
            .arg(&data)
            .output()
            .unwrap())
    };

    write("9000000000000-no_trade", "stopped", 0);
    write("1000-no_trade", "running", now);
    let shown = status();
    assert!(shown.contains("(running, run 1000-no_trade)"), "{shown}");

    // With nothing running, the newest stopped run is shown.
    write("1000-no_trade", "stopped", now);
    let shown = status();
    assert!(
        shown.contains("(stopped, run 9000000000000-no_trade)"),
        "{shown}"
    );

    // A crashed run still says running; its old status does not hide a newer stopped run.
    write("1000-no_trade", "running", 0);
    let shown = status();
    assert!(
        shown.contains("(stopped, run 9000000000000-no_trade)"),
        "{shown}"
    );

    // Nor does one that crashed under a clock 17 hours ahead hide the live run.
    write("1000-no_trade", "running", now);
    write("9500000000000-no_trade", "running", now + 17 * 3_600_000);
    let shown = status();
    assert!(shown.contains("(running, run 1000-no_trade)"), "{shown}");
}
