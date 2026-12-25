//! Markdown code and quote ranges shared by the three tag parsers. The
//! original repeats these patterns in each file; here they are written out by
//! hand so that long replies stay linear. All positions are byte offsets.
use tb_js::re;
use tb_js::string::{is_space, trim};

#[derive(Clone, Debug, PartialEq)]
pub struct Fence {
    pub start: usize,
    pub end: usize,
    pub content_start: usize,
    pub content_end: usize,
    /// The text after the opening marker, trimmed.
    pub info: String,
}

/// Replaces everything except line breaks with spaces of the same byte length.
pub fn blank_into(out: &mut String, text: &str) {
    for byte in text.bytes() {
        out.push(if byte == b'\n' || byte == b'\r' { byte as char } else { ' ' });
    }
}

fn skip(bytes: &[u8], mut at: usize, test: impl Fn(u8) -> bool) -> usize {
    while at < bytes.len() && test(bytes[at]) {
        at += 1;
    }
    at
}

fn blank(byte: u8) -> bool {
    byte == b' ' || byte == b'\t'
}

/// First `(^|\n)[ \t]*MARKER{min,}[ \t]*(?=\r?\n|$)` at or after `from`, where
/// `from` is never 0. Returns the start of the closing line and the match end.
fn find_close(text: &str, from: usize, marker: u8, min: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut at = from;
    while let Some(newline) = bytes.get(at..)?.iter().position(|byte| *byte == b'\n').map(|found| at + found) {
        let line = newline + 1;
        let fence = skip(bytes, line, blank);
        let after = skip(bytes, fence, |byte| byte == marker);
        if after - fence >= min {
            let end = skip(bytes, after, blank);
            if end == bytes.len() || bytes[end..].starts_with(b"\n") || bytes[end..].starts_with(b"\r\n") {
                return Some((line, end));
            }
        }
        at = line;
    }
    None
}

/// Fenced blocks in order; they never overlap. An unclosed one runs to the end.
pub fn fences(text: &str) -> Vec<Fence> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    // Start of the line to look at; `(^|\n)` allows the beginning of the text
    // and every position after a line break.
    let mut line = 0;
    loop {
        let open = skip(bytes, line, blank);
        let marker = bytes.get(open).copied().filter(|byte| *byte == b'`' || *byte == b'~');
        let after = marker.map_or(open, |marker| skip(bytes, open, |byte| byte == marker));
        let line_end = skip(bytes, after, |byte| byte != b'\n');
        if marker.is_some() && after - open >= 3 && line_end < bytes.len() {
            // `[^\r\n]*\r?\n`: a lone carriage return in the line is no match.
            let info_end = if text[after..line_end].ends_with('\r') { line_end - 1 } else { line_end };
            if !text[after..info_end].contains('\r') {
                let content_start = line_end + 1;
                let info = trim(&text[after..info_end]).to_owned();
                // From one character back, so that the opener's line break can
                // also begin the closer of an empty block.
                let Some((close, end)) = find_close(text, content_start - 1, bytes[open], after - open) else {
                    found.push(Fence { start: line, end: text.len(), content_start, content_end: text.len(), info });
                    return found;
                };
                found.push(Fence { start: line, end, content_start, content_end: close, info });
                match bytes[end..].iter().position(|byte| *byte == b'\n') {
                    Some(next) => line = end + next + 1,
                    None => return found,
                }
                continue;
            }
        }
        if line_end >= bytes.len() {
            return found;
        }
        line = line_end + 1;
    }
}

/// `` /`[^`\r\n]*`/g ``
pub fn inline_code(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let (mut found, mut at) = (Vec::new(), 0);
    while let Some(open) = bytes[at..].iter().position(|byte| *byte == b'`').map(|index| at + index) {
        let close = skip(bytes, open + 1, |byte| !matches!(byte, b'`' | b'\r' | b'\n'));
        if bytes.get(close) == Some(&b'`') {
            found.push((open, close + 1));
            at = close + 1;
        } else {
            at = open + 1;
        }
    }
    found
}

/// `/(^|\n)[ \t]*>[^\n]*/g`, without the line break in front.
pub fn quotes(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let (mut found, mut line) = (Vec::new(), 0);
    loop {
        let end = skip(bytes, line, |byte| byte != b'\n');
        if bytes.get(skip(bytes, line, blank)) == Some(&b'>') {
            found.push((line, end));
        }
        if end >= bytes.len() {
            return found;
        }
        line = end + 1;
    }
}

