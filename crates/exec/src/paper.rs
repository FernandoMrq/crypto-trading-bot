//! Paper trading: `sim::run_observed` (the replay loop, unchanged) over a live feed, with
//! the risk engine, the simulated fills and an audit trail wrapped around it. Nothing here
//! can sign or broadcast; the simulated fill is the only execution.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use bot_core::{
    Context, ContextConfig, Cursor, Event, EventFeed, FeedError, OrderIntent, PairEventKind,
    PositionBook, RejectReason, RiskConfig, RiskDecision, Strategy,
};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sim::{Approver, Report, RiskApprover, SimConfig};

use crate::alerts::{AlertKind, Alerter};
use crate::audit::{
    AuditLog, SharedAudit, cursor_json, fill_json, intent_json, risk_json, side_name,
};
use crate::kill_switch::KillSwitch;
use crate::live_feed::{Clock, Health};

const DAY_MS: i64 = 86_400_000;
const WEI_PER_BNB: u128 = 1_000_000_000_000_000_000;
const STATUS_FILE: &str = "status.json";
/// A status is under a kilobyte.
const STATUS_CAP: u64 = 1 << 20;

pub struct PaperOptions {
    pub run_id: String,
    /// First `available_at_ms` the feed delivers; recorded so a replay can cover the span.
    pub from_ms: i64,
    /// Holds `audit.jsonl` and `status.json`.
    pub out_dir: PathBuf,
    pub kill_switch: KillSwitch,
    /// Minimum wall-clock time between `status.json` writes; a clock that stepped back
    /// writes at once.
    pub status_every_ms: i64,
    /// How many blocks after a fill the pair's real reserves are written to the audit log.
    pub reserve_blocks: u64,
}

/// What `cryptobot status` reads; written to `status.json` by the running session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaperStatus {
    pub mode: String,
    pub run_id: String,
    /// `running` or `stopped`.
    pub state: String,
    pub strategy: String,
    pub strategy_version: String,
    /// Identifier of the model behind the strategy; `none` for rule-based strategies.
    pub model: String,
    pub started_ms: i64,
    pub updated_ms: i64,
    /// Feed time (`available_at_ms` of the newest event, ticks included).
    pub event_ms: Option<i64>,
    /// `available_at_ms` of the newest non-tick row.
    pub last_row_ms: Option<i64>,
    pub open_positions: Vec<String>,
    pub day_start_ms: i64,
    pub today_result_wei: String,
}

impl PaperStatus {
    pub fn read(dir: &Path) -> Result<Self, String> {
        let path = dir.join(STATUS_FILE);
        let bytes = crate::files::read_regular(&path, STATUS_CAP)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn render(&self, now_ms: i64, kill_switch: bool) -> String {
        let age = |ms: Option<i64>| {
            ms.map_or("none yet".into(), |m| format!("{} s", (now_ms - m) / 1000))
        };
        let result = self
            .today_result_wei
            .parse::<i128>()
            .map_or_else(|_| "n/a".into(), bnb);
        format!(
            "mode: {} ({}, run {})\nstrategy: {} {}\nmodel: {}\nkill switch: {}\n\
             open positions: {} {:?}\ntoday's result: {result} BNB (UTC day from {})\n\
             last row age: {}\nstatus updated: {} ago\n",
            self.mode,
            self.state,
            self.run_id,
            self.strategy,
            self.strategy_version,
            self.model,
            if kill_switch {
                "SET (buys blocked)"
            } else {
                "clear"
            },
            self.open_positions.len(),
            self.open_positions,
            self.day_start_ms,
            age(self.last_row_ms),
            age(Some(self.updated_ms)),
        )
    }
}

/// The run under `dir` to show: a running one beats a stopped one; then the newest. Run
/// folders are named `<start ms>-<strategy>`, but a wrong clock can put a stopped run in the
/// future. A crashed run keeps saying `running`, so it also needs a status written close to
/// `now_ms` (either direction: it may have crashed under a clock that was ahead).
pub fn newest_run(dir: &Path, now_ms: i64) -> Option<PathBuf> {
    const FRESH_MS: u64 = 10 * 60 * 1000;
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.path().join(STATUS_FILE).is_file())
        .max_by_key(|e| {
            let running = PaperStatus::read(&e.path())
                .is_ok_and(|s| s.state == "running" && s.updated_ms.abs_diff(now_ms) <= FRESH_MS);
            (running, e.file_name())
        })
        .map(|e| e.path())
}

