//! What a running process reports: text, tools, compactions, sub-agents.
use tb_engine_api::{EngineStreamEvent, EventSink, Origin, RunScope, ScopeKind, Scoped, ScopedEvent, TaskStatus, TextEvent, ToolProgress, ToolResult, ToolUse};
use tb_engine_kit::adapter_usage::add_usage;
use tb_engine_pi::pi_native_commands::is_pi_compaction_noop;
use tb_js::json::{number_text, stringify};
use tb_js::string::head16;
use tb_js::time::now_ms;

use super::types::{Compaction, MainMessageStart, SubagentRecord, UserEvent, UserMessageStart};
use super::wire::{
    confirmed_omp_todo, extract_message_text, extract_message_usage, filled, first_filled, format_subagent_progress, is_deep_strict_equal, map_subagent_status,
};
use super::*;

const TOOL_OUTPUT_LIMIT: usize = 4000;

fn text_of(value: &Value, key: &str) -> Option<String> {
    value.str_prop(key).map(str::to_owned)
}

/// How a frame names a sub-agent.
#[derive(Default)]
struct SubagentHint<'a> {
    label: Option<&'a str>,
    index: Option<f64>,
    agent: Option<&'a str>,
}

impl<'a> SubagentHint<'a> {
    fn read(payload: &'a Value) -> Self {
        Self { label: first_filled(payload, &["description", "task", "agent"]), index: payload.f64_prop("index"), agent: filled(payload, "agent") }
    }
}

fn ensure_subagent(worker: &Worker, subagent_id: &str, hint: SubagentHint, update: impl FnOnce(&mut SubagentRecord)) {
    let SubagentHint { label, index, agent } = hint;
    let mut subagents = worker.subagents.borrow_mut();
    let record = subagents
        .entry(subagent_id.to_owned())
        .and_modify(|record| {
            record.index = record.index.or(index);
            if record.agent.is_none() {
                record.agent = agent.map(str::to_owned);
            }
            if let Some(label) = label.filter(|_| record.label == subagent_id) {
                record.label = label.to_owned();
                record.scope.label = Some(label.to_owned());
            }
        })
        .or_insert_with(|| {
            let display = label.or(agent).unwrap_or(subagent_id).to_owned();
            let now = now_ms();
            SubagentRecord {
                subagent_id: subagent_id.to_owned(),
                index,
                agent: agent.map(str::to_owned),
                scope: RunScope {
                    id: format!("omp_sub_{subagent_id}"),
                    kind: ScopeKind::Subagent,
                    parent_id: None,
                    parent_call_id: None,
                    label: Some(display.clone()),
                },
                label: display,
                status: TaskStatus::Running,
                started_at: now,
                updated_at: now,
                progress: None,
            }
        });
    update(record);
}

/// The sub-agent a progress frame is about. Some name only its place or kind.
fn subagent_for_progress(worker: &Worker, payload: &Value) -> Option<String> {
    let hint = SubagentHint::read(payload);
    if let Some(id) = filled(payload, "id") {
        ensure_subagent(worker, id, hint, |_| {});
        return Some(id.to_owned());
    }
    if let Some(index) = hint.index {
        let subagents = worker.subagents.borrow();
        let same_agent = |record: &&SubagentRecord| hint.agent.is_none() || record.agent.is_none() || record.agent.as_deref() == hint.agent;
        if let Some(record) = subagents.values().filter(|record| record.index == Some(index)).find(same_agent) {
            return Some(record.subagent_id.clone());
        }
    }
    let id = format!("agent_{}_{}", hint.agent?, number_text(hint.index.unwrap_or(0.0)));
    ensure_subagent(worker, &id, hint, |_| {});
    Some(id)
}

/// `subagents` is `OmpSubagentSummary[]`.
pub fn adopt_subagents(worker: &Worker, subagents: Option<&Vec<Value>>) {
    for item in subagents.into_iter().flatten() {
        if let Some(id) = filled(item, "id") {
            ensure_subagent(worker, id, SubagentHint::read(item), |record| record.status = map_subagent_status(item.str_prop("status")));
        }
    }
}

