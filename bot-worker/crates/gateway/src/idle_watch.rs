//! `src/gateway/idle-watch.ts`
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tokio::task::JoinHandle;

struct Inner {
    ready: Box<dyn Fn() -> bool>,
    fire: Box<dyn Fn()>,
    interval: Duration,
    timer: RefCell<Option<JoinHandle<()>>>,
    armed: Cell<bool>,
    wanted: Cell<bool>,
}

/// Checks `ready` on a timer only while something is waiting for the worker to
/// go quiet (a requested restart or a drain). An idle worker with nothing
/// pending sets no timer.
#[derive(Clone)]
pub struct IdleWatch(Rc<Inner>);

impl IdleWatch {
    pub fn new(ready: impl Fn() -> bool + 'static, fire: impl Fn() + 'static) -> Self {
        Self::with_interval(ready, fire, 250)
    }

    pub fn with_interval(ready: impl Fn() -> bool + 'static, fire: impl Fn() + 'static, interval_ms: u64) -> Self {
        Self(Rc::new(Inner {
            ready: Box::new(ready),
            fire: Box::new(fire),
            interval: Duration::from_millis(interval_ms),
            timer: RefCell::new(None),
            armed: Cell::new(false),
            wanted: Cell::new(false),
        }))
    }

    fn sync(&self) {
        let mut timer = self.0.timer.borrow_mut();
        if !(self.0.armed.get() && self.0.wanted.get()) {
            if let Some(timer) = timer.take() {
                timer.abort();
            }
        } else if timer.is_none() {
            let inner = Rc::downgrade(&self.0);
            let interval = self.0.interval;
            *timer = Some(tokio::task::spawn_local(async move {
                loop {
                    tokio::time::sleep(interval).await;
                    let Some(inner) = inner.upgrade() else { return };
                    // `fire` may call `stop`, which aborts this task at its next await.
                    if (inner.ready)() {
                        (inner.fire)();
                    }
                }
            }));
        }
    }

    /// The worker has finished starting: `ready` can be asked from now on.
    pub fn arm(&self) {
        self.0.armed.set(true);
        self.sync();
    }

    /// Whether a restart or drain is pending.
    pub fn want(&self, value: bool) {
        self.0.wanted.set(value);
        self.sync();
    }

    pub fn stop(&self) {
        self.0.armed.set(false);
        self.sync();
    }

    pub fn polling(&self) -> bool {
        self.0.timer.borrow().is_some()
    }
}