/// Signed wei as a BNB decimal string.
fn bnb(wei: i128) -> String {
    let sign = if wei < 0 { "-" } else { "" };
    let abs = wei.unsigned_abs();
    format!("{sign}{}.{:018}", abs / WEI_PER_BNB, abs % WEI_PER_BNB)
}

/// Feed callback raising `collector_stalled` once when the newest row is older than
/// `after_ms` while the feed is caught up (catching up on old data is not a stall).
pub fn stall_monitor(alerter: Rc<Alerter>, after_ms: i64) -> impl FnMut(Health) {
    let mut stalled = false;
    move |h| {
        let Some(last) = h.last_row_ms else { return };
        if !h.caught_up {
            return;
        }
        let now_stalled = h.now_ms - last > after_ms;
        if now_stalled && !stalled {
            alerter.send(
                AlertKind::CollectorStalled,
                h.now_ms,
                &format!("no new row for {} s", (h.now_ms - last) / 1000),
            );
        }
        stalled = now_stalled;
    }
}

/// Runs `strategy` over `feed` until the feed ends. Returns the same `Report` a replay of
/// the same events returns; the audit log and status file are written along the way.
#[allow(clippy::too_many_arguments)]
pub fn run_paper(
    feed: &mut dyn EventFeed,
    strategy: &mut dyn Strategy,
    risk: RiskConfig,
    sim_config: &SimConfig,
    context: ContextConfig,
    opts: &PaperOptions,
    alerter: &Rc<Alerter>,
    clock: &dyn Clock,
) -> Result<Report, String> {
    let audit: SharedAudit = Rc::new(RefCell::new(
        AuditLog::open(&opts.out_dir).map_err(|e| format!("audit log: {e}"))?,
    ));
    let started_ms = clock.now_ms();
    let model = strategy.model_id().unwrap_or("none").to_owned();
    audit.borrow_mut().record(
        "run_start",
        json!({"run_id": opts.run_id, "from_ms": opts.from_ms, "strategy": strategy.name(),
            "strategy_version": strategy.version(), "model": model, "started_ms": started_ms,
            "risk_rule_version": risk.rule_version}),
    );
    let watch = Rc::new(RefCell::new(BTreeMap::new()));
    let mut tap = TapFeed {
        inner: feed,
        audit: Rc::clone(&audit),
        watch: Rc::clone(&watch),
    };
    let mut approver = AuditedApprover {
        inner: RiskApprover::new(risk),
        kill: opts.kill_switch.clone(),
        audit: Rc::clone(&audit),
        alerter: Rc::clone(alerter),
        last_kill: false,
        decisions: Vec::new(),
        lock_alerted_day: None,
    };
    let mut observed = Observed {
        inner: strategy,
        audit: Rc::clone(&audit),
        alerter: Rc::clone(alerter),
        clock,
        opts,
        started_ms,
        last_write_ms: i64::MIN,
        last_row_ms: None,
        day_start_ms: None,
        event_ms: None,
        model,
    };
    let reserve_blocks = opts.reserve_blocks;
    let fill_audit = Rc::clone(&audit);
    let result = sim::run_observed(
        &mut tap,
        &mut observed,
        &mut approver,
        sim_config,
        context,
        &mut |fill| {
            fill_audit.borrow_mut().record("fill", fill_json(fill));
            if let Some(block) = fill.executed_block {
                watch
                    .borrow_mut()
                    .insert(fill.intent.pair.clone(), (block, block + reserve_blocks));
            }
        },
    );
    if let Ok(report) = &result {
        observed.write_status("stopped", &report.book);
    }
    audit.borrow_mut().record(
        "run_end",
        json!({"ended_ms": clock.now_ms(), "last_event_ms": observed.event_ms,
            "ok": result.is_ok()}),
    );
    if let Some(why) = audit.borrow().failure() {
        return Err(format!("audit log failed: {why}"));
    }
    result.map_err(|e| e.to_string())
}

