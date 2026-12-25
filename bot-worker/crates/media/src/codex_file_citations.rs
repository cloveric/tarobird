//! Converts Codex's UI-only annotation tokens into channel-safe prose.
use tb_engine_api::Locale;
use tb_js::string::{is_space, trim};
use tb_js::{Value, re};

use crate::code_ranges::{lines_with_endings, quoted_fence};
use tb_locale::host_t;

const FILE_CITATION_MARKER: &str = ":codex-file-citation{";
const FOLLOWUP_MARKER: &str = ":codex-followup[";
const PARTIAL_MARKER_MIN_LENGTH: usize = ":codex-".len();

/// Absolute source paths are reduced to a basename: a citation is provenance,
/// not an instruction to upload the referenced local file. Follow-up chips keep
/// only their visible label, because remote channels cannot render the action
/// or safely preserve its hidden prompt.
pub fn render_codex_file_citations(text: &str, locale: Locale, streaming: bool) -> String {
    if !text.contains(":codex-") {
        return text.to_owned();
    }
    let mut output = String::with_capacity(text.len());
    let (mut prose, mut opening, mut body) = (String::new(), "", String::new());
    let mut fence: Option<(char, usize)> = None;
    for line_with_ending in lines_with_endings(text) {
        let line = line_with_ending.trim_end_matches(['\r', '\n']);
        // `(.*)$` does not cross the other two line separators.
        let found = quoted_fence(line, is_space).filter(|(_, info)| !info.contains(['\u{2028}', '\u{2029}']));
        match (fence, found) {
            (Some((marker, length)), Some((run, info))) if run.starts_with(marker) && run.len() >= length && trim(info).is_empty() => {
                output.push_str(opening);
                output.push_str(&std::mem::take(&mut body));
                output.push_str(line_with_ending);
                fence = None;
            }
            (Some(_), _) => body.push_str(line_with_ending),
            (None, Some((run, _))) => {
                render_prose(&mut output, &std::mem::take(&mut prose), locale, streaming);
                opening = line_with_ending;
                fence = Some((if run.starts_with('`') { '`' } else { '~' }, run.len()));
            }
            (None, None) => prose.push_str(line_with_ending),
        }
    }
    render_prose(&mut output, &prose, locale, streaming);
    if fence.is_some() {
        // An unfinished fence is not a trustworthy literal region: otherwise one
        // missing closing line exposes every later annotation and local path.
        output.push_str(opening);
        render_prose(&mut output, &body, locale, streaming);
    }
    output
}

fn render_prose(output: &mut String, text: &str, locale: Locale, streaming: bool) {
    let mut cursor = 0;
    while cursor < text.len() {
        let citation = text[cursor..].find(FILE_CITATION_MARKER);
        let followup = text[cursor..].find(FOLLOWUP_MARKER);
        let Some(start) = citation.into_iter().chain(followup).min().map(|found| cursor + found) else {
            let rest = &text[cursor..];
            output.push_str(if streaming { strip_trailing_partial_marker(rest) } else { rest });
            return;
        };
        output.push_str(&text[cursor..start]);
        if followup.map(|found| cursor + found) == Some(start) {
            let label_start = start + FOLLOWUP_MARKER.len();
            let Some(label_end) = followup_label_end(text, label_start) else {
                // No hidden prompt has started yet, so a malformed label can be
                // contained to its line without eating unrelated later text.
                output.push_str(&unavailable_followup(locale));
                cursor = text[start..].find(['\n', '\r']).map_or(text.len(), |found| start + found);
                continue;
            };
            let label = sanitize_followup_label(&text[label_start..label_end]);
            // `followup_label_end` only accepts a `]` directly before `{`.
            let end = citation_end(text, label_end + 2);
            output.push_str(&if label.is_empty() { unavailable_followup(locale) } else { label });
            // Never expose the hidden prompt from a truncated annotation.
            let Some(end) = end else { return };
            cursor = end + 1;
            continue;
        }
        let body_start = start + FILE_CITATION_MARKER.len();
        // Streaming can stop midway through the token. Final output also hides
        // an unfinished token because its suffix may contain a local path.
        let Some(end) = citation_end(text, body_start) else { return };
        output.push_str(&render_citation_body(&text[body_start..end], locale));
        cursor = end + 1;
    }
}