impl OmpRpcAdapter {
    pub(super) fn current_event_emitter(&self, worker: &Worker) -> Option<EventSink> {
        match worker.unsettled_turn() {
            Some(turn) => turn.input.on_engine_event.clone(),
            None => worker.unsettled_watcher()?.on_engine_event.clone(),
        }
    }

    pub(super) fn handle_event(&self, worker: &Worker, event: &Value) {
        note_command(worker, event);
        let turn = worker.unsettled_turn();
        let turn = turn.as_ref();
        if turn.is_some_and(|turn| turn.manual_compaction && turn.aborting.get()) {
            return;
        }
        if let Some(turn) = turn {
            self.note_activity(worker, turn);
        }
        let sink = self.current_event_emitter(worker);
        let emit = |event: EngineStreamEvent| {
            if let Some(sink) = &sink {
                drop(sink(event));
            }
        };
        let kind = event.str_prop("type").unwrap_or_default();

        if kind == "agent_start"
            && let Some(turn) = turn
            && turn.prompt_id.is_some()
            && !turn.is_over()
            && turn.session_publication.borrow().is_none()
        {
            // The worker is bound to this conversation and has started the prompt.
            // Publish its stable Host key before the first reply finishes.
            let (sink, session_id) = (sink.clone(), worker.session_key.clone());
            *turn.session_publication.borrow_mut() = Some(soon(async move {
                match sink {
                    Some(emit) => emit(EngineStreamEvent::Session { session_id: Some(session_id) }).await,
                    None => Ok(()),
                }
            }));
        }

        let message_role = || event.prop("message").and_then(|message| message.str_prop("role"));
        if kind == "message_start" && message_role() == Some("user") {
            let prompt = turn.map(|turn| trim(&turn.prompt_text));
            if take_goal_steer(worker, event, prompt) {
                return;
            }
            if let Some(turn) = turn {
                return handle_user_message_start(turn, event);
            }
        }
        if sink.is_none() && turn.is_none() {
            return;
        }

        match kind {
            "message_update" => {
                let Some(update) = event.prop("assistantMessageEvent") else { return };
                let Some(delta) = update.str_prop("delta") else { return };
                let streamed = || TextEvent { text: delta.to_owned(), delta: true, session_id: None };
                match update.str_prop("type") {
                    Some("text_delta") => {
                        if let Some(turn) = turn {
                            turn.text.borrow_mut().push_str(delta);
                            if turn.had_live_split.get() {
                                turn.segment_text.borrow_mut().push_str(delta);
                            }
                        }
                        emit(EngineStreamEvent::AssistantText(streamed()));
                    }
                    Some("thinking_delta") => emit(EngineStreamEvent::Thinking(streamed())),
                    _ => {}
                }
            }
            "message_end" if message_role() == Some("assistant") => {
                let Some(message) = event.prop("message") else { return };
                if let Some(watcher) = worker.unsettled_watcher().filter(|watcher| watcher.started.get()) {
                    let failed = message.str_prop("stopReason") == Some("error");
                    *watcher.failure.borrow_mut() = message.str_prop("errorMessage").filter(|_| failed).map(str::to_owned);
                }
                let Some(turn) = turn else { return };
                let text = extract_message_text(message);
                if !text.is_empty() {
                    if turn.had_live_split.get() {
                        *turn.segment_final_text.borrow_mut() = Some(text.clone());
                    }
                    *turn.final_text.borrow_mut() = Some(text);
                }
                let usage = add_usage(turn.usage.take(), extract_message_usage(message));
                turn.usage.replace(usage);
            }
            "tool_execution_start" => {
                if let Some(tool_use) = tool_use(event) {
                    emit(EngineStreamEvent::ToolUse(tool_use));
                }
            }
            "tool_stream_update" => {
                if let Some((tool_use_id, text)) = text_of(event, "toolCallId").zip(text_of(event, "delta")) {
                    emit(EngineStreamEvent::ToolProgress(ToolProgress { tool_use_id, text, delta: true, session_id: None }));
                }
            }
            "tool_execution_end" => {
                let result = event.prop("result");
                let output = match result {
                    Some(Value::String(text)) => Some(text.clone()),
                    Some(value) if value.truthy() => Some(head16(&stringify(value), TOOL_OUTPUT_LIMIT).to_owned()),
                    _ => None,
                };
                let is_error = event.bool_prop("isError") == Some(true);
                emit(EngineStreamEvent::ToolResult(ToolResult {
                    tool_use_id: text_of(event, "toolCallId"),
                    tool_name: text_of(event, "toolName"),
                    duration_ms: event.f64_prop("durationMs"),
                    output,
                    is_error: Some(is_error),
                    ..ToolResult::default()
                }));
                let nested = event.prop("parentToolCallId").is_some_and(ValueExt::truthy);
                if event.str_prop("toolName") == Some("todo")
                    && !is_error
                    && !nested
                    && let Some(todos) = confirmed_omp_todo(result)
                {
                    emit(EngineStreamEvent::PlanUpdate { todos, continuation: false, session_id: Some(worker.session_key.clone()) });
                }
            }
            "command_output" => {
                let output = trim(event.str_prop("text").or_else(|| event.str_prop("output")).unwrap_or_default());
                if !output.is_empty() {
                    if let Some(turn) = turn {
                        turn.command_outputs.borrow_mut().push(output.to_owned());
                    }
                    let text = self.present_command_output(output);
                    emit(EngineStreamEvent::AssistantText(TextEvent { text, ..TextEvent::default() }));
                }
            }
            "manual_compaction_start" | "auto_compaction_start" => {
                let compaction = Compaction { id: format!("omp-compaction-{}", uuid()), started_at: now_ms() };
                let id = compaction.id.clone();
                *turn.map_or(&worker.compaction, |turn| &turn.compaction).borrow_mut() = Some(compaction);
                emit(EngineStreamEvent::ContextCompaction {
                    id,
                    status: "started".to_owned(),
                    checkpoint: None,
                    duration_ms: None,
                    session_id: Some(worker.session_key.clone()),
                });
            }
            "manual_compaction_end" | "auto_compaction_end" => {
                let running = turn.and_then(|turn| turn.compaction.take());
                let outside = worker.compaction.take();
                let running = running.or(outside);
                let truthy = |key: &str| event.prop(key).is_some_and(ValueExt::truthy);
                let error = event.str_prop("errorMessage");
                // Automatic methods can skip with an explanation in errorMessage before OMP tries the next method.
                let skipped = !truthy("aborted")
                    && event.bool_prop("skipped") == Some(true)
                    && (kind == "auto_compaction_end" || error.is_some_and(is_pi_compaction_noop));
                let failed = truthy("aborted") || error.is_some_and(|error| !trim(error).is_empty());
                let status = if skipped {
                    "skipped"
                } else if failed {
                    "failed"
                } else {
                    "completed"
                };
                emit(EngineStreamEvent::ContextCompaction {
                    status: status.to_owned(),
                    checkpoint: None,
                    duration_ms: running.as_ref().map(|running| (now_ms() - running.started_at).max(0) as f64),
                    id: running.map_or_else(|| format!("omp-compaction-{}", uuid()), |running| running.id),
                    session_id: Some(worker.session_key.clone()),
                });
            }
            "auto_retry_start" => {
                let message = event.str_prop("errorMessage").unwrap_or_default().to_lowercase();
                let says = |words: [&str; 2]| words.iter().any(|word| message.contains(word));
                let reason = match () {
                    () if says(["429", "rate"]) => "rate-limit",
                    () if says(["503", "overload"]) => "capacity",
                    () => "connection",
                };
                let delay_ms = event.f64_prop("delayMs").unwrap_or(1000.0) as u64;
                emit(retry_event("waiting", event, reason, delay_ms));
            }
            "auto_retry_end" => {
                let status = if event.prop("success").is_some_and(ValueExt::truthy) { "resumed" } else { "failed" };
                emit(retry_event(status, event, "connection", 0));
            }
            _ => {}
        }
    }

