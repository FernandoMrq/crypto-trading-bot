use std::cell::Cell;
use std::collections::VecDeque;
use std::io::Write;

use bot_core::{Cursor, Event, EventFeed, FeedError, Kline, KlineSource};
use store::{Store, StoreRow};

const DAY_MS: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;

/// `--progress`: how far a command is, one JSON line per simulated hour. `step` of `steps`
/// is the pass over the data being run; `done` of `total` counts hours over all passes.
pub struct Progress {
    write: Box<dyn Fn(&str)>,
    step: Cell<usize>,
    steps: Cell<usize>,
    done: Cell<i64>,
    total: Cell<i64>,
}

impl Progress {
    pub fn new(write: impl Fn(&str) + 'static) -> Self {
        Self {
            write: Box::new(write),
            step: Cell::new(0),
            steps: Cell::new(0),
            done: Cell::new(0),
            total: Cell::new(0),
        }
    }

    /// Writes to stderr; a line that cannot be written does not stop the run.
    pub fn stderr() -> Self {
        Self::new(|line| {
            let _ = writeln!(std::io::stderr(), "{line}");
        })
    }

    /// Declares every pass the command will make, each a half-open `[from_ms, to_ms)`.
    pub(crate) fn plan(&self, passes: &[(i64, i64)]) {
        self.steps.set(passes.len());
        self.total
            .set(passes.iter().map(|&(a, b)| hours(a, b - 1)).sum());
    }

    fn hour(&self) {
        self.done.set(self.done.get() + 1);
        (self.write)(&format!(
            r#"{{"step":{},"steps":{},"done":{},"total":{}}}"#,
            self.step.get(),
            self.steps.get(),
            self.done.get(),
            self.total.get()
        ));
    }
}

/// Simulated hours of the inclusive range, a partial one counting as one.
fn hours(from_ms: i64, until_ms: i64) -> i64 {
    (until_ms - from_ms) / HOUR_MS + 1
}

/// The hours of one feed already reported.
struct Watch<'a> {
    progress: &'a Progress,
    from_ms: i64,
    hours: i64,
    sent: i64,
}

