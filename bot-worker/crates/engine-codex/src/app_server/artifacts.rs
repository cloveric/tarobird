//! The App's own tools called by Codex, in a turn or, for files that child
//! agents finish later, after it.
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, Locale, StopBackground, StopBackgroundResult, ToolCall, ToolCallResult, ToolResult, ToolUse};
use tb_engine_kit::app_artifact_args::{BackgroundArtifactCall, parse_background_artifact_call};
use tb_js::json::{ValueExt, stringify};
use tb_js::timer::set_timeout;
use tb_js::{AbortSignal, Promise, Res, Value, json, time};

use super::rpc::RequestOptions;
use super::turn::{AppToolCall, ArtifactOwner, PendingTurn};
use super::{CODEX_APP_SERVER_INACTIVITY_TIMEOUT_MS, CODEX_APP_SERVER_TURN_INTERRUPT_TIMEOUT_MS, CodexAppServerAdapter, next_turn, readers};

fn failed(text: impl Into<String>) -> ToolCallResult {
    ToolCallResult { text: text.into(), is_error: true }
}

/// Counts a running publication as work of the child it began under.
struct Publication(CodexAppServerAdapter, u64);

impl Publication {
    fn begin(adapter: &CodexAppServerAdapter) -> Self {
        adapter.artifact_publications.set(adapter.artifact_publications.get() + 1);
        Self(adapter.clone(), adapter.artifact_publication_epoch.get())
    }
}

impl Drop for Publication {
    fn drop(&mut self) {
        let adapter = &self.0;
        if adapter.artifact_publication_epoch.get() == self.1 {
            adapter.artifact_publications.set(adapter.artifact_publications.get().saturating_sub(1));
            adapter.notify_idle_waiters_if_idle();
        }
    }
}

/// Who may run this call.
enum Authority {
    Turn(Rc<PendingTurn>),
    Background(Rc<ArtifactOwner>, BackgroundArtifactCall),
}

struct Call {
    name: String,
    arguments: Option<Value>,
    call_id: String,
    session_id: String,
}

impl Call {
    fn to_tool_call(&self, abort_signal: AbortSignal) -> ToolCall {
        ToolCall {
            name: self.name.clone(),
            arguments: self.arguments.clone().unwrap_or(Value::Null),
            call_id: self.call_id.clone(),
            session_id: self.session_id.clone(),
            abort_signal,
            on_activity: None,
        }
    }
}

impl CodexAppServerAdapter {
    pub(super) async fn stop_background(&self, session_id: &str, input: StopBackground) -> Res<StopBackgroundResult> {
        if input.scope == Some("swarm") {
            return Ok(StopBackgroundResult::default());
        }
        let revoked = self.revoke_artifact_owners(Some(session_id), false);
        let wake = self.artifact_wakes.borrow().get(session_id).cloned();
        if wake.is_none() && !revoked {
            return Ok(StopBackgroundResult::default());
        }
        let mut stopped = false;
        if let Some(wake) = wake.filter(|_| self.has_child()) {
            let limit = CODEX_APP_SERVER_TURN_INTERRUPT_TIMEOUT_MS;
            let params = json!({ "threadId": session_id, "turnId": wake.turn_id });
            let interrupt = self.request("turn/interrupt", params, RequestOptions::within(limit).non_blocking());
            self.end_turn_commands(session_id, &wake.turn_id, interrupt.clone());
            let settled = wake.settled.promise();
            let status = tokio::select! {
                biased;
                status = settled.clone() => status.ok().flatten(),
                () = time::sleep(limit) => None,
                // An accepted interrupt still has to end the turn.
                status = async {
                    match interrupt.await {
                        Ok(_) => settled.clone().await.ok().flatten(),
                        Err(_) => None,
                    }
                } => status,
            };
            stopped = matches!(status.as_deref(), Some("interrupted" | "cancelled"));
        }
        let summary = match (input.locale == Some(Locale::Zh), stopped) {
            (true, true) => "已停止 Codex 的后台交付轮。仍在执行的子代理是否停止，尚未确认。",
            (true, false) => "已取消 Codex 的后续后台附件交付。引擎的后台任务是否停止，尚未确认。",
            (false, true) => "Stopped the Codex background delivery turn. Termination of any remaining child agents is unconfirmed.",
            (false, false) => "Cancelled further Codex background attachment delivery. Termination of the engine's background work is unconfirmed.",
        };
        Ok(StopBackgroundResult { stopped, summary: Some(summary.to_owned()) })
    }

