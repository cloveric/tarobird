use std::cell::RefCell;
use std::rc::Rc;

use indexmap::IndexMap;

/// A `Map<string, V>` that several parts of the worker share. Every method
/// hands out clones, so no borrow can outlive a call. Like a JavaScript map it
/// keeps insertion order, and setting a present key keeps its position.
pub struct SharedMap<V>(Rc<RefCell<IndexMap<String, V>>>);

impl<V> Clone for SharedMap<V> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<V> Default for SharedMap<V> {
    fn default() -> Self {
        Self(Rc::default())
    }
}

impl<V: Clone> SharedMap<V> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn get(&self, key: &str) -> Option<V> {
        self.0.borrow().get(key).cloned()
    }
    pub fn has(&self, key: &str) -> bool {
        self.0.borrow().contains_key(key)
    }
    pub fn set(&self, key: impl Into<String>, value: V) {
        let previous = self.0.borrow_mut().insert(key.into(), value);
        drop(previous);
    }
    /// `get` followed by `delete`.
    pub fn take(&self, key: &str) -> Option<V> {
        self.0.borrow_mut().shift_remove(key)
    }
    pub fn delete(&self, key: &str) -> bool {
        self.take(key).is_some()
    }
    pub fn len(&self) -> usize {
        self.0.borrow().len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }
    pub fn clear(&self) {
        let previous = std::mem::take(&mut *self.0.borrow_mut());
        drop(previous);
    }
    pub fn first_key(&self) -> Option<String> {
        self.0.borrow().keys().next().cloned()
    }
    pub fn keys(&self) -> Vec<String> {
        self.0.borrow().keys().cloned().collect()
    }
    /// The state at this moment; entries may be gone when they are visited.
    pub fn values(&self) -> Vec<V> {
        self.0.borrow().values().cloned().collect()
    }
    pub fn entries(&self) -> Vec<(String, V)> {
        self.0.borrow().iter().map(|(key, value)| (key.clone(), value.clone())).collect()
    }
}

impl<V> SharedMap<Rc<V>> {
    /// `if (map.get(key) === value) map.delete(key)`
    pub fn delete_if(&self, key: &str, value: &Rc<V>) -> bool {
        let same = self.0.borrow().get(key).is_some_and(|current| Rc::ptr_eq(current, value));
        same && self.delete(key)
    }
}
