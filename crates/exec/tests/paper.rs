#![allow(clippy::unwrap_used)]

mod common;

use std::rc::Rc;

use common::*;
use exec::{Alert, AlertSink, Alerter};
use serde_json::Value;
use sim::Outcome;

struct Discard;

impl AlertSink for Discard {
    fn send(&self, _: &Alert) -> Result<(), String> {
        Ok(())
    }
}

fn alerter() -> Rc<Alerter> {
    Rc::new(Alerter::new(Box::new(Discard), vec![SECRET.to_owned()]))
}

fn audit_lines(out: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(out.join("audit.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn paper_equals_replay_on_a_recorded_stream() {
    let dir = tempfile::tempdir().unwrap();
    write_store(&dir.path().join("data"));
    let out = dir.path().join("out");

    let paper = paper_run(
        &dir.path().join("data"),
        &out,
        &dir.path().join("ctl"),
        &mut Scripted::new(None),
        &alerter(),
    );
    let replay = replay_run(
        &dir.path().join("data"),
        &mut Scripted::new(None),
        START,
        END,
    );

    assert_eq!(paper, replay);
    // The comparison is not vacuous: a real fill, a sell and a risk rejection happened.
    let filled = |side| {
        paper
            .fills
            .iter()
            .filter(|f| f.outcome == Outcome::Filled && f.intent.side == side)
            .count()
    };
    assert_eq!(
        (filled(bot_core::Side::Buy), filled(bot_core::Side::Sell)),
        (2, 1)
    );
    assert!(paper.risk_decisions.iter().any(|(_, d)| !d.approved));
}

#[test]
fn audit_log_records_every_decision_fill_and_the_real_reserves_after_it() {
    let dir = tempfile::tempdir().unwrap();
    write_store(&dir.path().join("data"));
    let out = dir.path().join("out");

    let report = paper_run(
        &dir.path().join("data"),
        &out,
        &dir.path().join("ctl"),
        &mut Scripted::new(None),
        &alerter(),
    );

    let lines = audit_lines(&out);
    let of = |kind: &str| {
        lines
            .iter()
            .filter(|l| l["kind"] == kind)
            .collect::<Vec<_>>()
    };
    assert!(lines.iter().all(|l| l["mode"] == "paper"));
    assert_eq!(of("run_start").len(), 1);
    assert_eq!(of("run_end").len(), 1);
    assert_eq!(of("decision").len(), report.decisions.len());
    assert_eq!(of("fill").len(), report.fills.len());
    for d in of("decision") {
        assert!(!d["risk"]["checks"].as_array().unwrap().is_empty());
        for field in ["rule_version", "approved"] {
            assert!(!d["risk"][field].is_null(), "{field}");
        }
        for field in [
            "side",
            "pair",
            "strategy",
            "strategy_version",
            "config_hash",
            "reason",
        ] {
            assert!(!d["intent"][field].is_null(), "{field}");
        }
    }
    let rejected = of("decision")
        .into_iter()
        .find(|d| d["risk"]["approved"] == false)
        .unwrap();
    let low = rejected["risk"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["rule"] == "quote_liquidity")
        .unwrap();
    assert_eq!(low["pass"], false);
    assert!(
        !low["value"].as_str().unwrap().is_empty() && !low["limit"].as_str().unwrap().is_empty()
    );

    let filled = of("fill")
        .into_iter()
        .find(|f| f["outcome"] == "filled" && f["intent"]["pair"] == "pair_a")
        .unwrap();
    let block = filled["executed_block"].as_u64().unwrap();
    let reserves: Vec<_> = of("reserves")
        .into_iter()
        .filter(|r| r["pair"] == "pair_a" && r["fill_block"] == block)
        .collect();
    assert!(!reserves.is_empty());
    assert!(reserves.iter().all(|r| {
        let b = r["block"].as_u64().unwrap();
        b > block && b <= block + 20 && r["reserve0"].is_string() && r["reserve1"].is_string()
    }));
    assert!(out.join("status.json").is_file());
}

#[test]
fn paper_session_compares_with_a_replay_of_its_span() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    write_store(&data);
    let out = dir.path().join("out");
    paper_run(
        &data,
        &out,
        &dir.path().join("ctl"),
        &mut Scripted::new(None),
        &alerter(),
    );
    let audit = std::fs::read_to_string(out.join("audit.jsonl")).unwrap();

    let span = exec::span(&audit).unwrap();
    let replay = replay_run(&data, &mut Scripted::new(None), span.from_ms, span.to_ms);
    let same = exec::compare(&audit, &replay).unwrap();

    assert_eq!(span.strategy, "scripted");
    assert!(same.differences.is_empty(), "{:?}", same.differences);
    assert!(same.paper_fills > 0 && same.paper_fills == same.replay_fills);

    // Dropping one fill record from the paper side shows up as a difference.
    let dropped: String = audit
        .lines()
        .filter(|l| !l.contains("\"kind\":\"fill\"") || l.contains("pair_b"))
        .map(|l| format!("{l}\n"))
        .collect();
    let diff = exec::compare(&dropped, &replay).unwrap();
    assert!(
        diff.differences
            .iter()
            .any(|d| d.starts_with("replay only: fill"))
    );
}
