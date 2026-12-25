//! `setTimeout` and `setInterval` for this thread, with the caller's
//! `AsyncLocal` values.
use std::time::Duration;

use tokio::task::JoinHandle;

use crate::context::Snapshot;

/// `clearTimeout` when dropped. Work the callback has already started with
/// `spawn` goes on.
#[must_use = "dropping the timer clears it"]
#[derive(Debug)]
pub struct Timer(Option<JoinHandle<()>>);

impl Timer {
    /// Lets the timer run without keeping it.
    pub fn forget(mut self) {
        self.0 = None;
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

pub fn set_timeout(ms: u64, callback: impl FnOnce() + 'static) -> Timer {
    Timer(Some(tokio::task::spawn_local(Snapshot::current().bind(async move {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        callback();
    }))))
}

/// Like Node, the next period begins when the callback has run.
pub fn set_interval(ms: u64, callback: impl Fn() + 'static) -> Timer {
    Timer(Some(tokio::task::spawn_local(Snapshot::current().bind(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(ms.max(1))).await;
            callback();
        }
    }))))
}
