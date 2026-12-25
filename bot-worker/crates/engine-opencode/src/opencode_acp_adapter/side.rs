//! Side conversations: a fork of the main session in a process of its own.
//! The fork is deleted when the conversation is closed.
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use async_trait::async_trait;
use tb_config::opencode_model_discovery::to_opencode_effort;
use tb_engine_api::errors::turn_cancelled;
use tb_engine_api::{AdapterResponse, EngineStreamEvent, EventSink, OpenSideInput, SideMessage, SideSession, TextEvent, ToolResult, ToolUse};
use tb_engine_kit::ChildProcess;
use tb_engine_kit::abort_race::race_abort;
use tb_engine_kit::acp_connection::{AcpClient, AcpConnection, PROTOCOL_VERSION, session_capability};
use tb_engine_kit::paths::path_to_file_url;
use tb_engine_kit::side_attachments::{AttachmentMode, side_attachment_prompt};
use tb_engine_kit::turn_instructions::render_private_turn_instructions;
use tb_js::json::ValueExt;
use tb_js::{Deferred, JsError, Promise, Res, Value, bail, fs, json, spawn};
use tb_protocol::approval_mode::ApprovalMode;

use super::parse::{
    Permission, after_unconfirmed_model_change, extract_text_from_content, extract_tool_usage, find_config_option, is_missing_session_error,
    normalize_config_options, prompt_capability, text_chunk,
};
use super::permission::option_of_kind;
use super::start::stream_options;
use super::turn::RuntimeConfig;
use super::types::{ConfigSelect, Tail, ToolState};
use super::updates::result_event;
use super::{OpenCodeAcpAdapter, STOPPED_BY_USER, is_logical_session, or_failed, with_timeout};
use crate::js_values::member;

/// One question of the side conversation.
struct SideTurn {
    text: RefCell<String>,
    emit: EventSink,
    events: Tail,
    tools: RefCell<HashMap<String, ToolState>>,
}

pub struct SideProcess {
    adapter: OpenCodeAcpAdapter,
    child: ChildProcess,
    connection: OnceCell<AcpConnection>,
    initialized: RefCell<Value>,
    inherited_tools: bool,
    exited: Cell<bool>,
    disposed: Cell<bool>,
    fork_id: RefCell<Option<String>>,
    turn: RefCell<Option<Rc<SideTurn>>>,
    /// The prompt of a cancelled question, until OpenCode has ended it.
    draining: RefCell<Option<Promise<()>>>,
    failure: Deferred<Value>,
    disposal: RefCell<Option<Promise<()>>>,
}

pub struct OpenCodeSideSession {
    native_id: String,
    side: Rc<SideProcess>,
}

impl OpenCodeSideSession {
    pub fn new(side: Rc<SideProcess>) -> Self {
        let native_id = side.fork_id.borrow().clone().unwrap_or_default();
        Self { native_id, side }
    }
}

#[async_trait(?Send)]
impl SideSession for OpenCodeSideSession {
    fn native_id(&self) -> &str {
        &self.native_id
    }
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        Promise::start(self.side.clone().send(self.native_id.clone(), input)).await
    }
    async fn dispose(&self) -> Res {
        self.side.dispose().await
    }
}

impl SideTurn {
    fn emit(&self, event: EngineStreamEvent) {
        self.events.deliver(self.emit.clone(), event);
    }

    fn tool_update(&self, update: &Value, session_id: &str) {
        let Some(id) = update.str_prop("toolCallId").filter(|id| !id.is_empty()) else { return };
        let mut tools = self.tools.borrow_mut();
        let tool = tools.entry(id.to_owned()).or_insert_with(|| ToolState::first_seen(update));
        tool.merge(update);
        let output = extract_text_from_content(update.prop("content"));
        if !output.is_empty() {
            tool.last_output = Some(output);
        }
        if tool.announce() {
            self.emit(EngineStreamEvent::ToolUse(ToolUse {
                tool_name: tool.name.clone(),
                tool_input: tool.shown_input(),
                tool_use_id: Some(id.to_owned()),
                session_id: Some(session_id.to_owned()),
            }));
        }
        if tool.conclude() {
            let raw_output = update.prop("rawOutput").and_then(|output| output.str_prop("output"));
            self.emit(EngineStreamEvent::ToolResult(ToolResult {
                tool_use_id: Some(id.to_owned()),
                tool_name: Some(tool.name.clone()),
                output: tool.last_output.clone().or_else(|| raw_output.map(str::to_owned)),
                is_error: Some(tool.status == "failed"),
                session_id: Some(session_id.to_owned()),
                ..ToolResult::default()
            }));
        }
    }
}

impl SideProcess {
    fn connection(&self) -> &AcpConnection {
        self.connection.get().expect("a side process is connected when it is created")
    }

