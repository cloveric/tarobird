//! Small cells for objects that many tasks hold at once.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::{EngineStreamEvent, EventSink};
use tb_js::timer::{self, Timer};
use tb_js::{Deferred, spawn};
use tokio::time::Instant;

/// A property that is read as a copy and written whole, so no borrow can
/// outlive one statement.
#[derive(Default)]
pub(crate) struct Field<T>(RefCell<T>);

impl<T: Clone> Field<T> {
    pub fn new(value: T) -> Self {
        Self(RefCell::new(value))
    }
    pub fn get(&self) -> T {
        self.0.borrow().clone()
    }
}

impl<T> Field<T> {
    pub fn set(&self, value: T) {
        // The old value may own something whose drop looks at this field.
        drop(self.0.replace(value));
    }
}

impl<T> Field<Option<T>> {
    pub fn is_some(&self) -> bool {
        self.0.borrow().is_some()
    }
    pub fn take(&self) -> Option<T> {
        self.0.take()
    }
    /// `this.field ??= value`
    pub fn fill(&self, value: T) {
        if !self.is_some() {
            self.set(Some(value));
        }
    }
}

impl Field<Option<String>> {
    pub fn is(&self, value: &str) -> bool {
        self.0.borrow().as_deref() == Some(value)
    }
}

/// `clearTimeout(this.timer)`, or the timer that replaces it.
#[derive(Default)]
pub(crate) struct TimerSlot(RefCell<Option<Timer>>);

impl TimerSlot {
    pub fn set(&self, timer: Timer) {
        drop(self.0.replace(Some(timer)));
    }
    pub fn clear(&self) {
        drop(self.0.take());
    }
}

/// A limit on how long nothing may happen. Progress only moves its end; the one
/// timer looks at that when it fires, so a long stream costs the same per event.
pub(crate) struct Watchdog {
    limit_ms: u64,
    due: Cell<Instant>,
    timer: TimerSlot,
    expired: Rc<dyn Fn()>,
}

impl Watchdog {
    pub fn start(limit_ms: u64, expired: impl Fn() + 'static) -> Rc<Self> {
        let due = Cell::new(Instant::now() + Duration::from_millis(limit_ms));
        let watchdog = Rc::new(Self { limit_ms, due, timer: TimerSlot::default(), expired: Rc::new(expired) });
        watchdog.wait(limit_ms);
        watchdog
    }

    pub fn restart(&self) {
        self.due.set(Instant::now() + Duration::from_millis(self.limit_ms));
    }

    fn wait(self: &Rc<Self>, ms: u64) {
        let watchdog = Rc::downgrade(self);
        self.timer.set(timer::set_timeout(ms, move || {
            let Some(watchdog) = watchdog.upgrade() else { return };
            let rest = watchdog.due.get().saturating_duration_since(Instant::now());
            if rest.is_zero() {
                (watchdog.expired)();
            } else {
                watchdog.wait(rest.as_millis() as u64 + 1);
            }
        }));
    }
}

#[derive(Default)]
struct Events {
    waiting: RefCell<VecDeque<EngineStreamEvent>>,
    delivering: Cell<bool>,
    idle: RefCell<Option<Deferred<()>>>,
}

/// `eventChain`: the events of one turn, delivered one after another. Event
/// rendering is best-effort; a failure neither stops the ones after it nor the
/// turn.
#[derive(Clone, Default)]
pub(crate) struct EventChain(Rc<Events>);

impl EventChain {
    pub fn push(&self, handler: &EventSink, event: EngineStreamEvent) {
        self.0.waiting.borrow_mut().push_back(event);
        if !self.0.delivering.replace(true) {
            self.deliver(handler);
        }
    }

    fn deliver(&self, handler: &EventSink) {
        loop {
            let event = self.0.waiting.borrow_mut().pop_front();
            let Some(event) = event else { break };
            let handled = handler(event);
            if !handled.is_settled() {
                let (chain, handler) = (self.clone(), handler.clone());
                return spawn(async move {
                    let _ = handled.await;
                    chain.deliver(&handler);
                });
            }
        }
        self.0.delivering.set(false);
        let idle = self.0.idle.take();
        if let Some(idle) = idle {
            idle.resolve(());
        }
    }

    /// Everything pushed so far has been handled.
    pub async fn idle(&self) {
        if self.0.delivering.get() {
            let idle = self.0.idle.borrow_mut().get_or_insert_default().promise();
            let _ = idle.await;
        }
    }
}
