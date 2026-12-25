//! The order in which JavaScript lists the keys of an object: array indices
//! first, in numeric order, then the others as they were added. `json::parse`
//! gives its values this order; an object built here needs it only when a key
//! can look like a number.
use serde_json::{Map, Value};

/// An array index; `"01"` and `"4294967295"` are ordinary keys.
pub fn index_key(key: &str) -> Option<u32> {
    let digits = key.len() <= 10 && key.starts_with(|first: char| first.is_ascii_digit()) && key.bytes().all(|byte| byte.is_ascii_digit());
    if !digits || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    key.parse().ok().filter(|index| *index != u32::MAX)
}

/// Puts index keys first; the others keep their order.
pub fn sort<K: AsRef<str>, T>(entries: &mut [(K, T)]) {
    entries.sort_by_key(|(key, _)| index_key(key.as_ref()).map_or((1, 0), |index| (0, index)));
}

/// `Object.entries(object)`
pub fn entries(object: &Map<String, Value>) -> Vec<(&str, &Value)> {
    let mut entries: Vec<_> = object.iter().map(|(key, value)| (key.as_str(), value)).collect();
    sort(&mut entries);
    entries
}

/// A value whose text lists keys the way an object built the same way does.
pub fn ordered(mut value: Value) -> Value {
    order_value(&mut value);
    value
}

/// Gives an object, but not the values in it, the order of JavaScript.
pub fn order_map(map: &mut Map<String, Value>) {
    if map.keys().any(|key| index_key(key).is_some()) {
        let mut entries: Vec<_> = std::mem::take(map).into_iter().collect();
        sort(&mut entries);
        map.extend(entries);
    }
}

/// `order_map` for every object in a value.
pub fn order_value(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(order_value),
        Value::Object(map) => {
            map.values_mut().for_each(order_value);
            order_map(map);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{json, stringify};

    #[test]
    fn index_keys_come_first() {
        let mut value = json!({ "b": 1, "10": { "z": 1, "2": 2 }, "01": 3, "2": 4, "4294967295": 5, "0": [{ "x": 1, "1": 2 }], "": 6 });
        order_value(&mut value);
        assert_eq!(stringify(&value), r#"{"0":[{"1":2,"x":1}],"2":4,"10":{"2":2,"z":1},"b":1,"01":3,"4294967295":5,"":6}"#);
        assert_eq!(crate::json::parse(r#"{"b":1,"2":{"x":1,"1":2}}"#).unwrap().to_string(), r#"{"2":{"1":2,"x":1},"b":1}"#);
        let map = json!({ "b": 1, "10": 2, "9": 3 });
        assert_eq!(entries(map.as_object().unwrap()).into_iter().map(|(key, _)| key).collect::<Vec<_>>(), ["9", "10", "b"]);
    }
}
