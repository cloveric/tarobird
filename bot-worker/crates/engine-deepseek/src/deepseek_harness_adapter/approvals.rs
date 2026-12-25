//! What the harness asks the user: may a tool run, and what is the answer.
use std::collections::HashSet;
use std::rc::Rc;

use indexmap::IndexMap;
use tb_engine_api::{ApprovalDecision, ApprovalRequest, ApprovalScopes, Engine, EngineStreamEvent, ToolUse};
use tb_js::json::{ValueExt, stringify};
use tb_js::{Promise, Res, Value, bail, hash, json, obj, re};

use super::parse::{ToolCall, canonical_approval_input, some_text};
use super::state::{Claim, PendingTurn, Target, wait_for_operation_or_abort};
use super::{Adapter, DEEPSEEK_SESSION_APPROVAL_GRANT_LIMIT};
use crate::deepseek_harness_protocol::{Receipt, ReplyError};

const QUESTION_TOOL: &str = "AskUserQuestion";

impl Adapter {
    pub(super) async fn handle_approval(&self, rpc_id: &str, payload: &Value) -> Res {
        let Some((pending, call_id, call)) = self.office_call_of(payload) else { return self.decide_approval(rpc_id, payload).await };
        // App approval is a known user wait, unlike a renderer blocked in a native
        // permission syscall. Exclude it from the Office execution deadline only.
        self.clear_office_tool_timeout(&pending, &call_id);
        let waits = pending.office_waits.borrow_mut().entry(call_id.clone()).or_default().clone();
        waits.set(waits.get() + 1);
        let decided = self.decide_approval(rpc_id, payload).await;
        waits.set(waits.get() - 1);
        let is_last = waits.get() == 0 && pending.office_waits.borrow().get(&call_id).is_some_and(|current| Rc::ptr_eq(current, &waits));
        if is_last {
            pending.office_waits.borrow_mut().remove(&call_id);
            let is_current = self.pending(&pending.session_id).is_some_and(|current| Rc::ptr_eq(&current, &pending));
            if is_current && !pending.is_aborted() && pending.outstanding_calls.borrow().contains(&call_id) {
                self.arm_office_tool_timeout(&pending, &call_id, &call.name);
            }
        }
        decided
    }

    /// The Office call with a deadline that this approval is about.
    fn office_call_of(&self, payload: &Value) -> Option<(Rc<PendingTurn>, String, Rc<ToolCall>)> {
        let session_id = some_text(payload, "sessionId")?;
        let call_id = some_text(payload, "callId")?;
        let owner = self.active_claim_for_session(&session_id)?;
        let pending = self.pending_for_claim(&session_id, &owner)?;
        let call = pending.transcript.call(Some(&call_id)).filter(|call| Some(call.name.as_str()) == payload.str_prop("toolName"))?;
        let has_deadline = pending.office_timers.borrow().contains_key(&call_id) || pending.office_waits.borrow().contains_key(&call_id);
        (!pending.is_aborted() && has_deadline).then_some((pending, call_id, call))
    }

    async fn decide_approval(&self, rpc_id: &str, payload: &Value) -> Res {
        let named = |key| some_text(payload, key);
        let (Some(session_id), Some(approval_id), Some(tool_name)) = (named("sessionId"), named("approvalId"), named("toolName")) else {
            return self.reject_malformed_request(rpc_id, "Malformed DeepSeek Harness approval request").await;
        };
        let owner = self.active_claim_for_session(&session_id);
        let target = owner.as_ref().and_then(|owner| self.target_for_claim(&session_id, owner));
        self.note_target_activity(target.as_ref());
        let call_id = payload.str_prop("callId");
        let call = target.as_ref().and_then(|target| target.transcript().call(call_id));
        let evidence = call.as_ref().filter(|call| call.name == tool_name).and_then(|call| call.input.clone());
        // The same approval label is used across engines: session consent covers
        // this exact tool input, not every command the tool can execute. Missing
        // call evidence cannot produce a reusable grant.
        let grant = evidence.as_ref().map(|input| hash::sha256_hex(stringify(&(&tool_name, canonical_approval_input(input)))));
        let scopes = ApprovalScopes { once: Some("once"), session: grant.as_ref().map(|_| "session") };
        let is_granted = |grant: &String| self.approval_grants.borrow().get(&session_id).is_some_and(|grants| grants.contains(grant));
        let ask = |input: Option<Value>| ToolUse {
            tool_name: tool_name.clone(),
            tool_input: input,
            tool_use_id: call_id.filter(|id| !id.is_empty()).map(str::to_owned),
            session_id: Some(session_id.clone()),
        };
        let decision = match &target {
            Some(_) if self.has_live_owner(&session_id, owner.as_deref(), target.as_ref()) && grant.as_ref().is_some_and(is_granted) => {
                ApprovalDecision::Allow { session: true, updated_input: None, on_answer_progress: None }
            }
            Some(target) if target.asks() => self.ask_user(target, ask(evidence), Some(scopes)).await,
            Some(target @ Target::Goal(_)) => {
                let input = call.and_then(|call| call.input.clone());
                self.emit_to(target, EngineStreamEvent::PermissionRequest(ask(input))).await?;
                ApprovalDecision::Deny
            }
            _ => ApprovalDecision::Deny,
        };
        let is_live = self.has_live_owner(&session_id, owner.as_deref(), target.as_ref());
        let allowed = match decision {
            ApprovalDecision::Allow { session, .. } if is_live => Some(session),
            _ => None,
        };
        let outcome = if allowed.is_some() { "allowed-once" } else { "rejected" };
        let answer = obj! { "sessionId": session_id, "approvalId": approval_id, "outcome": outcome };
        let receipt = self.gateway().respond(rpc_id, answer).await?;
        check_receipt(&receipt, "approval response")?;
        if receipt.accepted
            && allowed == Some(true)
            && self.has_live_owner(&session_id, owner.as_deref(), target.as_ref())
            && let Some(grant) = grant
        {
            let mut sessions = self.approval_grants.borrow_mut();
            let grants = sessions.entry(session_id).or_default();
            grants.insert(grant);
            // Eviction only causes a fresh approval, never a broader permission.
            while grants.len() > DEEPSEEK_SESSION_APPROVAL_GRANT_LIMIT {
                grants.shift_remove_index(0);
            }
        }
        self.note_target_activity(target.as_ref());
        Ok(())
    }

