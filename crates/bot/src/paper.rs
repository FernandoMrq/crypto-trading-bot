//! `cryptobot paper`, `status`, `stop`, `resume` and `paper-compare`: the operator's view of
//! paper trading. A separate module (like `replay`) so `main.rs` stays the command list.
//!
//! Paper trading only reads the store, so it runs beside the collector, and it writes
//! only to its own run folder (default `<data-dir>/paper/<run-id>/`).

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bot_core::ContextConfig;
use exec::{
    AlertKind, Alerter, AlertsConfig, KillSwitch, LiveFeed, LiveOptions, PaperOptions, PaperStatus,
    SystemClock, run_paper, stall_monitor,
};
use sim::holdout::parse_time_ms;
use sim::{ReplayFeed, ReplayOptions, SimConfig, read_window, risk_config_from_toml};
use store::Store;
use strategies::MODEL_SIGNAL;

use crate::replay::{LayaArgs, StrategyConfigs};

#[derive(clap::Args)]
pub struct PaperArgs {
    /// no_trade, buy_every_new_pair, filtered_new_pair, model_signal or kline_momentum
    #[arg(long)]
    strategy: String,
    /// model_signal only: folder with model.onnx and model.json (one fold's export)
    #[arg(long)]
    model_dir: Option<PathBuf>,
    /// Laya veto-only advisor for model_signal (HTTP backend)
    #[command(flatten)]
    laya: LayaArgs,
    /// Store to tail (read-only). Defaults to $CRYPTOBOT_DATA_DIR, else ~/.local/share/cryptobot
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Run folder for the audit log and status; default <data-dir>/paper/<run-id>
    #[arg(long)]
    out: Option<PathBuf>,
    /// First instant to deliver: RFC 3339, YYYY-MM-DD or Unix milliseconds; default now
    #[arg(long)]
    from: Option<String>,
    /// Stop after delivering this instant (same formats); default: run until stopped
    #[arg(long)]
    until: Option<String>,
    /// Stop after this many wall-clock seconds
    #[arg(long)]
    pub max_seconds: Option<u64>,
    /// Rows are delivered once this old, so the collector has stored them
    #[arg(long, default_value_t = 60)]
    lag_secs: i64,
    #[arg(long, default_value_t = 5)]
    poll_secs: u64,
    /// Blocks after each fill whose real reserves are written to the audit log
    #[arg(long, default_value_t = 20)]
    reserve_blocks: u64,
    /// Folder with sim.toml, risk.toml, strategies.toml and alerts.toml
    #[arg(long, default_value = "config")]
    config_dir: PathBuf,
}

#[derive(clap::Args)]
pub struct StatusArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// A paper run folder; default the newest under <data-dir>/paper
    #[arg(long)]
    run_dir: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct ControlArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long, default_value = "config")]
    config_dir: PathBuf,
    /// Why (recorded with the stop)
    #[arg(long, default_value = "operator")]
    reason: String,
}

#[derive(clap::Args)]
pub struct CompareArgs {
    /// A finished paper run folder
    #[arg(long)]
    run_dir: PathBuf,
    /// model_signal only: folder with model.onnx and model.json (one fold's export)
    #[arg(long)]
    model_dir: Option<PathBuf>,
    /// Laya veto-only advisor for model_signal (HTTP backend)
    #[command(flatten)]
    laya: LayaArgs,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long, default_value = "config")]
    config_dir: PathBuf,
}

fn now_ms() -> i64 {
    use exec::Clock;
    SystemClock.now_ms()
}

fn read_config(dir: &Path, file: &str) -> Result<String, String> {
    std::fs::read_to_string(dir.join(file))
        .map_err(|e| format!("{}: {e}", dir.join(file).display()))
}

fn control_dir(data_dir: Option<PathBuf>) -> Result<PathBuf, String> {
    let root = match data_dir {
        Some(d) => d,
        None => Store::default_root().map_err(|e| e.to_string())?,
    };
    Ok(root.join("paper"))
}

fn alerter(config_dir: &Path, base: &Path) -> Result<(Rc<Alerter>, AlertsConfig), String> {
    let cfg = AlertsConfig::from_toml(&read_config(config_dir, "alerts.toml")?)?;
    Ok((Rc::new(Alerter::new(cfg.sink(base), Vec::new())), cfg))
}

