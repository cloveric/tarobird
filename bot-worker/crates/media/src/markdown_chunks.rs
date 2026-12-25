//! Splits Markdown to a caller-owned UTF-16 limit while preserving code fences.
use tb_js::string::{len16, trim_start};
use tb_js::{JsError, Res, re};

const FENCE_LIMIT: &str = "limit is too small to safely encode a fenced code block";

fn range_error(message: &str) -> JsError {
    JsError::class(&["RangeError"], message)
}

/// The longest prefix within `max` UTF-16 units that does not cut a character,
/// or the first character when none fits. Returns the prefix and its length.
fn take_safe_prefix(text: &str, length: usize, max: usize) -> (&str, usize) {
    if length <= max {
        return (text, length);
    }
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        let next = units + ch.len_utf16();
        if next > max {
            return if index == 0 { (&text[..ch.len_utf8()], next) } else { (&text[..index], units) };
        }
        units = next;
    }
    (text, length)
}

struct Chunker {
    limit: usize,
    chunks: Vec<String>,
    current: String,
    /// `current.length`, kept beside the text so long input stays linear.
    units: usize,
    opener: String,
    delimiter: String,
}

impl Chunker {
    fn append(&mut self, text: &str, units: usize) {
        self.current.push_str(text);
        self.units += units;
    }

    fn push_current(&mut self) {
        if !self.current.is_empty() {
            self.chunks.push(std::mem::take(&mut self.current));
            self.units = 0;
        }
    }

    fn append_close(&mut self) -> Res {
        let newline = usize::from(!self.current.ends_with('\n'));
        if self.units + newline + self.delimiter.len() > self.limit {
            return Err(range_error(FENCE_LIMIT));
        }
        if newline == 1 {
            self.append("\n", 1);
        }
        let delimiter = self.delimiter.clone();
        self.append(&delimiter, delimiter.len());
        Ok(())
    }

    fn close_and_reopen(&mut self) -> Res {
        self.append_close()?;
        self.push_current();
        self.current = format!("{}\n", self.opener);
        self.units = len16(&self.current);
        // A reopened chunk must fit its worst-case closer and at least one
        // content unit; otherwise this would close and reopen forever.
        if self.units + self.delimiter.len() + 1 >= self.limit {
            return Err(range_error(FENCE_LIMIT));
        }
        Ok(())
    }

    fn append_within_fence(&mut self, segment: &str, closes: bool) -> Res {
        let (mut remaining, mut length) = (segment, len16(segment));
        // Reserve the worst-case closer (newline + delimiter).
        let closer = self.delimiter.len() + 1;
        let fresh = self.limit as i64 - (len16(&self.opener) + 1) as i64 - closer as i64;
        while !remaining.is_empty() {
            if closes && self.units + length <= self.limit {
                self.append(remaining, length);
                return Ok(());
            }
            let available = self.limit as i64 - self.units as i64 - closer as i64;
            // A code line that cannot finish here but fits a fresh chunk moves
            // there instead of being split across two cards.
            if available <= 0 || (length as i64 > available && length as i64 <= fresh) {
                self.close_and_reopen()?;
                continue;
            }
            if length as i64 <= available {
                self.append(remaining, length);
                return Ok(());
            }
            let (prefix, units) = take_safe_prefix(remaining, length, available as usize);
            if units as i64 > available {
                return Err(range_error("limit is too small to safely encode this message chunk"));
            }
            self.append(prefix, units);
            remaining = &remaining[prefix.len()..];
            length -= units;
            self.close_and_reopen()?;
        }
        Ok(())
    }

    fn append_plain(&mut self, segment: &str) -> Res {
        let (mut remaining, mut length) = (segment, len16(segment));
        while !remaining.is_empty() {
            let available = self.limit.saturating_sub(self.units).max(1);
            if length <= available {
                self.append(remaining, length);
                return Ok(());
            }
            // Prefer the line boundary we are already on. Splitting inside a
            // line is only for one that alone exceeds the limit.
            if !self.current.is_empty() {
                self.push_current();
                continue;
            }
            let (prefix, units) = take_safe_prefix(remaining, length, available);
            if units > available {
                return Err(range_error("limit is too small to safely encode this message chunk"));
            }
            self.append(prefix, units);
            self.push_current();
            remaining = &remaining[prefix.len()..];
            length -= units;
        }
        Ok(())
    }
}

/// `limit` counts UTF-16 units, like every message limit of the original.
pub fn chunk_markdown(text: &str, limit: usize) -> Res<Vec<String>> {
    if limit == 0 {
        return Err(range_error("limit must be a positive integer"));
    }
    if len16(text) <= limit {
        return Ok(vec![text.to_owned()]);
    }
    let mut state = Chunker { limit, chunks: Vec::new(), current: String::new(), units: 0, opener: "```".to_owned(), delimiter: "```".to_owned() };
    let mut in_fence = false;
    for segment in text.split_inclusive('\n') {
        let line = segment.strip_suffix('\n').map_or(segment, |line| line.strip_suffix('\r').unwrap_or(line));
        let line = trim_start(line);
        if !in_fence {
            if let Some(found) = re!(r"^(`{3,}|~{3,})").exec(line) {
                let (delimiter, length) = (found.at(1).to_owned(), len16(segment));
                let suffix = usize::from(!segment.ends_with('\n')) + delimiter.len();
                if !state.current.is_empty() && state.units + length + suffix > limit {
                    state.push_current();
                }
                if length + suffix > limit {
                    return Err(range_error(FENCE_LIMIT));
                }
                state.append(segment, length);
                in_fence = true;
                state.opener = line.to_owned();
                state.delimiter = delimiter;
            } else {
                state.append_plain(segment)?;
            }
            continue;
        }
        let closes = re!(r"^(`{3,}|~{3,})\s*$").exec(line).is_some_and(|found| {
            let marker = found.at(1);
            marker.as_bytes()[0] == state.delimiter.as_bytes()[0] && marker.len() >= state.delimiter.len()
        });
        state.append_within_fence(segment, closes)?;
        if closes {
            in_fence = false;
            state.opener = "```".to_owned();
            state.delimiter = "```".to_owned();
        }
    }
    if !state.current.is_empty() {
        if in_fence {
            state.append_close()?;
        }
        state.push_current();
    }
    Ok(state.chunks)
}
