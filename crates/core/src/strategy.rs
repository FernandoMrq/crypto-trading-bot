//! The only interface strategy code implements.

use crate::{Context, Event, OrderIntent, PositionBook};

/// Sees `ctx` after `event` was applied to it and `book` with every settlement delivered
/// up to `event`; neither holds anything delivered later.
pub trait Strategy {
    fn name(&self) -> &str;
    fn version(&self) -> &str;
    fn on_event(&mut self, ctx: &Context, book: &PositionBook, event: &Event) -> Vec<OrderIntent>;
    /// Identifier of a model behind the strategy, for status and audit; `None` for rules.
    fn model_id(&self) -> Option<&str> {
        None
    }
}

/// A pair a gate wants bought, with the reason the intent will carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntrySignal {
    pub pair: String,
    pub reason: String,
}

/// Decides which pairs a strategy enters. Sizing, protection and exits stay with the
/// strategy that owns the gate; the gate only says "buy this pair now".
pub trait EntryGate {
    /// Names the rule and every setting it was built with; part of the strategy's
    /// configuration hash.
    fn identity(&self) -> String;
    /// Pairs to buy on `event`, which `ctx` has already seen. May hold state.
    fn entries(&mut self, ctx: &Context, event: &Event) -> Vec<EntrySignal>;
    /// Model identifier of a model-backed gate, for status and audit.
    fn model_id(&self) -> Option<&str> {
        None
    }
}
