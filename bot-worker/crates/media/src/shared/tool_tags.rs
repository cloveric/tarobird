//! `[tool:{…}]` tags and fenced `tool-call` blocks. Indexes are byte offsets.
use tb_js::json::{self, ValueExt};
use tb_js::string::{is_space, trim};
use tb_js::{Res, Value, bail, re};

use crate::code_ranges::{CodeRanges, blank_into, cut, fences, json_tag_end};

const OPEN: &str = "[tool:";

#[derive(Clone, Debug, PartialEq)]
pub struct ToolTagMatch {
    pub tag: String,
    pub payload: String,
    pub index: usize,
}

/// `/\[tool:[^\]]+\]/g`, blanked.
fn mask_tool_tags(text: &str) -> String {
    let (mut out, mut cursor) = (String::with_capacity(text.len()), 0);
    while let Some(start) = text[cursor..].find(OPEN).map(|found| cursor + found) {
        let payload = start + OPEN.len();
        let Some(length) = text[payload..].find(']') else { break };
        if length == 0 {
            out.push_str(&text[cursor..payload]);
            cursor = payload;
            continue;
        }
        out.push_str(&text[cursor..start]);
        blank_into(&mut out, &text[start..payload + length + 1]);
        cursor = payload + length + 1;
    }
    out.push_str(&text[cursor..]);
    out
}

pub fn extract_core_tool_tag_matches(text: &str) -> Vec<ToolTagMatch> {
    // Fenced ranges never overlap, so a `tool-call` block cannot sit inside
    // another block and the original's check for a parent never applies.
    let mut matches: Vec<ToolTagMatch> = fences(text)
        .into_iter()
        .filter(|fence| fence.info.split(is_space).next() == Some("tool-call"))
        .map(|fence| ToolTagMatch {
            tag: text[fence.start..fence.end].to_owned(),
            payload: trim(&text[fence.content_start..fence.content_end]).to_owned(),
            index: fence.start,
        })
        .collect();
    if text.contains(OPEN) {
        let ranges = CodeRanges::new(&mask_tool_tags(text), text);
        let mut cursor = 0;
        while let Some(start) = text[cursor..].find(OPEN).map(|found| cursor + found) {
            let payload_start = start + OPEN.len();
            cursor = payload_start;
            if ranges.contains(start) {
                continue;
            }
            if let Some(end) = json_tag_end(text, payload_start) {
                matches.push(ToolTagMatch { tag: text[start..end].to_owned(), payload: trim(&text[payload_start..end - 1]).to_owned(), index: start });
                cursor = end;
            }
        }
    }
    matches.sort_by_key(|found| found.index);
    matches
}

pub fn strip_core_tool_tags(text: &str) -> String {
    strip_core_tool_tag_matches(text, &extract_core_tool_tag_matches(text))
}

/// Removes only the given matches of `text`.
pub fn strip_core_tool_tag_matches(text: &str, matches: &[ToolTagMatch]) -> String {
    if matches.is_empty() {
        return text.to_owned();
    }
    cut(text, matches.iter().map(|found| (found.index, found.tag.len())))
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoreToolTagPayload {
    pub name: String,
    pub payload: Value,
}

/// Invalid JSON fails with a `SyntaxError`, anything else with a plain `Error`.
pub fn parse_core_tool_tag_payload(raw: &str) -> Res<CoreToolTagPayload> {
    let parsed = json::parse(raw)?;
    if !parsed.is_object() {
        bail!("tool tag payload must be a JSON object");
    }
    let name = trim(parsed.str_prop("name").or_else(|| parsed.str_prop("tool")).unwrap_or("")).to_owned();
    if name.is_empty() {
        bail!("tool tag requires name");
    }
    let payload = ["payload", "args"].iter().find_map(|key| parsed.prop(key).filter(|value| !value.is_null()));
    Ok(CoreToolTagPayload { name, payload: payload.cloned().unwrap_or_else(|| tb_js::json!({})) })
}

/// Failure attribution only. It never repairs or evaluates malformed JSON.
pub fn is_malformed_core_widget_directive(raw: &str) -> bool {
    re!(r#"^\s*\{\s*"(?:name|tool)"\s*:\s*"send\.widget"\s*(?:,|\}|$)"#, "u").test(raw)
}

pub fn is_malformed_core_attachment_directive(raw: &str) -> bool {
    !is_malformed_core_widget_directive(raw) && ["send.file", "send.image", "send.audio", "send.video", "send.batch"].iter().any(|name| raw.contains(name))
}
