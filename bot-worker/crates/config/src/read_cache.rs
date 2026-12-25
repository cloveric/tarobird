//! Answers of a program that take seconds to get. A read in progress is shared
//! by everyone who asks for the same thing.
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

use tb_js::Promise;

use crate::files::now_ms;

struct Entry<T> {
    key: String,
    expires: Cell<i64>,
    settled: Cell<bool>,
    result: RefCell<Option<Promise<T>>>,
}

pub(crate) struct ReadCache<T> {
    entries: RefCell<Vec<Rc<Entry<T>>>>,
    ttl_ms: i64,
    /// How long an answer without content stands.
    empty_ttl_ms: i64,
}

impl<T: Clone + 'static> ReadCache<T> {
    pub const fn new(ttl_ms: i64, empty_ttl_ms: i64) -> Self {
        Self { entries: RefCell::new(Vec::new()), ttl_ms, empty_ttl_ms }
    }

    /// `reread` skips a settled answer but still joins a read in progress.
    pub fn get<F: Future<Output = T> + 'static>(&self, key: String, reread: bool, is_empty: fn(&T) -> bool, read: impl FnOnce() -> F) -> Promise<T> {
        let current = self.entries.borrow().iter().position(|entry| entry.key == key);
        if let Some(entry) = current.map(|index| self.entries.borrow()[index].clone())
            && if reread { !entry.settled.get() } else { entry.expires.get() > now_ms() }
            && let Some(result) = entry.result.borrow().clone()
        {
            return result;
        }
        let entry = Rc::new(Entry { key, expires: Cell::new(now_ms() + self.ttl_ms), settled: Cell::new(false), result: RefCell::new(None) });
        let (reading, target, empty_ttl_ms) = (read(), Rc::downgrade(&entry), self.empty_ttl_ms);
        let result = Promise::start(async move {
            let found = reading.await;
            if let Some(entry) = target.upgrade() {
                entry.settled.set(true);
                if is_empty(&found) {
                    entry.expires.set(now_ms() + empty_ttl_ms);
                }
            }
            Ok(found)
        });
        *entry.result.borrow_mut() = Some(result.clone());
        let mut entries = self.entries.borrow_mut();
        match current {
            Some(index) => entries[index] = entry,
            None => {
                if entries.len() >= 16 {
                    entries.remove(0);
                }
                entries.push(entry);
            }
        }
        result
    }
}
