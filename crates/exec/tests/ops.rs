#![allow(clippy::unwrap_used)]

mod common;

use std::cell::RefCell;
use std::rc::Rc;

use bot_core::Side;
use common::*;
use exec::{Alert, AlertKind, AlertSink, Alerter, AlertsConfig, Health, KillSwitch, redact};
use sim::Outcome;

struct Recorder(Rc<RefCell<Vec<Alert>>>);

impl AlertSink for Recorder {
    fn send(&self, a: &Alert) -> Result<(), String> {
        self.0.borrow_mut().push(a.clone());
        Ok(())
    }
}

/// Fails every send with an error that carries the secret.
struct Failing;

impl AlertSink for Failing {
    fn send(&self, _: &Alert) -> Result<(), String> {
        Err(format!(
            "POST https://api.telegram.org/bot{SECRET}/sendMessage: 502"
        ))
    }
}

fn recorder() -> (Rc<Alerter>, Rc<RefCell<Vec<Alert>>>) {
    let sent = Rc::new(RefCell::new(Vec::new()));
    let alerter = Alerter::new(
        Box::new(Recorder(Rc::clone(&sent))),
        vec![SECRET.to_owned()],
    );
    (Rc::new(alerter), sent)
}

#[test]
fn kill_switch_blocks_buys_and_allows_sells() {
    let dir = tempfile::tempdir().unwrap();
    let (data, ctl) = (dir.path().join("data"), dir.path().join("ctl"));
    write_store(&data);
    let (alerter, _) = recorder();
    let kill = KillSwitch::new(&ctl);

    let report = paper_run(
        &data,
        &dir.path().join("out"),
        &ctl,
        &mut Scripted::new(Some(kill.clone())),
        &alerter,
    );

    let buy_c = report
        .fills
        .iter()
        .find(|f| f.intent.pair == "pair_c")
        .unwrap();
    assert_eq!(buy_c.outcome, Outcome::Rejected("risk: KillSwitch".into()));
    let sell_a = report
        .fills
        .iter()
        .find(|f| f.intent.side == Side::Sell)
        .unwrap();
    assert_eq!(sell_a.outcome, Outcome::Filled);
    // The buy made before the switch was set still stands.
    assert!(report.book.position("pair_a").is_none());
    let audit = std::fs::read_to_string(dir.path().join("out/audit.jsonl")).unwrap();
    assert!(audit.contains("\"kind\":\"kill_switch\"") && audit.contains("\"state\":\"set\""));
}

#[test]
fn kill_switch_persists_across_restarts_until_resume_and_both_are_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let ctl = dir.path().join("ctl");

    assert!(!KillSwitch::new(&ctl).is_set());
    assert!(KillSwitch::new(&ctl).set(1, "stop").unwrap());
    assert!(!KillSwitch::new(&ctl).set(2, "again").unwrap());
    assert!(
        KillSwitch::new(&ctl).is_set(),
        "a new process still sees it"
    );
    assert!(KillSwitch::new(&ctl).clear(3).unwrap());
    assert!(!KillSwitch::new(&ctl).clear(4).unwrap());

    assert!(!KillSwitch::new(&ctl).is_set());
    let history = std::fs::read_to_string(ctl.join("control.jsonl")).unwrap();
    let states: Vec<_> = history
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["state"].clone())
        .collect();
    assert_eq!(states, ["set", "cleared"]);
}

#[test]
fn an_unreadable_kill_switch_counts_as_set() {
    let dir = tempfile::tempdir().unwrap();
    // A regular file where the control folder should be: the flag cannot be inspected.
    let blocker = dir.path().join("not_a_dir");
    std::fs::write(&blocker, "x").unwrap();

    assert!(KillSwitch::new(&blocker).is_set());
}

