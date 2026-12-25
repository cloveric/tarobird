//! Timestamps as state files hold them.
use tb_js::time;
use tb_js::z::{self, Schema};

/// `new Date(value).toISOString() === value`
pub fn is_canonical_iso(value: &str) -> bool {
    time::parse(value).is_some_and(|ms| time::iso(ms) == value)
}

pub fn iso_timestamp() -> Schema {
    z::string().refine_with(&[], "must be a canonical ISO-8601 timestamp", |value| value.as_str().is_some_and(is_canonical_iso))
}

/// `!Number.isNaN(new Date(value).getTime())` for ISO text.
pub fn is_date(value: &str) -> bool {
    time::parse(value).is_some()
}

/// `new Date(Math.max(Date.now(), Date.parse(previous) + 1)).toISOString()`:
/// a revision that is always newer than the one it replaces.
pub fn next_revision(previous: &str) -> String {
    time::iso(time::now_ms().max(time::parse(previous).map_or(0, |ms| ms + 1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_javascript_reads() {
        for (text, ms) in [
            ("2026-02-30T01:02:03.000Z", 1_772_413_323_000),
            ("+012026-12-25T01:02:03.004Z", 317_367_680_523_004),
            ("-000001-01-01", -62_198_755_200_000),
            ("2026-02-29T01:02+08:00", 1_772_298_120_000),
        ] {
            assert_eq!(time::parse(text), Some(ms), "{text}");
        }
        assert!(["2026-02-32", "2026-13-01", "+300000-01-01", "x"].iter().all(|text| !is_date(text)));
        assert!(is_canonical_iso("+012026-12-25T01:02:03.004Z") && is_canonical_iso("-000001-01-01T00:00:00.000Z"));
        assert!(!is_canonical_iso("2026-02-30T01:02:03.000Z") && !is_canonical_iso("2026-12-25T01:02:03Z"));
    }
}
