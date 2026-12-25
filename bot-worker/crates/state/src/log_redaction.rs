use tb_js::{Map, Value, re};

use crate::secret_redaction::redact_secrets;

const MAX_METADATA_REDACTION_DEPTH: u32 = 20;

/// Scrubs strings and the values of secret-looking keys, at any depth.
pub fn redact_log_metadata(metadata: &Map<String, Value>) -> Map<String, Value> {
    redact_object(metadata, 0)
}

fn redact_object(object: &Map<String, Value>, depth: u32) -> Map<String, Value> {
    let secret = re!("(?:authorization|secret|access[_-]?token|tenant[_-]?access[_-]?token|app[_-]?access[_-]?token|api[_-]?key|apikey|token)", "i");
    object.iter().map(|(key, entry)| (key.clone(), if secret.test(key) { "[redacted]".into() } else { redact(entry, depth + 1) })).collect()
}

fn redact(value: &Value, depth: u32) -> Value {
    if depth > MAX_METADATA_REDACTION_DEPTH {
        return "[redacted]".into();
    }
    match value {
        Value::String(text) => redact_secrets(text).into(),
        Value::Array(entries) => entries.iter().map(|entry| redact(entry, depth + 1)).collect(),
        Value::Object(object) => redact_object(object, depth).into(),
        other => other.clone(),
    }
}
