//! `EventEmitter`, for the few events a process and its streams have.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

type Entry<T> = (u64, Rc<dyn Fn(&T)>);

pub(crate) struct Listeners<T: 'static> {
    entries: Rc<RefCell<Vec<Entry<T>>>>,
    next: Cell<u64>,
}

impl<T: 'static> Default for Listeners<T> {
    fn default() -> Self {
        Self { entries: Rc::default(), next: Cell::new(0) }
    }
}

impl<T: 'static> Listeners<T> {
    pub(crate) fn add(&self, listener: impl Fn(&T) + 'static) -> Listener {
        let id = self.next.get();
        self.next.set(id + 1);
        self.entries.borrow_mut().push((id, Rc::new(listener)));
        let entries: Weak<dyn Remove> = Rc::<RefCell<Vec<Entry<T>>>>::downgrade(&self.entries);
        Listener { entries, id }
    }

    /// Calls the listeners present now; one removed meanwhile is still called,
    /// one added meanwhile is not, as in Node.
    pub(crate) fn emit(&self, value: &T) {
        let current: Vec<_> = self.entries.borrow().iter().map(|(_, listener)| listener.clone()).collect();
        for listener in current {
            listener(value);
        }
    }

    pub(crate) fn clear(&self) {
        let removed = std::mem::take(&mut *self.entries.borrow_mut());
        drop(removed);
    }
}

trait Remove {
    fn remove(&self, id: u64);
}

impl<T: 'static> Remove for RefCell<Vec<Entry<T>>> {
    fn remove(&self, id: u64) {
        let removed = {
            let mut entries = self.borrow_mut();
            entries.iter().position(|(entry, _)| *entry == id).map(|index| entries.remove(index))
        };
        drop(removed);
    }
}

/// A registered listener. Dropping this value changes nothing; `off` removes
/// the listener, `until_drop` ties it to a scope (the original's `finally`).
#[derive(Clone)]
pub struct Listener {
    entries: Weak<dyn Remove>,
    id: u64,
}

impl Listener {
    pub fn off(&self) {
        if let Some(entries) = self.entries.upgrade() {
            entries.remove(self.id);
        }
    }

    pub fn until_drop(self) -> ListenerScope {
        ListenerScope(self)
    }
}

/// Removes its listener when dropped.
#[must_use = "dropping the scope removes the listener"]
pub struct ListenerScope(Listener);

impl Drop for ListenerScope {
    fn drop(&mut self) {
        self.0.off();
    }
}
