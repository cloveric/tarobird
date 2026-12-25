//! What an `agy` process prints with `--output-format stream-json`: lines,
//! and what the events of one turn amount to. A kept worker and a one-shot
//! command read them alike.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use tb_engine_api::errors::{INCOMPLETE_RESPONSE, Incomplete, incomplete};
use tb_engine_api::{AdapterUsage, EngineStreamEvent, EventSink, ResultEvent, TextEvent, ToolProgress, ToolResult, ToolUse};
use tb_engine_kit::child::Exit;
use tb_engine_kit::engine_children::EngineChildren;
use tb_engine_kit::text_decoder::Utf8Decoder;
use tb_engine_kit::usage_pricing::antigravity_usage;
use tb_js::json::{ValueExt, safe_integer, to_text};
use tb_js::string::{head16, is_uuid, len16, tail16, trim};
use tb_js::{JsError, Res, Value, bail, json, re};

const MAX_PROTOCOL_LINE_BYTES: usize = 64 * 1024 * 1024;
const MAX_STDERR_DIAGNOSTIC_BYTES: usize = 4 * 1024;
const DEFAULT_TOOL_NAME: &str = "Antigravity tool";

/// `asRecord`: an array is an object without the expected names.
pub fn record(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| value.is_object() || value.is_array())
}

/// The lines of standard output.
#[derive(Default)]
pub struct Lines {
    decoder: Utf8Decoder,
    pending: String,
}

impl Lines {
    pub fn decode(&mut self, chunk: &[u8]) -> String {
        self.decoder.write(chunk)
    }

    fn complete(&mut self, text: &str) -> Vec<String> {
        let mut lines = Vec::new();
        let mut rest = text;
        while let Some((line, after)) = rest.split_once('\n') {
            rest = after;
            let mut line = if self.pending.is_empty() { line.to_owned() } else { std::mem::take(&mut self.pending) + line };
            if line.ends_with('\r') {
                line.pop();
            }
            lines.push(line);
        }
        self.pending.push_str(rest);
        lines
    }
}

fn check_size(line: &str) -> Res {
    if line.len() > MAX_PROTOCOL_LINE_BYTES {
        bail!("Antigravity structured output exceeded maximum line size");
    }
    Ok(())
}

fn read_line(line: &str, handle: impl FnOnce(&Value) -> Res) -> Res {
    if trim(line).is_empty() {
        return Ok(());
    }
    check_size(line)?;
    match json::parse(line) {
        Ok(parsed) if record(Some(&parsed)).is_some() => handle(&parsed),
        _ => Err(JsError::new("Antigravity emitted invalid structured output")),
    }
}

/// Hands on the events that `text` completes.
pub fn read_events(lines: &RefCell<Lines>, text: &str, handle: impl Fn(&Value) -> Res) -> Res {
    if text.is_empty() {
        return Ok(());
    }
    let complete = lines.borrow_mut().complete(text);
    for line in complete {
        read_line(&line, &handle)?;
    }
    check_size(&lines.borrow().pending)
}

/// The process has ended: its last line may lack a line feed.
pub fn read_rest(lines: &RefCell<Lines>, handle: impl Fn(&Value) -> Res) -> Res {
    let rest = lines.borrow_mut().decoder.end();
    read_events(lines, &rest, &handle)?;
    let line = std::mem::take(&mut lines.borrow_mut().pending);
    read_line(line.strip_suffix('\r').unwrap_or(&line), handle)
}

/// The beginning and the end of standard error.
#[derive(Default)]
pub struct Diagnostic {
    decoder: Utf8Decoder,
    text: String,
}

impl Diagnostic {
    pub fn push(&mut self, chunk: &[u8]) {
        let text = self.decoder.write(chunk);
        if !text.is_empty() {
            self.append(&text);
        }
    }

    pub fn end(&mut self) {
        let text = self.decoder.end();
        self.append(&text);
    }

    pub fn clear(&mut self) {
        self.text.clear();
    }

    pub fn text(&self) -> &str {
        trim(&self.text)
    }

