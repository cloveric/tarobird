//! One `codex exec --json` process: its command line, its output lines and how
//! it ends.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::errors::with_failed_turn_usage;
use tb_engine_api::{AdapterUsage, EngineStreamEvent, EventSink, TextEvent, ToolResult, ToolUse};
use tb_engine_kit::command_invocation::build_command_invocation;
use tb_engine_kit::engine_children::EngineChildren;
use tb_engine_kit::usage_pricing::{CodexTokens, codex_usage};
use tb_engine_kit::{ChildProcess, Env, KillOptions, Platform, SpawnFn, SpawnOptions, StdoutLineBuffer, Utf8Decoder, kill_process_tree};
use tb_js::abort::ListenerGuard;
use tb_js::json::{ValueExt, parse};
use tb_js::string::{len16, trim};
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortSignal, Deferred, JsError, Res, Value, re};
use tokio::time::Instant;

use crate::app_server::items::extract_codex_tool_item;
use crate::app_server::rounded;
use tb_engine_kit::generated_files::{append_unique_send_image_tag, extract_generated_image_path, send_image_tag};

const MAX_OUTPUT_LINE_BUFFER_BYTES: usize = 1024 * 1024;
const MAX_STRUCTURED_OUTPUT_LINE_BUFFER_BYTES: usize = 64 * 1024 * 1024;
const MAX_STDERR_DIAGNOSTIC_BYTES: usize = 4 * 1024;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct TurnState {
    pub thread_id: Option<String>,
    pub last_agent_message: Option<String>,
    pub generated_image_paths: Vec<String>,
    pub last_turn_failure_message: Option<String>,
    pub last_error_message: Option<String>,
    pub usage: Option<AdapterUsage>,
}

fn append_generated_image_paths(text: &str, image_paths: &[String]) -> String {
    image_paths.iter().fold(text.to_owned(), |text, path| append_unique_send_image_tag(&text, path))
}

/// Takes one output line into `state` and gives the events it stands for.
pub(super) fn update_turn_state_from_line(state: &mut TurnState, line: &str, children: &EngineChildren) -> Vec<EngineStreamEvent> {
    let mut events = Vec::new();
    let Ok(event) = parse(line) else { return events };
    let text_event = |state: &TurnState, text: &str| TextEvent { text: text.to_owned(), delta: false, session_id: state.thread_id.clone() };

    if let Some(path) = extract_generated_image_path(&event).filter(|path| !state.generated_image_paths.contains(path)) {
        let tag = send_image_tag(&path);
        state.generated_image_paths.push(path);
        let text = append_generated_image_paths(state.last_agent_message.as_deref().unwrap_or_default(), &state.generated_image_paths);
        state.last_agent_message = Some(text);
        events.push(EngineStreamEvent::AssistantText(text_event(state, &tag)));
    }

    let command = event.prop("item").filter(|item| item.str_prop("type") == Some("command_execution")).and_then(|item| item.str_prop("id"));
    if let Some(id) = command {
        match event.str_prop("type") {
            Some("item.started") => children.started(id, false),
            Some("item.completed") => children.finished(id),
            _ => {}
        }
    }

    let said = |value: Option<&Value>| value?.str_prop("message").filter(|text| !trim(text).is_empty()).map(str::to_owned);
    match event.str_prop("type") {
        Some("thread.started") => {
            if let Some(thread_id) = event.str_prop("thread_id") {
                state.thread_id = Some(thread_id.to_owned());
                events.push(EngineStreamEvent::Session { session_id: state.thread_id.clone() });
            }
        }
        Some("item.completed") => {
            let Some(item) = event.prop("item") else { return events };
            match (item.str_prop("type"), item.str_prop("text")) {
                (Some("agent_message"), Some(text)) => {
                    state.last_agent_message = Some(append_generated_image_paths(text, &state.generated_image_paths));
                    events.push(EngineStreamEvent::AssistantText(text_event(state, text)));
                }
                (Some("reasoning"), text) => {
                    if let Some(text) = text.filter(|text| !trim(text).is_empty()) {
                        events.push(EngineStreamEvent::Thinking(TextEvent { delta: true, ..text_event(state, text) }));
                    }
                }
                _ => {
                    if let Some(tool) = extract_codex_tool_item(item) {
                        // Codex exec --json reports each completed tool as one item; emit the
                        // tool_use + tool_result pair so the Lark run card renders a finished
                        // tool panel with output, matching the Claude path.
                        let tool_use_id = tool.tool_use_id.filter(|id| !id.is_empty());
                        events.push(EngineStreamEvent::ToolUse(ToolUse {
                            tool_name: tool.tool_name.clone(),
                            tool_input: tool.tool_input,
                            tool_use_id: tool_use_id.clone(),
                            session_id: state.thread_id.clone(),
                        }));
                        events.push(EngineStreamEvent::ToolResult(ToolResult {
                            tool_use_id,
                            tool_name: Some(tool.tool_name),
                            output: tool.output,
                            is_error: Some(tool.is_error),
                            session_id: state.thread_id.clone(),
                            ..ToolResult::default()
                        }));
                    }
                }
            }
        }
        Some("turn.failed") => state.last_turn_failure_message = said(event.prop("error")).or(state.last_turn_failure_message.take()),
        Some("turn.completed") => {
            if let Some(usage) = event.prop("usage").filter(|usage| usage.truthy()) {
                let tokens = |key: &str| usage.f64_prop(key).unwrap_or(0.0) as u64;
                let raw = CodexTokens {
                    input_tokens: tokens("input_tokens"),
                    output_tokens: tokens("output_tokens"),
                    cached_tokens: Some(tokens("cached_input_tokens")),
                    ..CodexTokens::default()
                };
                // `codex exec` does not say which provider answered.
                state.usage = Some(codex_usage(raw, None, false));
            }
        }
        Some("error") => state.last_error_message = said(Some(&event)).or(state.last_error_message.take()),
        _ => {}
    }
    events
}

