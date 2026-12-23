#![allow(clippy::unwrap_used)]

mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bot_core::{
    Context, ContextConfig, Event, EventFeed, FeedError, OrderIntent, PositionBook, Strategy,
};
use common::*;
use exec::{Alert, AlertSink, Alerter, KillSwitch, LiveFeed, LiveOptions, PaperOptions, run_paper};
use serde_json::Value;
use sim::{Outcome, ReplayFeed, ReplayOptions};
use store::Store;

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

/// Takes about `THINK_MS` of real time on the events it returns orders for.
struct Slow(Scripted);

const THINK_MS: u64 = 5;

impl Strategy for Slow {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn version(&self) -> &str {
        self.0.version()
    }

    fn on_event(&mut self, ctx: &Context, book: &PositionBook, event: &Event) -> Vec<OrderIntent> {
        let intents = self.0.on_event(ctx, book, event);
        if !intents.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(THINK_MS));
        }
        intents
    }
}

#[test]
fn each_order_has_the_strategys_thinking_time_before_its_decision() {
    let dir = tempfile::tempdir().unwrap();
    write_store(&dir.path().join("data"));
    let out = dir.path().join("out");

    let report = paper_run(
        &dir.path().join("data"),
        &out,
        &dir.path().join("ctl"),
        &mut Slow(Scripted::new(None)),
        &alerter(),
    );

    let lines = audit_lines(&out);
    let timed: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i]["kind"] == "timing")
        .collect();
    assert_eq!(timed.len(), report.decisions.len());
    for (&i, decision) in timed.iter().zip(&report.decisions) {
        let line = &lines[i];
        assert_eq!(line["mode"], "paper");
        assert_eq!(
            line["cursor"]["available_at_ms"],
            decision.cursor.available_at_ms
        );
        assert_eq!(line["cursor"]["seq"], decision.cursor.seq);
        assert_eq!(line["pair"], decision.intent.pair.as_str());
        let side = match decision.intent.side {
            bot_core::Side::Buy => "buy",
            bot_core::Side::Sell => "sell",
        };
        assert_eq!(line["side"], side);
        assert!(line["think_us"].as_u64().unwrap() >= THINK_MS * 1000);
        assert!(
            lines[i + 1..].iter().any(|l| l["kind"] == "decision"
                && l["cursor"] == line["cursor"]
                && l["intent"]["pair"] == line["pair"]),
            "no decision after the timing line {line}"
        );
    }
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

const HOUR: i64 = 3600 * SEC;

/// Steps the wall clock back after the first status write, then reads what the next event wrote.
struct ClockStepsBack {
    clock: FakeClock,
    status: std::path::PathBuf,
    events: u32,
    seen_updated_ms: Option<i64>,
}

impl Strategy for ClockStepsBack {
    fn name(&self) -> &str {
        "clock_steps_back"
    }

    fn version(&self) -> &str {
        "1"
    }

    fn on_event(&mut self, _: &Context, _: &PositionBook, _: &Event) -> Vec<OrderIntent> {
        self.events += 1;
        if self.events == 1 {
            self.clock.0.set(self.clock.0.get() - 17 * HOUR);
        } else if self.events == 2 {
            let text = std::fs::read_to_string(&self.status).unwrap();
            let status: Value = serde_json::from_str(&text).unwrap();
            self.seen_updated_ms = status["updated_ms"].as_i64();
        }
        Vec::new()
    }
}

#[test]
fn status_is_still_written_after_the_clock_steps_back() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    write_store(&data);
    let out = dir.path().join("out");
    let store = Store::open_read_only(&data).unwrap();
    let mut feed = ReplayFeed::new(&store, START, END, ReplayOptions::default()).unwrap();
    let clock = FakeClock(Rc::new(Cell::new(END)));
    let mut strategy = ClockStepsBack {
        clock: clock.clone(),
        status: out.join("status.json"),
        events: 0,
        seen_updated_ms: None,
    };
    let opts = PaperOptions {
        run_id: "test".into(),
        from_ms: START,
        out_dir: out,
        kill_switch: KillSwitch::new(&dir.path().join("ctl")),
        status_every_ms: 2 * SEC,
        reserve_blocks: 20,
    };

    run_paper(
        &mut feed,
        &mut strategy,
        risk_config(),
        &sim_config(),
        ContextConfig::default(),
        &opts,
        &alerter(),
        &clock,
    )
    .unwrap();

    assert_eq!(strategy.seen_updated_ms, Some(END - 17 * HOUR));
}

/// A feed from `from_ms` whose every read takes `read_ms` of fake time and returns one
/// tick at the window's end. The list holds the clock at the start of each read.
fn ticking_feed(
    clock: &FakeClock,
    from_ms: i64,
    read_ms: i64,
) -> (LiveFeed, Rc<RefCell<Vec<i64>>>) {
    let reads = Rc::new(RefCell::new(Vec::new()));
    let (time, seen) = (clock.clone(), Rc::clone(&reads));
    let feed = LiveFeed::new(
        move |_, to| {
            seen.borrow_mut().push(time.0.get());
            time.0.set(time.0.get() + read_ms);
            Ok(vec![Event::Tick { at_ms: to }])
        },
        Box::new(clock.clone()),
        LiveOptions {
            from_ms,
            until_ms: None,
            lag_ms: 0,
            poll_ms: 3 * SEC as u64,
            max_window_ms: 60 * SEC,
        },
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    (feed, reads)
}

#[test]
fn live_feed_waits_one_poll_after_each_caught_up_read_and_none_while_catching_up() {
    let clock = FakeClock(Rc::new(Cell::new(END)));
    let (mut feed, reads) = ticking_feed(&clock, END - 150 * SEC + 1, 12 * SEC);

    for _ in 0..5 {
        feed.next().unwrap().unwrap();
    }

    let at: Vec<i64> = reads.borrow().iter().map(|t| (t - END) / SEC).collect();
    assert_eq!(at, [0, 12, 24, 39, 54]);
}

#[test]
fn live_feed_fails_when_the_clock_steps_back_far() {
    let clock = FakeClock(Rc::new(Cell::new(END)));
    let (mut feed, _) = ticking_feed(&clock, END - SEC, 0);
    feed.next().unwrap().unwrap();

    clock.0.set(END - 17 * HOUR);

    match feed.next() {
        Some(Err(FeedError::Source(why))) => assert!(why.contains("clock stepped back"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn live_feed_rides_out_a_small_step_back() {
    let clock = FakeClock(Rc::new(Cell::new(END)));
    let (mut feed, _) = ticking_feed(&clock, END - SEC, 0);
    feed.next().unwrap().unwrap();

    clock.0.set(END - 30 * SEC);

    let next = feed.next().unwrap().unwrap();
    assert!(next.cursor().available_at_ms > END, "{next:?}");
}

#[test]
fn live_feed_waits_for_a_start_in_the_future() {
    let clock = FakeClock(Rc::new(Cell::new(END)));
    let (mut feed, reads) = ticking_feed(&clock, END + HOUR, 0);

    feed.next().unwrap().unwrap();

    assert!(reads.borrow()[0] >= END + HOUR);
}
