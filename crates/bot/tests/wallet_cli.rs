#![cfg(feature = "live")]
#![allow(clippy::unwrap_used)]
//! `cryptobot wallet` end to end: the only thing printed is the address.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

const PASSWORD: &str = "cli test password 123";

fn run(args: &[&str], dir: &Path, password_file: Option<&Path>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cryptobot"));
    cmd.arg("wallet").args(args).arg("--keystore-dir").arg(dir);
    if let Some(f) = password_file {
        cmd.arg("--password-file").arg(f);
    }
    cmd.env_remove("CRYPTOBOT_KEYSTORE_PASSWORD_FILE")
        .output()
        .unwrap()
}

fn has_hex_run(text: &str, len: usize) -> bool {
    text.split(|c: char| !c.is_ascii_hexdigit())
        .any(|run| run.len() >= len)
}

#[test]
fn new_address_check_print_only_the_address() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("keystore");
    let pw = tmp.path().join("pw");
    fs::write(&pw, format!("{PASSWORD}\n")).unwrap();
    fs::set_permissions(&pw, fs::Permissions::from_mode(0o600)).unwrap();

    let new = run(&["new"], &dir, Some(&pw));
    assert!(
        new.status.success(),
        "{}",
        String::from_utf8_lossy(&new.stderr)
    );
    let address = String::from_utf8(new.stdout.clone()).unwrap();
    assert!(address.starts_with("0x") && address.trim().len() == 42);

    for (args, file) in [
        (&["address"][..], None),
        (&["check"][..], Some(pw.as_path())),
    ] {
        let out = run(args, &dir, file);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!has_hex_run(&stderr, 41), "{stderr}");
        assert!(stderr.is_empty(), "{stderr}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), address);
    }
    // A private key is 64 hex digits; the address is 40. Nothing else may be printed.
    for out in [&new.stdout, &new.stderr] {
        let text = String::from_utf8_lossy(out);
        assert!(
            !has_hex_run(text.trim().trim_start_matches("0x"), 41),
            "{text}"
        );
        assert!(!text.contains(PASSWORD));
    }
    assert!(new.stderr.is_empty());

    // A second `new` refuses and prints no address.
    let again = run(&["new"], &dir, Some(&pw));
    assert!(!again.status.success() && again.stdout.is_empty());
}

#[test]
fn wrong_password_and_loose_password_file_fail_without_leaking() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("keystore");
    let pw = tmp.path().join("pw");
    fs::write(&pw, PASSWORD).unwrap();
    fs::set_permissions(&pw, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(run(&["new"], &dir, Some(&pw)).status.success());

    let bad = tmp.path().join("bad");
    fs::write(&bad, "definitely not it").unwrap();
    fs::set_permissions(&bad, fs::Permissions::from_mode(0o600)).unwrap();
    let wrong = run(&["check"], &dir, Some(&bad));
    assert!(!wrong.status.success() && wrong.stdout.is_empty());

    fs::set_permissions(&bad, fs::Permissions::from_mode(0o644)).unwrap();
    let loose = run(&["check"], &dir, Some(&bad));
    assert!(!loose.status.success() && loose.stdout.is_empty());
    for out in [wrong, loose] {
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(
            !text.contains("definitely not it") && !text.contains(PASSWORD),
            "{text}"
        );
    }
}
