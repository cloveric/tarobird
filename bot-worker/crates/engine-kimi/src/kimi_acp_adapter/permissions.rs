//! Permission requests and questions Kimi asks its client, in a turn, in a
//! background review, or by a question that outlives its turn.
use std::rc::Rc;

use tb_engine_api::{ApprovalDecision, ApprovalRequest, ApprovalScopes, Engine, EngineStreamEvent, ToolUse};
use tb_engine_kit::abort_race::race_abort;
use tb_js::json::{ValueExt, json};
use tb_js::string::trim;
use tb_js::time::now_ms;
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, Value};

use super::Adapter;
use super::parse::maybe_parse_json;
use super::questions::{
    first_question_text, is_background_question_input, kimi_approval_scopes, normalize_kimi_elicitation_form, normalize_kimi_question_input,
    render_elicitation_response, render_permission_response,
};
use super::tools::present;
use super::types::{Approval, Continuation, DetachedApproval, DetachedQuestion, Task, Tool, Turn, Worker, emit};

/// What the person is asked.
#[derive(Clone)]
struct Ask {
    tool_name: String,
    tool_input: Value,
    tool_use_id: Option<String>,
    session_id: String,
    permission_suggestions: Option<Vec<Value>>,
    approval_scopes: Option<ApprovalScopes>,
}

impl Ask {
    fn event(&self) -> EngineStreamEvent {
        EngineStreamEvent::PermissionRequest(ToolUse {
            tool_name: self.tool_name.clone(),
            tool_input: Some(self.tool_input.clone()),
            tool_use_id: self.tool_use_id.clone(),
            session_id: Some(self.session_id.clone()),
        })
    }

    /// Asks with the turn's own handler; an error of the handler is a refusal.
    fn put(self, handler: tb_engine_api::ApprovalHandler, worker: &Worker, signal: AbortSignal) -> Promise<ApprovalDecision> {
        let request = ApprovalRequest {
            engine: Engine::Kimi,
            tool_name: self.tool_name,
            tool_input: self.tool_input,
            worker_name: None,
            cwd: Some(worker.workspace_path.clone()),
            session_id: Some(self.session_id),
            abort_signal: Some(signal),
            permission_suggestions: self.permission_suggestions,
            approval_scopes: self.approval_scopes,
            supports_answer_progress: false,
        };
        Promise::start(async move { Ok(handler(request).await.unwrap_or(ApprovalDecision::Deny)) })
    }
}

/// The turn, review and earlier updates a request belongs to.
struct Asked {
    pending: Option<Rc<Turn>>,
    continuation: Option<Rc<Continuation>>,
    question: Option<Rc<DetachedQuestion>>,
    state: Option<Tool>,
    raw_tool_input: Value,
}

/// The decision, and whether the question was withdrawn meanwhile. `None`: nobody can be asked.
type Decided = Option<(ApprovalDecision, bool)>;

impl Turn {
    /// Waits until the events so far were delivered, or the turn ends.
    async fn events_shown(&self) {
        let _ = self.or_stopped(self.events.idle()).await;
    }
}

impl Adapter {
    /// `None`: the request belongs to no running work of this session.
    async fn admit_request(self: &Rc<Self>, worker: &Rc<Worker>, session_id: &str, tool_call_id: Option<&str>) -> Option<Asked> {
        if worker.removed.get() || !worker.session_id().is_some_and(|current| !current.is_empty() && current == session_id) {
            return None;
        }
        self.mark_activity(worker);
        let pending_at_request = worker.pending_turn.get();
        let received_at = now_ms();
        // ACP SDK 1.x dispatches notifications and reverse requests concurrently.
        // Drain earlier tool_call updates before resolving the matching permission
        // request or form so raw input and detached-question ownership are available.
        self.drain_kimi_session_updates(worker).await;
        if !self.allows_kimi_reverse_request(worker, pending_at_request.as_ref(), received_at, tool_call_id).await {
            return None;
        }
        // Keep the originating turn long enough to answer deny if /stop settles it
        // while the preceding update chain is draining.
        let pending = pending_at_request.or_else(|| worker.pending_turn.get());
        let continuation = if pending.is_some() { None } else { self.background_continuation_for_update(worker) };
        let question = tool_call_id.and_then(|id| worker.detached_questions.get(id));
        let known = tool_call_id.and_then(|id| worker.tools.get(id));
        let state = known.or_else(|| question.as_ref().map(|question| question.state.clone()));
        if let Some(state) = &state {
            self.maybe_emit_tool_use(worker, state);
        }
        let raw_tool_input = state.as_ref().and_then(|state| {
            let state = state.borrow();
            let parsed = || maybe_parse_json(state.latest_content_text.as_deref()).filter(|value| !value.is_null());
            present(state.raw_input.as_deref()).cloned().or_else(parsed)
        });
        Some(Asked { pending, continuation, question, state, raw_tool_input: raw_tool_input.unwrap_or_else(|| json!({})) })
    }