    fn receive(&self, notification: &Value) {
        let Some(turn) = self.turn.borrow().clone() else { return };
        let session_id = notification.str_prop("sessionId");
        if session_id != self.fork_id.borrow().as_deref() {
            return;
        }
        let (Some(update), Some(session_id)) = (notification.prop("update"), session_id) else { return };
        let delta = |text: &str| TextEvent { text: text.to_owned(), delta: true, session_id: None };
        match update.str_prop("sessionUpdate").unwrap_or_default() {
            "agent_message_chunk" => {
                if let Some(text) = text_chunk(update) {
                    turn.text.borrow_mut().push_str(text);
                    turn.emit(EngineStreamEvent::AssistantText(delta(text)));
                }
            }
            "agent_thought_chunk" => {
                if let Some(text) = text_chunk(update) {
                    turn.emit(EngineStreamEvent::Thinking(delta(text)));
                }
            }
            "tool_call" | "tool_call_update" if self.inherited_tools => turn.tool_update(update, session_id),
            _ => {}
        }
    }

    /// A request that ends with the process.
    fn request(&self, method: &'static str, params: Value) -> Promise<Value> {
        Promise::start(or_failed(self.connection().request(method, params), self.failure.promise()))
    }

    async fn start_request(&self, method: &'static str, params: Value, message: &str) -> Res<Value> {
        with_timeout(self.request(method, params), self.adapter.0.initialize_timeout_ms, message).await
    }

    pub fn dispose(self: &Rc<Self>) -> Promise<()> {
        let running = self.disposal.borrow().clone();
        if let Some(running) = running {
            return running;
        }
        let side = self.clone();
        let disposal = Promise::start(async move {
            side.disposed.set(true);
            let fork_id = side.fork_id.borrow().clone();
            if let Some(fork_id) = fork_id.filter(|_| !side.exited.get()) {
                for (method, message) in [("session/close", "OpenCode side close timed out"), ("session/delete", "OpenCode side delete timed out")] {
                    let request = side.connection().request(method, json!({ "sessionId": fork_id }));
                    let _ = with_timeout(request, side.adapter.0.close_timeout_ms, message).await;
                }
            }
            drop(side.child.stdin().end());
            side.adapter.kill(side.child.pid(), Some(500));
            side.adapter.0.side_processes.borrow_mut().retain(|other| !Rc::ptr_eq(other, &side));
            Ok(())
        });
        *self.disposal.borrow_mut() = Some(disposal.clone());
        disposal
    }

    async fn set_config_option(&self, id: &str, value: &str, message: &str) -> Res<Vec<ConfigSelect>> {
        let session_id = self.fork_id.borrow().clone();
        let params = json!({ "sessionId": session_id, "configId": id, "value": value });
        let answer = self.start_request("session/set_config_option", params, message).await?;
        Ok(normalize_config_options(answer.prop("configOptions")))
    }