    fn append(&mut self, text: &str) {
        self.text.push_str(text);
        if self.text.len() > MAX_STDERR_DIAGNOSTIC_BYTES {
            let half = MAX_STDERR_DIAGNOSTIC_BYTES / 2;
            self.text = format!("{}\n[... output elided ...]\n{}", head16(&self.text, half), tail16(&self.text, half));
        }
    }

    pub fn describe_exit(&self, exit: Exit) -> String {
        let ended = match (exit.signal, exit.code) {
            (Some(signal), _) => format!("antigravity exited with signal {signal}"),
            (None, Some(code)) => format!("antigravity exited with code {code}"),
            (None, None) => "antigravity exited with code null".to_owned(),
        };
        if self.text().is_empty() { ended } else { format!("{}\n{ended}", self.text()) }
    }
}

pub fn read_conversation_id(value: Option<&Value>) -> Option<String> {
    let normalized = trim(value?.as_str()?).to_lowercase();
    is_uuid(&normalized).then_some(normalized)
}

fn read_usage(value: Option<&Value>) -> Option<AdapterUsage> {
    let usage = record(value)?;
    let number = |key: &str| usage.f64_prop(key).filter(|value| *value >= 0.0).unwrap_or(0.0) as u64;
    Some(AdapterUsage {
        input_tokens: number("input_tokens"),
        output_tokens: number("output_tokens"),
        cached_tokens: Some(number("cache_read_tokens")),
        cost_usd: None,
        ..AdapterUsage::default()
    })
}

fn stringify_tool_value(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        value => Some(json::stringify(value)),
    }
}

/// `Number.isInteger(value)`
fn integer(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value.as_i64().or_else(|| value.as_f64().filter(|value| value.fract() == 0.0).map(|value| value as i64))
}

fn interrupted(message: impl Into<String>) -> JsError {
    incomplete(message, Incomplete::INTERRUPTED)
}

#[derive(Default)]
struct Seen {
    context_checkpoints: HashMap<i64, &'static str>,
    result_text: String,
    result_seen: bool,
    final_agent_response_seen: bool,
    tool_seen_after_final_agent_response: bool,
    tool_step_seen: bool,
    step_usage: HashMap<i64, AdapterUsage>,
    emitted_tools: HashMap<i64, String>,
    tool_progress: HashMap<i64, String>,
    completed_tools: HashSet<i64>,
    active_commands: HashSet<i64>,
}

/// The answer, tools and usage of one turn, reported while they arrive.
pub struct TurnStream {
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
    pub on_engine_event: Option<EventSink>,
    pricing_model: Option<String>,
    streamed_text: RefCell<String>,
    seen: RefCell<Seen>,
    children: EngineChildren,
}

impl TurnStream {
    pub fn new(on_progress: Option<Rc<dyn Fn(&str)>>, on_engine_event: Option<EventSink>, children: EngineChildren, pricing_model: Option<String>) -> Self {
        Self { on_progress, on_engine_event, pricing_model, streamed_text: RefCell::default(), seen: RefCell::default(), children }
    }

    /// Observers are best-effort and cannot fail the engine turn.
    pub fn emit(&self, event: EngineStreamEvent) {
        if let Some(handler) = &self.on_engine_event {
            handler(event);
        }
    }

    pub fn result_seen(&self) -> bool {
        self.seen.borrow().result_seen
    }

    pub fn result_text(&self) -> String {
        trim(&self.seen.borrow().result_text).to_owned()
    }

    pub fn has_active_commands(&self) -> bool {
        !self.seen.borrow().active_commands.is_empty()
    }

    fn has_text(&self) -> bool {
        !trim(&self.streamed_text.borrow()).is_empty()
    }

    /// Tools ran or text arrived: the turn may have had effects.
    pub fn has_worked(&self) -> bool {
        self.seen.borrow().tool_step_seen || self.has_text()
    }

