//! `cryptobot live status|reconcile|approve|cancel` (feature `live` only).
//!
//! `status` reads the configuration and the journal (read-only, no lock). `reconcile` reads the
//! chain through `read_urls` and writes only journal records (and the kill switch on a foreign
//! nonce). `approve` signs the configuration with the bot wallet and prints the `gate_signature`
//! line. `cancel` is the only command here that can send: through `live::Executor`, which refuses
//! unless `config/live.toml` is enabled and approved, and only for a transaction past its deadline
//! plus grace. The gated `live run` belongs to the live-gate slice.

use std::error::Error;
use std::future::Future;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Subcommand};
use collect::http::{HttpPost, ReqwestHttp};
use collect::rpc_pool::{EndpointConfig, Role, RpcPool, redact_url};
use exec::{KillSwitch, SystemClock};
use live::{Address, Executor, Journal, LiveConfig, Rpc, State};
use serde_json::{Value, json};

use crate::wallet::{UnlockArgs, unlock};

#[derive(Subcommand)]
pub enum LiveAction {
    /// Show whether live sending is enabled, the configured wallet and the journal's state
    Status(CommonArgs),
    /// Resolve unresolved journal entries against the chain (reads the chain, never sends)
    Reconcile(CommonArgs),
    /// Sign this exact live config with the bot wallet; prints the `gate_signature` line only
    Approve(ApproveArgs),
    /// Replace a transaction still unresolved past its deadline plus grace with a zero-value
    /// transfer to the wallet itself at the same nonce (sends, through the gated executor)
    Cancel(CancelArgs),
}

#[derive(Args)]
pub struct CommonArgs {
    #[arg(long, default_value = "config/live.toml")]
    live_config: PathBuf,
    /// Defaults to `journal_dir` of the live config
    #[arg(long)]
    journal_dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct ApproveArgs {
    #[arg(long, default_value = "config/live.toml")]
    live_config: PathBuf,
    #[command(flatten)]
    unlock: UnlockArgs,
}

#[derive(Args)]
pub struct CancelArgs {
    /// Journal key of the transaction to cancel (as `live status` lists it)
    key: String,
    #[command(flatten)]
    approve: ApproveArgs,
}

/// `live::Rpc` over the collector's endpoint pool (failover across `read_urls`).
struct PoolRpc(RpcPool<ReqwestHttp>);

impl Rpc for PoolRpc {
    fn call(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value, String>> + Send {
        let method = method.to_owned();
        async move { self.0.call(&method, params).await }
    }
}

fn read_pool(cfg: &LiveConfig) -> Result<PoolRpc, Box<dyn Error>> {
    let endpoints: Vec<EndpointConfig> = cfg
        .read_urls
        .iter()
        .map(|url| EndpointConfig {
            url: url.clone(),
            role: Role::State,
            min_interval_ms: 250,
        })
        .collect();
    let http = ReqwestHttp::new()?.with_retries(1);
    Ok(PoolRpc(RpcPool::new(http, &endpoints, &[], 0)))
}

/// The submission endpoint: one URL, one attempt, no failover. Errors name the host only.
struct SubmitRpc {
    http: ReqwestHttp,
    url: String,
}

impl Rpc for SubmitRpc {
    fn call(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value, String>> + Send {
        let body =
            json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
        async move {
            let host = redact_url(&self.url);
            let r = self
                .http
                .post_json(&self.url, body.as_bytes())
                .await
                .map_err(|e| format!("{host}: transport: {e}"))?;
            let v: Value = serde_json::from_slice(&r.body)
                .map_err(|_| format!("{host}: http {} without json", r.status))?;
            if let Some(err) = v.get("error") {
                let msg: String = err["message"]
                    .as_str()
                    .unwrap_or("rpc error")
                    .chars()
                    .take(300)
                    .collect();
                return Err(format!("{host}: {msg}"));
            }
            v.get("result")
                .cloned()
                .ok_or_else(|| format!("{host}: http {} without result", r.status))
        }
    }
}

fn journal_dir(args: &CommonArgs, cfg: &LiveConfig) -> Result<PathBuf, Box<dyn Error>> {
    match &args.journal_dir {
        Some(d) => Ok(d.clone()),
        None => Ok(cfg.journal_path()?),
    }
}

fn now_ms() -> Result<i64, Box<dyn Error>> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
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
    let dir = journal_dir(args, &cfg)?;
    if !dir.exists() {
        println!("journal: none at {}", dir.display());
        return Ok(());
    }
    let journal = Journal::open_read_only(&dir)?;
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
        println!(
            "  {} {:?} nonce {:?}{}",
            e.key,
            e.state,
            e.nonce,
            e.reason
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub async fn reconcile(args: CommonArgs) -> Result<(), Box<dyn Error>> {
    let cfg = LiveConfig::load(&args.live_config)?;
    let wallet = Address::from_hex(&cfg.wallet_address)
        .map_err(|_| "wallet_address in the live config is not set")?;
    let pool = read_pool(&cfg)?;
    let mut journal = Journal::open(&journal_dir(&args, &cfg)?)?;
    let kill = KillSwitch::new(&cfg.kill_switch_path()?);
    let reports = live::reconcile(
        &mut journal,
        &pool,
        &wallet,
        &kill,
        cfg.confirm_blocks,
        now_ms()?,
    )
    .await?;
    if reports.is_empty() {
        println!("nothing to reconcile");
    }
    for r in reports {
        println!("{} {:?}", r.key, r.outcome);
    }
    Ok(())
}

pub fn approve(args: &ApproveArgs) -> Result<(), Box<dyn Error>> {
    let cfg = LiveConfig::load(&args.live_config)?;
    cfg.validate()?;
    let wallet = unlock(&args.unlock)?;
    println!("gate_signature = \"{}\"", live::approve(&cfg, &wallet)?);
    Ok(())
}

pub async fn cancel(args: CancelArgs) -> Result<(), Box<dyn Error>> {
    let cfg = LiveConfig::load(&args.approve.live_config)?;
    // refuse before asking for the password when the config could never send
    cfg.check_enabled()?;
    let wallet = unlock(&args.approve.unlock)?;
    let reader = read_pool(&cfg)?;
    let submitter = SubmitRpc {
        http: ReqwestHttp::new()?.with_retries(0),
        url: cfg.submit_url.clone(),
    };
    let journal = Journal::open(&cfg.journal_path()?)?;
    let kill = KillSwitch::new(&cfg.kill_switch_path()?);
    let mut ex =
        Executor::start(cfg, wallet, reader, submitter, SystemClock, kill, journal).await?;
    let sent = ex.cancel(&args.key).await?;
    println!(
        "cancel {} sent at nonce {}: {}",
        sent.key, sent.nonce, sent.tx_hash
    );
    Ok(())
}
