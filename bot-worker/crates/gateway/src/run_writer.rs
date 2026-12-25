//! `src/gateway/run-writer.ts`
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use indexmap::IndexMap;
use tb_js::promise::LocalFuture;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{Deferred, Promise, Res, Value, json, obj, time};
use tb_protocol::run::{EntryKind, RunEntry, run_entry_schema};

/// Body text is already in the App: its journal copy may wait this long.
const BODY_TEXT_DELAY_MS: i64 = 200;
const BATCH_ENTRIES: usize = 4;
/// A capped 64 KiB tool result and its neighbouring text must fit together; a
/// 64 KiB batch target turns each into separate durable requests.
const BATCH_BYTES: usize = 256 * 1024;
const KNOWN_RUNS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RunTarget {
    pub message_id: String,
    pub conversation_id: String,
    pub run_id: String,
}

struct State {
    target: RunTarget,
    revisions: RefCell<HashMap<i64, i64>>,
    pending: RefCell<IndexMap<i64, Rc<RunEntry>>>,
    ready: Cell<bool>,
    failed: Cell<bool>,
    blocked: Cell<bool>,
    not_before: Cell<i64>,
    waiters: RefCell<Vec<Deferred<bool>>>,
}

impl State {
    /// The newest revision of an entry that is stored or waiting.
    fn known(&self, seq: i64) -> i64 {
        let stored = self.revisions.borrow().get(&seq).copied().unwrap_or(0);
        let waiting = self.pending.borrow().get(&seq).map_or(0, |entry| entry.revision);
        stored.max(waiting)
    }

    fn has_waiters(&self) -> bool {
        !self.waiters.borrow().is_empty()
    }

    fn is_due(&self) -> bool {
        self.has_waiters() || self.not_before.get() <= time::now_ms()
    }

    /// Coalesce only duplicate detail revisions of body text; public thoughts,
    /// tools and terminal flushes never wait for this.
    fn body_text_only(&self) -> bool {
        let pending = self.pending.borrow();
        !pending.is_empty() && pending.values().all(|entry| entry.kind == EntryKind::Text)
    }

    fn settle(&self) {
        let waiters = std::mem::take(&mut *self.waiters.borrow_mut());
        for waiter in waiters {
            waiter.resolve(!self.failed.get());
        }
    }

    fn request(&self, entries: &[Rc<RunEntry>]) -> Value {
        obj! {
            "messageId": self.target.message_id.as_str(), "conversationId": self.target.conversation_id.as_str(),
            "runId": self.target.run_id.as_str(), "entries": serde_json::to_value(entries).unwrap_or_default()
        }
    }
}

struct Held {
    target: RunTarget,
    entries: Vec<Rc<RunEntry>>,
}

struct Inner {
    write: Box<dyn Fn(Value) -> LocalFuture<'static, Res>>,
    states: RefCell<IndexMap<RunTarget, Rc<State>>>,
    publications: RefCell<Vec<Rc<Held>>>,
    active: RefCell<Option<Rc<State>>>,
    /// `(sequence, revision)` of the batch being written.
    active_entries: RefCell<Vec<(i64, i64)>>,
    pumping: RefCell<Option<Promise<()>>>,
    stopping: RefCell<Option<Promise<()>>>,
    wake: RefCell<Option<Timer>>,
    stopped: Cell<bool>,
}

/// One durable request at a time per worker. Live publications do not await
/// the journal; terminal publications flush their own run before becoming
/// final. Pending revisions coalesce by sequence, never across messages or
/// runs.
#[derive(Clone)]
pub struct RunWriter(Rc<Inner>);

/// Evidence owned while the body publication awaits its acknowledgement. It
/// survives an explicit stop even before normal background scheduling.
#[must_use]
pub struct HeldPublication(Option<(RunWriter, Rc<Held>)>);

impl HeldPublication {
    pub fn release(self) {
        let Some((writer, held)) = self.0 else { return };
        let owned = {
            let mut publications = writer.0.publications.borrow_mut();
            let position = publications.iter().position(|known| Rc::ptr_eq(known, &held));
            position.map(|position| publications.remove(position)).is_some()
        };
        if owned && !writer.0.stopped.get() {
            writer.enqueue(&held.target, held.entries.clone());
        }
    }
}

impl RunWriter {
    /// `write` receives `{ messageId, conversationId, runId, entries }`.
    pub fn new(write: impl Fn(Value) -> LocalFuture<'static, Res> + 'static) -> Self {
        Self(Rc::new(Inner {
            write: Box::new(write),
            states: RefCell::default(),
            publications: RefCell::default(),
            active: RefCell::default(),
            active_entries: RefCell::default(),
            pumping: RefCell::default(),
            stopping: RefCell::default(),
            wake: RefCell::default(),
            stopped: Cell::new(false),
        }))
    }

    fn state(&self, target: &RunTarget) -> Option<Rc<State>> {
        self.0.states.borrow().get(target).cloned()
    }

