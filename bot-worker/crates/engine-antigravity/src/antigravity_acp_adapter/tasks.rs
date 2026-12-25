//! Background commands, parallel subagents, dynamic workflows and swarm
//! workers of a session. ACP has no per-task stop (only session/cancel and
//! session/close), so each entry is read-only (`can_stop: false`); stopping the
//! conversation or swarm closes the session.
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::{EngineTask, Locale, StopBackground, StopBackgroundResult, TaskSnapshot, TaskStatus};
use tb_js::json::ValueExt;
use tb_js::string::{head16, trim};
use tb_js::{Res, Value};
use tb_state::logical_session::is_logical_session_id;

use super::parse::is_silent_long_running;
use super::types::{Swarm, ToolState, Worker};
use super::{Adapter, SwarmEnd, stopped_by_user};
use crate::antigravity_swarm::{AcpSwarmState, SwarmBoard, swarm_members_to_engine_tasks, to_swarm_v1_snapshot};
use crate::antigravity_tasks::{
    AntigravityDiscoveredTasks, MAX_LISTED_TASKS, ReadAntigravityTasksOptions, bound_antigravity_tasks, read_antigravity_task_detail, read_antigravity_tasks,
    task,
};
use crate::values::as_record;

pub struct LoadedBoard {
    session_id: String,
    pub swarm: Option<SwarmBoard>,
    conversation_ids: HashSet<String>,
}

fn is_live(worker: Option<&Rc<Worker>>) -> bool {
    worker.is_some_and(|worker| !worker.exited.get() && !worker.closing.is_some())
}

fn lower(text: &str) -> String {
    trim(text).to_lowercase()
}

/// A tool call that still runs, unless its task file already shows it.
fn live_tool_task(tool: &ToolState, discovered: &AntigravityDiscoveredTasks) -> Option<EngineTask> {
    if !tool.is_background_work() {
        return None;
    }
    let input = as_record(tool.raw_input.as_deref());
    let title = tool.title.as_deref().unwrap_or_default();
    let first = |texts: &[&str]| head16(texts.iter().find(|text| !text.is_empty()).copied().unwrap_or_default(), 500).to_owned();
    let shown = |known: &HashSet<String>, text: &str, label: &str| (!text.is_empty() && known.contains(text)) || known.contains(&lower(label));
    let (label, kind, task_kind) = if tool.name == "run_command" || (tool.kind.as_deref() == Some("execute") && tool.name.is_empty()) {
        let command_line = input.and_then(|input| input.str_prop("CommandLine")).unwrap_or_default();
        let label = first(&[title, command_line, "run_command"]);
        if shown(&discovered.shell_commands, &lower(command_line), &label) {
            return None;
        }
        (label, "shell", None)
    } else if is_silent_long_running(tool.shown_name()) {
        let description = input.and_then(|input| input.str_prop("Description").or_else(|| input.str_prop("Role"))).unwrap_or_default();
        let label = first(&[title, description, &tool.name, "workflow"]);
        let (known, task_kind) = match tool.name.as_str() {
            "invoke_subagent" => (Some(&discovered.subagent_roles), Some("subagent")),
            "run_workflow" => (Some(&discovered.workflow_labels), Some("workflow")),
            _ => (None, None),
        };
        if known.is_some_and(|known| shown(known, &lower(description), &label)) {
            return None;
        }
        (label, "subagent", task_kind)
    } else {
        return None;
    };
    Some(EngineTask {
        started_at: Some(tool.started_at),
        owner: Some(if tool.turn.is_some() { "bound" } else { "unattributed" }.to_owned()),
        task_kind: task_kind.map(str::to_owned),
        inspectable: None,
        ..task(tool.token.clone(), label, kind, "", TaskStatus::Running, tool.updated_at)
    })
}

impl Adapter {
    pub async fn load_swarm_board(&self, session_id: &str, worker: Option<&Rc<Worker>>) -> Option<LoadedBoard> {
        let native = worker.and_then(|worker| worker.session_id.get());
        let effective = native.or_else(|| (!is_logical_session_id(session_id)).then(|| session_id.to_owned()))?;
        let (swarm, files) = self.read_board(worker, &effective, session_id).await;
        let mut conversation_ids: HashSet<String> = HashSet::new();
        let mut known = |id: &Option<String>| conversation_ids.extend(id.iter().filter(|id| !id.is_empty()).cloned());
        files.members.iter().for_each(|member| known(&member.conversation_id));
        if let Some(swarm) = worker.and_then(|worker| std::cell::Ref::filter_map(worker.swarm.borrow(), Option::as_ref).ok()) {
            swarm.state.members.values().for_each(|member| known(&member.conversation_id));
        }
        Some(LoadedBoard { session_id: effective, swarm, conversation_ids })
    }

