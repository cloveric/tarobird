//! Proof that two native replays of a session are the same conversation.
use tb_js::hash::Sha256Stream;
use tb_js::string::locale_compare;
use tb_js::{JsError, Res, Value, json, object_order};

const METADATA: [&str; 6] = ["available_commands_update", "current_mode_update", "config_option_update", "session_info_update", "usage_update", "notice"];

fn canonical(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        Value::Object(fields) => {
            let mut entries = object_order::entries(fields);
            entries.sort_by(|(a, _), (b, _)| locale_compare(a, b));
            object_order::sort(&mut entries);
            Value::Object(entries.into_iter().map(|(key, item)| (key.to_owned(), canonical(item))).collect())
        }
        other => other.clone(),
    }
}

/// Hash the ordered native replay, never display it or save a transcript copy.
pub struct AcpHistoryReplay {
    pub session_id: String,
    hash: Sha256Stream,
    bytes: usize,
    count: usize,
    overflow: bool,
    overflow_error: Box<dyn Fn() -> JsError>,
}

impl AcpHistoryReplay {
    pub fn new(session_id: impl Into<String>, overflow_error: impl Fn() -> JsError + 'static) -> Self {
        Self { session_id: session_id.into(), hash: Sha256Stream::default(), bytes: 0, count: 0, overflow: false, overflow_error: Box::new(overflow_error) }
    }

    /// Adds one `session/update`; updates that are not part of the
    /// conversation are left out.
    pub fn add(&mut self, update: &Value) {
        let kind = update.get("sessionUpdate").and_then(Value::as_str);
        if self.overflow || kind.is_some_and(|kind| METADATA.contains(&kind)) {
            return;
        }
        let text = json::stringify(&canonical(update));
        self.bytes += text.len();
        self.count += 1;
        if self.bytes > 8 * 1024 * 1024 || self.count > 20_000 {
            self.overflow = true;
            return;
        }
        self.hash.update(&text);
        self.hash.update("\n");
    }

    pub fn digest(self) -> Res<String> {
        if self.overflow { Err((self.overflow_error)()) } else { Ok(self.hash.hex()) }
    }
}
