//! `[cron-add:{…}]` tags. Indexes are byte offsets.
use tb_js::string::trim;

use crate::code_ranges::{CodeRanges, blank_into, cut, json_tag_end};

const OPEN: &str = "[cron-add:";

#[derive(Clone, Debug, PartialEq)]
pub struct CronAddTagMatch {
    pub tag: String,
    pub payload: String,
    pub index: usize,
}

fn mask_cron_add_tags(text: &str) -> String {
    let (mut next, mut cursor) = (String::with_capacity(text.len()), 0);
    while let Some(start) = text[cursor..].find(OPEN).map(|found| cursor + found) {
        let payload_start = start + OPEN.len();
        match json_tag_end(text, payload_start) {
            None => {
                next.push_str(&text[cursor..payload_start]);
                cursor = payload_start;
            }
            Some(end) => {
                next.push_str(&text[cursor..start]);
                blank_into(&mut next, &text[start..end]);
                cursor = end;
            }
        }
    }
    next.push_str(&text[cursor..]);
    next
}

pub fn extract_cron_add_tag_matches(text: &str) -> Vec<CronAddTagMatch> {
    let mut matches = Vec::new();
    if !text.contains(OPEN) {
        return matches;
    }
    // Quoted instructions are displayed, never executed. Quotes come from the
    // original text: masking must not erase a marker before a multiline tag.
    let ranges = CodeRanges::new(&mask_cron_add_tags(text), text);
    let mut cursor = 0;
    while let Some(start) = text[cursor..].find(OPEN).map(|found| cursor + found) {
        let payload_start = start + OPEN.len();
        cursor = payload_start;
        if ranges.contains(start) {
            continue;
        }
        if let Some(end) = json_tag_end(text, payload_start) {
            matches.push(CronAddTagMatch { tag: text[start..end].to_owned(), payload: trim(&text[payload_start..end - 1]).to_owned(), index: start });
            cursor = end;
        }
    }
    matches
}

pub fn strip_cron_add_tags(text: &str) -> String {
    let matches = extract_cron_add_tag_matches(text);
    if matches.is_empty() {
        return text.to_owned();
    }
    cut(text, matches.iter().map(|found| (found.index, found.tag.len())))
}
