//! The operator's stop flag: a file, so it survives restarts and works from another
//! process. The paper loop reads it before every intent; only `stop` and `resume` write it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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

    /// Fail-closed: a flag that cannot be inspected counts as set. A link counts as the flag
    /// whatever it points at.
    pub fn is_set(&self) -> bool {
        match std::fs::symlink_metadata(self.dir.join(FLAG)) {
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
        // A name of this call's own: `cryptobot stop` and the window may write at once.
        static CALLS: AtomicU64 = AtomicU64::new(0);
        let call = CALLS.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .dir
            .join(format!("{FLAG}.{}.{call}.tmp", std::process::id()));
        // Left by a crash of a process with the same id; removing a link keeps its target.
        let _ = std::fs::remove_file(&tmp);
        // `create_new` never opens through a link.
        let mut file = std::fs::File::create_new(&tmp)?;
        let flag = json!({"set_at_ms": at_ms, "reason": reason});
        write!(file, "{flag}")?;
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
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Not through a link, and a pipe with nobody reading fails instead of waiting.
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let mut f = options.open(self.dir.join(HISTORY))?;
        writeln!(f, "{line}")
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn no_symlink_is_followed_for_the_flag_or_the_history() {
        let dir = tempfile::TempDir::new().unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "keep me").unwrap();
        let paper = dir.path().join("paper");
        std::fs::create_dir(&paper).unwrap();
        for name in ["kill_switch.json.tmp", HISTORY] {
            symlink(&victim, paper.join(name)).unwrap();
        }
        let switch = KillSwitch::new(&paper);

        // The history cannot be written, and the caller is told; the flag is set all the same.
        assert!(switch.set(1, "test").is_err());
        assert!(switch.is_set());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
        assert!(!paper.join(FLAG).is_symlink());

        // A flag that is a link to nothing still counts.
        std::fs::remove_file(paper.join(FLAG)).unwrap();
        symlink(dir.path().join("gone"), paper.join(FLAG)).unwrap();
        assert!(switch.is_set());
    }

    #[test]
    fn two_callers_at_the_same_instant_both_succeed() {
        let dir = tempfile::TempDir::new().unwrap();
        for round in 0..200 {
            let switch = KillSwitch::new(&dir.path().join(round.to_string()));
            let start = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                let callers = [0, 1].map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        switch.set(1, "test")
                    })
                });
                for caller in callers {
                    assert!(caller.join().unwrap().is_ok(), "round {round}");
                }
            });
            assert!(switch.is_set());
        }
    }
}
