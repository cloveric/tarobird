//! Permission requests Claude sends while it works.
use std::rc::Rc;

use tb_engine_api::{AnswerPhase, AnswerProgress, ApprovalDecision, ApprovalRequest, EngineStreamEvent, ScopedEvent, ToolUse};
use tb_engine_kit::abort_race::race_abort;
use tb_js::json::ValueExt;
use tb_js::{AbortController, AbortSignal, Promise, Value, json};
use tb_protocol::approval_mode::ApprovalMode;

use super::ClaudeStreamAdapter;
use super::types::*;
use crate::scoped_events::{ScopeRef, same_sinks};
use crate::text::*;

const ALLOW_FOR_SESSION: ApprovalDecision = ApprovalDecision::Allow { session: true, updated_input: None, on_answer_progress: None };

/// Forgets the request however its handling ends.
struct PendingRequest(WorkerRef, String);

impl Drop for PendingRequest {
    fn drop(&mut self) {
        self.0.pending_permission_requests.borrow_mut().shift_remove(&self.1);
    }
}

/// Asks the handler; `None` when Claude withdrew the request first.
fn ask(handler: &tb_engine_api::ApprovalHandler, request: &ApprovalRequest, cancellation: &AbortSignal) -> Promise<Option<ApprovalDecision>> {
    let (handler, request, cancellation) = (handler.clone(), request.clone(), cancellation.clone());
    Promise::start(async move { race_abort(|| Promise::start(async move { handler(request).await.map(Some) }), &cancellation, || None).await })
}

impl ClaudeStreamAdapter {
    pub(super) fn start_control_request(&self, worker: &WorkerRef, frame: Value) {
        let Some(request_id) = filled(frame.str_prop("request_id")).map(str::to_owned) else { return };
        if worker.pending_permission_requests.borrow().contains_key(&request_id) {
            return;
        }
        if frame.prop("request").and_then(|request| request.str_prop("subtype")) != Some("can_use_tool") {
            return self.refuse_control(worker, &request_id, "Unsupported control request");
        }
        let permission = AbortController::new();
        worker.pending_permission_requests.borrow_mut().insert(request_id.clone(), permission.clone());
        let (this, worker) = (self.clone(), worker.clone());
        tb_js::spawn(async move {
            let _pending = PendingRequest(worker.clone(), request_id.clone());
            this.resolve_permission_request(&worker, &frame, &request_id, permission.signal()).await;
        });
    }

    fn refuse_control(&self, worker: &WorkerRef, request_id: &str, error: &str) {
        self.write_json(worker, &json!({ "type": "control_response", "response": { "subtype": "error", "request_id": request_id, "error": error } }));
    }

    fn answer_permission(&self, worker: &WorkerRef, request_id: &str, decision: &ApprovalDecision, input: Value) {
        let response = render_permission_response(decision, input);
        self.write_json(worker, &json!({ "type": "control_response", "response": { "subtype": "success", "request_id": request_id, "response": response } }));
    }

