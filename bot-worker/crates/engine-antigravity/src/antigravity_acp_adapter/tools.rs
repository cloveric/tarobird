//! Tool calls: what is known about each one, and the events it becomes.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, FileChange, ToolResult, ToolUse};
use tb_engine_kit::recorded_diff::{RECORDED_DIFF_MAX_CHARS, unified_patch_from_texts};
use tb_js::json::{ValueExt, safe_integer};
use tb_js::string::{len16, trim};
use tb_js::{Value, hash};

use super::Adapter;
use super::parse::{rc_value, spawns_reactive_subagent, tool_text};
use super::types::{CapturedAcpDiff, PermissionMeta, ToolState, ToolStatus, Turn, Worker};
use super::updates::ShownPlan;
use crate::antigravity_scoped_events::{SubagentLaunch, extract_background_task_key_from_output, extract_subagent_conversation_id_from_output};
use crate::antigravity_swarm::extract_worker_attribution;
use crate::antigravity_task_plan::{ExtractAntigravityTaskPlanOptions, extract_antigravity_task_plan};
use crate::values::as_record;

fn filled(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !trim(text).is_empty())
}

impl ToolState {
    fn started(id: &str, now: f64, turn: Option<&Rc<Turn>>) -> Self {
        Self {
            id: id.to_owned(),
            token: hash::uuid(),
            name: String::new(),
            kind: None,
            title: None,
            worker_name: None,
            raw_input: None,
            status: ToolStatus::Pending,
            started_at: now,
            updated_at: now,
            turn: turn.cloned(),
            background: turn.is_none(),
            emitted_use: false,
            emitted_result: false,
            emitted_permission: false,
            is_task_artifact: false,
            last_diff_new_text: None,
            last_output: None,
            location_path: None,
            diffs: None,
        }
    }

    /// What the request for approval said about this call; its own updates may say less.
    pub fn complete_from(&mut self, meta: &PermissionMeta) {
        self.emitted_permission = true;
        let missing = |known: &Option<String>, told: &Option<String>| if known.as_deref().unwrap_or_default().is_empty() { told.clone() } else { None };
        if self.name.is_empty()
            && let Some(name) = &meta.name
        {
            self.name = name.clone();
        }
        self.title = missing(&self.title, &meta.title).or_else(|| self.title.take());
        self.kind = missing(&self.kind, &meta.kind).or_else(|| self.kind.take());
        if self.raw_input.is_none() {
            self.raw_input = meta.raw_input.clone();
        }
        self.is_task_artifact |= meta.is_task_artifact;
    }

    fn is_finished(&self) -> bool {
        !self.status.is_open()
    }

    fn event_name(&self) -> String {
        match self.shown_name() {
            "" => "Antigravity tool".to_owned(),
            name => name.to_owned(),
        }
    }

    fn use_event(&self, session_id: &str) -> EngineStreamEvent {
        EngineStreamEvent::ToolUse(ToolUse {
            tool_name: self.event_name(),
            tool_input: self.raw_input.as_deref().cloned(),
            tool_use_id: Some(self.id.clone()),
            session_id: Some(session_id.to_owned()),
        })
    }

    fn result_event(&self, update: &Value, output: Option<String>, changes: Option<Vec<FileChange>>, session_id: &str) -> EngineStreamEvent {
        let exit_code = as_record(update.prop("rawOutput")).and_then(|raw| safe_integer(raw.prop("exit_code")?));
        EngineStreamEvent::ToolResult(ToolResult {
            tool_name: Some(self.event_name()),
            tool_use_id: Some(self.id.clone()),
            output,
            exit_code,
            changes: changes.filter(|changes| !changes.is_empty()),
            is_error: Some(self.status == ToolStatus::Failed),
            session_id: Some(session_id.to_owned()),
            ..ToolResult::default()
        })
    }

    /// The name, place, input and status an update tells. Whether it brings a new diff.
    fn read(&mut self, update: &Value) -> bool {
        let text = |key: &str| update.str_prop(key).filter(|text| !text.is_empty());
        if let Some(name) = text("name") {
            self.name = name.to_owned();
        }
        if let Some(title) = text("title") {
            self.title = Some(title.to_owned());
        }
        if let Some(kind) = update.str_prop("kind") {
            self.kind = Some(kind.to_owned());
        }
        if let Some(input) = update.prop("rawInput") {
            self.raw_input = Some(rc_value(input));
        }
        if let Some(status) = update.str_prop("status").and_then(ToolStatus::from_name) {
            self.status = status;
        }
        let place = update.arr_prop("locations").into_iter().flatten().find_map(|place| filled(place.str_prop("path")));
        if let Some(place) = place {
            self.location_path = Some(place.to_owned());
        }
        if let Some(name) = extract_worker_attribution(update.prop("_meta"), Some(update), self.worker_name.as_deref()) {
            self.worker_name = Some(name);
        }
        update.arr_prop("content").is_some_and(|content| self.read_diffs(content))
    }

