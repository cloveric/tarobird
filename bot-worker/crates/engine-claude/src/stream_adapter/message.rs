//! Routes every frame Claude writes to stdout.
use std::rc::Rc;

use tb_engine_api::errors::{Incomplete, IncompleteReason};
use tb_engine_api::{AdapterUsage, AnswerPhase, EngineStreamEvent, Origin, TextEvent, ToolProgress, ToolResult, ToolUse, errors};
use tb_js::hash::uuid;
use tb_js::json::{ValueExt, parse};
use tb_js::string::{head16, trim};
use tb_js::{AbortController, AbortSignal, JsError, Promise, Value, json};

use super::ClaudeStreamAdapter;
use super::types::*;
use crate::app_mcp::CLAUDE_APP_MCP_SERVER;
use crate::clock::now_ms;
use crate::errors::{claude_assistant_error, claude_error, claude_result_repeats_error};
use crate::kill::kill_process_tree;
use crate::native_control::ClaudeCommandState;
use crate::scoped_events::{ClaudeScopeOwner, same_sinks};
use crate::task_list::Checklist;
use crate::text::*;
use crate::turn_recovery::{claude_no_response_error, is_claude_no_response_placeholder};
use crate::visible_text::{PartialText, sanitize};

/// A text or thinking block that starts or grows.
enum PartialEvent<'a> {
    Start { index: i64, thinking: bool, text: &'a str },
    Delta { index: i64, thinking: bool, text: &'a str },
}

impl PartialEvent<'_> {
    fn is_thinking(&self) -> bool {
        match self {
            Self::Start { thinking, .. } | Self::Delta { thinking, .. } => *thinking,
        }
    }
}

fn partial_event(event: Option<&Value>) -> Option<PartialEvent<'_>> {
    let event = event?;
    let start = match event.str_prop("type")? {
        "content_block_start" => true,
        "content_block_delta" => false,
        _ => return None,
    };
    let index = event.i64_prop("index").filter(|index| *index >= 0)?;
    if start {
        let block = event.prop("content_block")?;
        let thinking = match block.str_prop("type")? {
            "text" => false,
            "thinking" => true,
            _ => return None,
        };
        let optional = |key: &str| match block.prop(key) {
            None => Some(None),
            Some(Value::String(text)) => Some(Some(text.as_str())),
            Some(_) => None,
        };
        let (text, thought) = (optional("text")?, optional("thinking")?);
        return Some(PartialEvent::Start { index, thinking, text: text.or(thought).unwrap_or_default() });
    }
    let delta = event.prop("delta")?;
    let (thinking, key) = match delta.str_prop("type")? {
        "text_delta" => (false, "text"),
        "thinking_delta" => (true, "thinking"),
        _ => return None,
    };
    Some(PartialEvent::Delta { index, thinking, text: delta.str_prop(key)? })
}

fn content(frame: &Value) -> &[Value] {
    frame.prop("message").and_then(|message| message.arr_prop("content")).map(Vec::as_slice).unwrap_or_default()
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    filled(value.str_prop(key))
}

fn is_tool_use(item: &Value) -> bool {
    item.str_prop("type") == Some("tool_use")
}

/// The call id of a `tool_result` block.
fn result_id(item: &Value) -> Option<&str> {
    if item.str_prop("type") == Some("tool_result") { item.str_prop("tool_use_id") } else { None }
}

fn number(usage: &Value, key: &str) -> Option<u64> {
    usage.f64_prop(key).map(|number| number as u64)
}

/// Claude reports cache reads and writes outside `input_tokens`.
fn cache_tokens(usage: &Value) -> Option<u64> {
    let read = number(usage, "cache_read_input_tokens");
    match number(usage, "cache_creation_input_tokens") {
        Some(written) => Some(read.unwrap_or(0) + written),
        None => read,
    }
}

pub(super) fn to_usage(usage: Option<&Value>, cost_usd: Option<f64>) -> Option<AdapterUsage> {
    let usage = usage.filter(|usage| usage.truthy())?;
    Some(AdapterUsage {
        input_tokens: number(usage, "input_tokens").unwrap_or(0),
        output_tokens: number(usage, "output_tokens").unwrap_or(0),
        cached_tokens: cache_tokens(usage),
        cost_usd,
        ..AdapterUsage::default()
    })
}

pub(super) fn markers(frame: &Value) -> Vec<&str> {
    marker_list(frame.prop("user_message_uuids"), frame.prop("user_message_uuid"))
}

pub(super) fn message_start(frame: &Value) -> bool {
    frame.str_prop("type") == Some("stream_event") && frame.prop("event").and_then(|event| event.str_prop("type")) == Some("message_start")
}

fn is_error(frame: &Value) -> bool {
    frame.prop("is_error").is_some_and(ValueExt::truthy)
}

fn text_event(text: String, delta: bool, worker: &Worker) -> TextEvent {
    TextEvent { text, delta, session_id: worker.session() }
}

impl ClaudeStreamAdapter {
    /// `{ ...task, ...metadata }` for the review of a finished task.
    fn review_entry(&self, worker: &Worker, task: Option<&TaskRef>, metadata: &TaskMetadata, seen_at: i64) -> TaskRef {
        let mut entry = task.map(|task| task.borrow().clone()).unwrap_or_default();
        entry.merge(metadata);
        if entry.on_engine_event.is_none() {
            entry.on_engine_event = worker.on_engine_event.read();
        }
        entry.last_seen_at = seen_at;
        entry.into_ref()
    }

