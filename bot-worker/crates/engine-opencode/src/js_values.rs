//! What JavaScript makes of a value in the places where the original relies on
//! it: `??`, `Number(value)`, a property of `null`.
use tb_js::json::{ValueExt, to_text};
use tb_js::string::trim;
use tb_js::{JsError, Res, Value, number};

/// `a ?? b ?? c`
pub fn first<'a>(values: impl IntoIterator<Item = Option<&'a Value>>) -> Option<&'a Value> {
    values.into_iter().flatten().find(|value| !value.is_null())
}

/// `typeof value === "string" && value.trim() ? value.trim() : undefined`
pub fn non_empty_string(value: Option<&Value>) -> Option<&str> {
    value?.as_str().map(trim).filter(|text| !text.is_empty())
}

/// `value.key`, which fails for `null` and is `undefined` for other values
/// without such a property.
pub fn member<'a>(value: &'a Value, key: &str) -> Res<Option<&'a Value>> {
    if value.is_null() {
        return Err(JsError::type_error(format!("Cannot read properties of null (reading '{key}')")));
    }
    Ok(value.prop(key))
}

/// `value.replace(/\s+/g, " ").trim()`
pub fn one_line(text: &str) -> String {
    trim(&tb_js::re!(r"\s+").replace_all(text, " ")).to_owned()
}

/// `Number(value)`, `NaN` where the text is not a number.
pub fn number_of(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(value) => f64::from(u8::from(*value)),
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::Object(_) => f64::NAN,
        other => number::from_text(&to_text(Some(other))),
    }
}
