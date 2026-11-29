//! Append-only JSON Lines manifest of raw segments.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

use bot_core::Cursor;
use serde::{Deserialize, Serialize};

use crate::{Result, SegmentId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub source: String,
    pub kind: String,
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    #[serde(with = "cursor_pair")]
    pub cursor_from: Cursor,
    #[serde(with = "cursor_pair")]
    pub cursor_to: Cursor,
    pub retrieved_at_ms: i64,
    pub source_revision: Option<String>,
}

impl ManifestEntry {
    pub fn id(&self) -> SegmentId {
        SegmentId {
            source: self.source.clone(),
            kind: self.kind.clone(),
            sha256: self.sha256.clone(),
        }
    }
}

mod cursor_pair {
    use bot_core::Cursor;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(c: &Cursor, s: S) -> Result<S::Ok, S::Error> {
        (c.available_at_ms, c.seq).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Cursor, D::Error> {
        <(i64, u64)>::deserialize(d).map(|(a, s)| Cursor::new(a, s))
    }
}

const FILE: &str = "manifest.jsonl";

/// `repair` drops a torn last line from disk; read-only openers must not write.
pub(crate) fn load(root: &Path, repair: bool) -> Result<Vec<ManifestEntry>> {
    let path = root.join(FILE);
    let mut text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    // An append that crashed mid-line leaves an unterminated tail; drop it so the
    // next append starts on a fresh line.
    if !text.is_empty() && !text.ends_with('\n') {
        let keep = text.rfind('\n').map_or(0, |i| i + 1);
        text.truncate(keep);
        if !repair {
            return text
                .lines()
                .map(|l| serde_json::from_str(l).map_err(Into::into))
                .collect();
        }
        let file = OpenOptions::new().write(true).open(&path)?;
        file.set_len(keep as u64)?;
        file.sync_all()?;
    }
    text.lines()
        .map(|l| serde_json::from_str(l).map_err(Into::into))
        .collect()
}

pub(crate) fn append(root: &Path, entry: &ManifestEntry) -> Result<()> {
    let mut line = serde_json::to_string(entry)?;
    line.push('\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join(FILE))?;
    file.write_all(line.as_bytes())?;
    file.sync_all()?;
    sync_dir(root)
}

pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)?.sync_all()?;
    Ok(())
}
