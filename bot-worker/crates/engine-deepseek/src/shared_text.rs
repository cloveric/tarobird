//! Text that only grows, shared by everyone who looks at it.
//!
//! The original hands the whole reply so far to every listener with each delta
//! and compares prefixes. JavaScript strings make that cheap to pass on, but a
//! copy here would cost the length of the reply for every delta. A view is a
//! length into one shared buffer, so growing and passing on cost only the
//! delta, and two views of the same buffer are prefixes of each other.
use std::cell::{Ref, RefCell};
use std::rc::Rc;

#[derive(Clone, Default)]
pub struct SharedText {
    buffer: Rc<RefCell<String>>,
    /// Bytes of the buffer that belong to this view.
    len: usize,
}

impl SharedText {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        Self { len: text.len(), buffer: Rc::new(RefCell::new(text)) }
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Length in bytes.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Never hold the result across a callback that may append.
    pub fn text(&self) -> Ref<'_, str> {
        Ref::map(self.buffer.borrow(), |buffer| &buffer[..self.len])
    }

    pub fn append(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        // Another view already grew past this one: this text goes its own way.
        if self.buffer.borrow().len() != self.len {
            let own = self.text().to_owned();
            *self = Self::new(own);
        }
        self.buffer.borrow_mut().push_str(delta);
        self.len += delta.len();
    }

    /// The part of this text after `shown`, or `None` when `shown` is not a
    /// prefix. Constant time apart from the new part when both share a buffer.
    pub fn after(&self, shown: &SharedText) -> Option<String> {
        if Rc::ptr_eq(&self.buffer, &shown.buffer) {
            return (shown.len <= self.len).then(|| self.buffer.borrow()[shown.len..self.len].to_owned());
        }
        self.text().strip_prefix(&*shown.text()).map(str::to_owned)
    }

    pub fn starts_with(&self, prefix: &SharedText) -> bool {
        if Rc::ptr_eq(&self.buffer, &prefix.buffer) {
            return prefix.len <= self.len;
        }
        self.text().starts_with(&*prefix.text())
    }
}

impl std::fmt::Debug for SharedText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&*self.text(), f)
    }
}

impl PartialEq for SharedText {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.starts_with(other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_share_one_buffer_until_they_part() {
        let mut full = SharedText::new("one");
        let shown = full.clone();
        full.append(" two");
        assert_eq!((&*shown.text(), &*full.text()), ("one", "one two"));
        assert!(Rc::ptr_eq(&shown.buffer, &full.buffer));
        assert_eq!(full.after(&shown).as_deref(), Some(" two"));
        assert_eq!(shown.after(&full), None);
        assert!(full.starts_with(&shown) && !shown.starts_with(&full));

        let mut other = shown.clone();
        other.append(" three");
        assert_eq!((&*other.text(), &*full.text()), ("one three", "one two"));
        assert_eq!(other.after(&full), None);
        assert_eq!(SharedText::new("one two").after(&shown).as_deref(), Some(" two"));
        assert_eq!(SharedText::new("one two"), full);
    }
}
