//! Paper versus replay: the same strategy over the same span should decide and fill the
//! same way. A difference means rows reached the store after the live feed read their
//! window, the kill switch was used, or the paper loop differs from replay (a bug).

use std::collections::BTreeMap;

use serde_json::{Value, json};
use sim::Report;

use crate::audit::{cursor_json, fill_json, intent_json, risk_json};

/// The span and strategy a paper session ran, read from its audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub strategy: String,
    pub from_ms: i64,
    /// `available_at_ms` of the last event the session processed.
    pub to_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub paper_decisions: usize,
    pub replay_decisions: usize,
    pub paper_fills: usize,
    pub replay_fills: usize,
    /// `paper only: ...` and `replay only: ...` lines; empty when the two agree.
    pub differences: Vec<String>,
}

fn records(audit: &str, kind: &str) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for (n, line) in audit.lines().enumerate() {
        let v: Value =
            serde_json::from_str(line).map_err(|e| format!("audit line {}: {e}", n + 1))?;
        if v["kind"] == kind {
            out.push(v);
        }
    }
    Ok(out)
}

pub fn span(audit: &str) -> Result<Span, String> {
    let start = records(audit, "run_start")?
        .into_iter()
        .next()
        .ok_or("audit log has no run_start")?;
    let end = records(audit, "run_end")?
        .into_iter()
        .last()
        .ok_or("the session has not ended (no run_end record)")?;
    let get = |v: &Value, k: &str| v[k].as_i64().ok_or(format!("audit field {k} missing"));
    Ok(Span {
        strategy: start["strategy"].as_str().unwrap_or_default().to_owned(),
        from_ms: get(&start, "from_ms")?,
        to_ms: get(&end, "last_event_ms")?,
    })
}

fn decision_key(v: &Value) -> String {
    format!(
        "decision {}:{} {} {} approved={} reason={}",
        v["cursor"]["available_at_ms"],
        v["cursor"]["seq"],
        v["intent"]["side"],
        v["intent"]["pair"],
        v["risk"]["approved"],
        v["risk"]["reason"],
    )
}

fn fill_key(v: &Value) -> String {
    format!(
        "fill {}:{} {} {} {} in={} out={} gas={}",
        v["cursor"]["available_at_ms"],
        v["cursor"]["seq"],
        v["intent"]["side"],
        v["intent"]["pair"],
        v["outcome"],
        v["amount_in"],
        v["amount_out"],
        v["gas_wei"],
    )
}

/// Compares the decisions and fills in `audit` with `replay`, the report of a replay over
/// the span `span(audit)` names.
pub fn compare(audit: &str, replay: &Report) -> Result<Comparison, String> {
    let paper_d: Vec<String> = records(audit, "decision")?
        .iter()
        .map(decision_key)
        .collect();
    let paper_f: Vec<String> = records(audit, "fill")?.iter().map(fill_key).collect();
    let replay_d: Vec<String> = replay
        .decisions
        .iter()
        .zip(&replay.risk_decisions)
        .map(|(d, (c, r))| {
            decision_key(&json!({"cursor": cursor_json(*c), "intent": intent_json(&d.intent), "risk": risk_json(r)}))
        })
        .collect();
    let replay_f: Vec<String> = replay
        .fills
        .iter()
        .map(|f| fill_key(&fill_json(f)))
        .collect();

    let mut differences = diff(&paper_d, &replay_d);
    differences.extend(diff(&paper_f, &replay_f));
    Ok(Comparison {
        paper_decisions: paper_d.len(),
        replay_decisions: replay_d.len(),
        paper_fills: paper_f.len(),
        replay_fills: replay_f.len(),
        differences,
    })
}

fn diff(paper: &[String], replay: &[String]) -> Vec<String> {
    let mut counts: BTreeMap<&str, i64> = BTreeMap::new();
    for k in paper {
        *counts.entry(k).or_default() += 1;
    }
    for k in replay {
        *counts.entry(k).or_default() -= 1;
    }
    counts
        .into_iter()
        .filter(|(_, n)| *n != 0)
        .map(|(k, n)| format!("{} only: {k}", if n > 0 { "paper" } else { "replay" }))
        .collect()
}
