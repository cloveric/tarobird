//! Cards as the core hands them to the App connection.
use std::rc::Rc;

use tb_js::Value;
use tb_protocol::run::{RunEntry, RunSummary};

/// A card and the record of the run it shows.
///
/// `body` is the card with all other properties, including the ones only the
/// App reads: `appRunSegment`, `appSteerMarks`, `appBackgroundTask`,
/// `appScopedTask`, `appScopedGroup`, `appQueue`, `appTranscription`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    pub body: Value,
    pub run: Option<RunBundle>,
}

impl From<Value> for Card {
    fn from(body: Value) -> Self {
        Self { body, run: None }
    }
}

/// `appRun`. A long run is rendered many times, so entries are shared, not
/// copied: whoever keeps the record replaces an entry when it changes
/// (`Rc::make_mut`).
#[derive(Clone, Debug, PartialEq)]
pub struct RunBundle {
    pub summary: RunSummary,
    pub entries: Vec<Rc<RunEntry>>,
    /// A read-only report of a background scope.
    pub background: bool,
    pub goal_turn_ended: bool,
    pub run_outcome: Option<RunOutcome>,
}

/// Why the run stopped: `runtime_limit`, `inactivity_timeout`, `cancelled`.
#[derive(Clone, Debug, PartialEq)]
pub struct RunOutcome {
    pub reason: String,
    pub limit_minutes: Option<f64>,
}
