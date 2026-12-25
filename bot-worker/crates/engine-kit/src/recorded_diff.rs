//! Patches made from what engines report about their edits. Engine evidence
//! only: never opens a path, executes Git, or invents coordinates.
//!
//! All limits count UTF-16 units. The texts stay as they came (`&str` slices),
//! and a line is measured once, when it is written.
use std::borrow::Borrow;
use std::collections::HashSet;

use serde::Serialize;
use tb_js::json::safe_integer;
use tb_js::string::{head16, len16};
use tb_js::{Regex, Value, json, re};
use tb_protocol::run::{EntryKind, EntryStatus, RunEntry};

use crate::credential_files::is_credential_style_path;

pub const RECORDED_DIFF_MAX_CHARS: usize = 32_768;
const MAX_DIFF_INPUT_CHARS: usize = 4 * 1024 * 1024;
const NO_NEWLINE_MARKER: &str = "\\ No newline at end of file";
const BINARY: &str = "Binary files differ";
const MYERS_MAX_D: usize = 1024;
const UNIFIED_CONTEXT: usize = 3;

/// Whether the two texts together are longer than `limit`; counts only when
/// the byte length leaves it open.
fn longer_than(a: &str, b: &str, limit: usize) -> bool {
    // UTF-8 uses one to three bytes per UTF-16 unit.
    let bytes = a.len() + b.len();
    bytes > limit && (bytes > limit * 3 || len16(a) + len16(b) > limit)
}

/// A text as patch lines: CRLF counts as LF, and the last line may lack its
/// newline.
struct PatchLines<'a> {
    lines: Vec<&'a str>,
    trailing_newline: bool,
}

fn split_patch_lines(text: &str) -> PatchLines<'_> {
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some((line, after)) = rest.split_once('\n') {
        lines.push(line.strip_suffix('\r').unwrap_or(line));
        rest = after;
    }
    if !rest.is_empty() {
        lines.push(rest);
    }
    PatchLines { lines, trailing_newline: rest.is_empty() }
}

impl PatchLines<'_> {
    fn len(&self) -> usize {
        self.lines.len()
    }

    /// The line at the end of a file without a final newline.
    fn lacks_newline(&self, index: usize) -> bool {
        !self.trailing_newline && index + 1 == self.len()
    }
}

enum Part<'a> {
    Header(String),
    Line(char, &'a str),
    NoNewline,
}

struct BoundedPatch<'a> {
    parts: Vec<Part<'a>>,
    chars: usize,
    max_chars: usize,
    truncated: bool,
}

impl<'a> BoundedPatch<'a> {
    fn new(max_chars: usize) -> Self {
        Self { parts: Vec::new(), chars: 0, max_chars, truncated: false }
    }

    fn reserve(&mut self, length: usize) -> bool {
        let chars = self.chars + usize::from(!self.parts.is_empty()) + length;
        if chars > self.max_chars {
            self.truncated = true;
            return false;
        }
        self.chars = chars;
        true
    }

    fn header(&mut self, old: (usize, usize), new: (usize, usize)) -> bool {
        let header = format!("@@ -{},{} +{},{} @@", old.0, old.1, new.0, new.1);
        let fits = self.reserve(header.len());
        if fits {
            self.parts.push(Part::Header(header));
        }
        fits
    }

    /// Emit a diff line atomically with its trailing no-newline marker when required so
    /// truncation can never drop only the marker while leaving hunk counts fulfilled.
    fn line(&mut self, sign: char, line: &'a str, no_newline: bool) -> bool {
        // Lines much longer than the budget need no exact count: a UTF-16
        // length is at least a third of the byte length.
        let length = if line.len() / 3 > self.max_chars { line.len() / 3 } else { len16(line) };
        let fits = self.reserve(1 + length + if no_newline { 1 + NO_NEWLINE_MARKER.len() } else { 0 });
        if fits {
            self.parts.push(Part::Line(sign, line));
            if no_newline {
                self.parts.push(Part::NoNewline);
            }
        }
        fits
    }

