//! What of Claude's text a person may see: `stripClaudeControlFrames` and
//! `sanitizeClaudeUserVisibleText` of `src/codex/claude-stream-adapter.ts`.
//!
//! The original scrubs a block from its beginning for every streamed piece.
//! Text without a control tag is not changed by any of its rules, so here a
//! streamed block only reads what is new until such a tag appears.
use tb_js::re;
use tb_js::string::{is_space, trim, trim_end, trim_start};

const TAGS: [&str; 2] = ["<system-reminder>", "<task-notification>"];

/// Whether a complete opening control tag starts in `text` at or after `from`,
/// with the case folding of a JavaScript `/iu` pattern.
fn has_control_tag(text: &str, from: usize) -> bool {
    let folded = |ch: char| match ch {
        'ſ' => 's',
        '\u{212a}' => 'k',
        other => other.to_ascii_lowercase(),
    };
    text.as_bytes()[from..].iter().enumerate().filter(|(_, byte)| **byte == b'<').any(|(offset, _)| {
        let rest = &text[from + offset..];
        TAGS.iter().any(|tag| {
            let mut found = rest.chars().map(folded);
            tag.chars().all(|expected| found.next() == Some(expected))
        })
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Fence {
    marker: u8,
    length: usize,
}

/// `/^(?:[\t ]{0,3}>[\t ]?)*[\t ]{0,3}(`{3,}|~{3,})(.*)$/u` on one line, and
/// whether anything follows the marker.
fn fence_line(line: &str) -> Option<(Fence, bool)> {
    let line = line.strip_suffix('\n').map_or(line, |line| line.strip_suffix('\r').unwrap_or(line));
    let bytes = line.as_bytes();
    let (mut at, mut blanks) = (0, 3);
    loop {
        let start = at;
        while matches!(bytes.get(at), Some(b'\t' | b' ')) {
            at += 1;
        }
        if at - start > blanks {
            return None;
        }
        match bytes.get(at) {
            // One blank may belong to the quote mark itself.
            Some(b'>') => (at, blanks) = (at + 1, 4),
            Some(marker @ (b'`' | b'~')) => {
                let length = bytes[at..].iter().take_while(|byte| *byte == marker).count();
                let trailing = &line[at + length..];
                let single_line = !trailing.contains(['\r', '\n', '\u{2028}', '\u{2029}']);
                return (length >= 3 && single_line).then(|| (Fence { marker: *marker, length }, !trim(trailing).is_empty()));
            }
            _ => return None,
        }
    }
}

/// Lines with their endings; `\r\n`, `\n` and `\r` all end one.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = rest.find(['\r', '\n']).map_or(rest.len(), |at| at + if rest[at..].starts_with("\r\n") { 2 } else { 1 });
        let (line, after) = rest.split_at(end);
        rest = after;
        Some(line)
    })
}

/// Where a possibly incomplete control frame on the last line begins.
fn withheld_tail(text: &str) -> Option<usize> {
    let last_line = text.rfind('\n').map_or(0, |at| at + 1);
    may_start_control_frame(&text[last_line..]).then_some(last_line)
}

/// Whether a line so far is a beginning of a control frame, with its role.
fn may_start_control_frame(line: &str) -> bool {
    let starts = |prefixes: &[&str], text: &str| {
        text.len() <= 20 && {
            let text = text.to_lowercase();
            prefixes.iter().any(|prefix| prefix.starts_with(&text))
        }
    };
    let tail = trim_start(line);
    if starts(&["<system-reminder>", "<task-notification>", "user", "assistant"], tail) {
        return true;
    }
    let role = ["user", "assistant"].into_iter().find(|role| tail.get(..role.len()).is_some_and(|head| head.eq_ignore_ascii_case(role)));
    role.is_some_and(|role| starts(&TAGS, tail[role.len()..].trim_start_matches(['\t', ' '])))
}

