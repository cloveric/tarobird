//! ACP `session/update`: one queue per process, in arrival order.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, PlanItem, PlanStatus, TextEvent};
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::time::now_ms;
use tb_js::{Promise, Value};

use super::parse::maybe_parse_json;
use super::questions::is_background_question_input;
use super::tasks::kimi_task_start_turn;
use super::tools::{present, tool_call_state, update_tool_state};
use super::types::{AcceptedUpdate, Continuation, DetachedQuestion, Tool, Turn, Worker};
use super::{Adapter, SESSION_UPDATE_HOOK_DRAIN_TIMEOUT_MS, log_failure, with_timeout};

/// Retry notices do not know their session.
pub fn in_session(event: EngineStreamEvent, id: &str) -> EngineStreamEvent {
    match event {
        EngineStreamEvent::EngineRetry { status, attempt, reason, delay_ms, .. } => {
            EngineStreamEvent::EngineRetry { status, attempt, reason, delay_ms, session_id: Some(id.to_owned()) }
        }
        other => other,
    }
}

fn chunk_text(update: &Value) -> Option<&str> {
    let content = update.prop("content").filter(|content| content.str_prop("type") == Some("text"))?;
    content.str_prop("text").filter(|text| !text.is_empty())
}

/// The chunk with the paragraph break that follows a tool call, when one is due.
fn after_boundary(boundary_pending: &Cell<bool>, so_far: &RefCell<String>, text: &str) -> String {
    if !boundary_pending.replace(false) {
        return text.to_owned();
    }
    let trailing_newlines = so_far.borrow().bytes().rev().take_while(|byte| *byte == b'\n').count();
    format!("{}{}", "\n".repeat(2_usize.saturating_sub(trailing_newlines)), text.strip_prefix(' ').unwrap_or(text))
}

const TURN_CONTENT: [&str; 6] = ["notice", "agent_message_chunk", "agent_thought_chunk", "plan", "tool_call", "tool_call_update"];

impl Adapter {
    pub(super) fn queue_kimi_session_update(self: &Rc<Self>, worker: &Rc<Worker>, accepted: AcceptedUpdate) {
        let session_id = accepted.notification.str_prop("sessionId").unwrap_or_default();
        let update = accepted.notification.prop("update");
        if let Some(reader) = self.history_reader(&worker.connection)
            && reader.borrow().session_id == session_id
        {
            if let Some(update) = update {
                reader.borrow_mut().add(update);
            }
            return;
        }
        if worker.current_session_id.is(session_id)
            && let Some(update) = update.filter(|update| update.str_prop("sessionUpdate") == Some("config_option_update"))
        {
            worker.config_options.set(update.arr_prop("configOptions").cloned().map(Rc::new));
        }
        worker.pending_session_updates.set(worker.pending_session_updates.get() + 1);
        let (adapter, owner, previous) = (self.clone(), worker.clone(), worker.session_update_tail.get());
        worker.session_update_tail.set(Promise::start(async move {
            let _ = previous.await;
            adapter.handle_session_update(&owner, accepted, false).await;
            owner.pending_session_updates.set(owner.pending_session_updates.get() - 1);
            Ok(())
        }));
    }

    pub(super) async fn drain_kimi_session_updates(&self, worker: &Worker) {
        loop {
            let accepted_through = worker.session_update_tail.get();
            let _ = accepted_through.clone().await;
            if accepted_through.same(&worker.session_update_tail.get()) {
                return;
            }
        }
    }

