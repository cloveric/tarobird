//! Promises on one thread.
use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use crate::context::Snapshot;
use crate::error::{JsError, Res};

struct State<T> {
    result: Option<Res<T>>,
    wakers: Vec<Waker>,
}

/// A promise that any number of callers can await. The work behind it runs
/// whether or not anyone is waiting, and dropping a clone never cancels it.
pub struct Promise<T>(Rc<RefCell<State<T>>>);

impl<T> Clone for Promise<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Clone + 'static> Promise<T> {
    /// `Promise.resolve(value)`
    pub fn resolved(value: T) -> Self {
        Self(Rc::new(RefCell::new(State { result: Some(Ok(value)), wakers: Vec::new() })))
    }

    /// `Promise.reject(error)`
    pub fn rejected(error: JsError) -> Self {
        Self(Rc::new(RefCell::new(State { result: Some(Err(error)), wakers: Vec::new() })))
    }

    /// Calls an async function: its synchronous part runs before this returns.
    pub fn start(work: impl Future<Output = Res<T>> + 'static) -> Self {
        let deferred = Deferred::new();
        let promise = deferred.promise();
        spawn(async move {
            deferred.settle(work.await);
        });
        promise
    }

    pub fn is_settled(&self) -> bool {
        self.0.borrow().result.is_some()
    }

    pub fn peek(&self) -> Option<Res<T>> {
        self.0.borrow().result.clone()
    }

    pub fn same(&self, other: &Promise<T>) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl<T: Clone> Future for Promise<T> {
    type Output = Res<T>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.0.borrow_mut();
        if let Some(result) = &state.result {
            return Poll::Ready(result.clone());
        }
        if !state.wakers.iter().any(|waker| waker.will_wake(cx.waker())) {
            state.wakers.push(cx.waker().clone());
        }
        Poll::Pending
    }
}

/// Work that would hold up everything else of the Bot, on a thread of its own.
/// A panic there is an error here.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Res<T> {
    tokio::task::spawn_blocking(work).await.map_err(|error| JsError::new(error.to_string()))
}

/// `Promise.withResolvers()`. Only the first settlement counts.
pub struct Deferred<T>(Promise<T>);

impl<T> Clone for Deferred<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Clone + 'static> Default for Deferred<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Clone + 'static> Deferred<T> {
    pub fn new() -> Self {
        Self(Promise(Rc::new(RefCell::new(State { result: None, wakers: Vec::new() }))))
    }

    pub fn promise(&self) -> Promise<T> {
        self.0.clone()
    }

    pub fn settle(&self, result: Res<T>) -> bool {
        let wakers = {
            let mut state = self.0.0.borrow_mut();
            if state.result.is_some() {
                return false;
            }
            state.result = Some(result);
            std::mem::take(&mut state.wakers)
        };
        wakers.into_iter().for_each(Waker::wake);
        true
    }

    pub fn resolve(&self, value: T) -> bool {
        self.settle(Ok(value))
    }

    pub fn reject(&self, error: JsError) -> bool {
        self.settle(Err(error))
    }

    pub fn is_settled(&self) -> bool {
        self.0.is_settled()
    }
}

/// `void work()`: runs the synchronous part now and the rest on the event
/// loop, with the caller's `AsyncLocal` values. The caller must not hold a `RefCell` borrow the work also needs.
pub fn spawn(work: impl Future<Output = ()> + 'static) {
    let mut work = Box::pin(Snapshot::current().bind(work));
    // The task polls again as soon as it is scheduled and registers its real
    // waker then, so nothing is lost by using a no-op waker for this step.
    if work.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending() {
        tokio::task::spawn_local(work);
    }
}

/// `setImmediate`: lets everything run that is already due. Several that wait
/// keep their order; `tokio::task::yield_now` would turn it round.
pub async fn next_turn() {
    let mut had_turn = false;
    std::future::poll_fn(|context| {
        if had_turn {
            return Poll::Ready(());
        }
        had_turn = true;
        context.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

/// `promise.catch(() => undefined)` for fire-and-forget work.
pub fn spawn_quiet<T: 'static>(work: impl Future<Output = Res<T>> + 'static) {
    spawn(async move {
        let _ = work.await;
    });
}

pub type LocalFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Runs async steps strictly one after another in call order, the way the
/// original chains `this.tail = this.tail.then(...)`. A failed step does not
/// stop the ones after it.
#[derive(Clone, Default)]
pub struct Chain(Rc<RefCell<Option<Promise<()>>>>);

impl Chain {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push<T: Clone + 'static>(&self, work: impl Future<Output = Res<T>> + 'static) -> Promise<T> {
        // The step is the end of the chain before its synchronous part runs: a
        // step that this part adds comes after it, not beside it.
        let (result, done) = (Deferred::new(), Deferred::new());
        let previous = self.0.borrow_mut().replace(done.promise());
        let promise = result.promise();
        spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            result.settle(work.await);
            done.resolve(());
        });
        promise
    }

    /// Resolves once everything pushed so far has finished.
    pub async fn idle(&self) {
        let tail = self.0.borrow().clone();
        if let Some(tail) = tail {
            let _ = tail.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_added_by_a_step_waits_for_it() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
            let (chain, log, gate) = (Chain::new(), Rc::new(RefCell::new(Vec::new())), Deferred::<()>::new());
            let note = |text: &'static str| {
                let log = log.clone();
                move || log.borrow_mut().push(text)
            };
            let (first, inner, last) = (note("first"), note("inner"), note("last"));
            let (nested, released) = (chain.clone(), gate.promise());
            let outer = chain.push(async move {
                nested.push(async move {
                    inner();
                    Ok(())
                });
                released.await?;
                first();
                Err::<(), _>(JsError::new("failed"))
            });
            chain.push(async move {
                last();
                Ok(())
            });
            next_turn().await;
            assert!(log.borrow().is_empty());
            gate.resolve(());
            assert_eq!(outer.await.unwrap_err().message(), "failed");
            chain.idle().await;
            assert_eq!(*log.borrow(), ["first", "inner", "last"]);
        });
    }
}