impl Watch<'_> {
    fn reach(&mut self, hours: i64) {
        while self.sent < hours {
            self.sent += 1;
            self.progress.hour();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayOptions {
    /// Ticks fall on every multiple of `tick_ms` since the Unix epoch.
    pub tick_ms: i64,
    /// Rows are read one window of `chunk_ms` (aligned to the epoch) at a time; the
    /// default is one UTC day, which is one store partition.
    pub chunk_ms: i64,
}

impl Default for ReplayOptions {
    fn default() -> Self {
        Self {
            tick_ms: 3000,
            chunk_ms: DAY_MS,
        }
    }
}

/// Replays every stored row with `from_ms <= available_at_ms <= until_ms`, merged with
/// ticks, in `Event::order_key` order. Holds at most one chunk in memory.
///
/// A kline stored from both sources for the same `(symbol, interval, open_time_ms)`
/// is delivered once, from `Archive` if present.
pub struct ReplayFeed<'a> {
    store: &'a Store,
    next_ms: Option<i64>,
    until_ms: i64,
    opts: ReplayOptions,
    buffer: VecDeque<Event>,
    watch: Option<Watch<'a>>,
}

impl<'a> ReplayFeed<'a> {
    pub fn new(
        store: &'a Store,
        from_ms: i64,
        until_ms: i64,
        opts: ReplayOptions,
    ) -> Result<Self, FeedError> {
        if opts.tick_ms <= 0 || opts.chunk_ms <= 0 {
            return Err(FeedError::InvalidOptions(format!(
                "tick_ms and chunk_ms must be positive: {opts:?}"
            )));
        }
        Ok(Self {
            store,
            next_ms: (from_ms <= until_ms).then_some(from_ms),
            until_ms,
            opts,
            buffer: VecDeque::new(),
            watch: None,
        })
    }

    /// Reports this feed as the next pass of `progress`; the events delivered are the same.
    pub fn with_progress(mut self, progress: Option<&'a Progress>) -> Self {
        if let (Some(progress), Some(from_ms)) = (progress, self.next_ms) {
            progress.step.set(progress.step.get() + 1);
            self.watch = Some(Watch {
                progress,
                from_ms,
                hours: hours(from_ms, self.until_ms),
                sent: 0,
            });
        }
        self
    }

    fn load_chunk(&mut self, lo: i64) -> Result<(), FeedError> {
        let chunk_end =
            lo.saturating_add(self.opts.chunk_ms - 1 - lo.rem_euclid(self.opts.chunk_ms));
        let hi = chunk_end.min(self.until_ms);
        self.next_ms = hi.checked_add(1).filter(|n| *n <= self.until_ms);

        let after = lo.checked_sub(1).map(Cursor::end_of);
        let until = Cursor::end_of(hi);
        let mut events: Vec<Event> = prefer_archive(read(self.store, after, until)?)
            .into_iter()
            .map(Event::Kline)
            .collect();
        events.extend(
            read(self.store, after, until)?
                .into_iter()
                .map(Event::PairCreated),
        );
        events.extend(
            read(self.store, after, until)?
                .into_iter()
                .map(Event::PairEvent),
        );
        events.extend(
            read(self.store, after, until)?
                .into_iter()
                .map(Event::Snapshot),
        );
        events.extend(read(self.store, after, until)?.into_iter().map(Event::Gap));

        let tick = self.opts.tick_ms;
        let mut at = lo.checked_add((tick - lo.rem_euclid(tick)) % tick);
        while let Some(t) = at.filter(|t| *t <= hi) {
            events.push(Event::Tick { at_ms: t });
            at = t.checked_add(tick);
        }

        events.sort_by_cached_key(Event::order_key);
        self.buffer.extend(events);
        Ok(())
    }
}

impl EventFeed for ReplayFeed<'_> {
    fn next(&mut self) -> Option<Result<Event, FeedError>> {
        loop {
            if let Some(event) = self.buffer.pop_front() {
                if let (Some(w), Event::Tick { at_ms }) = (&mut self.watch, &event) {
                    w.reach((at_ms - w.from_ms) / HOUR_MS);
                }
                return Some(Ok(event));
            }
            let Some(lo) = self.next_ms else {
                if let Some(w) = &mut self.watch {
                    w.reach(w.hours);
                }
                return None;
            };
            if let Err(e) = self.load_chunk(lo) {
                self.next_ms = None;
                self.watch = None;
                return Some(Err(e));
            }
        }
    }
}

/// Every event with `from_ms <= available_at_ms <= to_ms` (ticks included), in delivery
/// order: what a replay of that window delivers. Live tailing reads windows with this so
/// it matches replay by construction.
pub fn read_window(
    store: &Store,
    from_ms: i64,
    to_ms: i64,
    opts: ReplayOptions,
) -> Result<Vec<Event>, FeedError> {
    let mut feed = ReplayFeed::new(store, from_ms, to_ms, opts)?;
    std::iter::from_fn(|| feed.next()).collect()
}

fn read<R: StoreRow>(
    store: &Store,
    after: Option<Cursor>,
    until: Cursor,
) -> Result<Vec<R>, FeedError> {
    match after {
        Some(a) => store.scan_range(a, until),
        None => store.scan(until),
    }
    .map_err(|e| FeedError::Source(e.to_string()))
}

/// shortcut: dedups within one chunk only; both sources set `available_at_ms =
/// close_time_ms + 1`, so the two copies of a bar always share a chunk. Revisit if a
/// source ever stamps bars differently.
fn prefer_archive(mut klines: Vec<Kline>) -> Vec<Kline> {
    let rank = |k: &Kline| matches!(k.source, KlineSource::Rest);
    klines.sort_by(|a, b| {
        (&a.symbol, &a.interval, a.open_time_ms, rank(a)).cmp(&(
            &b.symbol,
            &b.interval,
            b.open_time_ms,
            rank(b),
        ))
    });
    klines.dedup_by(|later, kept| {
        later.symbol == kept.symbol
            && later.interval == kept.interval
            && later.open_time_ms == kept.open_time_ms
    });
    klines
}
