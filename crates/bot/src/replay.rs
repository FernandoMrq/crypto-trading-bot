//! `cryptobot replay`: wires the replay engine to the baseline strategies.
//!
//! Strategy parameters live in `config/strategies.toml`; `strategies` itself parses
//! nothing, so this is where the file becomes configuration.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use model::{ModelSignal, OnnxModel, Scorer, SignalConfig};
use serde::Deserialize;
use sim::dataset::{feature_manifest_sha256, feature_set_from_toml};
use sim::holdout::parse_time_ms;
use sim::labels::ProbeBuild;
use sim::report::{ReplayRequest, StrategyBuild, WalkForward, replay};
use store::Store;
use strategies::{
    BUY_EVERY_NEW_PAIR, ExitConfig, FILTERED_NEW_PAIR, Filters, KLINE_MOMENTUM, KlineMomentum,
    KlineMomentumConfig, MODEL_SIGNAL, NO_TRADE, NewPair, NewPairConfig, NoTrade, OrderConfig,
};

#[derive(clap::Args)]
pub struct ReplayArgs {
    /// no_trade, buy_every_new_pair, filtered_new_pair, model_signal or kline_momentum
    #[arg(long)]
    strategy: String,
    /// Start of the range (inclusive): RFC 3339, YYYY-MM-DD or Unix milliseconds
    #[arg(long)]
    from: String,
    /// End of the range (exclusive), same formats
    #[arg(long)]
    to: String,
    /// Recorded in run.json; the replay has no randomness
    #[arg(long, default_value_t = 0)]
    seed: u64,
    /// Defaults to $CRYPTOBOT_DATA_DIR, else ~/.local/share/cryptobot
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Execution delay in blocks; overrides config/sim.toml
    #[arg(long)]
    latency: Option<u64>,
    /// Replay a range that touches the locked holdout period (logged)
    #[arg(long)]
    unlock_holdout: bool,
    /// Rerun at latency 2, 4, 8, 20 blocks and slippage caps 500, 1500, 3000 bps
    #[arg(long)]
    sweep: bool,
    /// Consecutive windows as <window_days>:<step_days>, reported per window
    #[arg(long)]
    walk_forward: Option<String>,
    /// Folder with sim.toml, risk.toml, holdout.toml, strategies.toml and features.toml
    #[arg(long, default_value = "config")]
    config_dir: PathBuf,
    /// model_signal only: folder with model.onnx and model.json (one fold's export)
    #[arg(long)]
    model_dir: Option<PathBuf>,
    /// DIAGNOSTIC ONLY: replace the risk engine with approve-all. Shows how a strategy
    /// ranks opportunities when risk rejects everything; the result is not tradable.
    #[arg(long)]
    diagnostic_no_risk: bool,
    /// Where run folders are written
    #[arg(long, default_value = "runs")]
    runs_dir: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrderSection {
    quote_token: String,
    max_spend_wei: u64,
    slippage_bps: u32,
    expiry_ms: i64,
    unknown_tax_bps: u32,
    tax_method: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExitsSection {
    take_profit_bps: u32,
    stop_loss_bps: u32,
    max_hold_ms: i64,
    liquidity_drop_bps: u32,
    retry_ms: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewPairSection {
    min_age_ms: i64,
    max_age_ms: i64,
    max_data_age_ms: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilteredSection {
    min_quote_liquidity_wei: u64,
    max_tax_bps: u32,
    min_lp_burned_share_bps: u32,
    min_observed_sells: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KlineSection {
    symbol: String,
    interval: String,
    lookback: usize,
    hold_bars: usize,
    notional_wei: u64,
    cost_bps: u32,
    expiry_ms: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelSignalSection {
    min_probability: f64,
    min_expected_value_bnb: f64,
    required_features: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategyConfigs {
    order: OrderSection,
    exits: ExitsSection,
    new_pair: NewPairSection,
    filtered_new_pair: FilteredSection,
    kline_momentum: KlineSection,
    model_signal: ModelSignalSection,
}

impl StrategyConfigs {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let c: StrategyConfigs = toml::from_str(text).map_err(|e| e.to_string())?;
        if c.order.slippage_bps > 10_000 || c.order.unknown_tax_bps > 10_000 {
            return Err("slippage_bps and unknown_tax_bps must be at most 10000".into());
        }
        if c.order.expiry_ms <= 0 || c.kline_momentum.lookback == 0 {
            return Err("expiry_ms and lookback must be positive".into());
        }
        if !(0.0..=1.0).contains(&c.model_signal.min_probability) {
            return Err("model_signal min_probability must be within 0 and 1".into());
        }
        Ok(c)
    }

    /// `model_signal`: the standard buy and exits, entered when the model at `model_dir`
    /// says so. `features_toml` is the manifest the running code computes; a model trained
    /// on another one is refused.
    pub fn build_model_signal(
        &self,
        features_toml: &str,
        model_dir: &Path,
        slippage_bps: Option<u32>,
    ) -> Result<StrategyBuild, String> {
        let set = feature_set_from_toml(features_toml)?;
        let model = OnnxModel::load(model_dir, &feature_manifest_sha256(set.manifest()))
            .map_err(|e| e.to_string())?;
        let m = &self.model_signal;
        let scorer = Scorer::new(
            model,
            SignalConfig {
                min_probability: m.min_probability,
                min_expected_value_bnb: m.min_expected_value_bnb,
                required_features: m.required_features.clone(),
            },
        )?;
        let s = NewPair::gated(
            self.new_pair_config(slippage_bps),
            Box::new(ModelSignal::new(scorer, set)?),
        );
        Ok(StrategyBuild {
            config_hash: s.config_hash().to_owned(),
            strategy: Box::new(s),
            kline_cost_bps: self.kline_momentum.cost_bps,
        })
    }

    /// Builds a named strategy, including model-backed ones; `features_toml` and
    /// `model_dir` are required only for `model_signal` and ignored for the others.
    pub fn build_named(
        &self,
        name: &str,
        slippage_bps: Option<u32>,
        features_toml: &str,
        model_dir: Option<&Path>,
    ) -> Result<StrategyBuild, String> {
        if name != MODEL_SIGNAL {
            return self.build(name, slippage_bps);
        }
        let dir = model_dir.ok_or("model_signal needs --model-dir")?;
        self.build_model_signal(features_toml, dir, slippage_bps)
    }

    fn new_pair_config(&self, slippage_bps: Option<u32>) -> NewPairConfig {
        let (o, e, n) = (&self.order, &self.exits, &self.new_pair);
        NewPairConfig {
            order: OrderConfig {
                quote_token: o.quote_token.clone(),
                max_spend_wei: o.max_spend_wei.into(),
                slippage_bps: slippage_bps.unwrap_or(o.slippage_bps).min(10_000),
                expiry_ms: o.expiry_ms,
                unknown_tax_bps: o.unknown_tax_bps,
                tax_method: o.tax_method.clone(),
            },
            exits: ExitConfig {
                take_profit_bps: e.take_profit_bps,
                stop_loss_bps: e.stop_loss_bps,
                max_hold_ms: e.max_hold_ms,
                liquidity_drop_bps: e.liquidity_drop_bps,
                retry_ms: e.retry_ms,
            },
            min_age_ms: n.min_age_ms,
            max_age_ms: n.max_age_ms,
            max_data_age_ms: n.max_data_age_ms,
        }
    }

    /// The standard buy behind the dataset labels: `buy_every_new_pair` held to one
    /// tick-wide age window, so it buys a pair on exactly one decision tick, then exits
    /// through the shared rules.
    pub fn label_probe(&self, min_age_ms: i64, max_age_ms: i64) -> Result<ProbeBuild, String> {
        let mut cfg = self.new_pair_config(None);
        cfg.min_age_ms = min_age_ms;
        cfg.max_age_ms = max_age_ms;
        let s = NewPair::buy_every(cfg);
        Ok(ProbeBuild {
            config_hash: s.config_hash().to_owned(),
            max_hold_ms: self.exits.max_hold_ms,
            strategy: Box::new(s),
        })
    }

    /// The named strategy; `slippage_bps` replaces the configured cap (the sweep uses it).
    pub fn build(&self, name: &str, slippage_bps: Option<u32>) -> Result<StrategyBuild, String> {
        let kline_cost_bps = self.kline_momentum.cost_bps;
        let (strategy, config_hash): (Box<dyn bot_core::Strategy>, String) = match name {
            NO_TRADE => {
                let s = NoTrade::new();
                let h = s.config_hash().to_owned();
                (Box::new(s), h)
            }
            BUY_EVERY_NEW_PAIR => {
                let s = NewPair::buy_every(self.new_pair_config(slippage_bps));
                let h = s.config_hash().to_owned();
                (Box::new(s), h)
            }
            FILTERED_NEW_PAIR => {
                let f = &self.filtered_new_pair;
                let s = NewPair::filtered(
                    self.new_pair_config(slippage_bps),
                    Filters {
                        min_quote_liquidity_wei: f.min_quote_liquidity_wei.into(),
                        max_tax_bps: f.max_tax_bps,
                        min_lp_burned_share_bps: f.min_lp_burned_share_bps,
                        min_observed_sells: f.min_observed_sells,
                    },
                );
                let h = s.config_hash().to_owned();
                (Box::new(s), h)
            }
            KLINE_MOMENTUM => {
                let k = &self.kline_momentum;
                let s = KlineMomentum::new(KlineMomentumConfig {
                    symbol: k.symbol.clone(),
                    interval: k.interval.clone(),
                    lookback: k.lookback,
                    hold_bars: k.hold_bars,
                    notional_wei: k.notional_wei.into(),
                    cost_bps: k.cost_bps,
                    expiry_ms: k.expiry_ms,
                });
                let h = s.config_hash().to_owned();
                (Box::new(s), h)
            }
            other => {
                return Err(format!(
                    "unknown strategy {other:?}; one of {NO_TRADE}, {BUY_EVERY_NEW_PAIR}, \
                     {FILTERED_NEW_PAIR}, {KLINE_MOMENTUM}"
                ));
            }
        };
        Ok(StrategyBuild {
            strategy,
            config_hash,
            kline_cost_bps,
        })
    }
}

fn parse_walk_forward(s: &str) -> Result<WalkForward, String> {
    let bad = || format!("--walk-forward must look like 30:7 (window days:step days), got {s:?}");
    let (w, t) = s.split_once(':').ok_or_else(bad)?;
    let (window_days, step_days) = (
        w.parse::<u32>().map_err(|_| bad())?,
        t.parse::<u32>().map_err(|_| bad())?,
    );
    if window_days == 0 || step_days == 0 {
        return Err(bad());
    }
    Ok(WalkForward {
        window_days,
        step_days,
    })
}

pub fn run(args: ReplayArgs) -> Result<(), Box<dyn Error>> {
    let read = |file: &str| {
        std::fs::read_to_string(args.config_dir.join(file))
            .map_err(|e| format!("{}: {e}", args.config_dir.join(file).display()))
    };
    let (sim_toml, risk_toml, holdout_toml) =
        (read("sim.toml")?, read("risk.toml")?, read("holdout.toml")?);
    let configs = StrategyConfigs::from_toml(&read("strategies.toml")?)?;
    let root = match &args.data_dir {
        Some(d) => d.clone(),
        None => Store::default_root()?,
    };
    let store = Store::open(&root)?;
    let name = args.strategy.as_str();
    let features_toml = if name == MODEL_SIGNAL {
        read("features.toml")?
    } else {
        String::new()
    };
    let factory = |slippage: Option<u32>| {
        configs.build_named(name, slippage, &features_toml, args.model_dir.as_deref())
    };
    let summary = replay(&ReplayRequest {
        store: &store,
        factory: &factory,
        sim_toml: &sim_toml,
        risk_toml: &risk_toml,
        holdout_toml: &holdout_toml,
        from_ms: parse_time_ms(&args.from)?,
        to_ms: parse_time_ms(&args.to)?,
        seed: args.seed,
        latency_blocks: args.latency,
        unlock_holdout: args.unlock_holdout,
        sweep: args.sweep,
        diagnostic_no_risk: args.diagnostic_no_risk,
        walk_forward: args
            .walk_forward
            .as_deref()
            .map(parse_walk_forward)
            .transpose()?,
        runs_dir: &args.runs_dir,
        now_ms: SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64,
    })?;
    println!("run folder: {}", summary.dir.display());
    if let Some(m) = summary.metrics {
        println!("{}", m.disclaimer);
        println!("kind: {} ({})", m.kind, m.label);
        println!(
            "net result: {} BNB (headline; open positions marked pessimistically)",
            m.net_result.bnb
        );
        println!(
            "gross result: {} BNB (before gas, fees and tax; not a headline)",
            m.gross_result.bnb
        );
        println!(
            "trades: {} filled orders, {} closed, win rate {}; max drawdown {} BNB",
            m.trade_count,
            m.closed_trades,
            m.win_rate.as_deref().unwrap_or("n/a"),
            m.max_drawdown.bnb
        );
        println!(
            "gas {} BNB; failed transactions {}; unsellable or rugged positions {} (loss {} BNB)",
            m.gas.bnb,
            m.failed_transactions,
            m.unsellable_or_rugged_positions,
            m.unsellable_or_rugged_loss.bnb
        );
        println!(
            "open positions at the end: {}; gaps in the range: {} ({} ms)",
            m.open_positions.count, m.gaps.gaps_delivered, m.gaps.total_gap_ms
        );
        println!(
            "intents: {}; never sent: {:?}",
            m.intents, m.rejected_orders
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn shipped_config_builds_every_strategy_with_distinct_hashes() {
        let c =
            StrategyConfigs::from_toml(include_str!("../../../config/strategies.toml")).unwrap();
        let names = [
            NO_TRADE,
            BUY_EVERY_NEW_PAIR,
            FILTERED_NEW_PAIR,
            KLINE_MOMENTUM,
        ];
        let builds: Vec<_> = names.iter().map(|n| c.build(n, None).unwrap()).collect();

        for (n, b) in names.iter().zip(&builds) {
            assert_eq!(b.strategy.name(), *n);
            assert_eq!(b.config_hash.len(), 64);
        }
        let hashes: std::collections::BTreeSet<_> = builds.iter().map(|b| &b.config_hash).collect();
        assert_eq!(hashes.len(), names.len());
        assert_ne!(
            c.build(FILTERED_NEW_PAIR, Some(500)).unwrap().config_hash,
            builds[2].config_hash
        );
        assert!(c.build("nope", None).is_err());
    }

    #[test]
    fn label_probe_buys_in_a_one_tick_window_and_carries_the_shared_exits() {
        let c =
            StrategyConfigs::from_toml(include_str!("../../../config/strategies.toml")).unwrap();

        let probe = c.label_probe(120_000, 122_999).unwrap();
        let other = c.label_probe(300_000, 302_999).unwrap();

        assert_eq!(probe.max_hold_ms, 1_800_000);
        assert_eq!(probe.strategy.name(), BUY_EVERY_NEW_PAIR);
        assert_ne!(probe.config_hash, other.config_hash);
    }

    #[test]
    fn shipped_spend_is_within_risk_limits() {
        let c =
            StrategyConfigs::from_toml(include_str!("../../../config/strategies.toml")).unwrap();
        let risk = sim::risk_config_from_toml(include_str!("../../../config/risk.toml")).unwrap();

        assert!(u128::from(c.order.max_spend_wei) <= risk.max_spend_per_trade_wei);
        assert_eq!(c.order.tax_method, risk.tax_method);
        assert_eq!(c.order.unknown_tax_bps, risk.unknown_tax_bps);
    }

    #[test]
    fn walk_forward_argument_needs_two_positive_numbers() {
        assert_eq!(
            parse_walk_forward("30:7").unwrap(),
            WalkForward {
                window_days: 30,
                step_days: 7
            }
        );
        for bad in ["30", "0:7", "a:b", "30:0", ""] {
            assert!(parse_walk_forward(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn model_signal_refuses_a_model_trained_on_another_feature_manifest() {
        let c =
            StrategyConfigs::from_toml(include_str!("../../../config/strategies.toml")).unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../model/tests/fixtures");

        let err = c
            .build_model_signal(
                include_str!("../../../config/features.toml"),
                &fixture,
                None,
            )
            .err()
            .unwrap();

        assert!(err.contains("feature manifest"), "{err}");
    }

    #[test]
    fn build_named_dispatches_model_signal_and_requires_its_model_dir() {
        let c =
            StrategyConfigs::from_toml(include_str!("../../../config/strategies.toml")).unwrap();
        let features = include_str!("../../../config/features.toml");
        let err = match c.build_named(MODEL_SIGNAL, None, features, None) {
            Err(e) => e,
            Ok(_) => panic!("model_signal without a model dir must fail"),
        };
        assert!(err.contains("--model-dir"), "{err}");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../model/tests/fixtures");
        let err = match c.build_named(MODEL_SIGNAL, None, features, Some(&fixture)) {
            Err(e) => e,
            Ok(_) => panic!("the fixture has another feature manifest"),
        };
        assert!(err.contains("feature manifest"), "{err}");
        assert!(c.build_named(NO_TRADE, None, "", None).is_ok());
    }

    #[test]
    fn model_signal_thresholds_outside_zero_to_one_are_rejected() {
        let text = include_str!("../../../config/strategies.toml")
            .replace("min_probability = 0.5", "min_probability = 1.5");

        assert!(StrategyConfigs::from_toml(&text).is_err());
    }
}
