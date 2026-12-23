//! `cryptobot features export` and `cryptobot dataset build`: wire the dataset code of
//! `sim` to the configuration files and the baseline strategies' exit rules (this is the
//! composition root; `sim` cannot depend on `strategies`).

use std::error::Error;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use sim::Progress;
use sim::dataset::{BuildRequest, ExportRequest, build_dataset, export_features};
use sim::holdout::parse_time_ms;
use store::Store;

use crate::replay::StrategyConfigs;

#[derive(clap::Args)]
pub struct CommonArgs {
    /// Start of the range (inclusive): RFC 3339, YYYY-MM-DD or Unix milliseconds
    #[arg(long)]
    from: String,
    /// End of the range (exclusive), same formats
    #[arg(long)]
    to: String,
    /// Defaults to $CRYPTOBOT_DATA_DIR, else ~/.local/share/cryptobot
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Folder with features.toml, labels.toml, sim.toml, holdout.toml and strategies.toml
    #[arg(long, default_value = "config")]
    config_dir: PathBuf,
    /// Where holdout-access.log goes
    #[arg(long, default_value = "runs")]
    runs_dir: PathBuf,
    /// Use a range that touches the locked holdout period (logged)
    #[arg(long)]
    unlock_holdout: bool,
}

#[derive(clap::Args)]
pub struct ExportArgs {
    #[command(flatten)]
    common: CommonArgs,
    /// Parquet file to write
    #[arg(long, default_value = "runs/features.parquet")]
    out: PathBuf,
}

#[derive(clap::Args)]
pub struct BuildArgs {
    #[command(flatten)]
    common: CommonArgs,
    /// The dataset goes to <out-dir>/<dataset id>/
    #[arg(long, default_value = "runs/datasets")]
    out_dir: PathBuf,
    /// Print one JSON line per simulated hour to stderr: step, steps, done, total
    #[arg(long)]
    progress: bool,
}

fn open(c: &CommonArgs) -> Result<Store, Box<dyn Error>> {
    let root = match &c.data_dir {
        Some(d) => d.clone(),
        None => Store::default_root()?,
    };
    Ok(Store::open_read_only(&root)?)
}

fn now_ms() -> Result<i64, Box<dyn Error>> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64)
}

fn print_missing(share: &std::collections::BTreeMap<String, f64>) {
    println!("missing share per feature:");
    for (name, s) in share {
        println!("  {name}: {:.1}%", s * 100.0);
    }
}

pub fn export(args: ExportArgs) -> Result<(), Box<dyn Error>> {
    let c = &args.common;
    let read = |f: &str| std::fs::read_to_string(c.config_dir.join(f));
    let store = open(c)?;
    let s = export_features(&ExportRequest {
        store: &store,
        features_toml: &read("features.toml")?,
        holdout_toml: &read("holdout.toml")?,
        from_ms: parse_time_ms(&c.from)?,
        to_ms: parse_time_ms(&c.to)?,
        unlock_holdout: c.unlock_holdout,
        out: &args.out,
        runs_dir: &c.runs_dir,
        now_ms: now_ms()?,
    })?;
    println!("features: {} rows -> {}", s.rows, s.path.display());
    println!("feature manifest sha256: {}", s.feature_manifest_sha256);
    print_missing(&s.missing_share);
    Ok(())
}

pub fn build(args: BuildArgs) -> Result<(), Box<dyn Error>> {
    let c = &args.common;
    let read = |f: &str| std::fs::read_to_string(c.config_dir.join(f));
    let strategies = StrategyConfigs::from_toml(&read("strategies.toml")?)?;
    let probe = |min_age: i64, max_age: i64| strategies.label_probe(min_age, max_age);
    let store = open(c)?;
    let progress = args.progress.then(Progress::stderr);
    let s = build_dataset(&BuildRequest {
        store: &store,
        features_toml: &read("features.toml")?,
        labels_toml: &read("labels.toml")?,
        sim_toml: &read("sim.toml")?,
        holdout_toml: &read("holdout.toml")?,
        probe: &probe,
        from_ms: parse_time_ms(&c.from)?,
        to_ms: parse_time_ms(&c.to)?,
        unlock_holdout: c.unlock_holdout,
        out_dir: &args.out_dir,
        runs_dir: &c.runs_dir,
        now_ms: now_ms()?,
        progress: progress.as_ref(),
    })?;
    println!("dataset id: {}", s.dataset_id);
    println!("folder: {}", s.dir.display());
    println!("rows: {}; classes: {:?}", s.rows, s.classes);
    println!(
        "horizon {} ms, embargo {} ms; data manifest {} segments",
        s.horizon_ms, s.embargo_ms, s.data_manifest_segments
    );
    for f in &s.folds {
        println!(
            "fold {}: train <= {} valid [{}, {})\n  train {:?}\n  valid {:?}",
            f.fold, f.train_until_ms, f.valid_from_ms, f.valid_to_ms, f.train, f.valid
        );
    }
    print_missing(&s.missing_share);
    Ok(())
}
