//! Operator alerts. A channel that needs a token (Telegram) would be one more `AlertSink`;
//! today the only sinks are a local file and stdout, so no secret is needed at all.
//! Whatever channel is used, text is redacted before it leaves and a failing sink never
//! reaches the caller.

use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::json;

const REDACTED: &str = "[redacted]";
const MAX_REMEMBERED_FAILURES: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertKind {
    CollectorStalled,
    DataGap,
    DailyLossLock,
    KillSwitch,
    DailySummary,
}

impl AlertKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AlertKind::CollectorStalled => "collector_stalled",
            AlertKind::DataGap => "data_gap",
            AlertKind::DailyLossLock => "daily_loss_lock",
            AlertKind::KillSwitch => "kill_switch",
            AlertKind::DailySummary => "daily_summary",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub at_ms: i64,
    pub kind: AlertKind,
    pub text: String,
}

pub trait AlertSink {
    fn send(&self, alert: &Alert) -> Result<(), String>;
}

pub struct FileSink(PathBuf);

impl FileSink {
    pub fn new(path: &Path) -> Self {
        Self(path.to_path_buf())
    }
}

impl AlertSink for FileSink {
    fn send(&self, alert: &Alert) -> Result<(), String> {
        let line = json!({"at_ms": alert.at_ms, "kind": alert.kind.as_str(), "text": alert.text});
        let open = || {
            if let Some(dir) = self.0.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.0)
        };
        let mut f = open().map_err(|e| format!("{}: {e}", self.0.display()))?;
        writeln!(f, "{line}").map_err(|e| format!("{}: {e}", self.0.display()))
    }
}

pub struct StdoutSink;

impl AlertSink for StdoutSink {
    fn send(&self, alert: &Alert) -> Result<(), String> {
        println!(
            "ALERT {} {}: {}",
            alert.at_ms,
            alert.kind.as_str(),
            alert.text
        );
        Ok(())
    }
}

/// Parsed from `config/alerts.toml`; it holds destinations and thresholds, never secrets.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlertsConfig {
    /// `file` or `stdout`.
    pub sink: String,
    /// For `file`: relative paths are resolved against the folder the caller names.
    pub path: String,
    /// No new row for this long raises `collector_stalled`.
    pub stall_after_secs: i64,
}

impl AlertsConfig {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let c: AlertsConfig = toml::from_str(text).map_err(|e| e.to_string())?;
        if c.stall_after_secs <= 0 {
            return Err("stall_after_secs must be positive".into());
        }
        if !matches!(c.sink.as_str(), "file" | "stdout") {
            return Err(format!("unknown sink {:?}; one of file, stdout", c.sink));
        }
        Ok(c)
    }

    pub fn sink(&self, base: &Path) -> Box<dyn AlertSink> {
        match self.sink.as_str() {
            "stdout" => Box::new(StdoutSink),
            _ => Box::new(FileSink::new(&base.join(&self.path))),
        }
    }
}

/// Sends alerts and absorbs every failure: trading logic and the kill switch never wait
/// on, or fail because of, an alert.
pub struct Alerter {
    sink: Box<dyn AlertSink>,
    secrets: Vec<String>,
    failures: RefCell<Vec<String>>,
}

impl Alerter {
    /// `secrets` are exact strings (a token read from its file) removed from everything sent.
    pub fn new(sink: Box<dyn AlertSink>, secrets: Vec<String>) -> Self {
        Self {
            sink,
            secrets,
            failures: RefCell::new(Vec::new()),
        }
    }

    pub fn send(&self, kind: AlertKind, at_ms: i64, text: &str) {
        let alert = Alert {
            at_ms,
            kind,
            text: redact(text, &self.secrets),
        };
        let sent =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.sink.send(&alert)));
        let err = match sent {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e,
            Err(_) => "alert sink panicked".to_owned(),
        };
        let err = redact(&err, &self.secrets);
        eprintln!("alert {} not delivered: {err}", kind.as_str());
        let mut failures = self.failures.borrow_mut();
        if failures.len() < MAX_REMEMBERED_FAILURES {
            failures.push(err);
        }
    }

    /// Redacted error text of alerts that were not delivered (the first few).
    pub fn failures(&self) -> Vec<String> {
        self.failures.borrow().clone()
    }
}

/// Removes every string in `secrets` and anything that looks like a secret: a 64-digit hex
/// value (a private key; a hash is lost with it), a Telegram bot token, or a long mixed
/// letter-and-digit run.
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut text = text.to_owned();
    for s in secrets.iter().filter(|s| !s.is_empty()) {
        text = text.replace(s.as_str(), REDACTED);
    }
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        out.push_str(if looks_secret(run) {
            REDACTED
        } else {
            run.as_str()
        });
        run.clear();
    };
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-') {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

fn looks_secret(run: &str) -> bool {
    let hex = run.strip_prefix("0x").unwrap_or(run);
    if hex.len() >= 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    if let Some((id, rest)) = run.split_once(':')
        && id.len() >= 6
        && id.chars().all(|c| c.is_ascii_digit())
        && rest.len() >= 30
    {
        return true;
    }
    // Addresses (0x, 40 hex) are public and stay readable.
    run.len() >= 40
        && !run.starts_with("0x")
        && run.chars().any(|c| c.is_ascii_digit())
        && run.chars().any(|c| c.is_ascii_alphabetic())
}
