//! Closing the processes nobody uses any more.
use std::rc::Rc;

use tb_js::string::head16;
use tb_js::time::now_ms;
use tb_js::{Promise, number, re};

use super::Adapter;
use super::state::Worker;

/// `Math.round(ms / 1000)`
fn seconds(ms: i64) -> i64 {
    number::round(ms as f64 / 1000.0) as i64
}

impl Adapter {
    pub(super) fn sweep_idle_workers(self: &Rc<Self>) -> Promise<()> {
        if let Some(sweeping) = &*self.sweeping.borrow() {
            return sweeping.clone();
        }
        let adapter = self.clone();
        let sweep = Promise::start(async move {
            // Not before the sweep is on record.
            tb_js::next_turn().await;
            adapter.sweep_once().await;
            adapter.sweeping.take();
            Ok(())
        });
        *self.sweeping.borrow_mut() = Some(sweep.clone());
        sweep
    }

    /// Close the workers idle past their TTL. What the Host owns (a turn, an
    /// exclusive control, an open dialog) keeps a worker as it is. Pi's own run
    /// and compaction flags are asked afresh: a cached flag that went stale would
    /// otherwise keep the worker for good. Closes run side by side, so one slow
    /// Pi exit does not hold back the rest.
    async fn sweep_once(self: &Rc<Self>) {
        let mut closing = Vec::new();
        let ttl = self.idle_worker_ttl_ms as i64;
        for worker in self.workers.values() {
            let idle = now_ms() - worker.last_used_at.get();
            if worker.closed.get() {
                continue;
            }
            if idle < ttl {
                // Fresh only because something outside a turn keeps using it: say what, so a worker that never expires can be explained.
                let since_turn = now_ms() - worker.last_turn_at.get();
                if let Some(by) = worker.touched_by.get().filter(|_| worker.turn().is_none() && since_turn >= ttl) {
                    self.keep_idle(&worker, &format!("kept fresh by {by}; last turn {} s ago", seconds(since_turn)), idle);
                }
                continue;
            }
            let held = if worker.turn().is_some() {
                Some("a turn is running".to_owned())
            } else if let Some(operation) = worker.exclusive.get() {
                Some(format!("{operation} is in progress"))
            } else {
                (!worker.dialogs.is_empty()).then(|| format!("{} extension dialog(s) open", worker.dialogs.len()))
            };
            if let Some(held) = held {
                self.keep_idle(&worker, &held, idle);
                continue;
            }
            // Ask Pi itself before closing: an extension may have started work the Host did not see.
            let used_at = worker.last_used_at.get();
            let state = match self.refresh_state(&worker).await {
                Ok(state) => state,
                Err(error) => {
                    self.keep_idle(&worker, &format!("Pi did not report its state ({})", error.name()), idle);
                    continue;
                }
            };
            // The Host may have started something while Pi answered: looked at again here, not taken from before the question.
            let busy = if worker.turn().is_some() {
                Some("a turn started".to_owned())
            } else if let Some(operation) = worker.exclusive.get() {
                Some(format!("{operation} started"))
            } else if !worker.dialogs.is_empty() {
                Some("an extension dialog opened".to_owned())
            } else if worker.last_used_at.get() != used_at {
                Some("used while Pi was asked".to_owned())
            } else if state.is_streaming {
                Some("Pi reports a run in progress".to_owned())
            } else if state.is_compacting {
                Some("Pi reports a compaction".to_owned())
            } else {
                (state.pending_message_count > 0.0).then(|| format!("pending messages: {}", state.pending_message_count))
            };
            if let Some(busy) = busy {
                self.keep_idle(&worker, &busy, idle);
                continue;
            }
            self.log(&format!("[pi] closed idle worker {} after {} s idle", head16(&worker.session_id(), 8), seconds(idle)));
            let adapter = self.clone();
            closing.push(Promise::start(async move {
                adapter.close_worker(&worker, 5_000).await;
                Ok(())
            }));
        }
        futures_util::future::join_all(closing).await;
    }

    fn keep_idle(&self, worker: &Worker, reason: &str, idle: i64) {
        // The same reason with only its durations changed is not news.
        let key = re!(r"\d+ s\b", "g").replace_all(reason, "").to_string();
        if worker.sweep_reason.borrow().as_ref() == Some(&key) {
            return;
        }
        *worker.sweep_reason.borrow_mut() = Some(key);
        self.log(&format!("[pi] kept idle worker {} past its TTL ({} s idle): {reason}", head16(&worker.session_id(), 8), seconds(idle)));
    }
}
