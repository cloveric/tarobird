//! Questions and approvals the app-server asks the user.
use std::cell::Cell;
use std::rc::Rc;

use tb_engine_api::{ApprovalDecision, ApprovalHandler, ApprovalRequest, ApprovalScopes, Engine, EngineStreamEvent, ToolResult, ToolUse};
use tb_js::abort::ListenerGuard;
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortController, AbortSignal, Promise, Res, Value, json, obj};

use super::turn::{InteractionOwner, InteractiveRequest};
use super::{CodexAppServerAdapter, next_turn, readers};
use crate::codex_mcp_elicitation::normalize_codex_mcp_elicitation;
use crate::codex_permissions::{self, denied_codex_permissions, normalize_codex_permissions};
use crate::codex_user_input::normalize_codex_user_input;

/// One open request. It ends with the owner's lifetime, when Codex resolves it
/// elsewhere, or when this value is dropped (the original's `finally`).
pub(super) struct InteractionScope {
    adapter: CodexAppServerAdapter,
    key: String,
    active: Rc<InteractiveRequest>,
    generation: u64,
    _owner_abort: ListenerGuard,
}

impl InteractionScope {
    pub fn signal(&self) -> AbortSignal {
        self.active.controller.signal()
    }

    /// A late click must never answer a resolved request or a replacement child.
    pub fn may_answer(&self) -> bool {
        self.generation == self.adapter.child_generation.get() && !self.active.resolved.get()
    }
}

impl Drop for InteractionScope {
    fn drop(&mut self) {
        let mut requests = self.adapter.interactive_requests.borrow_mut();
        if requests.get(&self.key).is_some_and(|active| Rc::ptr_eq(active, &self.active)) {
            requests.shift_remove(&self.key);
        }
    }
}

/// The question as the user's interface receives it.
struct Question {
    tool_name: String,
    tool_input: Value,
    tool_use_id: Option<String>,
    session_id: String,
    cwd: Option<String>,
    approval_scopes: Option<ApprovalScopes>,
}

/// The end of what the question was about. A stopped goal is cleared before
/// its open question is answered.
async fn closed(owner: &InteractionOwner, signal: &AbortSignal) {
    signal.cancelled().await;
    if matches!(owner, InteractionOwner::Goal(_)) {
        next_turn().await;
    }
}

async fn ask(
    owner: InteractionOwner,
    handler: impl Fn(&InteractionOwner) -> Option<ApprovalHandler>,
    question: Question,
    signal: AbortSignal,
) -> Res<ApprovalDecision> {
    next_turn().await;
    if signal.is_aborted() {
        return Ok(ApprovalDecision::Deny);
    }
    if let Some(sink) = owner.on_engine_event() {
        let request = ToolUse {
            tool_name: question.tool_name.clone(),
            tool_input: Some(question.tool_input.clone()),
            tool_use_id: question.tool_use_id,
            session_id: Some(question.session_id.clone()),
        };
        sink(EngineStreamEvent::PermissionRequest(request)).await?;
    }
    // What arrived together with the question may already have resolved it.
    next_turn().await;
    if signal.is_aborted() {
        return Ok(ApprovalDecision::Deny);
    }
    let Some(handler) = handler(&owner) else { return Ok(ApprovalDecision::Deny) };
    handler(ApprovalRequest {
        engine: Engine::Codex,
        tool_name: question.tool_name,
        tool_input: question.tool_input,
        worker_name: None,
        cwd: question.cwd,
        session_id: Some(question.session_id),
        abort_signal: Some(signal),
        permission_suggestions: None,
        approval_scopes: question.approval_scopes,
        supports_answer_progress: false,
    })
    .await
}

fn is_allowed(decision: &ApprovalDecision) -> bool {
    matches!(decision, ApprovalDecision::Allow { .. })
}

fn build_approval_tool_input(method: &str, params: &Value) -> Value {
    let field = |key: &str| readers::text(Some(params), key);
    obj! {
        "method": method, "raw": params, "command" ?: field("command"), "reason" ?: field("reason"), "itemId" ?: field("itemId"),
        "turnId" ?: field("turnId"), "cwd" ?: field("cwd"), "approvalId" ?: field("approvalId"),
    }
}

