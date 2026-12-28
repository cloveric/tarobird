//! Everything the app-server sends: answers, its own requests, notifications.
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::errors::{codex_model_unavailable, stop_too_late, turn_cancelled};
use tb_engine_api::{EngineStreamEvent, EventSink, Origin, ResultEvent, TaskNotification, TextEvent, ToolProgress, ToolUse};
use tb_engine_kit::adapter_usage::add_usage;
use tb_engine_kit::subagent_activity::codex_subagent_activity;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::timer::set_timeout;
use tb_js::{Deferred, Value, json, re, time};
use tb_media::codex_web_citations::{CodexWebSources, add_codex_web_sources};
use tb_state::logical_session::is_logical_session_id;

use super::CodexAppServerAdapter;
use super::diagnostics::ProtocolDiagnostic;
use super::errors::{self, read_error_message, read_turn_error_message, turn_status};
use super::items::{
    codex_plan_todos, extract_codex_async_user_input_request, extract_codex_tool_item, is_web_search_item, progress, read_adapter_usage, read_turn_usage,
};
use super::readers::{self, read_thread_goal, read_turn_items};
use super::routing::request_id;
use super::turn::{ArtifactOwner, ArtifactWake, GoalWatcher, NotificationError, PendingTurn};
use tb_engine_kit::generated_files::extract_generated_image_path;

const TERMINAL_ERROR_GRACE_MS: u64 = 10_000;
/// Match the completed-turn replay window; retain no transcript or foreground tools.
const ARTIFACT_OWNERS_MAX: usize = 256;

/// What an engine turn after the request's own turn said, as a follow-up of that request.
fn emit_late_result(thread_id: &str, sink: Option<EventSink>, turn: Option<&Value>, note: Option<&str>) {
    let status = turn_status(turn);
    let items = if status == Some("completed") { read_turn_items(turn.and_then(|turn| turn.prop("items")), None) } else { Default::default() };
    let text = trim(&items.text);
    let Some(sink) = sink.filter(|_| !text.is_empty() || status == Some("failed")) else { return };
    let without_text = |code: &str| text.is_empty().then(|| code.to_owned());
    drop(sink(EngineStreamEvent::TaskNotification(Box::new(TaskNotification {
        text: text.to_owned(),
        session_id: Some(thread_id.to_owned()),
        status: status.map(str::to_owned),
        origin: Some(Origin::Bound),
        reason: without_text("no_result"),
        note: note.and_then(without_text),
        ..TaskNotification::default()
    }))));
}

/// Who receives an event whose turn was already looked up.
pub(super) type Owner<'a> = Option<&'a Rc<PendingTurn>>;

fn web_sources_of<'a>(pending: Owner<'a>, watcher: Option<&'a Rc<GoalWatcher>>) -> Option<&'a RefCell<Option<CodexWebSources>>> {
    pending.map(|pending| &pending.web_sources).or_else(|| watcher.map(|watcher| &watcher.web_sources))
}

fn learn_sources(owner: Option<&RefCell<Option<CodexWebSources>>>, sources: Option<&[tb_engine_api::WebSource]>) {
    if let Some(owner) = owner {
        let next = add_codex_web_sources(owner.borrow().as_ref(), sources);
        *owner.borrow_mut() = next;
    }
}

/// The native id of a compaction item.
fn compaction_id(item: Option<&Value>) -> Option<&str> {
    let item = item.filter(|item| item.str_prop("type") == Some("contextCompaction"))?;
    readers::text(Some(item), "id")
}

fn is_command(item: Option<&Value>) -> bool {
    matches!(item.and_then(|item| item.str_prop("type")), Some("commandExecution" | "command_execution"))
}

