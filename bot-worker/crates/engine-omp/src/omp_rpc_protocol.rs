//! `src/codex/omp-rpc-protocol.ts`
//!
//! Wire protocol for `omp --mode rpc` / `omp --mode rpc-ui` (can1357/oh-my-pi).
//! Supports protocol versions 1 and 2, including v2 lossless `rpc_chunk` framing,
//! per-prompt `prompt_result` + `session_settled` lifecycle, three queues
//! (steer / follow_up / aside `btw`), subagent subscriptions, and `rpc-ui`.
//!
//! Frames stay JSON values: a frame is read once and its fields are taken
//! where they are needed. The original's frame types name the fields.
use tb_js::json::{self, ValueExt, number_text, stringify};
use tb_js::string::trim;
use tb_js::{JsError, Res, Value};

pub const OMP_SUPPORTED_PROTOCOL_VERSIONS: [u8; 2] = [1, 2];
pub const OMP_DEFAULT_MAX_FRAME_BYTES: usize = 1024 * 1024;
pub const OMP_DEFAULT_MAX_REASSEMBLED_BYTES: usize = 64 * 1024 * 1024;

pub const OMP_PROTOCOL_VERSION_ERROR: &str = "OmpProtocolVersionError";
pub const OMP_FRAME_ERROR: &str = "OmpFrameError";

pub fn omp_protocol_version_error(message: impl Into<String>, advertised_version: Option<Value>) -> JsError {
    let error = JsError::class(&[OMP_PROTOCOL_VERSION_ERROR], message).with("supportedVersions", OMP_SUPPORTED_PROTOCOL_VERSIONS.map(Value::from).to_vec());
    match advertised_version {
        Some(version) => error.with("advertisedVersion", version),
        None => error,
    }
}

pub fn omp_frame_error(message: impl Into<String>) -> JsError {
    JsError::class(&[OMP_FRAME_ERROR], message)
}

/// Presentation and cancellation notifications have no response frame.
pub fn omp_extension_ui_needs_response(method: &str) -> bool {
    !["cancel", "notify", "setStatus", "setWidget", "setTitle", "set_editor_text", "open_url"].contains(&method)
}

