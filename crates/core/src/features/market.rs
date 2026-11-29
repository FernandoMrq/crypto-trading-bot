//! Binance market features: returns and realized volatility of the klines of the context.
//!
//! A window is missing when the newest bar is stale, the bars are not contiguous, a
//! delivered klines gap overlaps it, or a close does not parse.

use super::{FeatureConfig, FeatureSpec, interval_ms};
use crate::{Context, Kline, Table};

#[derive(Debug, Clone, Copy)]
pub(super) enum Feature {
    Return { symbol: usize, bars: u32 },
    Volatility { symbol: usize, bars: u32 },
}

pub(super) fn features(cfg: &FeatureConfig) -> Vec<(FeatureSpec, Feature)> {
    let mut out = Vec::new();
    for (symbol, name) in cfg.market_symbols.iter().enumerate() {
        let name = name.to_lowercase();
        for &bars in &cfg.kline_windows {
            let inputs = format!(
                "{} {} klines, last {bars} contiguous bars",
                cfg.market_symbols[symbol], cfg.kline_interval
            );
            for (kind, f) in [
                ("ret", Feature::Return { symbol, bars }),
                ("vol", Feature::Volatility { symbol, bars }),
            ] {
                out.push((
                    FeatureSpec {
                        name: format!("{name}_{kind}_{bars}b"),
                        version: 1,
                        inputs: inputs.clone(),
                    },
                    f,
                ));
            }
        }
    }
    out
}

pub(super) fn eval(f: &Feature, ctx: &Context, cfg: &FeatureConfig) -> Option<f64> {
    let (symbol, bars) = match *f {
        Feature::Return { symbol, bars } | Feature::Volatility { symbol, bars } => (symbol, bars),
    };
    let step = interval_ms(&cfg.kline_interval)?;
    let series = ctx.klines(cfg.market_symbols.get(symbol)?, &cfg.kline_interval)?;
    let n = bars as usize;
    let tail: Vec<&Kline> = series.iter().rev().take(n + 1).rev().collect();
    let (first, last) = (tail.first()?, tail.last()?);
    let whole = tail.len() == n + 1
        && ctx.now_ms() - last.close_time_ms <= 2 * step
        && tail
            .windows(2)
            .all(|w| w[1].open_time_ms - w[0].open_time_ms == step)
        && !ctx.gap_overlaps(&[Table::Klines], first.open_time_ms, ctx.now_ms());
    if !whole {
        return None;
    }
    let closes: Vec<f64> = tail
        .iter()
        .map(|k| {
            k.close
                .parse::<f64>()
                .ok()
                .filter(|c| c.is_finite() && *c > 0.0)
        })
        .collect::<Option<_>>()?;
    match f {
        Feature::Return { .. } => Some(closes[n] / closes[0] - 1.0),
        Feature::Volatility { .. } => Some(
            closes
                .windows(2)
                .map(|w| (w[1] / w[0]).ln().powi(2))
                .sum::<f64>()
                .sqrt(),
        ),
    }
}