fn strip_control_frames(text: &str, partial: bool) -> String {
    let cleaned = re!(r"(^|\r?\n)[\t ]*(?:user|assistant)?[\t ]*<system-reminder>[\s\S]*?<\/system-reminder>[\t ]*(?=\r?\n|$)", "iu").replace_all(text, "$1");
    let cleaned = re!(r"(^|\r?\n)[\t ]*<task-notification>[\s\S]*?<\/task-notification>[\t ]*(?=\r?\n|$)", "iu").replace_all(&cleaned, "$1");
    // Older Claude builds emitted this distinctive internal frame without a
    // closing system-reminder tag. Keep blocking that known leak, but do not
    // delete arbitrary user prose merely because it contains an unmatched tag.
    let mut cleaned = re!(r"(^|\r?\n)[\t ]*(?:user|assistant)?[\t ]*<system-reminder>[\t ]*\r?\n[\t ]*\[SYSTEM NOTIFICATION - NOT USER INPUT\][\s\S]*$", "iu")
        .replace_all(&cleaned, "$1");
    if !partial {
        return cleaned;
    }
    // Withhold a possibly incomplete control frame until its closing delimiter
    // arrives. Final messages retain the existing literal/unclosed-tag behavior.
    let open = re!(r"(^|\r?\n)[\t ]*(?:(?:user|assistant)[\t ]*)?<(?:system-reminder|task-notification)>", "iu").exec(&cleaned).map(|caps| caps.start());
    if let Some(end) = open.or_else(|| withheld_tail(&cleaned)) {
        cleaned.truncate(end);
    }
    cleaned
}

/// Claude task-review turns can occasionally echo their synthetic user frame
/// into assistant text. Strip only complete control frames outside Markdown
/// fences; ordinary whitespace and literal examples must remain byte-for-byte.
fn scrub(text: &str, partial: bool) -> String {
    let (mut output, mut prose, mut fenced) = (String::new(), String::new(), String::new());
    let mut fence: Option<Fence> = None;
    for line in lines(text) {
        let parsed = fence_line(line);
        if let Some(open) = fence {
            fenced.push_str(line);
            if parsed.is_some_and(|(close, trailing)| close.marker == open.marker && close.length >= open.length && !trailing) {
                output.push_str(&fenced);
                fenced.clear();
                fence = None;
            }
        } else if let Some((opened, _)) = parsed {
            output.push_str(&strip_control_frames(&prose, partial));
            prose.clear();
            fence = Some(opened);
            fenced.push_str(line);
        } else {
            prose.push_str(line);
        }
    }
    output.push_str(&strip_control_frames(&prose, partial));
    // An unclosed code fence is still literal user-visible content. Never run the
    // control-frame scrubber through it just because the Markdown is incomplete.
    output.push_str(&fenced);
    trim(&output).to_owned()
}

/// `sanitizeClaudeUserVisibleText(text)` for complete text.
pub fn sanitize(text: &str) -> String {
    if has_control_tag(text, 0) { scrub(text, false) } else { trim(text).to_owned() }
}

/// One streamed text or thinking block.
#[derive(Clone, Default)]
pub struct PartialText {
    raw: String,
    /// Bytes of the visible part of `raw`.
    start: Option<usize>,
    end: usize,
    /// Where the last line begins, and the code fence it is in.
    line: usize,
    fence: Option<Fence>,
    /// Where the prose before the last line begins, after a code block.
    prose: usize,
    /// The visible text once it is scrubbed anew for every piece.
    scrubbed: Option<String>,
}

impl PartialText {
    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn visible(&self) -> &str {
        match &self.scrubbed {
            Some(text) => text,
            None => &self.raw[self.start.unwrap_or(self.end)..self.end],
        }
    }

    /// Adds streamed text and returns what became visible by it. `None` when
    /// the visible text no longer continues what was shown.
    pub fn push(&mut self, text: &str) -> Option<String> {
        let before = self.raw.len();
        self.raw.push_str(text);
        if self.scrubbed.is_none() {
            let mut from = before.saturating_sub(2 * TAGS[1].len());
            while !self.raw.is_char_boundary(from) {
                from -= 1;
            }
            let shown = self.start.unwrap_or(self.end)..self.end;
            if !has_control_tag(&self.raw, from)
                && let Some(added) = self.extend(before)
            {
                return Some(added);
            }
            self.scrubbed = Some(self.raw[shown].to_owned());
        }
        let visible = scrub(&self.raw, true);
        let added = visible.strip_prefix(self.scrubbed.as_deref().unwrap_or_default())?.to_owned();
        self.scrubbed = Some(visible);
        Some(added)
    }