    fn emit_scoped(&self, worker: &Worker, subagent_id: &str, event: impl FnOnce(&SubagentRecord) -> ScopedEvent) {
        let Some(emit) = self.current_event_emitter(worker) else { return };
        let scoped = {
            let subagents = worker.subagents.borrow();
            let Some(record) = subagents.get(subagent_id) else { return };
            Scoped {
                scope: record.scope.clone(),
                root_scope: None,
                origin: Origin::Bound,
                event: event(record),
                task_id: Some(record.subagent_id.clone()),
                detached: false,
                conversation_work: false,
            }
        };
        drop(emit(EngineStreamEvent::Scoped(Box::new(scoped))));
    }

    pub(super) fn handle_subagent_lifecycle(&self, worker: &Worker, frame: &Value) {
        let Some(payload) = frame.prop("payload") else { return };
        let Some(id) = filled(payload, "id") else { return };
        self.note_turn_activity(worker);
        ensure_subagent(worker, id, SubagentHint::read(payload), |record| {
            record.updated_at = now_ms();
            record.status = map_subagent_status(payload.str_prop("status"));
        });
        self.emit_scoped(worker, id, |record| ScopedEvent::ScopeStatus { status: record.status.as_str().to_owned(), text: None });
    }

    pub(super) fn handle_subagent_progress(&self, worker: &Worker, frame: &Value) {
        let Some(payload) = frame.prop("payload").filter(|payload| payload.is_object()) else { return };
        self.note_turn_activity(worker);
        let Some(id) = subagent_for_progress(worker, payload) else { return };
        let detail = format_subagent_progress(payload);
        ensure_subagent(worker, &id, SubagentHint::default(), |record| {
            record.updated_at = now_ms();
            if detail.is_some() {
                record.progress.clone_from(&detail);
            }
        });
        if let Some(text) = detail {
            self.emit_scoped(worker, &id, |_| ScopedEvent::AssistantText(TextEvent { text, ..TextEvent::default() }));
        }
    }

