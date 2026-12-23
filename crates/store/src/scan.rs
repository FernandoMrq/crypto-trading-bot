//! Point-in-time reads: the only way strategies get data.

use std::path::Path;

use bot_core::Cursor;

use crate::tables::{PartCache, date_dir, read_days};
use crate::{Result, Store, StoreRow};

/// [`Store::scan_range`] without opening a [`Store`] (loading the manifest costs hundreds
/// of MB), keeping only the rows `wanted` accepts so a narrow question does not hold a
/// whole span in memory. Reuse `cache` between calls.
pub fn scan_range_at<R: StoreRow>(
    root: &Path,
    cache: &PartCache,
    from_exclusive: Cursor,
    until: Cursor,
    wanted: impl Fn(&R) -> bool,
) -> Result<Vec<R>> {
    select(root, cache, Some(from_exclusive), until, wanted)
}

/// `yyyy-mm-dd` names sort like dates only for four-digit years (0000-01-01 to 9999-12-31).
const FIRST_4_DIGIT_MS: i64 = -62_167_219_200_000;
const LAST_4_DIGIT_MS: i64 = 253_402_300_799_999;

impl Store {
    /// Rows with `cursor <= until`, ordered by `(cursor, key)`.
    pub fn scan<R: StoreRow>(&self, until: Cursor) -> Result<Vec<R>> {
        select(&self.root, &self.ranges, None, until, |_| true)
    }

    /// Rows with `from_exclusive < cursor <= until`, for incremental feeds.
    pub fn scan_range<R: StoreRow>(&self, from_exclusive: Cursor, until: Cursor) -> Result<Vec<R>> {
        select(
            &self.root,
            &self.ranges,
            Some(from_exclusive),
            until,
            |_| true,
        )
    }
}

/// Reads only the date partitions and parts of `available_at` that can hold a match;
/// a date bound outside the four-digit-year range leaves that side open.
fn select<R: StoreRow>(
    root: &Path,
    cache: &PartCache,
    after: Option<Cursor>,
    until: Cursor,
    wanted: impl Fn(&R) -> bool,
) -> Result<Vec<R>> {
    let bound = |ms: i64| {
        (FIRST_4_DIGIT_MS..=LAST_4_DIGIT_MS)
            .contains(&ms)
            .then(|| date_dir(ms))
    };
    // Nothing at `a.available_at_ms` is above `Cursor::end_of` of it.
    let from_ms = after.map(|a| {
        a.available_at_ms
            .saturating_add(i64::from(a.seq == u64::MAX))
    });
    let first = from_ms.and_then(bound);
    let last = bound(until.available_at_ms);
    let mut rows = read_days::<R>(
        root,
        cache,
        |day| first.as_deref().is_none_or(|f| day >= f) && last.as_deref().is_none_or(|l| day <= l),
        (from_ms.unwrap_or(i64::MIN), until.available_at_ms),
        |r| {
            let c = r.cursor();
            c <= until && after.is_none_or(|a| c > a) && wanted(r)
        },
    )?;
    rows.sort_by_cached_key(|r| (r.cursor(), r.key()));
    Ok(rows)
}