/// `Number.isInteger(value) ? value : undefined`
fn integer(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|value| value.is_finite() && value.fract() == 0.0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OmpProtocolSelection {
    pub target_version: u8,
    pub needs_negotiation: bool,
    pub max_frame_bytes: usize,
    pub max_reassembled_frame_bytes: f64,
}

/// Validate the startup `ready` frame and select the protocol version to use.
/// Refuses unsupported versions explicitly — never silently downgrades.
pub fn select_omp_protocol_version(ready: &Value) -> Res<OmpProtocolSelection> {
    let version = ready.prop("protocolVersion");
    let advertised: Vec<Value> = match ready.arr_prop("supportedProtocolVersions").filter(|versions| !versions.is_empty()) {
        Some(versions) => versions.iter().filter(|version| integer(Some(version)).is_some()).cloned().collect(),
        None => version.filter(|version| integer(Some(version)).is_some()).cloned().into_iter().collect(),
    };
    let offers = |wanted: f64| advertised.iter().any(|version| version.as_f64() == Some(wanted));
    if !offers(1.0) && !offers(2.0) {
        let shown = if advertised.is_empty() { version.map(stringify) } else { Some(stringify(&advertised)) };
        return Err(omp_protocol_version_error(
            format!(
                "Unsupported omp RPC protocol version (advertised: {}; TaroBird supports v1 and v2). Update TaroBird or omp.",
                shown.as_deref().unwrap_or("undefined")
            ),
            version.cloned(),
        ));
    }
    let target_version = if offers(2.0) { 2 } else { 1 };
    Ok(OmpProtocolSelection {
        target_version,
        needs_negotiation: target_version == 2 && version.and_then(Value::as_f64) != Some(2.0),
        max_frame_bytes: physical_frame_limit(ready),
        max_reassembled_frame_bytes: ready
            .f64_prop("maxReassembledFrameBytes")
            .filter(|limit| *limit > 0.0)
            .unwrap_or(OMP_DEFAULT_MAX_REASSEMBLED_BYTES as f64),
    })
}

fn physical_frame_limit(ready: &Value) -> usize {
    ready
        .prop("maxFrameBytes")
        .and_then(json::safe_integer)
        .filter(|limit| *limit > 1)
        .map_or(OMP_DEFAULT_MAX_FRAME_BYTES, |limit| usize::try_from(limit).unwrap_or(usize::MAX).min(OMP_DEFAULT_MAX_REASSEMBLED_BYTES))
}

struct ActiveChunk {
    chunk_id: String,
    count: f64,
    byte_length: f64,
    next_index: f64,
    received: Vec<u8>,
}

/// Strict LF-delimited JSONL + protocol v2 `rpc_chunk` frame decoder.
/// Bounds physical records and rejects interrupted or incomplete chunk sequences.
pub struct OmpFrameDecoder {
    /// The unfinished line.
    line: Vec<u8>,
    max_frame_bytes: usize,
    saw_ready: bool,
    active_chunk: Option<ActiveChunk>,
    max_reassembled_bytes: f64,
}

impl Default for OmpFrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl OmpFrameDecoder {
    pub fn new() -> Self {
        Self {
            line: Vec::new(),
            max_frame_bytes: OMP_DEFAULT_MAX_FRAME_BYTES,
            saw_ready: false,
            active_chunk: None,
            max_reassembled_bytes: OMP_DEFAULT_MAX_REASSEMBLED_BYTES as f64,
        }
    }

    pub fn set_max_reassembled_bytes(&mut self, limit: f64) {
        if limit.is_finite() && limit > 0.0 {
            self.max_reassembled_bytes = limit;
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Res<Vec<Value>> {
        let mut frames = Vec::new();
        let mut rest = chunk;
        // LF cannot occur within a multibyte UTF-8 sequence. Count the physical
        // bytes, including LF, before decoding the complete line just once.
        while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
            frames.extend(self.finish_line(&rest[..end], 1)?);
            rest = &rest[end + 1..];
        }
        if !rest.is_empty() {
            self.check_line_size(rest.len())?;
            self.line.extend_from_slice(rest);
        }
        Ok(frames)
    }

    pub fn end(&mut self) -> Res<Vec<Value>> {
        let trailing = if self.line.is_empty() { None } else { self.finish_line(&[], 0)? };
        if let Some(sequence) = self.active_chunk.take() {
            return Err(omp_frame_error(format!(
                "Incomplete omp rpc_chunk sequence at EOF ({} of {} parts)",
                number_text(sequence.next_index),
                number_text(sequence.count)
            )));
        }
        Ok(trailing.into_iter().collect())
    }

    fn check_line_size(&mut self, added_bytes: usize) -> Res {
        if self.line.len() + added_bytes <= self.max_frame_bytes {
            return Ok(());
        }
        self.line = Vec::new();
        self.active_chunk = None;
        Err(omp_frame_error(format!("omp physical RPC frame exceeds {} bytes", self.max_frame_bytes)))
    }

    fn finish_line(&mut self, tail: &[u8], delimiter_bytes: usize) -> Res<Option<Value>> {
        self.check_line_size(tail.len() + delimiter_bytes)?;
        if self.line.is_empty() {
            return self.decode_line(tail);
        }
        let mut line = std::mem::take(&mut self.line);
        line.extend_from_slice(tail);
        self.decode_line(&line)
    }

    fn decode_line(&mut self, line: &[u8]) -> Res<Option<Value>> {
        let Ok(frame) = json::parse(trim(&String::from_utf8_lossy(line))) else { return Ok(None) };
        let Some(kind) = frame.str_prop("type") else { return Ok(None) };
        if kind == "rpc_chunk" {
            return self.consume_chunk(&frame);
        }
        if let Some(interrupted) = self.active_chunk.take() {
            return Err(omp_frame_error(format!("Interrupted omp rpc_chunk sequence {} by {kind}", interrupted.chunk_id)));
        }
        if kind == "ready" && !self.saw_ready {
            self.saw_ready = true;
            self.max_frame_bytes = physical_frame_limit(&frame);
        }
        Ok(Some(frame))
    }

    fn consume_chunk(&mut self, chunk: &Value) -> Res<Option<Value>> {
        let header = (|| {
            Some((
                chunk.str_prop("chunkId").filter(|id| !id.is_empty())?,
                integer(chunk.prop("index"))?,
                integer(chunk.prop("count")).filter(|count| *count >= 1.0)?,
                integer(chunk.prop("byteLength")).filter(|length| *length >= 0.0)?,
                chunk.str_prop("data")?,
            ))
        })();
        let Some((chunk_id, index, count, byte_length, data)) = header else {
            self.active_chunk = None;
            return Err(omp_frame_error("Malformed omp rpc_chunk header"));
        };
        if byte_length > self.max_reassembled_bytes {
            self.active_chunk = None;
            return Err(omp_frame_error(format!(
                "omp rpc_chunk byteLength {} exceeds maxReassembledFrameBytes {}",
                number_text(byte_length),
                number_text(self.max_reassembled_bytes)
            )));
        }
        let mut state = match self.active_chunk.take() {
            Some(state) => state,
            None if index != 0.0 => {
                return Err(omp_frame_error(format!("Unexpected omp rpc_chunk start index {} for {chunk_id}", number_text(index))));
            }
            None => ActiveChunk { chunk_id: chunk_id.to_owned(), count, byte_length, next_index: 0.0, received: Vec::new() },
        };
        if chunk_id != state.chunk_id || index != state.next_index || count != state.count || byte_length != state.byte_length {
            return Err(omp_frame_error(format!("Interleaved or mismatched omp rpc_chunk {chunk_id} at index {}", number_text(index))));
        }
        state.received.extend_from_slice(&tb_js::hash::from_base64(data));
        state.next_index += 1.0;
        let received = state.received.len() as f64;
        if received > state.byte_length {
            return Err(omp_frame_error(format!("omp rpc_chunk {} exceeded declared byteLength", state.chunk_id)));
        }
        if state.next_index < state.count {
            self.active_chunk = Some(state);
            return Ok(None);
        }
        if received != state.byte_length {
            return Err(omp_frame_error(format!(
                "omp rpc_chunk {} byteLength mismatch ({} != {})",
                state.chunk_id,
                number_text(received),
                number_text(state.byte_length)
            )));
        }
        let text = std::str::from_utf8(&state.received)
            .map_err(|_| JsError::type_error("The encoded data was not valid for encoding utf-8").with_code("ERR_ENCODING_INVALID_ENCODED_DATA"))?;
        let assembled = json::parse(text.strip_prefix('\u{feff}').unwrap_or(text))?;
        if assembled.str_prop("type").is_none() {
            return Err(omp_frame_error(format!("Reassembled omp rpc_chunk {} is not a valid frame", state.chunk_id)));
        }
        Ok(Some(assembled))
    }
}

pub fn encode_omp_record(record: &Value) -> String {
    let mut line = stringify(record);
    line.push('\n');
    line
}
