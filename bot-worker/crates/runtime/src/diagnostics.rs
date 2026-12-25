//! `src/runtime/diagnostics.ts`: one page of the retained logs of a Bot.
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};

use tb_js::hash::Sha256Stream;
use tb_js::json::{self, Map, Value, ValueExt};
use tb_js::string::{compare_code_units, head16, trim};
use tb_js::z::Schema;
use tb_js::{Res, blocking, obj, path, time};
use tb_protocol::diagnostics::diagnostic_query_schema;
use tb_state::audit_log_schema::audit_event_schema;
use tb_state::log_redaction::redact_log_metadata;
use tb_state::log_rotation::DEFAULT_ROTATE_OPTIONS;
use tb_state::secret_redaction::redact_secrets;
use tb_state::timeline_log::{TimelineEvent, summarize_timeline_events};
use tb_state::timeline_log_schema::timeline_event_schema;

use tb_engine_kit::file_times::identity;

const MAX_LINE_BYTES: usize = 256 * 1024;
const MAX_NAMES: usize = 200;

/// `diagnosticQuerySchema`; an empty filter filters nothing.
struct Query {
    timeline: bool,
    kind: Option<String>,
    outcome: Option<String>,
    channel: Option<String>,
    chat: Option<String>,
    search: Option<String>,
    from: Option<i64>,
    to: Option<i64>,
    before: Option<String>,
    limit: usize,
}

impl Query {
    fn parse(raw: &Value) -> Res<Self> {
        let query = diagnostic_query_schema().parse(raw)?;
        let text = |key: &str| query.str_prop(key).filter(|text| !text.is_empty()).map(str::to_owned);
        Ok(Self {
            timeline: query.str_prop("source") == Some("timeline"),
            kind: text("type"),
            outcome: text("outcome"),
            channel: text("channel"),
            chat: text("chat"),
            search: text("search").map(|search| search.to_lowercase()),
            from: query.str_prop("from").and_then(time::parse),
            to: query.str_prop("to").and_then(time::parse),
            before: text("before"),
            limit: query.i64_prop("limit").and_then(|limit| usize::try_from(limit).ok()).unwrap_or(30),
        })
    }
}

/// `String(value ?? "")`
fn text_of(value: Option<&Value>) -> Cow<'_, str> {
    value.filter(|value| !value.is_null()).map_or("".into(), |value| json::to_text(Some(value)))
}

/// Display limits keep a 50-row page comfortably below the 1 MiB RPC frame.
/// Redact the complete value before shortening it; never cut a secret assignment
/// in half before the shared scrubber has seen it. The second value says
/// whether something is missing.
fn display(text: &str, max: usize) -> (String, bool) {
    let is_control = |char| matches!(char, '\0'..='\x08' | '\x0b' | '\x0c' | '\x0e'..='\x1f' | '\x7f'..='\u{9f}');
    let clean = redact_secrets(text).replace(is_control, " ");
    let shown = head16(&clean, max).to_owned();
    let truncated = shown.len() < clean.len();
    (shown, truncated)
}

/// `raw.first ?? raw.second`
fn either<'a>(raw: &'a Map<String, Value>, first: &str, second: &str) -> Option<&'a Value> {
    raw.get(first).filter(|value| !value.is_null()).or_else(|| raw.get(second))
}

const TIMESTAMP: usize = 40;
const TYPE: usize = 160;
const OUTCOME: usize = 80;
const CHANNEL: usize = 40;
const CONVERSATION: usize = 200;
const CHAT_ID: usize = 40;

/// A conversation of the App, whatever channel its log line names.
fn is_app(conversation: &str) -> bool {
    conversation.starts_with("lark:gw_")
}