    pub(super) async fn handle_session_update(self: &Rc<Self>, worker: &Rc<Worker>, accepted: AcceptedUpdate, accept_quarantine: bool) {
        let AcceptedUpdate { notification, pending: accepted_pending, at: received_at } = accepted;
        // The pipe is worker-owned, but ACP still carries an explicit session ID.
        // Child/late/foreign notifications cannot update this conversation merely
        // by arriving on the same transport.
        let notified_session = notification.str_prop("sessionId").unwrap_or_default();
        if worker.removed.get() || !worker.session_id().is_some_and(|current| !current.is_empty() && current == notified_session) {
            return;
        }
        self.mark_activity(worker);
        if let Some(relay) = self.hook_relay_runtime.get().filter(|_| worker.hook_relay_active) {
            let message = "Kimi Hook relay drain before ACP update timed out";
            log_failure(with_timeout(SESSION_UPDATE_HOOK_DRAIN_TIMEOUT_MS, message, relay.drain_accepted_events()).await);
        }
        if worker.removed.get() {
            return;
        }
        let ignored = worker.ignored_hook_turn.get();
        if self.is_ignored_kimi_hook_turn_active(worker, now_ms()) {
            let scope = accepted_pending.as_ref().and_then(|pending| pending.foreground_scope.get());
            let confirmed = scope.is_some_and(|scope| scope.receipt.borrow().is_some());
            if !ignored.is_some_and(|ignored| ignored.native_autonomous && confirmed && received_at < ignored.started_at) {
                return;
            }
        }
        let continuation = self.background_continuation_for_update(worker);
        if let Some(continuation) = &continuation {
            continuation.last_seen_at.set(now_ms());
        }
        // Kimi forwards no ACP update for the turn that runs a queued prompt (its
        // reply is read from the wire): an update now belongs to another turn,
        // for example a review whose hold bound has passed.
        let pending = accepted_pending.filter(|pending| continuation.is_none() && worker.is_current_turn(pending) && !pending.awaiting_queued_turn.get());
        // Replayed history arrives with neither a foreground turn nor a retained
        // task-origin continuation, so it remains ignored. Kimi 0.33 can start a
        // synthetic task-origin turn after the foreground ACP prompt has returned;
        // those updates must be captured by the continuation instead of dropped.
        if pending.is_none() && continuation.is_none() {
            return;
        }
        let Some(update) = notification.prop("update") else { return };
        let kind = update.str_prop("sessionUpdate").unwrap_or_default();
        let session_id = worker.session_id().unwrap_or_else(|| notified_session.to_owned());
        if let Some(pending) = pending.as_ref().filter(|_| TURN_CONTENT.contains(&kind)) {
            if let Some(scope) = pending.foreground_scope.get().filter(|_| !accept_quarantine) {
                let Some(receipt) = scope.confirm(self.engine_home_path.as_deref(), &session_id, received_at).await else {
                    if scope.receipt.borrow().is_none() {
                        scope.hold(notification, received_at);
                    }
                    return;
                };
                for (earlier, at) in scope.take() {
                    if at as f64 >= receipt.at {
                        self.accept_quarantined(worker, earlier, pending, at).await;
                    }
                }
            }
            if worker.removed.get() || !worker.is_current_turn(pending) {
                return;
            }
            if kind == "notice" {
                let retry = pending.retry.borrow_mut().notice(update);
                if let Some(retry) = retry {
                    pending.queue_event(in_session(retry, &session_id));
                }
                return;
            }
            pending.engine_activity.set(true);
            let says_something = || kind == "agent_message_chunk" && chunk_text(update).is_some_and(|text| !trim(text).is_empty());
            if matches!(kind, "tool_call" | "tool_call_update") || says_something() {
                pending.observed_work.set(true);
            }
            if kind != "plan" {
                let retry = pending.retry.borrow_mut().settle("resumed");
                if let Some(retry) = retry {
                    pending.queue_event(in_session(retry, &session_id));
                }
            }
        }

        match kind {
            "agent_message_chunk" => {
                let Some(text) = chunk_text(update) else { return };
                if let Some(continuation) = continuation {
                    let text = after_boundary(&continuation.assistant_boundary_pending, &continuation.assistant_text, text);
                    continuation.assistant_text.borrow_mut().push_str(&text);
                    return;
                }
                let Some(pending) = pending else { return };
                let text = after_boundary(&pending.assistant_boundary_pending, &pending.assistant_text, text);
                pending.assistant_text.borrow_mut().push_str(&text);
                if let Some(on_progress) = &pending.on_progress {
                    // Lent out, not borrowed: the receiver may stop the turn.
                    let so_far = pending.assistant_text.take();
                    on_progress(&so_far);
                    pending.assistant_text.replace(so_far);
                }
                pending.queue_event(EngineStreamEvent::AssistantText(TextEvent { text, delta: true, session_id: Some(session_id) }));
            }
            "agent_thought_chunk" => {
                if let (Some(pending), Some(text)) = (pending, chunk_text(update)) {
                    let event = TextEvent { text: text.to_owned(), delta: true, session_id: Some(session_id) };
                    pending.queue_event(EngineStreamEvent::Thinking(event));
                }
            }
            "plan" => {
                // Kimi publishes the committed checklist separately from the TodoList
                // call. Its arguments, tool receipt and turn end never imply item completion.
                let Some(pending) = pending else { return };
                let entries = update.arr_prop("entries").into_iter().flatten();
                let todos = entries.filter_map(|entry| {
                    let status = PlanStatus::from_name(entry.str_prop("status")?)?;
                    Some(PlanItem { content: entry.str_prop("content")?.to_owned(), status })
                });
                let todos = todos.collect();
                pending.queue_event(EngineStreamEvent::PlanUpdate { todos, continuation: false, session_id: Some(session_id) });
            }
            "tool_call" | "tool_call_update" => {
                match (&continuation, &pending) {
                    (Some(continuation), _) if !continuation.assistant_text.borrow().is_empty() => continuation.assistant_boundary_pending.set(true),
                    (_, Some(pending)) if !pending.assistant_text.borrow().is_empty() => pending.assistant_boundary_pending.set(true),
                    _ => {}
                }
                let tool_call_id = update.str_prop("toolCallId").unwrap_or_default();
                let known = worker.tools.get(tool_call_id);
                let state = if kind == "tool_call" {
                    let Some(state) = tool_call_state(known.as_ref(), update) else { return };
                    state
                } else {
                    let question = || worker.detached_questions.get(tool_call_id).map(|question| question.state.clone());
                    update_tool_state(known.or_else(question), update)
                };
                worker.tools.set(tool_call_id, state.clone());
                self.remember_detached_question(worker, &state, pending.as_ref(), continuation.as_ref());
                self.maybe_emit_tool_use(worker, &state);
                match update.str_prop("status") {
                    Some(status @ ("completed" | "failed")) => {
                        self.emit_tool_result(worker, &state, status == "failed").await;
                        worker.detached_questions.delete(tool_call_id);
                    }
                    _ => self.emit_tool_progress(worker, &state),
                }
            }
            _ => {}
        }
    }

