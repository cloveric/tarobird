//! The per-agent reports of Codex's collaboration tools, within the run
//! journal's per-output budget.
use tb_js::json::{ValueExt, stringify};
use tb_js::string::len16;
use tb_js::{Map, Value, json};

use tb_js::object_order::entries as js_entries;

/// Match the run journal's per-output character budget. This bounds the serialized
/// JSON, including escaped identities and metadata, rather than each raw message.
const OUTPUT_LIMIT: usize = 65536;
const AGENT_LIMIT: usize = 128;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoundedOutput {
    pub output: Option<String>,
    pub truncated: bool,
}

struct Part {
    id: String,
    value: Map<String, Value>,
    /// The key that takes the shortened text, and the whole text.
    text: Option<(&'static str, String)>,
}

fn json_length<T: ?Sized + serde::Serialize>(value: &T) -> usize {
    len16(&stringify(value))
}

/// UTF-16 units of one character inside a JSON string.
fn escaped_length(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        ch if (ch as u32) < 0x20 => 6,
        ch => ch.len_utf16(),
    }
}

/// A source prefix within the escaped JSON string budget, without splitting a
/// character. Same result as the original's binary search in one pass.
fn json_prefix(text: &str, budget: usize) -> &str {
    let mut used = 0;
    for (index, ch) in text.char_indices() {
        used += escaped_length(ch);
        if used > budget {
            return &text[..index];
        }
    }
    text
}

fn fallback(preview: &str) -> BoundedOutput {
    let frame = json_length(&json!({ "capture": "unrecognized_agent_states", "preview": "" }));
    let value = json!({ "capture": "unrecognized_agent_states", "preview": json_prefix(preview, OUTPUT_LIMIT - frame) });
    BoundedOutput { output: Some(stringify(&value)), truncated: true }
}

/// Preserve an in-budget native snapshot exactly. For oversized snapshots,
/// retain known status/message fields with fair message budgets; unknown shapes
/// stay explicitly marked raw previews, never invented agent reports. Identities
/// are never shortened. Entries whose identity/metadata cannot fit are omitted,
/// as are entries beyond the bounded 128-agent capture, and truncation is explicit.
pub fn bounded_codex_agent_states(value: Option<&Value>) -> BoundedOutput {
    let Some(value) = value.filter(|value| !value.is_null()) else { return BoundedOutput::default() };
    let original = match value {
        Value::String(text) => text.clone(),
        value => stringify(value),
    };
    if len16(&original) <= OUTPUT_LIMIT {
        return BoundedOutput { output: Some(original), truncated: false };
    }
    let Some(agents) = value.as_object() else { return fallback(&original) };

    let mut parts: Vec<Part> = Vec::new();
    let mut base_size = 2; // enclosing braces
    for (id, raw) in js_entries(agents) {
        if parts.len() >= AGENT_LIMIT {
            break;
        }
        let status = raw.str_prop("status").filter(|status| (1..=128).contains(&len16(status)));
        let message = raw.prop("message");
        let known = status.filter(|_| message.is_none_or(|message| message.is_null() || message.is_string()));
        let mut state = Map::new();
        let text = if let Some(status) = known {
            state.insert("status".to_owned(), json!(status));
            if let Some(message) = message {
                state.insert("message".to_owned(), if message.is_string() { json!("") } else { Value::Null });
            }
            message.and_then(Value::as_str).map(|message| ("message", message.to_owned()))
        } else {
            state.insert("capture".to_owned(), json!("unrecognized_agent_state"));
            state.insert("preview".to_owned(), json!(""));
            Some(("preview", stringify(raw)))
        };
        let size = json_length(id) + 1 + json_length(&state) + usize::from(!parts.is_empty());
        // Skipping an unrepresentable id lets later, ordinary ids remain visible.
        if base_size + size > OUTPUT_LIMIT {
            continue;
        }
        base_size += size;
        parts.push(Part { id: id.to_owned(), value: state, text });
    }
    if parts.is_empty() {
        return fallback(&original);
    }

    // Fill short reports first, then share the remaining space equally among
    // larger reports. Unknown previews participate in the same bounded budget.
    let mut texts: Vec<(usize, usize)> = parts.iter().enumerate().filter_map(|(index, part)| Some((index, json_length(&part.text.as_ref()?.1) - 2))).collect();
    texts.sort_by_key(|(_, size)| *size);
    let mut remaining = OUTPUT_LIMIT - base_size;
    let count = texts.len();
    for (position, (index, size)) in texts.into_iter().enumerate() {
        let budget = remaining / (count - position);
        let part = &mut parts[index];
        let Some((field, text)) = part.text.take() else { continue };
        let text = if size <= budget { text } else { json_prefix(&text, budget).to_owned() };
        remaining -= json_length(&text) - 2;
        part.value.insert(field.to_owned(), Value::String(text));
    }
    let states: Map<String, Value> = parts.into_iter().map(|part| (part.id, Value::Object(part.value))).collect();
    BoundedOutput { output: Some(stringify(&states)), truncated: true }
}
