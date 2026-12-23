mod dataset;
#[cfg(feature = "live")]
mod live_cmd;
mod paper;
mod real_check;
mod replay;
mod report;
mod robot;
#[cfg(feature = "live")]
mod wallet;

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use collect::binance::{self, Config};
use collect::bsc_pairs::{self, CycleReport, Options};
use collect::http::ReqwestHttp;
use collect::rpc_pool::{RpcPool, probe_table};
use collect::runner::{DataDirLock, RunOptions, run_all};
use collect::token_snapshot;
use store::Store;

#[derive(Parser)]
#[command(
    name = "cryptobot",
    version,
    about = "BSC new-pair research and trading bot"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Fetch market data into the local store
    Collect {
        #[command(subcommand)]
        source: Source,
    },
    /// Inspect or rebuild the local store
    Data {
        #[command(subcommand)]
        action: DataAction,
    },
    /// Replay stored data through a baseline strategy and write a run report
    Replay(replay::ReplayArgs),
    /// Run one paper-money robot on public Binance data: no key, no order
    Robot(robot::RobotArgs),
    /// Model inputs computed from the replay context
    Features {
        #[command(subcommand)]
        action: FeaturesAction,
    },
    /// Training datasets: features, labels and walk-forward folds
    Dataset {
        #[command(subcommand)]
        action: DatasetAction,
    },
    /// Run a strategy on the live store with simulated fills and an audit log (cannot sign)
    Paper(paper::PaperArgs),
    /// Mode, positions, today's result, data age and kill-switch state of the paper run
    Status(paper::StatusArgs),
    /// Set the kill switch: the paper loop rejects buys and still allows sells
    Stop(paper::ControlArgs),
    /// Clear the kill switch
    Resume(paper::ControlArgs),
    /// Replay a finished paper run's span and report how its decisions and fills differ
    PaperCompare(paper::CompareArgs),
    /// What each approved order of a paper run would have delivered on the real network
    /// (simulated on public nodes; nothing is sent)
    RealCheck(real_check::RealCheckArgs),
    /// The bot's own encrypted wallet: create it, show its address, verify it
    #[cfg(feature = "live")]
    Wallet {
        #[command(subcommand)]
        action: wallet::WalletAction,
    },
    /// Live trading support: status, reconciliation, operator approval, cancel of a stuck send
    #[cfg(feature = "live")]
    Live {
        #[command(subcommand)]
        action: live_cmd::LiveAction,
    },
}