    /// Delivers an update that waited until its turn was confirmed.
    pub(super) fn accept_quarantined<'a>(
        self: &'a Rc<Self>,
        worker: &'a Rc<Worker>,
        notification: Value,
        pending: &'a Rc<Turn>,
        at: i64,
    ) -> LocalFuture<'a, ()> {
        Box::pin(self.handle_session_update(worker, AcceptedUpdate { notification, pending: Some(pending.clone()), at }, true))
    }

    fn remember_detached_question(&self, worker: &Worker, tool: &Tool, pending: Option<&Rc<Turn>>, continuation: Option<&Rc<Continuation>>) {
        let tool_call_id = {
            let mut state = tool.borrow_mut();
            if state.tool_name != "AskUserQuestion" {
                return;
            }
            let raw_input = present(state.raw_input.as_deref()).cloned().or_else(|| maybe_parse_json(state.latest_content_text.as_deref()));
            if !is_background_question_input(&state.tool_name, raw_input.as_ref()) {
                return;
            }
            if present(state.raw_input.as_deref()).is_none() {
                state.raw_input = raw_input.map(Rc::new);
            }
            state.tool_call_id.clone()
        };
        let existing = worker.detached_questions.get(&tool_call_id);
        let earlier = existing.as_ref();
        let on_engine_event = earlier
            .and_then(|existing| existing.on_engine_event.clone())
            .or_else(|| continuation.and_then(|continuation| continuation.on_engine_event.get()))
            .or_else(|| pending.and_then(|pending| pending.on_engine_event.clone()))
            .or_else(|| worker.on_engine_event.get());
        let on_approval_request = earlier
            .and_then(|existing| existing.on_approval_request.clone())
            .or_else(|| continuation.and_then(|continuation| continuation.on_approval_request.get()))
            .or_else(|| pending.and_then(|pending| pending.on_approval_request.clone()));
        let started_in_turn_id = match earlier {
            Some(existing) => existing.started_in_turn_id.get(),
            None => kimi_task_start_turn(pending, continuation),
        };
        worker.detached_questions.set(
            &tool_call_id,
            Rc::new(DetachedQuestion {
                state: tool.clone(),
                task_id: super::types::Field::new(earlier.and_then(|existing| existing.task_id.get())),
                owner_turn_id: earlier.and_then(|existing| existing.owner_turn_id).or_else(|| pending.map(|pending| pending.turn_id)),
                started_in_turn_id: Cell::new(started_in_turn_id),
                on_engine_event,
                on_approval_request,
                last_seen_at: Cell::new(now_ms()),
            }),
        );
    }
}
