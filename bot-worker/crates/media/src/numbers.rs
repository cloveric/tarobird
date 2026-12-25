//! Numbers in settings.
use tb_js::number;
use tb_js::string::trim;

/// An environment setting: a positive number, or the fallback.
pub fn positive(value: Option<&str>, fallback: f64) -> f64 {
    explicit_positive(value).unwrap_or(fallback)
}

pub fn explicit_positive(value: Option<&str>) -> Option<f64> {
    value.filter(|text| !trim(text).is_empty()).map(number::from_text).filter(|parsed| parsed.is_finite() && *parsed > 0.0)
}

pub fn non_negative(value: Option<&str>, fallback: f64) -> f64 {
    value.filter(|text| !trim(text).is_empty()).map(number::from_text).filter(|parsed| parsed.is_finite() && *parsed >= 0.0).unwrap_or(fallback)
}

/// Milliseconds for a timer; what does not fit runs at once, like in Node.
pub fn millis(value: f64) -> u64 {
    if value > 2_147_483_647.0 { 1 } else { value.max(0.0) as u64 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_is_not_positive() {
        assert_eq!(positive(Some("0"), 7.0), 7.0);
        assert_eq!(non_negative(Some("0"), 7.0), 0.0);
    }
}
