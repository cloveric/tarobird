//! `src/client-protocol/fragments.ts`
use tb_js::hash::{Sha256Stream, from_base64};
use tb_js::json::ValueExt;
use tb_js::{JsError, Res, Value, bail, json, schema, time, z};

use crate::index::{MAX_FRAME_BYTES, MAX_TEXT_BYTES, id_schema};

pub const MAX_LOGICAL_FRAME_BYTES: usize = 32 * 1024 * 1024;
pub const FRAGMENT_CAPABILITY: &str = "fragments.v1";
pub const FRAGMENT_BYTES: usize = MAX_TEXT_BYTES / 4 * 3;

schema! {
    fn fragment_schema() = z::object([
        ("v", z::literal(1)),
        ("type", z::literal("frame.fragment")),
        ("id", id_schema()),
        ("index", z::number().int().nonnegative().int()),
        ("bytes", z::number().int().positive().int()),
        ("sha256", z::string().regex(r"^[a-f0-9]{64}$", "")),
        ("data", z::string().min(4).max(MAX_TEXT_BYTES as f64).regex(r"^[A-Za-z0-9+/]*={0,2}$", "")),
    ])
    .strict();
}

struct Transfer {
    id: String,
    bytes: usize,
    sha256: String,
    next: i64,
    received: usize,
    hash: Sha256Stream,
    text: String,
    /// The start of a character whose other bytes are still to come.
    cut: Vec<u8>,
    last: i64,
}

impl Transfer {
    /// `TextDecoder("utf-8", { fatal: true })`, fed piece by piece.
    fn decode(&mut self, bytes: &[u8], last: bool) -> Res {
        let joined;
        let bytes = if self.cut.is_empty() {
            bytes
        } else {
            joined = [&self.cut[..], bytes].concat();
            &joined
        };
        let (text, cut) = match std::str::from_utf8(bytes) {
            Ok(text) => (text, &[][..]),
            Err(error) if error.error_len().is_none() && !last => {
                let (valid, cut) = bytes.split_at(error.valid_up_to());
                (std::str::from_utf8(valid).unwrap_or(""), cut)
            }
            Err(_) => {
                return Err(JsError::type_error("The encoded data was not valid for encoding utf-8").with_code("ERR_ENCODING_INVALID_ENCODED_DATA"));
            }
        };
        self.text.push_str(text);
        self.cut = cut.to_vec();
        Ok(())
    }
}

/// One ordered transfer per socket, with heartbeat/control frames between parts.
/// No allocation depends on a sender's claimed total size. Only received bytes
/// are retained. A partial transfer never reaches message history or an engine.
pub struct FrameReader {
    pending: Option<Transfer>,
    now: Box<dyn Fn() -> i64>,
    budget: usize,
}

impl Default for FrameReader {
    fn default() -> Self {
        Self::with(time::now_ms, MAX_LOGICAL_FRAME_BYTES)
    }
}

impl FrameReader {
    /// A reader with its own clock and size limit.
    pub fn with(now: impl Fn() -> i64 + 'static, budget: usize) -> Self {
        Self { pending: None, now: Box::new(now), budget }
    }

    pub fn clear(&mut self) {
        self.pending = None;
    }

    pub fn has_pending_transfer(&self) -> bool {
        self.pending.is_some()
    }

    /// The complete message, or `None` while more parts are expected.
    pub fn read(&mut self, raw: &str) -> Res<Option<Value>> {
        let result = self.accept(raw);
        if result.is_err() {
            self.clear();
        }
        result
    }

    fn accept(&mut self, raw: &str) -> Res<Option<Value>> {
        if raw.len() > MAX_FRAME_BYTES {
            bail!("frame_too_large");
        }
        if self.pending.as_ref().is_some_and(|pending| (self.now)() - pending.last > 30_000) {
            bail!("fragment_timeout");
        }
        let value = json::parse(raw)?;
        if value.str_prop("type") != Some("frame.fragment") {
            let control = matches!(value.str_prop("type"), Some("ping" | "pong" | "error" | "notice"));
            if self.pending.is_some() && !control {
                bail!("fragment_interleaved_frame");
            }
            return Ok(Some(value));
        }
        let part = fragment_schema().parse(&value)?;
        let text = |key: &str| part.str_prop(key).unwrap_or("");
        let total = usize::try_from(part.i64_prop("bytes").unwrap_or(0)).unwrap_or(usize::MAX);
        let (index, data) = (part.i64_prop("index").unwrap_or(0), text("data"));
        if total > self.budget {
            bail!("logical_frame_too_large");
        }
        if self.pending.is_none() && (index != 0 || total <= MAX_TEXT_BYTES) {
            bail!("fragment_start_invalid");
        }
        let current = self.pending.get_or_insert_with(|| Transfer {
            id: text("id").to_owned(),
            bytes: total,
            sha256: text("sha256").to_owned(),
            next: 0,
            received: 0,
            hash: Sha256Stream::default(),
            text: String::new(),
            cut: Vec::new(),
            last: (self.now)(),
        });
        if current.id != text("id") || current.next != index || current.bytes != total || current.sha256 != text("sha256") {
            bail!("fragment_sequence_invalid");
        }
        // The decoder is more permissive than atob. The schema above already
        // rejects whitespace and non-base64 characters.
        if data.len() % 4 == 1 || data.ends_with('=') && !data.len().is_multiple_of(4) {
            bail!("fragment_base64_invalid");
        }
        let bytes = from_base64(data);
        if bytes.len() != FRAGMENT_BYTES.min(current.bytes - current.received) {
            bail!("fragment_size_invalid");
        }
        if current.received + bytes.len() > self.budget {
            bail!("logical_frame_too_large");
        }
        current.hash.update(&bytes);
        current.received += bytes.len();
        current.next += 1;
        current.last = (self.now)();
        let complete = current.received >= current.bytes;
        current.decode(&bytes, complete)?;
        if !complete {
            return Ok(None);
        }
        let Some(done) = self.pending.take() else { return Ok(None) };
        if done.hash.hex() != done.sha256 {
            bail!("fragment_hash_invalid");
        }
        // `TextDecoder` drops a byte order mark at the start.
        let result = json::parse(done.text.strip_prefix('\u{feff}').unwrap_or(&done.text))?;
        if result.str_prop("type") == Some("frame.fragment") {
            bail!("nested_fragment_invalid");
        }
        Ok(Some(result))
    }
}
