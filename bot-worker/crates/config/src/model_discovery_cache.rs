//! `src/runtime/model-discovery-cache.ts`
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;

use tb_js::{Deferred, Promise, Res};

use crate::files::now_ms;

struct State<T> {
    /// The oldest answer comes first.
    answers: Vec<(String, i64, T)>,
    pending: HashMap<String, Promise<T>>,
}

/// Pi and OMP share a short cache for settled native discovery responses. Reads
/// in progress have their own lifetime so cache pressure cannot launch twice
/// for the same key.
pub struct ModelDiscoveryCache<T>(Rc<RefCell<State<T>>>);

impl<T> Clone for ModelDiscoveryCache<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Clone + 'static> Default for ModelDiscoveryCache<T> {
    fn default() -> Self {
        Self(Rc::new(RefCell::new(State { answers: Vec::new(), pending: HashMap::new() })))
    }
}

impl<T: Clone + 'static> ModelDiscoveryCache<T> {
    pub fn get<F: Future<Output = Res<T>> + 'static>(&self, key: &str, reread: bool, read: impl FnOnce() -> F) -> Promise<T> {
        let reading: Deferred<T> = Deferred::new();
        {
            let mut state = self.0.borrow_mut();
            if let Some(running) = state.pending.get(key) {
                return running.clone();
            }
            let cached = state.answers.iter().find(|(known, expires, _)| known == key && *expires > now_ms());
            if let Some((.., value)) = cached.filter(|_| !reread) {
                return Promise::resolved(value.clone());
            }
            state.pending.insert(key.to_owned(), reading.promise());
        }
        let (work, cache, key, pending) = (read(), self.clone(), key.to_owned(), reading.promise());
        tb_js::promise::spawn(async move {
            let result = work.await;
            {
                let mut state = cache.0.borrow_mut();
                if state.pending.get(&key).is_some_and(|current| current.same(&reading.promise())) {
                    state.pending.remove(&key);
                    if let Ok(value) = &result {
                        state.answers.retain(|(known, ..)| *known != key);
                        if state.answers.len() >= 16 {
                            state.answers.remove(0);
                        }
                        state.answers.push((key, now_ms() + 1000, value.clone()));
                    }
                }
            }
            reading.settle(result);
        });
        pending
    }

    pub fn clear(&self) {
        let mut state = self.0.borrow_mut();
        state.answers.clear();
        state.pending.clear();
    }
}
