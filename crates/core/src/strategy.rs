//! The only interface strategy code implements.

use crate::{Context, Event, OrderIntent, PositionBook};

/// Sees `ctx` after `event` was applied to it and `book` with every settlement delivered
/// up to `event`; neither holds anything delivered later.
pub trait Strategy {
    fn name(&self) -> &str;
    fn version(&self) -> &str;
    fn on_event(&mut self, ctx: &Context, book: &PositionBook, event: &Event) -> Vec<OrderIntent>;
}
