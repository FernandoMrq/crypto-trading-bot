//! What a strategy can observe, one fact at a time, in the order it became knowable.

use crate::{Cursor, Gap, Kline, Pair, PairEvent, TokenSnapshot};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Delivered at its close (`available_at_ms = close_time_ms + 1`).
    Kline(Kline),
    PairCreated(Pair),
    PairEvent(PairEvent),
    Snapshot(TokenSnapshot),
    Gap(Gap),
    /// Feed time reached `at_ms`; lets a strategy act on a pair's age when nothing else happens.
    Tick {
        at_ms: i64,
    },
}

impl Event {
    /// A tick sits at `Cursor::end_of(at_ms)`: it follows every row knowable by `at_ms`,
    /// so a strategy acting on a tick sees all data available at that instant.
    pub fn cursor(&self) -> Cursor {
        match self {
            Event::Kline(r) => r.cursor(),
            Event::PairCreated(r) => r.cursor(),
            Event::PairEvent(r) => r.cursor(),
            Event::Snapshot(r) => r.cursor(),
            Event::Gap(r) => r.cursor(),
            Event::Tick { at_ms } => Cursor::end_of(*at_ms),
        }
    }

    /// Total delivery order: `(cursor, kind rank, row key)`.
    ///
    /// Kind rank breaks exact cursor ties: klines, pair creations, pair events, snapshots,
    /// gaps (the order of `Table::ALL`), then ticks last. The row key (each row's dedupe
    /// key) breaks the remaining ties, so the order never depends on read order.
    pub fn order_key(&self) -> (Cursor, u8, String) {
        let (rank, key) = match self {
            Event::Kline(r) => (0, r.key()),
            Event::PairCreated(r) => (1, r.key()),
            Event::PairEvent(r) => (2, r.key()),
            Event::Snapshot(r) => (3, r.key()),
            Event::Gap(r) => (4, r.key()),
            Event::Tick { .. } => (5, String::new()),
        };
        (self.cursor(), rank, key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{KlineSource, Table};

    fn kline(available_at_ms: i64) -> Kline {
        Kline {
            symbol: "BNBUSDT".into(),
            interval: "1m".into(),
            open_time_ms: available_at_ms - 60_000,
            close_time_ms: available_at_ms - 1,
            open: "1".into(),
            high: "1".into(),
            low: "1".into(),
            close: "1".into(),
            volume: "1".into(),
            quote_volume: "1".into(),
            trades: 1,
            source: KlineSource::Archive,
            event_time_ms: available_at_ms - 60_000,
            available_at_ms,
            seq: 0,
        }
    }

    #[test]
    fn tick_follows_every_row_at_the_same_ms_and_precedes_the_next_ms() {
        let gap = Event::Gap(Gap {
            source: "s".into(),
            table: Table::PairEvents,
            from_ms: 0,
            to_ms: 60_000,
            from_block: None,
            to_block: None,
            reason: "r".into(),
            event_time_ms: 0,
            available_at_ms: 60_000,
            seq: u64::MAX,
        });
        let tick = Event::Tick { at_ms: 60_000 };
        let row = Event::Kline(kline(60_000));
        let next = Event::Kline(kline(60_001));

        assert!(row.order_key() < tick.order_key());
        assert!(gap.order_key() < tick.order_key());
        assert!(tick.order_key() < next.order_key());
        assert_eq!(tick.cursor(), Cursor::end_of(60_000));
    }
}