/// `diagnosticEvent`: the row a client shows.
fn diagnostic_event(raw: &Map<String, Value>, id: &str) -> Value {
    let mut truncated = false;
    let mut text = |value: &str, max: usize| {
        let (shown, cut) = display(value, max);
        truncated |= cut;
        shown
    };
    let metadata = json::stringify(&raw.get("metadata").and_then(Value::as_object).map(redact_log_metadata).unwrap_or_default());
    let conversation = text(&text_of(either(raw, "conversationKey", "chatId")), CONVERSATION);
    let mut event = obj! {
        "id": id,
        "timestamp": text(&text_of(raw.get("timestamp")), TIMESTAMP),
        "type": text(&text_of(raw.get("type")), TYPE),
        "outcome": text(&text_of(raw.get("outcome")), OUTCOME),
        "channel": if is_app(&conversation) { "gateway".to_owned() } else { text(&text_of(raw.get("channel")), CHANNEL) },
        "conversation": conversation,
        "chatId": text(&text_of(raw.get("chatId")), CHAT_ID),
        "actor": text(&text_of(either(raw, "actor", "userId")), 120),
        "detail": text(&text_of(raw.get("detail")), 1800),
        "metadata": text(&metadata, 2000),
        "truncated": false,
    };
    event["truncated"] = truncated.into();
    event
}

/// The short texts every record is filtered by. A log repeats a few of them
/// all the time, so each is scrubbed once.
#[derive(Default)]
struct ShortTexts(HashMap<(usize, String), String>);

impl ShortTexts {
    fn get(&mut self, value: Option<&Value>, max: usize) -> String {
        let text = text_of(value);
        if text.len() > 512 {
            return display(&text, max).0;
        }
        let key = (max, text.into_owned());
        if let Some(known) = self.0.get(&key) {
            return known.clone();
        }
        let shown = display(&key.1, max).0;
        self.0.insert(key, shown.clone());
        shown
    }
}

/// Up to 200 different names; the page shows them sorted.
#[derive(Default)]
struct Names(HashSet<String>);

impl Names {
    fn add(&mut self, name: &str) {
        if self.0.len() < MAX_NAMES && !self.0.contains(name) {
            self.0.insert(name.to_owned());
        }
    }
    fn sorted(self) -> Vec<String> {
        let mut names: Vec<String> = self.0.into_iter().collect();
        names.sort_by(|a, b| compare_code_units(a, b));
        names
    }
}

/// `DiagnosticAccumulator`. Keeps the raw records of one page only; a record is
/// turned into a row when the page is complete.
struct Accumulator {
    query: Query,
    texts: ShortTexts,
    warnings: Vec<String>,
    total: usize,
    matched: usize,
    eligible: usize,
    reached: bool,
    rows: VecDeque<(String, Map<String, Value>)>,
    counts: Map<String, Value>,
    types: Names,
    outcomes: Names,
    channels: Names,
    last_success_at: Option<String>,
    last_error_at: Option<String>,
}

impl Accumulator {
    fn new(query: Query) -> Self {
        Self {
            query,
            texts: ShortTexts::default(),
            warnings: Vec::new(),
            total: 0,
            matched: 0,
            eligible: 0,
            reached: false,
            rows: VecDeque::new(),
            counts: Map::new(),
            types: Names::default(),
            outcomes: Names::default(),
            channels: Names::default(),
            last_success_at: None,
            last_error_at: None,
        }
    }

    fn add(&mut self, id: String, raw: Map<String, Value>) {
        let kind = self.texts.get(raw.get("type"), TYPE);
        let outcome = self.texts.get(raw.get("outcome"), OUTCOME);
        let conversation = self.texts.get(either(&raw, "conversationKey", "chatId"), CONVERSATION);
        let channel = if is_app(&conversation) { "gateway".to_owned() } else { self.texts.get(raw.get("channel"), CHANNEL) };
        self.total += 1;
        self.types.add(&kind);
        for (names, name) in [(&mut self.outcomes, &outcome), (&mut self.channels, &channel)] {
            if !name.is_empty() {
                names.add(name);
            }
        }
        self.reached |= self.query.before.as_ref() == Some(&id);

        let query = &self.query;
        let differs = |wanted: &Option<String>, value: &str| wanted.as_deref().is_some_and(|wanted| wanted != value);
        if differs(&query.kind, &kind) || differs(&query.outcome, &outcome) || differs(&query.channel, &channel) {
            return;
        }
        if differs(&query.chat, &conversation) && differs(&query.chat, &self.texts.get(raw.get("chatId"), CHAT_ID)) {
            return;
        }
        // The schema leaves canonical timestamps only, which need no scrubbing.
        let timestamp = raw.get("timestamp").and_then(Value::as_str).unwrap_or("").to_owned();
        let at = time::parse(&timestamp);
        if query.from.is_some_and(|from| at.is_none_or(|at| at < from)) || query.to.is_some_and(|to| at.is_none_or(|at| at > to)) {
            return;
        }
        if let Some(search) = &query.search
            && !json::stringify(&redact_log_metadata(&raw)).to_lowercase().contains(search)
        {
            return;
        }

        self.matched += 1;
        if !timestamp.is_empty() {
            match outcome.as_str() {
                "success" => self.last_success_at = Some(timestamp),
                "error" => self.last_error_at = Some(timestamp),
                _ => {}
            }
        }
        if self.query.timeline {
            self.count(&raw);
        }
        if !self.reached {
            self.eligible += 1;
            self.rows.push_back((id, raw));
            if self.rows.len() > self.query.limit {
                self.rows.pop_front();
            }
        }
    }

