//! Paper execution: the replay engine driven by live data, with a decision audit log,
//! alerts and an operator kill switch. Nothing here can sign or broadcast.

pub mod alerts;
pub mod audit;
pub mod compare;
pub mod files;
pub mod kill_switch;
pub mod live_feed;
pub mod paper;

pub use alerts::{Alert, AlertKind, AlertSink, Alerter, AlertsConfig, redact};
pub use audit::{AuditLog, MODE, SharedAudit};
pub use compare::{Comparison, Span, compare, span};
pub use files::{open_regular, read_regular};
pub use kill_switch::KillSwitch;
pub use live_feed::{Clock, Health, LiveFeed, LiveOptions, SystemClock};
pub use paper::{PaperOptions, PaperStatus, newest_run, run_paper, stall_monitor};
