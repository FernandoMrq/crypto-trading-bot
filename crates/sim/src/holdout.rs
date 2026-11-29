//! The locked final evaluation period, and time parsing shared by the replay command.

use std::fmt;
use std::io::Write;
use std::path::Path;

use chrono::{DateTime, NaiveDate, SecondsFormat};
use serde::Deserialize;

/// Unix milliseconds from an integer, an RFC 3339 timestamp, or a `YYYY-MM-DD` date
/// (midnight UTC).
pub fn parse_time_ms(s: &str) -> Result<i64, String> {
    let s = s.trim();
    if let Ok(ms) = s.parse::<i64>() {
        return Ok(ms);
    }
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Ok(t.timestamp_millis());
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|t| t.and_utc().timestamp_millis())
        .ok_or_else(|| format!("not a time (milliseconds, RFC 3339 or YYYY-MM-DD): {s:?}"))
}

/// RFC 3339 in UTC with millisecond precision; the number itself if out of range.
pub fn format_time_ms(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms).map_or_else(
        || ms.to_string(),
        |t| t.to_rfc3339_opts(SecondsFormat::Millis, true),
    )
}

#[derive(Debug)]
pub enum HoldoutError {
    /// The range touches the locked period and `--unlock-holdout` was not given.
    Locked {
        range: String,
        holdout: String,
    },
    Config(String),
    Log(std::io::Error),
}

impl fmt::Display for HoldoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HoldoutError::Locked { range, holdout } => write!(
                f,
                "range {range} intersects the locked holdout period {holdout}; \
                 pass --unlock-holdout to replay it (the access is logged)"
            ),
            HoldoutError::Config(e) => write!(f, "holdout config: {e}"),
            HoldoutError::Log(e) => write!(f, "cannot write the holdout access log: {e}"),
        }
    }
}

impl std::error::Error for HoldoutError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HoldoutFile {
    from: String,
    to: String,
}

/// The final period, half-open: `from_ms` inclusive, `to_ms` exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Holdout {
    pub from_ms: i64,
    pub to_ms: i64,
}

impl Holdout {
    pub fn from_toml(text: &str) -> Result<Holdout, HoldoutError> {
        let f: HoldoutFile =
            toml::from_str(text).map_err(|e| HoldoutError::Config(e.to_string()))?;
        let parse = |s: &str| parse_time_ms(s).map_err(HoldoutError::Config);
        let h = Holdout {
            from_ms: parse(&f.from)?,
            to_ms: parse(&f.to)?,
        };
        if h.from_ms >= h.to_ms {
            return Err(HoldoutError::Config("from must be before to".into()));
        }
        Ok(h)
    }

    /// Whether `[from_ms, to_ms)` shares any instant with the period.
    pub fn intersects(&self, from_ms: i64, to_ms: i64) -> bool {
        from_ms < self.to_ms && to_ms > self.from_ms
    }

    /// Refuses a range that touches the period unless `unlock`; each unlock appends one
    /// line to `log` (time, range, configuration hashes) before the replay may start.
    pub fn guard(
        &self,
        range: (i64, i64),
        unlock: bool,
        now_ms: i64,
        log: &Path,
        config_hashes: &[(&str, &str)],
    ) -> Result<(), HoldoutError> {
        if !self.intersects(range.0, range.1) {
            return Ok(());
        }
        let (range_text, holdout_text) = (
            format!("{}..{}", format_time_ms(range.0), format_time_ms(range.1)),
            format!(
                "{}..{}",
                format_time_ms(self.from_ms),
                format_time_ms(self.to_ms)
            ),
        );
        if !unlock {
            return Err(HoldoutError::Locked {
                range: range_text,
                holdout: holdout_text,
            });
        }
        let hashes: String = config_hashes
            .iter()
            .map(|(name, hash)| format!(" {name}={hash}"))
            .collect();
        let line = format!(
            "{} unlock range={range_text} holdout={holdout_text}{hashes}\n",
            format_time_ms(now_ms)
        );
        std::fs::create_dir_all(log.parent().unwrap_or(Path::new(".")))
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(log)
            })
            .and_then(|mut f| f.write_all(line.as_bytes()).and_then(|()| f.sync_all()))
            .map_err(HoldoutError::Log)
    }
}
