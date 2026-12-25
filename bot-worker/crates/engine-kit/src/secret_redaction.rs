//! Shared, channel-agnostic secret redaction: a last scrub before error text
//! reaches a log, so that a bearer token or a `*_secret=...` assignment in an
//! engine or API message is never persisted verbatim.
use std::borrow::Cow;

use tb_js::regex::Caps;
use tb_js::string::{is_space, trim_start};
use tb_js::{JsError, Regex, re};

macro_rules! key {
    () => {
        "(?:lark_app_secret|app_secret|client_secret|secret|access_token|tenant_access_token|app_access_token|api_key|apikey|token)"
    };
}

const HEADER: &str = "authorization";
const BEARER: &str = "bearer";
/// Every match of every pattern contains one of these words, in any case: the
/// names of `key!` end with one of the first four.
const WORDS: [&str; 6] = ["secret", "token", "api_key", "apikey", HEADER, BEARER];
const KEY_ENDS: &[&str] = WORDS.first_chunk::<4>().unwrap();
const KEY_ENDS_AND_HEADER: &[&str] = WORDS.first_chunk::<5>().unwrap();
/// What a match may have before its word: at most `\"tenant_access_`.
const MAX_LEAD: usize = 16;

fn is_lead(byte: &u8) -> bool {
    byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'-' | b'"' | b'\'' | b'\\')
}

fn starts_with_word(text: &[u8], word: &str) -> bool {
    text.get(..word.len()).is_some_and(|start| start.eq_ignore_ascii_case(word.as_bytes()))
}

/// Whether one of `WORDS` can start with this byte. Most bytes of a log cannot.
const IS_FIRST: [bool; 256] = {
    let mut is_first = [false; 256];
    let mut at = 0;
    while at < WORDS.len() {
        let first = WORDS[at].as_bytes()[0];
        is_first[first as usize] = true;
        is_first[first.to_ascii_uppercase() as usize] = true;
        at += 1;
    }
    is_first
};

/// Where one of `WORDS` stands.
fn find_places(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let mut places = Vec::new();
    for (at, byte) in bytes.iter().enumerate() {
        if IS_FIRST[usize::from(*byte)] && WORDS.iter().any(|word| starts_with_word(&bytes[at..], word)) {
            places.push(at);
        }
    }
    places
}

/// A text of which only the places with one of `WORDS` are looked at. Trying
/// every pattern everywhere makes a search in long log lines take seconds.
struct Scrubbed<'t> {
    text: Cow<'t, str>,
    places: Vec<usize>,
}

impl Scrubbed<'_> {
    /// `text.replace(pattern, replacement)`. Every match of the pattern must
    /// contain one of `words` with something behind it that `follows` accepts.
    fn replace(&mut self, pattern: &Regex, words: &[&str], follows: impl Fn(&str) -> bool, replacement: impl Fn(&Caps) -> String) {
        let text = &*self.text;
        let is_candidate = |at: usize| words.iter().any(|word| starts_with_word(&text.as_bytes()[at..], word) && follows(&text[at + word.len()..]));
        let search = pattern.searcher(text);
        let (mut out, mut last) = (String::new(), 0);
        for &at in &self.places {
            if at < last || !is_candidate(at) {
                continue;
            }
            let start = at - text.as_bytes()[last..at].iter().rev().take(MAX_LEAD).take_while(|byte| is_lead(byte)).count();
            let Some(caps) = search.exec_from(start) else { break };
            out.push_str(&text[last..caps.start()]);
            out.push_str(&replacement(&caps));
            last = caps.end();
        }
        if last > 0 {
            out.push_str(&text[last..]);
            self.places = find_places(&out);
            self.text = out.into();
        }
    }
}

/// What stands behind the `:` of a header and any whitespace.
fn credential(rest: &str) -> Option<&str> {
    rest.strip_prefix(':').map(trim_start)
}

pub fn redact_secrets(value: &str) -> String {
    let mut text = Scrubbed { text: value.into(), places: find_places(value) };
    if text.places.is_empty() {
        return value.to_owned();
    }
    let has_colon = |rest: &str| rest.trim_start_matches([' ', '\t']).starts_with(':');
    text.replace(
        &re!(concat!(r#"(\\"(?:"#, key!(), r#"|(?:Proxy-)?Authorization)\\"[ \t]*:[ \t]*\\")([^\r\n]*?)(\\"|(?=[\r\n]|$))"#), "i"),
        KEY_ENDS_AND_HEADER,
        |rest| rest.strip_prefix(r#"\""#).is_some_and(has_colon),
        |caps| format!("{}[redacted]{}", caps.at(1), caps.at(3)),
    );
    text.replace(
        &re!(r#"((?:["']?Authorization["']?)[ \t]*:[ \t]*)(["'])(?:\\.|(?!\2)[^\\\r\n])*(?:\2|\\?(?=[\r\n]|$))"#, "i"),
        &[HEADER],
        |rest| has_colon(rest.strip_prefix(['"', '\'']).unwrap_or(rest)),
        |caps| format!("{}{}[redacted]{}", caps.at(1), caps.at(2), caps.at(2)),
    );
    let is_bearer = |rest: &str| starts_with_word(rest.as_bytes(), BEARER);
    text.replace(
        &re!(r"(Authorization:\s*Bearer\s+)[^\s,;]+", "i"),
        &[HEADER],
        |rest| credential(rest).is_some_and(is_bearer),
        |caps| format!("{}[redacted]", caps.at(1)),
    );
    text.replace(&re!(r"\bBearer\s+[^\s,;]+", "i"), &[BEARER], |rest| rest.starts_with(is_space), |_| "Bearer [redacted]".to_owned());
    text.replace(
        &re!(concat!(r#"((?:""#, key!(), r#""|"#, key!(), r#")\s*[:=]\s*)("[^"]*"|'[^']*'|[^&\s,;}]+)"#), "i"),
        KEY_ENDS,
        |rest| trim_start(rest.strip_prefix('"').unwrap_or(rest)).starts_with([':', '=']),
        |caps| {
            let quote = match caps.at(2).chars().next() {
                Some('"') => "\"",
                Some('\'') => "'",
                _ => "",
            };
            format!("{}{quote}[redacted]{quote}", caps.at(1))
        },
    );
    // Consume the scheme AND credential, without crossing into the next header.
    text.replace(
        &re!(r#"(Authorization:[ \t]*)(?!Bearer\b)(?:[A-Za-z][\w.+-]*[ \t]+)?[^\s,;"']+"#, "i"),
        &[HEADER],
        |rest| {
            credential(rest).is_some_and(|rest| !is_bearer(rest) || rest[BEARER.len()..].starts_with(|next: char| next.is_ascii_alphanumeric() || next == '_'))
        },
        |caps| format!("{}[redacted]", caps.at(1)),
    );
    text.text.into_owned()
}

pub fn redact_secrets_in_error_detail(error: &JsError) -> String {
    redact_secrets(error.message())
}