    fn read_diffs(&mut self, content: &[Value]) -> bool {
        let diffs: Vec<(&Value, &str)> =
            content.iter().filter(|item| item.str_prop("type") == Some("diff")).filter_map(|item| Some((item, item.str_prop("newText")?))).collect();
        let Some((_, newest)) = diffs.last() else { return false };
        let is_new = self.last_diff_new_text.as_deref() != Some(newest);
        if is_new {
            self.last_diff_new_text = Some((*newest).to_owned());
        }
        let input = as_record(self.raw_input.as_deref());
        let named = |key: &str| filled(input?.str_prop(key));
        let fallback = named("Path").or_else(|| named("path")).or(self.location_path.as_deref());
        let captured: Vec<_> = diffs
            .iter()
            .filter_map(|(item, new_text)| {
                Some(CapturedAcpDiff {
                    path: filled(item.str_prop("path")).or(fallback)?.to_owned(),
                    old_text: item.str_prop("oldText").map(str::to_owned),
                    new_text: (*new_text).to_owned(),
                })
            })
            .collect();
        if !captured.is_empty() {
            self.diffs = Some(captured);
        }
        is_new
    }
}

fn recorded_changes(diffs: &[CapturedAcpDiff]) -> Vec<FileChange> {
    let mut budget = RECORDED_DIFF_MAX_CHARS;
    let mut changes = Vec::new();
    for entry in diffs {
        if budget == 0 {
            changes.push(FileChange { path: entry.path.clone(), diff: String::new() });
        } else if let Some(diff) = unified_patch_from_texts(entry.old_text.as_deref(), &entry.new_text, budget) {
            budget = budget.saturating_sub(len16(&diff));
            changes.push(FileChange { path: entry.path.clone(), diff });
        }
    }
    changes
}

impl Adapter {
    /// Whether the update is verifiable progress of `turn`.
    pub fn track_tool(&self, worker: &Rc<Worker>, update: &Value, turn: Option<&Rc<Turn>>) -> bool {
        let Some(id) = update.str_prop("toolCallId").filter(|id| !id.is_empty()) else { return false };
        let now = self.now();
        let known = worker.tool(id);
        let is_new = known.is_none();
        let shared = known.unwrap_or_else(|| {
            let started = Rc::new(RefCell::new(ToolState::started(id, now, turn)));
            worker.tools.borrow_mut().insert(id.to_owned(), started.clone());
            started
        });
        let session_id = worker.session_id.get().unwrap_or_default();
        let mut tool = shared.borrow_mut();
        let previous_status = tool.status;
        let owner = tool.turn.clone().filter(|owner| !owner.done.get());
        if let Some(meta) = owner.as_ref().and_then(|owner| std::cell::Ref::filter_map(owner.permission_tools.borrow(), |tools| tools.get(id)).ok()) {
            tool.complete_from(&meta);
        }
        let diff_changed = tool.read(update);
        if tool.name == "run_command" || tool.name.is_empty() && tool.kind.as_deref() == Some("execute") {
            if tool.is_finished() {
                worker.children.finished(id);
            } else if is_new || tool.status != previous_status {
                // An approved command starts when agy says "in_progress" once more.
                let input = tool.raw_input.as_deref();
                let is_daemon = input.and_then(|input| input.prop("IsDaemon")) == Some(&Value::Bool(true));
                worker.children.started(id, is_daemon || input.and_then(|input| input.f64_prop("WaitMsBeforeAsync")).is_some_and(|ms| ms < 500.0));
            }
        }
        let output = tool_text(update);
        let has_new_output = output.as_deref().is_some_and(|text| !trim(text).is_empty() && tool.last_output.as_deref() != Some(text));
        if output.is_some() && tool.last_output != output {
            tool.last_output.clone_from(&output);
        }
        tool.updated_at = now;
        let previous_markdown = worker.last_task_markdown.get();
        let mut plan = extract_antigravity_task_plan(
            update,
            &session_id,
            previous_markdown.as_deref(),
            &ExtractAntigravityTaskPlanOptions {
                tool_kind: tool.kind.as_deref(),
                tool_name: Some(&tool.name),
                tool_title: tool.title.as_deref(),
                tool_status: Some(tool.status.as_str()),
                tool_raw_input: tool.raw_input.as_deref(),
                tool_diff_new_text: tool.last_diff_new_text.as_deref(),
                already_task_artifact: tool.is_task_artifact,
            },
        );
        let mut plan_changed = false;
        if let Some(plan) = &mut plan {
            tool.is_task_artifact = true;
            if let Some(markdown) = plan.markdown.take() {
                plan_changed = previous_markdown.as_ref() != Some(&markdown);
                worker.last_task_markdown.set(Some(markdown));
            }
        }
        if tool.is_finished()
            && let Some(owner) = &owner
        {
            owner.permission_tools.borrow_mut().remove(id);
        }
        let Some(owner) = owner else { return false };
        let is_owner_turn = turn.is_some_and(|turn| Rc::ptr_eq(turn, &owner));
        if is_owner_turn {
            owner.saw_activity.set(true);
        }
        let status_changed = tool.status != previous_status;
        let substantive = is_owner_turn && (is_new || status_changed || has_new_output || diff_changed || plan_changed);
        if tool.is_task_artifact {
            tool.diffs = None;
            drop(tool);
            let shown = plan.filter(|plan| !plan.todos.is_empty());
            let plan_updated = shown.is_some_and(|plan| self.emit_plan(&owner, &session_id, ShownPlan { todos: plan.todos, truncated: plan.truncated }));
            self.emit_artifact_tool(&owner, &shared, update, output, &session_id);
            return substantive || plan_updated;
        }
        owner.tool_seen.set(true);
        let is_first = !std::mem::replace(&mut tool.emitted_use, true);
        let used = (is_first && owner.on_engine_event.is_some()).then(|| tool.use_event(&session_id));
        let has_result = tool.is_finished() && !tool.emitted_result;
        let (name, is_finished) = (tool.name.clone(), tool.is_finished());
        drop(tool);
        if let Some(event) = used {
            if let Some(emit) = owner.on_engine_event.clone().filter(|_| matches!(name.as_str(), "invoke_subagent" | "run_workflow")) {
                let monitor = self.ensure_scoped_monitor(worker);
                monitor.prepare_baseline();
                if name == "run_workflow" && !is_finished {
                    monitor.track_workflow_launch(None, Some(id), emit);
                }
            }
            self.emit(&owner, event);
        }
        if has_result {
            self.finish_tool(worker, &owner, &shared, update, output, &session_id);
        }
        substantive
    }