    pub(super) fn handle_message(&self, worker: &WorkerRef, line: &str) {
        // Termination and pipe draining are asynchronous. A removed worker must
        // never re-register its session ID or publish late events into a new turn.
        if worker.retired.get() {
            return;
        }
        let Ok(mut frame) = parse(line) else { return };
        let locale = worker.pending_turn.borrow().as_ref().and_then(|turn| turn.locale);
        if let Some(notice) = claude_auto_mode_unchecked_notice(&frame, locale) {
            // A finished turn with some actions left undone, not a failed turn.
            let result = match frame.str_prop("result").filter(|result| !trim(result).is_empty()) {
                Some(result) => format!("{result}\n\n{notice}"),
                None => notice,
            };
            if let Value::Object(fields) = &mut frame {
                fields.insert("is_error".to_owned(), Value::Bool(false));
                fields.insert("result".to_owned(), Value::String(result));
            }
        }
        self.observe_account_quota(worker, &frame);
        // Side-question responses belong to the side channel only; they never
        // reach the foreground turn, task reviews or session bookkeeping.
        let side = worker.side.read();
        if side.is_some_and(|side| side.handle(&frame)) {
            return;
        }
        // Evidence only: never changes how a frame is routed below.
        self.observe_native_goal(worker, &frame);
        // Host-originated control responses and lifecycle frames; task frames are
        // only observed here and keep their existing routing below.
        if worker.control.handle(&frame) {
            return;
        }
        let kind = frame.str_prop("type").unwrap_or_default().to_owned();
        let kind = kind.as_str();
        if kind == "control_cancel_request" {
            let permission = frame.str_prop("request_id").and_then(|id| worker.pending_permission_requests.borrow().get(id).cloned());
            if let Some(permission) = permission {
                permission.abort();
                return;
            }
        }

        // The main conversation's commands and a subagent's: each runs in a shell that is Claude's own child.
        for item in content(&frame) {
            match item.str_prop("type") {
                Some("tool_use") if kind == "assistant" => worker.note_command(item.str_prop("id"), item.prop("input")),
                Some("tool_result") if kind == "user" => worker.children.finished(item.str_prop("tool_use_id").unwrap_or_default()),
                _ => {}
            }
        }

        // A launch acknowledgement may precede task_started, or arrive after the
        // foreground result. Refresh only this known call, once; replayed results
        // and unrelated stream activity must not hold a never-started call forever.
        if kind == "user" && !worker.background_tool_owners.borrow().is_empty() {
            for id in content(&frame).iter().filter_map(result_id) {
                let key = background_call_key(id, frame.str_prop("parent_tool_use_id"));
                let owner = worker.background_tool_owners.borrow().get(&key).cloned();
                if let Some(owner) = owner
                    && worker.explicit_background_tool_use_ids.borrow().contains(&key)
                    && !owner.borrow().launch_result_seen
                {
                    let mut owner = owner.borrow_mut();
                    owner.launch_result_seen = true;
                    owner.last_seen_at = now_ms();
                }
            }
        }

        // Claude Code builds system task_started/task_notification frames without
        // parent_tool_use_id, even for a task that a subagent launched. Recover the
        // launching Agent from the call binding its own tool_use registered, so the
        // nested task takes the child lifecycle path below, as it would with the id.
        if kind == "system"
            && matches!(frame.str_prop("subtype"), Some("task_started" | "task_notification"))
            && !frame.prop("parent_tool_use_id").is_some_and(ValueExt::truthy)
            && let Some(parent) = self.nested_background_call_parent(worker, &frame)
            && let Value::Object(fields) = &mut frame
        {
            fields.insert("parent_tool_use_id".to_owned(), Value::String(parent));
        }

        // --forward-subagent-text marks child events with the parent Agent tool id.
        // Keep those events out of the main transcript and out of the parent's tool
        // completion accounting. Public steps have their own immutable scope;
        // child control traffic cannot acquire the parent host capabilities.
        if let Some(parent) = text(&frame, "parent_tool_use_id") {
            if kind == "control_request" && frame.prop("request_id").is_some_and(ValueExt::truthy) {
                self.start_control_request(worker, frame);
                return;
            }
            return self.handle_child_message(worker, &frame, kind, parent);
        }

        let waiting = worker.pending().filter(|turn| turn.native_admission.get() && !turn.native_started.get());
        if let Some(waiting) = waiting
            && markers(&frame).contains(&waiting.native_command.borrow().as_str())
            && (matches!(kind, "assistant" | "result")
                || kind == "system" && frame.str_prop("subtype") == Some("status") && frame.str_prop("status") == Some("requesting")
                || message_start(&frame))
        {
            // A stamped model request/reply is stronger evidence than a missing
            // lifecycle notification. Do the ownership handoff before routing it.
            self.start_review_input(worker, &waiting);
        }
        let subtype = if kind == "system" { frame.str_prop("subtype").unwrap_or_default() } else { "" };
        if kind == "result" {
            worker.native_turn_open.set(false);
        }
        if subtype == "init" {
            if let Some(model) = frame.str_prop("model").filter(|model| !trim(model).is_empty()) {
                *worker.observed_model.borrow_mut() = Some(trim(model).to_owned());
                *worker.quota.model.borrow_mut() = Some(model.to_owned());
            }
            self.observe_fast_mode(worker, &frame, false);
        } else if kind == "result" {
            self.observe_fast_mode(worker, &frame, true);
        }
        self.observe_native_receipt(worker, &frame);
        let user_notification = to_user_task_notification_metadata(&frame);
        let has_active_turn =
            worker.pending_turn.borrow().is_some() || worker.continuation_turn.borrow().is_some() || worker.task_notification_turn_active.get();
        if kind == "assistant"
            || kind == "user" && user_notification.is_none()
            || subtype == "init" && has_active_turn
            || subtype == "status" && frame.str_prop("status") == Some("requesting")
            || message_start(&frame)
        {
            worker.native_turn_open.set(true);
        }
        let app_mcp = worker.app_mcp.read();
        if app_mcp.is_some_and(|app_mcp| app_mcp.handle(&frame)) {
            return;
        }

        if let Some(session_id) = text(&frame, "session_id") {
            match self.worker(session_id) {
                Some(owner) if !Rc::ptr_eq(&owner, worker) => {
                    self.fail_worker(worker, JsError::new(format!("Claude session {session_id} is already owned by another live worker")));
                    kill_process_tree(worker.child.pid(), Default::default());
                    self.remove_worker(worker);
                    return;
                }
                Some(_) => {}
                // Keep the logical alias until send_user_message returns, but publish the
                // real session id immediately. A second surface can now find this worker
                // during the first turn instead of spawning another CLI against the same
                // Claude session file.
                None => drop(self.workers.borrow_mut().insert(session_id.to_owned(), worker.clone())),
            }
            if worker.current_session_id.borrow().as_deref() != Some(session_id) {
                *worker.current_session_id.borrow_mut() = Some(session_id.to_owned());
            }
        }
        let seen_at = now_ms();
        if worker.task_notification_turn_active.get()
            && let Some(notification) = worker.pending_task_notification.borrow().as_ref()
        {
            notification.borrow_mut().last_seen_at = seen_at;
        }

        match subtype {
            "status" | "compact_boundary" => return self.handle_status(worker, &frame, subtype),
            "task_updated" => {
                if let Some(task_id) = frame.str_prop("task_id")
                    && frame.prop("patch").and_then(|patch| patch.bool_prop("is_backgrounded")) == Some(true)
                {
                    let call_id = worker.control.task(task_id).and_then(|task| task.tool_use_id);
                    self.adopt_backgrounded_call(worker, call_id.as_deref(), Some(task_id));
                }
            }
            "task_started" => {
                let metadata = to_task_notification_metadata(&frame);
                if frame.bool_prop("is_backgrounded") == Some(true) && worker.pending().is_some_and(|turn| turn.await_background_answer) {
                    self.adopt_backgrounded_call(worker, metadata.tool_use_id.as_deref(), metadata.task_id.as_deref());
                }
                // Claude 2.1.222 emits task_started/task_notification for foreground
                // local Bash calls once they run for a few seconds. Only a matching tool
                // use with run_in_background=true is detached work; treating the
                // foreground lifecycle as background leaves the restart guard busy after
                // the turn has already completed. Events without tool_use_id are kept for
                // compatibility with older Claude versions and non-tool task sources.
                let known = |id: &str| worker.explicit_background_tool_use_ids.borrow().contains(id);
                if filled(metadata.tool_use_id.as_deref()).is_none_or(known) {
                    self.track_background_task(worker, &metadata, None);
                }
                return;
            }
            "task_notification" => return self.handle_task_notification(worker, &frame, seen_at),
            _ => {}
        }
        if let Some(metadata) = user_notification {
            return self.handle_user_notification(worker, &metadata, seen_at);
        }

        if kind == "result"
            && let Some(fence) = worker.fence().filter(|fence| fence.open_turn.get())
        {
            let opener = text(&frame, "user_message_uuid");
            let unnamed = opener.is_none() && !frame.prop("user_message_uuids").is_some_and(ValueExt::truthy);
            if markers(&frame).iter().any(|uuid| fence.owned_commands.borrow().contains(*uuid))
                || unnamed && !is_task_notification_result(&frame) && worker.pending_turn.borrow().is_none() && !worker.task_notification_turn_active.get()
            {
                // The interrupted (or withdrawn-then-started) turn's own terminal frame,
                // named by the command that opened it. Never an answer or a review.
                // A clean result for the stopped command without a stop receipt: the
                // turn had already finished when the interrupt arrived.
                if fence.turn.borrow().is_some()
                    && !fence.receipt_stopped.get()
                    && !is_error(&frame)
                    && opener.is_none_or(|opener| fence.command.as_deref() == Some(opener))
                {
                    fence.too_late.set(true);
                }
                fence.open_turn.set(false);
                worker.native_turn_open.set(false);
                self.maybe_release_stop_fence(worker);
                return;
            }
        }

        if kind == "result" {
            let pending = worker.pending().filter(|turn| self.result_names_turn(&frame, turn));
            let named = pending.as_ref().is_some_and(|turn| turn.native_started.get());
            // A prompt written as the CLI dequeued a queued notification is folded into
            // that notification turn: its one result names the prompt but still carries
            // origin task-notification. That result is the prompt's own terminal frame.
            // The review closes as adopted (its earlier text stays its own) and the
            // prompt settles below on this result; its answer is never delivered again
            // as a background notification.
            let folded = pending.filter(|turn| !named && turn.prompt_written.get() && !turn.native_admission.get());
            if !named && (is_task_notification_result(&frame) || worker.task_notification_turn_active.get()) {
                let Some(folded) = folded else { return self.finish_review(worker, &frame, false) };
                folded.absorbed_review.set(true);
                self.finish_review(worker, &json!({ "type": "review_adopted" }), true);
            }
        }

        if subtype == "init" {
            // Settle any expired grace-window notification before deciding whether a
            // stray system/init frame belongs to a review turn; otherwise an expired
            // pending_task_notification would permanently latch task_notification_turn_active.
            // Keep zero-grace test fixtures intact when init follows in the same turn batch.
            if self.task_notification_start_grace_ms > 0 {
                self.advance_task_notification_queue(worker);
            }
            // Only arm task-notification suppression when NO real turn is in flight.
            // Otherwise a mid-turn re-init (e.g. /compact re-initializes the session)
            // would arm the flag and swallow the FIRST assistant chunk of the resumed
            // turn. The pending_turn init handler below covers the in-turn re-init case.
            let active = self.active_pending_turn(worker);
            if let Some(notification) = worker.notification()
                && active.is_none()
                && !worker.fence().is_some_and(|fence| fence.open_turn.get())
            {
                self.ensure_review_scope(worker, &notification);
                worker.suppress_next_task_notification_assistant.set(true);
                worker.task_notification_turn_active.set(true);
                worker.native_turn_open.set(true);
                worker.clear_review_text();
                return;
            }
            if let Some(turn) = active {
                let mut warnings = read_claude_mcp_server_warnings(frame.prop("mcp_server_errors"));
                warnings.retain(|warning| !turn.engine_warnings.borrow().contains(warning));
                if !warnings.is_empty() {
                    let shown = render_claude_mcp_warnings(&warnings);
                    turn.engine_warnings.borrow_mut().extend(warnings);
                    self.emit_engine_event(worker, EngineStreamEvent::AssistantText(text_event(shown, false, worker)), None);
                }
                self.emit_engine_event(worker, EngineStreamEvent::Session { session_id: worker.session() }, None);
                return;
            }
        }

        match kind {
            "assistant" if worker.task_notification_turn_active.get() => self.handle_review_answer(worker, &frame),
            "user" if worker.task_notification_turn_active.get() => self.handle_review_tool_results(worker, &frame),
            "stream_event" => self.handle_stream_event(worker, &frame),
            "assistant" if worker.suppress_next_task_notification_assistant.replace(false) => {}
            "assistant" => {
                if let Some(turn) = self.active_pending_turn(worker) {
                    self.handle_answer(worker, &turn, &frame);
                }
            }
            "user" => {
                if let Some(turn) = self.active_pending_turn(worker) {
                    self.handle_tool_results(worker, &turn, &frame);
                }
            }
            "control_request" => {
                if let Some(turn) = self.active_pending_turn(worker) {
                    turn.background_completion_timer.take();
                }
                self.start_control_request(worker, frame);
            }
            "result" => match self.active_pending_turn(worker) {
                Some(turn) => self.handle_result(worker, &turn, frame, seen_at),
                None => {
                    worker.native_turn_open.set(false);
                    worker.pending_task_notification.take();
                    worker.suppress_next_task_notification_assistant.set(false);
                    worker.task_notification_turn_active.set(false);
                    worker.clear_review_text();
                    self.anchor_queued_task_notifications(worker, seen_at);
                    self.resolve_task_notification_waiters(worker);
                }
            },
            _ => {}
        }
    }

