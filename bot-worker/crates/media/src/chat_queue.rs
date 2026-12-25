//! One queue of turns per conversation.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::Rc;

use tb_js::promise::LocalFuture;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortController, AbortSignal, Deferred, Promise, Res, Snapshot, time};

#[derive(Clone, Debug, PartialEq)]
pub struct ChatQueueWaitEvent {
    pub chat_id: String,
    pub waited_ms: i64,
}

impl ChatQueueWaitEvent {
    pub const REASON: &'static str = "conversation_queue";
}

pub type OnQueueWait = Rc<dyn Fn(ChatQueueWaitEvent) -> LocalFuture<'static, Res>>;

pub struct EnqueueOptions<T> {
    pub task_id: Option<String>,
    /// Runs instead of the job when it was cancelled while waiting.
    pub on_skipped: Option<Box<dyn FnOnce() -> LocalFuture<'static, Res<T>>>>,
    pub wait_notify_after_ms: Option<u64>,
    pub on_wait: Option<OnQueueWait>,
}

impl<T> Default for EnqueueOptions<T> {
    fn default() -> Self {
        Self { task_id: None, on_skipped: None, wait_notify_after_ms: None, on_wait: None }
    }
}

struct Pause {
    id: u64,
    until: Deferred<()>,
    controller: AbortController,
}

#[derive(Default)]
struct Inner {
    next: Cell<u64>,
    /// The last job of each conversation, in the order conversations became busy.
    queues: RefCell<Vec<(String, u64, Promise<()>)>>,
    generations: RefCell<HashMap<String, u64>>,
    pending_counts: RefCell<HashMap<String, usize>>,
    /// Queued task ids in order, for targeted cancel.
    pending_task_ids: RefCell<HashMap<String, Vec<String>>>,
    cancelled_task_ids: RefCell<HashMap<String, HashSet<String>>>,
    pauses: RefCell<Vec<(String, Pause)>>,
}

/// Cheap to clone; every clone is the same queue.
#[derive(Clone, Default)]
pub struct ChatQueue(Rc<Inner>);

/// Keeps new jobs of one conversation from starting. Released by `release` or
/// when dropped.
pub struct ChatPause {
    queue: ChatQueue,
    id: u64,
    signal: AbortSignal,
}

impl ChatPause {
    pub fn signal(&self) -> AbortSignal {
        self.signal.clone()
    }

    pub fn release(&self) {
        let released = {
            let mut pauses = self.queue.0.pauses.borrow_mut();
            pauses.iter().position(|(_, pause)| pause.id == self.id).map(|index| pauses.remove(index))
        };
        if let Some((_, pause)) = released {
            pause.until.resolve(());
        }
    }
}

impl Drop for ChatPause {
    fn drop(&mut self) {
        self.release();
    }
}

/// Settles the job's promise after the queue has forgotten the job, so that the
/// conversation is no longer busy when the caller goes on.
struct Finish<T: Clone + 'static> {
    queue: ChatQueue,
    chat_id: String,
    id: u64,
    outcome: Option<Res<Option<T>>>,
    done: Deferred<()>,
    result: Deferred<Option<T>>,
}

impl<T: Clone + 'static> Drop for Finish<T> {
    fn drop(&mut self) {
        let inner = &self.queue.0;
        let last = {
            let mut queues = inner.queues.borrow_mut();
            let index = queues.iter().position(|(chat, id, _)| *chat == self.chat_id && *id == self.id);
            index.map(|index| queues.remove(index)).is_some()
        };
        if last && self.queue.pending_count(&self.chat_id) == 0 {
            inner.generations.borrow_mut().remove(&self.chat_id);
            inner.cancelled_task_ids.borrow_mut().remove(&self.chat_id);
        }
        self.result.settle(self.outcome.take().unwrap_or_else(|| Err("queued job ended without a result".into())));
        self.done.resolve(());
    }
}

impl ChatQueue {
    pub fn new() -> Self {
        Self::default()
    }

    fn next_id(&self) -> u64 {
        self.0.next.set(self.0.next.get() + 1);
        self.0.next.get()
    }

    /// `None` when the conversation is already paused.
    pub fn pause(&self, chat_id: &str) -> Option<ChatPause> {
        if self.paused_until(chat_id).is_some() {
            return None;
        }
        let (id, controller) = (self.next_id(), AbortController::new());
        let signal = controller.signal();
        self.0.pauses.borrow_mut().push((chat_id.to_owned(), Pause { id, until: Deferred::new(), controller }));
        Some(ChatPause { queue: self.clone(), id, signal })
    }