    /// Greets the process, forks the source session and gives the fork the
    /// Bot's model and effort.
    async fn start(&self, input: &OpenSideInput, workspace: &str, mcp_servers: Vec<Value>, config: &RuntimeConfig) -> Res {
        let check_abort = || input.abort_signal.as_ref().map_or(Ok(()), tb_js::AbortSignal::throw_if_aborted);
        check_abort()?;
        let hello = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "clientInfo": { "name": "tarobot-side", "version": "0.1.0" },
            "clientCapabilities": {},
        });
        let initialized = self.start_request("initialize", hello, "OpenCode side initialize timed out").await?;
        *self.initialized.borrow_mut() = initialized.clone();
        if !session_capability(&initialized, "fork") || !session_capability(&initialized, "delete") {
            bail!("unsupported");
        }

        let params = json!({ "sessionId": input.source_session_id, "cwd": workspace, "mcpServers": mcp_servers });
        let forked = self.start_request("session/fork", params, "OpenCode side fork timed out").await?;
        let fork_id = member(&forked, "sessionId")?.and_then(Value::as_str);
        let Some(fork_id) = fork_id.filter(|id| !id.is_empty() && *id != input.source_session_id) else {
            bail!("OpenCode ACP did not return a distinct side session id");
        };
        *self.fork_id.borrow_mut() = Some(fork_id.to_owned());
        let mut options = normalize_config_options(forked.prop("configOptions"));
        fn set_current(options: &mut [ConfigSelect], id: &str, value: &str) {
            for option in options.iter_mut().filter(|option| option.id == id) {
                option.current_value = Some(value.to_owned());
            }
        }

        let model = config.model.as_deref().filter(|model| !model.is_empty());
        if let Some(model) = model
            && let Some(option) = find_config_option(&options, "model", "model").cloned()
            && option.current_value.as_deref() != Some(model)
        {
            let next = self.set_config_option(&option.id, model, "OpenCode side model config timed out").await?;
            if next.is_empty() {
                after_unconfirmed_model_change(&mut options);
                set_current(&mut options, &option.id, model);
            } else {
                options = next;
            }
        }
        if let Some(effort) = config.effort.as_deref().filter(|effort| !effort.is_empty())
            && let Some(option) = find_config_option(&options, "effort", "thought_level").cloned()
        {
            let target = to_opencode_effort(Some(effort));
            let applied = find_config_option(&options, "model", "model").and_then(|option| option.current_value.as_deref());
            let matches = model.is_none() || applied == model;
            let persistent = target == "persistent";
            let offered = (option.options.is_empty() && !persistent) || option.offers(&target);
            if option.current_value.as_ref() != Some(&target) && (!persistent || matches) && offered {
                let next = self.set_config_option(&option.id, &target, "OpenCode side effort config timed out").await?;
                if next.is_empty() {
                    set_current(&mut options, &option.id, &target);
                } else {
                    options = next;
                }
            }
        }
        if !self.inherited_tools
            && let Some(option) = find_config_option(&options, "mode", "mode")
            && option.offers("plan")
            && option.current_value.as_deref() != Some("plan")
        {
            self.set_config_option(&option.id, "plan", "OpenCode side plan mode timed out").await?;
        }
        check_abort()?;
        if self.disposed.get() || self.exited.get() || self.adapter.0.destroyed.get() {
            bail!("expired");
        }
        Ok(())
    }

    fn check_free(&self) -> Res {
        if self.disposed.get() || self.exited.get() {
            bail!("expired");
        }
        if self.turn.borrow().is_some() {
            bail!("busy");
        }
        Ok(())
    }

    async fn prompt_blocks(&self, input: &SideMessage) -> Res<Vec<Value>> {
        let (images, embedded) = {
            let initialized = self.initialized.borrow();
            (prompt_capability(&initialized, "image"), prompt_capability(&initialized, "embeddedContext"))
        };
        let files = &input.attachments;
        if !images && files.iter().any(|file| file.kind == "image") {
            bail!("attachment_unsupported");
        }
        let native: &[&str] = if embedded { &["image", "text"] } else { &["image"] };
        let body = side_attachment_prompt(&input.text, files, AttachmentMode { paths: true, native });
        let text = match render_private_turn_instructions(input.turn_instructions.as_deref()) {
            Some(private) => format!("{private}\n\n{body}"),
            None => body,
        };
        let mut blocks = vec![json!({ "type": "text", "text": text })];
        for file in files {
            let uri = path_to_file_url(&file.path);
            if file.kind == "image" {
                let data = tb_js::hash::base64(fs::read(&file.path).await?);
                blocks.push(json!({ "type": "image", "mimeType": file.mime, "data": data, "uri": uri }));
            } else if file.kind == "text" && embedded {
                let mime = if file.mime == "application/octet-stream" { "text/plain" } else { &file.mime };
                let text = file.text.as_deref().unwrap_or_default();
                blocks.push(json!({ "type": "resource", "resource": { "uri": uri, "mimeType": mime, "text": text } }));
            }
        }
        Ok(blocks)
    }

    async fn send(self: Rc<Self>, session_id: String, input: SideMessage) -> Res<AdapterResponse> {
        self.check_free()?;
        input.abort_signal.throw_if_aborted()?;
        let blocks = self.prompt_blocks(&input).await?;

        // ACP notifications identify the fork, not the individual prompt.
        // Leave the receiver empty until a cancelled prompt has terminated.
        let previous = self.draining.borrow().clone();
        if let Some(previous) = previous {
            let grace_ms = self.adapter.0.cancel_grace_ms;
            let ended = || Promise::start(async move { with_timeout(previous, grace_ms, "busy").await });
            race_abort(ended, &input.abort_signal, || ()).await?;
        }
        input.abort_signal.throw_if_aborted()?;
        self.check_free()?;
        let turn = Rc::new(SideTurn { text: RefCell::default(), emit: input.on_engine_event.clone(), events: Tail::default(), tools: RefCell::default() });
        *self.turn.borrow_mut() = Some(turn.clone());
        let aborted = Deferred::<Value>::new();
        let listener = input.abort_signal.on_abort({
            let (side, session_id, aborted) = (self.clone(), session_id.clone(), aborted.clone());
            move |_| {
                drop(side.connection().notify("session/cancel", json!({ "sessionId": session_id })));
                aborted.reject(JsError::new("cancelled"));
            }
        });

        let prompt = self.request("session/prompt", json!({ "sessionId": session_id, "prompt": blocks }));
        let answered = async {
            let answer = or_failed(prompt.clone(), aborted.promise()).await?;
            let _ = turn.events.current().await;
            if input.abort_signal.is_aborted() {
                bail!("cancelled");
            }
            let usage = extract_tool_usage(member(&answer, "usage")?);
            let text = turn.text.borrow().clone();
            (input.on_engine_event)(result_event(text.clone(), session_id.clone())).await?;
            let text = turn.text.borrow().clone();
            Ok(AdapterResponse { text, session_id: Some(session_id.clone()), usage, ..AdapterResponse::default() })
        };
        let result = answered.await;
        drop(listener);
        self.turn.borrow_mut().take_if(|current| Rc::ptr_eq(current, &turn));
        if input.abort_signal.is_aborted() && !self.disposed.get() {
            let draining = Promise::start(async move {
                let _ = prompt.await;
                Ok(())
            });
            *self.draining.borrow_mut() = Some(draining.clone());
            let side = self.clone();
            spawn(async move {
                let _ = draining.await;
                *side.draining.borrow_mut() = None;
            });
        }
        result
    }
}

