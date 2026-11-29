//! The exported model: an ONNX tree ensemble plus the facts `model.json` records about it.
//!
//! The ONNX graph returns the raw (uncalibrated) probability of a win. Calibration is
//! applied here from the parameters in `model.json`, so the raw score and the calibrated
//! probability can each be checked against Python on their own.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tract_onnx::prelude::*;

/// Raw scores are clipped here before the logit, as in `research/calibration.py`.
const EPS: f64 = 1e-6;

#[derive(Debug)]
pub enum ModelError {
    Io(String),
    Card(String),
    /// `model.json` was trained for a different feature manifest than the running code's.
    ManifestMismatch {
        expected: String,
        found: String,
    },
    /// `model.onnx` is not the file `model.json` describes.
    OnnxHashMismatch,
    Onnx(String),
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelError::Io(e) => write!(f, "cannot read the model: {e}"),
            ModelError::Card(e) => write!(f, "invalid model.json: {e}"),
            ModelError::ManifestMismatch { expected, found } => write!(
                f,
                "the model was trained on feature manifest {found}, this build computes {expected}"
            ),
            ModelError::OnnxHashMismatch => {
                write!(f, "model.onnx does not match the hash in model.json")
            }
            ModelError::Onnx(e) => write!(f, "ONNX error: {e}"),
        }
    }
}

impl std::error::Error for ModelError {}

/// How a raw score becomes a probability.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Calibration {
    /// `sigmoid(a * logit(p) + b)`.
    Platt { a: f64, b: f64 },
    /// Linear interpolation between breakpoints, clipped to the first and last.
    Isotonic { x: Vec<f64>, y: Vec<f64> },
}

impl Calibration {
    fn validate(&self) -> Result<(), String> {
        match self {
            Calibration::Platt { a, b } if a.is_finite() && b.is_finite() => Ok(()),
            Calibration::Isotonic { x, y }
                if !x.is_empty()
                    && x.len() == y.len()
                    && x.windows(2).all(|w| w[0] <= w[1])
                    && x.iter().chain(y).all(|v| v.is_finite()) =>
            {
                Ok(())
            }
            _ => Err("calibration parameters are empty, unsorted or not finite".into()),
        }
    }

