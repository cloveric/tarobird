//! Pulls queued prompts from the Hub, one at a time and in the conversation's
//! own queue.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use tb_core_api::CoreChannel;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{Promise, Res, spawn};
use tb_media::chat_queue::EnqueueOptions;
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};

use super::Service;

/// How long a conversation waits before its fence is read again.
const BLOCKED_RECHECK_MS: u64 = 2_000;

#[derive(Default)]
pub(super) struct Pulls {
    /// One per conversation. The flag asks for another round.
    waiting: RefCell<HashMap<String, Rc<Cell<bool>>>>,
    blocked: RefCell<HashMap<String, Timer>>,
    active: RefCell<Vec<Promise<()>>>,
}

#[derive(Default)]
struct Round {
    again: Cell<bool>,
    blocked: Cell<bool>,
}

impl Pulls {
    pub(super) fn clear_blocked(&self) {
        let timers = self.blocked.take();
        drop(timers);
    }

    /// `Promise.allSettled([...activePulls])`
    pub(super) async fn settled(&self) {
        let active = self.active.borrow().clone();
        for pull in active {
            let _ = pull.await;
        }
    }
}

impl Service {
    fn pulls_paused(&self) -> bool {
        self.disconnecting.get() || self.admission_paused()
    }

    /// `transport.onQueue`
    pub(super) fn pull_queued(self: &Rc<Self>, conversation_id: &str) {
        if self.pulls_paused() {
            return;
        }
        let recheck = self.pulls.blocked.borrow_mut().remove(conversation_id);
        drop(recheck);
        if let Some(dirty) = self.pulls.waiting.borrow().get(conversation_id) {
            dirty.set(true);
            return;
        }
        let dirty = Rc::new(Cell::new(false));
        self.pulls.waiting.borrow_mut().insert(conversation_id.to_owned(), dirty.clone());
        let round = Rc::new(Round::default());
        let execute = {
            let (service, id, round) = (self.clone(), conversation_id.to_owned(), round.clone());
            move || service.clone().pull_once(id.clone(), round.clone())
        };
        // Reserve execution order, not a particular prompt. Edits and moves remain
        // authoritative in the Hub until this slot actually reaches the front.
        // /stop clears Core tasks but must not silently cancel Hub-owned prompts.
        let skipped = execute.clone();
        let options = EnqueueOptions { on_skipped: Some(Box::new(move || Box::pin(skipped()))), ..EnqueueOptions::default() };
        let queued = self.runtime.chat_queue.enqueue(&build_core_conversation_key(conversation_id, None), execute, options);
        let (service, id) = (self.clone(), conversation_id.to_owned());
        spawn(async move {
            if queued.await.is_err() {
                round.again.set(false);
                dirty.set(false);
                service.channel.transport().reconnect_after_delivery_failure();
            }
            service.pulls.waiting.borrow_mut().remove(&id);
            if service.pulls_paused() {
                return;
            }
            if round.blocked.get() {
                let (retry, key) = (service.clone(), id.clone());
                let timer = set_timeout(BLOCKED_RECHECK_MS, move || {
                    let own = retry.pulls.blocked.borrow_mut().remove(&key);
                    drop(own);
                    retry.pull_queued(&key);
                });
                service.pulls.blocked.borrow_mut().insert(id, timer);
            } else if round.again.get() || dirty.get() {
                service.pull_queued(&id);
            }
        });
    }

    async fn pull_once(self: Rc<Self>, conversation_id: String, round: Rc<Round>) -> Res {
        if self.pulls_paused() {
            return Ok(());
        }
        let service = self.clone();
        let work = Promise::start(async move { service.pull(&conversation_id, &round).await });
        self.pulls.active.borrow_mut().push(work.clone());
        let result = work.clone().await;
        self.pulls.active.borrow_mut().retain(|other| !other.same(&work));
        result
    }

    async fn pull(&self, conversation_id: &str, round: &Round) -> Res {
        self.channel.transport().throw_if_stopped()?;
        let key = build_core_conversation_key(conversation_id, None);
        // Check before claiming: every queued message stays editable/cancellable
        // while native stop confirmation is unresolved. Do not consume failures.
        let input_blocked = match self.options.bridge.can_start_queued_turn(stable_core_numeric_id(&key), &key).await {
            Ok(ready) => !ready,
            Err(error) if error.has_code("ENOSPC") => {
                // Queue admission has not claimed a message. Retry this read after
                // storage recovers without disconnecting or settling the delivery.
                round.blocked.set(true);
                self.warn("gateway_queue_disk_full_free_host_disk_space");
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        // A newly selected session must reach normal binding preparation instead
        // of waiting indefinitely on the superseded session's fence.
        round.blocked.set(input_blocked && self.channel.can_steer_conversation(conversation_id).await?);
        if !round.blocked.get() && !self.pulls_paused() {
            round.again.set(self.channel.take_queued(conversation_id).await?);
        }
        Ok(())
    }
}
