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

/// `bot-live`'s features in the dependency graph `cargo tree` resolves for `package` without
/// dev-dependencies, which is the graph of the shipped binary.
fn bot_live_features(package: &str, features: &str) -> String {
    let out = Command::new(env!("CARGO"))
        .args(["tree", "--offline", "-e", "no-dev", "--prefix", "none"])
        .args(["-f", "{p}|{f}", "-p", package, "--features", features])
        .arg("--manifest-path")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .find(|l| l.starts_with("bot-live "))
        .and_then(|l| l.split_once('|'))
        .map(|(_, f)| f.to_owned())
        .unwrap()
}

#[test]
fn the_live_build_cannot_reach_the_test_hooks() {
    // the check can see the feature when it is on...
    assert!(bot_live_features("bot-live", "test-hooks").contains("test-hooks"));
    // ...and the shipped live binary does not have it
    let f = bot_live_features("cryptobot", "live");
    assert!(
        !f.contains("test-hooks"),
        "cryptobot --features live enables {f}"
    );
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn only_the_executor_broadcasts() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    rust_files(&crates, &mut files);
    let mut callers = Vec::new();
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap();
        for (i, line) in text.lines().enumerate() {
            if line.contains("send_raw(") && !line.contains("fn send_raw(") {
                callers.push(format!("{}:{}", f.display(), i + 1));
            }
        }
    }
    assert!(files.len() > 50, "the scan must see the workspace");
    assert_eq!(callers.len(), 1, "{callers:?}");
    assert!(callers[0].contains("/live/src/executor.rs:"), "{callers:?}");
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
