//! Content-addressed raw segments: `raw/<source>/<kind>/<sha256>.bin`.

use std::collections::HashMap;
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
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

/// The manifest entries in file order, plus where each segment path first appears.
pub(crate) struct Manifest {
    entries: Vec<ManifestEntry>,
    /// Keyed by the hash of the path: millions of path strings would cost hundreds of MB.
    by_path: HashMap<u64, usize>,
}

fn path_hash(path: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish()
}

impl Manifest {
    pub(crate) fn new(entries: Vec<ManifestEntry>) -> Manifest {
        let mut by_path = HashMap::with_capacity(entries.len());
        for (i, e) in entries.iter().enumerate() {
            by_path.entry(path_hash(&e.path)).or_insert(i);
        }
        Manifest { entries, by_path }
    }

    fn push(&mut self, entry: ManifestEntry) {
        self.by_path
            .entry(path_hash(&entry.path))
            .or_insert(self.entries.len());
        self.entries.push(entry);
    }

    fn find(&self, path: &str) -> Option<&ManifestEntry> {
        let first = &self.entries[*self.by_path.get(&path_hash(path))?];
        if first.path == path {
            return Some(first);
        }
        // Two paths with one hash: next to impossible, but never answer with the wrong entry.
        self.entries.iter().find(|e| e.path == path)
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

        let mut manifest = lock(&self.manifest);
        if manifest.find(&path).is_some() {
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
        manifest.push(entry);
        Ok(id)
    }

    pub fn read_raw(&self, id: &SegmentId) -> Result<Vec<u8>> {
        let path = id.rel_path();
        let expected = lock(&self.manifest)
            .find(&path)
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

    /// The manifest entry of one segment.
    pub fn entry(&self, id: &SegmentId) -> Option<ManifestEntry> {
        lock(&self.manifest).find(&id.rel_path()).cloned()
    }

    /// Runs `f` over the entries in manifest order without copying them. `f` runs under the
    /// manifest lock, so it must not call the store.
    pub fn with_entries<T>(&self, f: impl FnOnce(&[ManifestEntry]) -> T) -> T {
        f(&lock(&self.manifest).entries)
    }

    /// Copies the whole manifest; on a live path use `entry` or `with_entries`.
    pub fn segments(&self) -> Vec<ManifestEntry> {
        self.with_entries(<[ManifestEntry]>::to_vec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hash_collision_never_returns_another_paths_entry() {
        let entry = |path: &str| ManifestEntry {
            source: "s".into(),
            kind: "k".into(),
            path: path.into(),
            sha256: String::new(),
            bytes: 0,
            cursor_from: Cursor::new(0, 0),
            cursor_to: Cursor::new(0, 0),
            retrieved_at_ms: 0,
            source_revision: None,
        };
        let mut manifest = Manifest::new(vec![entry("a"), entry("b")]);
        manifest.by_path.insert(path_hash("b"), 0);
        manifest.by_path.insert(path_hash("c"), 0);

        assert_eq!(manifest.find("b").map(|e| e.path.as_str()), Some("b"));
        assert_eq!(manifest.find("c"), None);
    }
}
