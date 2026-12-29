//! `src/gateway/transport.ts`: the Bot's connection to its Hub, with a durable
//! outbox for everything that must arrive exactly once.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::{Rc, Weak};
use std::time::Duration;

use serde::Serialize;
use tb_js::json::ValueExt;
use tb_js::promise::{Chain, LocalFuture};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, bail, fs, hash, json, obj, path, re, schema, spawn, time, z};
use tb_protocol::fragments_node::{FrameWriter, node_frame_reader};
use tb_protocol::{
    agent_bus, bot_message_delivery, context_usage, conversation_history, conversation_title, engine_quota, engine_tasks, fragments, group_discussion,
    group_handoff, group_members, group_schedules, group_workspaces, index as protocol, infinite_canvas, instance, isolated_answer, model, native_input,
    pi_session, plugin_agent, prompt_queue, run, speed, steering_outcome, teamwork_progress, teamwork_stop, teamwork_turn, voice_settings, widget_settings,
    workbench, workbench_design,
};
use tb_state::json_store::JsonStore;

use crate::socket::{Socket, SocketEvent, SocketOptions};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(10_000);
const READY_TIMEOUT: Duration = Duration::from_millis(15_000);
const HEARTBEAT: Duration = Duration::from_millis(30_000);
const MAX_JOURNAL_BATCH: usize = 64;
const ENGINE_QUOTA_ACCOUNT_MATCH_CAPABILITY: &str = "engines.quota.account-match.v1";

schema! {
    fn request_schema() = z::object([
        ("v", z::literal(1)),
        ("type", z::literal("instance.request")),
        ("id", protocol::id_schema()),
        ("method", z::string()),
        ("params", z::json()),
    ]);
}
schema! {
    fn journal_schema() = z::object([("requests", z::array(request_schema()))]);
}
schema! {
    fn gateway_delivery_message_schema() = protocol::message_schema().extend([
        ("teamworkTurn", teamwork_turn::teamwork_turn_schema().optional()),
        ("teamworkBackground", z::literal(true).optional()),
        ("teamworkHandoff", z::literal(true).optional()),
        ("teamworkScoped", z::literal(true).optional()),
        ("groupSchedule", group_schedules::group_schedule_turn_schema().optional()),
    ]);
}
schema! {
    fn inbound_schema() = z::tagged("type", [
        z::object([
            ("v", z::literal(1)),
            ("type", z::literal("instance.ready")),
            ("capabilities", z::array(z::string()).optional()),
            ("quotaProofKey", z::string().regex("^[a-f0-9]{64}$", "").optional()),
        ]),
        z::object([("v", z::literal(1)), ("type", z::literal("instance.queue")), ("conversationId", protocol::id_schema())]),
        z::object([
            ("v", z::literal(1)),
            ("type", z::literal("instance.result")),
            ("id", protocol::id_schema()),
            ("result", z::json().optional()),
            ("error", z::string().optional()),
        ]),
        z::object([
            ("v", z::literal(1)),
            ("type", z::literal("instance.message")),
            ("workbench", workbench::workbench_context_schema().optional()),
            ("workbenchContextOmitted", workbench::workbench_context_omitted_schema().optional()),
            ("message", gateway_delivery_message_schema()),
            ("conversation", protocol::conversation_schema()),
            ("ticketNotice", z::boolean().optional()),
            ("agentBus", agent_bus::agent_bus_dispatch_schema().optional()),
            ("groupDiscussion", group_discussion::group_discussion_dispatch_schema().optional()),
            ("groupSession", group_members::group_local_session_dispatch_schema().optional()),
            ("canvasConnected", z::literal(true).optional()),
            ("connectedPlugins", z::array(plugin_agent::plugin_agent_turn_summary_schema()).max(8).optional()),
        ]),
        z::object([
            ("v", z::literal(1)),
            ("type", z::literal("instance.call")),
            ("id", protocol::id_schema()),
            ("method", z::string()),
            ("params", z::json()),
            ("timeoutMs", z::number().int().positive().optional()),
        ]),
        z::object([("v", z::literal(1)), ("type", z::literal("pong"))]),
    ]);
}
schema! {
    fn queued_schema() = z::object([
        ("message", gateway_delivery_message_schema()),
        ("conversation", protocol::conversation_schema()),
        ("workbench", workbench::workbench_context_schema().optional()),
        ("workbenchContextOmitted", workbench::workbench_context_omitted_schema().optional()),
        ("ticketNotice", z::boolean().optional()),
        ("groupSession", group_members::group_local_session_dispatch_schema().optional()),
        ("canvasConnected", z::literal(true).optional()),
        ("connectedPlugins", z::array(plugin_agent::plugin_agent_turn_summary_schema()).max(8).optional()),
    ]).nullable();
}
schema! {
    fn config_metadata_schema() = z::object([
        ("engine", z::string().max(64).optional()),
        ("model", z::string().max(512).optional()),
        ("effort", z::string().max(32).optional()),
        ("workspacePath", z::string().max(4096).optional()),
    ]).refine(|value| {
        matches!(value.str_prop("engine"), Some("pi" | "omp" | "opencode" | "deepseek"))
            || value.str_prop("model").is_none_or(|model| tb_js::string::len16(model) <= 128)
    });
}

/// A JSON result. Shared, because history pages can be large.
pub type Json = Rc<Value>;

/// One input handed to the Bot, from a push or from the queue.
#[derive(Clone, Default)]
pub struct Delivery {
    pub message: Value,
    pub conversation: Value,
    pub agent_bus: Option<Value>,
    pub group_discussion: Option<Value>,
    pub workbench: Option<Value>,
    pub workbench_context_omitted: Option<Value>,
    pub ticket_notice: Option<bool>,
    pub group_session: Option<Value>,
    pub canvas_connected: bool,
    pub group_task_stopped: Option<bool>,
    pub connected_plugins: Option<Value>,
}

impl Delivery {
    fn read(frame: &Value) -> Self {
        let own = |key: &str| frame.get(key).cloned();
        Self {
            message: own("message").unwrap_or_default(),
            conversation: own("conversation").unwrap_or_default(),
            agent_bus: own("agentBus"),
            group_discussion: own("groupDiscussion"),
            workbench: own("workbench"),
            workbench_context_omitted: own("workbenchContextOmitted"),
            ticket_notice: frame.get("ticketNotice").and_then(Value::as_bool),
            group_session: own("groupSession"),
            canvas_connected: frame.get("canvasConnected").is_some(),
            group_task_stopped: None,
            connected_plugins: own("connectedPlugins"),
        }
    }
}

/// Resolves its barrier entry when called or dropped, whichever comes first.
pub struct Release(Option<Box<dyn FnOnce()>>);

impl Release {
    pub fn new(release: impl FnOnce() + 'static) -> Self {
        Self(Some(Box::new(release)))
    }
}

impl Drop for Release {
    fn drop(&mut self) {
        if let Some(release) = self.0.take() {
            release();
        }
    }
}

/// Work that others have to wait for, in the order it began.
#[derive(Clone, Default)]
struct Barrier(Rc<RefCell<(u64, Vec<(u64, Deferred<()>)>)>>);

