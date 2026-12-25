//! Native side conversation: ACP `session/fork` of an idle parent in a
//! dedicated `kimi acp` process. The fork runs in default mode and refuses
//! every permission request, so mutating tools never run. Disposing cancels,
//! closes and deletes the fork; the parent worker and session are untouched.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use async_trait::async_trait;
use tb_engine_api::{AdapterResponse, EngineStreamEvent, EventSink, OpenSideInput, SideMessage, SideSession, TextEvent};
use tb_engine_kit::ChildProcess;
use tb_engine_kit::acp_connection::{AcpClient, AcpConnection, PROTOCOL_VERSION};
use tb_engine_kit::paths::path_to_file_url;
use tb_engine_kit::side_attachments::{AttachmentMode, side_attachment_prompt};
use tb_engine_kit::turn_instructions::prepend_private_turn_instructions;
use tb_js::json::ValueExt;
use tb_js::promise::{Chain, spawn_quiet};
use tb_js::string::{trim, trim_start};
use tb_js::time::now_ms;
use tb_js::{Deferred, JsError, Promise, Res, Value, abort, bail, fs, hash, json, path, re, spawn, warn};
use tb_state::logical_session::is_logical_session_id;

use super::history::Control;
use super::parse::{RetryProgress, kimi_streams_autonomous_turns, normalize_kimi_acp_error, normalize_kimi_prompt_error};
use super::turn::{retry_end, settles_updates, usage_from_prompt_result};
use super::types::{Field, or_rejected};
use super::wire::ForegroundScope;
use super::worker::{RuntimeOptions, config_options, exit_error, has_capability, validate_initialize_response};
use super::{Adapter, HOOK_RELAY_DRAIN_TIMEOUT_MS, kimi_stream, with_timeout};

const SIDE_CANCEL_TIMEOUT_MS: u64 = 5_000;
const SIDE_CLEANUP_TIMEOUT_MS: u64 = 10_000;

struct SideTurn {
    text: RefCell<String>,
    boundary: Cell<bool>,
    observed_work: Cell<bool>,
    scope: Option<ForegroundScope>,
    retry: RefCell<RetryProgress>,
    emit: EventSink,
}

impl SideTurn {
    fn emit(&self, event: EngineStreamEvent) {
        drop((self.emit)(event));
    }

    fn apply(&self, update: &Value) {
        let kind = update.str_prop("sessionUpdate").unwrap_or_default();
        if kind == "notice" {
            let retry = self.retry.borrow_mut().notice(update);
            if let Some(retry) = retry {
                self.emit(retry);
            }
            return;
        }
        let retry = self.retry.borrow_mut().settle("resumed");
        if let Some(retry) = retry {
            self.emit(retry);
        }
        if kind == "tool_call" || kind == "tool_call_update" {
            self.observed_work.set(true);
            if kind == "tool_call" {
                self.boundary.set(true);
            }
            return;
        }
        let content = update.prop("content").filter(|content| kind == "agent_message_chunk" && content.str_prop("type") == Some("text"));
        let Some(said) = content.and_then(|content| content.str_prop("text")).filter(|text| !text.is_empty()) else { return };
        let text = {
            let mut so_far = self.text.borrow_mut();
            let separated = self.boundary.replace(false) && !so_far.is_empty() && !so_far.ends_with('\n');
            let text = if separated { format!("\n\n{}", trim_start(said)) } else { said.to_owned() };
            so_far.push_str(&text);
            text
        };
        if !trim(&text).is_empty() {
            self.observed_work.set(true);
        }
        self.emit(EngineStreamEvent::AssistantText(TextEvent { text, delta: true, session_id: None }));
    }
}

pub struct Side {
    adapter: Rc<Adapter>,
    child: ChildProcess,
    connection: AcpConnection,
    workspace_path: String,
    exited: Cell<bool>,
    disposed: Cell<bool>,
    session_id: Field<Option<String>>,
    prompt_capabilities: Field<Option<Value>>,
    streams_autonomous_turns: Cell<bool>,
    failure: Deferred<()>,
    closed: Deferred<()>,
    /// Settles with the native prompt itself, even after a local stop.
    native_prompt: Field<Option<Promise<()>>>,
    turn: Field<Option<Rc<SideTurn>>>,
    updates: Chain,
    disposal: Field<Option<Promise<()>>>,
}