    /// `push` for text without a control tag: it is shown as it is, except for
    /// outer blanks and a last line that may become a control frame. `None`
    /// when the text must be scrubbed after all.
    fn extend(&mut self, before: usize) -> Option<String> {
        if self.start.is_none() {
            self.start = self.raw[before..].find(|ch| !is_space(ch)).map(|at| before + at);
        }
        // A `\r` at the very end may still become `\r\n`.
        let mut from = self.line.max(before.saturating_sub(1));
        while let Some(at) = self.raw.as_bytes()[from..].iter().position(|byte| matches!(byte, b'\r' | b'\n')).map(|at| from + at) {
            let end = match (self.raw.as_bytes()[at], self.raw.as_bytes().get(at + 1)) {
                (b'\r', None) => break,
                (b'\r', Some(b'\n')) => at + 2,
                _ => at + 1,
            };
            let parsed = fence_line(&self.raw[self.line..end]);
            match self.fence {
                Some(open) => {
                    if parsed.is_some_and(|(close, trailing)| close.marker == open.marker && close.length >= open.length && !trailing) {
                        self.fence = None;
                        self.prose = end;
                    }
                }
                None => {
                    // A code fence after blanks that end in a lone `\r` takes
                    // those blanks away: they could have begun a control frame.
                    if self.raw.as_bytes()[end - 1] == b'\r' && trim(&self.raw[self.prose..end]).is_empty() {
                        return None;
                    }
                    self.fence = parsed.map(|(fence, _)| fence);
                    if self.raw.as_bytes()[end - 1] == b'\n' {
                        self.prose = end;
                    }
                }
            }
            self.line = end;
            from = end;
        }
        let Some(start) = self.start else { return Some(String::new()) };
        let limit = if self.fence.is_none() && may_start_control_frame(&self.raw[self.prose..]) { self.prose } else { self.raw.len() };
        let shown = self.end.max(start);
        let end = if limit > shown { shown + trim_end(&self.raw[shown..limit]).len() } else { shown };
        let added = self.raw[shown..end].to_owned();
        self.end = end;
        Some(added)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The original's way: scrub everything again for each piece.
    fn replay(pieces: &[&str]) -> Vec<Option<String>> {
        let (mut raw, mut shown) = (String::new(), String::new());
        pieces
            .iter()
            .map(|piece| {
                raw.push_str(piece);
                let visible = scrub(&raw, true);
                let added = visible.strip_prefix(&shown).map(str::to_owned);
                if added.is_some() {
                    shown = visible;
                }
                added
            })
            .collect()
    }

    #[test]
    fn streaming_shows_the_same_as_scrubbing_from_the_beginning() {
        let texts = [
            "Hello\n\nuser wrote this\n  assistant <b>x</b>\n<system prompt> is fine\nuser\t<sys",
            "\r\n  \n one\rtwo\r\nuser\r\n```rust\nuser\n<task-notif\n```\nuser <b\n~~~\n```\n~~~  \nuser",
            "> ```\n> user\n> ```\nuser",
            "a\n<system-reminder>\nhidden\n</system-reminder>\nb\n<task-notification>x</task-notification>\nuser <system-reminder>\n[SYSTEM NOTIFICATION - NOT USER INPUT]\nmore",
            "See the <system-reminder> tag.\n```\n<system-reminder>shown</system-reminder>\n```\n<TASK-notification>gone</TASK-notification> \nend  ",
            "```\r<task-notification>\r```\rx\r\n    ```\nuser\n",
            "中文\u{3000}\n用户\nuser\u{a0}\nassistant\u{2028}```\n",
            "",
        ];
        for text in texts {
            for width in [1, 2, 3, 5, 7, 11, 40, 400] {
                let chars: Vec<char> = text.chars().collect();
                let pieces: Vec<String> = chars.chunks(width).map(|chunk| chunk.iter().collect()).collect();
                let pieces: Vec<&str> = pieces.iter().map(String::as_str).collect();
                let mut partial = PartialText::default();
                let streamed: Vec<_> = pieces.iter().map(|piece| partial.push(piece)).collect();
                assert_eq!(streamed, replay(&pieces), "{text:?} in pieces of {width}");
                assert_eq!(partial.raw(), text);
            }
            assert_eq!(sanitize(text), scrub(text, false), "{text:?}");
        }
    }

    #[test]
    fn a_long_answer_costs_the_same_for_each_piece() {
        let mut partial = PartialText::default();
        let start = std::time::Instant::now();
        for index in 0..60_000 {
            partial.push(if index % 12 == 11 { "word <b>x\n" } else { "some words " });
        }
        assert!(partial.raw().len() > 600_000);
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "{:?}", start.elapsed());
    }
}
