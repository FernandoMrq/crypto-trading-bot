//! Rust predictions against the Python ones stored in `tests/fixtures/parity.json`
//! (written by `uv run python train_gbt.py fixture`).

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::time::Instant;

use model::{Calibration, ModelError, OnnxModel};
use serde::Deserialize;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
const MANIFEST: &str = "fixture-manifest";

#[derive(Deserialize)]
struct CalibrationCase {
    params: Calibration,
    outputs: Vec<f64>,
}

#[derive(Deserialize)]
struct Parity {
    inputs: Vec<Vec<Option<f64>>>,
    raw_onnxruntime: Vec<f64>,
    raw_lightgbm: Vec<f64>,
    calibrations: std::collections::BTreeMap<String, CalibrationCase>,
}

fn parity() -> Parity {
    serde_json::from_slice(&std::fs::read(Path::new(FIXTURE).join("parity.json")).unwrap()).unwrap()
}

fn as_inputs(row: &[Option<f64>]) -> Vec<f32> {
    row.iter()
        .map(|v| v.map_or(f32::NAN, |v| v as f32))
        .collect()
}

fn fixture() -> OnnxModel {
    OnnxModel::load(Path::new(FIXTURE), MANIFEST).unwrap()
}

#[test]
fn raw_scores_match_python_within_1e_6() {
    let (model, p) = (fixture(), parity());
    assert_eq!(p.inputs.len(), 40);
    assert!(
        p.inputs.iter().flatten().any(Option::is_none),
        "the fixture must cover missing values"
    );
    for (i, row) in p.inputs.iter().enumerate() {
        let raw = model.raw_score(&as_inputs(row)).unwrap();
        assert!(
            (raw - p.raw_onnxruntime[i]).abs() <= 1e-6,
            "row {i}: {raw} vs {}",
            p.raw_onnxruntime[i]
        );
        // LightGBM itself works in f64; the ONNX graph in f32.
        assert!(
            (raw - p.raw_lightgbm[i]).abs() <= 1e-5,
            "row {i} vs LightGBM"
        );
    }
}

#[test]
fn calibrated_probabilities_match_python_for_each_calibrator() {
    let p = parity();
    assert_eq!(p.calibrations.len(), 2);
    for (name, case) in &p.calibrations {
        for (raw, want) in p.raw_onnxruntime.iter().zip(&case.outputs) {
            let got = case.params.apply(*raw);
            assert!((got - want).abs() <= 1e-9, "{name}: {got} vs {want}");
        }
    }
}

#[test]
fn end_to_end_probability_matches_python_within_1e_6() {
    let (model, p) = (fixture(), parity());
    // model.json carries the Platt calibrator.
    for (row, want) in p.inputs.iter().zip(&p.calibrations["platt"].outputs) {
        let got = model.probability(&as_inputs(row)).unwrap();
        assert!((got - want).abs() <= 1e-6, "{got} vs {want}");
    }
}

#[test]
fn a_different_feature_manifest_hash_refuses_to_load() {
    let err = OnnxModel::load(Path::new(FIXTURE), "another-manifest")
        .err()
        .unwrap();
    assert!(matches!(err, ModelError::ManifestMismatch { .. }), "{err}");
}

#[test]
fn a_modified_onnx_file_refuses_to_load() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["model.json", "model.onnx"] {
        std::fs::copy(Path::new(FIXTURE).join(name), dir.path().join(name)).unwrap();
    }
    let mut blob = std::fs::read(dir.path().join("model.onnx")).unwrap();
    let last = blob.len() - 1;
    blob[last] ^= 1;
    std::fs::write(dir.path().join("model.onnx"), blob).unwrap();
    let err = OnnxModel::load(dir.path(), MANIFEST).err().unwrap();
    assert!(matches!(err, ModelError::OnnxHashMismatch), "{err}");
}

#[test]
fn a_wrong_number_of_inputs_is_an_error() {
    assert!(fixture().raw_score(&[0.0, 1.0]).is_err());
}

/// Latency of one prediction. Run in release:
/// `MODEL_DIR=<dir> MODEL_MANIFEST=<sha> cargo test --release -p model --test parity latency -- --ignored --nocapture`
/// (the fixture model when the variables are unset).
#[test]
#[ignore = "benchmark; run explicitly in release mode"]
fn latency_of_one_prediction() {
    let (dir, manifest) = match (std::env::var("MODEL_DIR"), std::env::var("MODEL_MANIFEST")) {
        (Ok(d), Ok(m)) => (PathBuf::from(d), m),
        _ => (PathBuf::from(FIXTURE), MANIFEST.to_owned()),
    };
    let model = OnnxModel::load(&dir, &manifest).unwrap();
    let n = model.card().features.len();
    let row: Vec<f32> = (0..n)
        .map(|i| if i % 3 == 0 { f32::NAN } else { i as f32 * 0.7 })
        .collect();
    for _ in 0..1_000 {
        model.probability(&row).unwrap();
    }
    let mut micros: Vec<f64> = (0..20_000)
        .map(|_| {
            let t = Instant::now();
            std::hint::black_box(model.probability(&row).unwrap());
            t.elapsed().as_secs_f64() * 1e6
        })
        .collect();
    micros.sort_by(f64::total_cmp);
    let at = |q: f64| micros[((micros.len() - 1) as f64 * q) as usize];
    println!(
        "latency over {} calls ({} features): p50 {:.1} us, p99 {:.1} us, max {:.1} us",
        micros.len(),
        n,
        at(0.5),
        at(0.99),
        micros[micros.len() - 1]
    );
    assert!(at(0.99) < 1_000.0, "p99 above the 1 ms target");
}
