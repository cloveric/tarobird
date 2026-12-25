//! `src/core/steer-split.ts`: a message sent into a running turn, or the answer
//! to a question of that turn, ends the reply card shown so far and starts a new
//! one. The split belongs where the engine really takes the input:
//!
//! - Engines that report the adoption (OMP, Claude) split when they confirm it
//!   (`applied`/`absorbed` or `dequeued`/`received`). The swap runs at once,
//!   before the next model text, even when the report comes before the steer call
//!   returns. A steer that is dropped, queued or cancelled later never splits.
//! - Engines without that report (Codex, DeepSeek, Pi) split once the steer call
//!   returns accepted, unless a report has already decided.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_core_api::{Bridge, ContinuationAnchor, SplitRunCard};
use tb_engine_api::{NativeInputProgress, NativeInputState, SteeringApplication};
use tb_js::{Promise, Res};

/// What `createSteerSplitCoordinator` takes. Its `engine` is left out: it only
/// served bridges that could not say whether they report the adoption.
pub struct SteerSplit {
    pub bridge: Bridge,
    pub is_current_turn: Rc<dyn Fn() -> bool>,
    pub split_run_card: Option<SplitRunCard>,
    pub split_anchor: Option<ContinuationAnchor>,
    /// `mode: "message"`
    pub message_mode: bool,
    pub report_outcome: Option<Rc<dyn Fn(SteeringApplication)>>,
    pub report_native_progress: Option<Rc<dyn Fn(NativeInputProgress)>>,
}

pub struct SteerSplitCoordinator {
    steer: SteerSplit,
    waits_for_adoption: bool,
    /// The engine has said something about this input.
    reported: Cell<bool>,
    split_done: Cell<bool>,
    split: RefCell<Option<Promise<()>>>,
}

pub fn create_steer_split_coordinator(steer: SteerSplit) -> Rc<SteerSplitCoordinator> {
    Rc::new(SteerSplitCoordinator {
        waits_for_adoption: steer.message_mode || steer.bridge.supports_steer_outcome(),
        steer,
        reported: Cell::default(),
        split_done: Cell::default(),
        split: RefCell::default(),
    })
}

impl SteerSplitCoordinator {
    fn split_once(&self) {
        if self.split_done.get() || !(self.steer.is_current_turn)() || self.split_done.replace(true) {
            return;
        }
        let split = self.steer.split_run_card.as_ref().map(|split| Promise::start(split(self.steer.split_anchor.clone())));
        self.split.replace(split);
    }

    /// `live` is `Some(false)` for what is found out after the stream has ended.
    pub fn on_outcome(&self, application: SteeringApplication, live: Option<bool>) {
        self.reported.set(true);
        let adopted = matches!(application, SteeringApplication::Applied { .. } | SteeringApplication::Absorbed);
        if let Some(report) = &self.steer.report_outcome {
            report(application);
        }
        // Late post-stream reconciliation (e.g. transcript lookup during finalize)
        // updates the steer receipt truthfully without fabricating a post-hoc split
        // after deltas have already streamed into the earlier card.
        if live != Some(false) && adopted {
            self.split_once();
        }
    }

    pub fn on_native_progress(&self, progress: NativeInputProgress) {
        self.reported.set(true);
        let adopted = matches!(progress.state, NativeInputState::Dequeued | NativeInputState::Received);
        if let Some(report) = &self.steer.report_native_progress {
            report(progress);
        }
        if adopted {
            self.split_once();
        }
    }

    /// The steer call has returned accepted: waits for a split under way, or
    /// makes it for an engine that reports nothing.
    pub async fn on_accepted(&self) -> Res {
        let under_way = self.split.borrow().is_some();
        if !under_way && !self.waits_for_adoption && !self.reported.get() {
            self.split_once();
        }
        let split = self.split.borrow().clone();
        match split {
            Some(split) => split.await,
            None => Ok(()),
        }
    }
}