    async fn resolve_permission_request(&self, worker: &WorkerRef, frame: &Value, request_id: &str, cancellation: AbortSignal) {
        let pending = self.active_pending_turn(worker);
        let review = worker.notification().filter(|_| worker.task_notification_turn_active.get());
        let approval_handler = match &review {
            Some(review) => review.borrow().on_approval_request.clone(),
            None => pending.as_ref().and_then(|turn| turn.on_approval_request.clone()),
        };
        let mut request = to_approval_input(frame, worker.session().as_deref());
        let is_question = is_ask_user_question_request(&request);
        if review.is_some() && is_question {
            request.supports_answer_progress = true;
        }
        let owner_signal = pending.as_ref().filter(|_| review.is_none()).map(|turn| turn.approval_abort_controller.signal());
        request.abort_signal = Some(match owner_signal {
            Some(owner) => AbortSignal::any([cancellation.clone(), owner]),
            None => cancellation.clone(),
        });

        let tool_input = || permission_tool_input(frame);
        let tool_use_id = frame.prop("request").and_then(|request| request.str_prop("tool_use_id"));
        let parent = frame.str_prop("parent_tool_use_id").filter(|parent| !parent.is_empty());
        let child_request = frame.prop("parent_tool_use_id").is_some_and(ValueExt::truthy) || tool_use_id.is_some_and(|id| worker.scoped.has_child_tool(id));
        let child_scope: Option<ScopeRef> = match parent {
            Some(parent) => worker.scoped.find_delegate(parent),
            None => {
                let mut scopes = tool_use_id.map(|id| worker.scoped.tool_scopes(id)).unwrap_or_default();
                if scopes.len() == 1 { scopes.pop() } else { None }
            }
        };
        let owns_child_approval = || match (&child_scope, &pending) {
            (Some(scope), Some(turn)) => {
                !scope.closed()
                    && worker.is_pending(turn)
                    && !turn.approval_abort_controller.signal().is_aborted()
                    && !worker.task_notification_turn_active.get()
                    && scope.owner.turn_id == Some(turn.turn_id)
                    && same_sinks(Some(&scope.owner.emit), turn.on_engine_event.as_ref())
            }
            _ => false,
        };
        let owned_by_app = worker.app_mcp.borrow().as_ref().is_some_and(|app_mcp| app_mcp.owns(&request.tool_name));
        let event = |tool_use_id: Option<&str>, session_id: Option<String>| ToolUse {
            tool_name: request.tool_name.clone(),
            tool_input: Some(request.tool_input.clone()),
            tool_use_id: tool_use_id.map(str::to_owned),
            session_id,
        };
        if child_request {
            if let Some(scope) = &child_scope {
                worker.scoped.emit(scope, ScopedEvent::PermissionRequest(event(tool_use_id, None)));
            }
            // A live child may ask its owning turn for tool consent, but never gains
            // App capabilities or borrows a newer foreground turn's approval handler.
            if !owns_child_approval() || owned_by_app {
                return self.refuse_control(worker, request_id, "Child requests cannot use the parent conversation's host capabilities");
            }
        }
        // These installed host tools enforce authorization in tools/call. Do not
        // show an approval card that cannot grant a missing/stale App capability;
        // permission callbacks may also arrive before their assistant tool_use.
        if owned_by_app {
            let allow = ApprovalDecision::Allow { session: false, updated_input: None, on_answer_progress: None };
            return self.answer_permission(worker, request_id, &allow, tool_input());
        }
        let permission_event = || event(filled(tool_use_id), worker.session());
        if let Some(review) = &review {
            let scope = review.borrow().review_scope.clone();
            if let Some(scope) = scope {
                worker.scoped.emit(&scope, ScopedEvent::PermissionRequest(permission_event()));
            }
        } else if !child_request {
            self.emit_engine_event(worker, EngineStreamEvent::PermissionRequest(permission_event()), None);
        }

        let decision = if is_question {
            match &approval_handler {
                None => Some(ApprovalDecision::Deny),
                Some(handler) => {
                    report_answer_progress(review.as_ref(), AnswerPhase::WaitingInput, None);
                    ask(handler, &request, &cancellation).await.unwrap_or(Some(ApprovalDecision::Deny))
                }
            }
        } else if worker.approval_mode != ApprovalMode::Normal {
            Some(ALLOW_FOR_SESSION)
        } else if let Some(handler) = &approval_handler {
            let key = session_approval_key(&request);
            if worker.session_approved_keys.borrow().contains(&key) {
                Some(ALLOW_FOR_SESSION)
            } else {
                let decision = loop {
                    if tb_engine_api::is_aborted(request.abort_signal.as_ref()) || child_request && !owns_child_approval() {
                        break Some(ApprovalDecision::Deny);
                    }
                    let in_flight = worker.pending_approval_by_key.borrow().get(&key).map(|entry| (entry.request_id.clone(), entry.decision.clone()));
                    if let Some((owner_id, shared)) = in_flight {
                        let answer = race_abort(|| shared, &cancellation, || None).await;
                        if cancellation.is_aborted() {
                            return;
                        }
                        let answer = match answer {
                            Ok(Some(answer)) => answer,
                            // A withdrawn owner's response is not a decision for its followers.
                            Ok(None) => {
                                tb_js::next_turn().await;
                                continue;
                            }
                            Err(_) => break Some(ApprovalDecision::Deny),
                        };
                        let shared = match &answer {
                            ApprovalDecision::Deny | ApprovalDecision::DenyWith(_) => true,
                            ApprovalDecision::Allow { session, .. } => *session && worker.session_approved_keys.borrow().contains(&key),
                        };
                        if owner_id == request_id || shared {
                            break Some(answer);
                        }
                        // An overlapping request must obtain its own approval after
                        // a one-time grant. Only an explicit session grant is shared.
                        tb_js::next_turn().await;
                    } else {
                        report_answer_progress(review.as_ref(), AnswerPhase::WaitingInput, None);
                        let decision = ask(handler, &request, &cancellation);
                        let entry = PendingApproval { request_id: request_id.to_owned(), decision: decision.clone() };
                        worker.pending_approval_by_key.borrow_mut().insert(key.clone(), entry);
                        let answer = decision.clone().await;
                        let mut approvals = worker.pending_approval_by_key.borrow_mut();
                        if approvals.get(&key).is_some_and(|known| known.decision.same(&decision)) {
                            approvals.shift_remove(&key);
                        }
                        break answer.unwrap_or(Some(ApprovalDecision::Deny));
                    }
                };
                if let Some(ApprovalDecision::Allow { session: true, .. }) = &decision
                    && !cancellation.is_aborted()
                    && (!child_request || owns_child_approval())
                {
                    worker.session_approved_keys.borrow_mut().insert(key);
                }
                decision
            }
        } else {
            Some(ApprovalDecision::Deny)
        };

        if cancellation.is_aborted() {
            return;
        }
        let Some(mut decision) = decision else { return };
        if child_request && !owns_child_approval() {
            decision = ApprovalDecision::Deny;
        }

        let progress = match &decision {
            ApprovalDecision::Allow { on_answer_progress, .. } => on_answer_progress.clone(),
            ApprovalDecision::Deny | ApprovalDecision::DenyWith(_) => None,
        };
        if let (Some(review), Some(on_answer_progress)) = (&review, progress) {
            let current = worker.notification();
            let same_review = current.as_ref().filter(|current| {
                Rc::ptr_eq(current, review) || {
                    let (current, review) = (current.borrow(), review.borrow());
                    filled(review.meta.task_id.as_deref()).is_some() && current.meta.task_id == review.meta.task_id && current.turn_id == review.turn_id
                }
            });
            match same_review.filter(|_| !worker.retired.get() && worker.task_notification_turn_active.get()) {
                Some(current) => {
                    current.borrow_mut().on_answer_progress = Some(on_answer_progress.clone());
                    let task_id = current.borrow().meta.task_id.clone();
                    if let Some(tracked) = filled(task_id.as_deref()).and_then(|id| worker.task(id)) {
                        tracked.borrow_mut().on_answer_progress = Some(on_answer_progress);
                    }
                }
                None => {
                    on_answer_progress(AnswerProgress { phase: AnswerPhase::Unknown, tool_name: None });
                    decision = ApprovalDecision::Deny;
                }
            }
        }
        self.answer_permission(worker, request_id, &decision, tool_input());
        if matches!(decision, ApprovalDecision::Allow { .. }) {
            worker.note_command(tool_use_id, Some(&tool_input()));
        }
        if !worker.retired.get() && review.is_some() && matches!(decision, ApprovalDecision::Allow { .. }) {
            report_answer_progress(worker.notification().as_ref(), AnswerPhase::Sent, None);
        }
    }
}