pub fn run(args: PaperArgs, stop: Arc<AtomicBool>) -> Result<(), String> {
    let (sim_toml, risk_toml) = (
        read_config(&args.config_dir, "sim.toml")?,
        read_config(&args.config_dir, "risk.toml")?,
    );
    let sim_config = SimConfig::from_toml(&sim_toml)?;
    let risk = risk_config_from_toml(&risk_toml)?;
    let configs = StrategyConfigs::from_toml(&read_config(&args.config_dir, "strategies.toml")?)?;
    let features_toml = if args.strategy == MODEL_SIGNAL {
        read_config(&args.config_dir, "features.toml")?
    } else {
        String::new()
    };
    let laya = args.laya.resolve()?;
    let mut build = configs.build_named(
        &args.strategy,
        None,
        &features_toml,
        args.model_dir.as_deref(),
        laya.as_ref(),
    )?;

    let root = match &args.data_dir {
        Some(d) => d.clone(),
        None => Store::default_root().map_err(|e| e.to_string())?,
    };
    let store = Store::open_read_only(&root).map_err(|e| e.to_string())?;
    let started = now_ms();
    let run_id = format!("{started}-{}", args.strategy);
    let out_dir = args
        .out
        .clone()
        .unwrap_or_else(|| root.join("paper").join(&run_id));
    let (alerter, alerts) = alerter(&args.config_dir, &out_dir)?;

    let from_ms = match &args.from {
        Some(f) => parse_time_ms(f)?,
        None => started - args.lag_secs * 1000,
    };
    let until_ms = args.until.as_deref().map(parse_time_ms).transpose()?;
    let read_opts = ReplayOptions::default();
    let mut feed = LiveFeed::new(
        move |a, b| read_window(&store, a, b, read_opts),
        Box::new(SystemClock),
        LiveOptions {
            from_ms,
            until_ms,
            lag_ms: args.lag_secs * 1000,
            poll_ms: args.poll_secs * 1000,
            max_window_ms: 3_600_000,
        },
        stop,
    )
    .map_err(|e| e.to_string())?
    .on_window(stall_monitor(
        Rc::clone(&alerter),
        alerts.stall_after_secs * 1000,
    ));

    println!(
        "paper run {run_id}: strategy {}, from {from_ms} ms",
        args.strategy
    );
    println!("data (read-only): {}", root.display());
    println!("audit log and status: {}", out_dir.display());
    let opts = PaperOptions {
        run_id,
        from_ms,
        out_dir: out_dir.clone(),
        kill_switch: KillSwitch::new(&root.join("paper")),
        status_every_ms: 2_000,
        reserve_blocks: args.reserve_blocks,
    };
    let report = run_paper(
        &mut feed,
        build.strategy.as_mut(),
        risk,
        &sim_config,
        ContextConfig::default(),
        &opts,
        &alerter,
        &SystemClock,
    )?;
    println!(
        "stopped: {} intents, {} fills or rejections, {} open positions, {} alerts not delivered",
        report.decisions.len(),
        report.fills.len(),
        report.book.positions().count(),
        alerter.failures().len()
    );
    Ok(())
}

pub fn status(args: StatusArgs) -> Result<(), String> {
    let dir = control_dir(args.data_dir)?;
    let kill = KillSwitch::new(&dir);
    let run_dir = match args.run_dir {
        Some(d) => Some(d),
        None => newest_run(&dir),
    };
    match run_dir.map(|d| PaperStatus::read(&d)) {
        Some(Ok(s)) => print!("{}", s.render(now_ms(), kill.is_set())),
        Some(Err(e)) => return Err(e),
        None => println!(
            "no paper run found under {}\nkill switch: {}",
            dir.display(),
            if kill.is_set() {
                "SET (buys blocked)"
            } else {
                "clear"
            }
        ),
    }
    Ok(())
}

