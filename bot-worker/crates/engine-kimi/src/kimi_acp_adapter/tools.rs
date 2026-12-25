//! Tool calls of a turn: what the App sees of their input, progress and result.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, FileChange, ToolProgress, ToolResult, ToolUse};
use tb_engine_kit::recorded_diff::{PatchSide, whole_file_patch};
use tb_js::json::ValueExt;
use tb_js::{Value, re};

use super::Adapter;
use super::parse::{deep_equal, maybe_parse_json, stringify_output};
use super::types::{Tool, ToolState, Worker};

/// `toolContentText(ToolCallContent[] | null | undefined)`
pub fn tool_content_text(content: Option<&Value>) -> Option<String> {
    content_text(content?.as_array()?)
}

fn content_text(content: &[Value]) -> Option<String> {
    let mut parts = Vec::new();
    for item in content {
        if item.str_prop("type") != Some("content") {
            continue;
        }
        let Some(block) = item.prop("content").filter(|block| block.str_prop("type") == Some("text")) else { continue };
        if let Some(text) = block.str_prop("text").filter(|text| !text.is_empty()) {
            parts.push(text);
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// `value ?? undefined`
pub fn present(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !value.is_null())
}

/// `a === b`: an object only equals itself.
fn same_input(a: Option<&Rc<Value>>, b: Option<&Rc<Value>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Rc::ptr_eq(a, b) || !a.is_object() && !a.is_array() && deep_equal(a, b),
        _ => false,
    }
}

/// The content text that is what the call printed. Kimi (seen in 2.7.2) first writes a call's arguments as growing
/// content text, then repeats them together with `rawInput`; the output, if any, comes after. Until the input is
/// known the text is returned as it is, because an agent that never sends `rawInput` reports output this way.
fn kimi_tool_output_text(state: &ToolState) -> Option<Rc<str>> {
    let text = state.latest_content_text.clone()?;
    let Some(raw_input) = &state.raw_input else { return Some(text) };
    let repeats_input = state.argument_text.as_ref() == Some(&text) || maybe_parse_json(Some(&text)).is_some_and(|parsed| deep_equal(&parsed, raw_input));
    (!repeats_input).then_some(text)
}

fn file_changes(content: Option<&Vec<Value>>) -> Vec<FileChange> {
    let diffs = content.into_iter().flatten().filter(|item| item.str_prop("type") == Some("diff"));
    diffs
        .map(|item| {
            let new_text = item.str_prop("newText").unwrap_or_default();
            let diff = if item.get("oldText").is_some_and(Value::is_null) {
                whole_file_patch(new_text, PatchSide::Add, None)
            } else {
                let removed = item.str_prop("oldText").unwrap_or_default().split('\n').map(|line| format!("-{line}"));
                let added = new_text.split('\n').map(|line| format!("+{line}"));
                removed.chain(added).collect::<Vec<_>>().join("\n")
            };
            FileChange { path: item.str_prop("path").unwrap_or_default().to_owned(), diff }
        })
        .collect()
}

fn terminal_ids(content: Option<&Value>) -> impl Iterator<Item = &str> {
    let items = content.and_then(Value::as_array).into_iter().flatten();
    items.filter(|item| item.str_prop("type") == Some("terminal")).filter_map(|item| item.str_prop("terminalId"))
}

fn add_terminal_ids(known: &mut Vec<String>, content: Option<&Value>) {
    for id in terminal_ids(content) {
        if !known.iter().any(|known| known == id) {
            known.push(id.to_owned());
        }
    }
}

const UNKNOWN_TOOL: &str = "Unknown tool";

/// `update.title || "Unknown tool"`
fn title(update: &Value) -> Option<&str> {
    update.str_prop("title").filter(|title| !title.is_empty())
}

/// The state after a `tool_call` update; `None` once its result was sent.
pub fn tool_call_state(existing: Option<&Tool>, update: &Value) -> Option<Tool> {
    let mut state = ToolState::default();
    if let Some(existing) = existing {
        let existing = existing.borrow();
        if existing.emitted_result {
            return None;
        }
        state = ToolState {
            raw_input: existing.raw_input.clone(),
            raw_output: existing.raw_output.clone(),
            latest_content_text: existing.latest_content_text.clone(),
            argument_text: existing.argument_text.clone(),
            content: existing.content.clone(),
            terminal_ids: existing.terminal_ids.clone(),
            emitted_input: existing.emitted_input.clone(),
            emitted_name: existing.emitted_name.clone(),
            progress_text: existing.progress_text.clone(),
            terminal_evidence: existing.terminal_evidence.clone(),
            emitted_use: existing.emitted_use,
            ..ToolState::default()
        };
    }
    state.tool_call_id = update.str_prop("toolCallId").unwrap_or_default().to_owned();
    state.tool_name = title(update).unwrap_or(UNKNOWN_TOOL).to_owned();
    if let Some(raw_input) = present(update.get("rawInput")) {
        state.raw_input = Some(Rc::new(raw_input.clone()));
    }
    if let Some(raw_output) = present(update.get("rawOutput")) {
        state.raw_output = Some(raw_output.clone());
    }
    let content = present(update.get("content"));
    if let Some(text) = tool_content_text(content) {
        let text: Rc<str> = text.into();
        if state.raw_input.is_none() {
            state.argument_text = Some(text.clone());
        }
        state.latest_content_text = Some(text);
    }
    if let Some(content) = content.and_then(Value::as_array) {
        state.content = Some(content.clone());
    }
    add_terminal_ids(&mut state.terminal_ids, content);
    Some(Rc::new(RefCell::new(state)))
}

/// Applies a `tool_call_update` to the call it names.
pub fn update_tool_state(known: Option<Tool>, update: &Value) -> Tool {
    let tool = known.unwrap_or_else(|| {
        Rc::new(RefCell::new(ToolState {
            tool_call_id: update.str_prop("toolCallId").unwrap_or_default().to_owned(),
            tool_name: title(update).unwrap_or(UNKNOWN_TOOL).to_owned(),
            ..ToolState::default()
        }))
    });
    {
        let mut state = tool.borrow_mut();
        if let Some(title) = title(update)
            && state.tool_name == UNKNOWN_TOOL
        {
            state.tool_name = title.to_owned();
        }
        if let Some(raw_input) = update.get("rawInput") {
            state.raw_input = Some(Rc::new(raw_input.clone()));
        }
        if let Some(raw_output) = update.get("rawOutput") {
            state.raw_output = Some(raw_output.clone());
        }
        let content = present(update.get("content"));
        if let Some(content) = content.and_then(Value::as_array) {
            state.content = Some(content.clone());
        }
        add_terminal_ids(&mut state.terminal_ids, content);
        if let Some(text) = tool_content_text(content) {
            let text: Rc<str> = text.into();
            if state.raw_input.is_none() {
                state.argument_text = Some(text.clone());
            }
            state.latest_content_text = Some(text);
        }
    }
    tool
}

/// The output so far as the App may show it. Text that begins like a JSON object before the input is known may be
/// the arguments being written; it is not shown as progress. If it was output after all, the result still carries it.
fn progress_text(state: &ToolState) -> Option<Rc<str>> {
    if let Some(Value::String(output)) = &state.raw_output {
        // Nothing new: do not copy the whole output for it.
        return (state.progress_text.as_ref() != output.as_str()).then(|| output.as_str().into());
    }
    let latest = state.latest_content_text.as_deref().unwrap_or_default();
    if state.raw_input.is_none() && re!(r"^\s*\{").test(latest) {
        return None;
    }
    kimi_tool_output_text(state)
}

impl Adapter {
    pub(super) fn maybe_emit_tool_use(&self, worker: &Rc<Worker>, tool: &Tool) {
        let event = {
            let mut state = tool.borrow_mut();
            let shown = state.emitted_use
                && same_input(state.emitted_input.as_ref(), state.raw_input.as_ref())
                && state.emitted_name.as_deref() == Some(&state.tool_name);
            if state.emitted_result || shown {
                return;
            }
            if state.raw_input.is_none() && state.tool_name == "AskUserQuestion" {
                state.raw_input = maybe_parse_json(state.latest_content_text.as_deref()).map(Rc::new);
            }
            state.emitted_use = true;
            state.emitted_input = state.raw_input.clone();
            state.emitted_name = Some(state.tool_name.clone());
            if self.background_continuation_for_update(worker).is_some() || worker.pending_turn.is_none() {
                return;
            }
            EngineStreamEvent::ToolUse(ToolUse {
                tool_name: state.tool_name.clone(),
                tool_input: state.raw_input.as_deref().cloned(),
                tool_use_id: Some(state.tool_call_id.clone()),
                session_id: worker.session_id(),
            })
        };
        if let Some(pending) = worker.pending_turn.get() {
            pending.queue_event(event);
        }
    }

    pub(super) fn emit_tool_progress(&self, worker: &Rc<Worker>, tool: &Tool) {
        let Some(pending) = worker.pending_turn.get() else { return };
        let event = {
            let mut state = tool.borrow_mut();
            if state.emitted_result || self.background_continuation_for_update(worker).is_some() {
                return;
            }
            let Some(text) = progress_text(&state) else { return };
            let Some(delta) = text.strip_prefix(&*state.progress_text).filter(|_| !text.is_empty()).map(str::to_owned) else { return };
            state.progress_text = text;
            if delta.is_empty() {
                return;
            }
            EngineStreamEvent::ToolProgress(ToolProgress { tool_use_id: state.tool_call_id.clone(), text: delta, delta: true, session_id: worker.session_id() })
        };
        pending.queue_event(event);
    }

    pub(super) async fn emit_tool_result(self: &Rc<Self>, worker: &Rc<Worker>, tool: &Tool, is_error: bool) {
        if tool.borrow().emitted_result {
            return;
        }
        self.maybe_emit_tool_use(worker, tool);
        let mut result = {
            let mut state = tool.borrow_mut();
            state.emitted_result = true;
            let changes = file_changes(state.content.as_ref());
            let mut evidence = Default::default();
            if let [terminal_id] = state.terminal_ids.as_slice() {
                evidence = state.terminal_evidence.clone().unwrap_or_default();
                if let Some(live) = worker.terminals.get(terminal_id).map(|terminal| terminal.evidence()) {
                    evidence.output = live.output;
                    evidence.exit_code = live.exit_code.or(evidence.exit_code);
                    evidence.truncated |= live.truncated;
                }
            }
            let printed = || kimi_tool_output_text(&state).map(|text| text.to_string());
            ToolResult {
                exit_code: evidence.exit_code,
                truncated: evidence.truncated,
                changes: (!changes.is_empty()).then_some(changes),
                tool_use_id: Some(state.tool_call_id.clone()),
                tool_name: Some(state.tool_name.clone()),
                output: stringify_output(state.raw_output.as_ref()).or_else(printed).or(evidence.output),
                is_error: Some(is_error || evidence.exit_code.is_some_and(|code| code != 0)),
                ..ToolResult::default()
            }
        };
        let tool_name = result.tool_name.clone().unwrap_or_default();
        self.capture_background_task_tool_output(worker, &tool_name, result.output.as_deref(), is_error).await;
        if self.background_continuation_for_update(worker).is_some() {
            return;
        }
        let Some(pending) = worker.pending_turn.get() else { return };
        result.session_id = worker.session_id();
        pending.queue_event(EngineStreamEvent::ToolResult(result));
    }
}