    pub fn usage(&self) -> Option<AdapterUsage> {
        let seen = self.seen.borrow();
        if seen.step_usage.is_empty() {
            return None;
        }
        let sum = |part: fn(&AdapterUsage) -> u64| seen.step_usage.values().map(part).fold(0, u64::saturating_add);
        let total = AdapterUsage {
            input_tokens: sum(|usage| usage.input_tokens),
            output_tokens: sum(|usage| usage.output_tokens),
            cached_tokens: Some(sum(|usage| usage.cached_tokens.unwrap_or(0))),
            ..AdapterUsage::default()
        };
        Some(antigravity_usage(total, self.pricing_model.as_deref(), None))
    }

    /// A failure after an answer or tool work leaves an incomplete turn, which
    /// must not be repeated like one that never began.
    pub fn failure(&self, error: JsError) -> JsError {
        let is_timeout = || re!(r"\b(?:turn|swarm) (?:timed out|became inactive) after\s+\d+", "i").test(error.message());
        let keep = error.is(INCOMPLETE_RESPONSE) || error.message() == super::STOPPED_BY_USER || !self.has_worked() || is_timeout();
        if keep { error } else { interrupted(error.message()) }
    }

    /// The process ended before a result.
    pub fn exit_failure(&self, message: String) -> JsError {
        if self.has_worked() { interrupted(message) } else { JsError::new(message) }
    }

    fn emit_text_delta(&self, text: &str, session_id: Option<&str>) {
        if text.is_empty() {
            return;
        }
        self.streamed_text.borrow_mut().push_str(text);
        if let Some(on_progress) = &self.on_progress {
            let streamed = self.streamed_text.take();
            on_progress(&streamed);
            self.streamed_text.replace(streamed);
        }
        self.emit(EngineStreamEvent::AssistantText(TextEvent { text: text.to_owned(), delta: true, session_id: session_id.map(str::to_owned) }));
    }

    /// Native checkpoint is a context summary, not proof of history pruning.
    /// Some AGY versions emit only DONE; never invent an earlier ACTIVE signal.
    fn checkpoint_event(&self, step: &Value, session_id: Option<&str>) -> Option<EngineStreamEvent> {
        let index = step.prop("step_index").and_then(safe_integer).filter(|index| *index >= 0)?;
        if step.str_prop("step_type") != Some("checkpoint") {
            return None;
        }
        let status = match step.str_prop("state")? {
            "ACTIVE" => "started",
            "DONE" => "completed",
            "ERROR" => "failed",
            _ => return None,
        };
        let mut seen = self.seen.borrow_mut();
        let previous = seen.context_checkpoints.get(&index).copied();
        if previous == Some(status) || matches!(previous, Some("completed" | "failed")) {
            return None;
        }
        seen.context_checkpoints.insert(index, status);
        Some(EngineStreamEvent::ContextCompaction {
            id: format!("checkpoint:{}:{index}", session_id.unwrap_or("antigravity")),
            status: status.to_owned(),
            checkpoint: Some(true),
            duration_ms: step.f64_prop("duration_seconds").filter(|seconds| *seconds >= 0.0).map(|seconds| seconds * 1000.0),
            session_id: session_id.map(str::to_owned),
        })
    }

    /// Handles the `step_update` and tells whether it was progress.
    pub fn step(&self, step: &Value, session_id: Option<&str>) -> bool {
        let mut made_progress = false;
        if let Some(checkpoint) = self.checkpoint_event(step, session_id) {
            self.emit(checkpoint);
            made_progress = true;
        }
        let index = integer(step.prop("step_index"));
        if let Some((index, usage)) = index.zip(read_usage(step.prop("usage"))) {
            self.seen.borrow_mut().step_usage.insert(index, usage);
        }
        match step.str_prop("step_type") {
            Some("agent_response") => {
                if let Some(delta) = step.str_prop("text_delta") {
                    self.emit_text_delta(delta, session_id);
                    made_progress |= !trim(delta).is_empty();
                }
                if step.str_prop("state") == Some("DONE") {
                    let mut seen = self.seen.borrow_mut();
                    made_progress |= !seen.final_agent_response_seen;
                    seen.final_agent_response_seen = true;
                    seen.tool_seen_after_final_agent_response = false;
                }
            }
            Some("tool") => {
                {
                    let mut seen = self.seen.borrow_mut();
                    seen.tool_step_seen = true;
                    seen.tool_seen_after_final_agent_response |= seen.final_agent_response_seen;
                }
                if let Some(index) = index {
                    made_progress |= self.tool_step(step, index, session_id);
                }
            }
            _ => {}
        }
        made_progress
    }