    pub fn paused_until(&self, chat_id: &str) -> Option<Promise<()>> {
        self.0.pauses.borrow().iter().find(|(chat, _)| chat == chat_id).map(|(_, pause)| pause.until.promise())
    }

    pub fn abort_pauses(&self, matches: impl Fn(&str) -> bool) {
        let controllers: Vec<_> = self.0.pauses.borrow().iter().filter(|(chat, _)| matches(chat)).map(|(_, pause)| pause.controller.clone()).collect();
        controllers.iter().for_each(AbortController::abort);
    }

    /// Runs `job` after the earlier jobs of this conversation. The job never
    /// starts before this returns. The result is `None` where the original
    /// resolves with `undefined`: skipped, without `on_skipped`.
    pub fn enqueue<T, F, Fut>(&self, chat_id: &str, job: F, options: EnqueueOptions<T>) -> Promise<Option<T>>
    where
        T: Clone + 'static,
        F: FnOnce() -> Fut + 'static,
        Fut: Future<Output = Res<T>> + 'static,
    {
        let queued_at = time::now_ms();
        let inner = &self.0;
        let previous = inner.queues.borrow().iter().find(|(chat, ..)| chat == chat_id).map(|(_, _, promise)| promise.clone());
        let generation = self.generation(chat_id);
        if let Some(task_id) = options.task_id.as_ref().filter(|id| !id.is_empty()) {
            let mut pending = inner.pending_task_ids.borrow_mut();
            let ids = pending.entry(chat_id.to_owned()).or_default();
            if !ids.contains(task_id) {
                ids.push(task_id.clone());
            }
        }
        let waits = previous.is_some() || self.paused_until(chat_id).is_some();
        let wait_timer: Option<Timer> = match (options.on_wait, options.wait_notify_after_ms) {
            (Some(on_wait), Some(after)) if waits => {
                let chat_id = chat_id.to_owned();
                Some(set_timeout(after, move || {
                    tb_js::promise::spawn_quiet(on_wait(ChatQueueWaitEvent { chat_id, waited_ms: (time::now_ms() - queued_at).max(0) }));
                }))
            }
            _ => None,
        };
        *inner.pending_counts.borrow_mut().entry(chat_id.to_owned()).or_default() += 1;

        let mut finish =
            Finish { queue: self.clone(), chat_id: chat_id.to_owned(), id: self.next_id(), outcome: None, done: Deferred::new(), result: Deferred::new() };
        let result = finish.result.promise();
        {
            let tail = finish.done.promise();
            let mut queues = inner.queues.borrow_mut();
            match queues.iter_mut().find(|(chat, ..)| chat == chat_id) {
                Some(entry) => (entry.1, entry.2) = (finish.id, tail),
                None => queues.push((chat_id.to_owned(), finish.id, tail)),
            }
        }
        let (task_id, on_skipped) = (options.task_id.filter(|id| !id.is_empty()), options.on_skipped);
        tokio::task::spawn_local(Snapshot::current().bind(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let queue = finish.queue.clone();
            while let Some(paused) = queue.paused_until(&finish.chat_id) {
                let _ = paused.await;
            }
            drop(wait_timer);
            queue.started(&finish.chat_id);
            // The task is starting (or about to be skipped): it is no longer
            // pending, so it can no longer be the target of a cancel.
            let cancelled = task_id.is_some_and(|id| queue.consume_pending(&finish.chat_id, &id));
            let outcome = if cancelled || queue.generation(&finish.chat_id) != generation {
                match on_skipped {
                    Some(on_skipped) => on_skipped().await.map(Some),
                    None => Ok(None),
                }
            } else {
                job().await.map(Some)
            };
            finish.outcome = Some(outcome);
            drop(finish);
        }));
        result
    }

    fn started(&self, chat_id: &str) {
        let mut counts = self.0.pending_counts.borrow_mut();
        match counts.get_mut(chat_id) {
            Some(count) if *count > 1 => *count -= 1,
            _ => {
                counts.remove(chat_id);
            }
        }
    }

    fn generation(&self, chat_id: &str) -> u64 {
        self.0.generations.borrow().get(chat_id).copied().unwrap_or(0)
    }

    /// Skips everything that is still waiting. False when nothing is.
    pub fn clear_pending(&self, chat_id: &str) -> bool {
        if self.pending_count(chat_id) == 0 {
            return false;
        }
        *self.0.generations.borrow_mut().entry(chat_id.to_owned()).or_default() += 1;
        true
    }

    /// Tasks queued behind the currently running one (the running one excluded).
    pub fn pending_count(&self, chat_id: &str) -> usize {
        self.0.pending_counts.borrow().get(chat_id).copied().unwrap_or(0)
    }

    pub fn is_pending(&self, chat_id: &str, task_id: &str) -> bool {
        self.0.pending_task_ids.borrow().get(chat_id).is_some_and(|ids| ids.iter().any(|id| id == task_id))
    }

    pub fn is_cancelled(&self, chat_id: &str, task_id: &str) -> bool {
        self.0.cancelled_task_ids.borrow().get(chat_id).is_some_and(|ids| ids.contains(task_id))
    }

    /// Snapshot admission before an asynchronous authorization check.
    pub fn pending_task_snapshot(&self, chat_id: &str) -> Vec<String> {
        self.0.pending_task_ids.borrow().get(chat_id).cloned().unwrap_or_default()
    }

    /// Cancels a single still-queued task. True only while it is queued; it is
    /// then skipped when its turn comes. Otherwise the caller should fall back
    /// to aborting the active run.
    pub fn cancel(&self, chat_id: &str, task_id: &str) -> bool {
        if !self.is_pending(chat_id, task_id) {
            return false;
        }
        self.0.cancelled_task_ids.borrow_mut().entry(chat_id.to_owned()).or_default().insert(task_id.to_owned());
        true
    }

    /// Removes a task id as it starts, reporting whether it had been cancelled.
    fn consume_pending(&self, chat_id: &str, task_id: &str) -> bool {
        let mut pending = self.0.pending_task_ids.borrow_mut();
        if let Some(ids) = pending.get_mut(chat_id) {
            ids.retain(|id| id != task_id);
            if ids.is_empty() {
                pending.remove(chat_id);
            }
        }
        let mut cancelled = self.0.cancelled_task_ids.borrow_mut();
        let Some(ids) = cancelled.get_mut(chat_id) else { return false };
        let found = ids.remove(task_id);
        if ids.is_empty() {
            cancelled.remove(chat_id);
        }
        found
    }

    pub fn is_busy(&self, chat_id: &str) -> bool {
        self.0.queues.borrow().iter().any(|(chat, ..)| chat == chat_id) || self.paused_until(chat_id).is_some()
    }

    /// Includes admitted jobs doing setup before they claim an engine run slot.
    pub fn busy_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.0.queues.borrow().iter().map(|(chat, ..)| chat.clone()).collect();
        for (chat, _) in self.0.pauses.borrow().iter() {
            if !keys.contains(chat) {
                keys.push(chat.clone());
            }
        }
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{local, until};
    use tb_js::JsError;

    type Events = Rc<RefCell<Vec<&'static str>>>;

    fn note(events: &Events, name: &'static str) {
        events.borrow_mut().push(name);
    }
    /// A job that notes its start and ends when the gate opens.
    fn gated(queue: &ChatQueue, chat: &str, events: &Events, name: &'static str, gate: &Deferred<()>) -> Promise<Option<()>> {
        let (events, gate) = (events.clone(), gate.promise());
        let job = move || async move {
            note(&events, name);
            gate.await
        };
        queue.enqueue(chat, job, EnqueueOptions { task_id: Some(name.into()), ..EnqueueOptions::default() })
    }

    #[test]
    fn jobs_of_one_chat_run_one_after_another() {
        local(async {
            let (queue, events, gate) = (ChatQueue::new(), Events::default(), Deferred::new());
            let first = gated(&queue, "a", &events, "first", &gate);
            let failed = {
                let events = events.clone();
                queue.enqueue(
                    "a",
                    move || async move {
                        note(&events, "failed");
                        Err::<(), _>(JsError::new("boom"))
                    },
                    EnqueueOptions::default(),
                )
            };
            let third = gated(&queue, "a", &events, "third", &gate);
            // Another chat does not wait, and nothing starts inside `enqueue`.
            let other = gated(&queue, "b", &events, "other", &gate);
            assert!(events.borrow().is_empty() && queue.is_pending("a", "first"));
            assert_eq!(queue.busy_keys(), ["a", "b"]);
            until(|| events.borrow().len() == 2).await;
            assert_eq!(*events.borrow(), ["first", "other"]);
            assert_eq!((queue.is_pending("a", "first"), queue.is_pending("a", "third"), queue.pending_count("a")), (false, true, 2));
            assert_eq!(queue.pending_task_snapshot("a"), ["third"]);
            gate.resolve(());
            assert_eq!(first.await.unwrap(), Some(()));
            assert_eq!(failed.await.unwrap_err().message(), "boom");
            third.await.unwrap();
            other.await.unwrap();
            assert_eq!(*events.borrow(), ["first", "other", "failed", "third"]);
            assert!(!queue.is_busy("a") && queue.busy_keys().is_empty());
            let inner = &queue.0;
            assert!(inner.pending_counts.borrow().is_empty() && inner.pending_task_ids.borrow().is_empty() && inner.generations.borrow().is_empty());
        });
    }

    #[test]
    fn waiting_jobs_can_be_skipped() {
        local(async {
            let (queue, events, gate) = (ChatQueue::new(), Events::default(), Deferred::new());
            assert!(!queue.clear_pending("a"));
            let first = gated(&queue, "a", &events, "first", &gate);
            let told = events.clone();
            let second = queue.enqueue(
                "a",
                || async { Ok(1) },
                EnqueueOptions {
                    task_id: Some("second".into()),
                    on_skipped: Some(Box::new(move || {
                        note(&told, "second skipped");
                        Box::pin(async { Ok(2) })
                    })),
                    ..EnqueueOptions::default()
                },
            );
            let silent = gated(&queue, "a", &events, "silent", &gate);
            let last = gated(&queue, "a", &events, "last", &gate);
            until(|| !events.borrow().is_empty()).await;
            // A started job and unknown ones cannot be cancelled here.
            assert_eq!(["first", "second", "silent", "nope"].map(|id| queue.cancel("a", id)), [false, true, true, false]);
            assert!(queue.is_cancelled("a", "second") && !queue.is_cancelled("a", "last"));
            gate.resolve(());
            assert_eq!((first.await.unwrap(), second.await.unwrap(), silent.await.unwrap(), last.await.unwrap()), (Some(()), Some(2), None, Some(())));
            assert_eq!(*events.borrow(), ["first", "second skipped", "last"]);
            assert!(!queue.cancel("a", "second"));

            let gate = Deferred::new();
            let running = gated(&queue, "a", &events, "running", &gate);
            until(|| events.borrow().last() == Some(&"running")).await;
            let stopped = queue.enqueue(
                "a",
                || async { Ok(()) },
                EnqueueOptions { on_skipped: Some(Box::new(|| Box::pin(async { Err(JsError::new("skipped by stop")) }))), ..EnqueueOptions::default() },
            );
            assert!(queue.clear_pending("a"));
            // A job that comes after the stop runs.
            let later = gated(&queue, "a", &events, "later", &gate);
            gate.resolve(());
            running.await.unwrap();
            assert_eq!(stopped.await.unwrap_err().message(), "skipped by stop");
            assert_eq!(later.await.unwrap(), Some(()));
        });
    }

    #[test]
    fn a_long_wait_is_reported_once() {
        local(async {
            let (queue, events, gate) = (ChatQueue::new(), Events::default(), Deferred::new());
            let waits = Rc::<RefCell<Vec<ChatQueueWaitEvent>>>::default();
            let options = || {
                let waits = waits.clone();
                let on_wait: OnQueueWait = Rc::new(move |event| {
                    waits.borrow_mut().push(event);
                    Box::pin(async { Err(JsError::new("ignored")) })
                });
                EnqueueOptions { wait_notify_after_ms: Some(1), on_wait: Some(on_wait), ..EnqueueOptions::default() }
            };
            // Nothing to wait for, nothing to report.
            queue
                .enqueue(
                    "a",
                    || async {
                        tb_js::time::sleep(10).await;
                        Ok(())
                    },
                    options(),
                )
                .await
                .unwrap();
            assert!(waits.borrow().is_empty());
            let first = gated(&queue, "a", &events, "first", &gate);
            let second = queue.enqueue("a", || async { Ok(()) }, options());
            until(|| !waits.borrow().is_empty()).await;
            gate.resolve(());
            first.await.unwrap();
            second.await.unwrap();
            tb_js::time::sleep(5).await;
            assert!(waits.borrow().len() == 1 && waits.borrow()[0].chat_id == "a");
        });
    }

    #[test]
    fn a_pause_holds_back_new_jobs_only() {
        local(async {
            let (queue, events, gate) = (ChatQueue::new(), Events::default(), Deferred::new());
            let pause = queue.pause("a").unwrap();
            assert!(queue.pause("a").is_none() && queue.is_busy("a"));
            assert_eq!(queue.busy_keys(), ["a"]);
            gate.resolve(());
            let job = gated(&queue, "a", &events, "job", &gate);
            tb_js::time::sleep(10).await;
            assert!(events.borrow().is_empty());
            queue.abort_pauses(|chat| chat == "b");
            assert!(!pause.signal().is_aborted());
            queue.abort_pauses(|chat| chat == "a");
            assert!(pause.signal().is_aborted() && events.borrow().is_empty());
            pause.release();
            job.await.unwrap();
            // A forgotten pause ends with its owner.
            drop(queue.pause("a").unwrap());
            assert!(!queue.is_busy("a"));
        });
    }
}
