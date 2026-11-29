//! The crash-safe transaction journal and the nonce rule built on it.
//!
//! One append-only JSON-lines file, `fsync`ed after every record, holds the whole lifecycle of every
//! transaction the bot signs: `prepared` (checks passed, nothing signed), `signed` (nonce and exact
//! raw bytes persisted before anything leaves the process), `submitted`, `confirmed`, `failed`,
//! `unknown` (a broadcast whose outcome is not known). An exclusive lock on `journal.lock` makes the
//! process the only nonce writer. A record's key is the idempotency key of one step of one intent;
//! a key already in the journal is never executed again.
//!
//! Nonce rule: at most one transaction is unresolved at a time, and its nonce is the chain's own
//! transaction count. Nothing here ever reuses a nonce for a different intent unless an explicit
//! cancel replaces the stuck transaction.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use bot_core::{OrderIntent, Side};

use crate::tx::keccak;

const JOURNAL: &str = "journal.jsonl";
const LOCK: &str = "journal.lock";

#[derive(Debug)]
pub enum JournalError {
    Io(io::Error),
    /// A record before the last one cannot be read: the file was edited or damaged.
    Corrupt(usize),
    /// Another process owns the journal.
    Locked(PathBuf),
    /// Test-only: the process "died" at this step.
    Crashed,
    /// An earlier append failed, so the file may hold a record memory does not: only a restart
    /// (which replays the file) may write again. Also returned by a read-only journal.
    Poisoned,
}

impl fmt::Display for JournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "journal io error: {e}"),
            Self::Corrupt(line) => {
                write!(f, "journal line {line} is corrupt; refusing to continue")
            }
            Self::Locked(p) => write!(f, "{} is held by another process", p.display()),
            Self::Crashed => write!(f, "simulated crash"),
            Self::Poisoned => write!(
                f,
                "the journal refuses writes (an append failed, or it is open read-only); restart"
            ),
        }
    }
}

impl std::error::Error for JournalError {}

impl From<io::Error> for JournalError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    #[default]
    Prepared,
    Signed,
    Submitted,
    Confirmed,
    Failed,
    Unknown,
}

impl State {
    /// Still waiting on the chain (or on a restart's reconciliation): blocks new transactions.
    pub fn is_open(self) -> bool {
        !matches!(self, Self::Confirmed | Self::Failed)
    }
}

/// One journal line; entries are these merged in order, later `Some` fields winning.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Record {
    pub at_ms: i64,
    pub key: String,
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_hash: Option<String>,
    /// Signed transaction bytes, hex. Holds no key material.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gas_price: Option<String>,
    /// Intent expiry: a transaction that is still absent after this (plus a grace) can never land.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until_ms: Option<i64>,
    /// `public` or `private`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<Value>,
    /// What the bot expected when it built the transaction (the "simulated" side).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<Value>,
    /// What the receipt says happened (the "actual" side).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<String>,
}

impl Record {
    pub(crate) fn new(key: &str, state: State, at_ms: i64) -> Self {
        Self {
            at_ms,
            key: key.to_owned(),
            state,
            ..Self::default()
        }
    }

    fn merge(&mut self, r: &Record) {
        macro_rules! take {
            ($($f:ident),*) => {$(if r.$f.is_some() { self.$f = r.$f.clone(); })*};
        }
        self.key.clone_from(&r.key);
        self.at_ms = r.at_ms;
        self.state = r.state;
        take!(
            step,
            nonce,
            tx_hash,
            raw,
            gas_price,
            valid_until_ms,
            mode,
            reason,
            intent,
            plan,
            fill,
            replaced_by
        );
    }
}

pub struct Journal {
    path: PathBuf,
    /// `None` for a read-only view.
    file: Option<File>,
    _lock: Option<File>,
    entries: BTreeMap<String, Record>,
    budget: Option<usize>,
    poisoned: bool,
}

/// Replays journal text: the merged entries and the byte length of the durable prefix. Only an
/// unterminated last line is a torn write; a complete line that does not parse is damage.
fn replay(text: &str) -> Result<(BTreeMap<String, Record>, usize), JournalError> {
    let mut entries: BTreeMap<String, Record> = BTreeMap::new();
    let mut good = 0usize;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let Some(complete) = line.strip_suffix('\n') else {
            break; // torn tail: only the last piece can lack its newline
        };
        let rec =
            serde_json::from_str::<Record>(complete).map_err(|_| JournalError::Corrupt(i + 1))?;
        entries.entry(rec.key.clone()).or_default().merge(&rec);
        good += line.len();
    }
    Ok((entries, good))
}

