//! `JSON.parse` / `JSON.stringify` with the same text the original writes.
use std::borrow::Cow;
use std::io;

use serde::{Deserialize, Serialize};
use serde_json::ser::{CompactFormatter, Formatter, PrettyFormatter, Serializer};
pub use serde_json::{Map, Number, Value, json};

use crate::error::{JsError, Res};
use crate::json_error;
use crate::object_order::order_value;

struct JsNumbers<F>(F);

macro_rules! forward {
    ($($name:ident($($arg:ident: $kind:ty),*)),* $(,)?) => {
        $(fn $name<W: ?Sized + io::Write>(&mut self, writer: &mut W, $($arg: $kind),*) -> io::Result<()> {
            self.0.$name(writer, $($arg),*)
        })*
    };
}

impl<F: Formatter> Formatter for JsNumbers<F> {
    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        if value.is_finite() { writer.write_all(number_text(value).as_bytes()) } else { writer.write_all(b"null") }
    }

    forward!(
        begin_array(),
        end_array(),
        begin_array_value(first: bool),
        end_array_value(),
        begin_object(),
        end_object(),
        begin_object_key(first: bool),
        end_object_key(),
        begin_object_value(),
        end_object_value(),
    );
}

/// `String(number)`
pub fn number_text(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    ryu_js::Buffer::new().format(value).to_owned()
}

/// `JSON.stringify(value)`
pub fn stringify<T: ?Sized + Serialize>(value: &T) -> String {
    let mut out = Vec::with_capacity(128);
    value.serialize(&mut Serializer::with_formatter(&mut out, JsNumbers(CompactFormatter))).expect("in-memory JSON");
    String::from_utf8(out).expect("JSON is UTF-8")
}

/// The JSON value of something of our own, which always has one.
pub fn to_value<T: ?Sized + Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("our own types have a JSON form")
}

/// `JSON.stringify(value, null, 2)`
pub fn stringify_pretty<T: ?Sized + Serialize>(value: &T) -> String {
    let mut out = Vec::with_capacity(256);
    value.serialize(&mut Serializer::with_formatter(&mut out, JsNumbers(PrettyFormatter::with_indent(b"  ")))).expect("in-memory JSON");
    String::from_utf8(out).expect("JSON is UTF-8")
}

/// `JSON.parse(text)`. JavaScript accepts escaped lone surrogates, which a
/// JavaScript CLI produces whenever it cuts text inside an emoji. They become
/// U+FFFD here because Rust text cannot hold them. The order of keys and the
/// text of an error are those of V8.
pub fn parse(text: &str) -> Res<Value> {
    let read = read(text).or_else(|error| replace_lone_surrogates(text).map_or(Err(error), |repaired| read(&repaired)));
    match read {
        Ok(mut value) => {
            order_value(&mut value);
            Ok(value)
        }
        Err(error) => Err(json_error::explain(text).map_or_else(|| error.into(), JsError::syntax)),
    }
}

/// Reading, copying and dropping a value need stack for every level. This is
/// far beyond real data and safe on a thread of 2 MiB.
const MAX_DEPTH: usize = 512;

fn read(text: &str) -> serde_json::Result<Value> {
    // The library stops at 128 levels, which a card of 64 nested boxes exceeds.
    serde_json::from_str(text).or_else(|error| {
        if !is_deep(text) {
            return Err(error);
        }
        let mut reader = serde_json::Deserializer::from_str(text);
        reader.disable_recursion_limit();
        let value = Value::deserialize(&mut reader)?;
        reader.end()?;
        Ok(value)
    })
}