    /// A frame of a sub-agent, or of a task that one launched.
    fn handle_child_message(&self, worker: &WorkerRef, frame: &Value, kind: &str, parent: &str) {
        let is_start = kind == "system" && frame.str_prop("subtype") == Some("task_started");
        let child_scope = worker.scoped.find_delegate(parent);
        if let Some(scope) = &child_scope {
            worker.scoped.accept(scope, frame, None);
            let child = || BackgroundTask {
                input_owner_key: scope.owner.input_owner_key.clone(),
                turn_id: scope.owner.turn_id,
                on_engine_event: Some(scope.owner.emit.clone()),
                last_seen_at: now_ms(),
                parent_tool_use_id: Some(parent.to_owned()),
                ..BackgroundTask::default()
            };
            if kind == "assistant" {
                let calls = || content(frame).iter().filter(|item| is_tool_use(item)).filter_map(|item| Some((item, item.str_prop("id")?)));
                for (_, id) in calls().filter(|(item, _)| is_explicit_background_tool_input(item.prop("input"))) {
                    self.remember_background_tool(worker, id, child().into_ref());
                }
                for (item, id) in calls() {
                    if let Some(task_id) = task_output_task_id(item.str_prop("name"), item.prop("input")) {
                        worker.task_output_tool_use_ids.borrow_mut().insert(format!("{}\0{id}", scope.scope.id), task_id);
                    }
                }
            }
            if kind == "user" {
                for item in content(frame) {
                    let Some(id) = result_id(item) else { continue };
                    let task_id = worker.task_output_tool_use_ids.borrow_mut().shift_remove(&format!("{}\0{id}", scope.scope.id));
                    if let Some(task_id) = task_id
                        && worker.task(&task_id).is_some_and(|task| task.borrow().parent_tool_use_id.as_deref() == Some(parent))
                    {
                        self.settle_collected_background_task(worker, &task_id, item.prop("content"));
                    }
                }
            }
            if is_start {
                self.track_background_task(worker, &to_task_notification_metadata(frame), Some(&child()));
            }
        }
        let notification = if kind == "system" && frame.str_prop("subtype") == Some("task_notification") {
            Some(to_task_notification_metadata(frame))
        } else {
            to_user_task_notification_metadata(frame)
        };
        if let Some(notification) = notification
            && let Some(task_id) = filled(notification.task_id.as_deref())
            && let Some(task) = worker.task(task_id)
            && task.borrow().parent_tool_use_id.as_deref() == Some(parent)
            && notification.is_monitor_event != Some(true)
        {
            self.emit_background_task_finished(worker, &notification, Some(&task), false);
            // Child review remains inside its own Agent. Consume the lifecycle,
            // never open the root review slot or borrow root permissions.
            if let Some(status) = notification.status.as_deref()
                && matches!(status, "completed" | "failed" | "stopped" | "cancelled" | "canceled")
            {
                self.settle_collected_task(worker, task_id, status);
            }
        }
        if child_scope.is_none() && is_start {
            let captured = text(frame, "tool_use_id")
                .and_then(|id| worker.background_tool_owners.borrow().get(&background_call_key(id, Some(parent))).cloned())
                .filter(|owner| owner.borrow().parent_tool_use_id.as_deref() == Some(parent));
            if let Some(captured) = captured {
                let captured = captured.borrow().clone();
                self.track_background_task(worker, &to_task_notification_metadata(frame), Some(&captured));
            }
        }
        let Some((scope, turn)) = child_scope.zip(worker.pending()) else { return };
        if scope.owner.turn_id != Some(turn.turn_id)
            || !same_sinks(Some(&scope.owner.emit), turn.on_engine_event.as_ref())
            || worker.task_notification_turn_active.get()
            || !turn.outstanding_tool_use_ids.borrow().contains(parent)
        {
            return;
        }
        turn.background_completion_timer.take();
        if kind == "assistant" {
            let raw: String = content(frame).iter().filter(|item| item.str_prop("type") == Some("text")).filter_map(|item| item.str_prop("text")).collect();
            let text = sanitize(&raw);
            if !text.is_empty() {
                let event = ToolProgress { tool_use_id: parent.to_owned(), text, delta: false, session_id: worker.session() };
                self.emit_engine_event(worker, EngineStreamEvent::ToolProgress(event), None);
            }
        }
    }