/// A running run beats a stopped one; then the newest. Run folders are named
/// `<start ms>-<strategy>`, but a wrong clock can put a stopped run in the future.
/// A crashed run keeps saying `running`, so it also needs a status written close to now
/// (either direction: it may have crashed under a clock that was ahead).
fn newest_run(dir: &Path) -> Option<PathBuf> {
    const FRESH_MS: u64 = 10 * 60 * 1000;
    let now = now_ms();
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.path().join("status.json").is_file())
        .max_by_key(|e| {
            let running = PaperStatus::read(&e.path())
                .is_ok_and(|s| s.state == "running" && s.updated_ms.abs_diff(now) <= FRESH_MS);
            (running, e.file_name())
        })
        .map(|e| e.path())
}

pub fn stop(args: ControlArgs) -> Result<(), String> {
    let dir = control_dir(args.data_dir)?;
    let at = now_ms();
    let changed = KillSwitch::new(&dir)
        .set(at, &args.reason)
        .map_err(|e| e.to_string())?;
    println!(
        "{}",
        if changed {
            "kill switch set: buys are blocked, sells still allowed"
        } else {
            "kill switch was already set"
        }
    );
    if changed {
        notify(
            &args.config_dir,
            &dir,
            at,
            &format!("kill switch SET ({})", args.reason),
        );
    }
    Ok(())
}

pub fn resume(args: ControlArgs) -> Result<(), String> {
    let dir = control_dir(args.data_dir)?;
    let at = now_ms();
    let changed = KillSwitch::new(&dir).clear(at).map_err(|e| e.to_string())?;
    println!(
        "{}",
        if changed {
            "kill switch cleared"
        } else {
            "kill switch was not set"
        }
    );
    if changed {
        notify(&args.config_dir, &dir, at, "kill switch CLEARED");
    }
    Ok(())
}

/// The switch is already changed; an alert that cannot be sent only gets reported.
fn notify(config_dir: &Path, dir: &Path, at_ms: i64, text: &str) {
    match alerter(config_dir, dir) {
        Ok((a, _)) => a.send(AlertKind::KillSwitch, at_ms, text),
        Err(e) => eprintln!("alert not sent: {e}"),
    }
}

pub fn compare(args: CompareArgs) -> Result<(), String> {
    let audit_path = args.run_dir.join("audit.jsonl");
    let audit = std::fs::read_to_string(&audit_path)
        .map_err(|e| format!("{}: {e}", audit_path.display()))?;
    let span = exec::span(&audit)?;
    let configs = StrategyConfigs::from_toml(&read_config(&args.config_dir, "strategies.toml")?)?;
    let features_toml = if span.strategy == MODEL_SIGNAL {
        read_config(&args.config_dir, "features.toml")?
    } else {
        String::new()
    };
    let laya = args.laya.resolve()?;
    let mut build = configs.build_named(
        &span.strategy,
        None,
        &features_toml,
        args.model_dir.as_deref(),
        laya.as_ref(),
    )?;
    let sim_config = SimConfig::from_toml(&read_config(&args.config_dir, "sim.toml")?)?;
    let mut approver = sim::RiskApprover::new(risk_config_from_toml(&read_config(
        &args.config_dir,
        "risk.toml",
    )?)?);
    let root = match args.data_dir {
        Some(d) => d,
        None => Store::default_root().map_err(|e| e.to_string())?,
    };
    let store = Store::open_read_only(&root).map_err(|e| e.to_string())?;
    let mut feed = ReplayFeed::new(&store, span.from_ms, span.to_ms, ReplayOptions::default())
        .map_err(|e| e.to_string())?;
    let replay = sim::run(
        &mut feed,
        build.strategy.as_mut(),
        &mut approver,
        &sim_config,
        ContextConfig::default(),
    )
    .map_err(|e| e.to_string())?;
    let c = exec::compare(&audit, &replay)?;
    println!(
        "span {}..={} ms, strategy {}\npaper: {} decisions, {} fills; replay: {} decisions, {} fills",
        span.from_ms,
        span.to_ms,
        span.strategy,
        c.paper_decisions,
        c.paper_fills,
        c.replay_decisions,
        c.replay_fills
    );
    if c.differences.is_empty() {
        println!("no differences");
    } else {
        println!("{} differences:", c.differences.len());
        for d in &c.differences {
            println!("  {d}");
        }
    }
    Ok(())
}
