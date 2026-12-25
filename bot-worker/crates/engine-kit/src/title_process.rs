//! A process started for one conversation title and ended with it. The parts
//! that `src/codex/opencode-title.ts` and `src/codex/antigravity-title.ts`
//! have in common.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_js::{AbortController, AbortSignal, Promise, spawn};

use crate::child::ChildProcess;
use crate::engine_session_restart::observe_engine_process_exit;

const EXIT_WAIT_MS: u64 = 1_500;

pub type KillTitleProcess = Rc<dyn Fn(Option<u32>) -> Promise<()>>;

pub struct TitleProcess {
    child: ChildProcess,
    exited: Promise<()>,
    /// Aborted when the process ends, fails or is disposed of.
    closed: AbortController,
    kill: KillTitleProcess,
    disposal: RefCell<Option<Promise<()>>>,
    asked: Cell<bool>,
}

impl TitleProcess {
    pub fn new(child: ChildProcess, kill: KillTitleProcess) -> Self {
        let (exited, closed) = (observe_engine_process_exit(&child), AbortController::new());
        let failed = closed.clone();
        child.on_error(move |_| failed.abort());
        let (ended, gone) = (closed.clone(), exited.clone());
        spawn(async move {
            let _ = gone.await;
            ended.abort();
        });
        Self { child, exited, closed, kill, disposal: RefCell::default(), asked: Cell::new(false) }
    }

    pub fn child(&self) -> &ChildProcess {
        &self.child
    }

    /// Ends with the process, with the caller's signal and after `limit_ms`.
    pub fn starting(&self, limit_ms: u64, caller: Option<&AbortSignal>) -> AbortSignal {
        AbortSignal::any([self.closed.signal(), AbortSignal::timeout(limit_ms)].into_iter().chain(caller.cloned()))
    }

    /// Whether the one question may be asked now. Only the first call is told so.
    pub fn take_question(&self) -> bool {
        !self.asked.replace(true) && self.disposal.borrow().is_none()
    }

    /// Ends with the process and with the caller's signal.
    pub fn asking(&self, caller: &AbortSignal) -> AbortSignal {
        AbortSignal::any([caller.clone(), self.closed.signal()])
    }

    /// Ends the process, whatever it is doing. Idempotent; never fails.
    pub fn dispose(&self) -> Promise<()> {
        let running = self.disposal.borrow().clone();
        running.unwrap_or_else(|| {
            let (child, exited, closed, kill) = (self.child.clone(), self.exited.clone(), self.closed.clone(), self.kill.clone());
            let disposal = Promise::start(async move {
                closed.abort();
                drop(child.stdin().end());
                let _ = kill(child.pid()).await;
                let _ = tokio::time::timeout(Duration::from_millis(EXIT_WAIT_MS), exited).await;
                Ok(())
            });
            *self.disposal.borrow_mut() = Some(disposal.clone());
            disposal
        })
    }
}
