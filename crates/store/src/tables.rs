//! Parquet tables: `tables/<table>/<yyyy-mm-dd of available_at>/part-<n>.parquet`.
//!
//! Each append writes new part files and never rewrites old ones. The key index is
//! loaded lazily per table by reading the table once, then kept in memory.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::path::PathBuf;

use arrow::record_batch::RecordBatch;
use bot_core::{Cursor, Table};
use parquet::arrow::ArrowWriter;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

use crate::manifest::sync_dir;
use crate::{Result, Store, lock};

/// A core row that the store can keep in a Parquet table.
pub trait StoreRow: Sized + Clone + std::fmt::Debug {
    const TABLE: Table;
    fn to_batch(rows: &[Self]) -> Result<RecordBatch>;
    fn from_batch(batch: &RecordBatch) -> Result<Vec<Self>>;
    /// Dedupe key: two rows with the same key are the same fact.
    fn key(&self) -> String;
    fn cursor(&self) -> Cursor;
}

impl Store {
    /// Writes the rows whose key is not stored yet and returns how many that was.
    pub fn append<R: StoreRow>(&self, rows: &[R]) -> Result<usize> {
        let mut index = lock(&self.keys);
        let known = match index.entry(R::TABLE) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(self.read_table::<R>()?.iter().map(R::key).collect()),
        };

        let mut seen = HashSet::new();
        let mut by_day: BTreeMap<String, Vec<R>> = BTreeMap::new();
        for row in rows {
            let key = row.key();
            if !known.contains(&key) && seen.insert(key) {
                by_day
                    .entry(date_dir(row.cursor().available_at_ms))
                    .or_default()
                    .push(row.clone());
            }
        }
        for (day, part_rows) in &by_day {
            self.write_part(R::TABLE, day, &R::to_batch(part_rows)?)?;
        }
        let written = seen.len();
        known.extend(seen);
        Ok(written)
    }

    fn write_part(&self, table: Table, day: &str, batch: &RecordBatch) -> Result<()> {
        let dir = self.root.join("tables").join(table.as_str()).join(day);
        std::fs::create_dir_all(&dir)?;
        let next = parts(&dir)?
            .iter()
            .filter_map(|p| part_number(p))
            .max()
            .map_or(0, |n| n + 1);
        let tmp = dir.join(format!("part-{next}.parquet.tmp"));
        let file = File::create(&tmp)?;
        let mut writer = ArrowWriter::try_new(&file, batch.schema(), None)?;
        writer.write(batch)?;
        writer.close()?;
        file.sync_all()?;
        std::fs::rename(&tmp, dir.join(format!("part-{next}.parquet")))?;
        for d in dir.ancestors().take_while(|d| d.starts_with(&self.root)) {
            sync_dir(d)?;
        }
        Ok(())
    }

    pub(crate) fn read_table<R: StoreRow>(&self) -> Result<Vec<R>> {
        let table_dir = self.root.join("tables").join(R::TABLE.as_str());
        let mut out = Vec::new();
        for day in subdirs(&table_dir)? {
            for part in parts(&day)? {
                let reader =
                    ParquetRecordBatchReaderBuilder::try_new(File::open(part)?)?.build()?;
                for batch in reader {
                    out.extend(R::from_batch(&batch?)?);
                }
            }
        }
        Ok(out)
    }
}

fn subdirs(dir: &std::path::Path) -> Result<Vec<PathBuf>> {
    list(dir, |p| p.is_dir())
}

/// Finished parts only; `.tmp` files from an interrupted write do not match.
fn parts(dir: &std::path::Path) -> Result<Vec<PathBuf>> {
    list(dir, |p| p.extension().is_some_and(|e| e == "parquet"))
}

fn list(dir: &std::path::Path, keep: impl Fn(&std::path::Path) -> bool) -> Result<Vec<PathBuf>> {
    let read = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut paths = Vec::new();
    for entry in read {
        let path = entry?.path();
        if keep(&path) {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

fn part_number(path: &std::path::Path) -> Option<u64> {
    path.file_stem()?
        .to_str()?
        .strip_prefix("part-")?
        .parse()
        .ok()
}

/// UTC `yyyy-mm-dd` of a Unix-millisecond time (Hinnant's civil-from-days).
fn date_dir(ms: i64) -> String {
    let z = ms.div_euclid(86_400_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::date_dir;

    #[test]
    fn formats_utc_dates() {
        assert_eq!(date_dir(0), "1970-01-01");
        assert_eq!(date_dir(-1), "1969-12-31");
        assert_eq!(date_dir(1_700_000_000_000), "2023-11-14");
        assert_eq!(date_dir(951_782_400_000), "2000-02-29");
    }
}
