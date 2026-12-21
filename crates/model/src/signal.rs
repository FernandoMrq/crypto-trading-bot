//! `model_signal`: the entry rule that turns a calibrated probability into a buy.
//!
//! [`Scorer`] is the pure decision over one feature row; [`ModelSignal`] feeds it the rows
//! the replay (and live trading) reach, through the same `FeatureSet` and `DecisionClock`
//! the training dataset used. Anything the model could not have seen in training is
//! [`Assessment::NoOpinion`], and a `NoOpinion` is never a buy.

use bot_core::features::{DecisionClock, FeatureSet};
use bot_core::{Context, EntryGate, EntrySignal, Event};

use crate::laya::{LayaVeto, render_state};
use crate::onnx::{ModelCard, OnnxModel};

/// Thresholds and the list of features that must be present, from `config/strategies.toml`.
#[derive(Debug, Clone, PartialEq)]
pub struct SignalConfig {
    pub min_probability: f64,
    /// Expected net result per buy, in BNB, that must be exceeded.
    pub min_expected_value_bnb: f64,
    pub required_features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NoOpinion {
    MissingRequired(String),
    NonFinite(String),
    OutOfRange { feature: String, value: f64 },
    Inference(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Assessment {
    NoOpinion(NoOpinion),
    /// A score, but below a threshold.
    Hold {
        probability: f64,
        expected_value_bnb: f64,
    },
    Buy {
        probability: f64,
        expected_value_bnb: f64,
    },
}

pub struct Scorer {
    model: OnnxModel,
    cfg: SignalConfig,
    required: Vec<usize>,
}

impl Scorer {
    pub fn new(model: OnnxModel, cfg: SignalConfig) -> Result<Self, String> {
        let features = &model.card().features;
        let required = cfg
            .required_features
            .iter()
            .map(|name| {
                features
                    .iter()
                    .position(|f| f == name)
                    .ok_or_else(|| format!("required feature {name:?} is not a model input"))
            })
            .collect::<Result<_, _>>()?;
        if !cfg.min_probability.is_finite() || !cfg.min_expected_value_bnb.is_finite() {
            return Err("thresholds must be finite".into());
        }
        Ok(Self {
            model,
            cfg,
            required,
        })
    }

    pub fn card(&self) -> &ModelCard {
        self.model.card()
    }

    pub fn config(&self) -> &SignalConfig {
        &self.cfg
    }

    /// One value per model input, in model order; `None` is a missing feature.
    pub fn assess(&self, values: &[Option<f64>]) -> Assessment {
        let card = self.model.card();
        let no = |n| Assessment::NoOpinion(n);
        if values.len() != card.features.len() {
            return no(NoOpinion::Inference(format!(
                "expected {} features, got {}",
                card.features.len(),
                values.len()
            )));
        }
        if let Some(&i) = self.required.iter().find(|&&i| values[i].is_none()) {
            return no(NoOpinion::MissingRequired(card.features[i].clone()));
        }
        let mut inputs = Vec::with_capacity(values.len());
        for (name, value) in card.features.iter().zip(values) {
            let Some(v) = *value else {
                inputs.push(f32::NAN);
                continue;
            };
            if !v.is_finite() || !(v as f32).is_finite() {
                return no(NoOpinion::NonFinite(name.clone()));
            }
            if let Some(Some([lo, hi])) = card.input_range.get(name) {
                let width = hi - lo;
                let margin = card.range_margin
                    * if width > 0.0 {
                        width
                    } else {
                        lo.abs().max(1.0)
                    };
                if v < lo - margin || v > hi + margin {
                    return no(NoOpinion::OutOfRange {
                        feature: name.clone(),
                        value: v,
                    });
                }
            }
            inputs.push(v as f32);
        }
        let probability = match self.model.probability(&inputs) {
            Ok(p) if p.is_finite() => p,
            Ok(_) => {
                return no(NoOpinion::Inference(
                    "the model returned a non-finite score".into(),
                ));
            }
            Err(e) => return no(NoOpinion::Inference(e.to_string())),
        };
        let expected_value_bnb =
            probability * card.mean_win_net_bnb + (1.0 - probability) * card.mean_nonwin_net_bnb;
        if probability >= self.cfg.min_probability
            && expected_value_bnb > self.cfg.min_expected_value_bnb
        {
            Assessment::Buy {
                probability,
                expected_value_bnb,
            }
        } else {
            Assessment::Hold {
                probability,
                expected_value_bnb,
            }
        }
    }
}

/// The entry gate behind the `model_signal` strategy.
pub struct ModelSignal {
    scorer: Scorer,
    features: FeatureSet,
    clock: DecisionClock,
    laya: Option<LayaVeto>,
}

impl ModelSignal {
    /// Refuses a model whose input list is not exactly the manifest's column list.
    pub fn new(scorer: Scorer, features: FeatureSet) -> Result<Self, String> {
        if !features
            .manifest()
            .names()
            .eq(scorer.card().features.iter().map(String::as_str))
        {
            return Err("the model's inputs are not the feature manifest's columns".into());
        }
        let clock = DecisionClock::new(features.config());
        Ok(Self {
            scorer,
            features,
            clock,
            laya: None,
        })
    }

    /// Adds a veto-only Laya advisor: it can remove a numeric buy, never add one.
    pub fn with_laya(mut self, laya: LayaVeto) -> Self {
        self.laya = Some(laya);
        self
    }

    pub fn laya(&self) -> Option<&LayaVeto> {
        self.laya.as_ref()
    }
}

impl EntryGate for ModelSignal {
    fn identity(&self) -> String {
        let (card, cfg) = (self.scorer.card(), self.scorer.config());
        let laya = match &self.laya {
            Some(veto) => format!(
                " laya={} min_win_probability={}",
                veto.advisor().identity(),
                veto.min_win_probability()
            ),
            None => " laya=none".into(),
        };
        format!(
            "model={} manifest={} min_probability={} min_expected_value_bnb={} required={:?}{}",
            card.model_id,
            card.feature_manifest_sha256,
            cfg.min_probability,
            cfg.min_expected_value_bnb,
            cfg.required_features,
            laya
        )
    }

    fn model_id(&self) -> Option<&str> {
        Some(&self.scorer.card().model_id)
    }

    fn entries(&mut self, ctx: &Context, event: &Event) -> Vec<EntrySignal> {
        let mut out = Vec::new();
        for point in self.clock.due(ctx, event) {
            let Some(state) = ctx.pair(&point.pair) else {
                continue;
            };
            let values = self.features.compute(ctx, state);
            if let Assessment::Buy {
                probability,
                expected_value_bnb,
            } = self.scorer.assess(&values)
            {
                let (card, cfg) = (self.scorer.card(), self.scorer.config());
                let mut reason = format!(
                    "model_signal model={} manifest={} age_index={} probability={probability:.6} \
                     min_probability={} expected_value_bnb={expected_value_bnb:.9} \
                     min_expected_value_bnb={}",
                    card.model_id,
                    card.feature_manifest_sha256,
                    point.age_index,
                    cfg.min_probability,
                    cfg.min_expected_value_bnb
                );
                if let Some(veto) = &self.laya {
                    let names = self.features.manifest().names();
                    let features: Vec<(&str, Option<f64>)> =
                        names.zip(values.iter().copied()).collect();
                    let snapshot = state.snapshot();
                    let state_text = render_state(
                        snapshot.map(|s| s.name.as_str()),
                        snapshot.map(|s| s.symbol.as_str()),
                        &point.pair,
                        point.age_index,
                        &features,
                    );
                    let outcome = veto.check(&state_text);
                    if outcome.is_veto() {
                        continue;
                    }
                    reason.push(' ');
                    reason.push_str(&outcome.describe());
                }
                out.push(EntrySignal {
                    pair: point.pair,
                    reason,
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::Path;

    use bot_core::features::FeatureConfig;

    use super::*;

    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

    fn scorer(min_probability: f64, min_expected_value_bnb: f64) -> Scorer {
        let model = OnnxModel::load(Path::new(FIXTURE), "fixture-manifest").unwrap();
        Scorer::new(
            model,
            SignalConfig {
                min_probability,
                min_expected_value_bnb,
                required_features: vec!["age_blocks".into(), "liquidity_bnb".into()],
            },
        )
        .unwrap()
    }

    /// age_blocks, liquidity_bnb, f2, f3, f4, f5 (f5 is never present in training).
    fn row() -> Vec<Option<f64>> {
        vec![
            Some(50.0),
            Some(0.5),
            Some(1.0),
            Some(-0.3),
            Some(0.2),
            None,
        ]
    }

    fn no_opinion(a: Assessment) -> NoOpinion {
        match a {
            Assessment::NoOpinion(n) => n,
            other => panic!("expected NoOpinion, got {other:?}"),
        }
    }

    #[test]
    fn a_missing_required_feature_is_no_opinion() {
        let mut v = row();
        v[1] = None;
        assert_eq!(
            no_opinion(scorer(0.0, -1.0).assess(&v)),
            NoOpinion::MissingRequired("liquidity_bnb".into())
        );
    }

    #[test]
    fn a_non_finite_value_is_no_opinion_even_when_the_feature_is_optional() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300] {
            let mut v = row();
            v[2] = Some(bad);
            assert_eq!(
                no_opinion(scorer(0.0, -1.0).assess(&v)),
                NoOpinion::NonFinite("f2".into())
            );
        }
    }

    #[test]
    fn a_value_outside_the_training_range_is_no_opinion() {
        let mut v = row();
        v[0] = Some(10_000.0);
        assert!(matches!(
            no_opinion(scorer(0.0, -1.0).assess(&v)),
            NoOpinion::OutOfRange { feature, .. } if feature == "age_blocks"
        ));
        // Just inside the margin is scored.
        v[0] = Some(373.0 + 30.0);
        assert!(!matches!(
            scorer(0.0, -1.0).assess(&v),
            Assessment::NoOpinion(_)
        ));
    }

    #[test]
    fn an_optional_missing_feature_is_scored_as_nan_like_in_training() {
        let s = scorer(0.0, -1.0);
        let mut v = row();
        v[3] = None;
        let Assessment::Buy { probability, .. } = s.assess(&v) else {
            panic!("a missing optional feature must still be scored");
        };
        let inputs = [50.0, 0.5, 1.0, f32::NAN, 0.2, f32::NAN];
        assert_eq!(probability, s.model.probability(&inputs).unwrap());
    }

    #[test]
    fn thresholds_decide_between_buy_and_hold() {
        let p = match scorer(0.0, -1.0).assess(&row()) {
            Assessment::Buy { probability, .. } => probability,
            other => panic!("{other:?}"),
        };
        assert!(matches!(
            scorer(p + 1e-9, -1.0).assess(&row()),
            Assessment::Hold { .. }
        ));
        assert!(matches!(
            scorer(0.0, 1.0).assess(&row()),
            Assessment::Hold { .. }
        ));
    }

    #[test]
    fn the_same_row_gives_the_same_assessment() {
        let s = scorer(0.0, -1.0);
        assert_eq!(s.assess(&row()), s.assess(&row()));
    }

    #[test]
    fn expected_value_uses_the_training_mean_win_and_loss() {
        let s = scorer(0.0, -1.0);
        let Assessment::Buy {
            probability,
            expected_value_bnb,
        } = s.assess(&row())
        else {
            panic!("expected a buy");
        };
        let expected = probability * 0.003 + (1.0 - probability) * -0.008;
        assert!((expected_value_bnb - expected).abs() < 1e-15);
    }

    #[test]
    fn an_unknown_required_feature_is_refused() {
        let model = OnnxModel::load(Path::new(FIXTURE), "fixture-manifest").unwrap();
        let cfg = SignalConfig {
            min_probability: 0.5,
            min_expected_value_bnb: 0.0,
            required_features: vec!["nope".into()],
        };
        assert!(Scorer::new(model, cfg).is_err());
    }

    #[test]
    fn a_model_whose_inputs_are_not_the_manifest_is_refused() {
        let set = FeatureSet::new(FeatureConfig {
            quote_token: "0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c".into(),
            decision_ages_ms: vec![120_000],
            windows_ms: vec![60_000],
            market_symbols: vec![],
            kline_interval: "1m".into(),
            kline_windows: vec![5],
            snapshot_methods: vec!["simulate_v1".into()],
        })
        .unwrap();
        assert!(ModelSignal::new(scorer(0.5, 0.0), set).is_err());
    }
}
