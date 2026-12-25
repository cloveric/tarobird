//! `Number(text)`, `Number.parseFloat` and numbers in JSON.
use crate::json::Value;
use crate::string::{trim, trim_start};

/// `Number(text)`
pub fn from_text(text: &str) -> f64 {
    let text = trim(text);
    let radix = |digits: &str, radix: u32| {
        let valid = !digits.is_empty() && digits.chars().all(|ch| ch.is_digit(radix));
        if valid { digits.chars().fold(0.0, |sum, ch| sum * f64::from(radix) + f64::from(ch.to_digit(radix).unwrap_or(0))) } else { f64::NAN }
    };
    match text.get(..2) {
        Some("0x" | "0X") => return radix(&text[2..], 16),
        Some("0o" | "0O") => return radix(&text[2..], 8),
        Some("0b" | "0B") => return radix(&text[2..], 2),
        _ => {}
    }
    match text {
        "" => 0.0,
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ if crate::re!(r"^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$").test(text) => text.parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// `Number.parseFloat(text)`
pub fn parse_float(text: &str) -> f64 {
    let text = trim_start(text);
    if let Some(found) = crate::re!(r"^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?").exec(text) {
        return found.at(0).parse().unwrap_or(f64::NAN);
    }
    match crate::re!(r"^[+-]?Infinity").exec(text) {
        Some(found) if found.at(0).starts_with('-') => f64::NEG_INFINITY,
        Some(_) => f64::INFINITY,
        None => f64::NAN,
    }
}

/// `Math.round(value)`
pub fn round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// A number of the original as JSON: `3`, never `3.0`, so that readers which
/// ask for an integer find one.
pub fn to_value(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 { Value::from(value as i64) } else { Value::from(value) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_like_javascript() {
        let cases = [
            ("", 0.0),
            (" 5 ", 5.0),
            ("0x10", 16.0),
            ("0XfF", 255.0),
            ("0o17", 15.0),
            ("0b11", 3.0),
            ("1e3", 1000.0),
            ("1E-1", 0.1),
            (".5", 0.5),
            ("5.", 5.0),
            ("+5", 5.0),
            ("-2", -2.0),
            ("Infinity", f64::INFINITY),
            ("+Infinity", f64::INFINITY),
            (" -Infinity", f64::NEG_INFINITY),
        ];
        for (text, value) in cases {
            assert_eq!(from_text(text), value, "{text}");
        }
        for text in ["5s", "0x", "-0x10", "1_0", "inf", "nan", "infinity", "- 5", "1e", "0xg", "0b2", ".", "１"] {
            assert!(from_text(text).is_nan(), "{text}");
        }
        assert_eq!(parse_float(" 12.50\n"), 12.5);
        assert_eq!(parse_float("3e2abc"), 300.0);
        assert_eq!(parse_float("1e"), 1.0);
        assert!(parse_float("N/A").is_nan() && parse_float("").is_nan());
    }

    #[test]
    fn halves_round_up() {
        assert_eq!(
            [0.5, 1.4, 2.5, -0.5, -1.5, -1.6, 0.49999999999999994, 4503599627370497.0].map(round),
            [1.0, 1.0, 3.0, 0.0, -1.0, -2.0, 0.0, 4503599627370497.0]
        );
        assert!(round(f64::NAN).is_nan() && round(f64::INFINITY).is_infinite());
    }

    #[test]
    fn whole_numbers_have_no_fraction() {
        assert_eq!([3.0, -0.0, 1.5, 9_007_199_254_740_991.0].map(|value| to_value(value).to_string()), ["3", "0", "1.5", "9007199254740991"]);
        assert!(to_value(9_007_199_254_740_992.0).as_i64().is_none());
    }
}