fn looks_like_structured_codex_line(value: &str) -> bool {
    re!(r#"^\s*\{\s*(?:"type"\s*:|"jsonrpc"\s*:|"id"\s*:|"method"\s*:)"#, "").test(value)
}

/// Half of a surrogate pair counts three bytes, as U+FFFD does.
const HALF_PAIR: char = char::REPLACEMENT_CHARACTER;

fn slice_utf8_prefix(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut head = value[..end].to_owned();
    if max_bytes - end == 3 {
        head.push(HALF_PAIR);
    }
    head
}

fn slice_utf8_suffix(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut start = value.len() - max_bytes;
    let limit = start;
    while !value.is_char_boundary(start) {
        start += 1;
    }
    let half = if start - limit == 3 { String::from(HALF_PAIR) } else { String::new() };
    half + &value[start..]
}

pub(super) fn append_head_tail_diagnostic(existing: &str, chunk: &str, max_bytes: usize) -> String {
    let combined = format!("{existing}{chunk}");
    if combined.len() <= max_bytes {
        return combined;
    }
    let (head, tail) = (slice_utf8_prefix(&combined, max_bytes / 2), slice_utf8_suffix(&combined, max_bytes / 2));
    let omitted_bytes = combined.len().saturating_sub(head.len() + tail.len());
    format!("{head}\n[... {omitted_bytes} bytes elided ...]\n{tail}")
}

pub(super) fn is_non_blocking_codex_diagnostic(stderr: &str) -> bool {
    let trimmed = trim(stderr);
    let known = [
        "failed to warm featured plugin ids cache",
        "codex_core_plugins::manifest: ignoring",
        "codex_core_skills::loader: ignoring",
        "after_agent hook failed; continuing",
    ];
    known.iter().any(|text| trimmed.contains(text))
        && !re!(r"\b(?:ERROR|FATAL)\b|panicked at|thread '.+' panicked", "").test(trimmed)
        && !re!("unexpected status 401|Unauthorized", "i").test(trimmed)
}

pub(super) struct ExecInput {
    pub args: Vec<String>,
    pub prompt: String,
    pub cwd: Option<String>,
    pub env: Env,
    pub timeout_ms: Option<u64>,
    pub inactivity_timeout_ms: Option<u64>,
    pub abort_signal: Option<AbortSignal>,
    pub on_engine_event: Option<EventSink>,
}

pub(super) struct ExecResult {
    pub state: TurnState,
    pub stderr_tail: String,
    pub exit_code: Option<i64>,
}

struct Running {
    child: ChildProcess,
    children: EngineChildren,
    sink: Option<EventSink>,
    settled: Cell<bool>,
    done: Deferred<Option<i64>>,
    state: RefCell<TurnState>,
    stdout: RefCell<Utf8Decoder>,
    lines: RefCell<StdoutLineBuffer>,
    stderr: RefCell<(Utf8Decoder, String)>,
    total: RefCell<Option<Timer>>,
    inactivity: RefCell<Option<Timer>>,
    /// Output only moves this; the timer looks at it when it fires.
    silent_until: Cell<Option<Instant>>,
    abort: RefCell<Option<ListenerGuard>>,
}

/// Ends when the process has closed; fails when it could not run, was stopped
/// or stayed silent for too long. A turn goes on if its caller stops waiting.
pub(super) async fn run_codex_json_command(executable: &str, spawn: &SpawnFn, input: ExecInput) -> Res<ExecResult> {
    let (command, args) = build_command_invocation(executable, &input.args, Platform::current());
    let options = SpawnOptions { cwd: input.cwd, env: Some(input.env), windows_hide: true, ..SpawnOptions::default() };
    let child = spawn(&command, &args, options)?;
    let run = Rc::new(Running {
        child: child.clone(),
        children: EngineChildren::new(child.pid()),
        sink: input.on_engine_event,
        settled: Cell::new(false),
        done: Deferred::new(),
        state: RefCell::default(),
        stdout: RefCell::default(),
        lines: RefCell::new(StdoutLineBuffer::new(looks_like_structured_codex_line)),
        stderr: RefCell::default(),
        total: RefCell::default(),
        inactivity: RefCell::default(),
        silent_until: Cell::new(None),
        abort: RefCell::default(),
    });
    if let Some(timeout_ms) = input.timeout_ms {
        let this = run.clone();
        let timer = set_timeout(timeout_ms, move || {
            this.reject_and_kill(JsError::new(format!("Codex process turn timed out after {} minutes", rounded(timeout_ms, 60_000))));
        });
        *run.total.borrow_mut() = Some(timer);
    }
    if let Some(timeout_ms) = input.inactivity_timeout_ms {
        run.note_output(Some(timeout_ms));
        run.watch_inactivity(timeout_ms, timeout_ms);
    }
    run.listen(input.inactivity_timeout_ms);
    let mut is_aborted = false;
    if let Some(signal) = &input.abort_signal {
        let stop = || JsError::new("Task was stopped by user");
        let this = run.clone();
        *run.abort.borrow_mut() = Some(signal.on_abort(move |_| this.reject_and_kill(stop())));
        is_aborted = signal.is_aborted();
        if is_aborted {
            run.reject_and_kill(stop());
        }
    }
    if !is_aborted {
        // A failed write arrives through the stream's `error` event.
        drop(child.stdin().end_with(input.prompt));
    }
    let exit_code = run.done.promise().await?;
    let stderr_tail = run.stderr.borrow().1.clone();
    Ok(ExecResult { state: run.state.take(), stderr_tail, exit_code })
}

impl Running {
    fn listen(self: &Rc<Self>, inactivity_timeout_ms: Option<u64>) {
        let child = &self.child;
        let this = self.clone();
        child.on_error(move |error| this.reject(error.clone()));
        let this = self.clone();
        child.on_close(move |exit| {
            // Only a death nobody asked for: a stopped turn was ended with its whole tree.
            this.children.end(!this.settled.get() && exit.code != Some(0));
            if !this.settle() {
                return;
            }
            let rest = this.stdout.borrow_mut().end();
            let trailing = {
                let mut lines = this.lines.borrow_mut();
                let complete = lines.push(&rest);
                debug_assert!(complete.is_empty());
                lines.take_pending()
            };
            this.append_stderr(None);
            let trailing = trim(&trailing);
            if !trailing.is_empty() {
                this.take_line(trailing);
            }
            this.done.resolve(exit.code);
        });
        let this = self.clone();
        child.stdout().on_data(move |chunk| {
            this.note_output(inactivity_timeout_ms);
            this.take_output(chunk);
        });
        let this = self.clone();
        child.stderr().on_data(move |chunk| {
            this.note_output(inactivity_timeout_ms);
            this.append_stderr(Some(chunk));
        });
        let this = self.clone();
        child.stdin().on_error(move |error| this.reject_and_kill(error.clone()));
    }

    fn take_output(&self, chunk: &[u8]) {
        let text = self.stdout.borrow_mut().write(chunk);
        let lines = self.lines.borrow_mut().push(&text);
        for line in lines.iter().map(|line| trim(line)).filter(|line| !line.is_empty()) {
            // A UTF-16 length never exceeds the byte length.
            if line.len() > MAX_OUTPUT_LINE_BUFFER_BYTES && len16(line) > MAX_OUTPUT_LINE_BUFFER_BYTES {
                if !looks_like_structured_codex_line(line) {
                    self.reject_and_kill(JsError::new("Engine output exceeded maximum buffer size"));
                    return;
                }
                if len16(line) > MAX_STRUCTURED_OUTPUT_LINE_BUFFER_BYTES {
                    self.reject_and_kill(JsError::new("Engine structured output exceeded maximum buffer size"));
                    return;
                }
            }
            self.take_line(line);
        }
        let (pending_length, is_structured) = {
            let mut lines = self.lines.borrow_mut();
            let pending_length = lines.pending_length();
            (pending_length, pending_length > MAX_OUTPUT_LINE_BUFFER_BYTES && lines.has_structured_prefix())
        };
        if !self.settled.get() && pending_length > MAX_OUTPUT_LINE_BUFFER_BYTES {
            if !is_structured {
                self.reject_and_kill(JsError::new("Engine output exceeded maximum buffer size"));
            } else if pending_length > MAX_STRUCTURED_OUTPUT_LINE_BUFFER_BYTES {
                self.reject_and_kill(JsError::new("Engine structured output exceeded maximum buffer size"));
            }
        }
    }

    fn take_line(&self, line: &str) {
        let events = update_turn_state_from_line(&mut self.state.borrow_mut(), line, &self.children);
        for event in events {
            // Stream event observers are best-effort and must not fail the engine turn.
            if let Some(sink) = &self.sink {
                drop(sink(event));
            }
        }
    }

    /// `None`: the stream has ended.
    fn append_stderr(&self, chunk: Option<&[u8]>) {
        let mut stderr = self.stderr.borrow_mut();
        let text = match chunk {
            Some(chunk) => stderr.0.write(chunk),
            None => stderr.0.end(),
        };
        stderr.1 = append_head_tail_diagnostic(&stderr.1, &text, MAX_STDERR_DIAGNOSTIC_BYTES);
    }

    fn note_output(&self, inactivity_timeout_ms: Option<u64>) {
        if let Some(timeout_ms) = inactivity_timeout_ms {
            self.silent_until.set(Some(Instant::now() + Duration::from_millis(timeout_ms)));
        }
    }

    fn watch_inactivity(self: &Rc<Self>, wait_ms: u64, timeout_ms: u64) {
        let this = self.clone();
        let timer = set_timeout(wait_ms, move || {
            let left = this.silent_until.get().map(|until| until.saturating_duration_since(Instant::now())).unwrap_or_default();
            if left.is_zero() {
                let minutes = rounded(timeout_ms, 60_000);
                this.reject_and_kill(JsError::new(format!("Codex process turn became inactive after {minutes} minutes")));
            } else if !this.settled.get() {
                this.watch_inactivity(left.as_micros().div_ceil(1000) as u64, timeout_ms);
            }
        });
        let replaced = self.inactivity.borrow_mut().replace(timer);
        drop(replaced);
    }

    /// False when the turn already had its end.
    fn settle(&self) -> bool {
        if self.settled.replace(true) {
            return false;
        }
        let (total, inactivity, abort) = (self.total.borrow_mut().take(), self.inactivity.borrow_mut().take(), self.abort.borrow_mut().take());
        drop((total, inactivity, abort));
        true
    }

    fn reject(&self, error: JsError) {
        if self.settle() {
            let usage = self.state.borrow().usage.clone();
            self.done.reject(with_failed_turn_usage(error, usage.as_ref()));
        }
    }

    fn reject_and_kill(&self, error: JsError) {
        if !self.settled.get() {
            drop(kill_process_tree(self.child.pid(), KillOptions::default()));
            self.reject(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_diagnostic_keeps_its_first_and_last_bytes() {
        assert_eq!(append_head_tail_diagnostic("ab", "cd", 4), "abcd");
        assert_eq!(append_head_tail_diagnostic("abc", "def", 4), "ab\n[... 2 bytes elided ...]\nef");
        assert_eq!(append_head_tail_diagnostic("", "\u{1f600}\u{1f600}", 6), "\u{fffd}\n[... 2 bytes elided ...]\n\u{fffd}");
    }
}
