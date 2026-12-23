#![allow(clippy::unwrap_used)]
//! The window must not contain any code that can sign or broadcast, nor the bot itself.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

const FORBIDDEN: [&str; 12] = [
    "k256",
    "secp256k1",
    "libsecp256k1",
    "ecdsa",
    "ethers",
    "ethers-signers",
    "alloy-signer",
    "alloy-signer-local",
    "eth-keystore",
    "alloy-consensus",
    "bot-live",
    "cryptobot",
];

fn metadata() -> serde_json::Value {
    let version = Command::new(env!("CARGO")).arg("-vV").output().unwrap();
    let host = String::from_utf8(version.stdout)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("host: ").map(str::to_owned))
        .unwrap();
    // The host platform only, as in `no_signer.rs`: other platforms' crates are not fetched.
    let out = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--offline"])
        .args(["--filter-platform", &host, "--all-features"])
        .arg("--manifest-path")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn the_app_reaches_no_signer_and_nothing_depends_on_it() {
    let meta = metadata();
    let names: BTreeMap<&str, &str> = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p["name"].as_str().unwrap()))
        .collect();
    // Non-dev edges only: dev-dependencies never reach the shipped binary.
    let edges: BTreeMap<&str, Vec<&str>> = meta["resolve"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            let deps = n["deps"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|d| {
                    d["dep_kinds"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|k| k["kind"].as_str() != Some("dev"))
                })
                .map(|d| d["pkg"].as_str().unwrap())
                .collect();
            (n["id"].as_str().unwrap(), deps)
        })
        .collect();
    let app = *names.iter().find(|(_, n)| **n == "app").unwrap().0;

    let mut seen = BTreeSet::new();
    let mut todo = vec![app];
    while let Some(id) = todo.pop() {
        for dep in &edges[id] {
            if seen.insert(names[dep]) {
                todo.push(dep);
            }
        }
    }

    assert!(
        seen.contains("exec") && seen.contains("eframe"),
        "the check must see the real dependency tree: {seen:?}"
    );
    let found: Vec<_> = FORBIDDEN.iter().filter(|c| seen.contains(**c)).collect();
    assert!(found.is_empty(), "the app reaches {found:?}");
    let users: Vec<_> = edges
        .iter()
        .filter(|(_, deps)| deps.contains(&app))
        .map(|(id, _)| names[id])
        .collect();
    assert!(users.is_empty(), "crates that depend on app: {users:?}");
}