pub async fn open_side_session(adapter: &Rc<Adapter>, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
    let source_session_id = input.source_session_id.as_str();
    if source_session_id.is_empty() || is_logical_session_id(source_session_id) {
        bail!("no_main_session");
    }
    if adapter.destroyed.get() {
        bail!("expired");
    }
    abort::check(input.abort_signal.as_ref())?;
    adapter.release_idle_kimi_parent(source_session_id).await?;
    let workspace_path = path::resolve(&[input.workspace_override.as_deref().unwrap_or(&adapter.workspace_path)]);
    let runtime_options = adapter.load_runtime_options(None).await?;
    let side = Side::start(adapter, workspace_path)?;
    match side.fork(source_session_id, runtime_options, &input).await {
        Ok(native_id) => Ok(Rc::new(OpenSide { side, native_id })),
        Err(error) => {
            // Keep the open failure as the reported cause; a fork that could not be
            // removed is still logged without any conversation content.
            if let Err(cleanup) = side.dispose().await {
                warn!("Kimi side fork cleanup failed: {}", normalize_kimi_acp_error(&cleanup).message());
            }
            if ["unsupported", "busy", "no_main_session"].contains(&error.message()) {
                return Err(error);
            }
            // ACP RequestErrors carry Kimi's reason in data.details.
            let normalized = normalize_kimi_acp_error(&error);
            if re!(r"fork_active_turn|active turn|in use by another", "i").test(normalized.message()) {
                bail!("busy");
            }
            if re!(r"session.*not found|not.found.*session|no such session", "i").test(normalized.message()) {
                bail!("no_main_session");
            }
            Err(normalized)
        }
    }
}

impl Adapter {
    /// Kimi locks a session to the process holding it, even while idle, and a
    /// running parent turn is not yet fully persisted. A busy parent refuses the
    /// side conversation; an idle parent worker is released exactly as the idle
    /// reaper would release it, and its next turn reloads the same session.
    async fn release_idle_kimi_parent(self: &Rc<Self>, session_id: &str) -> Res {
        let busy = || JsError::new("busy");
        if self.history_sessions.borrow().contains(session_id) || self.session_restart_pending(session_id).is_some() {
            return Err(busy());
        }
        if self.pending_workers.has(session_id) {
            return Err(busy());
        }
        let Some(mut worker) = self.find_worker_for_hook(session_id) else { return Ok(()) };
        if let Some(relay) = self.hook_relay_runtime.get().filter(|_| worker.hook_relay_active) {
            // As before a reconfiguration: an accepted relay event (for example a
            // task-origin TurnStarted) may still be recording work on this worker.
            // Judge idleness only after it settles; an unsettled relay is busy.
            let message = "Kimi Hook relay did not settle before releasing the parent";
            with_timeout(HOOK_RELAY_DRAIN_TIMEOUT_MS, message, relay.drain_accepted_events()).await.map_err(|_| busy())?;
            if self.pending_workers.has(session_id) || self.session_restart_pending(session_id).is_some() {
                return Err(busy());
            }
            let Some(current) = self.find_worker_for_hook(session_id) else { return Ok(()) };
            worker = current;
        }
        // Synchronous from here to the kill, so no turn can claim it in between.
        let now = now_ms();
        self.prune_expired_background_tasks(&worker, now);
        if worker.pending_turn.is_some() || worker.turn_reservations.get() > 0 || self.has_kimi_owned_work(&worker, now) || !worker.terminals.is_empty() {
            return Err(busy());
        }
        let exited = worker.child.closed();
        self.kill(worker.child.pid());
        self.remove_worker(&worker);
        let _ = with_timeout(self.initialize_timeout_ms, "Kimi parent worker did not exit", exited).await;
        Ok(())
    }
}

