//! What `agy` keeps about a conversation under its brain folder. Everything
//! here reads synchronously and belongs on a blocking thread.
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};

use tb_engine_kit::paths::HOST;
use tb_engine_kit::secret_redaction::redact_secrets;
use tb_js::fs::describe;
use tb_js::json::ValueExt;
use tb_js::string::{head16, is_space, len16, tail16, trim};
use tb_js::{Value, re};

use crate::values::{as_record, first_present, parse_timestamp};

const MAX_SUBAGENT_FILES: usize = 64;
const MAX_SUBAGENT_FILE_BYTES: u64 = 32 * 1024;
const MAX_MESSAGE_FILES: usize = 128;
const MAX_MESSAGE_FILE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct BoundedRead {
    pub text: String,
    pub truncated: bool,
    pub mtime_ms: f64,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptToolCall {
    pub name: String,
    /// An object.
    pub args: Option<Value>,
}

impl TranscriptToolCall {
    pub fn arg(&self, name: &str) -> Option<&Value> {
        self.args.as_ref()?.prop(name)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TranscriptStep {
    pub step_index: f64,
    pub kind: String,
    pub source: Option<String>,
    pub status: String,
    pub created_at: Option<f64>,
    pub model: Option<String>,
    pub input_tokens: Option<f64>,
    pub output_tokens: Option<f64>,
    pub cached_tokens: Option<f64>,
    pub thinking: Option<String>,
    pub content: Option<String>,
    pub tool_calls: Vec<TranscriptToolCall>,
}

impl TranscriptStep {
    pub fn is_planner(&self) -> bool {
        self.kind == "PLANNER_RESPONSE"
    }
    pub fn is_generic(&self) -> bool {
        self.kind == "GENERIC"
    }
    pub fn failed(&self) -> bool {
        matches!(self.status.as_str(), "ERROR" | "FAILED")
    }
    /// The content, trimmed, if there is any.
    pub fn text(&self) -> Option<&str> {
        self.content.as_deref().map(trim).filter(|text| !text.is_empty())
    }
}

/// A step index as the key of a map.
pub fn step_key(index: f64) -> u64 {
    (index + 0.0).to_bits()
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParentMessage {
    pub sender: String,
    pub timestamp: f64,
    pub content: String,
    pub title: Option<String>,
    pub tool_name: Option<String>,
    /// An object.
    pub tool_args: Option<Value>,
    pub step_index: Option<f64>,
}

impl ParentMessage {
    pub fn arg(&self, name: &str) -> Option<&Value> {
        self.tool_args.as_ref()?.prop(name)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SubagentMeta {
    pub conversation_id: String,
    pub type_name: Option<String>,
    pub role: Option<String>,
    pub state: String,
    pub spawn_step_index: Option<f64>,
    pub mtime_ms: f64,
}

pub fn is_safe_segment(value: &str) -> bool {
    re!(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$").test(value)
}

fn is_control(ch: char) -> bool {
    matches!(ch, '\0'..='\x1f' | '\x7f'..='\u{9f}')
}

pub fn clean_single_line(value: &str, max: usize) -> String {
    let redacted = redact_secrets(value);
    let mut line = String::with_capacity(redacted.len());
    for part in redacted.split(|ch| is_control(ch) || is_space(ch)).filter(|part| !part.is_empty()) {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(part);
    }
    head16(&line, max).to_owned()
}

fn cleaned_lines(value: &str) -> String {
    let unified = unix_lines(&redact_secrets(value));
    let cleaned: String = unified.chars().map(|ch| if is_control(ch) && !matches!(ch, '\t' | '\n') { ' ' } else { ch }).collect();
    trim(&cleaned).to_owned()
}

/// `text.replace(/\r\n?/g, "\n")`
pub fn unix_lines(text: &str) -> String {
    if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text.to_owned() }
}

pub fn clean_multiline(value: &str, max: usize) -> String {
    head16(&cleaned_lines(value), max).to_owned()
}

/// The end of the text, and whether something was cut off before it.
pub fn clean_multiline_tail(value: &str, max: usize) -> (String, bool) {
    let cleaned = cleaned_lines(value);
    if len16(&cleaned) <= max { (cleaned, false) } else { (tail16(&cleaned, max).to_owned(), true) }
}

pub fn non_empty_line(value: Option<&Value>, max: usize) -> Option<String> {
    Some(clean_single_line(value?.as_str()?, max)).filter(|line| !line.is_empty())
}

/// `path.resolve(base, ...segments)` as long as that is inside `base`.
fn inside(base: &str, segments: &[&str]) -> Option<String> {
    let root = HOST.resolve(&[base]);
    let target = HOST.resolve(&[&[root.as_str()], segments].concat());
    is_below(&root, &target).then_some(target)
}

pub(super) fn is_below(root: &str, target: &str) -> bool {
    let relative = HOST.relative(root, target);
    !relative.is_empty() && !relative.starts_with("..") && !HOST.is_absolute(&relative)
}

pub fn resolve_session_dir(brain_dir: &str, session_id: &str) -> Option<String> {
    is_safe_segment(session_id).then(|| inside(brain_dir, &[session_id])).flatten()
}

pub fn resolve_system_path(session_dir: &str, segments: &[&str]) -> Option<String> {
    let safe = segments.iter().all(|segment| is_safe_segment(segment));
    safe.then(|| inside(&HOST.resolve(&[session_dir, ".system_generated"]), segments)).flatten()
}

pub(super) fn resolve_within(base_dir: &str, name: &str) -> Option<String> {
    is_safe_segment(name).then(|| inside(base_dir, &[name])).flatten()
}

pub fn read_bounded_text(file: &str, max_bytes: u64, from_tail: bool) -> Option<BoundedRead> {
    let mut handle = File::open(file).ok()?;
    let info = describe(&handle.metadata().ok()?);
    if !info.is_file {
        return None;
    }
    let (mtime_ms, size) = (info.mtime_ms, info.size);
    let truncated = size > max_bytes;
    let length = size.min(max_bytes);
    if truncated && from_tail {
        handle.seek(SeekFrom::Start(size - length)).ok()?;
    }
    let mut bytes = Vec::with_capacity(length as usize);
    handle.take(length).read_to_end(&mut bytes).ok()?;
    let mut text = String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
    if truncated
        && from_tail
        && let Some(newline) = text.find('\n').filter(|newline| newline + 1 < text.len())
    {
        text.drain(..=newline);
    }
    Some(BoundedRead { text, truncated, mtime_ms, size })
}

fn decode_transcript_tool_arg_value(value: &Value) -> Value {
    let Some(text) = value.as_str().map(trim) else { return value.clone() };
    let between = |open: char, close: char| text.starts_with(open) && text.ends_with(close);
    let is_json = (between('"', '"') && text.len() >= 2)
        || between('{', '}')
        || between('[', ']')
        || matches!(text, "true" | "false" | "null")
        || re!(r"^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$").test(text);
    let decoded = if is_json { tb_js::json::parse(text).ok() } else { None };
    decoded.unwrap_or_else(|| value.clone())
}

fn decode_transcript_tool_args(raw: Option<&Value>) -> Option<Value> {
    let record = as_record(raw)?.as_object()?;
    Some(Value::Object(record.iter().map(|(key, value)| (key.clone(), decode_transcript_tool_arg_value(value))).collect()))
}

pub fn unwrap_json_string_literal(raw: &str) -> String {
    let trimmed = trim(raw);
    // Keep original text when not a valid JSON string literal.
    let parsed = if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') { tb_js::json::parse(trimmed).ok() } else { None };
    match parsed {
        Some(Value::String(text)) => text,
        _ => raw.to_owned(),
    }
}

pub(super) fn parse_transcript_jsonl(raw: &str) -> Vec<TranscriptStep> {
    let mut steps: Vec<TranscriptStep> = Vec::new();
    for line in raw.split('\n').map(trim).filter(|line| !line.is_empty()) {
        let Ok(record @ Value::Object(_)) = tb_js::json::parse(line) else { continue };
        let text = |key: &str| record.str_prop(key).map(str::to_owned);
        let number = |key: &str| record.prop(key).and_then(Value::as_f64);
        let calls = record.arr_prop("tool_calls").into_iter().flatten().filter_map(|call| {
            let name = trim(call.str_prop("name")?);
            (!name.is_empty()).then(|| TranscriptToolCall { name: name.to_owned(), args: decode_transcript_tool_args(call.prop("args")) })
        });
        steps.push(TranscriptStep {
            step_index: number("step_index").unwrap_or(steps.len() as f64),
            kind: text("type").unwrap_or_default(),
            source: text("source"),
            status: record.str_prop("status").unwrap_or("").to_uppercase(),
            created_at: parse_timestamp(first_present(&record, &["created_at", "createdAt"])),
            model: record.str_prop("model").map(trim).filter(|model| !model.is_empty()).map(str::to_owned),
            input_tokens: number("input_tokens"),
            output_tokens: number("output_tokens"),
            cached_tokens: number("cache_read_tokens"),
            thinking: text("thinking").filter(|thinking| !trim(thinking).is_empty()),
            content: text("content"),
            tool_calls: calls.collect(),
        });
    }
    steps
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionTranscript {
    pub steps: Vec<TranscriptStep>,
    pub truncated: bool,
    pub mtime_ms: f64,
    pub size: u64,
}

pub fn read_session_transcript(brain_dir: &str, session_id: &str, max_bytes: u64) -> Option<SessionTranscript> {
    let dir = resolve_session_dir(brain_dir, session_id)?;
    let read = read_bounded_text(&resolve_system_path(&dir, &["logs", "transcript.jsonl"])?, max_bytes, true)?;
    Some(SessionTranscript { steps: parse_transcript_jsonl(&read.text), truncated: read.truncated, mtime_ms: read.mtime_ms, size: read.size })
}

pub(crate) fn file_names(directory: &str) -> Vec<String> {
    let entries = fs::read_dir(directory).into_iter().flatten().filter_map(Result::ok);
    let mut names: Vec<String> = entries.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// The newest JSON files of a folder, parsed, with their time.
fn newest_records(directory: &str, ignored: &str, most: usize, max_bytes: u64) -> Vec<(Value, f64)> {
    let wanted = |name: &String| name.ends_with(".json") && name != ignored && is_safe_segment(name);
    let mut files: Vec<(String, f64)> = file_names(directory)
        .into_iter()
        .filter(wanted)
        .filter_map(|name| {
            let path = resolve_within(directory, &name)?;
            let info = describe(&fs::metadata(&path).ok()?);
            info.is_file.then_some((path, info.mtime_ms))
        })
        .collect();
    files.sort_by(|(_, a), (_, b)| b.total_cmp(a));
    files.truncate(most);
    let read = |(path, _): (String, f64)| {
        let read = read_bounded_text(&path, max_bytes, false)?;
        Some((tb_js::json::parse(&read.text).ok().filter(Value::is_object)?, read.mtime_ms))
    };
    files.into_iter().filter_map(read).collect()
}

pub fn read_parent_messages(session_dir: &str) -> Vec<ParentMessage> {
    let Some(directory) = resolve_system_path(session_dir, &["messages"]) else { return Vec::new() };
    let records = newest_records(&directory, "read.json", MAX_MESSAGE_FILES, MAX_MESSAGE_FILE_BYTES);
    let mut messages: Vec<ParentMessage> = records
        .iter()
        .filter_map(|(record, mtime_ms)| {
            let sender = record.str_prop("sender").map(trim).filter(|sender| !sender.is_empty())?;
            let source = as_record(record.prop("sourceMetadata"));
            let call = as_record(source.and_then(|source| as_record(source.prop("tool"))?.prop("toolCall")));
            let encoded = call.and_then(|call| call.str_prop("argumentsJson")).filter(|text| !trim(text).is_empty());
            let tool_args = match encoded {
                Some(text) => tb_js::json::parse(text).ok().filter(Value::is_object),
                None => as_record(call.and_then(|call| call.prop("args"))).cloned(),
            };
            Some(ParentMessage {
                sender: sender.to_owned(),
                timestamp: parse_timestamp(first_present(record, &["timestamp", "createdAt", "created_at"])).unwrap_or(*mtime_ms),
                content: record.str_prop("content").unwrap_or("").to_owned(),
                title: non_empty_line(as_record(record.prop("renderDetails")).and_then(|details| details.prop("messageTitle")), 300),
                tool_name: call.and_then(|call| call.str_prop("name")).map(|name| trim(name).to_owned()),
                tool_args,
                step_index: source.and_then(|source| source.prop("stepIndex")).and_then(Value::as_f64),
            })
        })
        .collect();
    messages.sort_by(|a, b| a.timestamp.total_cmp(&b.timestamp));
    messages
}

pub fn read_subagent_meta_files(session_dir: &str) -> Vec<SubagentMeta> {
    let Some(directory) = resolve_system_path(session_dir, &["subagents"]) else { return Vec::new() };
    let records = newest_records(&directory, "", MAX_SUBAGENT_FILES, MAX_SUBAGENT_FILE_BYTES);
    let mut metas: Vec<SubagentMeta> = records
        .iter()
        .filter_map(|(record, mtime_ms)| {
            let conversation_id = record.str_prop("conversationId").map(trim).filter(|id| is_safe_segment(id))?;
            let descriptor = as_record(record.prop("subagentDescriptor"));
            Some(SubagentMeta {
                conversation_id: conversation_id.to_owned(),
                type_name: non_empty_line(descriptor.and_then(|descriptor| descriptor.prop("typeName")), 128),
                role: non_empty_line(descriptor.and_then(|descriptor| descriptor.prop("role")), 64),
                state: trim(record.str_prop("state").unwrap_or("")).to_uppercase(),
                spawn_step_index: record.prop("spawnStepIndex").and_then(Value::as_f64),
                mtime_ms: *mtime_ms,
            })
        })
        .collect();
    let order = |meta: &SubagentMeta| meta.spawn_step_index.unwrap_or(9_007_199_254_740_991.0);
    metas.sort_by(|a, b| order(a).total_cmp(&order(b)).then(a.mtime_ms.total_cmp(&b.mtime_ms)));
    metas
}

/// Used where the original writes `JSON.stringify(value)` for people to read.
pub(crate) fn result_text(value: &Value, pretty: bool) -> String {
    match value {
        Value::String(text) => text.clone(),
        value if pretty => tb_js::json::stringify_pretty(value),
        value => tb_js::json::stringify(value),
    }
}
