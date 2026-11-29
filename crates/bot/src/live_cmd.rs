//! `cryptobot live status|reconcile` (feature `live` only).
//!
//! Neither command can send: `status` reads the configuration and the journal, and `reconcile`
//! reads the chain through the public endpoints of `config/rpc.toml` and writes only journal
//! records. Sending goes through `live::Executor`, which refuses unless `config/live.toml` is
//! enabled and gate-approved; the gated `live run` that drives it belongs to the live-gate slice.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Subcommand};
use collect::bsc_pairs;
use collect::http::ReqwestHttp;
use collect::rpc_pool::RpcPool;
use live::{Address, Journal, LiveConfig, Rpc, State};
use serde_json::Value;

#[derive(Subcommand)]
pub enum LiveAction {
    /// Show whether live sending is enabled, the configured wallet and the journal's state
    Status(CommonArgs),
    /// Resolve unresolved journal entries against the chain (reads the chain, never sends)
    Reconcile(ReconcileArgs),
}

#[derive(Args)]
pub struct CommonArgs {
    #[arg(long, default_value = "config/live.toml")]
    live_config: PathBuf,
    /// Defaults to ~/.local/state/cryptobot/live
    #[arg(long)]
    journal_dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct ReconcileArgs {
    #[command(flatten)]
    common: CommonArgs,
    #[arg(long, default_value = "config/rpc.toml")]
    rpc_config: PathBuf,
}

/// `live::Rpc` over the collector's endpoint pool (failover across the configured endpoints).
struct PoolRpc(RpcPool<ReqwestHttp>);

impl Rpc for PoolRpc {
    fn call(
        &self,
        method: &str,
        params: Value,
    ) -> impl std::future::Future<Output = Result<Value, String>> + Send {
        let method = method.to_owned();
        async move { self.0.call(&method, params).await }
    }
}

fn journal_dir(args: &CommonArgs) -> Result<PathBuf, Box<dyn Error>> {
    args.journal_dir
        .clone()
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| PathBuf::from(h).join(".local/state/cryptobot/live"))
        })
        .ok_or_else(|| "cannot find the home directory; pass --journal-dir".into())
}

pub fn status(args: &CommonArgs) -> Result<(), Box<dyn Error>> {
    let cfg = LiveConfig::load(&args.live_config)?;
    println!("enabled: {}", cfg.enabled);
    println!(
        "wallet: {}",
        if cfg.wallet_address.is_empty() {
            "(not set)"
        } else {
            &cfg.wallet_address
        }
    );
    match cfg.check_enabled() {
        Ok(_) => println!("sending: allowed by the configuration"),
        Err(why) => println!("sending: refused ({why})"),
    }
    let dir = journal_dir(args)?;
    if !Path::new(&dir).exists() {
        println!("journal: none at {}", dir.display());
        return Ok(());
    }
    let journal = Journal::open(&dir)?;
    let open = journal.open_entries();
    let count = |s: State| journal.entries().filter(|e| e.state == s).count();
    println!(
        "journal: {} (confirmed {}, failed {}, unresolved {})",
        journal.path().display(),
        count(State::Confirmed),
        count(State::Failed),
        open.len()
    );
    for e in open {
        println!("  {} {:?} nonce {:?}", e.key, e.state, e.nonce);
    }
    Ok(())
}

pub async fn reconcile(args: ReconcileArgs) -> Result<(), Box<dyn Error>> {
    let cfg = LiveConfig::load(&args.common.live_config)?;
    let wallet = Address::from_hex(&cfg.wallet_address)
        .map_err(|_| "wallet_address in the live config is not set")?;
    let rpc = bsc_pairs::Config::from_toml(&std::fs::read_to_string(&args.rpc_config)?)?;
    let http = ReqwestHttp::new()?.with_retries(1);
    let pool = PoolRpc(RpcPool::new(
        http,
        &rpc.endpoints,
        &rpc.canary_pair,
        rpc.canary_min_blocks,
    ));
    let mut journal = Journal::open(&journal_dir(&args.common)?)?;
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
    let reports = live::reconcile(&mut journal, &pool, &wallet, now).await?;
    if reports.is_empty() {
        println!("nothing to reconcile");
    }
    for r in reports {
        println!("{} {:?}", r.key, r.outcome);
    }
    Ok(())
}