    fn handle_status(&self, worker: &WorkerRef, frame: &Value, subtype: &str) {
        // Parent-tool events were routed above. Do not borrow the foreground
        // sink while an out-of-band task review owns this stream.
        let pending = if worker.task_notification_turn_active.get() { None } else { self.active_pending_turn(worker) };
        let Some(pending) = pending.filter(|turn| turn.prompt_written.get()) else { return };
        let compaction = |id: String, status: &str| EngineStreamEvent::ContextCompaction {
            id,
            status: status.to_owned(),
            checkpoint: None,
            duration_ms: None,
            session_id: worker.session(),
        };
        if subtype == "status" {
            let status = frame.str_prop("status");
            let receipts = !pending.discussion_receipt_candidates.borrow().is_empty() || !pending.discussion_task_receipts.borrow().is_empty();
            if receipts && matches!(status, Some("requesting" | "compacting")) {
                self.attribute_discussion_receipts_to_request(worker, &pending, frame);
            }
            if status == Some("compacting") && pending.compaction_id.borrow().is_none() {
                let id = uuid();
                *pending.compaction_id.borrow_mut() = Some(id.clone());
                self.emit_engine_event(worker, compaction(id, "started"), None);
            }
            // status:null/requesting is not evidence that compaction succeeded.
            return;
        }
        let boundary = text(frame, "uuid");
        if let Some(boundary) = boundary {
            let mut seen = pending.compaction_boundaries.borrow_mut();
            if !seen.insert(boundary.to_owned()) {
                return;
            }
            trim_oldest(&mut seen, 128);
        }
        let id = pending.compaction_id.take().or_else(|| boundary.map(str::to_owned)).unwrap_or_else(uuid);
        self.emit_engine_event(worker, compaction(id, "completed"), None);
    }

    fn handle_task_notification(&self, worker: &WorkerRef, frame: &Value, seen_at: i64) {
        let metadata = to_task_notification_metadata(frame);
        let task_id = filled(metadata.task_id.as_deref());
        let install = |entry: TaskRef| {
            if self.foreign_review_active(worker, metadata.task_id.as_deref()) {
                worker.queued_task_notifications.borrow_mut().push(QueuedNotification { entry, review_turn: false });
            } else {
                *worker.pending_task_notification.borrow_mut() = Some(entry);
            }
        };
        if task_id.is_some_and(|id| worker.collected_background_task_ids.borrow().contains(id) || worker.retired_background_task_ids.borrow().contains(id)) {
            // Preserve the id until the associated origin=result arrives so that a
            // result without task_id can still be recognized and suppressed.
            return install(self.review_entry(worker, None, &metadata, seen_at));
        }
        let task = task_id.and_then(|id| worker.task(id));
        if task.is_none() && filled(metadata.tool_use_id.as_deref()).is_some_and(|id| !worker.explicit_background_tool_use_ids.borrow().contains(id)) {
            return;
        }
        self.track_discussion_system_notification(worker, &metadata, task.as_ref());
        self.emit_background_task_finished(worker, &metadata, task.as_ref(), false);
        install(self.review_entry(worker, task.as_ref(), &metadata, seen_at));
    }