    pub(super) async fn handle_elicitation_request(self: &Rc<Self>, worker: &Rc<Worker>, request: Value) -> Res<Value> {
        let cancel = || Ok(json!({ "action": "cancel" }));
        let Some(session_id) = request.str_prop("sessionId").filter(|_| request.str_prop("mode") == Some("form")) else { return cancel() };
        let tool_call_id = request.str_prop("toolCallId");
        let Some(asked) = self.admit_request(worker, session_id, tool_call_id).await else { return cancel() };
        let tool_call_id = tool_call_id.filter(|id| !id.is_empty());
        let Some(form) = normalize_kimi_elicitation_form(&request, Some(&asked.raw_tool_input)) else { return cancel() };
        let tool_name = asked.state.as_ref().map(|state| state.borrow().tool_name.clone());
        let detached = tool_call_id.is_some() && is_background_question_input(tool_name.as_deref().unwrap_or("AskUserQuestion"), Some(&asked.raw_tool_input));
        let ask = Ask {
            tool_name: "AskUserQuestion".to_owned(),
            tool_input: form.tool_input.clone(),
            tool_use_id: tool_call_id.map(str::to_owned),
            session_id: worker.session_id().unwrap_or_else(|| session_id.to_owned()),
            permission_suggestions: None,
            approval_scopes: None,
        };
        match self.decide(worker, asked, ask, detached, false).await {
            Some((decision, aborted)) => Ok(render_elicitation_response(&form, &decision, aborted)),
            None => cancel(),
        }
    }

    pub(super) async fn handle_permission_request(self: &Rc<Self>, worker: &Rc<Worker>, request: Value) -> Res<Value> {
        let cancelled = || Ok(json!({ "outcome": { "outcome": "cancelled" } }));
        let session_id = request.str_prop("sessionId").unwrap_or_default();
        let tool_call = request.prop("toolCall");
        let tool_call_id = tool_call.and_then(|call| call.str_prop("toolCallId")).unwrap_or_default();
        let Some(asked) = self.admit_request(worker, session_id, Some(tool_call_id)).await else { return cancelled() };
        let known_name = asked.state.as_ref().map(|state| state.borrow().tool_name.clone());
        let title = || tool_call.and_then(|call| call.str_prop("title")).map(str::to_owned);
        let filled = |name: &String| !name.is_empty();
        let tool_name = known_name.filter(filled).or_else(|| title().filter(filled)).unwrap_or_else(|| "Unknown tool".to_owned());
        let detached = is_background_question_input(&tool_name, Some(&asked.raw_tool_input));
        let tool_input =
            if tool_name == "AskUserQuestion" { normalize_kimi_question_input(&request, Some(&asked.raw_tool_input)) } else { asked.raw_tool_input.clone() };
        let ask = Ask {
            tool_name: tool_name.clone(),
            tool_input,
            tool_use_id: Some(tool_call_id.to_owned()),
            session_id: worker.session_id().unwrap_or_else(|| session_id.to_owned()),
            permission_suggestions: request.arr_prop("options").cloned(),
            approval_scopes: Some(kimi_approval_scopes(&request)),
        };
        match self.decide(worker, asked, ask, detached, detached).await {
            Some((decision, _)) => Ok(render_permission_response(&request, &tool_name, &decision)),
            None => cancelled(),
        }
    }