impl Side {
    fn start(adapter: &Rc<Adapter>, workspace_path: String) -> Res<Rc<Self>> {
        let child = adapter.spawn_acp(adapter.child_env.clone(), &workspace_path)?;
        child.stderr().on_data(|_| ());
        let link: Rc<RefCell<Weak<Side>>> = Rc::default();
        let receiver = link.clone();
        let connection = AcpClient::default()
            .on_request("session/request_permission", |_| async { Ok(json!({ "outcome": { "outcome": "cancelled" } })) })
            .on_session_update(move |notification| {
                if let Some(side) = receiver.borrow().upgrade() {
                    side.receive(notification);
                }
                Ok(())
            })
            .connect(child.stdout(), child.stdin(), kimi_stream(|| ()));
        let side = Rc::new(Self {
            adapter: adapter.clone(),
            child: child.clone(),
            connection,
            workspace_path,
            exited: Cell::new(false),
            disposed: Cell::new(false),
            session_id: Field::default(),
            prompt_capabilities: Field::default(),
            streams_autonomous_turns: Cell::new(false),
            failure: Deferred::new(),
            closed: Deferred::new(),
            native_prompt: Field::default(),
            turn: Field::default(),
            updates: Chain::new(),
            disposal: Field::default(),
        });
        *link.borrow_mut() = Rc::downgrade(&side);
        let failed = side.clone();
        child.on_error(move |error| {
            failed.exited.set(true);
            failed.failure.reject(error.clone());
        });
        let ended = side.clone();
        child.on_close(move |exit| {
            ended.exited.set(true);
            ended.closed.resolve(());
            ended.failure.reject(exit_error(exit));
        });
        adapter.side_sessions.borrow_mut().push(side.clone());
        Ok(side)
    }

    fn receive(self: &Rc<Self>, notification: Value) {
        let Some(current) = self.turn.get() else { return };
        if notification.str_prop("sessionId") != self.session_id.get().as_deref() {
            return;
        }
        let received_at = now_ms();
        let side = self.clone();
        drop(self.updates.push(async move {
            side.deliver(&current, notification, received_at).await;
            Ok(())
        }));
    }

    fn is_current(&self, turn: &Rc<SideTurn>) -> bool {
        self.turn.get().is_some_and(|current| Rc::ptr_eq(&current, turn))
    }

    async fn deliver(&self, current: &Rc<SideTurn>, notification: Value, received_at: i64) {
        if !self.is_current(current) {
            return;
        }
        let Some(update) = notification.get("update") else { return };
        if !matches!(update.str_prop("sessionUpdate"), Some("notice" | "agent_message_chunk" | "tool_call" | "tool_call_update")) {
            return;
        }
        if let Some(scope) = &current.scope {
            let session_id = notification.str_prop("sessionId").unwrap_or_default();
            let receipt = scope.confirm(self.adapter.engine_home_path.as_deref(), session_id, received_at).await;
            if !self.is_current(current) {
                return;
            }
            let Some(receipt) = receipt else {
                if scope.receipt.borrow().is_none() {
                    scope.hold(notification, received_at);
                }
                return;
            };
            for (earlier, at) in scope.take() {
                if at as f64 >= receipt.at {
                    current.apply(earlier.get("update").unwrap_or(&Value::Null));
                }
            }
        }
        current.apply(update);
    }

    async fn call<T: Clone>(&self, work: Promise<T>, label: &str, timeout_ms: u64) -> Res<T> {
        with_timeout(timeout_ms, format!("Kimi ACP {label} timed out after {timeout_ms}ms"), or_rejected(work, &self.failure)).await
    }