    fn handle_user_notification(&self, worker: &WorkerRef, metadata: &TaskMetadata, seen_at: i64) {
        let task = metadata.task_id.as_deref().and_then(|id| worker.task(id));
        self.emit_background_task_finished(worker, metadata, task.as_ref(), true);
        let entry = self.review_entry(worker, task.as_ref(), metadata, seen_at);
        if self.foreign_review_active(worker, metadata.task_id.as_deref()) {
            worker.queued_task_notifications.borrow_mut().push(QueuedNotification { entry, review_turn: true });
            return;
        }
        let keep = |entry| drop(worker.pending_task_notification.borrow_mut().replace(entry));
        if worker.fence().is_some_and(|fence| fence.open_turn.get()) {
            // Taken into the fenced turn, not a review of its own: keep only the
            // ownership metadata, exactly as for the system-frame variant.
            return keep(entry);
        }
        if let Some(own) = self.active_pending_turn(worker)
            && own.prompt_written.get()
            && worker.native_turn_open.get()
            && worker.control.command_state(&own.native_command.borrow()) == Some(ClaudeCommandState::Started)
        {
            // Delivered inside the prompt's own running turn (Claude started its
            // command and has not completed it): the rest of this turn still
            // answers the prompt. Keep only the ownership metadata, as above.
            self.record_foreground_discussion_receipt(worker, &own, metadata, task.as_ref());
            return keep(entry);
        }
        self.ensure_review_scope(worker, &entry);
        keep(entry);
        worker.task_notification_turn_active.set(true);
        worker.native_turn_open.set(true);
        worker.clear_review_text();
    }

    fn handle_review_answer(&self, worker: &WorkerRef, frame: &Value) {
        let scope = worker.notification().and_then(|review| review.borrow().review_scope.clone());
        if let Some(scope) = scope {
            worker.scoped.accept(&scope, frame, None);
        }
        for item in content(frame) {
            let report = |phase, tool| report_answer_progress(worker.notification().as_ref(), phase, tool);
            match item.str_prop("type") {
                Some("thinking") => report(AnswerPhase::Thinking, None),
                Some("tool_use") => {
                    let Some(id) = text(item, "id") else { continue };
                    let (name, input) = (item.str_prop("name"), item.prop("input"));
                    report(AnswerPhase::Working, name);
                    if let Some(review) = worker.notification() {
                        self.observe_review_call(worker, &review, id, name, input);
                    }
                    if let Some(task_id) = task_output_task_id(name, input) {
                        worker.task_output_tool_use_ids.borrow_mut().insert(id.to_owned(), task_id);
                    }
                    let turn_id = worker.notification().and_then(|review| review.borrow().turn_id);
                    worker.task_list.begin(id, name, input, turn_id);
                }
                Some("text") => {
                    let visible = sanitize(item.str_prop("text").unwrap_or_default());
                    if visible.is_empty() {
                        continue;
                    }
                    report(AnswerPhase::Replying, None);
                    let mut answer = worker.task_notification_assistant_text.borrow_mut();
                    *answer = append_assistant_text(&answer, &visible);
                    if has_delivery_tag(&visible) {
                        let mut delivery = worker.task_notification_delivery_text.borrow_mut();
                        *delivery = append_assistant_text(&delivery, &visible);
                    }
                }
                _ => {}
            }
        }
    }

    /// A tool call made while Claude reviews a finished background task.
    fn observe_review_call(&self, worker: &WorkerRef, review: &TaskRef, id: &str, name: Option<&str>, input: Option<&Value>) {
        let owner = review.borrow().clone();
        let review_task_id = filled(owner.meta.task_id.as_deref());
        let app_mcp = worker.app_mcp.read();
        let is_current = || -> Rc<dyn Fn() -> bool> {
            let (worker, review) = (Rc::downgrade(worker), Rc::downgrade(review));
            Rc::new(move || {
                worker.upgrade().is_some_and(|worker| {
                    worker.task_notification_turn_active.get()
                        && worker.stop_fence.borrow().is_none()
                        && worker.pending_task_notification.borrow().as_ref().is_some_and(|current| std::ptr::eq(Rc::as_ptr(current), review.as_ptr()))
                })
            })
        };
        let artifact_signal = owner.teamwork_background_artifact_signal.as_ref();
        if let (Some(_), Some(signal), Some(directives), Some(app_mcp)) = (review_task_id, artifact_signal, &owner.teamwork_artifact_directives, &app_mcp) {
            let directives = directives.clone();
            let enqueue = Rc::new(move |path: &str, directive: String| drop(directives.borrow_mut().insert(path.to_owned(), directive)));
            app_mcp.observe_review_file(id, name, input, signal, is_current(), enqueue);
        }
        let batch = format!("mcp__{CLAUDE_APP_MCP_SERVER}__app_send_batch");
        if let (Some(task_id), Some(signal), Some(slots)) = (review_task_id, &owner.background_artifact_signal, &owner.background_artifact_slots)
            && (artifact_signal.is_none() || name == Some(batch.as_str()))
            && filled(owner.parent_tool_use_id.as_deref()).is_none()
            && !owner.is_monitor()
            && owner.discussion_owned != Some(true)
            && worker.stop_fence.borrow().is_none()
            && is_reviewable_artifact_status(owner.meta.status.as_deref())
            && let Some(registered) = worker.task(task_id)
            && same_rc(registered.borrow().background_artifact_slots.as_ref(), Some(slots))
        {
            let lifetime = registered.borrow_mut().artifact_binding_lifetime.get_or_insert_with(AbortController::new).signal();
            if let Some(app_mcp) = &app_mcp {
                app_mcp.observe_review_artifact(id, name, input, &AbortSignal::any([lifetime, signal.clone()]), is_current(), slots);
            }
        }
        if is_explicit_background_tool_input(input) {
            let discussion_work = if owner.is_monitor() || !is_discussion_answer_tool(name) {
                None
            } else {
                review_task_id.and_then(|task_id| worker.task(task_id)).and_then(|task| task.borrow().discussion_work.clone())
            };
            let inherited = self.inherited_artifact_capability(worker, &owner);
            let call = BackgroundTask {
                input_owner_key: owner.input_owner_key.clone(),
                turn_id: owner.turn_id,
                on_engine_event: owner.on_engine_event.clone(),
                on_approval_request: owner.on_approval_request.clone(),
                review_identity: owner.review_identity.clone(),
                discussion_owned: owner.discussion_owned,
                discussion_work,
                last_seen_at: now_ms(),
                background_artifact_signal: inherited.as_ref().map(|(signal, _)| signal.clone()),
                artifact_session_id: inherited.map(|(_, session_id)| session_id),
                ..BackgroundTask::default()
            };
            self.remember_background_tool(worker, id, call.into_ref());
        }
    }

    fn handle_review_tool_results(&self, worker: &WorkerRef, frame: &Value) {
        let scope = worker.notification().and_then(|review| review.borrow().review_scope.clone());
        if let Some(scope) = scope {
            worker.scoped.accept(&scope, frame, None);
        }
        for item in content(frame) {
            let Some(id) = filled(result_id(item)) else { continue };
            let review = worker.notification();
            report_answer_progress(review.as_ref(), AnswerPhase::Thinking, None);
            worker.task_list.finish(id, item.bool_prop("is_error") == Some(true), frame.prop("tool_use_result"));
            if is_error(item) {
                let call = worker.background_tool_owners.borrow().get(id).cloned();
                let identity = review.and_then(|review| review.borrow().review_identity.clone());
                if call.is_some_and(|call| {
                    let call = call.borrow();
                    call.discussion_work.is_some() && same_rc(call.review_identity.as_ref(), identity.as_ref())
                }) {
                    worker.forget_call(id);
                }
            }
            let task_id = worker.task_output_tool_use_ids.borrow_mut().shift_remove(id);
            if let Some(task_id) = task_id {
                self.settle_collected_background_task(worker, &task_id, item.prop("content"));
            }
        }
    }