    pub(super) fn revoke_artifact_owners(&self, thread_id: Option<&str>, remove: bool) -> bool {
        let owners: Vec<(String, Rc<ArtifactOwner>)> = self
            .artifact_owners
            .borrow()
            .iter()
            .filter(|(_, owner)| thread_id.is_none_or(|thread_id| owner.thread_id == thread_id))
            .map(|(root_id, owner)| (root_id.clone(), owner.clone()))
            .collect();
        let mut revoked = false;
        for (root_id, owner) in owners {
            revoked |= owner.is_open();
            owner.lifetime.abort();
            self.update_artifact_child_lease(&owner);
            if remove {
                self.artifact_owners.borrow_mut().shift_remove(&root_id);
            }
        }
        revoked
    }

    pub(super) fn update_artifact_child_lease(&self, owner: &Rc<ArtifactOwner>) {
        let live = owner.is_open() && owner.child_work.borrow().has_live_child();
        let leased = owner.child_lease.borrow().is_some();
        if live && !leased {
            // A missing child terminal must not pin a shared worker indefinitely.
            // Releasing this lease does not revoke the original publisher.
            let (this, holder) = (self.clone(), owner.clone());
            let lease = set_timeout(CODEX_APP_SERVER_INACTIVITY_TIMEOUT_MS, move || {
                let lease = holder.child_lease.borrow_mut().take();
                this.notify_idle_waiters_if_idle();
                drop(lease);
            });
            *owner.child_lease.borrow_mut() = Some(lease);
        } else if !live && leased {
            let lease = owner.child_lease.borrow_mut().take();
            drop(lease);
            let this = self.clone();
            tb_js::spawn(async move {
                next_turn().await;
                this.notify_idle_waiters_if_idle();
            });
        }
    }

    fn cancel_artifact_wake_requests(&self, thread_id: &str, turn_id: &str) {
        let requests: Vec<_> = self.interactive_requests.borrow().values().cloned().collect();
        for active in requests {
            if active.thread_id == thread_id && active.artifact_turn_id.as_deref() == Some(turn_id) {
                active.controller.abort();
            }
        }
    }

    pub(super) fn finish_artifact_wake(&self, thread_id: &str, status: Option<&str>, notify_idle: bool) {
        let wake = self.artifact_wakes.borrow_mut().shift_remove(thread_id);
        let Some(wake) = wake else { return };
        let status = status.filter(|status| !status.is_empty());
        if status.is_some() {
            self.remember_retired_turn(thread_id, &wake.turn_id);
        }
        self.cancel_artifact_wake_requests(thread_id, &wake.turn_id);
        wake.settled.resolve(status.map(str::to_owned));
        if notify_idle {
            self.notify_idle_waiters_if_idle();
        }
    }

    pub(super) fn artifact_owner(&self, thread_id: Option<&str>, turn_id: Option<&str>) -> Option<Rc<ArtifactOwner>> {
        let (thread_id, turn_id) = (thread_id?, turn_id?);
        if self.goal_watcher(thread_id).is_some_and(|watcher| watcher.is_active_turn(turn_id)) {
            return None;
        }
        let root_id = self.artifact_wakes.borrow().get(thread_id).filter(|wake| wake.turn_id == turn_id).map(|wake| wake.root_id.clone());
        let owner = self.artifact_owners.borrow().get(root_id.as_deref().unwrap_or(turn_id)).cloned();
        owner.filter(|owner| owner.thread_id == thread_id && owner.is_open())
    }

    pub(super) fn start_app_tool_request(&self, request: &Value) {
        let (this, request) = (self.clone(), request.clone());
        tb_js::spawn(async move { this.handle_app_tool_request(&request).await });
    }

    fn answer_app_tool(&self, id: &Value, result: &ToolCallResult) {
        self.respond_to_server_request(id, json!({ "success": !result.is_error, "contentItems": [{ "type": "inputText", "text": result.text }] }));
    }