impl Journal {
    /// The journal as it is on disk, for display: no lock, no directory or file creation, no
    /// truncation of a torn tail, and every write refused.
    pub fn open_read_only(dir: &Path) -> Result<Self, JournalError> {
        let path = dir.join(JOURNAL);
        let text = match fs::read(&path) {
            Ok(b) => String::from_utf8(b).map_err(|_| JournalError::Corrupt(0))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        let (entries, _) = replay(&text)?;
        Ok(Self {
            path,
            file: None,
            _lock: None,
            entries,
            budget: None,
            poisoned: true,
        })
    }

    /// Creates `dir` (0700) if needed, takes the single-writer lock and replays the journal. A torn
    /// last line (a crash mid-write) was never durable and is cut off; damage anywhere else refuses.
    pub fn open(dir: &Path) -> Result<Self, JournalError> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join(LOCK))?;
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)
            .map_err(|_| JournalError::Locked(dir.join(LOCK)))?;
        let path = dir.join(JOURNAL);
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        let mut text = String::new();
        file.read_to_string(&mut text)
            .map_err(|_| JournalError::Corrupt(0))?;
        let (entries, good) = replay(&text)?;
        if good < text.len() {
            OpenOptions::new()
                .write(true)
                .open(&path)?
                .set_len(good as u64)?;
        }
        File::open(dir)?.sync_all()?;
        Ok(Self {
            path,
            file: Some(file),
            _lock: Some(lock),
            entries,
            budget: None,
            poisoned: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Test hook: after `steps` more appends and pre-send checkpoints, every further one fails as
    /// if the process had died there. The journal on disk is whatever was written before.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn crash_after(&mut self, steps: usize) {
        self.budget = Some(steps);
    }

    fn spend_budget(&mut self) -> Result<(), JournalError> {
        if self.poisoned {
            return Err(JournalError::Poisoned);
        }
        match self.budget {
            Some(0) => Err(JournalError::Crashed),
            Some(n) => {
                self.budget = Some(n - 1);
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Marks the moment between "signed" and "sent" so a crash can be placed exactly there.
    pub(crate) fn checkpoint(&mut self) -> Result<(), JournalError> {
        self.spend_budget()
    }

    /// Durable on return: written in one `write` and `fsync`ed before the in-memory state changes.
    /// A failed write or sync poisons the journal: the line may be on disk while memory does not
    /// have it, so nothing more is written until a restart replays the file.
    pub(crate) fn append(&mut self, rec: Record) -> Result<(), JournalError> {
        self.spend_budget()?;
        let mut line = serde_json::to_string(&rec).map_err(|e| JournalError::Io(e.into()))?;
        line.push('\n');
        let Some(file) = self.file.as_mut() else {
            return Err(JournalError::Poisoned);
        };
        if let Err(e) = file
            .write_all(line.as_bytes())
            .and_then(|()| file.sync_data())
        {
            self.poisoned = true;
            return Err(e.into());
        }
        self.entries.entry(rec.key.clone()).or_default().merge(&rec);
        Ok(())
    }

    pub fn get(&self, key: &str) -> Option<&Record> {
        self.entries.get(key)
    }

    pub fn entries(&self) -> impl Iterator<Item = &Record> {
        self.entries.values()
    }

    /// Entries still waiting on the chain, oldest nonce first (unsigned ones first).
    pub fn open_entries(&self) -> Vec<&Record> {
        let mut v: Vec<_> = self
            .entries
            .values()
            .filter(|e| e.state.is_open())
            .collect();
        v.sort_by_key(|e| (e.nonce, e.at_ms));
        v
    }

    /// Highest nonce known to be consumed on chain (confirmed, or reverted after being mined).
    pub fn highest_mined_nonce(&self) -> Option<u64> {
        self.entries
            .values()
            .filter(|e| {
                e.state == State::Confirmed
                    || (e.state == State::Failed
                        && e.reason
                            .as_deref()
                            .is_some_and(|r| r.starts_with("reverted")))
            })
            .filter_map(|e| e.nonce)
            .max()
    }
}

/// Idempotency key of one step of one intent: the same decision delivered twice has the same key.
pub fn intent_key(i: &OrderIntent, step: &str) -> String {
    let side = match i.side {
        Side::Buy => "buy",
        Side::Sell => "sell",
    };
    let text = format!(
        "{side}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{step}",
        i.pair,
        i.token,
        i.strategy,
        i.strategy_version,
        i.config_hash,
        i.input_cursor.available_at_ms,
        i.input_cursor.seq,
        i.expiry_ms,
        i.max_spend,
    );
    hex::encode(&keccak(text.as_bytes())[..16])
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn rec(key: &str, state: State) -> Record {
        Record::new(key, state, 1)
    }

    #[test]
    fn replay_merges_records_and_survives_a_torn_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("j");
        {
            let mut j = Journal::open(&dir).unwrap();
            j.append(rec("a", State::Prepared)).unwrap();
            let mut s = rec("a", State::Signed);
            s.nonce = Some(7);
            j.append(s).unwrap();
        }
        // a crash mid-write leaves half a line with no newline
        let mut f = OpenOptions::new()
            .append(true)
            .open(dir.join(JOURNAL))
            .unwrap();
        f.write_all(b"{\"at_ms\":2,\"key\":\"a\",\"sta").unwrap();
        drop(f);
        let j = Journal::open(&dir).unwrap();
        let e = j.get("a").unwrap();
        assert_eq!((e.state, e.nonce), (State::Signed, Some(7)));
        assert!(
            !fs::read_to_string(dir.join(JOURNAL))
                .unwrap()
                .contains("\"sta\n")
        );
        assert_eq!(
            fs::read_to_string(dir.join(JOURNAL))
                .unwrap()
                .lines()
                .count(),
            2
        );
    }

    #[test]
    fn damage_before_the_last_line_refuses() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("j");
        {
            let mut j = Journal::open(&dir).unwrap();
            j.append(rec("a", State::Prepared)).unwrap();
            j.append(rec("b", State::Prepared)).unwrap();
        }
        let text = fs::read_to_string(dir.join(JOURNAL)).unwrap();
        fs::write(dir.join(JOURNAL), format!("garbage\n{text}")).unwrap();
        assert!(matches!(Journal::open(&dir), Err(JournalError::Corrupt(1))));
    }

    #[test]
    fn a_complete_last_line_that_does_not_parse_is_corrupt_not_torn() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("j");
        {
            let mut j = Journal::open(&dir).unwrap();
            j.append(rec("a", State::Signed)).unwrap();
        }
        let mut f = OpenOptions::new()
            .append(true)
            .open(dir.join(JOURNAL))
            .unwrap();
        f.write_all(b"{\"at_ms\":2,\"key\":\"a\",\"state\":\"confirm\"}\n")
            .unwrap();
        drop(f);
        let before = fs::read(dir.join(JOURNAL)).unwrap();

        assert!(matches!(Journal::open(&dir), Err(JournalError::Corrupt(2))));

        assert_eq!(
            fs::read(dir.join(JOURNAL)).unwrap(),
            before,
            "damage is never cut off"
        );
    }

    #[test]
    fn a_failed_append_poisons_the_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let mut j = Journal::open(&tmp.path().join("j")).unwrap();
        let real = j.file.take();
        j.file = Some(OpenOptions::new().append(true).open("/dev/full").unwrap());

        assert!(matches!(
            j.append(rec("a", State::Prepared)),
            Err(JournalError::Io(_))
        ));
        j.file = real;

        assert!(matches!(
            j.append(rec("b", State::Prepared)),
            Err(JournalError::Poisoned)
        ));
        assert!(matches!(j.checkpoint(), Err(JournalError::Poisoned)));
        assert!(j.get("a").is_none() && j.get("b").is_none());
    }

    #[test]
    fn a_read_only_view_takes_no_lock_and_cuts_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("j");
        let mut writer = Journal::open(&dir).unwrap();
        writer.append(rec("a", State::Signed)).unwrap();
        let mut f = OpenOptions::new()
            .append(true)
            .open(dir.join(JOURNAL))
            .unwrap();
        f.write_all(b"{\"at_ms\":2,\"ke").unwrap();
        drop(f);
        let before = fs::read(dir.join(JOURNAL)).unwrap();

        let mut view = Journal::open_read_only(&dir).unwrap();

        assert_eq!(view.get("a").unwrap().state, State::Signed);
        assert_eq!(fs::read(dir.join(JOURNAL)).unwrap(), before);
        assert!(matches!(
            view.append(rec("b", State::Prepared)),
            Err(JournalError::Poisoned)
        ));
        let missing = tmp.path().join("none");
        assert!(Journal::open_read_only(&missing).unwrap().entries().count() == 0);
        assert!(!missing.exists());
    }

    #[test]
    fn a_second_writer_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("j");
        let _first = Journal::open(&dir).unwrap();
        assert!(matches!(Journal::open(&dir), Err(JournalError::Locked(_))));
    }

    #[test]
    fn crash_budget_stops_appends_without_writing_them() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("j");
        let mut j = Journal::open(&dir).unwrap();
        j.crash_after(1);
        j.append(rec("a", State::Prepared)).unwrap();
        assert!(matches!(
            j.append(rec("a", State::Signed)),
            Err(JournalError::Crashed)
        ));
        drop(j);
        assert_eq!(
            Journal::open(&dir).unwrap().get("a").unwrap().state,
            State::Prepared
        );
    }
}