fn followup_label_end(text: &str, start: usize) -> Option<usize> {
    let (bytes, mut escaped) = (text.as_bytes(), false);
    for (index, byte) in bytes.iter().enumerate().skip(start) {
        if escaped {
            // A following byte of the same escaped character is never special.
            escaped = false;
        } else if *byte == b'\\' {
            escaped = true;
        } else if *byte == b']' && bytes.get(index + 1) == Some(&b'{') {
            return Some(index);
        }
    }
    None
}

fn sanitize_followup_label(value: &str) -> String {
    let decoded = re!(r"\\([\\\]])", "u").replace_all(value, "$1");
    clean(&decoded)
}

/// Control characters become spaces; at most 240 characters remain.
fn clean(value: &str) -> String {
    let spaced = re!(r"[\u0000-\u001f\u007f]+", "u").replace_all(value, " ");
    trim(&spaced).chars().take(240).collect()
}

fn unavailable_followup(locale: Locale) -> String {
    host_t(locale, "（后续建议不可用）", &[])
}

fn citation_end(text: &str, start: usize) -> Option<usize> {
    let (mut quoted, mut escaped) = (false, false);
    for (index, byte) in text.as_bytes().iter().enumerate().skip(start) {
        if quoted {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                quoted = false;
            }
        } else if *byte == b'"' {
            quoted = true;
        } else if *byte == b'}' {
            return Some(index);
        }
    }
    None
}

#[derive(Default)]
struct Attributes {
    path: String,
    sheet: String,
    range: String,
}

fn render_citation_body(body: &str, locale: Locale) -> String {
    let Some((attributes, file)) = parse_citation_attributes(body).and_then(|found| citation_basename(&found.path).map(|file| (found, file))) else {
        return host_t(locale, "（文件引用不可用）", &[]);
    };
    let (sheet, range) = (sanitize_inline_code(&attributes.sheet), sanitize_inline_code(&attributes.range));
    let location = match (sheet.is_empty(), range.is_empty()) {
        (false, false) => format!("{sheet}!{range}"),
        (false, true) => sheet,
        _ => range,
    };
    let file = inline_code(&file);
    if location.is_empty() {
        host_t(locale, "（来源：{0}）", &[file.into()])
    } else {
        host_t(locale, "（来源：{0} · {1}）", &[file.into(), inline_code(&location).into()])
    }
}

/// `None` as soon as one attribute is malformed.
fn parse_citation_attributes(body: &str) -> Option<Attributes> {
    let mut attributes = Attributes::default();
    let mut rest = tb_js::string::trim_start(body);
    while !rest.is_empty() {
        let found = re!(r#"^([A-Za-z_][A-Za-z0-9_-]*)\s*=\s*"((?:\\.|[^"\\])*)""#).exec(rest)?;
        let slot = match found.at(1) {
            "path" => Some(&mut attributes.path),
            "sheet" => Some(&mut attributes.sheet),
            "range" => Some(&mut attributes.range),
            _ => None,
        };
        if let Some(slot) = slot {
            *slot = decode_attribute_value(found.at(2));
        }
        rest = tb_js::string::trim_start(&rest[found.end()..]);
    }
    Some(attributes)
}

fn decode_attribute_value(value: &str) -> String {
    match tb_js::json::parse(&format!("\"{value}\"")) {
        Ok(Value::String(decoded)) => decoded,
        // Be tolerant of producers that emit an unescaped Windows path while
        // still reducing it to a basename before anything becomes visible.
        _ => value.replace("\\\"", "\"").replace("\\\\", "\\"),
    }
}

fn citation_basename(value: &str) -> Option<String> {
    let slashed = value.replace('\\', "/");
    // `path.posix.basename` on every platform.
    let base = slashed.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if base.is_empty() || base == "." || base == ".." {
        return None;
    }
    Some(sanitize_inline_code(base)).filter(|name| !name.is_empty())
}

fn inline_code(value: &str) -> String {
    format!("`{}`", sanitize_inline_code(value))
}

fn sanitize_inline_code(value: &str) -> String {
    clean(&value.replace('`', "'"))
}

fn strip_trailing_partial_marker(text: &str) -> &str {
    for marker in [FILE_CITATION_MARKER, FOLLOWUP_MARKER] {
        for length in (PARTIAL_MARKER_MIN_LENGTH..marker.len()).rev() {
            if let Some(rest) = text.strip_suffix(&marker[..length]) {
                return rest;
            }
        }
    }
    text
}