    /// Every counter of the summary appears as soon as one record matched.
    fn count(&mut self, raw: &Map<String, Value>) {
        // All that decides about the counters.
        let event = obj! { "type" ?: raw.get("type").cloned(), "metadata" ?: raw.get("metadata").cloned() };
        let Ok(event) = serde_json::from_value::<TimelineEvent>(event) else { return };
        let Ok(Value::Object(summary)) = serde_json::to_value(summarize_timeline_events(&[event])) else { return };
        for (key, value) in summary {
            if key != "totalEvents"
                && let Some(value) = value.as_u64()
            {
                let count = self.counts.entry(key).or_insert(0.into());
                *count = (count.as_u64().unwrap_or(0) + value).into();
            }
        }
    }

    /// `DiagnosticPage`
    fn finish(self, missing: bool) -> Value {
        let expired = self.query.before.is_some() && !self.reached;
        let mut rows = self.rows;
        if expired {
            rows.clear();
        }
        let events: Vec<Value> = rows.iter().rev().map(|(id, raw)| diagnostic_event(raw, id)).collect();
        // The rows are in the order of the log, the page shows the newest first.
        let next = rows.front().filter(|_| self.eligible > rows.len()).map(|(id, _)| id.as_str());
        obj! {
            "events": events,
            "next": next,
            "generatedAt": time::now_iso(),
            "total": self.total,
            "matched": self.matched,
            "counts": self.counts,
            "lastSuccessAt" ?: self.last_success_at,
            "lastErrorAt" ?: self.last_error_at,
            "types": self.types.sorted(),
            "outcomes": self.outcomes.sorted(),
            "channels": self.channels.sorted(),
            "warnings": self.warnings,
            "missing": missing,
            "cursorExpired": expired,
        }
    }
}

/// Lines that could not be used.
#[derive(Default)]
struct Skipped {
    invalid: usize,
    oversized: usize,
    incomplete: usize,
}

/// One log file as far as it was written when it was opened.
struct Retained {
    file: File,
    identity: String,
    size: u64,
}

impl Retained {
    /// `None` for a file that is already in the list under another name.
    fn open(file_path: &str, seen: &mut HashSet<String>) -> io::Result<Option<Self>> {
        let file = tb_js::fs::open_no_follow(file_path)?;
        let info = file.metadata()?;
        if !info.is_file() {
            return Err(io::Error::other("not_regular"));
        }
        let identity = identity(&file)?;
        Ok(seen.insert(identity.clone()).then(|| Self { file, identity, size: info.len() }))
    }

