//! Cost-aware labels: what the standard buy and the shared exits would have returned.
//!
//! A decision point is labelled by replaying the store with a probe strategy that buys
//! the pair on exactly that tick (the strategies crate builds it from `config/strategies.toml`:
//! sizing, slippage cap and exits) through the plan 2 fill model, with every intent
//! approved: the label measures the market, and risk limits are applied at execution.
//! A label is computed only when its horizon has closed inside the data and no gap
//! touches it; otherwise it is `Unknown`.

use std::collections::BTreeMap;

use bot_core::{ContextConfig, Cursor, Gap, Side, Strategy, Table};
use serde::Deserialize;

use crate::dataset::{BuildRequest, FeatureRow};
use crate::{ApproveAll, Fill, Outcome, ReplayFeed, ReplayOptions, SimConfig, SimError, run};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelClass {
    Win,
    Loss,
    /// Bought, but the exit was refused, written off, or did not complete in the horizon.
    Unsellable,
    /// The standard buy was never sent, or reverted.
    NoFill,
    /// Horizon open at the end of the data, or a gap inside it.
    Unknown,
}

impl LabelClass {
    pub const ALL: [LabelClass; 5] = [
        LabelClass::Win,
        LabelClass::Loss,
        LabelClass::Unsellable,
        LabelClass::NoFill,
        LabelClass::Unknown,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            LabelClass::Win => "win",
            LabelClass::Loss => "loss",
            LabelClass::Unsellable => "unsellable",
            LabelClass::NoFill => "no_fill",
            LabelClass::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Label {
    pub class: LabelClass,
    /// Round-trip result in wei after gas; zero for `Unknown`.
    pub net_wei: i128,
    pub horizon_end_ms: i64,
}

/// Parsed from `config/labels.toml`; every field is required.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabelConfig {
    pub settle_grace_ms: i64,
    pub folds: usize,
    pub embargo_extra_ms: i64,
}

impl LabelConfig {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let c: LabelConfig = toml::from_str(text).map_err(|e| e.to_string())?;
        if c.settle_grace_ms < 0 || c.embargo_extra_ms < 0 || c.folds == 0 {
            return Err(
                "settle_grace_ms and embargo_extra_ms must not be negative; folds at least 1"
                    .into(),
            );
        }
        Ok(c)
    }
}

/// A probe strategy and what the labels need to know about its exits.
pub struct ProbeBuild {
    pub strategy: Box<dyn Strategy>,
    pub config_hash: String,
    pub max_hold_ms: i64,
}

/// Builds the probe that buys each pair once, on its first tick with age in
/// `min_age_ms..=max_age_ms` (one tick wide), and exits through the shared rules.
pub type ProbeFactory<'a> = dyn Fn(i64, i64) -> Result<ProbeBuild, String> + 'a;

/// The label of one decision point from the fills of its pair in the probe run.
///
/// Only fills delivered by `horizon_end_ms` count. `data_end_ms` is the last instant the
/// data covers; `gaps` are `(from_ms, to_ms)` spans of missing data.
pub fn classify(
    decision_ms: i64,
    horizon_end_ms: i64,
    data_end_ms: i64,
    gaps: &[(i64, i64)],
    fills: &[&Fill],
) -> Label {
    let label = |class, net_wei| Label {
        class,
        net_wei,
        horizon_end_ms,
    };
    let touched = gaps
        .iter()
        .any(|&(from, to)| from <= horizon_end_ms && to >= decision_ms);
    if data_end_ms < horizon_end_ms || touched {
        return label(LabelClass::Unknown, 0);
    }
    let ours: Vec<&Fill> = fills
        .iter()
        .copied()
        .filter(|f| {
            f.cursor.available_at_ms <= horizon_end_ms
                && f.intent.input_cursor.available_at_ms >= decision_ms
        })
        .collect();
    let signed = |v: u128| i128::try_from(v).unwrap_or(i128::MAX);
    let gas: i128 = ours.iter().map(|f| signed(f.gas_wei.0)).sum();
    let bought = ours
        .iter()
        .find(|f| f.intent.side == Side::Buy && f.outcome == Outcome::Filled);
    let Some(buy) = bought else {
        return label(LabelClass::NoFill, -gas);
    };
    let sold = ours
        .iter()
        .find(|f| f.intent.side == Side::Sell && f.outcome == Outcome::Filled);
    let Some(sell) = sold else {
        return label(LabelClass::Unsellable, -signed(buy.amount_in.0) - gas);
    };
    let net = signed(sell.amount_out.0) - signed(buy.amount_in.0) - gas;
    label(
        if net > 0 {
            LabelClass::Win
        } else {
            LabelClass::Loss
        },
        net,
    )
}

/// Labels every row, one probe run per decision age.
pub fn label_rows(
    req: &BuildRequest,
    rows: &[FeatureRow],
    ages_ms: &[i64],
    sim: &SimConfig,
    cfg: &LabelConfig,
) -> Result<Vec<Label>, SimError> {
    let BuildRequest {
        store,
        probe,
        from_ms,
        to_ms,
        progress,
        ..
    } = *req;
    let tick_ms = ReplayOptions::default().tick_ms;
    let data_end_ms = to_ms - 1;
    let gaps: Vec<(i64, i64)> = store
        .scan::<Gap>(Cursor::end_of(data_end_ms))
        .map_err(|e| SimError::Feed(bot_core::FeedError::Source(e.to_string())))?
        .into_iter()
        .filter(|g| g.table != Table::Klines)
        .map(|g| (g.from_ms, g.to_ms))
        .collect();
    let mut labels = vec![None; rows.len()];
    for (age_index, &age_ms) in ages_ms.iter().enumerate() {
        let mut p = probe(age_ms, age_ms + tick_ms - 1)
            .map_err(|e| SimError::Feed(bot_core::FeedError::InvalidOptions(e)))?;
        let mut feed = ReplayFeed::new(store, from_ms, data_end_ms, ReplayOptions::default())?
            .with_progress(progress);
        let report = run(
            &mut feed,
            p.strategy.as_mut(),
            &mut ApproveAll,
            sim,
            ContextConfig::default(),
        )?;
        let mut by_pair: BTreeMap<&str, Vec<&Fill>> = BTreeMap::new();
        for f in &report.fills {
            by_pair.entry(&f.intent.pair).or_default().push(f);
        }
        let horizon_ms = p.max_hold_ms + cfg.settle_grace_ms;
        for (slot, row) in labels
            .iter_mut()
            .zip(rows)
            .filter(|(_, r)| r.age_index == age_index)
        {
            let fills = by_pair
                .get(row.pair.as_str())
                .map_or(&[][..], Vec::as_slice);
            *slot = Some(classify(
                row.decision_ms,
                row.decision_ms + horizon_ms,
                data_end_ms,
                &gaps,
                fills,
            ));
        }
    }
    labels
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| {
            SimError::Feed(bot_core::FeedError::InvalidOptions(
                "a row has an age index outside the configured ages".into(),
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_rejects_zero_folds_and_negative_times() {
        let ok = "settle_grace_ms = 1\nfolds = 2\nembargo_extra_ms = 0\n";
        assert!(LabelConfig::from_toml(ok).is_ok());
        assert!(LabelConfig::from_toml(&ok.replace("folds = 2", "folds = 0")).is_err());
        assert!(LabelConfig::from_toml(&ok.replace("= 1\n", "= -1\n")).is_err());
        assert!(LabelConfig::from_toml("folds = 2").is_err());
    }
}
