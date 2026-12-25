//! The text of `config.json` as JavaScript reads and writes it. The Hub and
//! the command line rewrite the same file, so settings this program does not
//! know must come out exactly as they would there.
use tb_js::json::{Number, parse, stringify_pretty};
use tb_js::object_order::{index_key, order_map};
use tb_js::{Map, Res, Value};

const MAX_SAFE: u64 = (1 << 53) - 1;

/// `JSON.parse(text)`. JavaScript reads a number beyond its range as infinity
/// and writes it back as `null`; it does not refuse the file.
pub(crate) fn parse_config(text: &str) -> Res<Value> {
    parse(text).or_else(|error| match without_infinite_numbers(text) {
        Some(text) => parse(&text),
        None => Err(error),
    })
}

fn without_infinite_numbers(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let (mut out, mut last, mut i) = (String::new(), 0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                while i < bytes.len() && matches!(bytes[i], b'+' | b'-' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    i += 1;
                }
                if text[start..i].parse::<f64>().is_ok_and(f64::is_infinite) {
                    out.push_str(&text[last..start]);
                    out.push_str("null");
                    last = i;
                }
            }
            _ => i += 1,
        }
    }
    (last > 0).then(|| out + &text[last..])
}

/// Whether JavaScript would hold exactly this value, in this order.
fn is_plain(value: &Value) -> bool {
    match value {
        Value::Number(number) => number.is_f64() || number.as_i64().is_some_and(|number| number.unsigned_abs() <= MAX_SAFE),
        Value::Array(items) => items.iter().all(is_plain),
        Value::Object(map) => map.iter().all(|(key, value)| index_key(key).is_none() && is_plain(value)),
        _ => true,
    }
}

/// The value as JavaScript holds it: every number a double, index keys first.
pub(crate) fn as_javascript(value: &Value) -> Value {
    match value {
        Value::Number(number) if !is_plain(value) => number.as_f64().and_then(Number::from_f64).map_or(Value::Null, Value::Number),
        Value::Array(items) => items.iter().map(as_javascript).collect(),
        Value::Object(map) => {
            let mut map = map.iter().map(|(key, value)| (key.clone(), as_javascript(value))).collect();
            order_map(&mut map);
            Value::Object(map)
        }
        other => other.clone(),
    }
}

/// `JSON.stringify(config, null, 2) + "\n"`
pub(crate) fn config_file_text(config: &Map<String, Value>) -> String {
    let plain = config.iter().all(|(key, value)| index_key(key).is_none() && is_plain(value));
    let mut text = if plain { stringify_pretty(config) } else { stringify_pretty(&as_javascript(&Value::Object(config.clone()))) };
    text.push('\n');
    text
}

/// `value === true`
pub(crate) fn is_true(value: Option<&Value>) -> bool {
    value == Some(&Value::Bool(true))
}

/// `typeof value === "string" && value.trim() ? value.trim() : undefined`
pub(crate) fn trimmed(value: Option<&Value>) -> Option<String> {
    value?.as_str().map(tb_js::string::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// `value ? value : undefined` for a text.
pub(crate) fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !text.is_empty())
}

/// `Number.isInteger(value) ? value : undefined`
pub(crate) fn integer(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| number.fract() == 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_numbers_beyond_the_range_like_javascript() {
        let value = parse_config(r#"{"a":1e400,"b":[-1e999,2],"c":"1e400 \" -1e400","d":1.0}"#).unwrap();
        assert_eq!(
            config_file_text(value.as_object().unwrap()),
            "{\n  \"a\": null,\n  \"b\": [\n    null,\n    2\n  ],\n  \"c\": \"1e400 \\\" -1e400\",\n  \"d\": 1\n}\n"
        );
        assert!(parse_config("{\"a\":1e400,").is_err());
        assert!(parse_config("{bad").is_err());
    }
}