    /// `detached`: the call is a question that outlives its turn.
    /// `detach_in_turn`: treat it so even before Kimi has named its task.
    async fn decide(self: &Rc<Self>, worker: &Rc<Worker>, asked: Asked, ask: Ask, detached: bool, detach_in_turn: bool) -> Decided {
        let Asked { pending, continuation, question, raw_tool_input, .. } = asked;
        let task = if detached {
            let bound = question.as_ref().and_then(|question| question.task_id.get()).filter(|id| !id.is_empty());
            bound.and_then(|id| worker.background_tasks.get(&id)).or_else(|| self.find_background_question_task(worker, &raw_tool_input))
        } else {
            None
        };
        if detached && (task.is_some() || question.is_some()) {
            if let (Some(question), Some(task)) = (&question, &task) {
                question.task_id.fill(Some(task.task_id.clone()));
                question.last_seen_at.set(now_ms());
            }
            let owner_turn_id =
                task.as_ref().and_then(|task| task.owner_turn_id.get()).or_else(|| question.as_ref().and_then(|question| question.owner_turn_id));
            let on_engine_event = task
                .as_ref()
                .and_then(|task| task.on_engine_event.get())
                .or_else(|| question.as_ref().and_then(|question| question.on_engine_event.clone()))
                .or_else(|| worker.on_engine_event.get());
            let on_approval_request = task
                .as_ref()
                .and_then(|task| task.on_approval_request.get())
                .or_else(|| question.as_ref().and_then(|question| question.on_approval_request.clone()));
            match pending.filter(|pending| owner_turn_id == Some(pending.turn_id)) {
                Some(pending) => {
                    pending.queue_event(ask.event());
                    pending.events_shown().await;
                }
                None => {
                    let _ = emit(&on_engine_event, ask.event()).await;
                }
            }
            let task_id = task.map(|task| task.task_id.clone()).or_else(|| question.and_then(|question| question.task_id.get()));
            return Some(self.decide_detached(worker, ask, on_approval_request, task_id).await);
        }
        if let Some(continuation) = continuation {
            let handler = continuation.on_engine_event.get().or_else(|| worker.on_engine_event.get());
            let _ = emit(&handler, ask.event()).await;
            let signal = continuation.approval_abort.signal();
            let decision = match continuation.on_approval_request.get() {
                Some(handler) => {
                    let work = || {
                        let (decision, worker) = (ask.put(handler, worker, signal.clone()), worker.clone());
                        Promise::start(async move { Ok(worker.or_failure(decision).await.unwrap_or(ApprovalDecision::Deny)) })
                    };
                    race_abort(work, &signal, || ApprovalDecision::Deny).await.unwrap_or(ApprovalDecision::Deny)
                }
                None => ApprovalDecision::Deny,
            };
            return Some((decision, signal.is_aborted()));
        }
        let pending = pending?;
        // Both awaits below race the failure promise: an unanswered ACP
        // session/request_permission wedges the CLI, so eviction (stop/timeout/
        // destroy) must be able to unblock this handler and let it answer.
        pending.events_shown().await;
        pending.queue_event(ask.event());
        pending.events_shown().await;
        let handler = pending.on_approval_request.clone();
        if detach_in_turn {
            return Some(self.decide_detached(worker, ask, handler, None).await);
        }
        let signal = pending.approval_abort.signal();
        let decision = match handler {
            Some(handler) => {
                let decision = ask.put(handler, worker, signal.clone());
                pending.or_stopped(decision).await.and_then(|decision| decision).unwrap_or(ApprovalDecision::Deny)
            }
            None => ApprovalDecision::Deny,
        };
        Some((decision, signal.is_aborted()))
    }

