//! The operator's stop flag: a file, so it survives restarts and works from another
//! process. The paper loop reads it before every intent; only `stop` and `resume` write it.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::audit::MODE;

const FLAG: &str = "kill_switch.json";
const HISTORY: &str = "control.jsonl";

#[derive(Debug, Clone)]
pub struct KillSwitch {
    dir: PathBuf,
}

impl KillSwitch {
    /// `dir` holds the flag and the control history; nothing is created until `set`/`clear`.
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Fail-closed: a flag that cannot be inspected counts as set.
    pub fn is_set(&self) -> bool {
        match std::fs::metadata(self.dir.join(FLAG)) {
            Ok(_) => true,
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        }
    }

    /// Sets the flag and records it; `false` when it was already set.
    pub fn set(&self, at_ms: i64, reason: &str) -> std::io::Result<bool> {
        if self.is_set() {
            return Ok(false);
        }
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!("{FLAG}.tmp"));
        std::fs::write(
            &tmp,
            json!({"set_at_ms": at_ms, "reason": reason}).to_string(),
        )?;
        std::fs::rename(&tmp, self.dir.join(FLAG))?;
        self.record("set", at_ms, reason)?;
        Ok(true)
    }

    /// Clears the flag and records it; `false` when it was not set.
    pub fn clear(&self, at_ms: i64) -> std::io::Result<bool> {
        match std::fs::remove_file(self.dir.join(FLAG)) {
            Ok(()) => {
                self.record("cleared", at_ms, "resume")?;
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn record(&self, state: &str, at_ms: i64, reason: &str) -> std::io::Result<()> {
        let line = json!({"mode": MODE, "kind": "kill_switch", "state": state,
            "at_ms": at_ms, "reason": reason});
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join(HISTORY))?;
        writeln!(f, "{line}")
    }
}