    fn all(&self) -> Vec<Rc<State>> {
        self.0.states.borrow().values().cloned().collect()
    }

    fn is_active(&self, state: &Rc<State>) -> bool {
        self.0.active.borrow().as_ref().is_some_and(|active| Rc::ptr_eq(active, state))
    }

    pub fn unavailable(&self, target: &RunTarget) -> bool {
        self.state(target).is_some_and(|state| state.failed.get())
    }

    pub fn has_pending(&self, target: &RunTarget) -> bool {
        self.state(target).is_some_and(|state| !state.pending.borrow().is_empty() || self.is_active(&state))
            || self.0.publications.borrow().iter().any(|held| held.target == *target && !held.entries.is_empty())
    }

    pub fn is_busy(&self) -> bool {
        self.0.pumping.borrow().is_some() || self.0.wake.borrow().is_some() || !self.0.publications.borrow().is_empty()
    }

    pub fn hold_for_publication(&self, target: &RunTarget, entries: Vec<Rc<RunEntry>>) -> HeldPublication {
        if self.0.stopped.get() {
            return HeldPublication(None);
        }
        let held = Rc::new(Held { target: target.clone(), entries });
        self.0.publications.borrow_mut().push(held.clone());
        HeldPublication(Some((self.clone(), held)))
    }