    async fn decide_detached(&self, worker: &Rc<Worker>, ask: Ask, on_approval_request: Approval, task_id: Option<String>) -> (ApprovalDecision, bool) {
        let tool_call_id = ask.tool_use_id.clone().unwrap_or_default();
        let controller = AbortController::new();
        if let Some(earlier) = worker.detached_approvals.get(&tool_call_id) {
            earlier.controller.abort_with(JsError::new("Kimi replaced an outstanding background question approval"));
        }
        worker.detached_approvals.set(&tool_call_id, DetachedApproval { controller: controller.clone(), task_id, started_at: now_ms() });
        let signal = controller.signal();
        worker.question_signals.borrow_mut().push(controller.clone());
        let decision = match on_approval_request {
            Some(handler) => tokio::select! {
                biased;
                decision = ask.put(handler, worker, signal.clone()) => decision.unwrap_or(ApprovalDecision::Deny),
                error = worker.failed() => {
                    controller.abort_with(error);
                    ApprovalDecision::Deny
                }
                _ = signal.cancelled() => ApprovalDecision::Deny,
            },
            None => ApprovalDecision::Deny,
        };
        if worker.detached_approvals.get(&tool_call_id).is_some_and(|current| current.controller.signal().same(&signal)) {
            worker.detached_approvals.delete(&tool_call_id);
        }
        worker.detached_questions.delete(&tool_call_id);
        (decision, signal.is_aborted())
    }

    fn find_background_question_task(&self, worker: &Worker, raw_tool_input: &Value) -> Option<Rc<Task>> {
        let tasks = worker.background_tasks.values().into_iter();
        let candidates: Vec<_> = tasks.filter(|task| task.kind.is("question") && !task.terminal_observed.get() && task.on_approval_request.is_some()).collect();
        if let Some(question) = first_question_text(Some(raw_tool_input)).filter(|question| !question.is_empty()) {
            let asks = |task: &&Rc<Task>| task.description.get().is_some_and(|description| trim(&description) == question);
            let exact: Vec<_> = candidates.iter().filter(asks).collect();
            if let [task] = exact.as_slice() {
                return Some((*task).clone());
            }
        }
        match candidates.as_slice() {
            [task] => Some(task.clone()),
            _ => None,
        }
    }

    pub(super) fn bind_detached_question_task(&self, worker: &Worker, task: &Task) {
        if !task.kind.is("question") {
            return;
        }
        let questions = worker.detached_questions.values().into_iter();
        let unbound: Vec<_> = questions.filter(|question| question.task_id.is_none()).collect();
        let description = task.description.get().map(|description| trim(&description).to_owned()).filter(|description| !description.is_empty());
        let asked = |question: &&Rc<DetachedQuestion>| {
            let text = first_question_text(question.state.borrow().raw_input.as_deref());
            description.is_some() && text.map(|text| trim(&text).to_owned()) == description
        };
        let exact: Vec<_> = unbound.iter().filter(asked).collect();
        let question = match (exact.as_slice(), unbound.as_slice()) {
            ([question], _) => *question,
            (_, [question]) => question,
            _ => return,
        };
        question.task_id.set(Some(task.task_id.clone()));
        question.last_seen_at.set(now_ms());
        task.owner_turn_id.set(question.owner_turn_id.or(task.owner_turn_id.get()));
        if question.on_engine_event.is_some() {
            task.started_in_turn_id.set(question.started_in_turn_id.get());
            task.on_engine_event.set(question.on_engine_event.clone());
        }
        task.on_approval_request.update(question.on_approval_request.clone());
    }

    pub(super) fn clear_detached_question_task(&self, worker: &Worker, task_id: &str, reason: &str) {
        for (tool_call_id, approval) in worker.detached_approvals.entries() {
            if approval.task_id.as_deref() != Some(task_id) {
                continue;
            }
            approval.controller.abort_with(JsError::new(reason));
            worker.detached_approvals.delete(&tool_call_id);
            worker.detached_questions.delete(&tool_call_id);
        }
        for (tool_call_id, question) in worker.detached_questions.entries() {
            if !question.task_id.is(task_id) {
                continue;
            }
            if let Some(approval) = worker.detached_approvals.delete(&tool_call_id) {
                approval.controller.abort_with(JsError::new(reason));
            }
            worker.detached_questions.delete(&tool_call_id);
        }
    }
}