    /// A session grant answers only for a live owner. A turn being stopped, or one
    /// whose stop could not be confirmed, is denied without a grant, so the grant
    /// must not revive it. Deny immediately; never wait on the cancellation path.
    fn has_live_owner(&self, session_id: &str, owner: Option<&Claim>, target: Option<&Target>) -> bool {
        let (Some(owner), Some(target)) = (owner, target) else { return false };
        if self.active_claim_for_session(session_id).is_none_or(|current| current.owner != owner.owner || current.id != owner.id) {
            return false;
        }
        match (target, self.target_for_claim(session_id, owner)) {
            (Target::Turn(pending), Some(Target::Turn(current))) => !pending.is_aborted() && Rc::ptr_eq(pending, &current),
            (Target::Goal(watcher), Some(Target::Goal(current))) => !watcher.abort.signal().is_aborted() && Rc::ptr_eq(watcher, &current),
            _ => false,
        }
    }

    fn note_target_activity(&self, target: Option<&Target>) {
        if let Some(Target::Turn(pending)) = target {
            self.note_turn_activity(pending);
        }
    }

    /// Shows the request and waits for the user. Whatever fails denies it.
    async fn ask_user(&self, target: &Target, asked: ToolUse, scopes: Option<ApprovalScopes>) -> ApprovalDecision {
        let (handler, workspace, signal) = match target {
            Target::Turn(pending) => (&pending.input.on_approval_request, &pending.workspace, pending.abort.signal()),
            Target::Goal(watcher) => (&watcher.on_approval_request, &watcher.workspace, watcher.abort.signal()),
        };
        let Some(handler) = handler else { return ApprovalDecision::Deny };
        let request = ApprovalRequest {
            engine: Engine::Deepseek,
            tool_name: asked.tool_name.clone(),
            tool_input: asked.tool_input.clone().unwrap_or_default(),
            worker_name: None,
            cwd: Some(workspace.clone()),
            session_id: asked.session_id.clone(),
            abort_signal: Some(signal.clone()),
            permission_suggestions: None,
            approval_scopes: scopes,
            supports_answer_progress: false,
        };
        if self.emit_to(target, EngineStreamEvent::PermissionRequest(asked)).await.is_err() {
            return ApprovalDecision::Deny;
        }
        wait_for_operation_or_abort(Promise::start(handler(request)), &signal).await.unwrap_or(ApprovalDecision::Deny)
    }

    pub(super) async fn handle_question(&self, rpc_id: &str, payload: &Value) -> Res {
        let questions: Option<Vec<_>> = payload.arr_prop("questions").into_iter().flatten().map(parse_question).collect();
        let (Some(session_id), Some(questions)) = (some_text(payload, "sessionId"), questions.filter(|questions| !questions.is_empty())) else {
            return self.reject_malformed_request(rpc_id, "Malformed DeepSeek Harness question request").await;
        };
        let questions = with_unique_question_text(questions);
        let owner = self.active_claim_for_session(&session_id);
        let target = owner.and_then(|owner| self.target_for_claim(&session_id, &owner));
        self.note_target_activity(target.as_ref());
        let asked = || ToolUse {
            tool_name: QUESTION_TOOL.to_owned(),
            tool_input: Some(obj! { "questions": questions.clone() }),
            tool_use_id: target.as_ref().and_then(|target| question_call_id(&target.transcript().calls.borrow(), &questions)),
            session_id: Some(session_id.clone()),
        };
        let decision = match &target {
            Some(target) if target.asks() => self.ask_user(target, asked(), None).await,
            Some(target @ Target::Goal(_)) => {
                self.emit_to(target, EngineStreamEvent::PermissionRequest(asked())).await?;
                ApprovalDecision::Deny
            }
            _ => ApprovalDecision::Deny,
        };
        let answers = match decision {
            ApprovalDecision::Allow { updated_input, .. } => question_answers(&questions, updated_input.as_ref()),
            ApprovalDecision::Deny | ApprovalDecision::DenyWith(_) => {
                questions.iter().map(|question| json!({ "id": question.str_prop("id"), "selected": [] })).collect()
            }
        };
        let answer = json!({ "sessionId": session_id, "answer": { "answers": Value::Array(answers) } });
        let receipt = self.gateway().respond(rpc_id, answer).await?;
        check_receipt(&receipt, "question response")?;
        self.note_target_activity(target.as_ref());
        Ok(())
    }

