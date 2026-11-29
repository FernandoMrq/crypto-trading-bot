//! Point-in-time reads: the only way strategies get data.

use bot_core::Cursor;

use crate::{Result, Store, StoreRow};

impl Store {
    /// Rows with `cursor <= until`, ordered by `(cursor, key)`.
    pub fn scan<R: StoreRow>(&self, until: Cursor) -> Result<Vec<R>> {
        self.select(None, until)
    }

    /// Rows with `from_exclusive < cursor <= until`, for incremental feeds.
    pub fn scan_range<R: StoreRow>(&self, from_exclusive: Cursor, until: Cursor) -> Result<Vec<R>> {
        self.select(Some(from_exclusive), until)
    }

    // shortcut: reads every part file of the table and filters in memory; prune by
    // date directory or Parquet statistics once tables outgrow RAM.
    fn select<R: StoreRow>(&self, after: Option<Cursor>, until: Cursor) -> Result<Vec<R>> {
        let mut rows = self.read_table::<R>()?;
        rows.retain(|r| {
            let c = r.cursor();
            c <= until && after.is_none_or(|a| c > a)
        });
        rows.sort_by_cached_key(|r| (r.cursor(), r.key()));
        Ok(rows)
    }
}
