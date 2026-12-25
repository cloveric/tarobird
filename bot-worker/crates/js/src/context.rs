//! `AsyncLocalStorage`. Everything a piece of work starts keeps the values that
//! were set when it was started: `spawn` and `Promise::start` capture them.
use std::any::Any;
use std::cell::RefCell;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::AtomicU8;
use std::task::{Context, Poll};

struct Entry {
    /// Address of the `AsyncLocal` this value belongs to.
    key: usize,
    value: Rc<dyn Any>,
    outer: Snapshot,
}

/// All values set at one moment (`AsyncLocalStorage.snapshot()`).
#[derive(Clone, Default)]
pub struct Snapshot(Option<Rc<Entry>>);

thread_local!(static CURRENT: RefCell<Snapshot> = RefCell::default());

/// Puts the previous values back, also when the work panics.
struct Restore(Snapshot);

impl Drop for Restore {
    fn drop(&mut self) {
        CURRENT.replace(std::mem::take(&mut self.0));
    }
}

impl Snapshot {
    pub fn current() -> Self {
        CURRENT.with_borrow(Clone::clone)
    }

    /// Calls `work` with these values.
    pub fn run<R>(&self, work: impl FnOnce() -> R) -> R {
        let _restore = Restore(CURRENT.replace(self.clone()));
        work()
    }

    /// These values without the one of `key`, which a new one hides for good.
    /// Work that starts its successor inside its own scope would otherwise keep
    /// the values of everything that ran before it.
    fn without(&self, key: usize) -> Self {
        let Some(entry) = &self.0 else { return Self(None) };
        if entry.key == key {
            return entry.outer.clone();
        }
        let outer = entry.outer.without(key);
        Self(Some(Rc::new(Entry { key: entry.key, value: entry.value.clone(), outer })))
    }

    /// Runs a future with these values, whoever polls it.
    pub fn bind<F: Future>(&self, work: F) -> Bound<F> {
        Bound { values: self.clone(), work: Box::pin(work) }
    }
}

pub struct Bound<F> {
    values: Snapshot,
    work: Pin<Box<F>>,
}

impl<F: Future> Future for Bound<F> {
    type Output = F::Output;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = &mut *self;
        let (values, work) = (&this.values, &mut this.work);
        values.run(|| work.as_mut().poll(cx))
    }
}

/// One `new AsyncLocalStorage<T>()`; declare it as a `static`.
pub struct AsyncLocal<T> {
    /// Gives every static an address of its own.
    _identity: AtomicU8,
    _type: PhantomData<fn() -> T>,
}

impl<T: 'static> Default for AsyncLocal<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: 'static> AsyncLocal<T> {
    pub const fn new() -> Self {
        Self { _identity: AtomicU8::new(0), _type: PhantomData }
    }

    fn key(&'static self) -> usize {
        std::ptr::from_ref(self).addr()
    }

    fn set(&'static self, value: T) -> Snapshot {
        Snapshot(Some(Rc::new(Entry { key: self.key(), value: Rc::new(value), outer: Snapshot::current().without(self.key()) })))
    }

    /// `getStore()`
    pub fn get(&'static self) -> Option<Rc<T>> {
        let mut entry = Snapshot::current().0;
        while let Some(current) = entry {
            if current.key == self.key() {
                return current.value.clone().downcast().ok();
            }
            entry = current.outer.0.clone();
        }
        None
    }

    /// `run(value, work)` for work that is not async.
    pub fn run<R>(&'static self, value: T, work: impl FnOnce() -> R) -> R {
        self.set(value).run(work)
    }

    /// `run(value, async () => …)`
    pub fn scope<F: Future>(&'static self, value: T, work: F) -> Bound<F> {
        self.set(value).bind(work)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Deferred, Promise, spawn};

    static NAME: AsyncLocal<&'static str> = AsyncLocal::new();
    static NUMBER: AsyncLocal<u32> = AsyncLocal::new();

    fn seen() -> (Option<&'static str>, Option<u32>) {
        (NAME.get().map(|name| *name), NUMBER.get().map(|number| *number))
    }

    #[test]
    fn follows_the_work_and_nothing_else() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
            let gate: Deferred<()> = Deferred::new();
            let log: Rc<RefCell<Vec<_>>> = Rc::default();
            let note = |label: &'static str| {
                let log = log.clone();
                move || log.borrow_mut().push((label, seen()))
            };
            let started = |name: &'static str| {
                let (gate, before, detached) = (gate.promise(), note("before"), note("detached"));
                NAME.scope(name, async move {
                    before();
                    let waiting = gate.clone();
                    // Not awaited by the scope, and still inside it.
                    spawn(async move {
                        let _ = waiting.await;
                        detached();
                    });
                    let inner = NUMBER.scope(1, Promise::start(async { Ok(seen()) }));
                    assert_eq!(inner.await.unwrap(), (Some(name), None), "started before the inner scope");
                    assert_eq!(NUMBER.scope(2, async { seen() }).await, (Some(name), Some(2)));
                    let _ = gate.await;
                    seen()
                })
            };
            let (first, second) = (started("first"), started("second"));
            let release = async {
                crate::promise::next_turn().await;
                assert_eq!(seen(), (None, None));
                gate.resolve(());
            };
            let (first, second, ()) = tokio::join!(first, second, release);
            assert_eq!((first, second), ((Some("first"), None), (Some("second"), None)));
            crate::promise::next_turn().await;
            assert_eq!(seen(), (None, None));
            let log = log.borrow();
            let names: Vec<_> = log.iter().map(|(label, (name, _))| (*label, name.unwrap())).collect();
            assert_eq!(names, [("before", "first"), ("before", "second"), ("detached", "first"), ("detached", "second")]);
        });
    }

    #[test]
    fn a_snapshot_can_be_used_later() {
        let snapshot = NAME.run("outer", || NUMBER.run(7, Snapshot::current));
        assert_eq!(seen(), (None, None));
        NAME.run("other", || {
            assert_eq!(snapshot.run(seen), (Some("outer"), Some(7)));
            assert_eq!(seen(), (Some("other"), None));
        });
        assert!(std::panic::catch_unwind(|| NAME.run("panics", || panic!("expected"))).is_err());
        assert_eq!(seen(), (None, None));
    }

    #[test]
    fn a_new_value_lets_go_of_the_one_it_hides() {
        static HELD: AsyncLocal<Rc<()>> = AsyncLocal::new();
        let first = Rc::new(());
        let later = HELD.run(first.clone(), || NAME.run("name", || HELD.run(Rc::default(), Snapshot::current)));
        assert_eq!(Rc::strong_count(&first), 1);
        later.run(|| assert!(HELD.get().is_some_and(|held| !Rc::ptr_eq(&*held, &first)) && seen() == (Some("name"), None)));
    }
}
