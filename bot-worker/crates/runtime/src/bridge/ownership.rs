//! Which turn of this process drives which native session.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::Rc;

use tb_js::abort::unless_aborted;
use tb_js::timer::set_timeout;
use tb_js::{Deferred, Promise, Res, abort, time, warn};
use tb_state::file_mutex::WaitReason;
use tb_state::turn_lock::{BridgeTurnLockOptions, BridgeTurnLockWaitEvent, TURN_LOCK_WAIT_NOTIFY_AFTER_MS, resolve_bridge_turn_lock_path};

use super::EngineBridge;

/// One turn of this process driving native sessions. `released` settles once
/// the turn ended and its claims are removed, before its turn lock is released.
pub(super) struct TurnHold {
    pub scope_lock_id: String,
    locked_session_id: String,
    released: Deferred<()>,
    ended: Cell<bool>,
}

/// Shared by every surface of one engine.
#[derive(Default)]
pub(super) struct Shared {
    /// Native session -> the turn driving it in this process. Conversations
    /// bound to one session share it.
    session_turn_owners: RefCell<HashMap<String, Rc<TurnHold>>>,
    pub session_restarts: RefCell<HashMap<String, Promise<()>>>,
    side_session_readers: RefCell<HashMap<String, usize>>,
    history_mutations: RefCell<HashSet<String>>,
}

impl Shared {
    /// An ended turn never blocks or owns, even if a claim of it were left behind.
    pub fn turn_owner(&self, session_id: &str) -> Option<Rc<TurnHold>> {
        self.session_turn_owners.borrow().get(session_id).filter(|owner| !owner.ended.get()).cloned()
    }
    pub fn has_side_reader(&self, session_id: &str) -> bool {
        self.side_session_readers.borrow().contains_key(session_id)
    }
    pub fn is_mutating(&self, session_id: &str) -> bool {
        self.history_mutations.borrow().contains(session_id)
    }
    pub fn begin_mutation(&self, session_id: &str) {
        self.history_mutations.borrow_mut().insert(session_id.to_owned());
    }
    pub fn end_mutation(&self, session_id: &str) {
        self.history_mutations.borrow_mut().remove(session_id);
    }
}

/// Keeps the history of a session as it is while a side session reads it.
pub(super) struct SideReader(Rc<Shared>, String);

impl SideReader {
    pub fn new(shared: &Rc<Shared>, session_id: &str) -> Self {
        *shared.side_session_readers.borrow_mut().entry(session_id.to_owned()).or_default() += 1;
        Self(shared.clone(), session_id.to_owned())
    }
}

impl Drop for SideReader {
    fn drop(&mut self) {
        let mut readers = self.0.side_session_readers.borrow_mut();
        match readers.get_mut(&self.1) {
            Some(count) if *count > 1 => *count -= 1,
            _ => {
                readers.remove(&self.1);
            }
        }
    }
}

/// One turn's claim on the native sessions it drives. Claims are taken only
/// while the turn holds the session lock: Claude can confirm another native ID
/// mid-turn, and callbacks of tasks bound to the turn may run after it ends.
pub(super) struct Ownership {
    bridge: EngineBridge,
    scope_lock_id: String,
    current: RefCell<Option<Rc<TurnHold>>>,
    owned: RefCell<HashSet<String>>,
}

struct Held(Rc<Ownership>, Rc<TurnHold>);

impl Drop for Held {
    fn drop(&mut self) {
        let Self(ownership, turn) = self;
        *ownership.current.borrow_mut() = None;
        turn.ended.set(true);
        let owned = std::mem::take(&mut *ownership.owned.borrow_mut());
        ownership.bridge.shared().session_turn_owners.borrow_mut().retain(|id, owner| !(owned.contains(id) && Rc::ptr_eq(owner, turn)));
        turn.released.resolve(());
    }
}

impl Ownership {
    pub fn new(bridge: EngineBridge, scope_lock_id: &str) -> Rc<Self> {
        Rc::new(Self { bridge, scope_lock_id: scope_lock_id.to_owned(), current: RefCell::default(), owned: RefCell::default() })
    }

    pub fn own(&self, session_id: &str) {
        let Some(current) = self.current.borrow().clone() else { return };
        let shared = self.bridge.shared();
        if shared.turn_owner(session_id).is_some() {
            return;
        }
        shared.session_turn_owners.borrow_mut().insert(session_id.to_owned(), current);
        self.owned.borrow_mut().insert(session_id.to_owned());
    }

    pub async fn hold<T, Fut: Future<Output = Res<T>>>(self: Rc<Self>, session_id: String, task: impl FnOnce() -> Fut, wait: BridgeTurnLockOptions) -> Res<T> {
        let signal = wait.signal.clone();
        self.bridge.wait_for_session_turn(&session_id, &self.scope_lock_id, &wait).await?;
        while let Some(restart) = self.bridge.waiting_for_restart(&session_id) {
            unless_aborted(signal.as_ref(), restart).await?;
        }
        abort::check(signal.as_ref())?;
        let turn = Rc::new(TurnHold {
            scope_lock_id: self.scope_lock_id.clone(),
            locked_session_id: session_id.clone(),
            released: Deferred::new(),
            ended: Cell::new(false),
        });
        *self.current.borrow_mut() = Some(turn.clone());
        let _held = Held(self.clone(), turn);
        self.own(&session_id);
        task().await
    }
}

impl EngineBridge {
    pub(super) fn waiting_for_restart(&self, session_id: &str) -> Option<Promise<()>> {
        let own = self.shared().session_restarts.borrow().get(session_id).cloned();
        own.or_else(|| self.adapter().session_restart_pending(session_id))
    }

    /// The lock of `session_id` is not enough while another conversation's first
    /// turn, still under its provisional ID's lock, drives the native ID Claude
    /// confirmed. Run after that turn, as a shared session promises: wait for its
    /// release (no polling), abortably, with the usual lock-wait notice.
    async fn wait_for_session_turn(&self, session_id: &str, scope_lock_id: &str, options: &BridgeTurnLockOptions) -> Res {
        let other = || self.shared().turn_owner(session_id).filter(|owner| owner.scope_lock_id != scope_lock_id);
        let Some(first) = other() else { return Ok(()) };
        let started_at = time::now_ms();
        let latest = Rc::new(RefCell::new(first.clone()));
        let _timer = options.on_wait.clone().map(|on_wait| {
            let (session_id, latest) = (session_id.to_owned(), latest.clone());
            let after = options.wait_notify_after_ms.unwrap_or(TURN_LOCK_WAIT_NOTIFY_AFTER_MS).max(0) as u64;
            set_timeout(after, move || {
                let event = BridgeTurnLockWaitEvent {
                    session_id,
                    waited_ms: time::now_ms() - started_at,
                    reason: WaitReason::InProcessQueue,
                    lock_path: resolve_bridge_turn_lock_path(&latest.borrow().locked_session_id),
                };
                tb_js::spawn(async move {
                    if let Err(error) = on_wait(event).await {
                        warn!("Failed to notify session turn wait: {}", error.message());
                    }
                });
            })
        });
        let mut next = Some(first);
        while let Some(owner) = next {
            *latest.borrow_mut() = owner.clone();
            unless_aborted(options.signal.as_ref(), owner.released.promise()).await?;
            next = other();
        }
        abort::check(options.signal.as_ref())
    }
}