impl CodexAppServerAdapter {
    pub(super) fn handle_message(&self, mut message: Value) {
        let params = message.prop("params");
        let (thread_id, turn_id) = (readers::thread_id(params), readers::turn_id(params));
        let method = message.str_prop("method");

        if let (Some(_), Some(method)) = (request_id(&message), method) {
            if let (Some(thread_id), Some(turn_id)) = (thread_id, turn_id) {
                if self.is_retired(thread_id, turn_id) {
                    self.settle_unmatched_server_request(&message, "Codex turn already stopped");
                    return;
                }
                if self.is_settled(thread_id, turn_id) {
                    // Only an exact retained owner can publish a late artifact. All
                    // other calls on a completed turn receive an explicit failure.
                    if method == "item/tool/call" {
                        self.start_app_tool_request(&message);
                    } else {
                        self.settle_unmatched_server_request(&message, "Codex turn already completed");
                    }
                    return;
                }
            }
            self.handle_server_request(&message);
            return;
        }

        if let Some(id) = message.prop("id").filter(|id| id.is_number()) {
            let id = id.as_u64();
            if let (Some(id), Some(fields)) = (id, message.as_object_mut()) {
                let (result, error) = (fields.get_mut("result").map(Value::take), fields.get_mut("error").map(Value::take));
                self.handle_response(id, result, error.filter(Value::truthy));
            }
            return;
        }

        let Some(method) = method else { return };
        self.record_notification(method, params.and_then(|params| params.str_prop("threadId")));
        if let Some(thread_id) = thread_id {
            if let Some(turn_id) = turn_id {
                if matches!(method, "item/started" | "item/completed") {
                    self.track_live_command(method, thread_id, turn_id, params.and_then(|params| params.prop("item")));
                }
                if self.is_retired(thread_id, turn_id) {
                    return;
                }
                if self.is_settled(thread_id, turn_id) {
                    if method == "item/completed" {
                        let activity = params.and_then(|params| params.prop("item")).and_then(codex_subagent_activity);
                        self.settle_artifact_child(thread_id, turn_id, activity.as_ref());
                    }
                    return;
                }
            }
            // Tool output can be the only sign of progress. A retry or another
            // turn on the same thread must not keep this turn alive indefinitely.
            if method != "error" {
                self.note_turn_activity(thread_id, method, turn_id);
            }
            if let (Some(watcher), Some(turn_id)) = (self.goal_watcher(thread_id), turn_id) {
                let ends_wait = watcher.is_active_turn(turn_id) && watcher.final_turn_timer.borrow().is_some();
                if ends_wait {
                    watcher.clear_final_turn_timer();
                    self.settle_goal_after_final_turn(thread_id, &watcher);
                }
            }
        }
        // A notification's own `turnId` field, without looking into `turn`.
        let direct_turn_id = readers::text(params, "turnId");
        let item = params.and_then(|params| params.prop("item"));

        match method {
            "account/updated" => {
                self.quota_account_generation.set(self.quota_account_generation.get() + 1);
                self.quota_cache.invalidate();
            }
            // Sparse native updates cannot clear fields from a full quota snapshot.
            "account/rateLimits/updated" => self.quota_cache.invalidate(),
            "serverRequest/resolved" => self.server_request_resolved(params),
            "thread/tokenUsage/updated" => self.token_usage_updated(thread_id, direct_turn_id, params),
            "thread/settings/updated" => {
                let raw = params.and_then(|params| params.prop("threadSettings")).and_then(|settings| settings.prop("serviceTier"));
                let tier = match raw {
                    Some(Value::Null) => Some(tb_engine_api::SpeedTier::Default),
                    _ => tb_protocol::speed::normalize_codex_service_tier(raw),
                };
                if let (Some(id), Some(tier)) = (thread_id, tier) {
                    self.confirm_thread_speed(id, tier);
                }
            }
            "thread/closed" | "thread/archived" | "thread/deleted" | "thread/reverted" => {
                if let Some(thread_id) = thread_id {
                    self.thread_gone(thread_id, method == "thread/reverted");
                }
            }
            "turn/started" | "turn/completed" => {
                let turn = params.and_then(|params| params.prop("turn"));
                if self.follow_native_turn(method == "turn/started", thread_id, turn_id, turn) {
                    return;
                }
                if method == "turn/started" {
                    self.turn_started(thread_id, turn_id, turn);
                } else if let Some(thread_id) = thread_id {
                    self.turn_completed(thread_id, turn_id, turn, params);
                }
            }
            "item/agentMessage/delta" => {
                if let (Some(thread_id), Some(delta)) = (thread_id, readers::text(params, "delta")) {
                    let pending = self.match_pending_turn(thread_id, direct_turn_id);
                    if let Some(pending) = &pending {
                        // The receiver may call back into the adapter, so the text is not borrowed meanwhile.
                        let mut streamed = std::mem::take(&mut *pending.streamed.borrow_mut());
                        streamed.push_str(delta);
                        if let Some(on_progress) = &pending.on_progress {
                            on_progress(&streamed);
                        }
                        *pending.streamed.borrow_mut() = streamed;
                    }
                    let text = TextEvent { text: delta.to_owned(), delta: true, session_id: Some(thread_id.to_owned()) };
                    self.emit_engine_event(thread_id, EngineStreamEvent::AssistantText(text), pending.as_ref());
                }
            }
            "item/reasoning/delta" | "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                if let (Some(thread_id), Some(delta)) = (thread_id, readers::text(params, "delta")) {
                    let text = TextEvent { text: delta.to_owned(), delta: true, session_id: Some(thread_id.to_owned()) };
                    self.emit_engine_event(thread_id, EngineStreamEvent::Thinking(text), self.match_pending_turn(thread_id, direct_turn_id).as_ref());
                }
            }
            "turn/plan/updated" => {
                // Codex's plan/checklist (the `update_plan` tool). Surface it the same way
                // as Claude's TodoWrite so the run card shows the live plan panel.
                let todos = codex_plan_todos(params.and_then(|params| params.prop("plan")));
                if let (Some(thread_id), Some(todos)) = (thread_id, todos) {
                    let plan = ToolUse {
                        tool_name: "TodoWrite".to_owned(),
                        tool_input: Some(json!({ "todos": todos })),
                        tool_use_id: None,
                        session_id: Some(thread_id.to_owned()),
                    };
                    self.emit_engine_event(thread_id, EngineStreamEvent::ToolUse(plan), self.match_pending_turn(thread_id, direct_turn_id).as_ref());
                }
            }
            "thread/goal/cleared" => {
                if let Some((thread_id, watcher)) = thread_id.and_then(|id| Some((id, self.goal_watcher(id)?)))
                    && watcher.accept_goal_events.get()
                {
                    self.refresh_goal_state(thread_id, &watcher);
                }
            }
            "thread/goal/updated" => {
                // Progress of a (possibly self-running) thread goal. Feed the goal watcher so a
                // live goal run card can show status/usage; a terminal status ends the watch.
                if let Some((thread_id, watcher)) = thread_id.and_then(|id| Some((id, self.goal_watcher(id)?)))
                    && watcher.accept_goal_events.get()
                    && let Some(goal) = read_thread_goal(params.and_then(|params| params.prop("goal")))
                {
                    let changed = watcher.latest_goal.borrow().as_ref().map(|latest| latest.status) != Some(goal.status);
                    if !watcher.has_goal_state.get() || changed || watcher.refresh_in_flight.get() {
                        self.refresh_goal_state(thread_id, &watcher);
                    } else {
                        self.observe_goal_state(thread_id, &watcher, Some(goal));
                    }
                }
            }
            "item/started" => self.item_started(thread_id, direct_turn_id, item),
            "item/commandExecution/outputDelta" => {
                if let (Some(thread_id), Some(tool_use_id), Some(delta)) = (thread_id, readers::text(params, "itemId"), readers::text(params, "delta")) {
                    let output = ToolProgress { delta: true, ..progress(tool_use_id, delta.to_owned(), Some(thread_id.to_owned())) };
                    self.emit_engine_event(thread_id, EngineStreamEvent::ToolProgress(output), self.match_pending_turn(thread_id, direct_turn_id).as_ref());
                }
            }
            "item/completed" => self.item_completed(thread_id, direct_turn_id, item),
            "error" => self.error_notified(thread_id, turn_id, params),
            _ => {}
        }
    }

    fn handle_response(&self, id: u64, result: Option<Value>, error: Option<Value>) {
        let pending = self.pending_requests.borrow().get(&id).cloned();
        let Some(pending) = pending else { return };
        *self.last_response.borrow_mut() = Some(ProtocolDiagnostic {
            at: time::now_ms(),
            id: Some(id),
            method: pending.method.clone(),
            thread_id: pending.thread_id.clone().or_else(|| readers::thread_id_of_result(result.as_ref()).map(str::to_owned)),
            child_generation: pending.child_generation,
            status: Some(if error.is_some() { "error" } else { "ok" }),
        });
        match error {
            Some(error) => {
                let message = error.str_prop("message").unwrap_or("Unknown app-server error");
                self.reject_request(id, errors::reply(message, error.f64_prop("code")));
            }
            None => {
                self.pending_requests.borrow_mut().remove(&id);
                pending.resolve(result.unwrap_or(Value::Null));
            }
        }
        self.notify_idle_waiters_if_idle();
    }

    fn server_request_resolved(&self, params: Option<&Value>) {
        let id = params.and_then(|params| params.prop("requestId")).filter(|id| id.is_string() || id.is_number());
        let active = id.and_then(|id| self.interactive_requests.borrow().get(&tb_js::json::stringify(id)).cloned());
        if let Some(active) = active.filter(|active| params.and_then(|params| params.str_prop("threadId")) == Some(&active.thread_id)) {
            active.resolved.set(true);
            active.controller.abort();
        }
    }

    fn token_usage_updated(&self, thread_id: Option<&str>, turn_id: Option<&str>, params: Option<&Value>) {
        let token_usage = params.and_then(|params| params.prop("tokenUsage"));
        let (Some(thread_id), Some(usage)) = (thread_id, token_usage) else { return };
        let number = |value: &Value, keys: [&str; 2]| keys.iter().find_map(|key| value.f64_prop(key));
        let last = usage.prop("last").filter(|last| last.is_object());
        let total_tokens = last.and_then(|last| number(last, ["totalTokens", "total_tokens"]));
        let window = number(usage, ["modelContextWindow", "model_context_window"]);
        if let (Some(total_tokens), Some(window)) = (total_tokens, window)
            && total_tokens >= 0.0
            && window > 0.0
        {
            self.thread_context_usage.borrow_mut().insert(thread_id.to_owned(), (total_tokens, window));
        }
        // Usage is thread telemetry: on resume Codex replays the previous
        // turn's usage while the new turn/start response is still in flight.
        // Never let it assign that stale turn id to the waiting turn.
        let (Some(pending), Some(last)) = (self.find_pending_turn(thread_id, turn_id), last) else { return };
        // "last" is one model call. Advance only on a distinct cumulative
        // counter for this turn, never charge the whole resumed thread.
        let total = usage.prop("total").and_then(|total| number(total, ["totalTokens", "total_tokens"]));
        let Some(next) = read_adapter_usage(Some(last), Some(&pending.pricing), true) else { return };
        let counted = total.zip(pending.usage_watermark.get());
        if counted.is_some_and(|(total, watermark)| total <= watermark) {
            return;
        }
        let previous = pending.usage.take().filter(|_| counted.is_some());
        pending.usage.replace(add_usage(previous, Some(next)));
        pending.usage_watermark.set(total);
    }

    fn thread_gone(&self, thread_id: &str, reverted: bool) {
        self.revoke_artifact_owners(Some(thread_id), true);
        if !reverted {
            self.speed_changes.borrow_mut().remove(thread_id);
            let owners: Vec<Rc<ArtifactOwner>> = self.artifact_owners.borrow().values().cloned().collect();
            for owner in owners {
                let ended = owner.child_work.borrow_mut().children.get_mut(thread_id).is_some_and(|child| std::mem::take(&mut child.live));
                if ended {
                    self.update_artifact_child_lease(&owner);
                }
            }
            let was_enabled = self.wake_enabled_threads.borrow_mut().remove(thread_id);
            if was_enabled {
                self.loaded_threads.borrow_mut().remove(thread_id);
            }
        }
        self.finish_artifact_wake(thread_id, None, true);
    }

    /// Artifact wakes and child agents. True when the turn needs nothing else.
    fn follow_native_turn(&self, started: bool, thread_id: Option<&str>, turn_id: Option<&str>, turn: Option<&Value>) -> bool {
        let root_id = readers::text(turn, "rootTurnId");
        if let (Some(thread_id), Some(turn_id)) = (thread_id, turn_id) {
            let woken_turn = self.artifact_wakes.borrow().get(thread_id).map(|wake| wake.turn_id.clone());
            if started {
                let is_delivery = root_id
                    .is_some_and(|root_id| root_id != turn_id && self.artifact_owners.borrow().get(root_id).is_some_and(|root| root.thread_id == thread_id))
                    && !self.pending_turns_by_turn_id.borrow().contains_key(turn_id)
                    && !self.goal_watchers.borrow().contains_key(thread_id);
                if let Some(root_id) = root_id.filter(|_| is_delivery) {
                    if woken_turn.as_deref() != Some(turn_id) {
                        self.finish_artifact_wake(thread_id, None, false);
                        let wake = ArtifactWake { turn_id: turn_id.to_owned(), root_id: root_id.to_owned(), settled: Deferred::new() };
                        self.artifact_wakes.borrow_mut().insert(thread_id.to_owned(), wake);
                    }
                    return true;
                }
            } else if woken_turn.as_deref() == Some(turn_id) {
                let owner = self.artifact_owner(Some(thread_id), Some(turn_id));
                self.finish_artifact_wake(thread_id, turn_status(turn), true);
                emit_late_result(thread_id, owner.and_then(|owner| owner.on_engine_event.clone()), turn, Some("review_failed"));
                return true;
            }
            let late = if started { None } else { self.late_children.borrow_mut().remove(thread_id) };
            if let Some((parent_id, sink)) = late {
                emit_late_result(&parent_id, Some(sink), turn, None);
            }
        }
        self.observe_child_turn(started, thread_id, turn_id, root_id);
        false
    }

    fn turn_started(&self, thread_id: Option<&str>, turn_id: Option<&str>, turn: Option<&Value>) {
        // Capture the turn id so an abort/inactivity interrupt can address it.
        let Some(thread_id) = thread_id else { return };
        let pending = self.pending_turn(thread_id);
        // With a /goal pursuit running on this thread, turn/started may belong to
        // the goal's own turn — claiming that id would mislabel the user's turn.
        // The id-correlated turn/start RESPONSE is authoritative there; this
        // notification only fills in when nothing else can (no watcher).
        if let (Some(watcher), Some(goal_turn_id)) = (self.goal_watcher(thread_id), turn_id)
            && self.match_pending_turn(thread_id, Some(goal_turn_id)).is_none()
        {
            // Unidentified foreground events were buffered before this handler and
            // are replayed only after their turn/start response establishes identity.
            *watcher.active_turn_id.borrow_mut() = Some(goal_turn_id.to_owned());
            watcher.final_text.borrow_mut().take();
            if watcher.stopping.get() {
                self.interrupt_turn(thread_id, Some(goal_turn_id));
            }
        }
        if let Some(pending) = pending.filter(|pending| !pending.has_turn_id())
            && !self.goal_watchers.borrow().contains_key(thread_id)
            && let Some(started_id) = readers::text(turn, "id")
        {
            self.register_turn_id(&pending, started_id);
        }
    }

    fn item_started(&self, thread_id: Option<&str>, turn_id: Option<&str>, item: Option<&Value>) {
        if self.emit_owned_child_activity(thread_id, turn_id, item) {
            return;
        }
        let Some(thread_id) = thread_id else { return };
        if item.and_then(|item| item.str_prop("type")) == Some("collabAgentToolCall") {
            self.track_child_work(self.match_pending_turn(thread_id, turn_id).as_ref(), item, true, false);
        }
        if let Some(id) = compaction_id(item) {
            self.emit_compaction(thread_id, turn_id, id, "started", self.match_pending_turn(thread_id, turn_id).as_ref());
            return;
        }
        let Some(tool) = item.and_then(extract_codex_tool_item) else { return };
        let pending = self.match_pending_turn(thread_id, turn_id);
        if let (Some(pending), Some(id), true) = (&pending, &tool.tool_use_id, is_command(item)) {
            pending.unfinished_command_ids.borrow_mut().insert(id.clone());
        }
        if tool.tool_name == "CodexAgent" && pending.is_none() && self.match_goal_watcher(Some(thread_id), turn_id).is_none() {
            return;
        }
        if tool.tool_name != "TodoWrite" {
            self.emit_engine_event(thread_id, EngineStreamEvent::ToolUse(tool.started(Some(thread_id.to_owned()))), pending.as_ref());
        }
    }

    /// Only surface native compaction on its owning foreground or goal turn.
    fn emit_compaction(&self, thread_id: &str, turn_id: Option<&str>, id: &str, status: &str, pending: Owner) {
        if pending.is_some() || self.match_goal_watcher(Some(thread_id), turn_id).is_some() {
            let event = EngineStreamEvent::ContextCompaction {
                id: id.to_owned(),
                status: status.to_owned(),
                checkpoint: None,
                duration_ms: None,
                session_id: Some(thread_id.to_owned()),
            };
            self.emit_engine_event(thread_id, event, pending);
        }
    }

    fn item_completed(&self, thread_id: Option<&str>, turn_id: Option<&str>, item: Option<&Value>) {
        let pending = thread_id.and_then(|thread_id| self.match_pending_turn(thread_id, turn_id));
        if let (Some(pending), Some(id)) = (&pending, item.and_then(|item| item.str_prop("id"))) {
            pending.unfinished_command_ids.borrow_mut().remove(id);
        }
        if self.emit_owned_child_activity(thread_id, turn_id, item) {
            return;
        }
        self.track_child_work(pending.as_ref(), item, false, false);
        let (Some(thread_id), Some(item)) = (thread_id, item) else { return };
        if let Some(id) = compaction_id(Some(item)) {
            self.emit_compaction(thread_id, turn_id, id, "completed", pending.as_ref());
            return;
        }
        if let (Some(pending), Some(path)) = (&pending, extract_generated_image_path(item).filter(|path| !path.is_empty())) {
            self.add_generated_image_tag(pending, &path);
        }
        if let Some((request_id, tool_input)) = extract_codex_async_user_input_request(item) {
            let event = EngineStreamEvent::UserInputRequest {
                tool_name: "request_user_input_async".to_owned(),
                tool_input,
                request_id,
                session_id: Some(thread_id.to_owned()),
            };
            self.emit_engine_event(thread_id, event, pending.as_ref());
            return;
        }
        if let (Some(pending), true, Some(text)) = (&pending, readers::is_agent_message(item), item.str_prop("text")) {
            *pending.final_text.borrow_mut() = Some(text.to_owned());
            return;
        }
        let Some(tool) = extract_codex_tool_item(item) else { return };
        let watcher = if pending.is_none() { self.match_goal_watcher(Some(thread_id), turn_id) } else { None };
        learn_sources(web_sources_of(pending.as_ref(), watcher.as_ref()), tool.sources.as_deref());
        if tool.tool_name == "CodexAgent" && pending.is_none() && watcher.is_none() {
            return;
        }
        // Codex app-server reports a completed tool item in one shot. Emit the
        // tool_use + tool_result pair so the Lark run card renders a finished
        // tool panel with output and status, matching the Claude path. Routed via
        // emit_engine_event so a self-running goal's watcher receives it too.
        let session_id = Some(thread_id.to_owned());
        let started = ToolUse {
            tool_name: tool.tool_name.clone(),
            tool_input: tool.tool_input.clone(),
            tool_use_id: tool.tool_use_id.clone(),
            session_id: session_id.clone(),
        };
        self.emit_engine_event(thread_id, EngineStreamEvent::ToolUse(started), pending.as_ref());
        // A plan (TodoWrite) is meta-state shown as the plan panel, not a tool
        // block, so it needs no completion event. Skipping it also avoids an
        // id-less result wrongly finishing an unrelated running tool.
        if tool.tool_name != "TodoWrite" {
            self.emit_engine_event(thread_id, EngineStreamEvent::ToolResult(tool.finished(session_id)), pending.as_ref());
        }
    }

    fn turn_completed(&self, thread_id: &str, turn_id: Option<&str>, turn: Option<&Value>, params: Option<&Value>) {
        let items = turn.and_then(|turn| turn.prop("items"));
        if let (Some(watcher), Some(turn_id)) = (self.goal_watcher(thread_id), turn_id)
            && watcher.is_active_turn(turn_id)
        {
            self.recover_web_search_sources(thread_id, items, None);
            let sources = watcher.web_sources.borrow().clone();
            let final_text = read_turn_items(items, sources.as_ref()).text;
            if !trim(&final_text).is_empty() {
                *watcher.final_text.borrow_mut() = Some(final_text);
            }
            watcher.active_turn_id.borrow_mut().take();
            self.settle_goal_after_final_turn(thread_id, &watcher);
        }

        // Match on the turn id: a self-running /goal pursuit completes its own turns
        // on this same thread, and settling the user's turn with the goal's text and
        // usage produced the wrong answer AND the wrong billing, then dropped the
        // real user turn (it completed later with no pending entry). An unmatched
        // completion has nothing to settle here — the goal watcher ends on the
        // terminal thread/goal/updated instead.
        let Some(pending) = self.match_pending_turn(thread_id, turn_id) else { return };
        if let Some(turn_id) = turn_id {
            self.settled_turn_ids.borrow_mut().add(thread_id, turn_id);
        }
        if let Some(usage) =
            read_turn_usage(turn, &pending.pricing).or_else(|| read_turn_usage(params.and_then(|params| params.prop("usage")), &pending.pricing))
        {
            *pending.usage.borrow_mut() = Some(usage);
        }

        // Modern app-server versions include the authoritative final item summary
        // on turn/completed. Consume it before falling back to thread/read: an
        // item/completed notification can be delayed or dropped independently,
        // and waiting for a redundant read used to make an already-finished turn
        // appear stuck for up to the thread/read timeout.
        self.recover_web_search_sources(thread_id, items, Some(&pending));
        let sources = pending.web_sources.borrow().clone();
        let completed = read_turn_items(items, sources.as_ref());
        if !trim(&completed.text).is_empty() {
            *pending.final_text.borrow_mut() = Some(completed.text);
        }
        for path in &completed.generated_image_paths {
            self.add_generated_image_tag(&pending, path);
        }

        let timer = pending.terminal_error_timer.borrow_mut().take();
        drop(timer);
        pending.inactivity.clear();
        // The total-turn timer must die with the turn: complete_turn may still be
        // settling (a thread/read for empty streamed text takes up to 180s), and
        // a total-timeout firing in that window would fall through abort_turn's
        // stale-turn guard (the map entry is already gone), rejecting the
        // already-completed turn as "timed out" and discarding its result and
        // usage. A user /stop still works during the settle — its abort is
        // signal-driven, not timer-driven.
        let timer = pending.timeout.borrow_mut().take();
        drop(timer);
        if self.owns_thread(&pending) {
            self.pending_turns.borrow_mut().shift_remove(thread_id);
        }
        if pending.scoped_stop_requested.get() {
            let stopped = matches!(turn_status(turn), Some("interrupted" | "cancelled"));
            self.reject_turn(&pending, if stopped { turn_cancelled("Task was stopped by user") } else { stop_too_late() });
            self.notify_idle_waiters_if_idle();
            return;
        }
        let turn_error_message = read_turn_error_message(turn);
        self.completing_turns.set(self.completing_turns.get() + 1);
        if let Some(turn_error_message) = turn_error_message {
            let failure = self.completed_turn_failure(&pending, turn, &turn_error_message);
            self.reject_turn(&pending, failure);
            self.finish_completing_turn();
            return;
        }

        if let Some(turn_id) = turn_id.filter(|_| turn_status(turn) == Some("completed") && !pending.ephemeral) {
            self.retain_artifact_owner(&pending, turn_id, items);
            // With an owner Codex wakes the parent, which reports what its subagent found. Without, the subagent's own words have to do.
            let is_woken = self.artifact_owners.borrow().contains_key(turn_id) && self.wake_enabled_threads.borrow().contains(&pending.thread_id);
            if let Some(sink) = pending.on_engine_event.as_ref().filter(|_| !is_woken) {
                for (child_id, _) in pending.child_work.borrow().children.iter().filter(|(_, child)| child.live) {
                    self.late_children.borrow_mut().insert(child_id.clone(), (pending.thread_id.clone(), sink.clone()));
                }
            }
        }
        let (this, turn_id) = (self.clone(), turn_id.map(str::to_owned));
        tb_js::spawn(async move {
            if let Err(error) = this.complete_turn(turn_id.as_deref(), &pending).await {
                // A destroy caused by the same timeout reports it first.
                super::next_turn().await;
                this.reject_turn(&pending, this.with_diagnostics(error.message(), Some(pending.stderr_offset)));
            }
            this.finish_completing_turn();
        });
    }

    fn completed_turn_failure(&self, pending: &Rc<PendingTurn>, turn: Option<&Value>, turn_error_message: &str) -> tb_js::JsError {
        let notification = pending.notification_error.borrow().clone();
        let use_notification = turn_error_message == errors::TURN_FAILED;
        let failure_message = match &notification {
            Some(notification) if use_notification => notification.message.clone(),
            _ => turn_error_message.to_owned(),
        };
        let failure = self.with_diagnostics(&failure_message, Some(pending.stderr_offset));
        // A notification that Codex itself was still retrying cannot describe
        // why the turn finally failed; only a final notification may stand in.
        let final_notification = use_notification && notification.as_ref().is_some_and(|notification| notification.will_retry != Some(true));
        let error_info = if use_notification {
            notification.and_then(|notification| notification.info)
        } else {
            errors::read_codex_error_info(turn.and_then(|turn| turn.prop("error")))
        };
        let info = error_info.as_ref().and_then(Value::as_str);
        // Codex 0.145.0 can report a provider's model_not_found as `other`
        // with the JSON error in the message of the terminal receipt.
        if (!use_notification || final_notification)
            && turn_status(turn) == Some("failed")
            && (info == Some("modelNotFound")
                || ((info == Some("other") || error_info.is_none()) && re!(r#""code"\s*:\s*"model_not_found""#, "").test(&failure_message)))
        {
            return codex_model_unavailable(failure.message());
        }
        if use_notification && !final_notification {
            return failure;
        }
        // Only this thread's history can drop the refused input: a side turn's
        // ephemeral thread or a logical session has none to rewind.
        let rewindable = !pending.ephemeral && !is_logical_session_id(&pending.thread_id);
        errors::input_rejection(&failure, turn, error_info.as_ref(), rewindable)
            .unwrap_or_else(|| self.with_completed_turn_retry_receipt(failure, pending, turn, &failure_message, error_info.as_ref()))
    }

    /// A finished turn with child agents keeps the right to send the files
    /// they still produce.
    fn retain_artifact_owner(&self, pending: &Rc<PendingTurn>, turn_id: &str, items: Option<&Value>) {
        for item in items.and_then(Value::as_array).into_iter().flatten() {
            match codex_subagent_activity(item) {
                Some(activity) => drop(self.track_native_child_activity(&pending.child_work, &activity)),
                None => self.track_child_work(Some(pending), Some(item), false, true),
            }
        }
        let tools = pending.app_platform_tools.borrow().clone();
        let Some((tools, publisher)) = tools.and_then(|tools| tools.codex_background_artifacts.clone().map(|publisher| (tools, publisher))) else { return };
        if pending.child_work.borrow().children.is_empty() || publisher.0.is_aborted() {
            return;
        }
        let names: HashSet<String> =
            tools.definitions.iter().map(|tool| tool.name.clone()).filter(|name| name == "app_send_file" || name == "app_send_batch").collect();
        if names.is_empty() {
            return;
        }
        let owner = Rc::new(ArtifactOwner {
            thread_id: pending.thread_id.clone(),
            names,
            publisher,
            on_engine_event: pending.on_engine_event.clone(),
            lifetime: tb_js::AbortController::new(),
            calls: pending.app_tool_calls.clone(),
            child_work: pending.child_work.clone(),
            child_lease: RefCell::default(),
        });
        self.artifact_owners.borrow_mut().insert(turn_id.to_owned(), owner.clone());
        self.update_artifact_child_lease(&owner);
        let evicted = {
            let mut owners = self.artifact_owners.borrow_mut();
            if owners.len() > ARTIFACT_OWNERS_MAX { owners.shift_remove_index(0) } else { None }
        };
        if let Some((_, evicted)) = evicted {
            evicted.lifetime.abort();
            self.update_artifact_child_lease(&evicted);
        }
    }

    fn error_notified(&self, thread_id: Option<&str>, turn_id: Option<&str>, params: Option<&Value>) {
        // Same turn-id scoping as turn/completed: a /goal pursuit's error must not
        // poison an unrelated user turn running on the same thread.
        let pending = thread_id.and_then(|thread_id| self.match_pending_turn(thread_id, turn_id));
        let error = params.and_then(|params| params.prop("error"));
        let (Some(pending), Some(message)) = (pending, read_error_message(error)) else { return };
        // `error` is also emitted for recoverable transport failures. Do not
        // let a stale reconnect notice override a later authoritative
        // turn/completed status=completed. If the turn ultimately fails, the
        // completion branch above uses this message when it has no better one.
        let will_retry = params.and_then(|params| params.bool_prop("willRetry"));
        *pending.notification_error.borrow_mut() = Some(NotificationError { message: message.clone(), info: errors::read_codex_error_info(error), will_retry });
        // Allow the authoritative completion to arrive first. Repeated errors
        // cannot extend this grace period. Never interrupt by thread alone.
        let Some(turn_id) = turn_id.filter(|_| will_retry == Some(false) && !pending.scoped_stop_requested.get()) else { return };
        if pending.terminal_error_timer.borrow().is_some() {
            return;
        }
        let (this, turn_id, waiting) = (self.clone(), turn_id.to_owned(), pending.clone());
        let timer = set_timeout(TERMINAL_ERROR_GRACE_MS, move || {
            let timer = waiting.terminal_error_timer.borrow_mut().take();
            if !waiting.scoped_stop_requested.get() && this.is_tracked(&waiting) && waiting.is_turn(&turn_id) {
                this.remember_retired_turn(&waiting.thread_id, &turn_id);
                this.abort_turn(&waiting, this.with_diagnostics(&message, Some(waiting.stderr_offset)));
            }
            drop(timer);
        });
        *pending.terminal_error_timer.borrow_mut() = Some(timer);
    }

    /// Routes a normalized engine event to the turn the caller matched, or — for
    /// `None`, "this notification belongs to another turn on the thread" (typically
    /// the autonomous /goal pursuit) — to the thread's goal watcher, so a
    /// self-running goal can drive a live run card, and never to an unrelated
    /// user turn.
    pub(super) fn emit_engine_event(&self, thread_id: &str, event: EngineStreamEvent, owner: Owner) {
        let sink = match owner {
            Some(owner) => owner.on_engine_event.clone(),
            None => self.goal_watcher(thread_id).and_then(|watcher| watcher.on_engine_event.clone()),
        };
        // Observer failures must not change an engine turn.
        if let Some(sink) = sink {
            drop(sink(event));
        }
    }

    pub(super) fn emit_goal_result(&self, thread_id: &str, text: String) {
        let result = ResultEvent { text, session_id: Some(thread_id.to_owned()), foreground_task_ids: None };
        self.emit_engine_event(thread_id, EngineStreamEvent::Result(result), None);
    }

    /// Recovered native items must also reach the card's source map, so its
    /// streamed and final text use identical links even if item/completed was lost.
    pub(super) fn recover_web_search_sources(&self, thread_id: &str, items: Option<&Value>, pending: Owner) {
        for item in items.and_then(Value::as_array).into_iter().flatten().filter(|item| is_web_search_item(item)) {
            let Some(tool) = extract_codex_tool_item(item) else { continue };
            let Some(sources) = tool.sources.clone().filter(|sources| sources.iter().any(|source| source.ref_id.as_ref().is_some_and(|id| !id.is_empty())))
            else {
                continue;
            };
            let watcher = if pending.is_none() { self.goal_watcher(thread_id) } else { None };
            learn_sources(web_sources_of(pending, watcher.as_ref()), Some(&sources));
            // Native v2 webSearch items have an ID. Without one, do not let a
            // recovery result accidentally complete the latest unrelated tool.
            if tool.tool_use_id.is_some() {
                let result = tb_engine_api::ToolResult {
                    tool_name: Some(tool.tool_name),
                    tool_use_id: tool.tool_use_id,
                    sources: Some(sources),
                    is_error: Some(tool.is_error),
                    session_id: Some(thread_id.to_owned()),
                    ..Default::default()
                };
                self.emit_engine_event(thread_id, EngineStreamEvent::ToolResult(result), pending);
            }
        }
    }
}
