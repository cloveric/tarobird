//! session/request_permission: the owner decides about one tool call.
use std::rc::Rc;

use tb_engine_api::{ApprovalDecision, ApprovalHandler, ApprovalRequest, ApprovalScopes, Engine, EngineStreamEvent, ToolUse};
use tb_engine_kit::abort_race::race_abort;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Promise, Value, json, obj};

use super::Adapter;
use super::parse::rc_value;
use super::types::{PermissionMeta, Turn, Worker};
use crate::antigravity_swarm::extract_worker_attribution;
use crate::antigravity_task_plan::{ExtractAntigravityTaskPlanOptions, extract_antigravity_task_plan};
use crate::values::as_record;

fn is_question_tool(name: &str) -> bool {
    matches!(name, "AskUserQuestion" | "ask_user_question" | "ask_question")
}

fn cancelled() -> Value {
    json!({ "outcome": { "outcome": "cancelled" } })
}

fn selected(option_id: Option<&str>) -> Value {
    option_id.map_or_else(cancelled, |option_id| json!({ "outcome": { "outcome": "selected", "optionId": option_id } }))
}

impl Adapter {
    /// Asks the owner; the inactivity watchdog rests until the answer. No answer is a refusal.
    pub async fn ask_owner(&self, worker: &Rc<Worker>, turn: &Rc<Turn>, ask: &ApprovalHandler, approval: ApprovalRequest) -> ApprovalDecision {
        worker.pending_permissions.set(worker.pending_permissions.get() + 1);
        self.sync_turn_watchdog(turn, false);
        let decision = race_abort(|| Promise::start(ask(approval)), &turn.approvals.signal(), || ApprovalDecision::Deny).await;
        worker.pending_permissions.set(worker.pending_permissions.get().saturating_sub(1));
        if worker.is_turn(turn) && !turn.done.get() {
            self.mark_turn_progress(worker, turn);
        }
        decision.unwrap_or(ApprovalDecision::Deny)
    }

