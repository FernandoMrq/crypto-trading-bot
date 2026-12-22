//! An `EventFeed` that tails the store the collector fills.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use bot_core::{Event, EventFeed, FeedError};

/// Wall clock and waiting; a fake in tests makes the feed deterministic.
pub trait Clock {
    fn now_ms(&self) -> i64;
    fn sleep_ms(&self, ms: u64);
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
    }

    fn sleep_ms(&self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveOptions {
    /// First `available_at_ms` to deliver (inclusive). Past values catch up from the store.
    pub from_ms: i64,
    /// Stop after delivering this `available_at_ms` (inclusive); `None` runs until stopped.
    pub until_ms: Option<i64>,
    /// Rows are delivered only once `lag_ms` old: the collector stores a block's rows some
    /// seconds after its time, and a row stored after its window was delivered is missed.
    pub lag_ms: i64,
    pub poll_ms: u64,
    /// Longest span read at once while catching up.
    pub max_window_ms: i64,
}

/// What the feed knows about the data source, reported after every window read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Health {
    pub now_ms: i64,
    /// `available_at_ms` of the newest non-tick event delivered so far.
    pub last_row_ms: Option<i64>,
    /// The window just read reached the newest time the feed may deliver; `false` while
    /// catching up on the past.
    pub caught_up: bool,
}

/// Larger than any NTP slew or step the feed should ride out.
const MAX_STEP_BACK_MS: i64 = 60_000;

type ReadWindow = Box<dyn FnMut(i64, i64) -> Result<Vec<Event>, FeedError>>;

/// Delivers, window by window, exactly the events a replay of the same span delivers
/// (the window reader is `sim::read_window` in production), so a strategy cannot tell
/// paper from replay. The store is only read, so it runs beside the collector.
///
/// A clock more than 60 s behind its latest reading is a feed error: the
/// feed would otherwise stay silent until real time passed what it already delivered.
///
/// shortcut: a row stored after the window holding its `available_at_ms` was read is never
/// delivered (no late-row detection); `lag_ms` is the margin. Add a scan of the already
/// delivered span if collector lag ever exceeds it.
pub struct LiveFeed {
    read: ReadWindow,
    clock: Box<dyn Clock>,
    opts: LiveOptions,
    stop: Arc<AtomicBool>,
    delivered_to: i64,
    latest_now_ms: i64,
    /// The last read caught up: wait a poll before the next one, however long it took.
    rest: bool,
    buffer: VecDeque<Event>,
    last_row_ms: Option<i64>,
    on_window: Option<Box<dyn FnMut(Health)>>,
}

impl LiveFeed {
    pub fn new(
        read: impl FnMut(i64, i64) -> Result<Vec<Event>, FeedError> + 'static,
        clock: Box<dyn Clock>,
        opts: LiveOptions,
        stop: Arc<AtomicBool>,
    ) -> Result<Self, FeedError> {
        if opts.poll_ms == 0 || opts.max_window_ms <= 0 || opts.lag_ms < 0 {
            return Err(FeedError::InvalidOptions(format!("{opts:?}")));
        }
        Ok(Self {
            read: Box::new(read),
            clock,
            delivered_to: opts.from_ms.saturating_sub(1),
            latest_now_ms: i64::MIN,
            rest: false,
            opts,
            stop,
            buffer: VecDeque::new(),
            last_row_ms: None,
            on_window: None,
        })
    }

    /// Called after every window read, including quiet ones, so a stalled source shows.
    pub fn on_window(mut self, f: impl FnMut(Health) + 'static) -> Self {
        self.on_window = Some(Box::new(f));
        self
    }

    fn wait(&self) {
        let mut left = self.opts.poll_ms;
        while left > 0 && !self.stop.load(Ordering::Relaxed) {
            let slice = left.min(250);
            self.clock.sleep_ms(slice);
            left -= slice;
        }
    }
}

impl EventFeed for LiveFeed {
    fn next(&mut self) -> Option<Result<Event, FeedError>> {
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(event) = self.buffer.pop_front() {
                return Some(Ok(event));
            }
            if self.opts.until_ms.is_some_and(|u| self.delivered_to >= u) {
                return None;
            }
            if std::mem::take(&mut self.rest) {
                self.wait();
                continue;
            }
            let now_ms = self.clock.now_ms();
            if now_ms < self.latest_now_ms.saturating_sub(MAX_STEP_BACK_MS) {
                return Some(Err(FeedError::Source(format!(
                    "clock stepped back {} s (from {} to {now_ms} ms): restart to resume",
                    self.latest_now_ms.saturating_sub(now_ms) / 1000,
                    self.latest_now_ms
                ))));
            }
            self.latest_now_ms = self.latest_now_ms.max(now_ms);
            let mut horizon = now_ms.saturating_sub(self.opts.lag_ms);
            if let Some(until) = self.opts.until_ms {
                horizon = horizon.min(until);
            }
            if horizon > self.delivered_to {
                let to = horizon.min(self.delivered_to.saturating_add(self.opts.max_window_ms));
                let events = match (self.read)(self.delivered_to + 1, to) {
                    Ok(events) => events,
                    Err(e) => return Some(Err(e)),
                };
                self.delivered_to = to;
                self.rest = to == horizon;
                for e in &events {
                    if !matches!(e, Event::Tick { .. }) {
                        self.last_row_ms = self.last_row_ms.max(Some(e.cursor().available_at_ms));
                    }
                }
                self.buffer.extend(events);
                if let Some(f) = self.on_window.as_mut() {
                    f(Health {
                        now_ms,
                        last_row_ms: self.last_row_ms,
                        caught_up: to == horizon,
                    });
                }
                continue;
            }
            self.wait();
        }
    }
}
