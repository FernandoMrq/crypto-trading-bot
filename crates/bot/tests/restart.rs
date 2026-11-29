#![allow(clippy::unwrap_used)]
//! Process-level guards around the data directory. The kill-and-restart collector tests
//! against a fake chain live in `crates/collect/tests/bsc_pairs.rs`.

use std::process::Command;

use collect::runner::DataDirLock;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_cryptobot"))
}

#[test]
fn commands_refuse_a_directory_another_process_holds() {
    let dir = tempfile::tempdir().unwrap();
    let _held = DataDirLock::acquire(dir.path()).unwrap();
    let cfg = dir.path().join("binance.toml");
    std::fs::write(&cfg, "symbols = [\"BNBUSDT\"]\ninterval = \"1m\"\n").unwrap();
    let data = dir.path().to_str().unwrap();
    let cfg = cfg.to_str().unwrap();
    let cases: [Vec<&str>; 2] = [
        vec![
            "collect",
            "binance",
            "--from",
            "2026-11",
            "--config",
            cfg,
            "--data-dir",
            data,
        ],
        vec!["data", "rebuild", "--data-dir", data],
    ];
    for args in cases {
        let out = bin().args(&args).output().unwrap();
        assert!(!out.status.success(), "{args:?} started");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("another cryptobot process"), "{args:?}: {err}");
    }
}

#[test]
fn report_reads_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let out = bin()
        .args(["data", "report", "--data-dir", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}