    fn read(self, schema: &Schema, result: &mut Accumulator, skipped: &mut Skipped) -> io::Result<()> {
        let Self { file, identity, size } = self;
        let mut input = BufReader::with_capacity(64 * 1024, file.take(size));
        // `carry` is the start of a line that began in an earlier chunk.
        let (mut carry, mut offset, mut line_start, mut skipping) = (Vec::new(), 0_u64, 0_u64, false);
        loop {
            let chunk = input.fill_buf()?;
            if chunk.is_empty() {
                skipped.incomplete += usize::from(offset < size);
                break;
            }
            let mut start = 0;
            while let Some(length) = chunk[start..].iter().position(|byte| *byte == b'\n') {
                let part = &chunk[start..start + length];
                if !skipping {
                    if carry.len() + part.len() > MAX_LINE_BYTES {
                        skipped.oversized += 1;
                    } else if carry.is_empty() {
                        read_line(part, &format!("{identity}:{line_start}:"), schema, result, skipped);
                    } else {
                        carry.extend_from_slice(part);
                        read_line(&carry, &format!("{identity}:{line_start}:"), schema, result, skipped);
                    }
                }
                carry.clear();
                skipping = false;
                start += length + 1;
                line_start = offset + start as u64;
            }
            if !skipping {
                carry.extend_from_slice(&chunk[start..]);
                if carry.len() > MAX_LINE_BYTES {
                    skipped.oversized += 1;
                    carry.clear();
                    skipping = true;
                }
            }
            let read = chunk.len();
            offset += read as u64;
            input.consume(read);
        }
        skipped.incomplete += usize::from(!carry.is_empty() || skipping);
        Ok(())
    }
}

fn read_line(line: &[u8], place: &str, schema: &Schema, result: &mut Accumulator, skipped: &mut Skipped) {
    let text = String::from_utf8_lossy(line);
    if trim(&text).is_empty() {
        return;
    }
    let valid = json::parse(&text).ok().and_then(|parsed| schema.safe_parse(Some(&parsed)).ok().flatten());
    let Some(Value::Object(raw)) = valid else {
        skipped.invalid += 1;
        return;
    };
    let mut hash = Sha256Stream::default();
    hash.update(place);
    hash.update(line);
    let mut id = hash.hex();
    id.truncate(32);
    result.add(id, raw);
}

fn read_retained(state_dir: &str, query: Query) -> Value {
    let base = path::join(&[state_dir, if query.timeline { "timeline.log.jsonl" } else { "audit.log.jsonl" }]);
    let schema = if query.timeline { timeline_event_schema() } else { audit_event_schema() };
    let mut result = Accumulator::new(query);
    let (mut files, mut seen, mut skipped) = (Vec::new(), HashSet::new(), Skipped::default());
    for index in 0..=DEFAULT_ROTATE_OPTIONS.keep_count {
        let (file_path, name) = match index {
            0 => (base.clone(), "当前日志".to_owned()),
            _ => (format!("{base}.{index}"), format!("轮转日志 {index}")),
        };
        match Retained::open(&file_path, &mut seen) {
            Ok(file) => files.extend(file),
            Err(error) if tb_js::fs::is_missing(&tb_js::fs::io_error(&error, "open", None)) => {}
            Err(_) => result.warnings.push(format!("无法读取{name}，统计可能不完整。")),
        }
    }
    let missing = files.is_empty();
    for file in files.into_iter().rev() {
        if file.read(&schema, &mut result, &mut skipped).is_err() {
            result.warnings.push("读取日志时发生错误，统计可能不完整。".to_owned());
        }
    }
    let Skipped { invalid, oversized, incomplete } = skipped;
    if invalid > 0 {
        result.warnings.push(format!("已跳过 {invalid} 条格式损坏的记录。"));
    }
    if oversized > 0 {
        result.warnings.push(format!("已跳过 {oversized} 条超过 256 KiB 的记录。"));
    }
    if incomplete > 0 {
        result.warnings.push(format!("有 {incomplete} 处记录尚未写完或日志读取中发生变化，请刷新。"));
    }
    result.finish(missing)
}

/// Read retained files through fixed handles, bounded chunks/lines and no child
/// symlinks. Appends after opening belong to the next refresh. Keep only one page
/// in memory; summaries still include every valid retained event.
///
/// Up to 60 MB of JSON, so it does not run on the thread of the Bot.
pub async fn read_bot_diagnostics(state_dir: &str, raw: &Value) -> Res<Value> {
    let query = Query::parse(raw)?;
    let state_dir = state_dir.to_owned();
    blocking(move || read_retained(&state_dir, query)).await
}

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod tests;
