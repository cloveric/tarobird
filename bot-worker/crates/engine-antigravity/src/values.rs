//! Reading loosely shaped JSON the way the original does.
use tb_js::json::ValueExt;
use tb_js::string::{head16, trim};
use tb_js::{Value, number, time};

pub(crate) fn as_record(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| value.is_object())
}

/// `typeof value === "string" ? value.trim().slice(0, max) || undefined : undefined`
pub(crate) fn text_of(value: Option<&Value>, max: usize) -> Option<&str> {
    value.and_then(Value::as_str).map(trim).filter(|text| !text.is_empty()).map(|text| head16(text, max))
}

/// The first of several keys with text in it.
pub(crate) fn first_text<'a>(record: Option<&'a Value>, keys: &[&str], max: usize) -> Option<&'a str> {
    keys.iter().find_map(|key| text_of(record?.prop(key), max))
}

/// `record.a ?? record.b ?? …`
pub(crate) fn first_present<'a>(record: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|key| record.prop(key).filter(|value| !value.is_null()))
}

/// Milliseconds from a number or text; small numbers are seconds.
pub(crate) fn parse_timestamp(value: Option<&Value>) -> Option<f64> {
    let scaled = |value: f64| (value >= 0.0).then(|| if value < 1e12 { number::round(value * 1000.0) } else { number::round(value) });
    match value? {
        Value::Number(value) => value.as_f64().and_then(scaled),
        Value::String(text) if !trim(text).is_empty() => Some(number::from_text(text))
            .filter(|value| value.is_finite())
            .and_then(scaled)
            .or_else(|| time::parse(text).filter(|parsed| *parsed >= 0).map(|parsed| parsed as f64)),
        _ => None,
    }
}