    pub async fn handle_permission(self: &Rc<Self>, worker: &Rc<Worker>, request: &Value) -> Value {
        let Some(session_id) = worker.session_id.get().filter(|id| !worker.removed.get() && request.str_prop("sessionId") == Some(id.as_str())) else {
            return cancelled();
        };
        let options = request.arr_prop("options").map(Vec::as_slice).unwrap_or_default();
        let option = |kind: &str| options.iter().find(|candidate| candidate.str_prop("kind") == Some(kind))?.str_prop("optionId");
        let reject = option("reject_once");
        let Some(turn) = worker.turn.get().filter(|turn| !turn.done.get()) else { return selected(reject) };
        turn.saw_activity.set(true);
        // A request made while no turn owns this session (an idle wake-up or post-turn
        // worker) has no owner who could answer it: it is declined, never borrowed by another turn.
        let Some(ask) = turn.on_approval_request.clone().filter(|_| !turn.stop_requested.get()) else { return selected(reject) };
        worker.last_activity_at.set(self.now());
        let nothing = Value::Null;
        let tool_call = request.prop("toolCall").unwrap_or(&nothing);
        let filled = |key: &str| tool_call.str_prop(key).filter(|text| !text.is_empty());
        let call_id = tool_call.str_prop("toolCallId");
        let tracked = call_id.and_then(|id| worker.tool(id));
        let (tracked_name, tracked_worker) = match &tracked {
            Some(tool) => {
                let tool = tool.borrow();
                (tool.started_by(&turn).then(|| tool.name.clone()).filter(|name| !name.is_empty()), tool.worker_name.clone())
            }
            None => (None, None),
        };
        let worker_name = extract_worker_attribution(request.prop("_meta"), Some(tool_call), tracked_worker.as_deref());
        let title = trim(tool_call.str_prop("title").unwrap_or_default());
        let name = filled("name").or(tracked_name.as_deref()).unwrap_or(if title.is_empty() { "Antigravity tool" } else { title });
        let is_question = is_question_tool(name);
        let raw_input = tool_call.prop("rawInput");
        let native_question = is_question && as_record(raw_input).is_some_and(|input| input.arr_prop("questions").is_some());
        let allow = option("allow_once");
        let choice_prompt = (is_question && !native_question).then_some(if title.is_empty() { "Choose an option." } else { title });
        let choices: Vec<(&str, &str)> = options
            .iter()
            .filter(|option| choice_prompt.is_some() && matches!(option.str_prop("kind"), Some("allow_once" | "allow_always")))
            .filter_map(|option| Some((option.str_prop("name").filter(|name| !trim(name).is_empty())?, option.str_prop("optionId")?)))
            .collect();
        if choice_prompt.is_some() && choices.is_empty() {
            return selected(reject);
        }
        let tool_input = match choice_prompt {
            Some(question) => json!({ "questions": [{
                "question": question,
                "header": worker_name.as_deref().unwrap_or("Question"),
                "multi_select": false,
                "allowFreeText": false,
                "options": choices.iter().map(|(label, _)| json!({ "label": label })).collect::<Vec<_>>(),
            }] }),
            None => raw_input.filter(|input| !input.is_null()).cloned().unwrap_or_else(|| json!({})),
        };
        let tool_name = if is_question { "AskUserQuestion" } else { name }.to_owned();
        if let Some(id) = call_id {
            let mut pending = tool_call.clone();
            pending["status"] = "pending".into();
            let meta = PermissionMeta {
                name: filled("name").map(str::to_owned),
                kind: tool_call.str_prop("kind").map(str::to_owned),
                title: filled("title").map(str::to_owned),
                raw_input: raw_input.map(rc_value),
                is_task_artifact: extract_antigravity_task_plan(&pending, &session_id, None, &ExtractAntigravityTaskPlanOptions::default()).is_some(),
            };
            if let Some(tool) = &tracked {
                tool.borrow_mut().complete_from(&meta);
            }
            turn.permission_tools.borrow_mut().insert(id.to_owned(), meta);
            self.emit(
                &turn,
                EngineStreamEvent::PermissionRequest(ToolUse {
                    tool_name: tool_name.clone(),
                    tool_input: Some(tool_input.clone()),
                    tool_use_id: Some(id.to_owned()),
                    session_id: Some(session_id.clone()),
                }),
            );
        }
        let approval = ApprovalRequest {
            engine: Engine::Antigravity,
            tool_name,
            tool_input,
            worker_name,
            cwd: Some(worker.workspace_path.clone()),
            session_id: Some(session_id),
            abort_signal: Some(turn.approvals.signal()),
            permission_suggestions: None,
            approval_scopes: Some(ApprovalScopes { once: allow.map(|_| "once"), session: None }),
            supports_answer_progress: false,
        };
        let decision = self.ask_owner(worker, &turn, &ask, approval).await;
        if turn.done.get() || turn.stop_requested.get() || worker.removed.get() || worker.closing.is_some() {
            return cancelled();
        }
        let ApprovalDecision::Allow { updated_input, .. } = decision else {
            turn.declined_at.set(Some(turn.text.borrow().len()));
            return selected(reject);
        };
        let chosen = match choice_prompt {
            Some(question) => {
                let answer =
                    as_record(updated_input.as_ref()).and_then(|input| as_record(input.prop("answers"))).and_then(|answers| answers.str_prop(question));
                let label = trim(answer.unwrap_or_default()).to_lowercase();
                let mut matching = choices.iter().filter(|(name, _)| !label.is_empty() && trim(name).to_lowercase() == label);
                matching.next().filter(|_| matching.next().is_none()).map(|(_, option_id)| *option_id)
            }
            None => allow,
        };
        // On a native questionnaire, allow_once submits the form. Its labels
        // are transport verbs and bear no relationship to the answer text.
        let Some(chosen) = chosen.filter(|chosen| !chosen.is_empty()) else { return selected(reject) };
        obj! {
            "outcome": json!({ "outcome": "selected", "optionId": chosen }),
            "_meta" ?: updated_input.filter(|_| is_question).map(|input| json!({ "updatedInput": input })),
        }
    }
}