    fn handle_stream_event(&self, worker: &WorkerRef, frame: &Value) {
        if worker.task_notification_turn_active.get() {
            let review = worker.notification();
            let scope = review.as_ref().and_then(|review| review.borrow().review_scope.clone());
            if let Some(scope) = scope {
                worker.scoped.accept(&scope, frame, None);
            }
            if let Some(event) = partial_event(frame.prop("event")) {
                let phase = if event.is_thinking() { AnswerPhase::Thinking } else { AnswerPhase::Replying };
                report_answer_progress(review.as_ref(), phase, None);
            }
            return;
        }
        // Synthetic background reviews and child-agent text keep their existing
        // dedicated delivery path. Never mix them into a foreground transcript.
        if worker.suppress_next_task_notification_assistant.get() {
            return;
        }
        let Some(event) = partial_event(frame.prop("event")) else { return };
        let Some(pending) = self.active_pending_turn(worker) else { return };
        let thinking = event.is_thinking();
        let slot = if thinking { &pending.partial_thinking } else { &pending.partial_text };
        let (block, added) = match event {
            PartialEvent::Start { index, text, .. } => {
                let block = Rc::new(PartialBlock { index, text: PartialText::default().into() });
                *slot.borrow_mut() = Some(block.clone());
                (block, text)
            }
            PartialEvent::Delta { index, text, .. } => match slot.read().filter(|block| block.index == index) {
                Some(block) => (block, text),
                None => return,
            },
        };
        let continuation = !block.text.borrow().visible().is_empty();
        let shown = block.text.borrow_mut().push(added);
        let Some(shown) = shown.filter(|shown| !shown.is_empty()) else { return };
        pending.background_completion_timer.take();
        let event = text_event(shown, continuation, worker);
        if thinking {
            self.emit_engine_event(worker, EngineStreamEvent::Thinking(event), None);
            return;
        }
        if let Some(on_progress) = &pending.on_progress {
            let progress = append_assistant_text(&pending.assistant_text.borrow(), block.text.borrow().visible());
            on_progress(&progress);
        }
        self.emit_engine_event(worker, EngineStreamEvent::AssistantText(event), None);
    }

    /// An assistant message of the foreground turn.
    fn handle_answer(&self, worker: &WorkerRef, turn: &TurnRef, frame: &Value) {
        if let Some(failure) = claude_assistant_error(frame) {
            turn.background_completion_timer.take();
            *turn.assistant_error.borrow_mut() = Some(sanitize(&failure));
            return;
        }
        turn.assistant_error.take();
        // The main conversation's own messages only; a subagent's are not on this session's chain.
        if let Some(id) = text(frame, "uuid") {
            *turn.last_assistant_uuid.borrow_mut() = Some(id.to_owned());
        }
        let synthetic = frame.prop("message").and_then(|message| message.str_prop("model")) == Some("<synthetic>");
        let items = content(frame);
        // CLI resume placeholders are transcript padding, not model answers.
        // Keep the real foreground slot waiting for its own terminal result.
        if synthetic && items.len() == 1 && items[0].str_prop("text").is_some_and(is_claude_no_response_placeholder) {
            turn.last_assistant_was_no_response_placeholder.set(true);
            return;
        }
        turn.last_assistant_was_no_response_placeholder.set(false);
        turn.background_completion_timer.take();
        let mut answer = String::new();
        for item in items {
            match item.str_prop("type") {
                Some("thinking") if text(item, "thinking").is_some() => {
                    let complete = sanitize(item.str_prop("thinking").unwrap_or_default());
                    let partial = turn.partial_thinking.take().map(|block| block.text.borrow().visible().to_owned()).filter(|text| !text.is_empty());
                    let rest = partial.as_deref().and_then(|partial| complete.strip_prefix(partial));
                    let shown = rest.unwrap_or(&complete);
                    if !shown.is_empty() {
                        let event = text_event(shown.to_owned(), rest.is_some(), worker);
                        self.emit_engine_event(worker, EngineStreamEvent::Thinking(event), None);
                    }
                }
                Some("tool_use") => self.handle_tool_use(worker, turn, item),
                Some("text") => answer.push_str(item.str_prop("text").unwrap_or_default()),
                _ => {}
            }
        }
        let text = sanitize(&answer);
        if text.is_empty() {
            return;
        }
        let placeholder = is_claude_no_response_placeholder(&text);
        if frame.prop("isSynthetic").is_none_or(|flag| !flag.truthy()) && !synthetic && !placeholder {
            self.record_requested_discussion_receipts(worker, turn);
        }
        let joined = append_assistant_text(&turn.assistant_text.borrow(), &text);
        *turn.assistant_text.borrow_mut() = joined;
        if has_delivery_tag(&text) {
            let mut delivery = turn.intermediate_delivery_text.borrow_mut();
            *delivery = append_assistant_text(&delivery, &text);
        }
        if let Some(on_progress) = &turn.on_progress {
            let progress = turn.assistant_text.read();
            on_progress(&progress);
        }
        let partial = turn.partial_text.read();
        if !trim(&text).is_empty() && !placeholder {
            for receipt in turn.foreground_task_receipts.borrow().iter().flat_map(|receipts| receipts.values()) {
                // The completed assistant frame may replay a stream that began before this receipt.
                if receipt.partial_at_receipt.is_none() || !same_partial(receipt.partial_at_receipt.as_ref(), partial.as_ref()) {
                    receipt.answered.set(true);
                }
            }
        }
        turn.partial_text.take();
        let partial = partial.map(|block| block.text.borrow().visible().to_owned()).filter(|partial| !partial.is_empty());
        let rest = partial.as_deref().and_then(|partial| text.strip_prefix(partial));
        let remaining = rest.unwrap_or(&text);
        if !remaining.is_empty() {
            let event = text_event(remaining.to_owned(), rest.is_some(), worker);
            self.emit_engine_event(worker, EngineStreamEvent::AssistantText(event), None);
        }
    }