type Watch = Rc<RefCell<BTreeMap<String, (u64, u64)>>>;

/// Passes events through, writing the pair's real `Sync` reserves for a few blocks after
/// each fill, and ends the run if the audit log stops accepting records.
struct TapFeed<'a> {
    inner: &'a mut dyn EventFeed,
    audit: SharedAudit,
    /// Pair -> (execution block, last block to record).
    watch: Watch,
}

impl EventFeed for TapFeed<'_> {
    fn next(&mut self) -> Option<Result<Event, FeedError>> {
        if let Some(why) = self.audit.borrow().failure() {
            return Some(Err(FeedError::Source(format!("audit log failed: {why}"))));
        }
        let item = self.inner.next()?;
        if let Ok(Event::PairEvent(e)) = &item
            && let PairEventKind::Sync { reserve0, reserve1 } = &e.kind
        {
            let mut watch = self.watch.borrow_mut();
            if let Some(&(from, to)) = watch.get(&e.pair) {
                if e.block_number > to {
                    watch.remove(&e.pair);
                } else if e.block_number > from {
                    self.audit.borrow_mut().record(
                        "reserves",
                        json!({"pair": e.pair, "block": e.block_number,
                            "cursor": cursor_json(e.cursor()), "fill_block": from,
                            "reserve0": reserve0.to_string(), "reserve1": reserve1.to_string()}),
                    );
                }
            }
        }
        Some(item)
    }
}

/// The risk engine with the operator's kill switch read before every intent, and every
/// decision recorded with the intent it was made on.
struct AuditedApprover {
    inner: RiskApprover,
    kill: KillSwitch,
    audit: SharedAudit,
    alerter: Rc<Alerter>,
    last_kill: bool,
    decisions: Vec<(Cursor, RiskDecision)>,
    lock_alerted_day: Option<i64>,
}

impl Approver for AuditedApprover {
    fn review(
        &mut self,
        ctx: &Context,
        book: &PositionBook,
        intent: &OrderIntent,
    ) -> Result<(), String> {
        let on = self.kill.is_set();
        self.inner.set_kill_switch(on);
        if on != self.last_kill {
            self.last_kill = on;
            self.audit.borrow_mut().record(
                "kill_switch",
                json!({"state": if on { "set" } else { "cleared" }, "cursor": cursor_json(ctx.cursor())}),
            );
        }
        let verdict = self.inner.review(ctx, book, intent);
        for (cursor, d) in self.inner.take_decisions() {
            self.audit.borrow_mut().record(
                "decision",
                json!({"cursor": cursor_json(cursor), "intent": intent_json(intent), "risk": risk_json(&d)}),
            );
            let day = ctx.now_ms() - ctx.now_ms().rem_euclid(DAY_MS);
            if d.reason == Some(RejectReason::DailyLossLock) && self.lock_alerted_day != Some(day) {
                self.lock_alerted_day = Some(day);
                self.alerter.send(
                    AlertKind::DailyLossLock,
                    ctx.now_ms(),
                    "realized loss reached the daily limit: buys are locked until the next UTC day",
                );
            }
            self.decisions.push((cursor, d));
        }
        verdict
    }

    fn take_decisions(&mut self) -> Vec<(Cursor, RiskDecision)> {
        std::mem::take(&mut self.decisions)
    }
}