    /// If truncation prevented even a single diff line from fitting after the hunk header,
    /// "" makes `recorded_edits` report unavailable/partial instead of a content-less header.
    fn finish(self) -> String {
        if self.truncated && self.parts.len() <= 1 {
            return String::new();
        }
        let mut patch = String::new();
        for (index, part) in self.parts.iter().enumerate() {
            if index > 0 {
                patch.push('\n');
            }
            match part {
                Part::Header(header) => patch.push_str(header),
                Part::Line(sign, line) => {
                    patch.push(*sign);
                    patch.push_str(line);
                }
                Part::NoNewline => patch.push_str(NO_NEWLINE_MARKER),
            }
        }
        patch
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchSide {
    Add,
    Delete,
}

impl PatchSide {
    fn sign(self) -> char {
        match self {
            Self::Add => '+',
            Self::Delete => '-',
        }
    }
}

/// Native add/delete receipts contain the complete side, not a unified patch.
/// With `max_chars` the patch is cut at a line; "" when not even one fits.
pub fn whole_file_patch(text: &str, side: PatchSide, max_chars: Option<usize>) -> String {
    let content = split_patch_lines(text);
    let count = content.len();
    let range = (usize::from(count > 0), count);
    let mut patch = BoundedPatch::new(max_chars.unwrap_or(usize::MAX));
    let (old, new) = if side == PatchSide::Add { ((0, 0), range) } else { (range, (0, 0)) };
    if !patch.header(old, new) {
        return String::new();
    }
    for (index, line) in content.lines.iter().enumerate() {
        let no_newline = content.lacks_newline(index);
        // Only the bounded form also drops a CR that ends the text.
        let line = if no_newline && max_chars.is_some() { line.strip_suffix('\r').unwrap_or(line) } else { line };
        if !patch.line(side.sign(), line, no_newline) {
            break;
        }
    }
    patch.finish()
}

fn emit_pure_insert_or_delete_hunk(old: &PatchLines, new: &PatchLines, prefix: usize, suffix: usize, max_chars: usize, line_offset: usize) -> String {
    let (mid_old, mid_new) = (old.len() - prefix - suffix, new.len() - prefix - suffix);
    let lead_start = prefix.saturating_sub(UNIFIED_CONTEXT);
    let trail = suffix.min(UNIFIED_CONTEXT);
    let context = prefix - lead_start + trail;
    let (old_count, new_count) = (context + mid_old, context + mid_new);
    let start = |count: usize| line_offset + lead_start + usize::from(count > 0);
    let mut patch = BoundedPatch::new(max_chars);
    if !patch.header((start(old_count), old_count), (start(new_count), new_count)) {
        return String::new();
    }
    // Stops at the first line that does not fit.
    let _ = (lead_start..prefix).all(|index| patch.line(' ', old.lines[index], false))
        && (prefix..prefix + mid_old).all(|index| patch.line('-', old.lines[index], old.lacks_newline(index)))
        && (prefix..prefix + mid_new).all(|index| patch.line('+', new.lines[index], new.lacks_newline(index)))
        && (0..trail).all(|index| {
            let (at_old, at_new) = (old.len() - suffix + index, new.len() - suffix + index);
            patch.line(' ', old.lines[at_old], old.lacks_newline(at_old) || new.lacks_newline(at_new))
        });
    patch.finish()
}

fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    // Whole blocks first: comparing slices is much faster than bytes.
    const BLOCK: usize = 4096;
    let shared = a.len().min(b.len());
    let mut at = 0;
    while at + BLOCK <= shared && a[at..at + BLOCK] == b[at..at + BLOCK] {
        at += BLOCK;
    }
    at + a[at..shared].iter().zip(&b[at..shared]).take_while(|(x, y)| x == y).count()
}

fn common_suffix(a: &[u8], b: &[u8]) -> usize {
    const BLOCK: usize = 4096;
    let shared = a.len().min(b.len());
    let (a, b) = (&a[a.len() - shared..], &b[b.len() - shared..]);
    let mut left = shared;
    while left >= BLOCK && a[left - BLOCK..left] == b[left - BLOCK..left] {
        left -= BLOCK;
    }
    shared - left + a[..left].iter().rev().zip(b[..left].iter().rev()).take_while(|(x, y)| x == y).count()
}

struct Window<'a> {
    old: &'a str,
    new: &'a str,
    line_offset: usize,
}