    pub(super) fn handle_subagent_event(&self, worker: &Worker, frame: &Value) {
        let Some(payload) = frame.prop("payload") else { return };
        let Some(id) = filled(payload, "id") else { return };
        let Some(event) = payload.prop("event").filter(|event| event.is_object()) else { return };
        note_command(worker, event);
        self.note_turn_activity(worker);
        ensure_subagent(worker, id, SubagentHint::default(), |record| record.updated_at = now_ms());
        let scoped = match event.str_prop("type") {
            Some("tool_execution_start") => tool_use(event).map(ScopedEvent::ToolUse),
            Some("tool_execution_end") => Some(ScopedEvent::ToolResult(ToolResult {
                tool_use_id: text_of(event, "toolCallId"),
                is_error: Some(event.bool_prop("isError") == Some(true)),
                ..ToolResult::default()
            })),
            _ => None,
        };
        if let Some(scoped) = scoped {
            self.emit_scoped(worker, id, |_| scoped);
        }
    }
}

fn note_command(worker: &Worker, event: &Value) {
    let Some(id) = event.str_prop("toolCallId") else { return };
    match event.str_prop("type") {
        Some("tool_execution_start") if event.prop("args").and_then(|args| args.str_prop("command")).is_some() => worker.children.started(id, false),
        Some("tool_execution_end") => {
            let details = event.prop("result").and_then(|result| result.prop("details"));
            let left = details.and_then(|details| details.arr_prop("backgroundJobs")).is_some_and(|jobs| !jobs.is_empty());
            // What the command left in the background is a job of this process and goes on after the result.
            if left || details.and_then(|details| details.prop("async")).and_then(|job| job.str_prop("state")) == Some("running") {
                worker.children.started(id, true);
            }
            worker.children.finished(id);
        }
        _ => {}
    }
}