impl OpenCodeAcpAdapter {
    pub(super) async fn open_side(self, input: OpenSideInput) -> Res<Rc<SideProcess>> {
        let check = |adapter: &Self| -> Res {
            if adapter.0.destroyed.get() {
                bail!("expired");
            }
            input.abort_signal.as_ref().map_or(Ok(()), tb_js::AbortSignal::throw_if_aborted)
        };
        if self.0.destroyed.get() {
            bail!("expired");
        }
        if is_logical_session(&input.source_session_id) {
            bail!("no_main_session");
        }
        check(&self)?;

        let config = self.load_runtime_config(None, None).await?;
        let workspace = self.workspace(input.workspace_override.as_deref());
        check(&self)?;
        let permission = if input.inherit_tools { Permission::Mode(config.approval_mode) } else { Permission::ReadOnly };
        let env = self.build_spawn_env(permission, &workspace, &[]);
        let mcp_servers = if input.inherit_tools { self.resolve_mcp_servers(&env) } else { Vec::new() };
        let child = self.spawn_acp(&workspace, env, "OpenCode ACP side process failed to expose stdio")?;

        let side = Rc::new(SideProcess {
            adapter: self.clone(),
            child,
            connection: OnceCell::new(),
            initialized: RefCell::new(Value::Null),
            inherited_tools: input.inherit_tools,
            exited: Cell::new(false),
            disposed: Cell::new(false),
            fork_id: RefCell::default(),
            turn: RefCell::default(),
            draining: RefCell::default(),
            failure: Deferred::new(),
            disposal: RefCell::default(),
        });
        side.connect(input.inherit_tools && config.approval_mode == ApprovalMode::Bypass);
        self.0.side_processes.borrow_mut().push(side.clone());

        let listener = input.abort_signal.as_ref().map(|signal| {
            let failure = side.failure.clone();
            signal.on_abort(move |_| {
                failure.reject(turn_cancelled(STOPPED_BY_USER));
            })
        });
        let started = side.start(&input, &workspace, mcp_servers, &config).await;
        let result = match started {
            Ok(()) => Ok(side),
            Err(error) => {
                let _ = side.dispose().await;
                Err(if is_missing_session_error(&error) { JsError::new("no_main_session") } else { error })
            }
        };
        drop(listener);
        result
    }
}

impl SideProcess {
    /// `allow`: tools may run without anybody being asked; otherwise every
    /// request is refused.
    fn connect(self: &Rc<Self>, allow: bool) {
        let fail = || {
            let failure = self.failure.clone();
            move |error: &JsError| {
                failure.reject(error.clone());
            }
        };
        let receiver = self.clone();
        let connection = AcpClient::default()
            .on_session_update(move |notification| {
                receiver.receive(&notification);
                Ok(())
            })
            .on_request_permission(move |request| async move {
                let selected = if allow {
                    option_of_kind(&request, &["allow_always"]).or_else(|| option_of_kind(&request, &["allow_once"]))
                } else {
                    option_of_kind(&request, &["reject_once", "reject_always"])
                };
                Ok(match selected {
                    Some(id) => json!({ "outcome": { "outcome": "selected", "optionId": id } }),
                    None => json!({ "outcome": { "outcome": "cancelled" } }),
                })
            })
            .on_create_elicitation(async |_| Ok(json!({ "action": "decline" })))
            .connect(self.child.stdout(), self.child.stdin(), stream_options(|| (), fail()));
        let _ = self.connection.set(connection);

        self.child.stderr().resume();
        self.child.stdin().on_error(fail());
        let side = Rc::downgrade(self);
        self.child.on_error(move |error| {
            if let Some(side) = side.upgrade() {
                side.exited.set(true);
                side.failure.reject(error.clone());
            }
        });
        let side = Rc::downgrade(self);
        self.child.on_exit(move |_| {
            if let Some(side) = side.upgrade() {
                side.exited.set(true);
                side.failure.reject(JsError::new("OpenCode side process exited"));
            }
        });
    }
}
