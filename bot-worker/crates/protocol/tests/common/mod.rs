use tb_js::hash::sha256_hex;
use tb_js::json::{Value, parse};

/// Results recorded from the original by `bot-worker/vectors/protocol.ts`.
pub fn vectors() -> Value {
    parse(include_str!("../../../../vectors/protocol.json")).expect("vectors")
}

/// Undoes `pack` of the generator.
pub fn unpack(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(unpack).collect(),
        Value::Object(entries) => match entries.get("×").and_then(Value::as_array).map(Vec::as_slice) {
            Some([Value::String(unit), count, head, tail]) => {
                let body = unit.repeat(count.as_u64().unwrap() as usize);
                format!("{}{body}{}", head.as_str().unwrap(), tail.as_str().unwrap()).into()
            }
            Some([count]) => (0..count.as_u64().unwrap()).map(|index| format!("a{index}")).collect(),
            Some([item, count]) => vec![unpack(item); count.as_u64().unwrap() as usize].into(),
            _ => Value::Object(entries.iter().map(|(key, value)| (key.clone(), unpack(value))).collect()),
        },
        other => other.clone(),
    }
}

pub fn digest(text: &str) -> String {
    sha256_hex(text)[..10].to_owned()
}
