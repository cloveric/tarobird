//! `StringDecoder("utf8")`: text from a byte stream whose chunks may end in
//! the middle of a character.
use tb_js::JsError;
use tb_js::string::trim;

/// Node's own steps, so that broken input is cut at the same places too.
#[derive(Clone, Debug, Default)]
pub struct Utf8Decoder {
    /// The start of an unfinished character, at most three bytes.
    held: Vec<u8>,
    /// How many bytes its first one promises beyond `held`.
    missing: usize,
}

fn is_continuation(byte: u8) -> bool {
    byte & 0xc0 == 0x80
}

/// The length of the character that `byte` begins, 0 if it begins none.
fn character_length(byte: u8) -> usize {
    match byte {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 0,
    }
}

impl Utf8Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// `decoder.write(chunk)`: complete characters only; the start of an
    /// unfinished one waits for the next chunk.
    pub fn write(&mut self, chunk: &[u8]) -> String {
        let mut rest = chunk;
        let mut text = String::new();
        if self.missing > 0 {
            let continuation = rest.iter().take(self.missing).take_while(|byte| is_continuation(**byte)).count();
            let (more, after) = rest.split_at(continuation);
            self.held.extend_from_slice(more);
            // Another byte than a continuation ends the character early.
            self.missing = if after.is_empty() { self.missing - continuation } else { 0 };
            rest = after;
            if self.missing > 0 {
                return text;
            }
            text.push_str(&String::from_utf8_lossy(&std::mem::take(&mut self.held)));
        }
        let back = rest.iter().rev().take(4).position(|byte| !is_continuation(*byte)).map_or(0, |position| position + 1);
        if let Some(start) = rest.len().checked_sub(back).filter(|_| back > 0) {
            let length = rest.get(start).map_or(0, |byte| character_length(*byte));
            if length > back {
                self.held = rest.get(start..).unwrap_or_default().to_vec();
                self.missing = length - back;
                rest = rest.get(..start).unwrap_or_default();
            }
        }
        if text.is_empty() { String::from_utf8_lossy(rest).into_owned() } else { text + &String::from_utf8_lossy(rest) }
    }

    /// `decoder.end()`: an unfinished character becomes U+FFFD.
    pub fn end(&mut self) -> String {
        self.missing = 0;
        String::from_utf8_lossy(&std::mem::take(&mut self.held)).into_owned()
    }
}

/// The last characters of a diagnostic stream: `(tail + chunk).slice(-limit)`
/// in UTF-16 units, decoded across chunk borders.
#[derive(Clone, Debug)]
pub struct TextTail {
    text: String,
    limit: usize,
    decoder: Utf8Decoder,
}

impl TextTail {
    pub fn new(limit: usize) -> Self {
        Self { text: String::new(), limit, decoder: Utf8Decoder::new() }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        let text = self.decoder.write(chunk);
        self.push_str(&text);
    }

    pub fn push_str(&mut self, text: &str) {
        self.text.push_str(text);
        // A UTF-16 length never exceeds the byte length.
        if self.text.len() > self.limit {
            let start = self.text.len() - tb_js::string::tail16(&self.text, self.limit).len();
            self.text.drain(..start);
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The error with what `engine` wrote on stderr, unless it says that already.
    pub fn explain(&self, error: JsError, engine: &str) -> JsError {
        let stderr = trim(&self.text);
        if stderr.is_empty() || error.message().contains(stderr) {
            return error;
        }
        JsError::new(format!("{}\n\n{engine} stderr:\n{stderr}", error.message()))
    }

    pub fn clear(&mut self) {
        self.text.clear();
    }
}
