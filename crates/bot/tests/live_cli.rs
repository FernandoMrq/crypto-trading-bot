#![cfg(feature = "live")]
#![allow(clippy::unwrap_used)]
//! `cryptobot live status` on the shipped configuration: sending is disabled and says why.

use std::process::Command;

#[test]
fn status_on_the_shipped_config_reports_sending_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_cryptobot"))
        .args(["live", "status", "--live-config"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../config/live.toml"
        ))
        .arg("--journal-dir")
        .arg(tmp.path().join("none"))
        .output()
        .unwrap();

    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("enabled: false"), "{text}");
    assert!(text.contains("sending: refused"), "{text}");
    assert!(text.contains("journal: none"), "{text}");
    assert!(
        !tmp.path().join("none").exists(),
        "status must not create the journal"
    );
}
