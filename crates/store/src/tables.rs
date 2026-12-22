//! Parquet tables: `tables/<table>/<yyyy-mm-dd of available_at>/part-<n>.parquet`.
//!
//! Each append writes new part files and never rewrites old ones. A row lives in the
//! partition of its `available_at` date, so duplicates can only collide inside one date:
//! the key index holds one set per (table, date), loaded lazily from that partition only,
//! and the least recently used dates of a table are evicted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::File;
use std::path::PathBuf;
use std::time::SystemTime;

use arrow::record_batch::RecordBatch;
use bot_core::{Cursor, Table};
use parquet::arrow::ArrowWriter;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::file::metadata::ParquetMetaData;
use parquet::file::statistics::Statistics;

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

pub(crate) const DEFAULT_LOADED_DATES: usize = 3;

/// What the footers of the parts read so far say, by day directory.
///
/// shortcut: never evicted, so it grows with every day a process reads; drop old days if a
/// long run's memory ever matters.
pub(crate) type PartRanges = HashMap<PathBuf, DayRanges>;

pub(crate) struct DayRanges {
    /// Birth time of the directory: parts never change, but a rebuild, even by another
    /// process, recreates the directory and reuses their names.
    born: SystemTime,
    /// File name -> first and last `available_at_ms`; `None` when the footer cannot tell.
    spans: HashMap<OsString, Option<(i64, i64)>>,
}

pub(crate) struct KeyIndex {
    pub(crate) keep: usize,
    tick: u64,
    /// table -> date -> (last use, keys)
    pub(crate) sets: HashMap<Table, HashMap<String, (u64, HashSet<String>)>>,
}

impl KeyIndex {
    pub(crate) fn new(keep: usize) -> Self {
        Self {
            keep,
            tick: 0,
            sets: HashMap::new(),
        }
    }

    fn evict(&mut self, table: Table) {
        let Some(dates) = self.sets.get_mut(&table) else {
            return;
        };
        while dates.len() > self.keep {
            let Some(oldest) = dates
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(d, _)| d.clone())
            else {
                break;
            };
            dates.remove(&oldest);
        }
    }
}

impl Store {
    /// Writes the rows whose key is not stored yet and returns how many that was.
    pub fn append<R: StoreRow>(&self, rows: &[R]) -> Result<usize> {
        let mut by_day: BTreeMap<String, Vec<&R>> = BTreeMap::new();
        for row in rows {
            by_day
                .entry(date_dir(row.cursor().available_at_ms))
                .or_default()
                .push(row);
        }
        let mut index = lock(&self.keys);
        let mut written = 0;
        for (day, day_rows) in by_day {
            index.tick += 1;
            let tick = index.tick;
            let dates = index.sets.entry(R::TABLE).or_default();
            if !dates.contains_key(&day) {
                let keys = self.read_day::<R>(&day)?.iter().map(R::key).collect();
                dates.insert(day.clone(), (tick, keys));
            }
            let Some((used, known)) = dates.get_mut(&day) else {
                continue;
            };
            *used = tick;
            let mut seen = HashSet::new();
            let mut fresh = Vec::new();
            for row in day_rows {
                let key = row.key();
                if !known.contains(&key) && seen.insert(key) {
                    fresh.push(row.clone());
                }
            }
            if fresh.is_empty() {
                continue;
            }
            self.write_part(R::TABLE, &day, &R::to_batch(&fresh)?)?;
            written += seen.len();
            known.extend(seen);
        }
        index.evict(R::TABLE);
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

    /// Reads the date partitions whose directory name passes `keep`, skipping the parts
    /// with no `available_at_ms` in `from_ms..=until_ms`. Rows outside it can be returned.
    pub(crate) fn read_days<R: StoreRow>(
        &self,
        keep: impl Fn(&str) -> bool,
        from_ms: i64,
        until_ms: i64,
    ) -> Result<Vec<R>> {
        let table_dir = self.root.join("tables").join(R::TABLE.as_str());
        let misses = |span: Option<(i64, i64)>| {
            span.is_some_and(|(first, last)| last < from_ms || first > until_ms)
        };
        let mut out = Vec::new();
        for day in subdirs(&table_dir)? {
            if !day.file_name().and_then(|n| n.to_str()).is_some_and(&keep) {
                continue;
            }
            // Without a birth time (unsupported file system) nothing is remembered.
            let born = std::fs::metadata(&day).and_then(|m| m.created()).ok();
            // Listed on every read, so parts added since the last one are seen.
            for part in parts(&day)? {
                let Some(name) = part.file_name() else {
                    continue;
                };
                let known = born.and_then(|born| {
                    let ranges = lock(&self.ranges);
                    let cached = ranges.get(&day).filter(|d| d.born == born)?;
                    cached.spans.get(name).copied()
                });
                if known.is_some_and(misses) {
                    continue;
                }
                let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(&part)?)?;
                if known.is_none() {
                    let span = time_span(reader.metadata());
                    if let Some(born) = born {
                        let empty = || DayRanges {
                            born,
                            spans: HashMap::new(),
                        };
                        let mut ranges = lock(&self.ranges);
                        let cached = ranges.entry(day.clone()).or_insert_with(empty);
                        if cached.born != born {
                            *cached = empty();
                        }
                        cached.spans.insert(name.to_owned(), span);
                    }
                    if misses(span) {
                        continue;
                    }
                }
                read_part(reader, &mut out)?;
            }
        }
        Ok(out)
    }

