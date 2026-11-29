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
        /// Collect up to the current finalized head and exit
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
            let root = match data_dir {
                Some(d) => d,
                None => Store::default_root()?,
            };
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
            let root = match data_dir {
                Some(d) => d,
                None => Store::default_root()?,
            };
            let store = Store::open(&root)?;
            let http = ReqwestHttp::new()?
                .with_min_interval(std::time::Duration::ZERO)
                .with_retries(1);
            let mut pool = RpcPool::new(
                http,
                &config.endpoints,
                &config.canary_pair,
                config.canary_min_blocks,
            );
            let rows = pool.probe(&bsc_pairs::ALL_TOPICS).await;
            println!("{}", probe_table(&rows));
            println!(
                "backfill capped at the deepest probed log depth: {} blocks",
                pool.max_depth()
            );
            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
            tokio::spawn(async move {
                wait_for_shutdown().await;
                flag.store(true, Ordering::Relaxed);
            });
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
                Some(Ok(t)) => println!(
                    "snapshots taken: {} (sellable yes {}, no {}, unknown {}), failed: {}, skipped (already passed): {}, dropped (lag): {}, requests: {}",
                    t.taken,
                    t.yes,
                    t.no,
                    t.unknown,
                    t.failed,
                    t.skipped_passed,
                    t.dropped_lag,
                    t.requests
                ),
                Some(Err(e)) => eprintln!("token snapshots stopped: {e}"),
                None => {}
            }
            let s = collected?;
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
    }
    Ok(())
}