/// Trim unchanged whole-line prefix/suffix on multi-megabyte texts without
/// allocating full line arrays. Positions are bytes: a cut is only ever made
/// next to a newline, so a partly equal character cannot matter.
fn narrow_large_diff_window<'a>(old: &'a str, new: &'a str) -> Option<Window<'a>> {
    let (old_bytes, new_bytes) = (old.as_bytes(), new.as_bytes());
    let after_newline = |end: usize| old_bytes[..end].iter().rposition(|byte| *byte == b'\n').map_or(0, |newline| newline + 1);
    let next_line = |start: usize| old_bytes[start..].iter().position(|byte| *byte == b'\n').map(|newline| start + newline + 1);

    let prefix_end = after_newline(common_prefix(old_bytes, new_bytes));
    let shared = common_suffix(&old_bytes[prefix_end..], &new_bytes[prefix_end..]);
    let suffix = if shared == 0 {
        0
    } else {
        let (old_start, new_start) = (old.len() - shared, new.len() - shared);
        let at_line_start = |bytes: &[u8], start: usize| start == prefix_end || bytes[start - 1] == b'\n';
        if at_line_start(old_bytes, old_start) && at_line_start(new_bytes, new_start) {
            shared
        } else {
            next_line(old_start).map_or(0, |start| old.len() - start)
        }
    };
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    if longer_than(&old[prefix_end..old_end], &new[prefix_end..new_end], MAX_DIFF_INPUT_CHARS) {
        return None;
    }

    let prefix_lines = old_bytes[..prefix_end].iter().filter(|byte| **byte == b'\n').count();
    let (mut start, mut lead_lines) = (prefix_end, 0);
    while start > 0 && lead_lines < UNIFIED_CONTEXT {
        start = after_newline(start - 1);
        lead_lines += 1;
    }
    let mut end = old_end;
    for _ in 0..UNIFIED_CONTEXT {
        if end < old.len() {
            end = next_line(end).unwrap_or(old.len());
        }
    }
    let trail = end - old_end;
    let window = Window { old: &old[start..end], new: &new[start..new_end + trail], line_offset: prefix_lines - lead_lines };
    (!longer_than(window.old, window.new, MAX_DIFF_INPUT_CHARS)).then_some(window)
}

#[derive(Clone, Copy)]
struct DiffEdit {
    delete: bool,
    old: usize,
    new: usize,
}

impl DiffEdit {
    fn old_end(self) -> usize {
        self.old + usize::from(self.delete)
    }
    fn new_end(self) -> usize {
        self.new + usize::from(!self.delete)
    }
}

/// The bounded Myers search over the middle part: the edits in order, or
/// `None` beyond the maximal distance.
fn shortest_edits(mid_old: usize, mid_new: usize, prefix: usize, equal: impl Fn(usize, usize) -> bool) -> Option<Vec<DiffEdit>> {
    let max_d = (mid_old + mid_new).min(MYERS_MAX_D) as isize;
    let (goal_x, goal_y) = (mid_old as isize, mid_new as isize);
    let mut v = vec![0i32; 2 * max_d as usize + 1];
    let at = |k: isize| (max_d + k) as usize;
    let mut trace: Vec<Vec<i32>> = Vec::new();
    let mut solved = false;
    for d in 0..=max_d {
        let mut k = -d;
        while k <= d {
            let mut x = if d == 0 {
                0
            } else if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) {
                v[at(k + 1)] as isize
            } else {
                v[at(k - 1)] as isize + 1
            };
            let mut y = x - k;
            while x < goal_x && y < goal_y && equal(x as usize, y as usize) {
                x += 1;
                y += 1;
            }
            v[at(k)] = x as i32;
            if x >= goal_x && y >= goal_y {
                solved = true;
                break;
            }
            k += 2;
        }
        trace.push(v[at(-d)..=at(d)].to_vec());
        if solved {
            break;
        }
    }
    if !solved {
        return None;
    }

    // O(d) backtracking: skip diagonal snakes in O(1) and record only the edit steps.
    let mut edits = Vec::new();
    let (mut x, mut y) = (goal_x, goal_y);
    for d in (1..trace.len() as isize).rev() {
        let previous = &trace[d as usize - 1];
        let reach = |k: isize| usize::try_from(k + d - 1).ok().and_then(|index| previous.get(index)).map_or(0, |x| *x as isize);
        let k = x - y;
        let insert = k == -d || (k != d && reach(k - 1) < reach(k + 1));
        let from = if insert { k + 1 } else { k - 1 };
        x = reach(from);
        y = x - from;
        edits.push(DiffEdit { delete: !insert, old: prefix + x as usize, new: prefix + y as usize });
    }
    edits.reverse();
    Some(edits)
}