    fn read_day<R: StoreRow>(&self, day: &str) -> Result<Vec<R>> {
        let dir = self.root.join("tables").join(R::TABLE.as_str()).join(day);
        let mut out = Vec::new();
        for part in parts(&dir)? {
            read_part(
                ParquetRecordBatchReaderBuilder::try_new(File::open(part)?)?,
                &mut out,
            )?;
        }
        Ok(out)
    }
}

fn read_part<R: StoreRow>(
    reader: ParquetRecordBatchReaderBuilder<File>,
    out: &mut Vec<R>,
) -> Result<()> {
    for batch in reader.build()? {
        out.extend(R::from_batch(&batch?)?);
    }
    Ok(())
}

/// From the column statistics of every row group; `None` if one of them has none.
fn time_span(meta: &ParquetMetaData) -> Option<(i64, i64)> {
    meta.row_groups()
        .iter()
        .map(|group| {
            let column = group
                .columns()
                .iter()
                .find(|c| c.column_descr().name() == "available_at_ms")?;
            match column.statistics()? {
                Statistics::Int64(s) => Some((*s.min_opt()?, *s.max_opt()?)),
                _ => None,
            }
        })
        .reduce(|a, b| {
            let ((a, b), (c, d)) = (a?, b?);
            Some((a.min(c), b.max(d)))
        })?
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
    // Siblings: byte order is path order, and comparing by component costs 10 times more.
    paths.sort_unstable_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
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
pub fn date_dir(ms: i64) -> String {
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

/// Unix-millisecond start of a `yyyy-mm-dd` UTC date (inverse of [`date_dir`]).
pub fn date_start_ms(date: &str) -> Option<i64> {
    let mut parts = date.splitn(3, '-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400_000)
}

#[cfg(test)]
mod tests {
    use super::{date_dir, date_start_ms};

    #[test]
    fn date_start_inverts_date_dir() {
        for ms in [
            0,
            86_400_000,
            1_700_000_000_000,
            951_782_400_000,
            -86_400_000,
        ] {
            let day = date_dir(ms);
            assert_eq!(
                date_start_ms(&day),
                Some(ms.div_euclid(86_400_000) * 86_400_000)
            );
        }
        assert_eq!(date_start_ms("nope"), None);
    }

    #[test]
    fn formats_utc_dates() {
        assert_eq!(date_dir(0), "1970-01-01");
        assert_eq!(date_dir(-1), "1969-12-31");
        assert_eq!(date_dir(1_700_000_000_000), "2023-11-14");
        assert_eq!(date_dir(951_782_400_000), "2000-02-29");
    }
}
