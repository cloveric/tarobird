//! Compares recorded values with what the Rust adapter gave.
use std::cell::RefCell;
use std::collections::HashMap;

use tb_js::{Value, re};

/// Flags the original leaves `false` or out, as it happens.
const FLAGS: [&str; 7] = ["delta", "truncated", "detached", "conversationWork", "lateDiscussionReply", "supportsAnswerProgress", "nativeRewind"];

/// The quota cache of `tb-engine-kit` reads the real clock: a reading of the
/// recording's day has gone stale by now, and a refusal carries today's time.
fn aged(path: &str, recorded: &str, actual: &str) -> bool {
    path.ends_with(".snapshot.state") && (recorded, actual) == ("ready", "stale")
        || path.ends_with(".snapshot.lastAttemptAt") && tb_js::time::parse(actual) > tb_js::time::parse(recorded)
}

/// Random names of the recording and what they are called in this run.
#[derive(Default)]
pub struct Names {
    actual: RefCell<HashMap<String, String>>,
    recorded: RefCell<HashMap<String, String>>,
    time_tolerance: i64,
}

impl Names {
    pub fn new(time_tolerance: i64) -> Self {
        Self { time_tolerance, ..Self::default() }
    }

    /// An input of the recording, with the names of this run.
    pub fn input(&self, text: &str) -> String {
        let names = self.actual.borrow();
        let pattern = re!("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|[0-9a-f]{32,}");
        pattern.replace_all_with(text, |found| names.get(found.at(0)).cloned().unwrap_or_else(|| found.at(0).to_owned()))
    }

    fn bind(&self, recorded: &str, actual: &str) -> bool {
        if recorded == actual {
            return true;
        }
        match (self.actual.borrow().get(recorded), self.recorded.borrow().get(actual)) {
            (None, None) => {}
            (Some(known), _) => return known == actual,
            _ => return false,
        }
        self.actual.borrow_mut().insert(recorded.to_owned(), actual.to_owned());
        self.recorded.borrow_mut().insert(actual.to_owned(), recorded.to_owned());
        true
    }

    fn text(&self, recorded: &str, actual: &str) -> bool {
        if recorded == actual {
            return true;
        }
        // UUIDs, hashes, the marks of quoted attachments, names of temporary directories, times.
        let pattern = re!(
            "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|[0-9a-f]{32,}|(?<=attachment-\\d+-)[0-9a-f]{12}|(?<=tarobird-answer-)\\w+|\\d{4}-\\d\\d-\\d\\dT\\d\\d:\\d\\d:\\d\\d\\.\\d{3}Z|\\b1\\d{12}\\b"
        );
        let time = |text: &str| match text.len() {
            13 => text.parse::<i64>().ok(),
            24 if text.ends_with('Z') => tb_js::time::parse(text),
            _ => None,
        };
        let split = |text: &str| {
            let (mut rest, mut names, mut end) = (String::new(), Vec::new(), 0);
            for found in pattern.find_iter(text) {
                rest.push_str(&text[end..found.start()]);
                rest.push('\0');
                names.push(found.at(0).to_owned());
                end = found.end();
            }
            rest.push_str(&text[end..]);
            (rest, names)
        };
        let ((left, recorded), (right, actual)) = (split(recorded), split(actual));
        left == right
            && recorded.len() == actual.len()
            && recorded.iter().zip(&actual).all(|(recorded, actual)| match (time(recorded), time(actual)) {
                (Some(left), Some(right)) => recorded.len() == actual.len() && (left - right).abs() <= self.time_tolerance,
                (None, None) => self.bind(recorded, actual),
                _ => false,
            })
    }

    /// The first difference, as `path: recorded / actual`.
    pub fn difference(&self, path: &str, recorded: &Value, actual: &Value) -> Option<String> {
        let differs = || Some(format!("{path}:\n      recorded {recorded}\n      actual   {actual}"));
        match (recorded, actual) {
            (Value::String(recorded), Value::String(actual)) => (!self.text(recorded, actual) && !aged(path, recorded, actual)).then(differs).flatten(),
            (Value::Number(recorded), Value::Number(actual)) => {
                let (recorded, actual) = (recorded.as_f64().unwrap_or(f64::NAN), actual.as_f64().unwrap_or(f64::NAN));
                let close = recorded == actual || (recorded > 1e12 && (recorded - actual).abs() <= self.time_tolerance as f64);
                (!close).then(differs).flatten()
            }
            (Value::Array(recorded), Value::Array(actual)) => {
                if recorded.len() != actual.len() {
                    return differs();
                }
                recorded.iter().zip(actual).enumerate().find_map(|(index, (recorded, actual))| self.difference(&format!("{path}[{index}]"), recorded, actual))
            }
            (Value::Object(recorded), Value::Object(actual)) => {
                let flag = |key: &str, value: &Value| FLAGS.contains(&key) && *value == Value::Bool(false);
                for (key, value) in actual {
                    if !recorded.contains_key(key) && !flag(key, value) {
                        return Some(format!("{path}.{key}: not recorded, actual {value}"));
                    }
                }
                recorded.iter().find_map(|(key, value)| match actual.get(key) {
                    Some(actual) => self.difference(&format!("{path}.{key}"), value, actual),
                    None if flag(key, value) => None,
                    None => Some(format!("{path}.{key}: recorded {value}, actual missing")),
                })
            }
            _ => (recorded != actual).then(differs).flatten(),
        }
    }
}

#[test]
fn text_timestamps_must_match_within_the_clock_tolerance() {
    let names = Names::new(2);
    let recorded = "at 2026-01-01T00:00:00.000Z";
    assert!(names.text(recorded, "at 2026-01-01T00:00:00.002Z"));
    assert!(!names.text(recorded, "at 2026-01-01T00:00:00.003Z"));
    assert!(!names.text("at 1700000000000", "at 1700000010000"));
    assert!(!names.text("at 1700000000000", "at 01234567-89ab-cdef-0123-456789abcdef"));
}