#[test]
fn redaction_removes_known_secrets_keys_and_bot_tokens() {
    let key = format!("0x{}", "ab".repeat(32));
    let text = format!(
        "token {SECRET}, key {key}, pair 0x{}, other 987654321:ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ",
        "cd".repeat(20)
    );

    let out = redact(&text, &[SECRET.to_owned()]);

    assert!(
        !out.contains(SECRET) && !out.contains("AAEhBOweik9"),
        "{out}"
    );
    assert!(!out.contains(&key) && !out.contains("ZZZZZZZZZZ"), "{out}");
    assert!(
        out.contains(&format!("0x{}", "cd".repeat(20))),
        "an address stays: {out}"
    );
}

#[test]
fn an_alert_failure_neither_blocks_the_run_nor_leaks_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    write_store(&data);
    let failing = Rc::new(Alerter::new(Box::new(Failing), vec![SECRET.to_owned()]));
    let (healthy, _) = recorder();

    let with_failing_alerts = paper_run(
        &data,
        &dir.path().join("a"),
        &dir.path().join("ctl"),
        &mut Scripted::new(None),
        &failing,
    );
    let with_healthy_alerts = paper_run(
        &data,
        &dir.path().join("b"),
        &dir.path().join("ctl"),
        &mut Scripted::new(None),
        &healthy,
    );

    assert_eq!(with_failing_alerts, with_healthy_alerts);
    let failures = failing.failures();
    assert!(
        !failures.is_empty(),
        "the gap and the day change must have alerted"
    );
    assert!(
        failures
            .iter()
            .all(|f| !f.contains(SECRET) && !f.contains("AAEhBOweik9")),
        "{failures:?}"
    );
}

#[test]
fn run_raises_gap_and_daily_summary_alerts_without_the_secret_in_the_gap_reason() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    write_store(&data);
    let (alerter, sent) = recorder();

    paper_run(
        &data,
        &dir.path().join("out"),
        &dir.path().join("ctl"),
        &mut Scripted::new(None),
        &alerter,
    );

    let sent = sent.borrow();
    let gap = sent.iter().find(|a| a.kind == AlertKind::DataGap).unwrap();
    assert!(!gap.text.contains(SECRET), "{}", gap.text);
    assert!(gap.text.contains("rpc exhausted"));
    let summary = sent
        .iter()
        .find(|a| a.kind == AlertKind::DailySummary)
        .unwrap();
    assert!(
        summary.text.starts_with("2025-11-27: result"),
        "{}",
        summary.text
    );
}

#[test]
fn stall_alert_fires_once_while_caught_up_and_stale() {
    let (alerter, sent) = recorder();
    let mut monitor = exec::stall_monitor(alerter, 600_000);
    let at = |now_ms, last, caught_up| Health {
        now_ms,
        last_row_ms: last,
        caught_up,
    };

    monitor(at(10_000_000, Some(0), false)); // catching up on old data: not a stall
    monitor(at(10_000_000, None, true)); // nothing seen yet
    assert!(sent.borrow().is_empty());
    monitor(at(10_000_000, Some(9_000_000), true)); // fresh
    monitor(at(10_000_000, Some(1_000_000), true)); // stale
    monitor(at(10_100_000, Some(1_000_000), true)); // still stale: no second alert
    assert_eq!(sent.borrow().len(), 1);
    monitor(at(10_200_000, Some(10_100_000), true)); // recovered
    monitor(at(11_000_000, Some(10_100_000), true)); // stale again
    assert_eq!(sent.borrow().len(), 2);
    assert!(
        sent.borrow()
            .iter()
            .all(|a| a.kind == AlertKind::CollectorStalled)
    );
}

#[test]
fn alerts_config_rejects_unknown_fields_and_sinks() {
    assert!(AlertsConfig::from_toml(include_str!("../../../config/alerts.toml")).is_ok());
    assert!(
        AlertsConfig::from_toml(
            "sink = \"file\"\npath = \"a\"\nstall_after_secs = 1\ntoken = \"x\""
        )
        .is_err()
    );
    assert!(
        AlertsConfig::from_toml("sink = \"telegram\"\npath = \"a\"\nstall_after_secs = 1").is_err()
    );
    assert!(
        AlertsConfig::from_toml("sink = \"file\"\npath = \"a\"\nstall_after_secs = 0").is_err()
    );
}