    pub fn apply(&self, raw: f64) -> f64 {
        match self {
            Calibration::Platt { a, b } => {
                let p = raw.clamp(EPS, 1.0 - EPS);
                1.0 / (1.0 + (-(a * (p / (1.0 - p)).ln() + b)).exp())
            }
            Calibration::Isotonic { x, y } => {
                let last = x.len() - 1;
                if raw <= x[0] {
                    return y[0];
                }
                if raw >= x[last] {
                    return y[last];
                }
                // First breakpoint above `raw`; x[0] < raw < x[last] so 1 <= i <= last.
                let i = x.partition_point(|&v| v <= raw);
                let (x0, x1) = (x[i - 1], x[i]);
                y[i - 1] + (y[i] - y[i - 1]) * (raw - x0) / (x1 - x0)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Thresholds {
    pub min_probability: f64,
    pub min_expected_value_bnb: f64,
}

/// What `research/train_gbt.py` writes beside `model.onnx`.
#[derive(Debug, Clone, Deserialize)]
pub struct ModelCard {
    pub schema_version: u32,
    pub model_id: String,
    pub dataset_id: String,
    pub fold: u32,
    pub feature_manifest_sha256: String,
    /// Model input order; equals the feature manifest's column order.
    pub features: Vec<String>,
    pub required_features: Vec<String>,
    /// Training `[min, max]` per feature; `null` for a feature training never saw.
    pub input_range: BTreeMap<String, Option<[f64; 2]>>,
    /// Allowed distance outside the training range, as a share of its width.
    pub range_margin: f64,
    pub calibration: Calibration,
    pub mean_win_net_bnb: f64,
    pub mean_nonwin_net_bnb: f64,
    pub thresholds: Thresholds,
    pub onnx_sha256: String,
}

type Plan = std::sync::Arc<TypedRunnableModel>;

pub struct OnnxModel {
    card: ModelCard,
    plan: Plan,
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn onnx_err(e: impl fmt::Display) -> ModelError {
    ModelError::Onnx(e.to_string())
}

impl OnnxModel {
    /// Loads `<dir>/model.json` and `<dir>/model.onnx`. Refuses a model whose feature
    /// manifest hash differs from `expected_manifest_sha256` (the running code's) or
    /// whose ONNX file is not the one `model.json` hashes.
    pub fn load(dir: &Path, expected_manifest_sha256: &str) -> Result<Self, ModelError> {
        let read = |name: &str| {
            std::fs::read(dir.join(name))
                .map_err(|e| ModelError::Io(format!("{}: {e}", dir.join(name).display())))
        };
        let card: ModelCard = serde_json::from_slice(&read("model.json")?)
            .map_err(|e| ModelError::Card(e.to_string()))?;
        if card.schema_version != 1 {
            return Err(ModelError::Card(format!(
                "schema version {} is not supported",
                card.schema_version
            )));
        }
        if card.feature_manifest_sha256 != expected_manifest_sha256 {
            return Err(ModelError::ManifestMismatch {
                expected: expected_manifest_sha256.to_owned(),
                found: card.feature_manifest_sha256,
            });
        }
        card.calibration.validate().map_err(ModelError::Card)?;
        if card.features.is_empty()
            || card
                .required_features
                .iter()
                .any(|r| !card.features.contains(r))
        {
            return Err(ModelError::Card(
                "features are empty or a required feature is not one of them".into(),
            ));
        }
        let blob = read("model.onnx")?;
        if hex(&blob) != card.onnx_sha256 {
            return Err(ModelError::OnnxHashMismatch);
        }
        let plan = tract_onnx::onnx()
            .model_for_read(&mut blob.as_slice())
            .map_err(onnx_err)?
            .with_input_fact(0, f32::fact([1, card.features.len()]).into())
            .map_err(onnx_err)?
            .into_optimized()
            .map_err(onnx_err)?
            .into_runnable()
            .map_err(onnx_err)?;
        Ok(Self { card, plan })
    }

    pub fn card(&self) -> &ModelCard {
        &self.card
    }

    /// The model's own probability of a win, before calibration. `inputs` holds one value
    /// per feature in model order, `NaN` for a missing one.
    pub fn raw_score(&self, inputs: &[f32]) -> Result<f64, ModelError> {
        if inputs.len() != self.card.features.len() {
            return Err(ModelError::Onnx(format!(
                "expected {} inputs, got {}",
                self.card.features.len(),
                inputs.len()
            )));
        }
        let x = Tensor::from_shape(&[1, inputs.len()], inputs).map_err(onnx_err)?;
        let out = self.plan.run(tvec!(x.into())).map_err(onnx_err)?;
        // Outputs are `label` and `probabilities` ([1, 2]: loss, win).
        let probabilities = out
            .get(1)
            .ok_or_else(|| ModelError::Onnx("the model has no probabilities output".into()))?
            .to_plain_array_view::<f32>()
            .map_err(onnx_err)?;
        probabilities
            .get([0, 1])
            .map(|p| f64::from(*p))
            .ok_or_else(|| ModelError::Onnx("probabilities output has the wrong shape".into()))
    }

    pub fn calibrate(&self, raw: f64) -> f64 {
        self.card.calibration.apply(raw)
    }

    /// Calibrated probability of a win.
    pub fn probability(&self, inputs: &[f32]) -> Result<f64, ModelError> {
        Ok(self.calibrate(self.raw_score(inputs)?))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn platt_is_the_logistic_of_the_scaled_logit() {
        let c = Calibration::Platt { a: 2.0, b: -1.0 };
        // logit(0.5) = 0, so sigmoid(-1).
        assert!((c.apply(0.5) - 1.0 / (1.0 + 1f64.exp())).abs() < 1e-12);
        // 0 and 1 are clipped, never infinite.
        assert!(c.apply(0.0).is_finite() && c.apply(1.0) > 0.99);
    }

    #[test]
    fn isotonic_interpolates_and_clips_at_the_ends() {
        let c = Calibration::Isotonic {
            x: vec![0.1, 0.3, 0.3, 0.9],
            y: vec![0.0, 0.2, 0.5, 1.0],
        };
        assert_eq!(c.apply(0.0), 0.0);
        assert_eq!(c.apply(0.95), 1.0);
        assert!((c.apply(0.2) - 0.1).abs() < 1e-12);
        assert!((c.apply(0.6) - 0.75).abs() < 1e-12);
        // A repeated breakpoint is a step, not a division by zero.
        assert!(c.apply(0.3).is_finite());
    }

    #[test]
    fn calibration_with_bad_parameters_is_refused() {
        let unsorted = Calibration::Isotonic {
            x: vec![0.5, 0.1],
            y: vec![0.0, 1.0],
        };
        assert!(unsorted.validate().is_err());
        assert!(
            Calibration::Platt {
                a: f64::NAN,
                b: 0.0
            }
            .validate()
            .is_err()
        );
    }
}
