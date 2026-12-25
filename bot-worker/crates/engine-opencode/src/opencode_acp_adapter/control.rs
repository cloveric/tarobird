//! Short-lived processes that only read or fork sessions: the session list
//! and the native history.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::{
    ExternalSession, HistoryBlocked, HistoryBoundary, HistoryChange, HistoryRejection, HistoryResult, HistoryState, HistoryStateInput, is_aborted,
};
use tb_engine_kit::acp_connection::{AcpClient, AcpConnection, PROTOCOL_VERSION, session_capability};
use tb_engine_kit::acp_history_replay::AcpHistoryReplay;
use tb_js::json::ValueExt;
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value, json, obj};
use tb_protocol::approval_mode::ApprovalMode;

use super::parse::{Permission, history_error, history_rejection, read_acp_error_message};
use super::start::stream_options;
use super::{OpenCodeAcpAdapter, is_logical_session, or_failed, with_timeout};
use crate::js_values::member;

/// A process for one operation.
struct Control {
    connection: AcpConnection,
    initialized: Value,
    replay: Rc<RefCell<Option<AcpHistoryReplay>>>,
}

impl OpenCodeAcpAdapter {
    async fn with_control_connection<T, F>(&self, workspace: &str, signal: Option<&AbortSignal>, operate: impl FnOnce(Control) -> F) -> Res<T>
    where
        T: Clone + 'static,
        F: Future<Output = Res<T>> + 'static,
    {
        if let Some(signal) = signal {
            signal.throw_if_aborted()?;
        }
        let env = self.build_spawn_env(Permission::Mode(ApprovalMode::Normal), workspace, &[]);
        let child = self.spawn_acp(workspace, env, "OpenCode ACP control process failed to expose stdio")?;

        let failure = Deferred::<Value>::new();
        let fail = || {
            let failure = failure.clone();
            move |error: &JsError| {
                failure.reject(error.clone());
            }
        };
        let replay = Rc::new(RefCell::new(None::<AcpHistoryReplay>));
        let replaying = replay.clone();
        let connection = AcpClient::default()
            .on_session_update(move |notification| {
                let mut replay = replaying.borrow_mut();
                let replay = replay.as_mut().filter(|replay| notification.str_prop("sessionId") == Some(&replay.session_id));
                if let (Some(replay), Some(update)) = (replay, notification.prop("update")) {
                    replay.add(update);
                }
                Ok(())
            })
            .on_request_permission(async |_| Ok(json!({ "outcome": { "outcome": "cancelled" } })))
            .on_create_elicitation(async |_| Ok(json!({ "action": "decline" })))
            .connect(child.stdout(), child.stdin(), stream_options(|| (), fail()));
        child.stderr().resume();
        child.stdin().on_error(fail());
        child.on_error(fail());
        let exited = failure.clone();
        child.on_exit(move |_| {
            exited.reject(JsError::new("OpenCode ACP control process exited"));
        });
        let _listener = signal.map(|signal| {
            let (adapter, failure, pid) = (self.clone(), failure.clone(), child.pid());
            signal.on_abort(move |_| {
                failure.reject(JsError::new("cancelled"));
                adapter.kill(pid, Some(500));
            })
        });

        let failed = failure.promise();
        let work = async {
            let hello = json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientInfo": { "name": "tarobot-control", "version": "0.1.0" },
                "clientCapabilities": {},
            });
            let greeted = Promise::start(or_failed(connection.request("initialize", hello), failed.clone()));
            let initialized = with_timeout(greeted, self.0.initialize_timeout_ms, "OpenCode ACP control initialize timed out").await?;
            // Goes on when the process fails, up to its own cleanup.
            let operation = Promise::start(operate(Control { connection: connection.clone(), initialized, replay }));
            or_failed(operation, failed.clone()).await
        };
        let result = work.await;
        drop(child.stdin().end());
        self.kill(child.pid(), Some(500));
        result
    }

    pub(super) async fn read_session_list(self, cwd: Option<String>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        let workspace = self.workspace(cwd.as_deref());
        let limit = limit.unwrap_or(20).clamp(1, 100);
        let (timeout_ms, default_cwd) = (self.0.initialize_timeout_ms, workspace.clone());
        self.with_control_connection(&workspace, None, move |control| async move {
            let mut sessions: Vec<ExternalSession> = Vec::new();
            let mut cursor: Option<String> = None;
            for _page in 0..5 {
                if sessions.len() >= limit {
                    break;
                }
                let params = obj! { "cwd" ?: cwd.as_ref().filter(|cwd| !cwd.is_empty()), "cursor" ?: cursor.as_ref() };
                let page = with_timeout(control.connection.request("session/list", params), timeout_ms, "OpenCode ACP session/list timed out").await?;
                let list = page.arr_prop("sessions").map_or(&[][..], Vec::as_slice);
                for item in list {
                    let text = |key: &str| item.str_prop(key).filter(|text| !text.is_empty()).map(str::to_owned);
                    let Some(session_id) = text("sessionId") else { continue };
                    if sessions.iter().any(|known| known.session_id == session_id) {
                        continue;
                    }
                    sessions.push(ExternalSession {
                        session_id,
                        cwd: text("cwd").unwrap_or_else(|| default_cwd.clone()),
                        title: text("title"),
                        updated_at: text("updatedAt"),
                    });
                    if sessions.len() >= limit {
                        break;
                    }
                }
                cursor = page.str_prop("nextCursor").filter(|cursor| !cursor.is_empty()).map(str::to_owned);
                if cursor.is_none() || list.is_empty() {
                    break;
                }
            }
            Ok(sessions)
        })
        .await
    }

    /// Why the session's history cannot be read or forked right now, and the
    /// folder to do it in otherwise.
    fn history_workspace(&self, session_id: &str, workspace_override: Option<&str>) -> Result<String, HistoryRejection> {
        let existing = self.worker(session_id);
        if let Some(worker) = &existing {
            if worker.is_busy() || worker.is_starting() {
                return Err(HistoryRejection::Busy);
            }
            if worker.goal.borrow().as_ref().is_some_and(|goal| goal.status == "active") {
                return Err(HistoryRejection::GoalActive);
            }
        }
        let own = existing.map(|worker| worker.workspace_path.clone()).filter(|path| !path.is_empty());
        let wanted = workspace_override.map(tb_js::string::trim).filter(|path| !path.is_empty()).map(str::to_owned);
        Ok(wanted.or(own).unwrap_or_else(|| self.0.workspace_path.clone()))
    }

    /// Loads the session so that OpenCode replays it, and returns the digest
    /// of what it replayed.
    async fn replay_head(&self, control: &Control, session_id: &str, workspace: &str, message: &str) -> Res<String> {
        *control.replay.borrow_mut() = Some(AcpHistoryReplay::new(session_id, || history_error(HistoryRejection::NotReady)));
        let params = json!({ "sessionId": session_id, "cwd": workspace, "mcpServers": [] });
        with_timeout(control.connection.request("session/load", params), self.0.initialize_timeout_ms, message).await?;
        let replay = control.replay.borrow_mut().take();
        replay.map_or_else(|| Err(history_error(HistoryRejection::NotReady)), AcpHistoryReplay::digest)
    }

    async fn close_controlled(&self, control: &Control, session_id: &str, message: &str) {
        if session_capability(&control.initialized, "close") {
            let closed = control.connection.request("session/close", json!({ "sessionId": session_id }));
            let _ = with_timeout(closed, self.0.close_timeout_ms, message).await;
        }
    }

    pub(super) async fn read_history_state(self, session_id: String, input: HistoryStateInput) -> Res<HistoryState> {
        if is_logical_session(&session_id) {
            return Ok(HistoryState { blocked: Some(HistoryBlocked::NotReady), ..HistoryState::default() });
        }
        let supported = HistoryState { fork: Some((true, false)), rewind: Some(false), head: None, blocked: None };
        let workspace = match self.history_workspace(&session_id, input.workspace_override.as_deref()) {
            Ok(workspace) => workspace,
            Err(HistoryRejection::Busy) => return Ok(HistoryState { blocked: Some(HistoryBlocked::Busy), ..supported }),
            Err(_) => return Ok(HistoryState { blocked: Some(HistoryBlocked::GoalActive), ..supported }),
        };
        let (adapter, folder) = (self.clone(), workspace.clone());
        let read = move |control: Control| async move {
            if !can_fork(&control.initialized) {
                return Err(history_error(HistoryRejection::Unsupported));
            }
            let head = adapter.replay_head(&control, &session_id, &folder, "OpenCode ACP history load timed out").await;
            control.replay.borrow_mut().take();
            adapter.close_controlled(&control, &session_id, "OpenCode ACP history close timed out").await;
            head
        };
        Ok(match self.with_control_connection(&workspace, input.signal.as_ref(), read).await {
            Ok(head) => HistoryState { head: Some(head), ..supported },
            Err(error) => match history_rejection(&error) {
                HistoryRejection::Unsupported => HistoryState { blocked: Some(HistoryBlocked::NotReady), ..HistoryState::default() },
                HistoryRejection::SourceMissing => HistoryState { blocked: Some(HistoryBlocked::SourceMissing), ..supported },
                _ => HistoryState { blocked: Some(HistoryBlocked::NotReady), ..supported },
            },
        })
    }

    pub(super) async fn fork_session(self, session_id: String, input: HistoryChange) -> Res<HistoryResult> {
        if input.anchor.is_some() {
            let detail = Some("OpenCode ACP supports whole-session fork only".to_owned());
            return Ok(HistoryResult::Rejected { reason: HistoryRejection::Unsupported, detail });
        }
        if is_logical_session(&session_id) {
            return Ok(HistoryResult::rejected(HistoryRejection::NotReady));
        }
        let workspace = match self.history_workspace(&session_id, input.workspace_override.as_deref()) {
            Ok(workspace) => workspace,
            Err(reason) => return Ok(HistoryResult::rejected(reason)),
        };
        let candidate = Rc::new(RefCell::new(None::<String>));
        let (adapter, created) = (self.clone(), candidate.clone());
        let (folder, expected_head) = (workspace.clone(), input.expected_head.flatten());
        let fork = move |control: Control| async move {
            if !can_fork(&control.initialized) {
                return Err(history_error(HistoryRejection::Unsupported));
            }
            let forked = adapter.fork_controlled(&control, &session_id, &folder, expected_head, &created).await;
            control.replay.borrow_mut().take();
            adapter.close_controlled(&control, &session_id, "OpenCode ACP close source session timed out").await;
            forked
        };
        let error = match self.with_control_connection(&workspace, input.signal.as_ref(), fork).await {
            Ok(result) => return Ok(result),
            Err(error) => error,
        };
        if is_aborted(input.signal.as_ref()) {
            return Ok(HistoryResult::rejected(HistoryRejection::Cancelled));
        }
        let detail = Some(read_acp_error_message(&error));
        let candidate_session_id = candidate.borrow().clone();
        Ok(match candidate_session_id {
            Some(_) => HistoryResult::Unknown { detail, candidate_session_id },
            None => HistoryResult::Rejected { reason: history_rejection(&error), detail },
        })
    }

    async fn fork_controlled(
        &self,
        control: &Control,
        session_id: &str,
        workspace: &str,
        expected_head: Option<String>,
        created: &RefCell<Option<String>>,
    ) -> Res<HistoryResult> {
        let head = self.replay_head(control, session_id, workspace, "OpenCode ACP fork load timed out").await?;
        if expected_head.is_some_and(|expected| expected != head) {
            return Ok(HistoryResult::rejected(HistoryRejection::SourceChanged));
        }
        let params = json!({ "sessionId": session_id, "cwd": workspace, "mcpServers": [] });
        let forked = control.connection.request("session/fork", params);
        let forked = with_timeout(forked, self.0.initialize_timeout_ms, "OpenCode ACP session/fork timed out").await?;
        let fork_id = member(&forked, "sessionId")?.and_then(Value::as_str).filter(|id| !id.is_empty() && *id != session_id);
        let Some(fork_id) = fork_id else {
            let detail = Some("OpenCode ACP did not return a distinct forked session id".to_owned());
            return Ok(HistoryResult::Unknown { detail, candidate_session_id: None });
        };
        *created.borrow_mut() = Some(fork_id.to_owned());
        self.close_controlled(control, fork_id, "OpenCode ACP close forked session timed out").await;
        Ok(HistoryResult::Applied { session_id: fork_id.to_owned(), head: Some(head), boundary: HistoryBoundary::Whole, excluded_input_ids: None })
    }
}

fn can_fork(initialized: &Value) -> bool {
    initialized.pointer("/agentCapabilities/loadSession").is_some_and(ValueExt::truthy) && session_capability(initialized, "fork")
}