/// `None`: no difference. `Some("")`: the difference cannot be told.
fn unified_patch_for_window(old_text: &str, new_text: &str, max_chars: usize, line_offset: usize) -> Option<String> {
    let (old, new) = (split_patch_lines(old_text), split_patch_lines(new_text));
    let equal = |i: usize, j: usize| old.lines[i] == new.lines[j] && old.lacks_newline(i) == new.lacks_newline(j);
    let shared = old.len().min(new.len());
    let prefix = (0..shared).take_while(|index| equal(*index, *index)).count();
    let suffix = (0..shared - prefix).take_while(|index| equal(old.len() - 1 - index, new.len() - 1 - index)).count();
    let (mid_old, mid_new) = (old.len() - prefix - suffix, new.len() - prefix - suffix);
    if mid_old == 0 && mid_new == 0 {
        return None;
    }
    if mid_old == 0 || mid_new == 0 {
        return Some(emit_pure_insert_or_delete_hunk(&old, &new, prefix, suffix, max_chars, line_offset));
    }
    // Beyond the bounded Myers edit distance, we cannot distinguish unchanged interior lines from
    // edits without guessing. "" makes `recorded_edits` keep the file path and mark counts and
    // patch content unavailable/partial instead of reporting unchanged lines as deletions/additions.
    let Some(edits) = shortest_edits(mid_old, mid_new, prefix, |i, j| equal(prefix + i, prefix + j)) else {
        return Some(String::new());
    };

    // Stream hunks directly from the lines within the budget.
    let mut patch = BoundedPatch::new(max_chars);
    let mut rest = edits.as_slice();
    while let Some(first) = rest.first().copied() {
        let more = rest.windows(2).take_while(|pair| pair[1].old.saturating_sub(pair[0].old_end()) <= UNIFIED_CONTEXT * 2).count();
        let (hunk, after) = rest.split_at(more + 1);
        rest = after;
        let last = hunk[more];
        let before = UNIFIED_CONTEXT.min(first.old).min(first.new);
        let trail = UNIFIED_CONTEXT.min(old.len() - last.old_end()).min(new.len() - last.new_end());
        let (old_start, new_start) = (first.old - before, first.new - before);
        let old_end = last.old_end() + trail;
        let (old_count, new_count) = (old_end - old_start, last.new_end() + trail - new_start);
        let start = |start: usize, count: usize| line_offset + start + usize::from(count > 0);
        if !patch.header((start(old_start, old_count), old_count), (start(new_start, new_count), new_count)) {
            // Truncated at a hunk boundary: drop any trailing marker and one content line from the
            // previous complete hunk so `parse_recorded_patch` reliably marks the patch partial.
            while patch.parts.len() > 1 && matches!(patch.parts.last(), Some(Part::NoNewline)) {
                patch.parts.pop();
            }
            if patch.parts.len() <= 1 {
                return Some(String::new());
            }
            patch.parts.pop();
            break;
        }
        if !emit_hunk(&mut patch, &old, &new, hunk, (old_start, new_start), old_end) {
            break;
        }
    }
    (!patch.parts.is_empty()).then(|| patch.finish())
}

/// False when the budget ends inside the hunk.
fn emit_hunk<'a>(patch: &mut BoundedPatch<'a>, old: &PatchLines<'a>, new: &PatchLines<'a>, edits: &[DiffEdit], start: (usize, usize), old_end: usize) -> bool {
    let (mut o, mut n) = start;
    let context = |patch: &mut BoundedPatch<'a>, o: &mut usize, n: &mut usize, until: usize| {
        while *o < until {
            if !patch.line(' ', old.lines[*o], old.lacks_newline(*o) || new.lacks_newline(*n)) {
                return false;
            }
            *o += 1;
            *n += 1;
        }
        true
    };
    for edit in edits {
        if !context(patch, &mut o, &mut n, edit.old) {
            return false;
        }
        let fits = if edit.delete {
            o += 1;
            patch.line('-', old.lines[o - 1], old.lacks_newline(o - 1))
        } else {
            n += 1;
            patch.line('+', new.lines[n - 1], new.lacks_newline(n - 1))
        };
        if !fits {
            return false;
        }
    }
    context(patch, &mut o, &mut n, old_end)
}