    /// A call that writes the task list itself shows only when it was asked about.
    fn emit_artifact_tool(&self, owner: &Rc<Turn>, shared: &RefCell<ToolState>, update: &Value, output: Option<String>, session_id: &str) {
        let mut tool = shared.borrow_mut();
        if !tool.emitted_use && !tool.emitted_permission {
            return;
        }
        owner.tool_seen.set(true);
        let mut used = None;
        if tool.emitted_permission && !tool.emitted_use && tool.status == ToolStatus::InProgress {
            tool.emitted_use = true;
            used = Some(tool.use_event(session_id));
        }
        let finishes = tool.is_finished() && !tool.emitted_result;
        tool.emitted_result |= finishes;
        let result = finishes.then(|| tool.result_event(update, output, None, session_id));
        drop(tool);
        for event in used.into_iter().chain(result) {
            self.emit(owner, event);
        }
    }

    fn finish_tool(&self, worker: &Rc<Worker>, owner: &Rc<Turn>, shared: &RefCell<ToolState>, update: &Value, output: Option<String>, session_id: &str) {
        let mut tool = shared.borrow_mut();
        tool.emitted_result = true;
        let is_completed = tool.status == ToolStatus::Completed;
        if is_completed && spawns_reactive_subagent(&tool) {
            owner.has_async_subagent.set(true);
        }
        let diffs = tool.diffs.take().filter(|_| is_completed);
        tool.last_diff_new_text = None;
        let (id, name, input) = (tool.id.clone(), tool.name.clone(), tool.raw_input.clone());
        let changes = diffs.map(|diffs| recorded_changes(&diffs));
        let result = tool.result_event(update, output.clone(), changes, session_id);
        drop(tool);
        let cancel_workflow = || {
            if let Some(monitor) = worker.scoped_monitor.get() {
                monitor.cancel_pending_workflow(Some(&id));
            }
        };
        match (&owner.on_engine_event, name.as_str()) {
            (_, "run_workflow") if !is_completed => cancel_workflow(),
            (Some(emit), "invoke_subagent") if is_completed => {
                let direct = as_record(update.prop("rawOutput")).and_then(|raw| raw.str_prop("conversationId")).map(trim).filter(|id| !id.is_empty());
                let told = |key: &str| as_record(input.as_deref())?.str_prop(key).map(str::to_owned);
                self.ensure_scoped_monitor(worker).track_subagent_launch(SubagentLaunch {
                    conversation_id: direct.map(str::to_owned).or_else(|| extract_subagent_conversation_id_from_output(output.as_deref())),
                    role: told("Role"),
                    type_name: told("TypeName"),
                    parent_call_id: Some(id),
                    emit: emit.clone(),
                });
            }
            (Some(emit), "run_workflow") => match extract_background_task_key_from_output(output.as_deref()) {
                Some(task_key) => self.ensure_scoped_monitor(worker).track_workflow_launch(Some(&task_key), Some(&id), emit.clone()),
                None => cancel_workflow(),
            },
            _ => {}
        }
        self.emit(owner, result);
    }
}
