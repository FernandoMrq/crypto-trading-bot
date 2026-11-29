//! The architecture contract: `model` reads nothing but the `Context` it is handed, so it
//! may depend on `bot-core` among the workspace crates and on no signing crate.

#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

#[test]
fn model_depends_on_core_only_among_workspace_crates() {
    let out = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--offline",
            "--no-deps",
        ])
        .arg("--manifest-path")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let package = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "model")
        .unwrap();
    let deps: Vec<&str> = package["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["kind"].is_null())
        .map(|d| d["name"].as_str().unwrap())
        .collect();

    for forbidden in [
        "store",
        "sim",
        "strategies",
        "collect",
        "cryptobot",
        "live",
        "exec",
        "ethers",
        "alloy",
        "secp256k1",
        "k256",
    ] {
        assert!(
            !deps.contains(&forbidden),
            "model must not depend on {forbidden}: {deps:?}"
        );
    }
    assert!(deps.contains(&"bot-core"));
}