impl CodexAppServerAdapter {
    pub(super) fn handle_server_request(&self, request: &Value) {
        let (Some(id), Some(method)) = (request.prop("id"), request.str_prop("method")) else { return };
        let params = request.prop("params");
        let thread_id = readers::thread_id(params);
        self.record_notification(method, thread_id);
        if let Some(thread_id) = thread_id {
            self.note_turn_activity(thread_id, method, readers::turn_id(params));
        }
        match method {
            "item/tool/call" => self.start_app_tool_request(request),
            "item/tool/requestUserInput" | "mcpServer/elicitation/request" | "item/permissions/requestApproval" => {
                let (this, request) = (self.clone(), request.clone());
                tb_js::spawn(async move { this.handle_interactive_server_request(&request).await });
            }
            "item/commandExecution/requestApproval" | "execCommandApproval" => self.start_approval_request(request, "Codex command approval"),
            "item/fileChange/requestApproval" | "applyPatchApproval" => self.start_approval_request(request, "Codex file change approval"),
            _ => {
                let message = format!("Unsupported Codex app-server request: {method}");
                self.reject_server_request(id, &message);
                if let Some(thread_id) = thread_id {
                    self.fail_pending_turn(thread_id, &message);
                }
            }
        }
    }

    /// Registers a request that somebody will answer; `None` when it already is.
    pub(super) fn begin_interaction(
        &self,
        id: &Value,
        thread_id: &str,
        artifact_turn_id: Option<String>,
        owner_signal: &AbortSignal,
    ) -> Option<InteractionScope> {
        let key = stringify(id);
        if self.interactive_requests.borrow().contains_key(&key) {
            return None;
        }
        let active =
            Rc::new(InteractiveRequest { thread_id: thread_id.to_owned(), controller: AbortController::new(), resolved: Cell::new(false), artifact_turn_id });
        self.interactive_requests.borrow_mut().insert(key.clone(), active.clone());
        let controller = active.controller.clone();
        let owner_abort = owner_signal.on_abort(move |_| controller.abort());
        if owner_signal.is_aborted() {
            active.controller.abort();
        }
        Some(InteractionScope { adapter: self.clone(), key, active, generation: self.child_generation.get(), _owner_abort: owner_abort })
    }

    async fn handle_interactive_server_request(&self, request: &Value) {
        let (Some(id), Some(method)) = (request.prop("id"), request.str_prop("method")) else { return };
        let params = request.prop("params").unwrap_or(&Value::Null);
        let (is_mcp, is_permission) = (method == "mcpServer/elicitation/request", method == "item/permissions/requestApproval");
        let (form, cwd) = if is_permission {
            normalize_codex_permissions(params).map(|permission| (permission.question, Some(permission.cwd))).unzip()
        } else if is_mcp {
            (normalize_codex_mcp_elicitation(params), None)
        } else {
            (normalize_codex_user_input(params), None)
        };
        // An autonomous /goal turn has no pending turn; its exact native turn id is the owner.
        let owner = form.as_ref().and_then(|form| {
            let turn_id = form.turn_id.as_deref().filter(|turn_id| !turn_id.is_empty());
            let by_thread = turn_id.is_some() || !self.goal_watchers.borrow().contains_key(&form.thread_id);
            let pending = if by_thread { self.match_pending_turn(&form.thread_id, turn_id) } else { None };
            pending.map(InteractionOwner::Turn).or_else(|| self.match_goal_watcher(Some(&form.thread_id), turn_id).map(InteractionOwner::Goal))
        });
        let callback = owner.as_ref().and_then(|owner| if is_permission { owner.on_approval_request() } else { owner.on_user_input_request() });
        let (Some(form), Some(owner), Some(callback)) = (form, owner, callback) else {
            let refusal = if is_permission {
                denied_codex_permissions()
            } else if is_mcp {
                json!({ "action": "cancel" })
            } else {
                json!({ "answers": {} })
            };
            self.respond_to_server_request(id, refusal);
            return;
        };
        let Some(scope) = self.begin_interaction(id, &form.thread_id, None, &owner.interactions()) else { return };
        let signal = scope.signal();
        let question = Question {
            tool_name: if is_permission { codex_permissions::TOOL_NAME } else { "AskUserQuestion" }.to_owned(),
            tool_input: form.tool_input.clone(),
            tool_use_id: form.item_id.clone(),
            session_id: form.thread_id.clone(),
            cwd: cwd.flatten(),
            approval_scopes: is_permission.then_some(codex_permissions::APPROVAL_SCOPES),
        };
        // The callback goes on after a cancellation: it closes its own card.
        let asked = Promise::start(ask(owner.clone(), move |_| Some(callback.clone()), question, signal.clone()));
        let decision = tokio::select! {
            biased;
            () = closed(&owner, &signal) => ApprovalDecision::Deny,
            decision = asked => decision.unwrap_or(ApprovalDecision::Deny),
        };
        if !scope.may_answer() {
            return;
        }
        let answered = if signal.is_aborted() { ApprovalDecision::Deny } else { decision.clone() };
        self.respond_to_server_request(id, (form.response)(&answered));
        // request_permissions has no ordinary tool-item completion notification
        // in 0.159.3. Finish the permission-request row when its response is sent;
        // later shell/file execution still has its own native tool/result events.
        if let Some(sink) = owner.on_engine_event().filter(|_| is_permission && !signal.is_aborted()) {
            let output = match &decision {
                ApprovalDecision::Allow { session: true, .. } => "Permission decision sent: session",
                ApprovalDecision::Allow { .. } => "Permission decision sent: turn",
                ApprovalDecision::Deny | ApprovalDecision::DenyWith(_) => "Permission request denied",
            };
            let result = ToolResult {
                tool_name: Some(codex_permissions::TOOL_NAME.to_owned()),
                tool_use_id: form.item_id,
                session_id: Some(form.thread_id),
                output: Some(output.to_owned()),
                is_error: Some(!is_allowed(&decision)),
                ..ToolResult::default()
            };
            let _ = sink(EngineStreamEvent::ToolResult(result)).await;
        }
    }

