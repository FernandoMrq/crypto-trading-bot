#![cfg(feature = "live")]
#![allow(clippy::unwrap_used)]
//! `cryptobot live` end to end, without any network beyond a refused local port: status on the
//! shipped and on an approved configuration, the approval itself, status on a journal another
//! process holds, cancel behind the gate, and endpoint redaction.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

const SHIPPED: &str = include_str!("../../../config/live.toml");
const PASSWORD: &str = "cli test password 123";

fn cryptobot(args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cryptobot"));
    cmd.args(args)
        .env_remove("CRYPTOBOT_KEYSTORE_PASSWORD_FILE");
    cmd
}

fn text(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The shipped config, enabled, for `wallet`, with evidence hashes and dirs under `root`.
fn enabled_config(root: &Path, wallet: &str) -> String {
    SHIPPED
        .replace("enabled = false", "enabled = true")
        .replace(
            "wallet_address = \"\"",
            &format!("wallet_address = \"{wallet}\""),
        )
        .replace(
            "verdict_sha256 = \"\"",
            &format!("verdict_sha256 = \"{}\"", "a".repeat(64)),
        )
        .replace(
            "checklist_sha256 = \"\"",
            &format!("checklist_sha256 = \"{}\"", "b".repeat(64)),
        )
        .replace(
            "journal_dir = \"~/.local/state/cryptobot/live\"",
            &format!("journal_dir = \"{}\"", root.join("journal").display()),
        )
        .replace(
            "kill_switch_dir = \"~/.local/share/cryptobot/paper\"",
            &format!("kill_switch_dir = \"{}\"", root.join("kill").display()),
        )
}

#[test]
fn status_on_the_shipped_config_reports_sending_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let out = cryptobot(&["live", "status", "--live-config"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../config/live.toml"
        ))
        .arg("--journal-dir")
        .arg(tmp.path().join("none"))
        .output()
        .unwrap();

    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("enabled: false"), "{stdout}");
    assert!(stdout.contains("sending: refused"), "{stdout}");
    assert!(stdout.contains("journal: none"), "{stdout}");
    assert!(
        !tmp.path().join("none").exists(),
        "status must not create the journal"
    );
}

#[test]
fn approve_prints_only_the_signature_and_any_later_edit_invalidates_it() {
    let tmp = tempfile::tempdir().unwrap();
    let ks = tmp.path().join("keystore");
    let pw = tmp.path().join("pw");
    fs::write(&pw, format!("{PASSWORD}\n")).unwrap();
    fs::set_permissions(&pw, fs::Permissions::from_mode(0o600)).unwrap();
    let new = cryptobot(&["wallet", "new", "--keystore-dir"])
        .arg(&ks)
        .arg("--password-file")
        .arg(&pw)
        .output()
        .unwrap();
    assert!(new.status.success(), "{}", text(&new).1);
    let wallet = text(&new).0.trim().to_owned();
    let cfg_path = tmp.path().join("live.toml");
    let cfg = enabled_config(tmp.path(), &wallet);
    fs::write(&cfg_path, &cfg).unwrap();

    let out = cryptobot(&["live", "approve", "--live-config"])
        .arg(&cfg_path)
        .arg("--keystore-dir")
        .arg(&ks)
        .arg("--password-file")
        .arg(&pw)
        .output()
        .unwrap();

    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    let line = stdout.trim_end();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let sig = line
        .strip_prefix("gate_signature = \"0x")
        .and_then(|s| s.strip_suffix('"'))
        .unwrap();
    assert!(
        sig.len() == 130 && sig.bytes().all(|b| b.is_ascii_hexdigit()),
        "{line}"
    );
    assert!(!stdout.contains(PASSWORD));

    let status = |cfg: &str| {
        fs::write(&cfg_path, cfg).unwrap();
        let out = cryptobot(&["live", "status", "--live-config"])
            .arg(&cfg_path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out).1);
        text(&out).0
    };
    let approved = cfg.replace("gate_signature = \"\"", line);
    assert!(
        status(&approved).contains("sending: allowed"),
        "{}",
        status(&approved)
    );
    let raised = approved.replace(
        "max_spend_per_trade_wei = 10000000000000000",
        "max_spend_per_trade_wei = 10000000000000001",
    );
    assert!(status(&raised).contains("sending: refused"));
}

#[test]
fn status_reads_a_journal_another_process_holds_and_cuts_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("journal");
    let _writer = live::Journal::open(&dir).unwrap(); // holds journal.lock
    let journal = dir.join("journal.jsonl");
    let mut f = fs::OpenOptions::new().append(true).open(&journal).unwrap();
    f.write_all(
        b"{\"at_ms\":1,\"key\":\"k1\",\"state\":\"submitted\",\"nonce\":3}\n{\"at_ms\":2,\"ke",
    )
    .unwrap();
    drop(f);
    let before = fs::read(&journal).unwrap();

    let out = cryptobot(&["live", "status", "--live-config"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../config/live.toml"
        ))
        .arg("--journal-dir")
        .arg(&dir)
        .output()
        .unwrap();

    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stdout.contains("unresolved 1") && stdout.contains("k1 Submitted"),
        "{stdout}"
    );
    assert_eq!(fs::read(&journal).unwrap(), before, "the torn tail was cut");
}

#[test]
fn cancel_goes_through_the_gate_and_refuses_on_the_shipped_config() {
    let out = cryptobot(&["live", "cancel", "somekey", "--live-config"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../config/live.toml"
        ))
        .output()
        .unwrap();

    let (_, stderr) = text(&out);
    assert!(!out.status.success());
    assert!(stderr.contains("disabled"), "{stderr}");
}

#[test]
fn reconcile_errors_name_endpoints_by_host_only() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("live.toml");
    let cfg = enabled_config(tmp.path(), "0x1111111111111111111111111111111111111111").replace(
        "read_urls = [\"https://bsc-rpc.publicnode.com\", \"https://bsc-dataseed1.defibit.io\"]",
        "read_urls = [\"https://127.0.0.1:9/v1/FAKEKEY123?token=FAKEKEY456\"]",
    );
    assert!(cfg.contains("FAKEKEY123"));
    fs::write(&cfg_path, cfg).unwrap();

    let out = cryptobot(&["live", "reconcile", "--live-config"])
        .arg(&cfg_path)
        .output()
        .unwrap();

    let (stdout, stderr) = text(&out);
    assert!(!out.status.success(), "{stdout}");
    assert!(stderr.contains("https://127.0.0.1"), "{stderr}");
    assert!(
        !stderr.contains("FAKEKEY") && !stdout.contains("FAKEKEY"),
        "{stderr}"
    );
}
