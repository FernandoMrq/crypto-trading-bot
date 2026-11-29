//! Content-addressed raw segments: `raw/<source>/<kind>/<sha256>.bin`.

use std::fs::File;
use std::io::Write;

use bot_core::Cursor;
use sha2::{Digest, Sha256};

use crate::manifest::{self, ManifestEntry};
use crate::{Result, Store, StoreError, lock};

#[derive(Debug, Clone)]
pub struct SegmentMeta {
    pub source: String,
    pub kind: String,
    pub cursor_from: Cursor,
    pub cursor_to: Cursor,
    pub retrieved_at_ms: i64,
    pub source_revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentId {
    pub source: String,
    pub kind: String,
    pub sha256: String,
}

impl SegmentId {
    fn rel_path(&self) -> String {
        format!("raw/{}/{}/{}.bin", self.source, self.kind, self.sha256)
    }
}

/// Names become path components, so reject anything that could leave the directory.
fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if ok {
        Ok(())
    } else {
        Err(StoreError::InvalidName(name.to_owned()))
    }
}

impl Store {
    /// Writes `bytes` once. The manifest decides whether a segment exists, so a file
    /// left by a crash before its manifest line is simply registered by the retry.
    pub fn write_raw(&self, meta: SegmentMeta, bytes: &[u8]) -> Result<SegmentId> {
        check_name(&meta.source)?;
        check_name(&meta.kind)?;
        let id = SegmentId {
            source: meta.source.clone(),
            kind: meta.kind.clone(),
            sha256: hex::encode(Sha256::digest(bytes)),
        };
        let path = id.rel_path();

        let mut entries = lock(&self.manifest);
        if entries.iter().any(|e| e.path == path) {
            return Ok(id);
        }
        let dir = self.root.join("raw").join(&meta.source).join(&meta.kind);
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!("{}.bin.tmp", id.sha256));
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, self.root.join(&path))?;
        for d in dir.ancestors().take_while(|d| d.starts_with(&self.root)) {
            manifest::sync_dir(d)?;
        }

        let entry = ManifestEntry {
            source: meta.source,
            kind: meta.kind,
            path,
            sha256: id.sha256.clone(),
            bytes: bytes.len() as u64,
            cursor_from: meta.cursor_from,
            cursor_to: meta.cursor_to,
            retrieved_at_ms: meta.retrieved_at_ms,
            source_revision: meta.source_revision,
        };
        manifest::append(&self.root, &entry)?;
        entries.push(entry);
        Ok(id)
    }

    pub fn read_raw(&self, id: &SegmentId) -> Result<Vec<u8>> {
        let path = id.rel_path();
        let expected = lock(&self.manifest)
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.sha256.clone())
            .ok_or_else(|| StoreError::UnknownSegment(path.clone()))?;
        let bytes = std::fs::read(self.root.join(&path))?;
        let actual = hex::encode(Sha256::digest(&bytes));
        if actual != expected {
            return Err(StoreError::ChecksumMismatch {
                path,
                expected,
                actual,
            });
        }
        Ok(bytes)
    }

    pub fn segments(&self) -> Vec<ManifestEntry> {
        lock(&self.manifest).clone()
    }
}
