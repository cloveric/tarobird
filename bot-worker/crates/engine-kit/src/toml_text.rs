//! TOML files as the JavaScript values `smol-toml` makes of them.
use tb_js::{JsError, Map, Res, Value, bail, json};
use toml::value::{Datetime, Offset};

const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// `parse(text)`. A date in place of a table is an object without own keys,
/// exactly what the original sees; inside an array it is its JSON text.
/// Integers that JavaScript cannot represent are refused. So are days that do
/// not exist (`2026-02-30`), which the original moves into the next month; Codex
/// itself does not start with such a file.
pub fn parse_toml(text: &str) -> Res<Map<String, Value>> {
    let table: toml::Table = text.parse().map_err(|_| JsError::new("Invalid TOML document"))?;
    table.into_iter().map(|(key, value)| Ok((key, convert(value, false)?))).collect()
}

fn convert(value: toml::Value, listed: bool) -> Res<Value> {
    Ok(match value {
        toml::Value::String(text) => Value::String(text),
        toml::Value::Integer(number) if !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&number) => bail!("integer value cannot be represented losslessly"),
        toml::Value::Integer(number) => json!(number),
        toml::Value::Float(number) => json!(number),
        toml::Value::Boolean(flag) => json!(flag),
        toml::Value::Datetime(date) if listed => Value::String(date_text(&date)),
        toml::Value::Datetime(_) => Value::Object(Map::new()),
        toml::Value::Array(items) => Value::Array(items.into_iter().map(|item| convert(item, true)).collect::<Res<_>>()?),
        toml::Value::Table(table) => Value::Object(table.into_iter().map(|(key, value)| Ok((key, convert(value, listed)?))).collect::<Res<_>>()?),
    })
}

/// `TomlDate.toISOString()`
fn date_text(value: &Datetime) -> String {
    let date = value.date.map(|date| format!("{:04}-{:02}-{:02}", date.year, date.month, date.day));
    let time = value.time.map(|time| {
        let ms = time.nanosecond.unwrap_or(0) / 1_000_000;
        format!("{:02}:{:02}:{:02}.{ms:03}", time.hour, time.minute, time.second.unwrap_or(0))
    });
    let offset = match value.offset {
        None => String::new(),
        Some(Offset::Z) => "Z".to_owned(),
        Some(Offset::Custom { minutes }) => {
            format!("{}{:02}:{:02}", if minutes < 0 { '-' } else { '+' }, minutes.abs() / 60, minutes.abs() % 60)
        }
    };
    match (date, time) {
        (Some(date), Some(time)) => format!("{date}T{time}{offset}"),
        (date, time) => date.or(time).unwrap_or_default(),
    }
}
