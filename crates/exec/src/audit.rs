//! Append-only audit log of a paper session: one JSON object per line, written and
//! flushed as it happens, in a folder of its own (never in the store).
//!
//! Every record carries `mode` and `kind`. Kinds: `run_start`, `timing` (how long the
//! strategy call that produced the next order took, in real time; nothing in the run reads
//! it), `decision` (the intent with the risk decision and every compared value), `fill` (the simulated fill or rejection),
//! `reserves` (the pair's real reserves after a fill, for later error measurement),
//! `kill_switch`, `run_end`.

use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use bot_core::{OrderIntent, RiskDecision, Side};
use serde_json::{Value, json};
use sim::{Fill, Outcome};

pub const MODE: &str = "paper";
const FILE: &str = "audit.jsonl";

pub type SharedAudit = Rc<RefCell<AuditLog>>;

pub struct AuditLog {
    path: PathBuf,
    file: std::fs::File,
    failed: Option<String>,
}

impl AuditLog {
    /// Creates `dir` if needed and appends to its `audit.jsonl`.
    pub fn open(dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(FILE);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        Ok(Self {
            path,
            file,
            failed: None,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `body` is a JSON object; `mode` and `kind` are added. After a failed write every
    /// later record is dropped and `failure` says why, so the run can stop instead of
    /// trading without a record.
    pub fn record(&mut self, kind: &str, body: Value) {
        if self.failed.is_some() {
            return;
        }
        let mut line = json!({"mode": MODE, "kind": kind});
        if let (Some(line), Value::Object(body)) = (line.as_object_mut(), body) {
            line.extend(body);
        }
        if let Err(e) = writeln!(self.file, "{line}") {
            self.failed = Some(format!("{}: {e}", self.path.display()));
        }
    }

    pub fn failure(&self) -> Option<&str> {
        self.failed.as_deref()
    }
}

pub(crate) fn side_name(side: Side) -> &'static str {
    match side {
        Side::Buy => "buy",
        Side::Sell => "sell",
    }
}

pub(crate) fn intent_json(i: &OrderIntent) -> Value {
    json!({
        "side": side_name(i.side),
        "pair": i.pair, "token": i.token, "reason": i.reason,
        "strategy": i.strategy, "strategy_version": i.strategy_version,
        "config_hash": i.config_hash,
        "input_cursor": cursor_json(i.input_cursor),
        "expiry_ms": i.expiry_ms,
        "max_spend": i.max_spend.to_string(), "min_receive": i.min_receive.to_string(),
        "risk_budget": i.risk_budget.to_string(),
    })
}

pub(crate) fn cursor_json(c: bot_core::Cursor) -> Value {
    json!({"available_at_ms": c.available_at_ms, "seq": c.seq})
}

pub(crate) fn risk_json(d: &RiskDecision) -> Value {
    json!({
        "approved": d.approved, "rule_version": d.rule_version,
        "reason": d.reason.map(|r| format!("{r:?}")),
        "checks": d.checks.iter().map(|c| json!({
            "rule": c.rule, "value": c.value, "limit": c.limit, "pass": c.pass,
        })).collect::<Vec<_>>(),
    })
}

pub(crate) fn fill_json(f: &Fill) -> Value {
    let (outcome, detail) = match &f.outcome {
        Outcome::Filled => ("filled", None),
        Outcome::FailedSlippage => ("failed_slippage", None),
        Outcome::Unsellable => ("unsellable", None),
        Outcome::Rugged => ("rugged", None),
        Outcome::Expired => ("expired", None),
        Outcome::Rejected(why) => ("rejected", Some(why.as_str())),
    };
    json!({
        "cursor": cursor_json(f.cursor), "intent": intent_json(&f.intent),
        "decided_block": f.decided_block, "executed_block": f.executed_block,
        "amount_in": f.amount_in.to_string(), "amount_out": f.amount_out.to_string(),
        "gas_wei": f.gas_wei.to_string(), "tax_bps_used": f.tax_bps_used,
        "outcome": outcome, "detail": detail,
    })
}
