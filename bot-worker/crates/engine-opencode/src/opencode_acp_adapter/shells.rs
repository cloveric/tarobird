//! Commands that OpenCode let go on in the background. ACP names the process
//! of such a command, and never says that it has ended.
use std::cell::Cell;
use std::rc::Rc;

use tb_engine_api::{ControlOutcome, EngineTask, TaskControlResult, TaskStatus};
use tb_engine_kit::task_input::{bind_engine_task, task_event_input};
use tb_js::Value;
use tb_js::json::ValueExt;
use tb_js::string::{head16, trim};
use tb_js::time::now_ms;
use tb_state::os;

use super::OpenCodeAcpAdapter;
use super::types::Worker;
use crate::js_values::non_empty_string;

const MAX_ENDED_SHELLS_PER_WORKER: usize = 32;

pub struct BackgroundShell {
    task_id: String,
    label: String,
    pid: u32,
    status: Cell<TaskStatus>,
    stopping: Cell<bool>,
    owned: bool,
    source_input_id: Option<String>,
    started_at: i64,
    updated_at: Cell<i64>,
}

impl BackgroundShell {
    /// Notes the end of its process.
    fn is_running(&self) -> bool {
        if self.status.get() == TaskStatus::Running && !process_is_running(self.pid) {
            self.status.set(if self.stopping.get() { TaskStatus::Stopped } else { TaskStatus::Done });
            self.updated_at.set(now_ms());
        }
        self.status.get() == TaskStatus::Running
    }

    fn task(&self) -> EngineTask {
        let running = self.is_running();
        let task = EngineTask {
            id: self.task_id.clone(),
            label: self.label.clone(),
            kind: "shell".to_owned(),
            mode: "background".to_owned(),
            status: self.status.get(),
            can_stop: running,
            started_at: Some(self.started_at as f64),
            updated_at: self.updated_at.get() as f64,
            progress: None,
            parent_id: None,
            owner: Some(if self.owned { "bound" } else { "unattributed" }.to_owned()),
            role: None,
            swarm_state: None,
            model: None,
            helper: None,
            task_kind: None,
            phase: None,
            type_name: None,
            group_key: None,
            inspectable: None,
        };
        bind_engine_task(task, self.source_input_id.as_deref())
    }
}

fn process_is_running(pid: u32) -> bool {
    os::probe(i64::from(pid)).map_or_else(|error| error.has_code("EPERM"), |()| true)
}

impl Worker {
    pub fn track_background_shell(&self, update: &Value) {
        let Some(id) = update.str_prop("toolCallId").filter(|_| update.str_prop("sessionUpdate") == Some("tool_call_update")) else { return };
        let status = update.str_prop("status").unwrap_or_default();
        let command = update.prop("rawInput").and_then(|input| input.str_prop("command")).map(trim).filter(|command| !command.is_empty());
        if let Some(command) = command.filter(|_| status == "in_progress") {
            self.shell_calls.borrow_mut().insert(id.to_owned(), command.to_owned());
            return;
        }
        if status != "completed" && status != "failed" {
            return;
        }
        let Some(label) = self.shell_calls.borrow_mut().remove(id) else { return };
        let Some(metadata) = update.prop("rawOutput").and_then(|output| output.prop("metadata")) else { return };
        if non_empty_string(metadata.prop("shellID")).is_none() || metadata.str_prop("status") != Some("running") {
            return;
        }
        let Some(pid) = metadata.prop("pid").and_then(Value::as_u64).and_then(|pid| u32::try_from(pid).ok()).filter(|pid| *pid > 1) else { return };
        let turn = self.turn.borrow().clone();
        let owner = turn.and_then(|turn| turn.on_engine_event.clone()).or_else(|| self.last_turn_handler.borrow().clone());
        let mut shells = self.shells.borrow_mut();
        shells.push(Rc::new(BackgroundShell {
            task_id: format!("oc_sh_{}", head16(&tb_js::hash::uuid().replace('-', ""), 20)),
            label: head16(&label, 500).to_owned(),
            pid,
            status: Cell::new(TaskStatus::Running),
            stopping: Cell::new(false),
            owned: owner.is_some(),
            source_input_id: task_event_input(owner.as_ref()),
            started_at: now_ms(),
            updated_at: Cell::new(now_ms()),
        }));
        let mut excess = shells.iter().filter(|shell| !shell.is_running()).count().saturating_sub(MAX_ENDED_SHELLS_PER_WORKER);
        shells.retain(|shell| {
            let kept = shell.is_running() || excess == 0;
            excess -= usize::from(!kept);
            kept
        });
    }

    pub fn has_running_shells(&self) -> bool {
        self.shells.borrow().iter().any(|shell| shell.is_running())
    }

    pub fn shell_tasks(&self) -> Vec<EngineTask> {
        self.shells.borrow().iter().map(|shell| shell.task()).collect()
    }
}

impl OpenCodeAcpAdapter {
    /// `None` when the task is no command.
    pub(super) async fn stop_shell(&self, worker: &Worker, task_id: &str, source_input_id: Option<&str>) -> Option<TaskControlResult> {
        let result = |outcome, reason: Option<&str>| Some(TaskControlResult { outcome, reason: reason.map(str::to_owned) });
        let shell = worker.shells.borrow().iter().find(|shell| shell.task_id == task_id).cloned()?;
        let same_input = source_input_id.is_none_or(|id| id.is_empty() || shell.source_input_id.as_deref() == Some(id));
        if !shell.is_running() || shell.stopping.get() || !same_input {
            return result(ControlOutcome::Rejected, Some("stale"));
        }
        shell.stopping.set(true);
        let _ = self.kill(Some(shell.pid), None).await;
        if shell.is_running() {
            shell.stopping.set(false);
            return result(ControlOutcome::Unknown, Some("uncertain"));
        }
        result(ControlOutcome::Accepted, None)
    }
}
