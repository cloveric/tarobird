//! Compares what this crate makes of an input with what the TypeScript made of
//! it (`bot-worker/vectors/omp.ts`).
#![allow(dead_code, reason = "every test file uses a part of it")]
use tb_engine_api::errors;
use tb_engine_kit::error_classification::classify_failure;
use tb_js::json::ValueExt;
use tb_js::{JsError, Value, json, obj};

pub fn recorded() -> Value {
    json::parse(include_str!("../../../../vectors/omp.json")).unwrap()
}

pub fn error_json(error: &JsError) -> Value {
    let usage = errors::failed_turn_usage(error).map(|usage| serde_json::to_value(usage).unwrap());
    obj! { "name": error.name(), "message": error.message(), "category": classify_failure(error).as_str(), "code" ?: error.code(), "usage" ?: usage }
}

pub fn without_times(text: &str) -> String {
    tb_js::re!(r#""touchedAt": \d{12,}"#, "g").replace_all(text, "\"touchedAt\": 0")
}

/// The first difference; the order of keys is not one.
fn difference(at: &str, expected: &Value, got: &Value) -> Option<String> {
    let report = || Some(format!("{at}: expected {expected}, got {got}"));
    match (expected, got) {
        (Value::Object(left), Value::Object(right)) => {
            if let Some(extra) = right.keys().find(|key| !left.contains_key(*key)) {
                return Some(format!("{at}: extra {extra} = {}", right[extra]));
            }
            left.iter().find_map(|(key, value)| match right.get(key) {
                Some(other) => difference(&format!("{at}.{key}"), value, other),
                // Whoever receives a text only asks whether `delta` is true.
                None if key == "delta" && value == false && expected["type"] == "assistant_text" => None,
                None => Some(format!("{at}: missing {key} = {value}")),
            })
        }
        (Value::Array(left), Value::Array(right)) => {
            let first = left.iter().zip(right).enumerate().find_map(|(index, (left, right))| difference(&format!("{at}[{index}]"), left, right));
            if left.len() == right.len() { first } else { first.or_else(report) }
        }
        (Value::Number(left), Value::Number(right)) if left.as_f64() == right.as_f64() => None,
        _ if expected == got => None,
        _ => report(),
    }
}

#[derive(Default)]
pub struct Check {
    failures: Vec<String>,
    count: usize,
}

impl Check {
    pub fn same(&mut self, at: impl std::fmt::Display, expected: Option<&Value>, got: Value) {
        self.count += 1;
        if let Some(difference) = difference(&at.to_string(), expected.unwrap_or(&Value::Null), &got) {
            self.failures.push(difference.chars().take(900).collect());
        }
    }

    pub fn done(self) {
        assert!(self.count > 0);
        let shown = self.failures.iter().take(40).cloned().collect::<Vec<_>>().join("\n");
        assert!(self.failures.is_empty(), "{} of {} differ:\n{shown}", self.failures.len(), self.count);
    }
}

pub fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value.arr_prop(key).unwrap_or_else(|| panic!("no list {key}"))
}
