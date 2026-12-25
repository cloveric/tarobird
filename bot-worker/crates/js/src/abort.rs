//! `AbortController` / `AbortSignal`.
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};
use std::time::Duration;

use tokio::sync::Notify;

use crate::error::{JsError, Res};

type Listener = Box<dyn FnOnce(&JsError)>;

struct Inner {
    aborted: Cell<bool>,
    reason: RefCell<Option<JsError>>,
    listeners: RefCell<Vec<(u64, Listener)>>,
    next: Cell<u64>,
    notify: Notify,
    /// Keeps the subscriptions of `any` alive as long as the derived signal.
    parents: RefCell<Vec<ListenerGuard>>,
    keeper: RefCell<Weak<Keeper>>,
}

/// Nobody but the code that listens may have a combined signal or a timeout,
/// and what it holds is only the listener. As in JavaScript, such a signal
/// lives while it has listeners and something can still abort it: whatever can
/// owns the keeper, and the keeper owns the signal while there are listeners.
#[derive(Default)]
struct Keeper(RefCell<Option<AbortSignal>>);

impl Inner {
    /// Nobody listens any more.
    fn release(&self) {
        let keeper = self.keeper.borrow().upgrade();
        drop(keeper.and_then(|keeper| keeper.0.take()));
    }
}

#[derive(Clone)]
pub struct AbortSignal(Rc<Inner>);

#[derive(Clone)]
pub struct AbortController {
    signal: AbortSignal,
}

/// Removes its listener when dropped, like `removeEventListener` in a
/// `finally` block. Call `forget` to keep it until the signal is gone.
#[must_use = "dropping the guard removes the listener"]
pub struct ListenerGuard {
    signal: Weak<Inner>,
    id: u64,
}

impl ListenerGuard {
    pub fn forget(mut self) {
        self.signal = Weak::new();
    }
}

impl Drop for ListenerGuard {
    fn drop(&mut self) {
        if let Some(inner) = self.signal.upgrade() {
            // The listener may own values whose drop touches this signal.
            let removed = {
                let mut listeners = inner.listeners.borrow_mut();
                listeners.iter().position(|(id, _)| *id == self.id).map(|index| listeners.remove(index))
            };
            drop(removed);
            if inner.listeners.borrow().is_empty() {
                inner.release();
            }
        }
    }
}

impl Default for AbortController {
    fn default() -> Self {
        Self::new()
    }
}

impl AbortController {
    pub fn new() -> Self {
        Self {
            signal: AbortSignal(Rc::new(Inner {
                aborted: Cell::new(false),
                reason: RefCell::new(None),
                listeners: RefCell::default(),
                next: Cell::new(0),
                notify: Notify::new(),
                parents: RefCell::default(),
                keeper: RefCell::default(),
            })),
        }
    }

    pub fn signal(&self) -> AbortSignal {
        self.signal.clone()
    }

    pub fn abort(&self) {
        self.abort_with(JsError::aborted());
    }

    pub fn abort_with(&self, reason: JsError) {
        let inner = &self.signal.0;
        if inner.aborted.replace(true) {
            return;
        }
        *inner.reason.borrow_mut() = Some(reason.clone());
        // One at a time: a listener may remove a later one, as in JavaScript.
        loop {
            let next = {
                let mut listeners = inner.listeners.borrow_mut();
                if listeners.is_empty() { None } else { Some(listeners.remove(0)) }
            };
            let Some((_, listener)) = next else { break };
            listener(&reason);
        }
        inner.release();
        inner.notify.notify_waiters();
    }
}

impl AbortSignal {
    pub fn is_aborted(&self) -> bool {
        self.0.aborted.get()
    }

    pub fn reason(&self) -> Option<JsError> {
        self.0.reason.borrow().clone()
    }

    pub fn throw_if_aborted(&self) -> Res {
        match self.reason() {
            Some(reason) if self.is_aborted() => Err(reason),
            _ => Ok(()),
        }
    }

    pub fn same(&self, other: &AbortSignal) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// `addEventListener("abort", listener, { once: true })`. Not called when
    /// the signal is already aborted, exactly like the DOM.
    pub fn on_abort(&self, listener: impl FnOnce(&JsError) + 'static) -> ListenerGuard {
        let id = self.0.next.get();
        self.0.next.set(id + 1);
        if !self.is_aborted() {
            self.0.listeners.borrow_mut().push((id, Box::new(listener)));
            if let Some(keeper) = self.0.keeper.borrow().upgrade() {
                *keeper.0.borrow_mut() = Some(self.clone());
            }
        }
        ListenerGuard { signal: Rc::downgrade(&self.0), id }
    }

    /// Resolves with the reason once aborted, immediately if it already is.
    pub async fn cancelled(&self) -> JsError {
        loop {
            let notified = self.0.notify.notified();
            if self.is_aborted() {
                return self.reason().unwrap_or_else(JsError::aborted);
            }
            notified.await;
        }
    }