    async fn fork(self: &Rc<Self>, source_session_id: &str, runtime_options: RuntimeOptions, input: &OpenSideInput) -> Res<String> {
        let limit = self.adapter.initialize_timeout_ms;
        let hello = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "clientInfo": { "name": "tarobot", "version": "0.1.0" },
            "clientCapabilities": { "session": { "notices": {} } },
        });
        let initialized = self.call(self.connection.request("initialize", hello), "initialize", limit).await?;
        validate_initialize_response(&initialized)?;
        if !has_capability(&initialized, "/sessionCapabilities/fork") || !has_capability(&initialized, "/sessionCapabilities/delete") {
            bail!("unsupported");
        }
        self.prompt_capabilities.set(initialized.pointer("/agentCapabilities/promptCapabilities").cloned());
        self.streams_autonomous_turns.set(kimi_streams_autonomous_turns(Some(&initialized)));
        self.adapter.release_idle_kimi_parent(source_session_id).await?;
        abort::check(input.abort_signal.as_ref())?;
        let params = json!({ "sessionId": source_session_id, "cwd": self.workspace_path, "mcpServers": [] });
        let forked = self.call(self.connection.request("session/fork", params), "session/fork", limit).await?;
        // Cleanup deletes this ID; it must never be empty or the parent's.
        let Some(session_id) = forked.str_prop("sessionId").filter(|id| !id.is_empty() && *id != source_session_id).map(str::to_owned) else {
            bail!("Kimi ACP did not return a distinct side session id");
        };
        self.session_id.set(Some(session_id.clone()));
        // Same model and effort as the Bot; never inherit full-auto approvals.
        let requested = RuntimeOptions { mode: Some("default"), ..runtime_options };
        self.adapter.apply_session_config_options(&self.connection, &session_id, &self.failure, config_options(&forked), &requested).await?;
        abort::check(input.abort_signal.as_ref())?;
        Ok(session_id)
    }

    async fn delete_fork(self: &Rc<Self>, fork_id: &str) -> Res {
        let fork = json!({ "sessionId": fork_id });
        if !self.exited.get() {
            if self.native_prompt.is_some() {
                let _ = self.call(self.connection.notify("session/cancel", fork.clone()), "side cancel", SIDE_CANCEL_TIMEOUT_MS).await;
            }
            let _ = self.call(self.connection.request("session/close", fork.clone()), "side close", SIDE_CLEANUP_TIMEOUT_MS).await;
            if self.call(self.connection.request("session/delete", fork.clone()), "side delete", SIDE_CLEANUP_TIMEOUT_MS).await.is_ok() {
                return Ok(());
            }
        }
        // A crashed or wedged side process: release its session lock, then
        // delete exactly this generated fork from a fresh ACP process.
        self.adapter.kill(self.child.pid());
        let _ = with_timeout(self.adapter.initialize_timeout_ms, "Kimi side process did not exit", self.closed.promise()).await;
        self.adapter
            .with_control_connection(move |Control { connection, .. }| {
                Box::pin(async move {
                    match connection.request("session/delete", fork).await {
                        Err(error) if !re!(r"not found|no such session|does not exist", "i").test(normalize_kimi_acp_error(&error).message()) => Err(error),
                        _ => Ok(()),
                    }
                })
            })
            .await
    }

    /// Rejects when the fork could not be removed, so callers never report a
    /// retained native transcript as deleted.
    pub fn dispose(self: &Rc<Self>) -> Promise<()> {
        if let Some(running) = self.disposal.get() {
            return running;
        }
        self.disposed.set(true);
        let side = self.clone();
        let running = Promise::start(async move {
            let deleted = match side.session_id.get() {
                Some(session_id) => side.delete_fork(&session_id).await,
                None => Ok(()),
            };
            side.adapter.kill(side.child.pid());
            side.adapter.side_sessions.borrow_mut().retain(|known| !Rc::ptr_eq(known, &side));
            deleted
        });
        self.disposal.set(Some(running.clone()));
        running
    }

    fn assert_free(&self) -> Res {
        if self.disposed.get() || self.exited.get() {
            bail!("expired");
        }
        if self.turn.is_some() {
            bail!("busy");
        }
        Ok(())
    }

    async fn send(self: &Rc<Self>, session_id: &str, request: SideMessage) -> Res<AdapterResponse> {
        self.assert_free()?;
        request.abort_signal.throw_if_aborted()?;
        // A stopped turn can still be finishing natively. Never overlap a new
        // prompt with it or let its late chunks reach the next answer.
        if let Some(native) = self.native_prompt.get() {
            let settled = with_timeout(self.adapter.cancel_grace_ms, "Kimi side stop not confirmed", native).await;
            if settled.is_err() {
                bail!("busy");
            }
            request.abort_signal.throw_if_aborted()?;
            self.assert_free()?;
        }
        let supports = |capability: &str| self.prompt_capabilities.get().is_some_and(|known| known.prop(capability).is_some_and(ValueExt::truthy));
        let files = &request.attachments;
        if files.iter().any(|file| file.kind == "image") && !supports("image") {
            bail!("attachment_unsupported");
        }
        let embedded = self.prompt_capabilities.get().is_some_and(|known| known.bool_prop("embeddedContext") == Some(true));
        let mode = AttachmentMode { paths: true, native: if embedded { &["image", "text"] } else { &["image"] } };
        let prompt = prepend_private_turn_instructions(&side_attachment_prompt(&request.text, files, mode), request.turn_instructions.as_deref());
        let mut blocks = vec![json!({ "type": "text", "text": prompt })];
        for file in files {
            if file.kind == "image" {
                let data = hash::base64(fs::read(&file.path).await?);
                blocks.push(json!({ "type": "image", "mimeType": file.mime, "data": data, "uri": path_to_file_url(&file.path) }));
            } else if file.kind == "text" && embedded {
                let mime = if file.mime == "application/octet-stream" { "text/plain" } else { &file.mime };
                let resource = json!({ "uri": path_to_file_url(&file.path), "mimeType": mime, "text": file.text.as_deref().unwrap_or_default() });
                blocks.push(json!({ "type": "resource", "resource": resource }));
            }
        }
        request.abort_signal.throw_if_aborted()?;
        self.assert_free()?;
        let scope = self.streams_autonomous_turns.get().then(|| ForegroundScope::new(prompt, now_ms(), self.workspace_path.clone()));
        let current = Rc::new(SideTurn {
            text: RefCell::default(),
            boundary: Cell::new(false),
            observed_work: Cell::new(false),
            scope,
            retry: RefCell::default(),
            emit: request.on_engine_event.clone(),
        });
        self.turn.set(Some(current.clone()));
        let answered = self.answer(session_id, &current, blocks, &request).await;
        if self.is_current(&current) {
            self.turn.set(None);
        }
        answered.map_err(|error| {
            if self.disposed.get() || self.exited.get() && !request.abort_signal.is_aborted() {
                JsError::new("expired")
            } else if error.message() == "cancelled" {
                error
            } else {
                normalize_kimi_prompt_error(&error, current.observed_work.get())
            }
        })
    }

    /// Sends the prompt and follows it to its answer.
    async fn answer(self: &Rc<Self>, session_id: &str, current: &Rc<SideTurn>, blocks: Vec<Value>, request: &SideMessage) -> Res<AdapterResponse> {
        let aborted: Deferred<()> = Deferred::new();
        let _abort_listener = {
            let (connection, aborted, fork) = (self.connection.clone(), aborted.clone(), json!({ "sessionId": session_id }));
            request.abort_signal.on_abort(move |_| {
                spawn_quiet(connection.notify("session/cancel", fork));
                aborted.reject(JsError::new("cancelled"));
            })
        };
        let native = self.connection.request("session/prompt", json!({ "sessionId": session_id, "prompt": blocks }));
        let ending = native.clone();
        let settled = Promise::start(async move {
            let _ = ending.await;
            Ok(())
        });
        self.native_prompt.set(Some(settled.clone()));
        let side = self.clone();
        spawn(async move {
            let _ = settled.clone().await;
            if side.native_prompt.get().is_some_and(|current| current.same(&settled)) {
                side.native_prompt.set(None);
            }
        });
        let read_reply = async {
            let reply = native.await;
            // Snapshot updates accepted before this prompt's terminal frame.
            self.updates.idle().await;
            Ok(reply)
        };
        let replied = or_rejected(or_rejected(read_reply, &self.failure), &aborted);
        let reply = match self.adapter.turn_timeout_ms {
            None => replied.await?,
            Some(limit) => with_timeout(limit, "Kimi side turn timed out", replied).await?,
        };
        if let Some(scope) = current.scope.as_ref().filter(|_| settles_updates(&reply)) {
            for (earlier, at) in scope.take() {
                let from = scope.receipt.borrow().as_ref().map(|receipt| receipt.at);
                if from.is_none_or(|from| at as f64 >= from) {
                    current.apply(earlier.get("update").unwrap_or(&Value::Null));
                }
            }
            if scope.overflowed.get() {
                current.observed_work.set(true);
            }
        }
        let retry = current.retry.borrow_mut().settle(retry_end(&reply));
        if let Some(retry) = retry {
            current.emit(retry);
        }
        let result = reply?;
        match result.str_prop("stopReason") {
            Some("end_turn") => {}
            Some("cancelled") => bail!("cancelled"),
            reason => bail!("Kimi ACP stopped the side turn with reason {}", reason.unwrap_or("undefined")),
        }
        if current.scope.as_ref().is_some_and(|scope| scope.overflowed.get()) {
            bail!("Kimi ACP could not confirm all side output within the ownership buffer");
        }
        let text = trim(&current.text.borrow()).to_owned();
        Ok(AdapterResponse { text, usage: usage_from_prompt_result(&result), ..AdapterResponse::default() })
    }
}

/// An open side conversation.
struct OpenSide {
    side: Rc<Side>,
    native_id: String,
}

#[async_trait(?Send)]
impl SideSession for OpenSide {
    fn native_id(&self) -> &str {
        &self.native_id
    }

    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        let (side, native_id) = (self.side.clone(), self.native_id.clone());
        Promise::start(async move { side.send(&native_id, input).await }).await
    }

    async fn dispose(&self) -> Res {
        self.side.dispose().await
    }
}