fn tool_use(event: &Value) -> Option<ToolUse> {
    Some(ToolUse {
        tool_name: text_of(event, "toolName")?,
        tool_input: event.prop("args").cloned(),
        tool_use_id: text_of(event, "toolCallId"),
        session_id: None,
    })
}

fn retry_event(status: &str, event: &Value, reason: &str, delay_ms: u64) -> EngineStreamEvent {
    EngineStreamEvent::EngineRetry {
        status: status.to_owned(),
        attempt: event.f64_prop("attempt").unwrap_or(1.0) as u32,
        reason: reason.to_owned(),
        delay_ms,
        session_id: None,
    }
}

/// OMP took input that was meant for the goal's own run. The same words may also
/// be the `prompt` that joined this run; that one belongs to its turn.
fn take_goal_steer(worker: &Worker, event: &Value, prompt: Option<&str>) -> bool {
    let Some(watcher) = worker.goal_watcher.borrow().clone() else { return false };
    let text = event.prop("message").map(extract_message_text).unwrap_or_default();
    let text = trim(&text);
    let steer = watcher.pending_steers.borrow().iter().find(|steer| !steer.settled.get() && trim(&steer.text) == text).cloned();
    let Some(steer) = steer.filter(|_| prompt != Some(text)) else { return false };
    steer.applied(true);
    true
}

/// The prompt itself, or a steering message that OMP adopted.
fn handle_user_message_start(turn: &Rc<ActiveOmpTurn>, event: &Value) {
    let message = Rc::new(event.prop("message").cloned().unwrap_or_default());
    let delivered = extract_message_text(&message);
    let start = UserMessageStart { id: filled(event, "messageId").map(str::to_owned), message };
    if let Some(history) = &turn.history_input {
        let mut user_event = history.user_event.borrow_mut();
        let next = match &*user_event {
            // The optional stream ID can detect a duplicate event. The durable
            // history ID still comes from the exact payload on the active branch.
            UserEvent::NotSeen => {
                let is_prompt = turn.session_publication.borrow().is_some()
                    && delivered == turn.prompt_text
                    && start.message.f64_prop("timestamp").is_some_and(f64::is_finite);
                Some(if is_prompt { UserEvent::Seen(start.clone()) } else { UserEvent::Unclear })
            }
            UserEvent::Seen(seen) => {
                let same = (start.id.is_some() && start.id == seen.id) || is_deep_strict_equal(&start.message, &seen.message);
                same.then_some(UserEvent::Unclear)
            }
            UserEvent::Unclear => None,
        };
        if let Some(next) = next {
            *user_event = next;
        }
    }
    let text = trim(&delivered);
    if text.is_empty() {
        return;
    }
    let mut starts = turn.user_message_starts.borrow_mut();
    let is_known = |known: &UserMessageStart| match (&known.id, &start.id) {
        (Some(known), Some(id)) => known == id,
        _ => is_deep_strict_equal(&known.message, &start.message),
    };
    if starts.iter().any(is_known) {
        return;
    }
    starts.push(start);
    drop(starts);

    let matching = turn.pending_steers.borrow().iter().find(|steer| !steer.settled.get() && trim(&steer.text) == text).cloned();
    if text == trim(&turn.prompt_text) && turn.main_message_start.get() != Some(MainMessageStart::Observed) {
        // If admission raced the first same-text event, only the completed
        // transcript can distinguish the prompt from the pending steering.
        if turn.main_message_start.get().is_none() {
            let start = if matching.is_some() { MainMessageStart::Ambiguous } else { MainMessageStart::Observed };
            turn.main_message_start.set(Some(start));
        }
        return;
    }
    if let Some(steer) = matching {
        steer.applied_from_stream.set(true);
        steer.settled.set(true);
        turn.start_segment();
        steer.applied(true);
    }
}