    /// Settles with the abort reason if the signal aborts before `work` does.
    pub async fn race<T>(&self, work: impl Future<Output = Res<T>>) -> Res<T> {
        self.throw_if_aborted()?;
        tokio::select! {
            biased;
            result = work => result,
            reason = self.cancelled() => Err(reason),
        }
    }

    /// Aborts this signal from what owns the result, for as long as somebody
    /// has the signal or listens to it.
    fn aborter(&self) -> impl Fn(JsError) + Clone + 'static {
        let (target, keeper) = (Rc::downgrade(&self.0), Rc::new(Keeper::default()));
        *self.0.keeper.borrow_mut() = Rc::downgrade(&keeper);
        move |reason| {
            let _ = &keeper;
            if let Some(inner) = target.upgrade() {
                AbortController { signal: AbortSignal(inner) }.abort_with(reason);
            }
        }
    }

    /// `AbortSignal.any(signals)`
    pub fn any(signals: impl IntoIterator<Item = AbortSignal>) -> AbortSignal {
        let derived = AbortController::new().signal();
        let abort = derived.aborter();
        for signal in signals {
            if let Some(reason) = signal.is_aborted().then(|| signal.reason()).flatten() {
                abort(reason);
                break;
            }
            let abort = abort.clone();
            let guard = signal.on_abort(move |reason| abort(reason.clone()));
            derived.0.parents.borrow_mut().push(guard);
        }
        derived
    }

    /// `AbortSignal.timeout(ms)`
    pub fn timeout(ms: u64) -> AbortSignal {
        let signal = AbortController::new().signal();
        let abort = signal.aborter();
        tokio::task::spawn_local(async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            abort(JsError::class(&["TimeoutError"], "The operation was aborted due to timeout"));
        });
        signal
    }
}

/// The work, unless there is a signal and it comes first.
pub async fn unless_aborted<T>(signal: Option<&AbortSignal>, work: impl Future<Output = Res<T>>) -> Res<T> {
    match signal {
        Some(signal) => signal.race(work).await,
        None => work.await,
    }
}

/// `signal?.throwIfAborted()`
pub fn check(signal: Option<&AbortSignal>) -> Res {
    signal.map_or(Ok(()), AbortSignal::throw_if_aborted)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A listener that notes the message of the reason, and its notes.
    fn note() -> (impl FnOnce(&JsError) + 'static, Rc<RefCell<Vec<String>>>) {
        let notes = Rc::new(RefCell::new(Vec::new()));
        let seen = notes.clone();
        (move |reason: &JsError| seen.borrow_mut().push(reason.message().to_owned()), notes)
    }

    #[test]
    fn a_combined_signal_reaches_who_listens_after_its_last_owner_is_gone() {
        let (turn, life) = (AbortController::new(), AbortController::new());
        let (listener, notes) = note();
        let guard = AbortSignal::any([AbortSignal::any([turn.signal()]), life.signal()]).on_abort(listener);
        assert!(notes.borrow().is_empty());
        turn.abort_with(JsError::new("stopped"));
        assert_eq!(*notes.borrow(), ["stopped"]);
        life.abort();
        assert_eq!(notes.borrow().len(), 1);
        drop(guard);
        assert!(life.signal.0.listeners.borrow().is_empty());
    }

    #[test]
    fn a_combined_signal_goes_with_its_listeners_or_its_sources() {
        let turn = AbortController::new();
        let sources = || turn.signal.0.listeners.borrow().len();
        let (listener, notes) = note();
        let guard = AbortSignal::any([AbortSignal::any([turn.signal()])]).on_abort(listener);
        assert_eq!((sources(), Rc::strong_count(&notes)), (1, 2));
        drop(guard);
        assert_eq!((sources(), Rc::strong_count(&notes)), (0, 1));

        let owned = AbortSignal::any([turn.signal()]);
        let (listener, notes) = note();
        drop(owned.on_abort(listener));
        assert_eq!((sources(), Rc::strong_count(&notes)), (1, 1));
        drop(owned);
        assert_eq!(sources(), 0);

        // The listener stays, but nobody can abort the signal any more.
        let (listener, notes) = note();
        AbortSignal::any([turn.signal()]).on_abort(listener).forget();
        assert_eq!(Rc::strong_count(&notes), 2);
        drop(turn);
        assert_eq!(Rc::strong_count(&notes), 1);
    }

    #[test]
    fn a_timeout_that_only_a_combined_signal_knows_still_ends_it() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
            let combined = AbortSignal::any([AbortController::new().signal(), AbortSignal::timeout(5)]);
            assert_eq!(combined.cancelled().await.name(), "TimeoutError");
            let (sender, name) = tokio::sync::oneshot::channel();
            let timeout = AbortSignal::timeout(5);
            timeout.on_abort(move |reason| drop(sender.send(reason.name().to_owned()))).forget();
            let left = Rc::downgrade(&timeout.0);
            drop(timeout);
            assert_eq!(name.await.unwrap(), "TimeoutError");
            assert_eq!(left.strong_count(), 0);
        });
    }
}
