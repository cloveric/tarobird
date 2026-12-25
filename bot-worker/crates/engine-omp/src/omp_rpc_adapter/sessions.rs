//! Sessions outside a turn: adopting native ones (bot sessions plus
//! `~/.omp/agent/sessions`), background tasks and the use of the context.
use tb_engine_api::{ContextUsage, ControlOutcome, EngineTask, ExternalSession, TaskControlResult, TaskSnapshot};
use tb_js::json::ValueExt;
use tb_js::{JsError, Res, Value, obj};

use super::events::adopt_subagents;
use super::worker::is_cancelled;
use super::*;
use crate::omp_rpc_client::QUICK_COMMAND_TIMEOUT_MS;
use crate::omp_session_store::{ListSessionsInput, OmpSessionOrigin};

const SUBAGENTS_READ_MS: u64 = 1500;
const EXTERNAL_SESSION_SCAN_LIMIT: usize = 200;

fn title(text: Option<&str>) -> Option<String> {
    text.filter(|title| !title.is_empty()).map(str::to_owned)
}

/// The window's use, when both the tokens and the window are known.
fn usage_in(context: Option<&Value>) -> Option<ContextUsage> {
    let context = context?;
    let window = context.f64_prop("contextWindow").filter(|window| *window > 0.0)?;
    if matches!(context.prop("tokens"), Some(Value::Null)) {
        return None;
    }
    let pressure_tokens = context.f64_prop("tokens").map(|tokens| tokens as u64);
    Some(ContextUsage { pressure_tokens, context_window: Some(window as u64), ..ContextUsage::default() })
}

impl OmpRpcAdapter {
    fn scan(&self, cwd: Option<&str>, limit: Option<usize>) -> ListSessionsInput {
        ListSessionsInput { default_workspace: self.0.options.workspace_path.clone(), cwd: owned(cwd), limit }
    }

    pub(super) async fn read_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        let sessions = self.0.store.list_sessions(self.scan(cwd, limit)).await?;
        let external = sessions.into_iter().map(|session| ExternalSession {
            session_id: session.session_id,
            cwd: session.cwd,
            title: title(session.title.as_deref()),
            updated_at: Some(session.updated_at),
        });
        Ok(external.collect())
    }

    pub(super) async fn adopt_external_session(self, session_id: String, workspace: Option<String>) -> Res<ExternalSession> {
        let store = &self.0.store;
        if let Some(path) = store.resolve_persisted_session_file(&session_id).await?
            && let Ok(info) = tb_js::fs::stat(&path).await
            && info.is_file
        {
            let record = store.get_record(&session_id).await?.unwrap_or_default();
            let cwd = record.cwd().filter(|cwd| !cwd.is_empty()).map(str::to_owned);
            return Ok(ExternalSession {
                cwd: cwd.unwrap_or_else(|| self.requested_cwd(workspace.as_deref())),
                title: title(record.title()),
                // `Stats.mtime` is rounded to a whole millisecond.
                updated_at: Some(tb_js::time::iso(info.mtime_ms.round() as i64)),
                session_id,
            });
        }
        // The list shows the sessions of every folder, and a session is opened in its own.
        let listed = store.list_sessions(self.scan(None, Some(EXTERNAL_SESSION_SCAN_LIMIT))).await?;
        let Some(found) = listed.into_iter().find(|session| session.session_id == session_id) else {
            return Err(JsError::new(format!("omp session not found: {session_id}")));
        };
        let title = title(found.title.as_deref());
        let mut patch = vec![("sessionFile", Some(Value::from(found.path))), ("cwd", Some(Value::from(found.cwd.as_str())))];
        patch.extend(title.as_deref().map(|title| ("title", Some(Value::from(title)))));
        patch.push(("external", Some(Value::from(found.origin == OmpSessionOrigin::Native))));
        store.set_record(&session_id, patch).await?;
        Ok(ExternalSession { session_id: found.session_id, cwd: found.cwd, title, updated_at: Some(found.updated_at) })
    }

    pub(super) async fn read_tasks(&self, session_id: &str) -> Res<TaskSnapshot> {
        let mut snapshot = TaskSnapshot { supported: true, ..TaskSnapshot::default() };
        let Some(worker) = self.worker(session_id).filter(|worker| !worker.closed.get()) else { return Ok(snapshot) };
        let is_unknown = worker.subagents.borrow().is_empty();
        if worker.client.alive() && is_unknown {
            let answer = worker.client.command(obj! { "type": "get_subagents" }, Some(SUBAGENTS_READ_MS)).await;
            if let Some(data) = answer.ok().and_then(|answer| answer.data) {
                adopt_subagents(&worker, data.arr_prop("subagents"));
            }
        }
        snapshot.tasks = worker
            .subagents
            .borrow()
            .values()
            .map(|subagent| EngineTask {
                id: subagent.subagent_id.clone(),
                label: subagent.label.clone(),
                kind: "subagent".to_owned(),
                mode: "background".to_owned(),
                status: subagent.status,
                can_stop: subagent.status == TaskStatus::Running,
                started_at: Some(subagent.started_at as f64),
                updated_at: subagent.updated_at as f64,
                progress: subagent.progress.clone(),
                parent_id: None,
                owner: None,
                role: None,
                swarm_state: None,
                model: None,
                helper: None,
                task_kind: None,
                phase: None,
                type_name: None,
                group_key: None,
                inspectable: None,
            })
            .collect();
        Ok(snapshot)
    }

    pub(super) async fn cancel_task(&self, session_id: &str, task_id: &str) -> Res<TaskControlResult> {
        let rejected = |reason: &str| TaskControlResult { outcome: ControlOutcome::Rejected, reason: Some(reason.to_owned()) };
        let Some(worker) = self.live_worker(session_id) else { return Ok(rejected("not_ready")) };
        let answer = worker.client.cancel_subagent(task_id).await?;
        Ok(if is_cancelled(&answer) { TaskControlResult { outcome: ControlOutcome::Accepted, reason: None } } else { rejected("stale") })
    }

    /// Strictly non-spawning for passive UI reads.
    pub(super) fn passive_context_usage(&self, session_id: &str) -> Option<ContextUsage> {
        usage_in(self.live_worker(session_id)?.state().prop("contextUsage"))
    }

    pub(super) async fn read_context_usage(self, session_id: String, workspace: Option<String>) -> Res<Option<ContextUsage>> {
        let worker = self.existing_worker(&session_id, workspace.as_deref(), None).await;
        let Some(worker) = worker.filter(|worker| worker.is_live()) else { return Ok(None) };
        let Ok(answer) = worker.client.command(obj! { "type": "get_session_stats" }, Some(QUICK_COMMAND_TIMEOUT_MS)).await else { return Ok(None) };
        let context = answer.data.as_ref().and_then(|stats| stats.prop("contextUsage")).filter(|context| context.truthy());
        if let Some(context) = context {
            let mut state = worker.state.borrow_mut();
            if let Value::Object(state) = Rc::make_mut(&mut state) {
                state.insert("contextUsage".to_owned(), context.clone());
            }
        }
        worker.touch();
        Ok(usage_in(context))
    }
}
