//! Bounded Laya advisor: state text, cache, timeout and veto-only authority.
//!
//! Laya reads point-in-time token text and features. It is never allowed to approve a
//! trade, change a risk limit or block the numeric model when it fails or times out: a
//! failed call is [`LayaAdvice::NoOpinion`], and the veto wrapper only removes entries.
//! Answers are cached by checkpoint revision and state hash, so replays are deterministic.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use sha2::{Digest, Sha256};
use unicode_general_category::{GeneralCategory, get_general_category};

/// Maximum characters kept from untrusted token text, matching `research/laya_dataset.py`.
pub const TEXT_CAP: usize = 64;
pub const MISSING_TEXT: &str = "<missing>";

/// Checkpoint identity and time budget for one advisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayaConfig {
    /// Revision or content hash of the checkpoint; part of every cache key and identity.
    pub checkpoint_revision: String,
    /// A call that exceeds this budget returns [`LayaAdvice::NoOpinion`].
    pub timeout_ms: u64,
}

impl LayaConfig {
    fn validate(&self) -> Result<(), String> {
        if self.checkpoint_revision.trim().is_empty() {
            return Err("laya checkpoint_revision must not be empty".into());
        }
        if self.timeout_ms == 0 {
            return Err("laya timeout_ms must be positive".into());
        }
        Ok(())
    }
}

/// A model backend: returns P(win) for the fixed outcome question, or an error.
///
/// The advisor owns the timeout, validation, caching and fail-closed policy; a backend
/// only needs to score one state synchronously.
pub trait LayaBackend: Send + Sync {
    fn score(&self, state: &str, checkpoint_revision: &str) -> Result<f64, String>;

    /// Stable description of the backend and its settings, included in strategy identity.
    fn identity(&self) -> String {
        "custom".into()
    }
}

/// Fixed outcome question used by the training JSONL and the Rust advisor.
pub const QUESTION_ID: &str = "outcome";
pub const QUESTION_INSTRUCTIONS: &str =
    "What happened after buying this new BSC token at its decision point?";

pub fn outcome_question() -> serde_json::Value {
    serde_json::json!({
        "type": "choice",
        "instructions": QUESTION_INSTRUCTIONS,
        "criteria": {
            "win": "the standard buy and exits closed with positive net BNB",
            "loss": "the standard buy and exits closed with zero or negative net BNB",
            "unsellable": "the position could not be sold within the horizon",
        }
    })
}

/// Client for a local `laya-serve` process (`POST /v1/systemone`). No credentials are
/// accepted in the URL; the server is expected to run on localhost without auth.
pub struct LayaHttpBackend {
    endpoint: String,
    agent: ureq::Agent,
}

impl LayaHttpBackend {
    pub fn new(base_url: &str, timeout_ms: u64) -> Result<Self, String> {
        if timeout_ms == 0 {
            return Err("Laya timeout_ms must be positive".into());
        }
        let trimmed = base_url.trim().trim_end_matches('/');
        let Some(rest) = trimmed.strip_prefix("http://") else {
            return Err("Laya url must start with http://".into());
        };
        if rest.is_empty()
            || trimmed.contains('@')
            || trimmed.contains('?')
            || trimmed.contains('#')
            || trimmed.chars().any(char::is_whitespace)
        {
            return Err(
                "Laya url must be a plain http base URL without credentials, query or fragment"
                    .into(),
            );
        }
        let endpoint = if trimmed.ends_with("/v1/systemone") {
            trimmed.to_owned()
        } else {
            format!("{trimmed}/v1/systemone")
        };
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_millis(timeout_ms)))
            .build();
        Ok(Self {
            endpoint,
            agent: config.into(),
        })
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