    fn tool_step(&self, step: &Value, index: i64, session_id: Option<&str>) -> bool {
        let none = Value::Null;
        let info = record(step.prop("tool_info")).unwrap_or(&none);
        let failed = step.str_prop("state") == Some("ERROR");
        let ended = failed || step.str_prop("state") == Some("DONE");
        let completed = self.seen.borrow().completed_tools.contains(&index);
        let name = step.str_prop("tool_name").or(info.str_prop("name")).unwrap_or(DEFAULT_TOOL_NAME);
        let tool_use_id = || format!("{}:{index}", session_id.unwrap_or("antigravity"));
        let session = || session_id.map(str::to_owned);
        {
            let mut seen = self.seen.borrow_mut();
            let called = step.prop("tool_name").filter(|name| !name.is_null()).or(info.prop("name"));
            if ended {
                if seen.active_commands.remove(&index) {
                    self.children.finished(&index.to_string());
                }
            } else if !completed && called.and_then(Value::as_str) == Some("run_command") && seen.active_commands.insert(index) {
                // agy does not say here whether the command goes on after its result.
                self.children.started(&index.to_string(), true);
            }
        }
        let mut made_progress = false;
        if !completed && self.is_new_tool_use(step, index, info) {
            self.emit(EngineStreamEvent::ToolUse(ToolUse {
                tool_name: name.to_owned(),
                tool_input: info.prop("parameters").cloned(),
                tool_use_id: Some(tool_use_id()),
                session_id: session(),
            }));
            made_progress = true;
        }
        let progress = self.public_tool_progress(index, info.prop("output"));
        if let Some(text) = progress.filter(|_| !ended && !completed) {
            self.emit(EngineStreamEvent::ToolProgress(ToolProgress { tool_use_id: tool_use_id(), text, delta: true, session_id: session() }));
            made_progress = true;
        }
        if ended && !completed {
            self.seen.borrow_mut().completed_tools.insert(index);
            made_progress = true;
            let is_error = failed || info.prop("error").is_some_and(|error| !error.is_null());
            let output = stringify_tool_value(info.prop("output"));
            self.emit(EngineStreamEvent::ToolResult(ToolResult {
                tool_name: Some(name.to_owned()),
                tool_use_id: Some(tool_use_id()),
                output: output.or_else(|| stringify_tool_value(info.prop("error").filter(|_| is_error))),
                is_error: Some(is_error),
                session_id: session(),
                ..ToolResult::default()
            }));
        }
        made_progress
    }

    fn is_new_tool_use(&self, step: &Value, index: i64, info: &Value) -> bool {
        let part = |value: Option<&Value>| value.cloned().unwrap_or(Value::Null);
        let signature = json::stringify(&Value::Array(vec![part(step.prop("tool_name")), part(info.prop("name")), part(info.prop("parameters"))]));
        let mut seen = self.seen.borrow_mut();
        let known = seen.emitted_tools.get(&index);
        if known.is_some_and(|known| *known == signature || info.prop("parameters").is_none()) {
            return false;
        }
        seen.emitted_tools.insert(index, signature);
        true
    }

    /// tool_info.output is a snapshot. Emit only a verified growing suffix so
    /// repeated step updates cannot duplicate the native process output.
    fn public_tool_progress(&self, index: i64, value: Option<&Value>) -> Option<String> {
        let value = value?.as_str()?;
        let mut seen = self.seen.borrow_mut();
        let previous = seen.tool_progress.entry(index).or_default();
        let added = value.strip_prefix(previous.as_str())?;
        previous.push_str(added);
        (!added.is_empty()).then(|| added.to_owned())
    }