    async fn handle_app_tool_request(&self, request: &Value) {
        let Some(id) = request.prop("id") else { return };
        let params = request.prop("params");
        let (thread_id, turn_id) = (readers::thread_id(params), readers::text(params, "turnId"));
        let (call_id, name) = (readers::text(params, "callId"), readers::text(params, "tool"));
        let arguments = params.and_then(|params| params.prop("arguments"));
        let pending = thread_id.zip(turn_id).and_then(|(thread_id, turn_id)| self.match_pending_turn(thread_id, Some(turn_id)));
        if pending.as_ref().is_some_and(|pending| pending.mixed_artifact_turn.get()) {
            self.answer_app_tool(id, &failed("The user input joined a background review. This call did not run. Report any undelivered file so the user can request it in a separate turn."));
            return;
        }
        let is_offered = |pending: &Rc<PendingTurn>| {
            pending.app_platform_tools.borrow().as_ref().is_some_and(|tools| tools.definitions.iter().any(|tool| Some(tool.name.as_str()) == name))
        };
        let authority = match pending {
            Some(pending) => is_offered(&pending).then_some(Authority::Turn(pending)),
            None => self.artifact_owner(thread_id, turn_id).and_then(|owner| {
                let (name, call_id) = (name.filter(|name| owner.names.contains(*name))?, call_id?);
                parse_background_artifact_call(name, arguments.unwrap_or(&Value::Null), call_id).map(|call| Authority::Background(owner, call))
            }),
        };
        let namespaced = params.and_then(|params| params.prop("namespace")).is_some_and(|namespace| !namespace.is_null());
        let (Some(authority), Some(thread_id), Some(call_id), Some(call_name), false) = (authority, thread_id, call_id, name, namespaced) else {
            let fallback = if matches!(name, Some("app_send_file" | "app_send_batch")) {
                " No active authorized App turn owns this request. This call did not deliver a file. Background goals and child threads cannot deliver by emitting text markers. State clearly that the file was not delivered, keep its workspace path in the summary, and ask the user to request it in an ordinary chat turn."
            } else {
                ""
            };
            self.answer_app_tool(id, &failed(format!("App tool unavailable for this turn.{fallback}")));
            return;
        };
        let (owner_signal, calls, background_turn) = match &authority {
            Authority::Turn(pending) => (pending.interactions.signal(), pending.app_tool_calls.clone(), None),
            Authority::Background(owner, _) => {
                (AbortSignal::any([owner.publisher.0.clone(), owner.lifetime.signal()]), owner.calls.clone(), turn_id.map(str::to_owned))
            }
        };
        let is_background = background_turn.is_some();
        let Some(scope) = self.begin_interaction(id, thread_id, background_turn, &owner_signal) else { return };
        let signal = scope.signal();
        let signature = stringify(&json!([call_name, arguments]));
        let known = calls.borrow().get(call_id).cloned();
        let result = match known {
            Some(call) if call.signature != signature => {
                self.answer_app_tool(id, &failed("Tool call ID reused with different arguments."));
                None
            }
            Some(call) => Some(call.result),
            None => {
                let call = Call { name: call_name.to_owned(), arguments: arguments.cloned(), call_id: call_id.to_owned(), session_id: thread_id.to_owned() };
                let (this, signal) = (self.clone(), signal.clone());
                let result = Promise::start(async move {
                    next_turn().await;
                    let result = this.run_app_tool(authority, call, signal).await;
                    Ok(result.unwrap_or_else(|_| failed("App tool failed; no successful delivery receipt was confirmed.")))
                });
                calls.borrow_mut().insert(call_id.to_owned(), AppToolCall { signature, result: result.clone() });
                Some(result)
            }
        };
        if let Some(result) = result {
            let value = tokio::select! {
                biased;
                _ = signal.cancelled() => Ok(failed("App tool cancelled; verify any in-flight delivery before resending.")),
                value = result => value,
            };
            if let Ok(value) = value.as_ref()
                && scope.may_answer()
            {
                self.answer_app_tool(id, value);
            }
        }
        drop(scope);
        if is_background {
            self.notify_idle_waiters_if_idle();
        }
    }

    async fn run_app_tool(&self, authority: Authority, call: Call, signal: AbortSignal) -> Res<ToolCallResult> {
        signal.throw_if_aborted()?;
        let pending = match authority {
            Authority::Background(owner, artifact) => {
                let _publication = Publication::begin(self);
                let name = artifact.name().to_owned();
                let (BackgroundArtifactCall::File { arguments, call_id } | BackgroundArtifactCall::Batch { arguments, call_id }) = artifact;
                let publish = owner.publisher.1.clone();
                let request = ToolCall { name, arguments, call_id, session_id: call.session_id, abort_signal: signal, on_activity: None };
                return publish(request).await;
            }
            Authority::Turn(pending) => pending,
        };
        // The tools of the moment the request came in stay valid for it.
        let run = pending.app_platform_tools.borrow().as_ref().map(|tools| tools.call.clone());
        if let Some(sink) = &pending.on_engine_event {
            let started = ToolUse {
                tool_name: call.name.clone(),
                tool_input: call.arguments.clone(),
                tool_use_id: Some(call.call_id.clone()),
                session_id: Some(call.session_id.clone()),
            };
            sink(EngineStreamEvent::ToolUse(started)).await?;
        }
        // What is due besides (the turn's own events) goes before the tool.
        next_turn().await;
        signal.throw_if_aborted()?;
        let run = run.ok_or_else(|| tb_js::JsError::new("App tool unavailable"))?;
        let value = run(call.to_tool_call(signal.clone())).await?;
        // A progress-display failure cannot invalidate a confirmed side effect.
        if let Some(sink) = pending.on_engine_event.as_ref().filter(|_| !signal.is_aborted()) {
            let finished = ToolResult {
                tool_name: Some(call.name),
                tool_use_id: Some(call.call_id),
                output: Some(value.text.clone()),
                is_error: value.is_error.then_some(true),
                session_id: Some(call.session_id),
                ..ToolResult::default()
            };
            let _ = sink(EngineStreamEvent::ToolResult(finished)).await;
        }
        Ok(value)
    }
}