#[derive(Subcommand)]
enum DataAction {
    /// Coverage, gaps and disk usage (read-only, safe beside a running collector)
    Report {
        /// Defaults to $CRYPTOBOT_DATA_DIR, else ~/.local/share/cryptobot
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long, default_value_t = 7)]
        days: u32,
    },
    /// Re-derive every table from the raw segments (refused while a collector runs)
    Rebuild {
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum FeaturesAction {
    /// Write the decision points of a range as one Parquet file
    Export(dataset::ExportArgs),
}

#[derive(Subcommand)]
enum DatasetAction {
    /// Features, labels, fold assignments and a summary under one dataset identifier
    Build(dataset::BuildArgs),
}

#[derive(Subcommand)]
enum Source {
    /// Binance Spot klines from the public archives
    Binance {
        /// First month to fetch, as YYYY-MM
        #[arg(long)]
        from: String,
        #[arg(long, default_value = "config/binance-symbols.toml")]
        config: PathBuf,
        /// Defaults to $CRYPTOBOT_DATA_DIR, else ~/.local/share/cryptobot
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// BSC collector, token snapshots and the Binance tail in one process (the daemon)
    Run {
        #[arg(long, default_value = "config/rpc.toml")]
        rpc_config: PathBuf,
        #[arg(long, default_value = "config/binance-symbols.toml")]
        binance_config: PathBuf,
        /// Defaults to $CRYPTOBOT_DATA_DIR, else ~/.local/share/cryptobot
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// On an empty store, start this many blocks behind the head (capped by probed depth)
        #[arg(long, default_value_t = 0)]
        backfill_blocks: u64,
        /// First Binance month, as YYYY-MM (default: month of the oldest stored kline, else now)
        #[arg(long)]
        binance_from: Option<String>,
        /// Minutes between fetches of the Binance extra intervals; the main one runs every minute
        #[arg(long, default_value_t = 15)]
        binance_every_min: u64,
    },
    /// PancakeSwap V2 pairs and their pair events from public BSC RPC endpoints
    Bsc {
        #[arg(long, default_value = "config/rpc.toml")]
        config: PathBuf,
        /// Defaults to $CRYPTOBOT_DATA_DIR, else ~/.local/share/cryptobot
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// On an empty store, start this many blocks behind the head (capped by probed depth)
        #[arg(long, default_value_t = 0)]
        backfill_blocks: u64,
        /// Collect up to the current finalized head and exit; the last few blocks
        /// (fewer than `canary_min_blocks`) are left to the next run
        #[arg(long)]
        once: bool,
        /// Do not take token snapshots (they run beside the collector, never with --once)
        #[arg(long)]
        no_snapshots: bool,
    },
}

async fn wait_for_shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn data_root(dir: Option<PathBuf>) -> Result<PathBuf, Box<dyn Error>> {
    Ok(match dir {
        Some(d) => d,
        None => Store::default_root()?,
    })
}

fn spawn_shutdown_flag() -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    tokio::spawn(async move {
        wait_for_shutdown().await;
        flag.store(true, Ordering::Relaxed);
    });
    stop
}

async fn probed_pool(config: &bsc_pairs::Config) -> Result<RpcPool<ReqwestHttp>, Box<dyn Error>> {
    let http = ReqwestHttp::new()?
        .with_min_interval(std::time::Duration::ZERO)
        .with_retries(1);
    let mut pool = RpcPool::new(
        http,
        &config.endpoints,
        &config.canary_pairs,
        config.canary_min_blocks,
    );
    let rows = pool.probe(&bsc_pairs::ALL_TOPICS).await;
    println!("{}", probe_table(&rows));
    println!(
        "backfill capped at the deepest probed log depth: {} blocks",
        pool.max_depth()
    );
    Ok(pool)
}

fn print_snapshots(t: &token_snapshot::SnapshotSummary) {
    println!(
        "snapshots taken: {} (sellable yes {}, no {}, unknown {}), failed: {}, skipped (already passed): {}, dropped (lag): {}, requests: {}",
        t.taken, t.yes, t.no, t.unknown, t.failed, t.skipped_passed, t.dropped_lag, t.requests
    );
}

fn print_bsc_summary(s: &bsc_pairs::Summary) {
    println!(
        "cycles: {}, blocks: {}, new pairs: {}, events: {}, gaps: {}, start block: {:?}, head: {}, depth reached: {} of cap {} blocks",
        s.cycles,
        s.blocks,
        s.pairs,
        s.events,
        s.gaps,
        s.start_block,
        s.head_block,
        s.depth_reached,
        s.depth_cap
    );
}

fn print_cycle(r: &CycleReport) {
    println!(
        "blocks {}..={} new pairs {} events {} gaps {} endpoint {}",
        r.from_block,
        r.to_block,
        r.new_pairs,
        r.events,
        r.gaps,
        r.endpoints.join(",")
    );
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    match Cli::parse().command {
        Command::Collect {
            source:
                Source::Binance {
                    from,
                    config,
                    data_dir,
                },
        } => {
            let from = binance::parse_month(&from).ok_or("--from must look like 2026-10")?;
            let config = Config::from_toml(&std::fs::read_to_string(&config)?)?;
            let root = data_root(data_dir)?;
            let _lock = DataDirLock::acquire(&root)?;
            let store = Store::open(&root)?;
            let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
            let s = binance::collect_binance(&store, &ReqwestHttp::new()?, &config, from, now_ms)
                .await?;
            println!(
                "files fetched: {}, skipped (already present): {}, gaps: {}, rows appended: {}",
                s.fetched, s.skipped, s.gaps, s.rows
            );
        }
        Command::Collect {
            source:
                Source::Bsc {
                    config,
                    data_dir,
                    backfill_blocks,
                    once,
                    no_snapshots,
                },
        } => {
            let config = bsc_pairs::Config::from_toml(&std::fs::read_to_string(&config)?)?;
            let root = data_root(data_dir)?;
            let _lock = DataDirLock::acquire(&root)?;
            let store = Store::open(&root)?;
            let pool = probed_pool(&config).await?;
            let stop = spawn_shutdown_flag();
            let opts = Options {
                backfill_blocks,
                once,
            };
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let snapshots = !once && !no_snapshots;
            let collecting = async {
                let r = bsc_pairs::collect_bsc_notify(
                    &store,
                    &pool,
                    &config,
                    &opts,
                    &stop,
                    &mut print_cycle,
                    snapshots.then_some(&tx),
                )
                .await;
                stop.store(true, Ordering::Relaxed);
                r
            };
            let snapshotting = async {
                if !snapshots {
                    return None;
                }
                Some(token_snapshot::run_snapshots(&store, &pool, &config, &mut rx, &stop).await)
            };
            let (collected, snapped) = tokio::join!(collecting, snapshotting);
            match snapped {
                Some(Ok(t)) => print_snapshots(&t),
                Some(Err(e)) => eprintln!("token snapshots stopped: {e}"),
                None => {}
            }
            print_bsc_summary(&collected?);
        }
        Command::Collect {
            source:
                Source::Run {
                    rpc_config,
                    binance_config,
                    data_dir,
                    backfill_blocks,
                    binance_from,
                    binance_every_min,
                },
        } => {
            let bsc = bsc_pairs::Config::from_toml(&std::fs::read_to_string(&rpc_config)?)?;
            let binance_cfg = Config::from_toml(&std::fs::read_to_string(&binance_config)?)?;
            let binance_from = binance_from
                .map(|m| binance::parse_month(&m).ok_or("--binance-from must look like 2026-10"))
                .transpose()?;
            let root = data_root(data_dir)?;
            let _lock = DataDirLock::acquire(&root)?;
            let store = Store::open(&root)?;
            let pool = probed_pool(&bsc).await?;
            let stop = spawn_shutdown_flag();
            let opts = RunOptions {
                backfill_blocks,
                binance_from,
                binance_every_min,
            };
            let binance_http = ReqwestHttp::new()?;
            let r = run_all(
                &store,
                &pool,
                &bsc,
                &binance_cfg,
                &binance_http,
                &opts,
                &stop,
                &mut print_cycle,
            )
            .await;
            match &r.snapshots {
                Ok(t) => print_snapshots(t),
                Err(e) => eprintln!("token snapshots stopped: {e}"),
            }
            println!("binance tail runs: {}", r.binance_runs);
            print_bsc_summary(&r.bsc?);
        }
        Command::Data {
            action: DataAction::Report { data_dir, days },
        } => {
            let store = Store::open_read_only(&data_root(data_dir)?)?;
            let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
            print!("{}", report::render(&store, days, now_ms)?);
        }
        Command::Data {
            action: DataAction::Rebuild { data_dir },
        } => {
            let root = data_root(data_dir)?;
            let _lock = DataDirLock::acquire(&root)?;
            let store = Store::open(&root)?;
            store.rebuild(&collect::CombinedNormalizer)?;
            println!(
                "tables rebuilt from {} raw segments",
                store.segments().len()
            );
        }
        Command::Replay(args) => replay::run(args)?,
        Command::Features {
            action: FeaturesAction::Export(args),
        } => dataset::export(args)?,
        Command::Dataset {
            action: DatasetAction::Build(args),
        } => dataset::build(args)?,
        Command::Paper(args) => {
            let stop = spawn_shutdown_flag();
            if let Some(secs) = args.max_seconds {
                let flag = Arc::clone(&stop);
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(secs));
                    flag.store(true, Ordering::Relaxed);
                });
            }
            tokio::task::spawn_blocking(move || paper::run(args, stop)).await??;
        }
        Command::Status(args) => paper::status(args)?,
        Command::Stop(args) => paper::stop(args)?,
        Command::Resume(args) => paper::resume(args)?,
        Command::PaperCompare(args) => paper::compare(args)?,
        Command::RealCheck(args) => real_check::run(args, spawn_shutdown_flag()).await?,
        Command::Robot(args) => robot::run(args, wait_for_shutdown()).await?,
        #[cfg(feature = "live")]
        Command::Wallet { action } => wallet::run(action)?,
        #[cfg(feature = "live")]
        Command::Live { action } => match action {
            live_cmd::LiveAction::Status(args) => live_cmd::status(&args)?,
            live_cmd::LiveAction::Reconcile(args) => live_cmd::reconcile(args).await?,
            live_cmd::LiveAction::Approve(args) => live_cmd::approve(&args)?,
            live_cmd::LiveAction::Cancel(args) => live_cmd::cancel(args).await?,
        },
    }
    Ok(())
}