    fn start_approval_request(&self, request: &Value, tool_name: &'static str) {
        let (this, request) = (self.clone(), request.clone());
        tb_js::spawn(async move { this.handle_approval_server_request(&request, tool_name).await });
    }

    async fn handle_approval_server_request(&self, request: &Value, tool_name: &str) {
        let (Some(id), Some(method)) = (request.prop("id"), request.str_prop("method")) else { return };
        let no_params = json!({});
        let params = request.prop("params").filter(|params| !params.is_null()).unwrap_or(&no_params);
        let (thread_id, turn_id) = (readers::thread_id(Some(params)), readers::text(Some(params), "turnId"));
        // Route by turn id when the request carries one: matching on threadId alone
        // sent a /goal pursuit's command approval to the concurrent user turn's
        // approval handler (which answered it as if the operator had approved the
        // user's own command). match_pending_turn falls back to thread ownership when
        // no id is present, and defers while a pursuit shares an unidentified turn.
        let pending = thread_id.and_then(|thread_id| self.match_pending_turn(thread_id, turn_id));
        // A goal turn reaches its owner only by exact id, and only with the
        // mode-gated callback; otherwise keep the previous cancel.
        let goal = if pending.is_none() { self.match_goal_watcher(thread_id, turn_id) } else { None };
        let owner = pending.clone().map(InteractionOwner::Turn).or_else(|| goal.filter(|goal| goal.on_approval_request.is_some()).map(InteractionOwner::Goal));
        let (Some(thread_id), Some(owner)) = (thread_id, owner) else {
            self.respond_to_server_request(id, json!({ "decision": "cancel" }));
            return;
        };
        // This entry point cannot present an actionable approval card. Decline
        // without leaving a permission_request event stranded in its run journal.
        if owner.on_approval_request().is_none() {
            self.respond_to_server_request(id, json!({ "decision": "decline" }));
            return;
        }
        let Some(scope) = self.begin_interaction(id, thread_id, None, &owner.interactions()) else { return };
        let signal = scope.signal();
        let question = Question {
            tool_name: tool_name.to_owned(),
            tool_input: build_approval_tool_input(method, params),
            tool_use_id: readers::text(Some(params), "itemId").map(str::to_owned),
            session_id: thread_id.to_owned(),
            cwd: params.str_prop("cwd").map(str::to_owned),
            approval_scopes: Some(ApprovalScopes { once: Some("once"), session: Some("session") }),
        };
        let asked = Promise::start(ask(owner.clone(), InteractionOwner::on_approval_request, question, signal.clone()));
        let decision = tokio::select! {
            biased;
            () = closed(&owner, &signal) => ApprovalDecision::Deny,
            decision = asked => decision.unwrap_or_else(|error| {
                if let Some(pending) = pending.as_ref().filter(|_| scope.may_answer() && !signal.is_aborted()) {
                    *pending.error_message.borrow_mut() = Some(error.message().to_owned());
                }
                ApprovalDecision::Deny
            }),
        };
        if scope.may_answer() {
            let answer = match decision {
                _ if signal.is_aborted() => "decline",
                ApprovalDecision::Allow { session: true, .. } => "acceptForSession",
                ApprovalDecision::Allow { .. } => "accept",
                ApprovalDecision::Deny | ApprovalDecision::DenyWith(_) => "decline",
            };
            let command = readers::text(Some(params), "itemId").filter(|id| answer != "decline" && self.live_commands.borrow().contains_key(*id));
            if let (Some(id), Some(children)) = (command, &*self.engine_children.borrow()) {
                // The command waited for this and starts only now.
                children.started(id, false);
            }
            self.respond_to_server_request(id, json!({ "decision": answer }));
        }
    }
}
