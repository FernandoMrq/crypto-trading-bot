use std::error::Error;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use collect::binance::{self, Config};
use collect::http::ReqwestHttp;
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
    }
    Ok(())
}