    fn handle_tool_use(&self, worker: &WorkerRef, turn: &TurnRef, item: &Value) {
        let (name, input) = (item.str_prop("name"), item.prop("input"));
        let id = text(item, "id");
        if let Some(id) = id {
            let app_mcp = worker.app_mcp.read();
            if let (Some(session_id), Some(tools), Some(name), Some(app_mcp)) =
                (worker.session().filter(|session| !session.is_empty()), &turn.app_platform_tools, name, app_mcp)
                && turn.prompt_written.get()
            {
                app_mcp.observe(id, name, input, tools, &session_id, &turn.approval_abort_controller.signal());
            }
            // Tracked so a long SILENT tool call is not mistaken for a finished
            // turn by the background-task settle timer.
            if turn.outstanding_tool_use_ids.borrow_mut().insert(id.to_owned()) {
                turn.observed_tool_calls.set(turn.observed_tool_calls.get() + 1);
            }
            if turn.pending_tool_names.borrow().len() < 8 {
                let shown = name.map_or("Unknown tool", |name| head16(name, 80)).to_owned();
                turn.pending_tool_names.borrow_mut().insert(id.to_owned(), shown);
            }
            if let Some(emit) = &turn.on_engine_event {
                let owner =
                    ClaudeScopeOwner { emit: emit.clone(), turn_id: Some(turn.turn_id), origin: Origin::Bound, input_owner_key: turn.input_owner_key.clone() };
                worker.scoped.register_delegate(id, name.unwrap_or_default(), input, &owner, None);
            }
            if is_explicit_background_tool_input(input) {
                let call = BackgroundTask {
                    input_owner_key: turn.input_owner_key.clone(),
                    turn_id: Some(turn.turn_id),
                    on_engine_event: turn.on_engine_event.clone(),
                    on_approval_request: turn.on_approval_request.clone(),
                    discussion_owned: Some(turn.await_background_answer),
                    discussion_answer_task: turn.await_background_answer && is_discussion_answer_tool(name),
                    last_seen_at: now_ms(),
                    ..BackgroundTask::default()
                };
                self.remember_background_tool(worker, id, call.into_ref());
            }
            if let Some(task_id) = task_output_task_id(name, input) {
                worker.task_output_tool_use_ids.borrow_mut().insert(id.to_owned(), task_id);
            }
            if name == Some("Read") && turn.await_background_answer {
                self.track_discussion_output_read(worker, turn, id, input);
            }
            if worker.task_list.begin(id, name, input, Some(turn.turn_id)) {
                return;
            }
        }
        let event = ToolUse {
            tool_name: filled(name).unwrap_or("Unknown tool").to_owned(),
            tool_input: input.cloned(),
            tool_use_id: id.map(str::to_owned),
            session_id: worker.session(),
        };
        self.emit_engine_event(worker, EngineStreamEvent::ToolUse(event), None);
    }

    /// Tool results of the foreground turn.
    fn handle_tool_results(&self, worker: &WorkerRef, turn: &TurnRef, frame: &Value) {
        turn.background_completion_timer.take();
        let results: Vec<&Value> = content(frame).iter().filter(|item| item.str_prop("type") == Some("tool_result")).collect();
        let single = results.len() == 1;
        let envelope = frame.prop("tool_use_result").filter(|_| single);
        let moved = backgrounded_task_id(envelope);
        for item in results {
            let id = filled(item.str_prop("tool_use_id"));
            let failed = is_error(item);
            if let Some(id) = id {
                // Claude moved this blocking call aside; its task now reports later.
                if let Some(moved) = &moved {
                    self.adopt_backgrounded_call(worker, Some(id), Some(moved));
                }
                let owned = turn.outstanding_tool_use_ids.borrow_mut().shift_remove(id);
                if owned {
                    turn.observed_tool_results.set(turn.observed_tool_results.get() + 1);
                    let outstanding = turn.outstanding_tool_use_ids.borrow();
                    turn.discussion_receipt_candidates.borrow_mut().retain(|_, candidate| {
                        if candidate.phase != ReceiptPhase::Waiting || !candidate.tool_use_ids.contains(id) {
                            return true;
                        }
                        if candidate.source == ReceiptSource::Read && failed {
                            return false;
                        }
                        if candidate.tool_use_ids.iter().all(|id| !outstanding.contains(id)) {
                            candidate.phase = ReceiptPhase::Ready;
                        }
                        true
                    });
                }
                turn.pending_tool_names.borrow_mut().shift_remove(id);
                worker.scoped.finish_delegate(id, Some(turn.turn_id), if failed { "error" } else { "done" }, None);
                let task_id = worker.task_output_tool_use_ids.borrow_mut().shift_remove(id);
                if let Some(task_id) = task_id {
                    self.settle_collected_background_task(worker, &task_id, item.prop("content"));
                }
                match worker.task_list.finish(id, item.bool_prop("is_error") == Some(true), envelope) {
                    Checklist::NotOurs => {}
                    Checklist::None => continue,
                    Checklist::Shown(list) => {
                        let session_id = worker.session();
                        let event = ToolUse {
                            tool_name: "TodoWrite".to_owned(),
                            tool_input: Some(list),
                            tool_use_id: Some(format!("claude-task-list:{}", session_id.as_deref().unwrap_or("null"))),
                            session_id,
                        };
                        self.emit_engine_event(worker, EngineStreamEvent::ToolUse(event), None);
                        continue;
                    }
                }
            }
            let result = ToolResult {
                tool_use_id: id.map(str::to_owned),
                output: flatten_claude_tool_result_content(item.prop("content")),
                is_error: Some(item.bool_prop("is_error") == Some(true)),
                session_id: worker.session(),
                ..ToolResult::default()
            };
            self.emit_engine_event(worker, EngineStreamEvent::ToolResult(claude_tool_evidence(envelope).apply(result)), None);
        }
    }