    /// Since CLI 1.4.11 this field is authoritative even if a prior step reached
    /// DONE. Keep the legacy stale-status workaround only when no reason is given.
    fn assert_turn_finished(&self, result: &Value) -> Res {
        let tool_step_seen = self.seen.borrow().tool_step_seen;
        let has_answer = self.has_text() || result.str_prop("response").is_some_and(|response| !trim(response).is_empty());
        let reason = match result.prop("finished_reason") {
            None | Some(Value::Null) => "",
            Some(Value::String(reason)) => reason,
            Some(_) => "unknown",
        };
        if reason.is_empty() {
            // Successful native execution can still omit the answer after tools ran.
            // Keep the existing empty-answer failure, but never invite replay or emit
            // a successful result before reporting this incomplete receipt.
            if result.str_prop("status") == Some("SUCCESS") && tool_step_seen && !has_answer {
                return Err(interrupted("Antigravity completed without returning a response"));
            }
            return Ok(());
        }
        let detail = stringify_tool_value(result.prop("error"));
        // Preserve actionable failures only before any answer or tool work. A
        // tool-only turn can already have side effects despite returning no text.
        if reason == "error" {
            // The native payload can be a string or structured error. Do not assume a
            // provider-specific JSON shape or infer that the conversation is corrupt.
            if detail.as_deref().is_some_and(|detail| len16(detail) <= 16_384 && re!(r"\bINVALID_ARGUMENT\b", "").test(detail)) {
                return Err(incomplete("Antigravity rejected the request", Incomplete { invalid_argument: true, ..Incomplete::INTERRUPTED }));
            }
            if !tool_step_seen
                && !has_answer
                && let Some(detail) = detail.as_ref().filter(|detail| !detail.is_empty())
            {
                return Err(JsError::new(detail.clone()));
            }
        }
        Err(interrupted(match reason {
            "print_timeout" => "Antigravity print timeout: the answer is incomplete".to_owned(),
            "interrupted" => "Antigravity turn interrupted: the answer is incomplete".to_owned(),
            "error" => {
                let detail = detail.filter(|_| result.prop("error").is_some_and(ValueExt::truthy)).map(|detail| format!("\n{detail}"));
                format!("Antigravity turn failed: the answer is incomplete{}", detail.unwrap_or_default())
            }
            _ => "Antigravity reported an unfinished turn with an unknown finish reason".to_owned(),
        }))
    }

    /// Handles the `result` of the turn.
    pub fn result(&self, result: &Value, session_id: Option<&str>) -> Res {
        self.assert_turn_finished(result)?;
        let response = result.str_prop("response").unwrap_or_default();
        let status = result.str_prop("status").unwrap_or("UNKNOWN");
        let has_completed_answer = {
            let seen = self.seen.borrow();
            seen.final_agent_response_seen && !seen.tool_seen_after_final_agent_response && (!trim(response).is_empty() || self.has_text())
        };
        if status != "SUCCESS" && !has_completed_answer {
            let message = stringify_tool_value(result.prop("error")).unwrap_or_else(|| format!("Antigravity result status: {status}"));
            return Err(if self.has_worked() { interrupted(message) } else { JsError::new(message) });
        }
        let streamed = self.streamed_text.borrow().clone();
        let text = if response.is_empty() { streamed.clone() } else { response.to_owned() };
        {
            let mut seen = self.seen.borrow_mut();
            seen.result_seen = true;
            seen.result_text.clone_from(&text);
        }
        if streamed.is_empty() {
            self.emit_text_delta(&text, session_id);
        }
        self.emit(EngineStreamEvent::Result(ResultEvent { text: trim(&text).to_owned(), session_id: session_id.map(str::to_owned), ..ResultEvent::default() }));
        Ok(())
    }
}

/// `Antigravity emitted … event: …`
pub fn unsupported_event(kind: &str, event: &Value) -> JsError {
    JsError::new(format!("Antigravity emitted unsupported {kind}: {}", to_text(event.prop("event"))))
}

pub fn missing_conversation_id(event_name: &str) -> JsError {
    JsError::new(format!("Antigravity {event_name} event is missing a valid conversation_id"))
}