    pub async fn list_tasks(&self, session_id: &str) -> TaskSnapshot {
        let worker = self.live_worker(session_id);
        let Some(board) = self.load_swarm_board(session_id, worker.as_ref()).await else {
            return TaskSnapshot { supported: true, ..TaskSnapshot::default() };
        };
        let swarm_started_at = worker.as_ref().and_then(|worker| Some(worker.swarm.borrow().as_ref()?.state.started_at));
        let swarm_tasks = swarm_members_to_engine_tasks(&board.session_id, board.swarm.as_ref(), swarm_started_at);
        let discovered = read_antigravity_tasks(
            &self.brain_dir,
            &board.session_id,
            ReadAntigravityTasksOptions {
                worker_live: is_live(worker.as_ref()),
                worker_started_at: worker.as_ref().map(|worker| worker.started_at),
                exclude_conversation_ids: board.conversation_ids,
                exclude_swarm: board.swarm.is_some(),
            },
        )
        .await;
        let live: Vec<EngineTask> = match &worker {
            Some(worker) => worker.tools.borrow().values().filter_map(|tool| live_tool_task(&tool.borrow(), &discovered)).collect(),
            None => Vec::new(),
        };
        TaskSnapshot {
            supported: true,
            tasks: bound_antigravity_tasks(swarm_tasks, discovered.tasks, live, MAX_LISTED_TASKS),
            foreground_stop_scope: board.swarm.as_ref().is_some_and(|swarm| swarm.active).then(|| "all".to_owned()),
            swarm: board.swarm.as_ref().map(to_swarm_v1_snapshot),
            ..TaskSnapshot::default()
        }
    }

    pub async fn get_task_detail(&self, session_id: &str, task_id: &str) -> Option<Value> {
        let worker = self.live_worker(session_id);
        let board = self.load_swarm_board(session_id, worker.as_ref()).await?;
        read_antigravity_task_detail(
            &self.brain_dir,
            &board.session_id,
            task_id,
            ReadAntigravityTasksOptions {
                worker_live: is_live(worker.as_ref()),
                worker_started_at: worker.as_ref().map(|worker| worker.started_at),
                exclude_conversation_ids: board.conversation_ids,
                exclude_swarm: board.swarm.is_some(),
            },
        )
        .await
    }

    async fn has_running_brain_tasks(&self, worker: &Rc<Worker>, asked_as: &str) -> bool {
        let Some(session_id) = worker.session_id.get() else { return false };
        let board = self.load_swarm_board(asked_as, Some(worker)).await;
        let discovered = read_antigravity_tasks(
            &self.brain_dir,
            &session_id,
            ReadAntigravityTasksOptions {
                worker_live: !worker.exited.get(),
                worker_started_at: Some(worker.started_at),
                exclude_conversation_ids: board.map(|board| board.conversation_ids).unwrap_or_default(),
                exclude_swarm: true,
            },
        )
        .await;
        discovered.tasks.iter().any(|task| task.status == TaskStatus::Running)
    }

    pub async fn stop_background_work(self: &Rc<Self>, session_id: &str, input: StopBackground) -> Res<StopBackgroundResult> {
        let nothing = || Ok(StopBackgroundResult::default());
        let swarm_only = !matches!(input.scope, Some("all" | "conversation"));
        let is_english = input.locale == Some(Locale::En);
        let swarm_stopped = if is_english {
            "Stopped the active swarm and ended all running workers."
        } else {
            "已停止当前 Swarm，并结束所有运行中的 worker。"
        };
        let Some(worker) = self.live_worker(session_id) else {
            // Its agy is gone, but its workers could still be woken by name.
            if !swarm_only || !self.read_board(None, session_id, session_id).await.0.is_some_and(|board| board.active) {
                return nothing();
            }
            self.note_ended_swarm(session_id, Some(SwarmEnd::Stopped), true);
            return Ok(StopBackgroundResult { stopped: true, summary: Some(swarm_stopped.to_owned()) });
        };
        if worker.closing.is_some() {
            return nothing();
        }
        let swarm_active = self.is_swarm_active(&worker).await;
        if !swarm_active {
            // Do not bypass session/cancel grace for an active non-swarm foreground turn.
            if swarm_only || worker.turn.get().is_some_and(|turn| !turn.done.get()) {
                return nothing();
            }
            let has_known_work = worker.has_open_background_tools() || worker.has_active_scopes();
            if !has_known_work && worker.pending_permissions.get() == 0 {
                let has_brain_tasks = self.has_running_brain_tasks(&worker, session_id).await;
                if !has_brain_tasks && worker.pending_permissions.get() == 0 {
                    return nothing();
                }
            }
        }
        if swarm_active {
            if worker.swarm.borrow().is_none() {
                let now = self.now();
                let state = AcpSwarmState { stopped_by_user: true, started_at: now, updated_at: now, ..AcpSwarmState::default() };
                worker.swarm.replace(Some(Swarm { state, owner_turn: None }));
                if let Some(native) = worker.session_id.get() {
                    self.note_ended_swarm(&native, Some(SwarmEnd::Stopped), true);
                }
            } else {
                self.mark_swarm_ended(&worker, SwarmEnd::Stopped, true);
            }
            self.note_ended_swarm(session_id, Some(SwarmEnd::Stopped), true);
            self.clear_swarm_ceiling_timer(&worker);
        }
        worker.clear_wake();
        self.cancel_session(&worker);
        self.close_worker(&worker, Some(stopped_by_user()), None).await?;
        let summary = match (is_english, swarm_active) {
            (_, true) => swarm_stopped,
            (true, false) => "Stopped background work in this Antigravity session.",
            (false, false) => "已停止此 Antigravity 会话中的后台任务。",
        };
        Ok(StopBackgroundResult { stopped: true, summary: Some(summary.to_owned()) })
    }
}
