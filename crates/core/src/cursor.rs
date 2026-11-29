//! Ordering key for everything the bot can observe.

/// When a fact became knowable to the bot, plus a tie-break sequence.
///
/// `available_at_ms` is Unix time in milliseconds: block time for chain events,
/// candle close time for klines, capture time for snapshots. Ordering is
/// lexicographic on `(available_at_ms, seq)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Cursor {
    pub available_at_ms: i64,
    pub seq: u64,
}

impl Cursor {
    pub const MIN: Cursor = Cursor {
        available_at_ms: i64::MIN,
        seq: 0,
    };
    pub const MAX: Cursor = Cursor {
        available_at_ms: i64::MAX,
        seq: u64::MAX,
    };

    pub const fn new(available_at_ms: i64, seq: u64) -> Self {
        Self {
            available_at_ms,
            seq,
        }
    }

    /// The last cursor at a given time, so `c <= Cursor::end_of(t)` means "known by t".
    pub const fn end_of(available_at_ms: i64) -> Self {
        Self {
            available_at_ms,
            seq: u64::MAX,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_by_time_then_sequence() {
        let a = Cursor::new(10, 5);
        let b = Cursor::new(10, 6);
        let c = Cursor::new(11, 0);
        assert!(a < b && b < c);
        assert!(b <= Cursor::end_of(10));
        assert!(c > Cursor::end_of(10));
    }
}
