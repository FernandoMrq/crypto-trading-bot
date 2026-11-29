#![allow(clippy::unwrap_used)]
//! The default build of `cryptobot` must not contain any code that can sign or broadcast.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

const SIGNING_CRATES: [&str; 11] = [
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
];

/// Names of every crate reachable from `cryptobot` through non-dev edges with these features.
fn reachable_crates(features: &str) -> BTreeSet<String> {
    let version = Command::new(env!("CARGO")).arg("-vV").output().unwrap();
    let host = String::from_utf8(version.stdout)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("host: ").map(str::to_owned))
        .unwrap();
    let out = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--offline"])
        .args(["--filter-platform", &host, "--features", features])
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
    let root = *names.iter().find(|(_, n)| **n == "cryptobot").unwrap().0;
    let mut seen = BTreeSet::new();
    let mut todo = vec![root];
    while let Some(id) = todo.pop() {
        for dep in &edges[id] {
            if seen.insert(names[dep]) {
                todo.push(dep);
            }
        }
    }
    assert!(
        seen.contains("exec") && seen.contains("tokio"),
        "the check must see the real dependency tree: {seen:?}"
    );
    seen.into_iter().map(str::to_owned).collect()
}

#[test]
fn default_build_has_no_signing_crate() {
    let seen = reachable_crates("");
    let found: Vec<_> = SIGNING_CRATES
        .iter()
        .filter(|c| seen.contains(**c))
        .collect();
    assert!(
        found.is_empty(),
        "signing crates in the default build: {found:?}"
    );
}

#[test]
fn live_build_has_the_signing_crates() {
    let seen = reachable_crates("live");
    for needed in ["bot-live", "k256", "scrypt"] {
        assert!(
            seen.contains(needed),
            "{needed} missing from the live build"
        );
    }
}