/// Whether the text nests deeper than the library accepts, but not without
/// bounds.
fn is_deep(text: &str) -> bool {
    let (mut depth, mut deepest, mut in_string, mut escaped) = (0_usize, 0, false, false);
    for byte in text.bytes() {
        if in_string {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    (120..=MAX_DEPTH).contains(&deepest)
}

fn hex4(bytes: &[u8]) -> Option<u32> {
    let digits = std::str::from_utf8(bytes.get(..4)?).ok()?;
    digits.bytes().all(|b| b.is_ascii_hexdigit()).then(|| u32::from_str_radix(digits, 16).ok())?
}

fn replace_lone_surrogates(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let (mut i, mut changed) = (0, false);
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        if bytes.get(i + 1) == Some(&b'u')
            && let Some(unit) = hex4(&bytes[i + 2..])
        {
            let pair = (0xD800..0xDC00).contains(&unit)
                && bytes.get(i + 6..i + 8) == Some(b"\\u")
                && hex4(&bytes[i + 8..]).is_some_and(|low| (0xDC00..0xE000).contains(&low));
            if pair {
                out.extend_from_slice(&bytes[i..i + 12]);
                i += 12;
            } else if (0xD800..0xE000).contains(&unit) {
                out.extend_from_slice(b"\\ufffd");
                changed = true;
                i += 6;
            } else {
                out.extend_from_slice(&bytes[i..i + 6]);
                i += 6;
            }
            continue;
        }
        let end = (i + 2).min(bytes.len());
        out.extend_from_slice(&bytes[i..end]);
        i = end;
    }
    changed.then(|| String::from_utf8(out).ok()).flatten()
}

/// Property access that never fails, for data from engines and files.
pub trait ValueExt {
    /// `value?.key`; a JSON `null` stays visible as `Some(Null)`.
    fn prop(&self, key: &str) -> Option<&Value>;
    fn str_prop(&self, key: &str) -> Option<&str>;
    fn f64_prop(&self, key: &str) -> Option<f64>;
    fn i64_prop(&self, key: &str) -> Option<i64>;
    fn bool_prop(&self, key: &str) -> Option<bool>;
    fn arr_prop(&self, key: &str) -> Option<&Vec<Value>>;
    fn obj_prop(&self, key: &str) -> Option<&Map<String, Value>>;
    /// JavaScript truthiness.
    fn truthy(&self) -> bool;
}

/// `String(value)`; `None` is `undefined`.
pub fn to_text(value: Option<&Value>) -> Cow<'_, str> {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(value)) => value.to_string().into(),
        Some(Value::Number(number)) => number_text(number.as_f64().unwrap_or(f64::NAN)).into(),
        Some(Value::String(text)) => text.into(),
        Some(Value::Array(items)) => {
            let items = items.iter().map(|item| if item.is_null() { "".into() } else { to_text(Some(item)) });
            items.collect::<Vec<_>>().join(",").into()
        }
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// `Number.isSafeInteger`, returning the integer. Accepts `3.0`, as JS does.
pub fn safe_integer(value: &Value) -> Option<i64> {
    const MAX: i64 = (1 << 53) - 1;
    let integer = value.as_i64().or_else(|| {
        let float = value.as_f64()?;
        (float.fract() == 0.0 && float.abs() <= MAX as f64).then_some(float as i64)
    })?;
    (-MAX..=MAX).contains(&integer).then_some(integer)
}

impl ValueExt for Value {
    fn prop(&self, key: &str) -> Option<&Value> {
        self.as_object()?.get(key)
    }
    fn str_prop(&self, key: &str) -> Option<&str> {
        self.prop(key)?.as_str()
    }
    fn f64_prop(&self, key: &str) -> Option<f64> {
        self.prop(key)?.as_f64()
    }
    fn i64_prop(&self, key: &str) -> Option<i64> {
        safe_integer(self.prop(key)?)
    }
    fn bool_prop(&self, key: &str) -> Option<bool> {
        self.prop(key)?.as_bool()
    }
    fn arr_prop(&self, key: &str) -> Option<&Vec<Value>> {
        self.prop(key)?.as_array()
    }
    fn obj_prop(&self, key: &str) -> Option<&Map<String, Value>> {
        self.prop(key)?.as_object()
    }
    fn truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(value) => *value,
            Value::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
            Value::String(value) => !value.is_empty(),
            Value::Array(_) | Value::Object(_) => true,
        }
    }
}

/// `{ ...target, ...source }`: existing keys keep their position.
pub fn assign(target: &mut Map<String, Value>, source: &Map<String, Value>) {
    for (key, value) in source {
        target.insert(key.clone(), value.clone());
    }
}

/// Object literal. `"key" ?: option` leaves the key out for `None`, the way
/// `JSON.stringify` drops `undefined`; `..map` spreads an object.
#[macro_export]
macro_rules! obj {
    (@item $map:ident) => {};
    (@item $map:ident $key:literal ?: $value:expr, $($rest:tt)*) => {
        if let Some(value) = $value { $map.insert(($key).to_string(), $crate::json!(value)); }
        $crate::obj!(@item $map $($rest)*);
    };
    (@item $map:ident $key:literal ?: $value:expr) => { $crate::obj!(@item $map $key ?: $value,); };
    (@item $map:ident $key:literal : $value:expr, $($rest:tt)*) => {
        $map.insert(($key).to_string(), $crate::json!($value));
        $crate::obj!(@item $map $($rest)*);
    };
    (@item $map:ident $key:literal : $value:expr) => { $crate::obj!(@item $map $key : $value,); };
    (@item $map:ident .. $value:expr, $($rest:tt)*) => {
        $crate::json::assign(&mut $map, &$value);
        $crate::obj!(@item $map $($rest)*);
    };
    (@item $map:ident .. $value:expr) => { $crate::obj!(@item $map .. $value,); };
    ($($body:tt)*) => {{
        #[allow(unused_mut, reason = "an empty literal changes nothing")]
        let mut map = $crate::Map::new();
        $crate::obj!(@item map $($body)*);
        $crate::Value::Object(map)
    }};
}