/// The strategy, unchanged, plus a monitor that sees every event: status file, gap and
/// daily-summary alerts. Once the audit log fails it returns no intents.
struct Observed<'a> {
    inner: &'a mut dyn Strategy,
    audit: SharedAudit,
    alerter: Rc<Alerter>,
    clock: &'a dyn Clock,
    opts: &'a PaperOptions,
    started_ms: i64,
    last_write_ms: i64,
    last_row_ms: Option<i64>,
    day_start_ms: Option<i64>,
    event_ms: Option<i64>,
    model: String,
}

impl Observed<'_> {
    fn observe(&mut self, ctx: &Context, book: &PositionBook, event: &Event) {
        let at = ctx.now_ms();
        let day = at - at.rem_euclid(DAY_MS);
        if let Some(prev) = self.day_start_ms.filter(|p| *p != day) {
            let date = DateTime::from_timestamp_millis(prev)
                .map_or_else(|| prev.to_string(), |d| d.format("%Y-%m-%d").to_string());
            self.alerter.send(
                AlertKind::DailySummary,
                at,
                &format!(
                    "{date}: result {} BNB, open positions {}",
                    bnb(book.realized_since(prev)),
                    book.positions().count()
                ),
            );
        }
        self.day_start_ms = Some(day);
        if let Event::Gap(g) = event {
            self.alerter.send(
                AlertKind::DataGap,
                at,
                &format!(
                    "gap in {:?} from {} to {} ms: {}",
                    g.table, g.from_ms, g.to_ms, g.reason
                ),
            );
        }
        let event_ms = event.cursor().available_at_ms;
        self.event_ms = Some(event_ms);
        if !matches!(event, Event::Tick { .. }) {
            self.last_row_ms = Some(event_ms);
        }
        let now = self.clock.now_ms();
        if now < self.last_write_ms
            || now.saturating_sub(self.last_write_ms) >= self.opts.status_every_ms
        {
            self.write_status("running", book);
        }
    }

    /// Writes `status.json` (atomically) from what the monitor has seen and `book`.
    fn write_status(&mut self, state: &str, book: &PositionBook) {
        let day = self.day_start_ms.unwrap_or_default();
        let now = self.clock.now_ms();
        self.last_write_ms = now;
        let status = PaperStatus {
            mode: crate::audit::MODE.into(),
            run_id: self.opts.run_id.clone(),
            state: state.into(),
            strategy: self.inner.name().into(),
            strategy_version: self.inner.version().into(),
            model: self.model.clone(),
            started_ms: self.started_ms,
            updated_ms: now,
            event_ms: self.event_ms,
            last_row_ms: self.last_row_ms,
            open_positions: book.positions().map(|p| p.pair.clone()).collect(),
            day_start_ms: day,
            today_result_wei: book.realized_since(day).to_string(),
        };
        let tmp = self.opts.out_dir.join(format!("{STATUS_FILE}.tmp"));
        let written = serde_json::to_string_pretty(&status)
            .map_err(|e| e.to_string())
            .and_then(|s| std::fs::write(&tmp, s).map_err(|e| e.to_string()))
            .and_then(|()| {
                std::fs::rename(&tmp, self.opts.out_dir.join(STATUS_FILE))
                    .map_err(|e| e.to_string())
            });
        if let Err(e) = written {
            // Status is for the operator; trading does not depend on it.
            eprintln!("status file not written: {e}");
        }
    }
}

impl Strategy for Observed<'_> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn version(&self) -> &str {
        self.inner.version()
    }

    fn on_event(&mut self, ctx: &Context, book: &PositionBook, event: &Event) -> Vec<OrderIntent> {
        self.observe(ctx, book, event);
        if self.audit.borrow().failure().is_some() {
            return Vec::new();
        }
        let asked = Instant::now();
        let intents = self.inner.on_event(ctx, book, event);
        let think_us = u64::try_from(asked.elapsed().as_micros()).unwrap_or(u64::MAX);
        for intent in &intents {
            self.audit.borrow_mut().record(
                "timing",
                json!({"cursor": cursor_json(ctx.cursor()), "pair": intent.pair,
                    "side": side_name(intent.side), "think_us": think_us}),
            );
        }
        intents
    }
}