    /// The result that may end the foreground turn.
    fn handle_result(&self, worker: &WorkerRef, pending: &TurnRef, mut frame: Value, seen_at: i64) {
        let names_turn = self.result_names_turn(&frame, pending);
        if pending.native_admission.get() && !names_turn {
            return;
        }
        let native_command = pending.native_command.read();
        let own_state = worker.control.command_state(&native_command);
        // Messages that ran together as one turn name the last as opener; the
        // marker list (request_marker_lists_v1) still names this turn's command.
        let opener = text(&frame, "user_message_uuid");
        let result_commands = marker_list(frame.prop("user_message_uuids"), None);
        let carries_own = opener == Some(native_command.as_str()) || result_commands.contains(&native_command.as_str());
        if let Some(opener) = opener
            && !carries_own
            && worker.control.command_state(opener).is_some()
            && own_state != Some(ClaudeCommandState::Completed)
        {
            // Another own command's native turn (this turn's command was not
            // folded into it): never this turn's answer.
            return;
        }
        let unnamed = opener.is_none() && result_commands.is_empty();
        // Claude can publish task_started only after finishing its main reply.
        // A long summary must not consume this bounded start grace in advance.
        // Anchor only this turn's still-unregistered calls, never older owners.
        for owner in self.unstarted_background_calls(worker) {
            let mut owner = owner.borrow_mut();
            if owner.review_identity.is_none()
                && owner.turn_id == Some(pending.turn_id)
                && same_sinks(owner.on_engine_event.as_ref(), pending.on_engine_event.as_ref())
            {
                owner.last_seen_at = seen_at;
            }
        }
        // An empty/error-echo terminal result cannot turn an unresolved API
        // failure into success. Genuine subsequent assistant output clears it.
        let known_error = pending.assistant_error.read();
        if claude_result_repeats_error(known_error.as_deref(), Some(&sanitize(frame.str_prop("result").unwrap_or_default())))
            && let Value::Object(fields) = &mut frame
        {
            fields.insert("is_error".to_owned(), Value::Bool(true));
            fields.insert("result".to_owned(), known_error.clone().unwrap_or_default().into());
        }
        let failed = is_error(&frame);
        let result = text(&frame, "result");
        if !failed
            && pending.last_assistant_was_no_response_placeholder.get()
            && result.is_none_or(|result| trim(result).is_empty() || is_claude_no_response_placeholder(result))
        {
            // This is a foreground terminal frame, not a process failure. Unrelated
            // background tasks and their waiters still belong to the live worker.
            self.remember_interrupted_turn(worker, pending);
            worker.scoped.finish_turn(pending.turn_id, "error");
            worker.pending_turn.take();
            self.clear_pending_turn_timeout(pending);
            self.mark_worker_activity(worker);
            self.abandon_unfolded_steers(worker, pending);
            self.anchor_queued_task_notifications(worker, seen_at);
            pending.reject(claude_no_response_error(pending.locale));
            return;
        }
        worker.native_turn_open.set(false);
        pending.background_completion_timer.take();
        worker.suppress_next_task_notification_assistant.set(false);
        // Claude cut this turn for a send-now input that still waits: that input
        // runs next and continues this host turn through the steer continuation.
        let send_now_cut = frame.bool_prop("is_error") == Some(true) && self.is_send_now_cut(worker, pending, &frame);
        let outcome = if send_now_cut {
            "stopped"
        } else if failed {
            "error"
        } else {
            "done"
        };
        worker.scoped.finish_turn(pending.turn_id, outcome);
        if failed && !send_now_cut {
            self.remember_interrupted_turn(worker, pending);
            worker.pending_turn.take();
            self.mark_worker_activity(worker);
            self.clear_pending_turn_timeout(pending);
            self.abandon_unfolded_steers(worker, pending);
            self.anchor_queued_task_notifications(worker, seen_at);
            let detail = [
                Some(sanitize(result.unwrap_or_default())),
                known_error,
                Some(trim(&pending.assistant_text.borrow()).to_owned()),
                Some(sanitize(&render_claude_stream_error(&frame, worker.stderr_tail.borrow().text()))),
            ];
            let detail = detail.into_iter().flatten().find(|text| !text.is_empty()).unwrap_or_else(|| "Claude reported an error".to_owned());
            let failure = claude_error(append_claude_mcp_warnings(&detail, &pending.engine_warnings.borrow()));
            // Claude's own terminal reason for an image the API refused (2.1.329:
            // assistant `error: invalid_request`, result `terminal_reason:
            // image_error`). `prompt_too_long` shares that error kind and any other
            // 400 is `api_error`; only this structured reason is a refused input.
            let failure = if frame.str_prop("terminal_reason") == Some("image_error") {
                let details = Incomplete { reason: IncompleteReason::Interrupted, invalid_argument: true, native_rewind: false };
                errors::incomplete(failure.message(), details)
            } else {
                failure
            };
            self.reject_with_retry_receipt(worker, pending, &frame, failure);
            return;
        }
        let raw_result = match result.filter(|_| !send_now_cut) {
            Some(result) => merge_intermediate_delivery_text(result, &pending.intermediate_delivery_text.borrow()),
            None => {
                let partial = pending.partial_text.read();
                let partial = partial.map(|block| sanitize(block.text.borrow().raw())).unwrap_or_default();
                append_assistant_text(&pending.assistant_text.borrow(), &partial)
            }
        };
        let result_text = sanitize(&raw_result);
        let answered = !trim(&result_text).is_empty() && !is_claude_no_response_placeholder(&result_text);
        if !send_now_cut && answered && !tb_engine_api::is_aborted(pending.abort_signal.as_ref()) && (unnamed || carries_own) {
            self.collect_foreground_discussion_receipts(worker, pending);
        }
        // A direct-result turn has no streamed answer block. When an init warning
        // created one, seed the actual result explicitly so the run card cannot
        // finish showing only the warning.
        let warnings = pending.engine_warnings.read();
        if !warnings.is_empty() && trim(&pending.assistant_text.borrow()).is_empty() && !trim(&result_text).is_empty() {
            let event = text_event(result_text.clone(), false, worker);
            self.emit_engine_event(worker, EngineStreamEvent::AssistantText(event), None);
        }
        if send_now_cut || !answered {
            pending.foreground_task_receipts.take();
        }
        let segment_text = append_claude_mcp_warnings(&result_text, &warnings);
        let missed = self.unfolded_steers(worker, pending);
        // Publish the cost only after its baseline is durable. Without recorded
        // usage the baseline stays put, so the interval is charged later instead.
        // A held segment is never baselined: Claude's ledger is cumulative, so
        // the segment that settles the turn (or the next turn) charges it once.
        let free = to_usage(frame.prop("usage"), None);
        let segment_usage = match free {
            Some(free) if missed.is_empty() => {
                let cost = self.turn_cost_usd(worker, &frame);
                Promise::start(async move { Ok(Some(AdapterUsage { cost_usd: cost.await?, ..free })) })
            }
            free => Promise::resolved(free),
        };
        let earlier = pending.continuation.read();
        // A segment Claude cut for a send-now input that did run says so.
        let (text, turn_usage, dropped) = match earlier {
            Some(earlier) => {
                let held = earlier.text.read();
                let held = if earlier.cut.get() { with_send_now_cut_notice(&held, pending.locale) } else { held };
                let before = earlier.usage.read();
                let usage = Promise::start(async move { Ok(sum_segments(before.await?, segment_usage.await?)) });
                (append_assistant_text(&held, &segment_text), usage, earlier.dropped.get())
            }
            None => (segment_text, segment_usage, 0),
        };
        worker.pending_turn.take();
        self.mark_worker_activity(worker);
        // A review cannot start until this foreground turn closes. Measure the
        // bounded start window of pending and queued review_turn:false entries
        // from here, not from their earlier pre-turn terminal frames.
        self.anchor_queued_task_notifications(worker, seen_at);
        if missed.is_empty() {
            self.settle_turn_success(worker, pending, &text, turn_usage, dropped);
        } else {
            // Claude starts a steer that missed the fold as its own native turn
            // (~1 ms later; withdrawing it now is unreliable). That turn continues
            // this host turn; its result settles both segments together.
            self.hold_for_steer_continuation(worker, pending, text, turn_usage, missed, dropped);
            if send_now_cut && let Some(held) = pending.continuation.borrow().as_ref() {
                held.cut.set(true);
            }
        }
    }
}