impl LayaBackend for LayaHttpBackend {
    fn score(&self, state: &str, _checkpoint_revision: &str) -> Result<f64, String> {
        let body = serde_json::json!({
            "state": state,
            "questions": { QUESTION_ID: outcome_question() }
        });
        let mut response = self
            .agent
            .post(&self.endpoint)
            .send_json(&body)
            .map_err(|e| format!("Laya request failed: {e}"))?;
        if !response.status().is_success() {
            return Err(format!("Laya returned HTTP {}", response.status().as_u16()));
        }
        let value: serde_json::Value = response
            .body_mut()
            .read_json()
            .map_err(|e| format!("Laya response was not JSON: {e}"))?;
        value
            .pointer("/answers/outcome/probabilities/win")
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| "Laya response is missing answers.outcome.probabilities.win".into())
    }

    fn identity(&self) -> String {
        format!("http={}", self.endpoint)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum LayaAdvice {
    Scored { win_probability: f64, cached: bool },
    NoOpinion(String),
}

#[derive(Debug, Clone)]
enum Cached {
    Scored(f64),
    NoOpinion(String),
}

impl Cached {
    fn into_advice(self, cached: bool) -> LayaAdvice {
        match self {
            Cached::Scored(win_probability) => LayaAdvice::Scored {
                win_probability,
                cached,
            },
            Cached::NoOpinion(reason) => LayaAdvice::NoOpinion(reason),
        }
    }
}

pub struct LayaAdvisor {
    backend: Arc<dyn LayaBackend>,
    config: LayaConfig,
    cache: Mutex<HashMap<String, Cached>>,
}

impl LayaAdvisor {
    pub fn new(backend: Arc<dyn LayaBackend>, config: LayaConfig) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            backend,
            config,
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub fn config(&self) -> &LayaConfig {
        &self.config
    }

    pub fn revision(&self) -> &str {
        &self.config.checkpoint_revision
    }

    /// Stable advisor identity, including checkpoint revision, timeout and backend.
    pub fn identity(&self) -> String {
        format!(
            "{} timeout_ms={} backend={}",
            self.config.checkpoint_revision,
            self.config.timeout_ms,
            self.backend.identity()
        )
    }

    /// Scores `state` through the backend at most once per checkpoint revision and state.
    /// Timeouts, errors and probabilities outside [0, 1] become `NoOpinion`.
    pub fn assess(&self, state: &str) -> LayaAdvice {
        let key = cache_key(&self.config.checkpoint_revision, state);
        if let Some(cached) = self.cached(&key) {
            return cached.into_advice(true);
        }
        let advice = self.call_backend(state);
        let entry = match &advice {
            LayaAdvice::Scored {
                win_probability, ..
            } => Cached::Scored(*win_probability),
            LayaAdvice::NoOpinion(reason) => Cached::NoOpinion(reason.clone()),
        };
        self.store(key, entry);
        advice
    }

    fn cached(&self, key: &str) -> Option<Cached> {
        match self.cache.lock() {
            Ok(cache) => cache.get(key).cloned(),
            Err(poisoned) => poisoned.into_inner().get(key).cloned(),
        }
    }

    fn store(&self, key: String, entry: Cached) {
        match self.cache.lock() {
            Ok(mut cache) => {
                cache.insert(key, entry);
            }
            Err(poisoned) => {
                poisoned.into_inner().insert(key, entry);
            }
        }
    }

    fn call_backend(&self, state: &str) -> LayaAdvice {
        let backend = Arc::clone(&self.backend);
        let state = state.to_owned();
        let revision = self.config.checkpoint_revision.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let spawned = thread::Builder::new()
            .name("laya-advisor".into())
            .spawn(move || {
                let result = backend.score(&state, &revision);
                let _ = tx.send(result);
            });
        if let Err(e) = spawned {
            return LayaAdvice::NoOpinion(format!("cannot start Laya worker: {e}"));
        }
        match rx.recv_timeout(Duration::from_millis(self.config.timeout_ms)) {
            Ok(Ok(p)) if p.is_finite() && (0.0..=1.0).contains(&p) => LayaAdvice::Scored {
                win_probability: p,
                cached: false,
            },
            Ok(Ok(_)) => LayaAdvice::NoOpinion("Laya returned a probability outside [0, 1]".into()),
            Ok(Err(e)) => LayaAdvice::NoOpinion(e),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                LayaAdvice::NoOpinion("Laya call timed out".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                LayaAdvice::NoOpinion("Laya worker stopped without an answer".into())
            }
        }
    }
}

fn cache_key(checkpoint_revision: &str, state: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(checkpoint_revision.as_bytes());
    hasher.update([0]);
    hasher.update(state.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What the veto wrapper decided about a numeric gate's signal.
#[derive(Debug, Clone, PartialEq)]
pub enum LayaVetoOutcome {
    Allow {
        win_probability: f64,
        cached: bool,
    },
    Veto {
        win_probability: f64,
        cached: bool,
    },
    /// The advisor failed, timed out or abstained; the numeric model continues alone.
    NoOpinion {
        reason: String,
    },
}

impl LayaVetoOutcome {
    pub fn is_veto(&self) -> bool {
        matches!(self, LayaVetoOutcome::Veto { .. })
    }

    /// Short, log-safe description for an intent reason.
    pub fn describe(&self) -> String {
        match self {
            LayaVetoOutcome::Allow {
                win_probability,
                cached,
            } => format!("laya=allow win_probability={win_probability:.6} cached={cached}"),
            LayaVetoOutcome::Veto {
                win_probability,
                cached,
            } => format!("laya=veto win_probability={win_probability:.6} cached={cached}"),
            LayaVetoOutcome::NoOpinion { .. } => "laya=no_opinion".into(),
        }
    }
}

/// Veto-only authority: a Laya score below the threshold removes a numeric buy; a high
/// score or a failure never adds a buy and never changes a risk limit.
pub struct LayaVeto {
    advisor: Arc<LayaAdvisor>,
    min_win_probability: f64,
}

impl LayaVeto {
    pub fn new(advisor: Arc<LayaAdvisor>, min_win_probability: f64) -> Result<Self, String> {
        if !min_win_probability.is_finite() || !(0.0..=1.0).contains(&min_win_probability) {
            return Err("laya min_win_probability must be within 0 and 1".into());
        }
        Ok(Self {
            advisor,
            min_win_probability,
        })
    }

    pub fn advisor(&self) -> &LayaAdvisor {
        &self.advisor
    }

    pub fn min_win_probability(&self) -> f64 {
        self.min_win_probability
    }

    pub fn check(&self, state: &str) -> LayaVetoOutcome {
        match self.advisor.assess(state) {
            LayaAdvice::Scored {
                win_probability,
                cached,
            } if win_probability < self.min_win_probability => LayaVetoOutcome::Veto {
                win_probability,
                cached,
            },
            LayaAdvice::Scored {
                win_probability,
                cached,
            } => LayaVetoOutcome::Allow {
                win_probability,
                cached,
            },
            LayaAdvice::NoOpinion(reason) => LayaVetoOutcome::NoOpinion { reason },
        }
    }
}

fn is_control_category(ch: char) -> bool {
    matches!(
        get_general_category(ch),
        GeneralCategory::Control
            | GeneralCategory::Format
            | GeneralCategory::Surrogate
            | GeneralCategory::PrivateUse
            | GeneralCategory::Unassigned
    )
}

/// Untrusted token text with control/format/private characters replaced by spaces,
/// whitespace collapsed, empty treated as missing and length capped. Mirrors
/// `research/laya_dataset.py::sanitize_text`.
pub fn sanitize_text(value: Option<&str>, cap: usize) -> String {
    let Some(value) = value else {
        return MISSING_TEXT.into();
    };
    let mut cleaned = String::with_capacity(value.len());
    for ch in value.chars() {
        cleaned.push(if is_control_category(ch) { ' ' } else { ch });
    }
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.is_empty() {
        return MISSING_TEXT.into();
    }
    joined.chars().take(cap).collect()
}

fn trim_decimal(text: &str) -> String {
    let mut out = text.to_owned();
    if out.contains('.') {
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    out
}

/// Python `f"{value:.6g}"` for the finite values the state renderer uses. Missing and
/// non-finite numbers are "missing".
pub fn format_feature(value: Option<f64>) -> String {
    let Some(v) = value else {
        return "missing".into();
    };
    if !v.is_finite() {
        return "missing".into();
    }
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    let abs = v.abs();
    let scientific = format!("{abs:.5e}");
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return scientific;
    };
    let Ok(exp) = exponent.parse::<i32>() else {
        return scientific;
    };
    let sign = if v.is_sign_negative() { "-" } else { "" };
    if (-4..6).contains(&exp) {
        let decimals = (5 - exp).max(0) as usize;
        let fixed = format!("{abs:.decimals$}");
        return format!("{sign}{}", trim_decimal(&fixed));
    }
    let mantissa = trim_decimal(mantissa);
    let exp_sign = if exp < 0 { '-' } else { '+' };
    format!("{sign}{mantissa}e{exp_sign}{:02}", exp.abs())
}

/// Compact point-in-time state text, matching `research/laya_dataset.py::render_state`.
pub fn render_state(
    token_name: Option<&str>,
    token_symbol: Option<&str>,
    pair: &str,
    age_index: usize,
    features: &[(&str, Option<f64>)],
) -> String {
    let name = sanitize_text(token_name, TEXT_CAP);
    let symbol = sanitize_text(token_symbol, TEXT_CAP);
    let features = features
        .iter()
        .map(|(key, value)| format!("{key}={}", format_feature(*value)))
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "token_name={name}; token_symbol={symbol}; pair={pair}; age_index={age_index}; features: {features}"
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn cache_keys_include_the_checkpoint_revision_and_state() {
        let a = cache_key("rev-a", "same state");
        assert_eq!(a, cache_key("rev-a", "same state"));
        assert_ne!(a, cache_key("rev-b", "same state"));
        assert_ne!(a, cache_key("rev-a", "other state"));
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn config_rejects_empty_revision_and_zero_timeout() {
        let backend = Arc::new(StaticBackend { p: 0.5 });
        let empty = LayaConfig {
            checkpoint_revision: " ".into(),
            timeout_ms: 10,
        };
        assert!(LayaAdvisor::new(backend.clone(), empty).is_err());
        let zero = LayaConfig {
            checkpoint_revision: "rev".into(),
            timeout_ms: 0,
        };
        assert!(LayaAdvisor::new(backend, zero).is_err());
    }

    #[test]
    fn veto_thresholds_must_be_probabilities() {
        let advisor = Arc::new(
            LayaAdvisor::new(
                Arc::new(StaticBackend { p: 0.5 }),
                LayaConfig {
                    checkpoint_revision: "rev".into(),
                    timeout_ms: 50,
                },
            )
            .unwrap(),
        );
        assert!(LayaVeto::new(advisor.clone(), -0.1).is_err());
        assert!(LayaVeto::new(advisor.clone(), 1.1).is_err());
        assert!(LayaVeto::new(advisor.clone(), f64::NAN).is_err());
        assert!(LayaVeto::new(advisor, 0.5).is_ok());
    }

    struct StaticBackend {
        p: f64,
    }

    impl LayaBackend for StaticBackend {
        fn score(&self, _: &str, _: &str) -> Result<f64, String> {
            Ok(self.p)
        }
    }
}