/// Whether a position lies in one of these sorted, separate ranges.
pub fn inside(ranges: &[(usize, usize)], position: usize) -> bool {
    let next = ranges.partition_point(|range| range.0 <= position);
    next > 0 && position < ranges[next - 1].1
}

/// Code found in `masked` and quotes found in `text`, which have equal length.
pub struct CodeRanges {
    fenced: Vec<(usize, usize)>,
    inline: Vec<(usize, usize)>,
    quoted: Vec<(usize, usize)>,
}

impl CodeRanges {
    pub fn new(masked: &str, text: &str) -> Self {
        let fenced: Vec<_> = fences(masked).into_iter().map(|fence| (fence.start, fence.end)).collect();
        let inline = inline_code(masked).into_iter().filter(|range| !inside(&fenced, range.0)).collect();
        Self { fenced, inline, quoted: quotes(text) }
    }

    pub fn contains(&self, position: usize) -> bool {
        inside(&self.fenced, position) || inside(&self.inline, position) || inside(&self.quoted, position)
    }
}

/// End of a `[tool:…]` or `[cron-add:…]` tag: a balanced JSON object followed
/// by `]`, or the first `]` when the payload does not begin with `{`.
pub fn json_tag_end(text: &str, payload_start: usize) -> Option<usize> {
    let skip_spaces = |at: usize| text[at..].find(|ch| !is_space(ch)).map_or(text.len(), |found| at + found);
    let index = skip_spaces(payload_start);
    let bytes = text.as_bytes();
    if bytes.get(index) != Some(&b'{') {
        return text[payload_start..].find(']').map(|found| payload_start + found + 1);
    }
    let (mut depth, mut in_string, mut escaped) = (0i64, false, false);
    for (at, byte) in bytes.iter().enumerate().skip(index) {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    let end = skip_spaces(at + 1);
                    return (bytes.get(end) == Some(&b']')).then_some(end + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Cuts the given tags (start and length, in order) out of the text and joins
/// the lines around them the way every strip function of the original does.
pub fn cut(text: &str, tags: impl Iterator<Item = (usize, usize)>) -> String {
    let (mut next, mut cursor) = (String::with_capacity(text.len()), 0);
    for (index, length) in tags {
        next.push_str(text.get(cursor..index).unwrap_or(""));
        cursor = index + length;
    }
    next.push_str(text.get(cursor..).unwrap_or(""));
    trim(&re!(r"\n{3,}").replace_all(&next, "\n\n")).to_owned()
}

/// Lines with their `\r\n`, `\n` or `\r`; no empty last line.
pub fn lines_with_endings(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = match rest.find(['\n', '\r']) {
            Some(at) if rest[at..].starts_with("\r\n") => at + 2,
            Some(at) => at + 1,
            None => rest.len(),
        };
        let (line, after) = rest.split_at(end);
        rest = after;
        Some(line)
    })
}

/// Skips `(?:S{0,3}>S?)*` and returns the rest and how many spaces `S` may
/// still precede a fence. Written out because the pattern itself needs
/// exponential time on a deeply quoted line.
pub fn skip_quote_prefix(line: &str, space: fn(char) -> bool) -> (&str, usize) {
    let (mut rest, mut allowed) = (line, 3);
    loop {
        let after = rest.trim_start_matches(space);
        if rest[..rest.len() - after.len()].chars().count() > allowed || !after.starts_with('>') {
            return (rest, allowed);
        }
        rest = &after[1..];
        // One optional space after `>`, then up to three before the next part.
        allowed = 4;
    }
}

/// `^(?:S{0,3}>S?)*S{0,3}(`{3,}|~{3,})`: the marker and what follows it.
pub fn quoted_fence(line: &str, space: fn(char) -> bool) -> Option<(&str, &str)> {
    let (rest, allowed) = skip_quote_prefix(line, space);
    let after = rest.trim_start_matches(space);
    if rest[..rest.len() - after.len()].chars().count() > allowed {
        return None;
    }
    let marker = after.chars().next().filter(|ch| *ch == '`' || *ch == '~')?;
    let info = after.trim_start_matches(marker);
    let length = after.len() - info.len();
    (length >= 3).then(|| (&after[..length], info))
}
