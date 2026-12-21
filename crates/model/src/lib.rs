//! Runs the signal model trained in `research/`: ONNX inference, calibration, and the
//! `model_signal` entry gate. This crate depends on `bot-core` only, so the model sees
//! nothing but the `Context` it is handed.

mod laya;
mod onnx;
mod signal;

pub use laya::{
    LayaAdvice, LayaAdvisor, LayaBackend, LayaConfig, LayaVeto, LayaVetoOutcome, MISSING_TEXT,
    TEXT_CAP, format_feature, render_state, sanitize_text,
};
pub use onnx::{Calibration, ModelCard, ModelError, OnnxModel, Thresholds};
pub use signal::{Assessment, ModelSignal, NoOpinion, Scorer, SignalConfig};