    async fn reject_malformed_request(&self, rpc_id: &str, message: &str) -> Res {
        let error = ReplyError { code: "invalid-request".to_owned(), message: message.to_owned(), details: None };
        let receipt = self.gateway().respond_error(rpc_id, &error).await?;
        check_receipt(&receipt, "malformed-request response")
    }
}

impl Target {
    fn asks(&self) -> bool {
        match self {
            Self::Turn(pending) => pending.input.on_approval_request.is_some(),
            Self::Goal(watcher) => watcher.on_approval_request.is_some(),
        }
    }
}

fn check_receipt(receipt: &Receipt, what: &str) -> Res {
    if !receipt.accepted && receipt.reason.as_deref() != Some("not-pending") {
        bail!("DeepSeek Harness rejected {what}: {}", receipt.reason.as_deref().unwrap_or("unknown"));
    }
    Ok(())
}

/// The call that asks these questions. The request itself does not name it.
fn question_call_id(calls: &IndexMap<String, Rc<ToolCall>>, questions: &[Value]) -> Option<String> {
    let ids = |list: &[Value]| list.iter().map(|item| item.str_prop("id").map(str::to_owned)).collect::<Vec<_>>();
    let asked = ids(questions);
    let asks = |call: &ToolCall| {
        let listed = call.input.as_ref().and_then(|input| input.arr_prop("questions"));
        call.name == "ask_user_question" && listed.is_some_and(|listed| ids(listed) == asked)
    };
    calls.iter().rev().find(|(_, call)| asks(call)).map(|(id, _)| id.clone())
}

fn parse_question(value: &Value) -> Option<Value> {
    let id = some_text(value, "id")?;
    let question = some_text(value, "question")?;
    let options = value.arr_prop("options").map(|options| {
        let option = |item: &Value| Some(obj! { "label": some_text(item, "label")?, "description" ?: some_text(item, "description") });
        Value::Array(options.iter().filter_map(option).collect())
    });
    Some(obj! {
        "id": id,
        "question": question,
        "detail" ?: some_text(value, "detail"),
        "header" ?: some_text(value, "header"),
        "options" ?: options,
        "multiSelect" ?: value.bool_prop("multiSelect"),
        "intent" ?: value.prop("intent").cloned(),
    })
}

/// The Harness requires distinct question ids, not distinct text, while the
/// shared form keys answers by text. Present a unique key for each question;
/// answers still map back to the native id.
fn with_unique_question_text(mut questions: Vec<Value>) -> Vec<Value> {
    let mut used = HashSet::new();
    for (index, question) in questions.iter_mut().enumerate() {
        let mut text = question.str_prop("question").unwrap_or_default().to_owned();
        while used.contains(&text) {
            text.push_str(&format!(" ({})", index + 1));
        }
        used.insert(text.clone());
        question["question"] = Value::String(text);
    }
    questions
}

fn question_answers(questions: &[Value], updated_input: Option<&Value>) -> Vec<Value> {
    let given = updated_input.and_then(|input| input.prop("answers"));
    let answer_of = |question: &Value| {
        let raw = given.and_then(|given| given.prop(question.str_prop("question")?));
        let values: Vec<&str> = match raw {
            Some(Value::Array(values)) => values.iter().filter_map(Value::as_str).collect(),
            Some(Value::String(text)) if question.bool_prop("multiSelect") == Some(true) => {
                re!(r"\s*[,，]\s*").split(text).into_iter().filter(|value| !value.is_empty()).collect()
            }
            Some(Value::String(text)) => vec![text],
            _ => Vec::new(),
        };
        let labels: HashSet<&str> = question.arr_prop("options").into_iter().flatten().filter_map(|option| option.str_prop("label")).collect();
        let (selected, custom): (Vec<&str>, Vec<&str>) = values.into_iter().partition(|value| labels.contains(value));
        obj! {
            "id": question.str_prop("id"),
            "selected": selected,
            "custom" ?: (!custom.is_empty()).then(|| custom.join(", ")),
        }
    };
    questions.iter().map(answer_of).collect()
}
