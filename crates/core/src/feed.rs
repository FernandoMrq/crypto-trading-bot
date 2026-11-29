//! Source of events for a strategy run: replay now, paper and live later.

use std::fmt;

use crate::{Cursor, Event};

/// Yields events in non-decreasing `Event::order_key` order, so cursors never go back.
///
/// A feed delivers a fact only once its `available_at_ms` has been reached; it never
/// hands out anything a strategy could not have known at the event's cursor.
pub trait EventFeed {
    /// `None` ends the feed; an error ends the run.
    fn next(&mut self) -> Option<Result<Event, FeedError>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedError {
    /// The underlying source failed (store read, transport).
    Source(String),
    InvalidOptions(String),
    /// An event arrived with a cursor below one already delivered.
    OutOfOrder {
        previous: Cursor,
        next: Cursor,
    },
}

impl fmt::Display for FeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FeedError::Source(e) => write!(f, "event source failed: {e}"),
            FeedError::InvalidOptions(e) => write!(f, "invalid feed options: {e}"),
            FeedError::OutOfOrder { previous, next } => {
                write!(f, "event out of order: {next:?} after {previous:?}")
            }
        }
    }
}

impl std::error::Error for FeedError {}
