//! The values of a submitted form.
use std::borrow::Cow;
use std::collections::VecDeque;

use tb_js::json::parse;
use tb_js::string::trim;
use tb_js::{Map, Value};

/// An object, or the text of one.
pub(super) fn action_value(value: &Value) -> Option<Map<String, Value>> {
    match value {
        Value::Object(object) => Some(object.clone()),
        Value::String(text) => match parse(text) {
            Ok(Value::Object(object)) => Some(object),
            _ => None,
        },
        _ => None,
    }
}

/// Text that is not blank, trimmed.
pub(super) fn string_value(value: Option<&Value>) -> Option<&str> {
    value?.as_str().map(trim).filter(|text| !text.is_empty())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct FormInspection {
    pub value: Map<String, Value>,
    pub source: Option<String>,
    pub candidate_paths: Vec<String>,
}

fn normalize_core_form_value(raw: Option<&Value>) -> Option<Map<String, Value>> {
    let mut parsed = action_value(raw?)?;
    // Some callback adapters retain the form name as one extra object layer.
    // Accepting both shapes is harmless for our two known forms and avoids
    // another client-specific dead submit.
    for form_name in ["askq_form", "lark_config_form"] {
        if let Some(Value::Object(nested)) = parsed.get_mut(form_name) {
            return Some(std::mem::take(nested));
        }
    }
    Some(parsed)
}

fn entries(value: &Value) -> Vec<(Cow<'_, str>, &Value)> {
    match value {
        Value::Object(object) => object.iter().map(|(key, value)| (key.as_str().into(), value)).collect(),
        Value::Array(items) => items.iter().enumerate().map(|(index, value)| (index.to_string().into(), value)).collect(),
        _ => Vec::new(),
    }
}

/// Locates `form_value` without assuming where the client put it. The walk is
/// deliberately bounded and never records values; diagnostics only expose
/// structural paths and form field names.
pub(super) fn inspect_core_card_action_form_value(action: &Value) -> FormInspection {
    let mut candidates: Vec<(String, Map<String, Value>)> = Vec::new();
    let mut add_candidate = |path: String, raw: Option<&Value>| {
        if let Some(parsed) = normalize_core_form_value(raw)
            && !candidates.iter().any(|(known, _)| *known == path)
        {
            candidates.push((path, parsed));
        }
    };
    add_candidate("action.form_value".to_owned(), action.get("form_value"));
    add_candidate("action.formValue".to_owned(), action.get("formValue"));

    // `raw` is `{ event: { action }, action }`: two of the at most 128 nodes
    // are visited before the action, which is then visited once.
    let mut queue: VecDeque<(&Value, String, usize)> = VecDeque::from([(action, "raw.action".to_owned(), 1)]);
    let mut visited = 2;
    while visited < 128
        && let Some((current, current_path, depth)) = queue.pop_front()
    {
        visited += 1;
        for (key, value) in entries(current) {
            let path = format!("{current_path}.{key}");
            if key == "form_value" || key == "formValue" {
                add_candidate(path, Some(value));
            } else if depth < 6 && (value.is_object() || value.is_array()) {
                queue.push_back((value, path, depth + 1));
            }
        }
    }

    let candidate_paths = candidates.iter().map(|(path, _)| path.clone()).collect();
    let chosen = candidates.iter().position(|(_, value)| !value.is_empty()).unwrap_or(0);
    let selected = (chosen < candidates.len()).then(|| candidates.swap_remove(chosen));
    let (source, value) = selected.map_or((None, Map::new()), |(path, value)| (Some(path), value));
    FormInspection { value, source, candidate_paths }
}