impl Barrier {
    fn begin(&self) -> Release {
        let done = Deferred::new();
        let id = {
            let mut state = self.0.borrow_mut();
            state.0 += 1;
            let id = state.0;
            state.1.push((id, done.clone()));
            id
        };
        let state = self.0.clone();
        Release::new(move || {
            state.borrow_mut().1.retain(|(entry, _)| *entry != id);
            done.resolve(());
        })
    }

    fn is_empty(&self) -> bool {
        self.0.borrow().1.is_empty()
    }

    fn promises(&self) -> Vec<Promise<()>> {
        self.0.borrow().1.iter().map(|(_, done)| done.promise()).collect()
    }
}

/// What a Hub call may still do: settings changes stop at the Hub's deadline
/// unless their write has already begun.
#[derive(Clone, Default)]
pub struct GatewayCallMeta {
    pub signal: Option<AbortSignal>,
    pub deadline_at: Option<i64>,
    pub on_commit_start: Option<Rc<dyn Fn() -> Release>>,
}

fn throw_if_call_aborted(signal: Option<&AbortSignal>, deadline_at: Option<i64>) -> Res {
    if let Some(signal) = signal.filter(|signal| signal.is_aborted()) {
        return Err(signal.reason().unwrap_or_else(|| JsError::new("gateway_call_timeout")));
    }
    if deadline_at.is_some_and(|deadline| time::now_ms() >= deadline) {
        bail!("gateway_call_timeout");
    }
    Ok(())
}