/// Build a compact, bounded unified patch from complete before/after file texts
/// (e.g. ACP diff receipts). `None` when nothing changed, "" when the change
/// cannot be shown; `old_text` is `None` for a new file.
pub fn unified_patch_from_texts(old_text: Option<&str>, new_text: &str, max_chars: usize) -> Option<String> {
    let Some(old_text) = old_text else {
        let binary = new_text.contains('\0');
        return Some(if binary { BINARY.to_owned() } else { whole_file_patch(new_text, PatchSide::Add, Some(max_chars)) });
    };
    if old_text == new_text {
        return None;
    }
    if old_text.contains('\0') || new_text.contains('\0') {
        return Some(BINARY.to_owned());
    }
    if new_text.is_empty() {
        return Some(whole_file_patch(old_text, PatchSide::Delete, Some(max_chars)));
    }
    if old_text.is_empty() {
        return Some(whole_file_patch(new_text, PatchSide::Add, Some(max_chars)));
    }

    // Guard multi-megabyte inputs: narrow unchanged prefix/suffix in O(N) without splitting the whole file.
    // Localized edits inside a large file produce exact unified hunks; true multi-megabyte body rewrites
    // return "" so `recorded_edits` preserves the file path and marks content/counts unavailable rather than
    // mislabeling unchanged prefix lines as deletions.
    if longer_than(old_text, new_text, MAX_DIFF_INPUT_CHARS) {
        return match narrow_large_diff_window(old_text, new_text) {
            Some(window) => unified_patch_for_window(window.old, window.new, max_chars, window.line_offset),
            None => Some(String::new()),
        };
    }
    unified_patch_for_window(old_text, new_text, max_chars, 0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PatchFormat {
    Unified,
    Signed,
    Raw,
    #[default]
    Empty,
    Binary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LineKind {
    Context,
    Add,
    Delete,
    Meta,
}

/// `WorkspaceDiffLine`
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDiffLine {
    pub kind: LineKind,
    pub text: String,
    pub clipped: bool,
    pub old_line: Option<i64>,
    pub new_line: Option<i64>,
}

/// `WorkspaceDiffHunk`
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDiffHunk {
    pub header: String,
    pub old_start: i64,
    pub old_lines: i64,
    pub new_start: i64,
    pub new_lines: i64,
    pub lines: Vec<WorkspaceDiffLine>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RecordedPatch {
    pub format: PatchFormat,
    pub hunks: Vec<WorkspaceDiffHunk>,
    /// `None` when the text does not tell.
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub partial: bool,
    pub rows: usize,
    pub bytes: usize,
}

const LINE_CHARS: usize = 4096;

/// `(line.slice(0, 4096), line.length > 4096)`
fn clip(line: &str) -> (String, bool) {
    let clipped = line.len() > LINE_CHARS && len16(line) > LINE_CHARS;
    (if clipped { head16(line, LINE_CHARS) } else { line }.to_owned(), clipped)
}

fn parse_unpositioned(mut result: RecordedPatch, lines: &[&str], limit: usize) -> RecordedPatch {
    let signed = lines.iter().all(|line| line.starts_with([' ', '+', '\\', '-']));
    result.format = if signed { PatchFormat::Signed } else { PatchFormat::Raw };
    // Legacy ACP receipts can be whole old/new sides, not a minimal line diff.
    // Prefixes describe presentation only; counting them would overstate edits.
    result.rows = lines.len() + 1;
    let row = |line: &&str| {
        let kind = match line.chars().next() {
            _ if !signed => LineKind::Meta,
            Some('+') => LineKind::Add,
            Some('-') => LineKind::Delete,
            _ => LineKind::Context,
        };
        let (text, clipped) = clip(if signed { line.get(1..).unwrap_or_default() } else { line });
        WorkspaceDiffLine { kind, text, clipped, old_line: None, new_line: None }
    };
    let lines = lines.iter().take(limit.saturating_sub(1)).map(row).collect();
    result.hunks = vec![WorkspaceDiffHunk { header: String::new(), old_start: 0, old_lines: 0, new_start: 0, new_lines: 0, lines }];
    result
}

fn hunk_header() -> Regex {
    re!(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@", "")
}

/// Old start, old lines, new start, new lines. `Some(None)`: a header with
/// numbers that are no line numbers.
fn coordinates(header: &Regex, line: &str) -> Option<Option<[i64; 4]>> {
    if !line.starts_with("@@ -") {
        return None;
    }
    let found = header.exec(line)?;
    let read = |group: usize| found.get(group).unwrap_or("1").parse::<f64>().ok().and_then(|number| safe_integer(&json!(number)));
    let numbers = (|| Some([read(1)?, read(2)?, read(3)?, read(4)?]))();
    let safe = |start: i64, count: i64| safe_integer(&json!(start + count)).is_some();
    Some(numbers.filter(|[old, old_lines, new, new_lines]| safe(*old, *old_lines) && safe(*new, *new_lines)))
}

/// Reads a patch as an engine reported it. At most `limit` rows are kept, the
/// counts cover all of it.
pub fn parse_recorded_patch(text: &str, limit: usize) -> RecordedPatch {
    let mut result = RecordedPatch { bytes: text.len(), ..RecordedPatch::default() };
    if text.is_empty() {
        return result;
    }
    if text.contains('\0') || re!("(?:^|\\n)(?:Binary files |GIT binary patch)", "").test(text) {
        result.format = PatchFormat::Binary;
        return result;
    }
    let lines = split_patch_lines(text).lines;
    let header = hunk_header();
    if !lines.iter().any(|line| coordinates(&header, line).is_some()) {
        return parse_unpositioned(result, &lines, limit);
    }
    result.format = PatchFormat::Unified;
    let (mut additions, mut deletions) = (0, 0);
    let (mut open, mut old, mut new, mut old_left, mut new_left, mut last_old, mut last_new) = (false, 0, 0, 0, 0, 0, 0);
    for line in lines {
        if let Some(numbers) = coordinates(&header, line) {
            result.partial |= open && (old_left != 0 || new_left != 0);
            let Some([old_start, old_lines, new_start, new_lines]) = numbers else {
                // A corrupt upstream coordinate is text, not an unbounded line number.
                let plain = re!("^@@", "gm").replace_all(text, "@ @");
                return RecordedPatch { partial: true, ..parse_recorded_patch(&plain, limit) };
            };
            (old, new, old_left, new_left) = (old_start, new_start, old_lines, new_lines);
            result.partial |= old < last_old || new < last_new || (old_left > 0 && old == 0) || (new_left > 0 && new == 0);
            (last_old, last_new) = (old + old_left, new + new_left);
            open = true;
            result.rows += 1;
            if result.rows <= limit {
                result.hunks.push(WorkspaceDiffHunk { header: clip(line).0, old_start, old_lines, new_start, new_lines, lines: Vec::new() });
            }
            continue;
        }
        if !open {
            let preamble = line.is_empty() || ["diff ", "index ", "--- ", "+++ "].iter().any(|start| line.starts_with(start));
            result.partial |= !preamble;
            continue;
        }
        let kind = match line.chars().next() {
            Some('\\') => {
                result.partial |= !line.starts_with("\\ No newline");
                continue;
            }
            Some('+') => LineKind::Add,
            Some('-') => LineKind::Delete,
            Some(' ') => LineKind::Context,
            _ => {
                result.partial = true;
                continue;
            }
        };
        let (old_line, new_line) = ((kind != LineKind::Add).then_some(old), (kind != LineKind::Delete).then_some(new));
        if old_line.is_some() {
            old += 1;
            old_left -= 1;
        }
        if new_line.is_some() {
            new += 1;
            new_left -= 1;
        }
        additions += u64::from(kind == LineKind::Add);
        deletions += u64::from(kind == LineKind::Delete);
        result.rows += 1;
        // A row within the limit follows a header within the limit.
        if result.rows <= limit
            && let Some(hunk) = result.hunks.last_mut()
        {
            let (text, clipped) = clip(&line[1..]);
            hunk.lines.push(WorkspaceDiffLine { kind, text, clipped, old_line, new_line });
        }
    }
    result.partial |= open && (old_left != 0 || new_left != 0);
    (result.additions, result.deletions) = (Some(additions), Some(deletions));
    if result.partial {
        for row in result.hunks.iter_mut().flat_map(|hunk| &mut hunk.lines) {
            (row.old_line, row.new_line) = (None, None);
        }
    }
    result
}

/// The counts without the lines.
pub fn recorded_patch_stats(diff: &str) -> RecordedPatch {
    parse_recorded_patch(diff, 0)
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordedEdit<'a> {
    pub entry: &'a RunEntry,
    pub index: usize,
    pub path: &'a str,
    pub diff: &'a str,
    pub partial: bool,
    pub stats: RecordedPatch,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordedEdits<'a> {
    pub edits: Vec<RecordedEdit<'a>>,
    pub unavailable: usize,
    pub child_edits: usize,
    pub partial: bool,
}

pub fn recorded_edits<E: Borrow<RunEntry>>(entries: &[E]) -> RecordedEdits<'_> {
    let mut result = RecordedEdits::default();
    for entry in entries {
        let entry = entry.borrow();
        let changes = entry.changes.as_deref().unwrap_or_default();
        let truncated = entry.truncated == Some(true);
        if entry.scope.is_some() {
            result.child_edits += changes.len();
            continue;
        }
        if entry.status != EntryStatus::Done {
            result.unavailable += changes.len();
            continue;
        }
        if changes.is_empty() {
            let edits_files = re!("^(?:Edit|Write|apply_patch|write_file|edit_file|write_to_file|replace_file_content|multi_replace_file_content)$", "i");
            result.unavailable += usize::from(entry.kind == EntryKind::Tool && edits_files.test(entry.name.as_deref().unwrap_or_default()));
            continue;
        }
        result.partial |= truncated;
        result.unavailable += usize::from(truncated && changes.len() >= 20);
        for (index, change) in changes.iter().enumerate() {
            if change.path.is_empty() || len16(&change.path) >= 2048 || re!(r"[\x00-\x1f\x7f]", "").test(&change.path) {
                result.unavailable += 1;
                result.partial = true;
                continue;
            }
            let protected = is_credential_style_path(&change.path);
            let stats = if protected { RecordedPatch::default() } else { recorded_patch_stats(&change.diff) };
            let empty_evidence = !protected && stats.format == PatchFormat::Empty;
            let partial = stats.partial || truncated || empty_evidence;
            result.unavailable += usize::from(empty_evidence);
            result.partial |= partial;
            // Capture-budget exhaustion can retain proposal content with a final
            // status. No step in a truncated entry is a trusted annotation anchor.
            result.edits.push(RecordedEdit { entry, index, path: &change.path, diff: &change.diff, partial, stats });
        }
    }
    result
}

/// Relative paths may refer to different shell directories: never merge them.
pub fn recorded_file_identity(edit: &RecordedEdit) -> String {
    if re!(r"^(?:\/|[A-Za-z]:[\\/])", "").test(edit.path) { edit.path.to_owned() } else { format!("{}\0{}", edit.entry.seq, edit.path) }
}

/// `{ files, edits, additions, deletions, unavailable, childEdits, partial }`;
/// a count is `null` when one of the edits does not tell.
pub fn summarize_recorded_changes<E: Borrow<RunEntry>>(entries: &[E]) -> Value {
    let result = recorded_edits(entries);
    let files: HashSet<_> = result.edits.iter().map(recorded_file_identity).collect();
    let additions: Option<u64> = result.edits.iter().map(|edit| edit.stats.additions).sum();
    let deletions: Option<u64> = result.edits.iter().map(|edit| edit.stats.deletions).sum();
    json!({
        "files": files.len(),
        "edits": result.edits.len(),
        "additions": additions,
        "deletions": deletions,
        "unavailable": result.unavailable,
        "childEdits": result.child_edits,
        "partial": result.partial || result.edits.iter().any(|edit| edit.partial),
    })
}
