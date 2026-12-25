//! Strict LF framing over a byte stream; a trailing CR is stripped.
use std::rc::Rc;

use tb_js::{JsError, Res};

use crate::text_decoder::Utf8Decoder;

/// Splits an engine's output into records and refuses one that is larger than
/// `max_frame_bytes` (UTF-8). Empty records are skipped.
#[derive(Clone)]
pub struct BoundedJsonlDecoder {
    decoder: Utf8Decoder,
    pending: String,
    max_frame_bytes: usize,
    overflow_error: Rc<dyn Fn() -> JsError>,
}

impl BoundedJsonlDecoder {
    pub fn new(max_frame_bytes: usize, overflow_error: impl Fn() -> JsError + 'static) -> Self {
        Self { decoder: Utf8Decoder::new(), pending: String::new(), max_frame_bytes, overflow_error: Rc::new(overflow_error) }
    }

    /// The records completed by `chunk`; the overflow error hides the ones
    /// before it.
    pub fn push(&mut self, chunk: &[u8]) -> Res<Vec<String>> {
        let (records, result) = self.records(chunk);
        result.map(|()| records)
    }

    /// The records completed by `chunk`, and the overflow error of the record
    /// after them, for callers that must handle the good ones first.
    pub fn records(&mut self, chunk: &[u8]) -> (Vec<String>, Res) {
        let text = self.decoder.write(chunk);
        self.text_records(&text)
    }

    fn text_records(&mut self, text: &str) -> (Vec<String>, Res) {
        let mut records = Vec::new();
        let mut rest = text;
        while let Some((line, after)) = rest.split_once('\n') {
            rest = after;
            if let Err(error) = self.append(line) {
                return (records, Err(error));
            }
            let mut line = std::mem::take(&mut self.pending);
            if line.ends_with('\r') {
                line.pop();
            }
            if !line.is_empty() {
                records.push(line);
            }
        }
        let result = self.append(rest);
        (records, result)
    }

    /// Flush a final unterminated record at end of stream.
    pub fn end(&mut self) -> Res<Vec<String>> {
        let tail = self.decoder.end();
        self.append(&tail)?;
        let mut rest = std::mem::take(&mut self.pending);
        if rest.is_empty() {
            return Ok(Vec::new());
        }
        if rest.ends_with('\r') {
            rest.pop();
        }
        // The original also returns the empty record of a lone CR here.
        Ok(vec![rest])
    }

    fn append(&mut self, text: &str) -> Res {
        if text.is_empty() {
            return Ok(());
        }
        if self.pending.len() + text.len() > self.max_frame_bytes {
            self.pending = String::new();
            return Err((self.overflow_error)());
        }
        self.pending.push_str(text);
        Ok(())
    }
}