async fn race_call_abort<T>(work: impl Future<Output = Res<T>>, signal: Option<&AbortSignal>, deadline_at: Option<i64>) -> Res<T> {
    throw_if_call_aborted(signal, deadline_at)?;
    let deadline = async {
        match deadline_at {
            Some(deadline) => tokio::time::sleep(Duration::from_millis(u64::try_from(deadline - time::now_ms()).unwrap_or(0))).await,
            None => std::future::pending().await,
        }
    };
    let aborted = async {
        match signal {
            Some(signal) => signal.cancelled().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        result = work => result,
        reason = aborted => Err(reason),
        () = deadline => Err(JsError::new("gateway_call_timeout")),
    }
}

#[derive(Clone)]
pub struct GatewayTransportOptions {
    pub url: String,
    pub bot_id: String,
    pub secret: String,
    pub state_dir: String,
    pub engine: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub engine_quota_account_match: bool,
    pub external_route_alert_unconfigured: bool,
    /// `process.env.TAROBOT_HOST_DIR` is set: the Host's voice and widget settings apply.
    pub host_bound: bool,
    pub on_warning: Option<Rc<dyn Fn(&str)>>,
}

/// A journalled `instance.request`.
#[derive(Serialize)]
#[serde(transparent)]
struct Request {
    #[serde(skip)]
    id: String,
    #[serde(skip)]
    method: String,
    value: Value,
}

impl Request {
    fn read(value: Value) -> Rc<Self> {
        Rc::new(Self { id: value.str_prop("id").unwrap_or_default().to_owned(), method: value.str_prop("method").unwrap_or_default().to_owned(), value })
    }
}

type Journal = Vec<Rc<Request>>;
type Apply = Box<dyn FnOnce(&mut Journal) -> Res>;

struct JournalUpdate {
    apply: Apply,
    done: Deferred<()>,
}

/// The durable outbox as it is stored.
#[derive(Serialize)]
struct Outbox {
    requests: Vec<Rc<Request>>,
}

/// One attachment to the Hub.
struct Connection {
    socket: Socket,
    writer: FrameWriter,
    reader: RefCell<fragments::FrameReader>,
    awaiting_pong: Cell<bool>,
    /// Requests this connection has sent from the journal; `None` before the
    /// Hub has said it is ready.
    replayed: RefCell<Option<HashSet<String>>>,
}

struct GroupTaskHandoff {
    conversation_id: String,
    message_id: String,
    stopped: Cell<bool>,
}

type OnMessage = Rc<dyn Fn(Delivery) -> LocalFuture<'static, Res>>;
type OnQueue = Rc<dyn Fn(&str)>;
type OnCall = Rc<dyn Fn(String, Value, GatewayCallMeta) -> LocalFuture<'static, Res<Value>>>;
type OnBoot = Rc<dyn Fn() -> LocalFuture<'static, Res>>;

/// A timer that ends when it is replaced, cleared or dropped.
#[derive(Default)]
struct Timer(RefCell<Option<tokio::task::JoinHandle<()>>>);

impl Timer {
    fn set(&self, work: impl Future<Output = ()> + 'static) {
        self.clear();
        *self.0.borrow_mut() = Some(tokio::task::spawn_local(work));
    }

    fn clear(&self) {
        if let Some(timer) = self.0.borrow_mut().take() {
            timer.abort();
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.clear();
    }
}

struct Inner {
    options: GatewayTransportOptions,
    ws: RefCell<Option<Rc<Connection>>>,
    stopped: Cell<bool>,
    ready: Cell<bool>,
    attempt: Cell<u32>,
    fragments: Cell<bool>,
    capabilities: RefCell<Rc<[String]>>,
    quota_proof_key: RefCell<Option<Rc<[u8]>>>,
    /// Set by the service before connecting, once the engine adapter is known:
    /// whether this Bot's engine can write a chat title. `None` sends neither
    /// report.
    title_summary: Cell<Option<bool>>,
    pending_group_task_handoffs: RefCell<Vec<Rc<GroupTaskHandoff>>>,
    retiring_unsupported: RefCell<HashSet<String>>,
    replay: RefCell<Promise<()>>,
    boot: RefCell<Option<Promise<()>>>,
    boot_started: Cell<bool>,
    boot_pending: Cell<bool>,
    reconnect: Timer,
    heartbeat: Timer,
    ready_timeout: Timer,
    journal: RefCell<Journal>,
    journal_updates: RefCell<Vec<JournalUpdate>>,
    disk_writing: Cell<bool>,
    disk_tail: Chain,
    state: JsonStore<Outbox>,
    status: RefCell<Value>,
    status_tail: Chain,
    pending: RefCell<HashMap<String, Deferred<Json>>>,
    transient: RefCell<HashSet<String>>,
    pending_dispatch_handoffs: Barrier,
    pending_settings_commits: Barrier,
    pull_result_handoffs: RefCell<HashMap<String, Release>>,
    receiving: Cell<usize>,
    delivery_recovery_attempt: Cell<u32>,
    ready_at: Cell<i64>,
    partial_frame: Cell<bool>,
    on_message: RefCell<Option<OnMessage>>,
    on_queue: RefCell<Option<OnQueue>>,
    on_call: RefCell<Option<OnCall>>,
    on_boot: RefCell<Option<OnBoot>>,
}

#[derive(Clone)]
pub struct GatewayTransport(Rc<Inner>);

/// `persisted` resolves once the request is in the durable outbox, `response`
/// with the Hub's answer.
pub struct Enqueued {
    pub persisted: Promise<()>,
    pub response: Promise<Json>,
}

/// Counts up now and down when dropped.
struct Counted(Rc<Inner>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.receiving.set(self.0.receiving.get() - 1);
    }
}

/// Runs cleanup on every way out of a scope, like `finally`.
struct Finally<F: FnMut()>(F);

impl<F: FnMut()> Drop for Finally<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

impl GatewayTransport {
    pub fn new(options: GatewayTransportOptions) -> Res<Self> {
        // The address the Hub gives its workers; `isLoopback` accepts no host name.
        let valid = re!(r"^ws://(?:127(?:\.[0-9]{1,3}){3}|\[::1\])(?::[0-9]{1,5})?/instance$", "i").test(&options.url);
        if !valid {
            bail!("Gateway requires a loopback ws:// address ending in /instance");
        }
        let state = JsonStore::new(path::join(&[&options.state_dir, "gateway-outbox.json"]), |value| {
            let mut saved = journal_schema().parse(&value)?;
            let requests = saved.get_mut("requests").map(Value::take).and_then(|requests| match requests {
                Value::Array(requests) => Some(requests),
                _ => None,
            });
            Ok(Outbox { requests: requests.unwrap_or_default().into_iter().map(Request::read).collect() })
        });
        let status = obj! {
            "engine": options.engine.clone().unwrap_or_default(),
            "model": options.model.clone().unwrap_or_default(),
            "effort": options.effort.clone().unwrap_or_default(),
        };
        Ok(Self(Rc::new(Inner {
            options,
            ws: RefCell::new(None),
            stopped: Cell::new(false),
            ready: Cell::new(false),
            attempt: Cell::new(0),
            fragments: Cell::new(false),
            capabilities: RefCell::new(Rc::from([])),
            quota_proof_key: RefCell::new(None),
            title_summary: Cell::new(None),
            pending_group_task_handoffs: RefCell::default(),
            retiring_unsupported: RefCell::default(),
            replay: RefCell::new(Promise::resolved(())),
            boot: RefCell::new(None),
            boot_started: Cell::new(false),
            boot_pending: Cell::new(false),
            reconnect: Timer::default(),
            heartbeat: Timer::default(),
            ready_timeout: Timer::default(),
            journal: RefCell::default(),
            journal_updates: RefCell::default(),
            disk_writing: Cell::new(false),
            disk_tail: Chain::new(),
            state,
            status: RefCell::new(status),
            status_tail: Chain::new(),
            pending: RefCell::default(),
            transient: RefCell::default(),
            pending_dispatch_handoffs: Barrier::default(),
            pending_settings_commits: Barrier::default(),
            pull_result_handoffs: RefCell::default(),
            receiving: Cell::new(0),
            delivery_recovery_attempt: Cell::new(0),
            ready_at: Cell::new(0),
            partial_frame: Cell::new(false),
            on_message: RefCell::new(None),
            on_queue: RefCell::new(None),
            on_call: RefCell::new(None),
            on_boot: RefCell::new(None),
        })))
    }

    pub fn on_message(&self, handler: impl Fn(Delivery) -> LocalFuture<'static, Res> + 'static) {
        *self.0.on_message.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn on_queue(&self, handler: impl Fn(&str) + 'static) {
        *self.0.on_queue.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn on_call(&self, handler: impl Fn(String, Value, GatewayCallMeta) -> LocalFuture<'static, Res<Value>> + 'static) {
        *self.0.on_call.borrow_mut() = Some(Rc::new(handler));
    }

    /// Once per process attachment, after old publications and before new input.
    pub fn on_boot(&self, handler: impl Fn() -> LocalFuture<'static, Res> + 'static) {
        *self.0.on_boot.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn capabilities(&self) -> Rc<[String]> {
        self.0.capabilities.borrow().clone()
    }

    pub fn supports(&self, capability: &str) -> bool {
        self.0.capabilities.borrow().iter().any(|value| value == capability)
    }

    /// Reported at the next hello.
    pub fn set_title_summary(&self, can_write: bool) {
        self.0.title_summary.set(Some(can_write));
    }

    pub fn quota_proof_key(&self) -> Option<Rc<[u8]>> {
        self.0.quota_proof_key.borrow().clone()
    }

    pub fn options(&self) -> &GatewayTransportOptions {
        &self.0.options
    }

    /// A transient socket disconnect keeps requests pending for replay; an
    /// explicit worker stop must not start new durable recovery work.
    pub fn throw_if_stopped(&self) -> Res {
        if self.0.stopped.get() {
            bail!("gateway_stopped");
        }
        Ok(())
    }

    /// Includes admission/approval and publication persistence before runtime
    /// activeRuns is populated, so an idle drain cannot cut off accepted work.
    pub fn is_busy(&self) -> bool {
        self.0.receiving.get() > 0
            || !self.0.pending.borrow().is_empty()
            || !self.0.journal.borrow().is_empty()
            || self.0.boot_pending.get()
            || self.0.partial_frame.get()
    }

    pub fn http_url(&self) -> String {
        let url = &self.0.options.url;
        let host = url.strip_prefix("ws:").unwrap_or(url);
        format!("http:{}", host.strip_suffix("/instance").unwrap_or(host))
    }

    pub fn auth_header(&self) -> String {
        format!("Instance {}:{}", self.0.options.bot_id, self.0.options.secret)
    }

    fn warn(&self, code: &str) {
        if let Some(warning) = self.0.options.on_warning.clone() {
            warning(code);
        }
    }

    pub async fn connect(&self) -> Res {
        if !self.0.boot_started.get() {
            self.0.boot_pending.set(true);
        }
        let saved = self.0.state.read(Outbox { requests: Vec::new() }).await?;
        *self.0.journal.borrow_mut() = saved.requests;
        self.0.stopped.set(false);
        self.open();
        Ok(())
    }

    fn weak(&self) -> Weak<Inner> {
        Rc::downgrade(&self.0)
    }

    fn is_current(&self, connection: &Rc<Connection>) -> bool {
        self.0.ws.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, connection))
    }

    /// The connection is still the one in use and can carry frames.
    fn is_live(&self, connection: &Rc<Connection>) -> bool {
        !self.0.stopped.get() && self.is_current(connection) && connection.socket.is_open()
    }

    fn open(&self) {
        if self.0.stopped.get() {
            return;
        }
        let transport = self.weak();
        let options = SocketOptions { max_payload: protocol::MAX_FRAME_BYTES, handshake_timeout: HANDSHAKE_TIMEOUT };
        // The socket's events need the connection that will own the socket.
        let connection = Rc::new_cyclic(|connection: &Weak<Connection>| {
            let connection = connection.clone();
            let socket = Socket::open(&self.0.options.url, options, move |_, event| {
                if let (Some(inner), Some(connection)) = (transport.upgrade(), connection.upgrade()) {
                    GatewayTransport(inner).socket_event(&connection, event);
                }
            });
            let writer = FrameWriter::new(Rc::new(socket.clone()));
            Connection { socket, writer, reader: RefCell::new(node_frame_reader()), awaiting_pong: Cell::new(false), replayed: RefCell::new(None) }
        });
        *self.0.ws.borrow_mut() = Some(connection);
    }

    fn socket_event(&self, connection: &Rc<Connection>, event: SocketEvent) {
        match event {
            SocketEvent::Pong => connection.awaiting_pong.set(false),
            SocketEvent::Error(_) => self.warn("gateway_connection_failed"),
            SocketEvent::Open => self.opened(connection),
            SocketEvent::Message(text) => self.frame(connection, &text),
            SocketEvent::Close => self.closed(connection),
        }
    }

    fn opened(&self, connection: &Rc<Connection>) {
        if !self.is_current(connection) || self.0.stopped.get() {
            connection.socket.terminate();
            return;
        }
        let (transport, waiting) = (self.weak(), connection.clone());
        self.0.ready_timeout.set(async move {
            tokio::time::sleep(READY_TIMEOUT).await;
            let Some(transport) = transport.upgrade().map(GatewayTransport) else { return };
            if transport.is_current(&waiting) && !transport.0.ready.get() && !transport.0.stopped.get() {
                transport.warn("gateway_ready_timeout");
                waiting.socket.terminate();
            }
        });
        // Protocol pongs do not wait for metadata reads, database writes or a
        // model turn. A silent socket must recover without timing out the task.
        let (transport, beating) = (self.weak(), connection.clone());
        self.0.heartbeat.set(async move {
            loop {
                tokio::time::sleep(HEARTBEAT).await;
                let Some(transport) = transport.upgrade().map(GatewayTransport) else { return };
                if !transport.is_current(&beating) || transport.0.stopped.get() || !transport.0.ready.get() {
                    continue;
                }
                if beating.awaiting_pong.replace(true) {
                    transport.warn("gateway_heartbeat_timeout");
                    beating.socket.terminate();
                    continue;
                }
                let (ping, socket) = (beating.socket.ping(), beating.socket.clone());
                spawn(async move {
                    if ping.await.is_err() {
                        socket.terminate();
                    }
                });
                drop(transport.refresh_status());
            }
        });
        let (transport, connection) = (self.clone(), connection.clone());
        drop(self.0.status_tail.push(async move {
            transport.read_status().await;
            // Standalone/manual workers without a Host binding still use their own
            // environment; do not claim that the Host's voice settings apply.
            if transport.is_current(&connection) && !transport.0.stopped.get() {
                transport.send(&transport.hello());
            }
            Ok(())
        }));
    }

    fn hello(&self) -> Value {
        let options = &self.0.options;
        let status = self.0.status.borrow().clone();
        let started_as = options.engine.as_deref().unwrap_or_default();
        let engine = status.str_prop("engine").unwrap_or_default();
        let mut capabilities: Vec<&str> = vec![
            instance::DEFERRED_DELIVERY_CAPABILITY,
            "goal.stop.v1",
            group_workspaces::GROUP_WORKSPACES_CAPABILITY,
            teamwork_stop::TEAMWORK_STOP_CAPABILITY,
            teamwork_progress::TEAMWORK_INPUT_STATUS_CAPABILITY,
            model::MODEL_REFRESH_CAPABILITY,
        ];
        if started_as == "opencode" {
            capabilities.push(model::OPENCODE_MODEL_PROBE_CAPABILITY);
        }
        if started_as == "deepseek" {
            capabilities.extend([model::DEEPSEEK_SETTINGS_CAPABILITY, model::DEEPSEEK_SHORT_PREPARE_CAPABILITY, prompt_queue::QUEUE_STEER_CAPABILITY]);
        }
        capabilities.extend([infinite_canvas::CANVAS_AGENT_HOST_CAPABILITY, plugin_agent::PLUGIN_AGENT_HOST_CAPABILITY]);
        if started_as == "codex" {
            capabilities.push(model::CODEX_PICKER_CATALOG_CAPABILITY);
        }
        capabilities.push(protocol::AUDIO_RECORDING_CAPABILITY);
        if started_as == "claude" {
            capabilities.push(isolated_answer::ISOLATED_ANSWER_CAPABILITY);
        }
        if let Some(can_write) = self.0.title_summary.get() {
            capabilities.push(if can_write { conversation_title::TITLE_SUMMARY_CAPABILITY } else { conversation_title::TITLE_SUMMARY_UNSUPPORTED_CAPABILITY });
        }
        if options.external_route_alert_unconfigured {
            capabilities.push(instance::EXTERNAL_ROUTE_ALERT_UNCONFIGURED);
        }
        capabilities.push(engine_quota::ENGINE_QUOTA_CAPABILITY);
        if options.engine_quota_account_match {
            capabilities.push(ENGINE_QUOTA_ACCOUNT_MATCH_CAPABILITY);
        }
        capabilities.extend([context_usage::CONTEXT_USAGE_CAPABILITY, conversation_history::CONVERSATION_HISTORY_CAPABILITY]);
        match engine {
            "claude" => capabilities.extend([conversation_history::CLAUDE_HISTORY_PREVIEW, conversation_history::BOUND_HISTORY_PREVIEW]),
            "codex" => capabilities.push(conversation_history::BOUND_HISTORY_PREVIEW),
            _ => {}
        }
        capabilities.push(speed::SPEED_SETTINGS_CAPABILITY);
        if engine == "pi" {
            capabilities.push(pi_session::PI_SESSION_CAPABILITY);
        }
        if engine == "claude" {
            capabilities.extend([native_input::NATIVE_INPUT_CAPABILITY, native_input::NATIVE_REVIEW_INPUT_CAPABILITY]);
        }
        if options.host_bound {
            capabilities.extend([voice_settings::VOICE_POLICY_CAPABILITY, widget_settings::WIDGET_POLICY_CAPABILITY]);
        }
        capabilities.extend([
            fragments::FRAGMENT_CAPABILITY,
            workbench_design::WORKBENCH_DESIGN_OPEN_CAPABILITY,
            tb_protocol::steering_outcome::STEERING_WORKBENCH_CAPABILITY,
            "conversations.tasks.v1",
            engine_tasks::ENGINE_TASK_DETAILS_CAPABILITY,
            "bot-messages.v1",
        ]);
        if bot_message_delivery::supports_bot_message_steer_engine(engine) {
            capabilities.push(bot_message_delivery::BOT_MESSAGE_STEER_CAPABILITY);
        }
        capabilities.extend([
            agent_bus::AGENT_BUS_WORKER_CAPABILITY,
            agent_bus::AGENT_BUS_LEGACY_WORKER_CAPABILITY,
            group_discussion::GROUP_DISCUSSION_WORKER_CAPABILITY,
            group_discussion::GROUP_DISCUSSION_REMOTE_WORKER_CAPABILITY,
            group_handoff::GROUP_HANDOFFS_CAPABILITY,
            group_handoff::GROUP_PROJECT_TASKS_CAPABILITY,
            group_handoff::GROUP_ROOM_MEMBER_IDENTITY_CAPABILITY,
        ]);
        if prompt_queue::PROMPT_QUEUE_ENGINES.contains(&engine) {
            capabilities.push(prompt_queue::PROMPT_QUEUE_CAPABILITY);
            if self.0.on_queue.borrow().is_some() {
                capabilities.push(prompt_queue::PROMPT_QUEUE_PULL_CAPABILITY);
            }
        }
        let status = status.as_object().cloned().unwrap_or_default();
        obj! {
            "v": 1, "type": "instance.hello", "capabilities": capabilities,
            "botId": options.bot_id.as_str(), "secret": options.secret.as_str(), ..status
        }
    }

    fn frame(&self, connection: &Rc<Connection>, text: &str) {
        if !self.is_current(connection) || self.0.stopped.get() {
            return;
        }
        let read = connection.reader.borrow_mut().read(text);
        let value = match read {
            Ok(value) => {
                self.0.partial_frame.set(connection.reader.borrow().has_pending_transfer());
                value
            }
            Err(_) => {
                self.warn("gateway_receive_failed");
                connection.socket.terminate();
                return;
            }
        };
        let Some(value) = value else { return };
        self.0.receiving.set(self.0.receiving.get() + 1);
        let (transport, connection, counted) = (self.clone(), connection.clone(), Counted(self.0.clone()));
        spawn(async move {
            let _counted = counted;
            if transport.receive(value, &connection).await.is_err() {
                transport.warn("gateway_receive_failed");
                connection.socket.terminate();
            }
        });
    }

    fn closed(&self, connection: &Rc<Connection>) {
        connection.reader.borrow_mut().clear();
        if !self.is_current(connection) {
            return;
        }
        self.0.partial_frame.set(false);
        let transient: Vec<String> = self.0.transient.borrow_mut().drain().collect();
        for id in transient {
            self.settle(&id, Err(JsError::new("gateway_disconnected")));
        }
        let releases: Vec<Release> = self.0.pull_result_handoffs.borrow_mut().drain().map(|(_, release)| release).collect();
        drop(releases);
        // A hello followed immediately by Hub-side dispatch failure is not a
        // recovered connection. Retain backoff across these rapid attachments.
        if self.0.ready.get() && self.0.delivery_recovery_attempt.get() == 0 && time::now_ms() - self.0.ready_at.get() >= 30_000 {
            self.0.attempt.set(0);
        }
        self.0.ready.set(false);
        *self.0.quota_proof_key.borrow_mut() = None;
        self.0.heartbeat.clear();
        self.0.ready_timeout.clear();
        if !self.0.stopped.get() {
            let attempt = self.0.attempt.get();
            self.0.attempt.set(attempt + 1);
            let delay = 15_000.min(250 * (1_u64 << attempt.min(6)));
            let transport = self.weak();
            self.0.reconnect.set(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                if let Some(transport) = transport.upgrade().map(GatewayTransport) {
                    transport.open();
                }
            });
        }
    }

    /// Settles a waiting request and forgets it.
    fn settle(&self, id: &str, result: Res<Json>) {
        let pending = self.0.pending.borrow_mut().remove(id);
        if let Some(pending) = pending {
            pending.settle(result);
        }
    }

    fn send(&self, value: &Value) {
        let Some(connection) = self.0.ws.borrow().clone() else { return };
        if connection.socket.is_open() {
            let written = connection.writer.write(value, self.0.fragments.get());
            spawn(async move {
                if written.await.is_err() {
                    connection.socket.terminate();
                }
            });
        }
    }

    /// A disconnected Hub already invalidates its live dispatches. Never
    /// persist or replay this notification to another connection.
    pub(crate) fn revoke_goal_context(&self, pursuit: &str) {
        self.send(&json!({ "v": 1, "type": "instance.request", "id": hash::uuid(), "method": "botMessage.goalEnded", "params": pursuit }));
    }

    /// Whether the status that remains is older than it should be.
    async fn read_status(&self) -> bool {
        let commits = &self.0.pending_settings_commits;
        let reading = async {
            while !commits.is_empty() {
                for commit in commits.promises() {
                    commit.await?;
                }
            }
            let file = path::join(&[&self.0.options.state_dir, "config.json"]);
            if fs::stat(&file).await?.size > 256 * 1024 {
                return Ok(None);
            }
            let config = config_metadata_schema().parse(&json::parse(&fs::read_text(&file).await?)?)?;
            let workspace = config.str_prop("workspacePath").map(tb_js::string::trim).filter(|path| !path.is_empty());
            let workspace_path = match workspace {
                Some(workspace) => path::resolve(&[workspace]),
                None => path::resolve(&[&path::join(&[&self.0.options.state_dir, "workspace"])]),
            };
            let engine = config.str_prop("engine").map(str::to_owned).or_else(|| self.0.options.engine.clone()).unwrap_or_default();
            let status = obj! {
                "engine": engine,
                "model": config.str_prop("model").unwrap_or_default(),
                "effort": config.str_prop("effort").unwrap_or_default(),
                "workspacePath": workspace_path,
            };
            instance::bot_runtime_status_schema().parse(&status).map(Some)
        };
        let result: Result<Res<Option<Value>>, _> = tokio::time::timeout(Duration::from_millis(2000), reading).await;
        match result {
            Err(_) => {
                self.warn("gateway_metadata_read_timeout");
                true
            }
            // A late read must not overwrite metadata from a newer refresh, and
            // an error keeps the last valid one; its contents are never published.
            Ok(status) => {
                if let Ok(Some(status)) = status
                    && commits.is_empty()
                {
                    *self.0.status.borrow_mut() = status;
                }
                !commits.is_empty()
            }
        }
    }

    /// No journal entries: publish current metadata after commands and heartbeats,
    /// including edits made outside the App. Serialized reads cannot race back.
    pub fn refresh_status(&self) -> Promise<()> {
        let transport = self.clone();
        let update = self.0.status_tail.push(async move {
            if transport.0.stopped.get() || !transport.0.ready.get() {
                return Ok(());
            }
            let stale = transport.read_status().await;
            // Never publish stale cached metadata while an irrevocable config rename is still committing (#343).
            if !transport.0.stopped.get() && transport.0.ready.get() && !stale {
                let status = transport.0.status.borrow().clone();
                transport.send(&obj! { "v": 1, "type": "ping", "status": status });
            }
            Ok(())
        });
        Promise::start(async move {
            let _ = update.await;
            Ok(())
        })
    }

    pub fn stop_pending_group_task_handoffs(&self, conversation_id: &str, message_id: Option<&str>) -> bool {
        let mut stopped = false;
        for handoff in self.0.pending_group_task_handoffs.borrow().iter() {
            if handoff.conversation_id != conversation_id || message_id.is_some_and(|id| handoff.message_id != id) || handoff.stopped.get() {
                continue;
            }
            handoff.stopped.set(true);
            stopped = true;
        }
        stopped
    }

    async fn wait_for_pending_dispatch_handoffs(&self, signal: Option<&AbortSignal>, deadline_at: Option<i64>) -> Res {
        loop {
            throw_if_call_aborted(signal, deadline_at)?;
            let pending = self.0.pending_dispatch_handoffs.promises();
            if pending.is_empty() {
                return Ok(());
            }
            let all = async {
                for handoff in pending {
                    handoff.await?;
                }
                Ok(())
            };
            race_call_abort(all, signal, deadline_at).await?;
        }
    }

    fn current_replay(&self) -> Promise<()> {
        self.0.replay.borrow().clone()
    }

    async fn wait_for_boot(&self) -> Res {
        let boot = self.0.boot.borrow().clone();
        match boot {
            Some(boot) => boot.await,
            None => Ok(()),
        }
    }

    async fn receive(&self, value: Value, connection: &Rc<Connection>) -> Res {
        if !self.is_live(connection) {
            return Ok(());
        }
        let frame = inbound_schema().parse(&value)?;
        drop(value);
        match frame.str_prop("type").unwrap_or_default() {
            "instance.ready" => self.receive_ready(&frame, connection).await,
            "instance.result" => self.receive_result(frame).await,
            "instance.message" | "instance.queue" => self.receive_input(&frame, connection).await,
            "instance.call" => self.receive_call(frame, connection).await,
            _ => Ok(()),
        }
    }

    async fn receive_ready(&self, frame: &Value, connection: &Rc<Connection>) -> Res {
        let inner = &self.0;
        if inner.ready.get() {
            return Ok(());
        }
        inner.ready_timeout.clear();
        let capabilities: Vec<String> = frame
            .get("capabilities")
            .and_then(Value::as_array)
            .map(|values| values.iter().filter_map(|value| value.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        inner.fragments.set(capabilities.iter().any(|value| value == fragments::FRAGMENT_CAPABILITY));
        *inner.capabilities.borrow_mut() = capabilities.into();
        *inner.quota_proof_key.borrow_mut() = frame.str_prop("quotaProofKey").and_then(hash::from_hex).map(Into::into);
        inner.ready.set(true);
        inner.ready_at.set(time::now_ms());
        *connection.replayed.borrow_mut() = Some(HashSet::new());
        let (transport, target) = (self.clone(), connection.clone());
        let replay = Promise::start(async move { transport.replay_journal(&target).await });
        *inner.replay.borrow_mut() = replay.clone();
        if !inner.boot_started.get() {
            inner.boot_pending.set(true);
            let boot = Deferred::new();
            let promise = boot.promise();
            *inner.boot.borrow_mut() = Some(promise.clone());
            let (transport, connection, replay) = (self.clone(), connection.clone(), replay.clone());
            spawn(async move {
                let recovered = async {
                    replay.await?;
                    // A new socket may attach while an old replay is waiting for disk IO.
                    // Only the current socket may start recovery; once started, preserve
                    // that same barrier across every later reconnect.
                    if !transport.is_live(&connection) {
                        return Ok(());
                    }
                    transport.0.boot_started.set(true);
                    let handler = transport.0.on_boot.borrow().clone();
                    match handler {
                        Some(handler) => handler().await,
                        None => Ok(()),
                    }
                };
                if recovered.await.is_err() {
                    transport.warn("gateway_boot_recovery_failed");
                }
                let current = transport.0.boot.borrow().as_ref().is_some_and(|current| current.same(&promise));
                if current {
                    transport.0.boot_pending.set(false);
                }
                boot.resolve(());
            });
        }
        replay.await
    }

    /// Sends what the Hub has not confirmed yet, in the original order.
    async fn replay_journal(&self, connection: &Rc<Connection>) -> Res {
        let journal = self.0.journal.borrow().clone();
        for request in journal {
            // A superseding socket can continue with other committed requests
            // while the old replay's unsupported entry is being retired.
            if self.0.retiring_unsupported.borrow().contains(&request.id) {
                continue;
            }
            // A Hub rollback may leave capability-gated requests in the durable
            // outbox. Old strict method schemas would close the whole connection;
            // retire only this unsupported evidence, preserving replies/root logs.
            let unsupported = match request.method.as_str() {
                "groupDiscussion.lateReply" if !self.supports(group_discussion::GROUP_DISCUSSION_LATE_REPLY_CAPABILITY) => {
                    Some("group_discussion_late_reply_unsupported")
                }
                "input.progress" if !self.supports(native_input::NATIVE_INPUT_CAPABILITY) => Some("native_input_unsupported"),
                "run.scope.write" if !self.supports(run::RUN_SCOPES_CAPABILITY) => Some("run_scopes_unsupported"),
                "steer.outcome" if !self.supports(steering_outcome::STEERING_OUTCOME_CAPABILITY) => Some("steering_outcome_unsupported"),
                _ => None,
            };
            if let Some(reason) = unsupported {
                self.0.retiring_unsupported.borrow_mut().insert(request.id.clone());
                let _retired = Finally(|| {
                    self.0.retiring_unsupported.borrow_mut().remove(&request.id);
                });
                self.forget(&request.id).await?;
                self.settle(&request.id, Err(JsError::new(reason)));
                continue;
            }
            if !self.0.fragments.get() && json::stringify(&request.value).len() > protocol::MAX_FRAME_BYTES {
                self.settle(&request.id, Err(JsError::new("hub_update_required")));
                self.warn("hub_update_required");
                continue;
            }
            if let Some(replayed) = &mut *connection.replayed.borrow_mut() {
                replayed.insert(request.id.clone());
            }
            let written = connection.writer.write(&request.value, self.0.fragments.get());
            written.await?;
        }
        Ok(())
    }

    async fn receive_result(&self, mut frame: Value) -> Res {
        let id = frame.str_prop("id").unwrap_or_default().to_owned();
        // `if (frame.error)`: an empty text is no error.
        let error = frame.str_prop("error").filter(|error| !error.is_empty()).map(JsError::new);
        let result = frame.get_mut("result").map(Value::take);
        let transient = self.0.transient.borrow_mut().remove(&id);
        if transient {
            if error.is_none() && id.starts_with("pull_") && result.as_ref().is_some_and(|value| !value.is_null()) {
                let release = self.0.pending_dispatch_handoffs.begin();
                self.0.pull_result_handoffs.borrow_mut().insert(id.clone(), release);
            }
        } else if let Err(error) = self.forget(&id).await {
            self.reconnect_after_delivery_failure();
            return Err(error);
        }
        self.settle(
            &id,
            match error {
                Some(error) => Err(error),
                None => Ok(Rc::new(result.unwrap_or_default())),
            },
        );
        Ok(())
    }

    async fn receive_input(&self, frame: &Value, connection: &Rc<Connection>) -> Res {
        let is_message = frame.str_prop("type") == Some("instance.message");
        let _handoff = is_message.then(|| self.0.pending_dispatch_handoffs.begin());
        let task = is_message && frame.pointer("/groupSession/taskId").is_some_and(|id| id.as_str().is_none_or(|id| !id.is_empty()));
        let group_task = task.then(|| {
            let text = |pointer: &str| frame.pointer(pointer).and_then(Value::as_str).unwrap_or_default().to_owned();
            Rc::new(GroupTaskHandoff { conversation_id: text("/conversation/id"), message_id: text("/message/id"), stopped: Cell::new(false) })
        });
        if let Some(handoff) = &group_task {
            self.0.pending_group_task_handoffs.borrow_mut().push(handoff.clone());
        }
        let _group_task = Finally(|| {
            if let Some(handoff) = &group_task {
                self.0.pending_group_task_handoffs.borrow_mut().retain(|entry| !Rc::ptr_eq(entry, handoff));
            }
        });
        self.current_replay().await?;
        self.wait_for_boot().await?;
        // The replacement connection redelivers pending input. Do not let an
        // old callback cross the boot barrier after shutdown or reconnect.
        if !self.is_live(connection) {
            return Ok(());
        }
        if !is_message {
            let handler = self.0.on_queue.borrow().clone();
            if let Some(handler) = handler {
                handler(frame.str_prop("conversationId").unwrap_or_default());
            }
            return Ok(());
        }
        let handler = self.0.on_message.borrow().clone();
        let Some(handler) = handler else { return Ok(()) };
        let mut delivery = Delivery::read(frame);
        delivery.group_task_stopped = group_task.as_ref().map(|handoff| handoff.stopped.get());
        handler(delivery).await
    }

    async fn receive_call(&self, mut frame: Value, connection: &Rc<Connection>) -> Res {
        let id = frame.str_prop("id").unwrap_or_default().to_owned();
        let method = frame.str_prop("method").unwrap_or_default().to_owned();
        let params = frame.get_mut("params").map(Value::take).unwrap_or_default();
        let is_settings_mutation = matches!(method.as_str(), "model.set" | "model.codexCatalog.set" | "effort.set" | "speed.set");
        // Nobody can receive either result once the Hub times out or its socket closes.
        let ends_with_caller = method == "conversation.summarizeTitle" || method == isolated_answer::ISOLATED_ANSWER_METHOD;
        let mut meta = GatewayCallMeta::default();
        let timer = Timer::default();
        let mut on_close = None;
        if is_settings_mutation || ends_with_caller {
            let hub_timeout_ms = frame.get("timeoutMs").and_then(Value::as_f64).unwrap_or(18_000.0);
            let margin_ms = (hub_timeout_ms * 0.2).floor().clamp(100.0, 2_000.0);
            let wait_budget_ms = (hub_timeout_ms - margin_ms).max(50.0) as u64;
            meta.deadline_at = Some(time::now_ms().saturating_add_unsigned(wait_budget_ms));
            let abort = AbortController::new();
            meta.signal = Some(abort.signal());
            let timed_out = abort.clone();
            timer.set(async move {
                tokio::time::sleep(Duration::from_millis(wait_budget_ms)).await;
                timed_out.abort_with(JsError::new("gateway_call_timeout"));
            });
            on_close = Some(connection.socket.on_close(move || abort.abort_with(JsError::new("gateway_disconnected"))));
        }
        let commit_started = Rc::new(Cell::new(false));
        if is_settings_mutation {
            let (started, commits) = (commit_started.clone(), self.0.pending_settings_commits.clone());
            meta.on_commit_start = Some(Rc::new(move || {
                started.set(true);
                commits.begin()
            }));
        }
        let (signal, deadline_at) = (meta.signal.clone(), meta.deadline_at);
        let answered = async {
            if is_settings_mutation {
                race_call_abort(self.current_replay(), signal.as_ref(), deadline_at).await?;
                race_call_abort(self.wait_for_boot(), signal.as_ref(), deadline_at).await?;
                self.wait_for_pending_dispatch_handoffs(signal.as_ref(), deadline_at).await?;
                if !self.is_live(connection) {
                    return Ok(());
                }
                throw_if_call_aborted(signal.as_ref(), deadline_at)?;
            }
            let handler = self.0.on_call.borrow().clone();
            let result = match handler {
                Some(handler) => handler(method, params, meta).await?,
                None => Value::Null,
            };
            if !self.0.stopped.get() && self.is_current(connection) {
                self.send(&obj! { "v": 1, "type": "instance.result", "id": id.as_str(), "result": result });
            }
            Ok::<(), JsError>(())
        };
        if let Err(error) = answered.await
            && self.is_live(connection)
        {
            // Only report confirmed pre-commit timeout when the irrevocable rename never began (#343).
            let pre_commit_timeout = !commit_started.get() && error.message() == "gateway_call_timeout";
            let code = if pre_commit_timeout { "gateway_call_timeout" } else { "gateway_call_failed" };
            self.send(&obj! { "v": 1, "type": "instance.result", "id": id.as_str(), "error": code });
        }
        timer.clear();
        drop(on_close);
        self.refresh_status().await
    }

    fn forget(&self, id: &str) -> Promise<()> {
        let id = id.to_owned();
        self.persist(Box::new(move |entries| {
            entries.retain(|request| request.id != id);
            Ok(())
        }))
    }

    fn persist(&self, apply: Apply) -> Promise<()> {
        let done = Deferred::new();
        let accepted = done.promise();
        self.0.journal_updates.borrow_mut().push(JournalUpdate { apply, done });
        if !self.0.disk_writing.replace(true) {
            let transport = self.clone();
            drop(self.0.disk_tail.push(async move {
                // Callers that ask in the same step share one write, as they do
                // when a promise callback starts it.
                tb_js::next_turn().await;
                transport.write_journal_batches().await;
                Ok(())
            }));
        }
        accepted
    }

    async fn write_journal_batches(&self) {
        let _writing = Finally(|| self.0.disk_writing.set(false));
        loop {
            let batch: Vec<JournalUpdate> = {
                let mut updates = self.0.journal_updates.borrow_mut();
                let count = updates.len().min(MAX_JOURNAL_BATCH);
                updates.drain(..count).collect()
            };
            if batch.is_empty() {
                return;
            }
            let mut requests = self.0.journal.borrow().clone();
            let mut applied = Vec::new();
            for JournalUpdate { apply, done } in batch {
                match apply(&mut requests) {
                    Ok(()) => applied.push(done),
                    Err(error) => {
                        done.reject(error);
                    }
                }
            }
            if applied.is_empty() {
                continue;
            }
            // Replay sees the last successful snapshot only. Complete callers in
            // call order and only after the shared atomic write finishes.
            let outbox = Outbox { requests };
            let written = self.0.state.write(&outbox).await;
            if written.is_ok() {
                *self.0.journal.borrow_mut() = outbox.requests;
            }
            for done in applied {
                done.settle(written.clone());
            }
        }
    }

    /// Workbench calls address ephemeral App windows: never persist or replay.
    pub async fn request_live(&self, method: &str, params: Value, signal: Option<&AbortSignal>) -> Res<Json> {
        self.throw_if_stopped()?;
        tb_js::abort::check(signal)?;
        // A Hub without the canvas agent methods closes the Bot socket on them.
        if method.starts_with("canvas.agent.") && !self.supports(infinite_canvas::CANVAS_AGENT_HOST_CAPABILITY) {
            bail!("canvas_agent_unsupported");
        }
        if method.starts_with("plugin.agent.") && !self.supports(plugin_agent::PLUGIN_AGENT_HOST_CAPABILITY) {
            bail!("plugin_agent_unsupported");
        }
        if !self.is_attached() {
            bail!("gateway_disconnected");
        }
        let id = format!("live_{}", hash::random_hex(16));
        let result = self.wait_transient(&id);
        let _forget = Finally(|| self.forget_transient(&id));
        self.send(&obj! { "v": 1, "type": "instance.request", "id": id.as_str(), "method": method, "params": params });
        let unknown = || JsError::new("workbench_outcome_unknown");
        let aborted = async {
            match signal {
                Some(signal) => signal.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            result = result => result,
            _ = aborted => Err(unknown()),
            () = tokio::time::sleep(Duration::from_millis(35_000)) => Err(unknown()),
        }
    }

    fn is_attached(&self) -> bool {
        self.0.ready.get() && self.0.ws.borrow().as_ref().is_some_and(|connection| connection.socket.is_open())
    }

    fn wait_transient(&self, id: &str) -> Promise<Json> {
        let waiting = Deferred::new();
        let result = waiting.promise();
        self.0.pending.borrow_mut().insert(id.to_owned(), waiting);
        self.0.transient.borrow_mut().insert(id.to_owned());
        result
    }

    fn forget_transient(&self, id: &str) {
        self.0.pending.borrow_mut().remove(id);
        self.0.transient.borrow_mut().remove(id);
    }

    pub async fn request(&self, method: &str, params: Value) -> Res<Json> {
        self.enqueue(method, params)?.response.await
    }

    /// A pull is a live execution-slot reservation, never a durable command to
    /// replay after that slot is gone. A lost claim is recovered as fenced input
    /// on reattachment through GatewayReceipts, just like a lost push delivery.
    /// `on_accepted` runs before settings changes may overtake the input.
    pub async fn take_queued(&self, conversation_id: &str, on_accepted: impl FnOnce(&Delivery)) -> Res<Option<Delivery>> {
        self.throw_if_stopped()?;
        if !self.supports(prompt_queue::PROMPT_QUEUE_PULL_CAPABILITY) {
            bail!("queue_unsupported");
        }
        let connection = self.0.ws.borrow().clone().filter(|connection| self.0.ready.get() && connection.socket.is_open());
        let Some(connection) = connection else { bail!("gateway_disconnected") };
        let id = format!("pull_{}", hash::random_hex(16));
        let result = self.wait_transient(&id);
        let _release = Finally(|| {
            let release = self.0.pull_result_handoffs.borrow_mut().remove(&id);
            drop(release);
        });
        self.send(&obj! {
            "v": 1, "type": "instance.request", "id": id.as_str(), "method": "queue.take",
            "params": obj! { "conversationId": conversation_id },
        });
        let result = match tokio::time::timeout(Duration::from_millis(10_000), result).await {
            Ok(result) => result?,
            Err(_) => {
                self.forget_transient(&id);
                connection.socket.terminate();
                bail!("gateway_queue_timeout");
            }
        };
        let queued = queued_schema().parse(&result)?;
        if queued.is_null() {
            return Ok(None);
        }
        let delivery = Delivery::read(&queued);
        on_accepted(&delivery);
        Ok(Some(delivery))
    }

    /// Separates durable outbox acceptance from the Hub's response. Requests are
    /// journaled, sent and replayed in call order, so once `persisted` resolves a
    /// later request (such as an input's ack) cannot overtake this one, even while
    /// earlier responses are slow or the Hub is disconnected.
    pub fn enqueue(&self, method: &str, params: Value) -> Res<Enqueued> {
        self.throw_if_stopped()?;
        let supports = |capability: &str| self.supports(capability);
        if method.starts_with("history.") && !matches!(method, "history.anchor" | "history.result") {
            bail!("history_requires_live_request");
        }
        if method.starts_with("history.") && !supports(conversation_history::CONVERSATION_HISTORY_CAPABILITY) {
            bail!("history_unsupported");
        }
        if method.starts_with("workbench.") {
            bail!("workbench_requires_live_request");
        }
        if method.starts_with("canvas.agent.") {
            bail!("canvas_agent_requires_live_request");
        }
        if method.starts_with("plugin.agent.") {
            bail!("plugin_agent_requires_live_request");
        }
        match method {
            "queue.take" => bail!("queue_pull_requires_live_slot"),
            "run.scope.write" if !supports(run::RUN_SCOPES_CAPABILITY) => bail!("run_scopes_unsupported"),
            "input.progress" if !supports(native_input::NATIVE_INPUT_CAPABILITY) => bail!("native_input_unsupported"),
            "steer.outcome" if !supports(steering_outcome::STEERING_OUTCOME_CAPABILITY) => bail!("steering_outcome_unsupported"),
            _ => {}
        }
        let request = Request::read(request_schema().parse(&obj! {
            "v": 1, "type": "instance.request", "id": format!("rpc_{}", hash::random_hex(16)), "method": method, "params": params,
        })?);
        // Reject known-undeliverable new requests before they enter the durable
        // outbox. Retrying them must not accumulate work the old Hub cannot read.
        // Previously journaled/offline requests remain intact for a Hub upgrade.
        self.check_size(&request)?;
        let waiting = Deferred::new();
        let response = waiting.promise();
        self.0.pending.borrow_mut().insert(request.id.clone(), waiting);
        let persisted = {
            let (transport, request) = (self.weak(), request.clone());
            self.persist(Box::new(move |entries| {
                if let Some(transport) = transport.upgrade().map(GatewayTransport) {
                    transport.check_size(&request)?;
                }
                entries.push(request);
                Ok(())
            }))
        };
        let (transport, accepted) = (self.clone(), persisted.clone());
        let response = Promise::start(async move {
            if let Err(error) = transport.send_accepted(&request, accepted).await {
                transport.0.pending.borrow_mut().remove(&request.id);
                return Err(error);
            }
            response.await
        });
        Ok(Enqueued { persisted, response })
    }

    fn check_size(&self, request: &Request) -> Res {
        if self.0.ready.get() && !self.0.fragments.get() && json::stringify(&request.value).len() > protocol::MAX_FRAME_BYTES {
            self.warn("hub_update_required");
            bail!("hub_update_required");
        }
        Ok(())
    }

    async fn send_accepted(&self, request: &Request, persisted: Promise<()>) -> Res {
        persisted.await?;
        // Replay can be replaced while an old disk write is pending. Wait for
        // the current generation before sending, preserving its order/dedup set.
        loop {
            let replay = self.current_replay();
            let _ = replay.clone().await;
            if replay.same(&self.current_replay()) {
                break;
            }
        }
        self.check_size(request)?;
        let connection = self.0.ws.borrow().clone();
        let replayed = connection.is_some_and(|connection| connection.replayed.borrow_mut().as_mut().is_some_and(|replayed| replayed.remove(&request.id)));
        if self.0.ready.get() && !replayed {
            self.send(&request.value);
        }
        Ok(())
    }

    /// Retry a fenced delivery after an uncertain local persistence failure.
    /// Receipts/outbox replay decide the outcome; never synthesize an ack.
    pub fn reconnect_after_delivery_failure(&self) {
        if self.0.stopped.get() {
            return;
        }
        // A successful hello alone does not mean a broken disk recovered. Keep
        // exponential backoff until an actual delivery receipt is settled.
        let recovery = self.0.delivery_recovery_attempt.get();
        self.0.delivery_recovery_attempt.set(recovery + 1);
        self.0.attempt.set(self.0.attempt.get().max(recovery.min(6)));
        self.warn("gateway_delivery_recovery");
        self.terminate();
    }

    fn terminate(&self) {
        let connection = self.0.ws.borrow().clone();
        if let Some(connection) = connection {
            connection.socket.terminate();
        }
    }

    pub fn delivery_settled(&self) {
        self.0.delivery_recovery_attempt.set(0);
        self.0.attempt.set(0);
    }

    pub async fn disconnect(&self) -> Res {
        let inner = &self.0;
        inner.stopped.set(true);
        inner.ready.set(false);
        *inner.quota_proof_key.borrow_mut() = None;
        inner.reconnect.clear();
        inner.heartbeat.clear();
        inner.ready_timeout.clear();
        self.terminate();
        let pending: Vec<Deferred<Json>> = inner.pending.borrow_mut().drain().map(|(_, pending)| pending).collect();
        for waiting in pending {
            waiting.reject(JsError::new("gateway_stopped"));
        }
        inner.transient.borrow_mut().clear();
        self.wait_for_boot().await?;
        inner.disk_tail.idle().await;
        inner.status_tail.idle().await;
        Ok(())
    }
}

pub async fn read_gateway_secret(file: &str) -> Res<String> {
    let metadata = fs::stat(file).await?;
    if cfg!(not(windows)) && metadata.mode & 0o077 != 0 {
        bail!("Gateway key must be owner-only (0600)");
    }
    let text = fs::read_text(file).await?;
    let secret = tb_js::string::trim(&text);
    if !re!(r"^[A-Za-z0-9_-]{32,256}$").test(secret) {
        bail!("invalid_gateway_key");
    }
    Ok(secret.to_owned())
}