    /// Validates and copies only revisions that are not already queued or
    /// acknowledged.
    pub fn capture<'a>(&self, target: &RunTarget, entries: impl IntoIterator<Item = &'a Rc<RunEntry>>) -> Res<Vec<Rc<RunEntry>>> {
        let state = self.state(target);
        if state.as_ref().is_some_and(|state| state.blocked.get()) {
            return Ok(Vec::new());
        }
        entries
            .into_iter()
            .filter(|entry| entry.revision > state.as_ref().map_or(0, |state| state.known(entry.seq)))
            .map(|entry| {
                run_entry_schema().parse(&serde_json::to_value(&**entry).unwrap_or_default())?;
                Ok(entry.clone())
            })
            .collect()
    }

    pub fn enqueue(&self, target: &RunTarget, entries: Vec<Rc<RunEntry>>) {
        self.add(target, entries);
    }

    fn add(&self, target: &RunTarget, entries: Vec<Rc<RunEntry>>) -> Rc<State> {
        let state = self
            .0
            .states
            .borrow_mut()
            .entry(target.clone())
            .or_insert_with(|| {
                Rc::new(State {
                    target: target.clone(),
                    revisions: RefCell::default(),
                    pending: RefCell::default(),
                    ready: Cell::new(false),
                    failed: Cell::new(false),
                    blocked: Cell::new(false),
                    not_before: Cell::new(0),
                    waiters: RefCell::default(),
                })
            })
            .clone();
        if state.blocked.get() {
            return state;
        }
        let waiting = state.ready.get() && !state.pending.borrow().is_empty();
        for entry in entries {
            if entry.revision > state.known(entry.seq) {
                state.pending.borrow_mut().insert(entry.seq, entry);
            }
        }
        if self.0.stopped.get() {
            state.failed.set(true);
            return state;
        }
        state.ready.set(!state.pending.borrow().is_empty());
        if !state.body_text_only() {
            state.not_before.set(0);
        } else if !waiting {
            state.not_before.set(time::now_ms() + BODY_TEXT_DELAY_MS);
        }
        self.start();
        self.prune();
        state
    }

    fn start(&self) {
        if self.0.stopped.get() || self.0.pumping.borrow().is_some() {
            return;
        }
        let ready: Vec<_> = self.all().into_iter().filter(|state| state.ready.get()).collect();
        let Some(earliest) = ready.iter().map(|state| state.not_before.get()).min() else { return };
        self.0.wake.replace(None);
        if !ready.iter().any(|state| state.is_due()) {
            let this = self.clone();
            let timer = set_timeout((earliest - time::now_ms()).max(1) as u64, move || {
                this.0.wake.replace(None);
                this.start();
            });
            self.0.wake.replace(Some(timer));
            return;
        }
        let this = self.clone();
        // The first step of `drain` yields, so `pumping` is set before it runs.
        let pumping = Promise::start(async move {
            this.drain().await;
            this.0.pumping.replace(None);
            this.prune();
            this.start();
            Ok(())
        });
        self.0.pumping.replace(Some(pumping));
    }

    /// Stores everything known about a run. `false`: it is not in the journal.
    pub async fn flush(&self, target: &RunTarget, entries: Vec<Rc<RunEntry>>) -> bool {
        let state = self.add(target, entries);
        if self.0.stopped.get() || (state.pending.borrow().is_empty() && !self.is_active(&state)) {
            return !state.failed.get();
        }
        let waiter = Deferred::new();
        state.waiters.borrow_mut().push(waiter.clone());
        self.start();
        let ok = waiter.promise().await.unwrap_or(false);
        // A rejected terminal flush is visible as unavailable, not a copy of the
        // whole run retained forever. A later retry can capture the entries again.
        if !ok && !self.0.stopped.get() {
            state.pending.borrow_mut().clear();
            state.ready.set(false);
        }
        ok
    }

    async fn drain(&self) {
        // Yield between batches so queued body publications reach the transport
        // before another optional batch. This is not a display throttle.
        while !self.0.stopped.get() {
            tb_js::next_turn().await;
            if self.0.stopped.get() {
                break;
            }
            let ready: Vec<_> = self.all().into_iter().filter(|state| state.ready.get() && state.is_due()).collect();
            let Some(state) = ready.iter().find(|state| state.has_waiters()).or(ready.first()).cloned() else { break };
            let entries = batch(state.pending.borrow().values());
            self.0.active.replace(Some(state.clone()));
            self.0.active_entries.replace(entries.iter().map(|entry| (entry.seq, entry.revision)).collect());
            let written = (self.0.write)(state.request(&entries)).await;
            match written {
                Ok(()) => {
                    for entry in &entries {
                        state.revisions.borrow_mut().insert(entry.seq, entry.revision);
                        let mut pending = state.pending.borrow_mut();
                        if let Some(newer) = pending.shift_remove(&entry.seq)
                            && newer.revision > entry.revision
                        {
                            pending.insert(entry.seq, newer);
                        }
                    }
                    state.ready.set(!state.pending.borrow().is_empty());
                    if !state.ready.get() {
                        state.failed.set(false);
                        state.settle();
                    } else if state.body_text_only() {
                        state.not_before.set(time::now_ms() + BODY_TEXT_DELAY_MS);
                    }
                }
                Err(error) => {
                    // Retain failed revisions for the next ordinary update or
                    // terminal flush; do not spin or hide the answer when
                    // evidence storage is unavailable.
                    state.failed.set(true);
                    state.ready.set(false);
                    if matches!(error.message(), "run_limit" | "run_forbidden" | "invalid_request") {
                        state.blocked.set(true);
                        state.pending.borrow_mut().clear();
                    }
                    state.settle();
                }
            }
            self.0.active.replace(None);
            self.0.active_entries.borrow_mut().clear();
            // Round robin across conversations sharing this Bot worker.
            let mut states = self.0.states.borrow_mut();
            states.shift_remove(&state.target);
            states.insert(state.target.clone(), state);
        }
    }

    fn prune(&self) {
        let mut states = self.0.states.borrow_mut();
        let mut excess = states.len().saturating_sub(KNOWN_RUNS);
        let active = self.0.active.borrow().clone();
        states.retain(|_, state| {
            let idle = active.as_ref().is_none_or(|active| !Rc::ptr_eq(active, state))
                && state.pending.borrow().is_empty()
                && !state.ready.get()
                && !state.has_waiters();
            let dropped = excess > 0 && idle;
            excess -= usize::from(dropped);
            !dropped
        });
    }

    pub fn stop(&self) -> Promise<()> {
        if let Some(stopping) = &*self.0.stopping.borrow() {
            return stopping.clone();
        }
        let publications = std::mem::take(&mut *self.0.publications.borrow_mut());
        for held in publications {
            self.enqueue(&held.target, held.entries.clone());
        }
        self.0.stopped.set(true);
        self.0.wake.replace(None);
        let mut saved = Vec::new();
        for state in self.all() {
            let in_flight = if self.is_active(&state) { self.0.active_entries.borrow().clone() } else { Vec::new() };
            let mut pending: Vec<Rc<RunEntry>> = state.pending.borrow().values().cloned().collect();
            pending.retain(|entry| !in_flight.iter().any(|(seq, revision)| *seq == entry.seq && *revision >= entry.revision));
            while !pending.is_empty() {
                let entries = batch(&pending);
                pending.drain(..entries.len());
                // Start at once, before the transport's `disconnect` marks itself
                // stopped. A request joins the durable queue before it yields;
                // `disconnect` then waits for that queue and a replay keeps it.
                saved.push(Promise::start((self.0.write)(state.request(&entries))));
            }
            if !state.pending.borrow().is_empty() {
                state.failed.set(true);
            }
            state.settle();
        }
        let (this, pumping) = (self.clone(), self.0.pumping.borrow().clone());
        let stopping = Promise::start(async move {
            for work in pumping.into_iter().chain(saved) {
                let _ = work.await;
            }
            this.0.states.borrow_mut().clear();
            Ok(())
        });
        self.0.stopping.replace(Some(stopping.clone()));
        stopping
    }
}

/// The next entries of one request. An oversized entry goes alone.
fn batch<'a>(values: impl IntoIterator<Item = &'a Rc<RunEntry>>) -> Vec<Rc<RunEntry>> {
    let mut entries = Vec::new();
    let mut bytes = 0;
    for entry in values {
        let size = json::stringify(&serde_json::to_value(&**entry).unwrap_or_default()).len();
        if !entries.is_empty() && (entries.len() == BATCH_ENTRIES || bytes + size > BATCH_BYTES) {
            break;
        }
        entries.push(entry.clone());
        bytes += size;
    }
    entries
}
