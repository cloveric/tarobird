//! Framer for already decoded subprocess stdout. Lengths are UTF-16 code
//! units, matching the limits used by the Codex and Claude adapters.
use tb_js::string::len16;

/// Feed it the text of a [`crate::Utf8Decoder`]. The unfinished line stays
/// here; its size and whether it looks like a protocol message are cheap to
/// ask after every chunk.
pub struct StdoutLineBuffer {
    pending: String,
    length: usize,
    structured: bool,
    matches_structured_prefix: Box<dyn Fn(&str) -> bool>,
}

impl StdoutLineBuffer {
    pub fn new(matches_structured_prefix: impl Fn(&str) -> bool + 'static) -> Self {
        Self { pending: String::new(), length: 0, structured: false, matches_structured_prefix: Box::new(matches_structured_prefix) }
    }

    /// UTF-16 units of the unfinished line.
    pub fn pending_length(&self) -> usize {
        self.length
    }

    /// The complete lines, without their LF. A CR stays, empty lines too.
    pub fn push(&mut self, chunk: &str) -> Vec<String> {
        let mut lines = Vec::new();
        let mut rest = chunk;
        while let Some((line, after)) = rest.split_once('\n') {
            rest = after;
            if self.length > 0 {
                self.append(line);
                lines.push(self.take_pending());
            } else {
                lines.push(line.to_owned());
            }
        }
        self.append(rest);
        lines
    }

    pub fn has_structured_prefix(&mut self) -> bool {
        // These protocol patterns only match a fixed prefix. Once matched, more
        // text on the same line cannot change the result.
        self.structured = self.structured || (self.matches_structured_prefix)(&self.pending);
        self.structured
    }

    pub fn take_pending(&mut self) -> String {
        let line = std::mem::take(&mut self.pending);
        self.clear();
        line
    }

    pub fn clear(&mut self) {
        self.pending = String::new();
        self.length = 0;
        self.structured = false;
    }

    fn append(&mut self, text: &str) {
        self.pending.push_str(text);
        self.length += len16(text);
    }
}
