//! Kimi's lifecycle hooks, sent to this process over a local connection by a
//! small plugin in the Kimi home. The plugin files are shared with the
//! TypeScript worker and must stay byte for byte the same.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use tb_engine_kit::engine_process::NodeRuntime;
use tb_js::fs::{self, Flag};
use tb_js::json::{ValueExt, number_text, stringify_pretty};
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::{JsError, Promise, Res, Value, bail, hash, json, obj, path, re, time};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

use crate::loopback_http::{Answer, Request, Server};

pub const KIMI_HOOK_RELAY_URL_ENV: &str = "TAROCUB_KIMI_HOOK_URL";
pub const KIMI_HOOK_RELAY_TOKEN_ENV: &str = "TAROCUB_KIMI_HOOK_TOKEN";

const PLUGIN_ID: &str = "tarocub-hook-relay";
const PLUGIN_VERSION: &str = "4";
const MAX_HOOK_BODY_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct KimiHookEvent {
    pub session_id: String,
    pub cwd: Option<String>,
    pub hook: KimiHook,
}

#[derive(Clone, Debug, PartialEq)]
pub enum KimiHook {
    PreCompact {
        turn_id: Option<String>,
    },
    PostCompact {
        turn_id: Option<String>,
    },
    TurnStarted {
        turn_id: String,
        origin_kind: String,
        origin_name: Option<String>,
        origin_task_id: Option<String>,
        prompt: Option<String>,
    },
    Stop {
        turn_id: Option<String>,
        stop_hook_active: Option<bool>,
    },
    StopFailure {
        turn_id: Option<String>,
        error_type: Option<String>,
        error_message: Option<String>,
    },
    Interrupt {
        turn_id: Option<String>,
        reason: Option<String>,
    },
    TaskStarted {
        task_id: String,
        kind: Option<String>,
        description: Option<String>,
        status: Option<String>,
        detached: Option<bool>,
        started_at: Option<f64>,
    },
    Notification {
        notification_type: String,
        source_id: String,
        title: Option<String>,
        body: Option<String>,
        severity: Option<String>,
        source_kind: Option<String>,
    },
    /// A prompt arrived while Kimi was running a turn and waits in its queue.
    UserPromptQueued {
        prompt_id: Option<String>,
        prompt: Option<String>,
        queue_length: Option<f64>,
    },
    SubagentStop {
        agent_name: Option<String>,
        response: Option<String>,
    },
}

pub fn is_kimi_hook_relay_version_supported(version_output: &str) -> bool {
    let Some(found) = re!(r"(?:^|\s)(\d+)\.(\d+)(?:\.\d+)?(?:\s|$)").exec(version_output) else { return false };
    let number = |group| found.at(group).parse::<f64>().unwrap_or(f64::INFINITY);
    let (major, minor) = (number(1), number(2));
    major > 0.0 || (major == 0.0 && minor >= 32.0)
}

fn string(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

fn identifier(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::Number(number)) => number.as_f64().map(number_text),
        other => string(other),
    }
}

fn prompt_text(value: Option<&Value>) -> Option<String> {
    let Some(Value::Array(blocks)) = value else { return string(value) };
    let parts: Vec<String> = blocks
        .iter()
        .filter_map(|block| match block {
            Value::String(text) => Some(text.clone()),
            other => string(other.prop("text")),
        })
        .collect();
    let joined = parts.join("\n");
    Some(trim(&joined).to_owned()).filter(|text| !text.is_empty())
}

pub fn parse_kimi_hook_event(raw: &Value) -> Option<KimiHookEvent> {
    let name = string(raw.prop("hook_event_name"))?;
    let session_id = string(raw.prop("session_id"))?;
    let turn_id = || identifier(raw.prop("turn_id"));
    let hook = match name.as_str() {
        "PreCompact" => KimiHook::PreCompact { turn_id: turn_id() },
        "PostCompact" => KimiHook::PostCompact { turn_id: turn_id() },
        "TurnStarted" => {
            let origin = raw.prop("origin");
            let field = |key: &str| origin.and_then(|origin| origin.prop(key));
            KimiHook::TurnStarted {
                turn_id: turn_id()?,
                origin_kind: string(raw.prop("origin_kind")).or_else(|| string(field("kind")))?,
                origin_name: string(raw.prop("origin_name")).or_else(|| string(field("name"))),
                origin_task_id: identifier(raw.prop("origin_task_id")).or_else(|| identifier(field("taskId"))).or_else(|| identifier(field("task_id"))),
                prompt: prompt_text(raw.prop("prompt")).or_else(|| prompt_text(raw.prop("input"))),
            }
        }
        "Stop" => KimiHook::Stop { turn_id: turn_id(), stop_hook_active: raw.bool_prop("stop_hook_active") },
        "StopFailure" => {
            KimiHook::StopFailure { turn_id: turn_id(), error_type: string(raw.prop("error_type")), error_message: string(raw.prop("error_message")) }
        }
        "Interrupt" => KimiHook::Interrupt { turn_id: turn_id(), reason: string(raw.prop("reason")) },
        "TaskStarted" => KimiHook::TaskStarted {
            task_id: string(raw.prop("task_id"))?,
            kind: string(raw.prop("kind")),
            description: string(raw.prop("description")),
            status: string(raw.prop("status")),
            detached: raw.bool_prop("detached"),
            started_at: raw.f64_prop("started_at"),
        },
        "Notification" => KimiHook::Notification {
            notification_type: string(raw.prop("notification_type"))?,
            source_id: string(raw.prop("source_id"))?,
            title: string(raw.prop("title")),
            body: string(raw.prop("body")),
            severity: string(raw.prop("severity")),
            source_kind: string(raw.prop("source_kind")),
        },
        "UserPromptQueued" => KimiHook::UserPromptQueued {
            prompt_id: identifier(raw.prop("prompt_id")),
            prompt: prompt_text(raw.prop("prompt")),
            queue_length: raw.f64_prop("queue_length"),
        },
        "SubagentStop" => KimiHook::SubagentStop { agent_name: string(raw.prop("agent_name")), response: string(raw.prop("response")) },
        // SessionHeartbeat is intentionally not accepted. ACP process/transport
        // closure already supplies liveness; a heartbeat is not evidence that a
        // turn or background task is making progress.
        _ => return None,
    };
    Some(KimiHookEvent { session_id, cwd: string(raw.prop("cwd")), hook })
}

fn shell_quote(value: &str) -> String {
    if cfg!(windows) { format!("\"{}\"", value.replace('"', "\"\"")) } else { format!("'{}'", value.replace('\'', "'\"'\"'")) }
}

/// Run by the Kimi CLI with Node, not by this program.
fn forwarder_source() -> String {
    include_str!("forward.mjs.txt")
        .replace("@URL_ENV@", KIMI_HOOK_RELAY_URL_ENV)
        .replace("@TOKEN_ENV@", KIMI_HOOK_RELAY_TOKEN_ENV)
        .replace("@LIMIT@", &MAX_HOOK_BODY_BYTES.to_string())
}

fn relay_manifest(command: &str) -> String {
    const EVENTS: [&str; 10] =
        ["TurnStarted", "Stop", "StopFailure", "Interrupt", "TaskStarted", "Notification", "SubagentStop", "PreCompact", "PostCompact", "UserPromptQueued"];
    let hooks: Vec<Value> = EVENTS.iter().map(|event| json!({ "event": event, "command": command, "timeout": 5 })).collect();
    let manifest = json!({
        "name": PLUGIN_ID,
        "version": PLUGIN_VERSION,
        "description": "Relays Kimi turn and background-task lifecycle events to a local TaroCub process.",
        "hooks": hooks,
    });
    stringify_pretty(&manifest) + "\n"
}

async fn read_installed_plugins(installed_path: &str) -> Res<Vec<Value>> {
    let Some(text) = fs::optional(fs::read_text(installed_path).await)? else { return Ok(Vec::new()) };
    let parsed = tb_js::json::parse(&text)?;
    match parsed.prop("plugins") {
        Some(Value::Array(plugins)) if parsed.f64_prop("version") == Some(1.0) => Ok(plugins.clone()),
        _ => bail!("Refusing to replace invalid Kimi plugin registry: {installed_path}"),
    }
}

async fn write_file_atomically(file: &str, contents: &str, mode: u32) -> Res {
    let temp = format!("{file}.{}.{}.tmp", std::process::id(), hash::uuid());
    let written = async {
        fs::write(&temp, contents, Some(mode), Flag::Replace).await?;
        fs::rename(&temp, file).await
    }
    .await;
    let _ = fs::unlink(&temp).await;
    written
}

async fn register_plugin(plugins_dir: &str, plugin_root: &str, installed_path: &str) -> Res {
    let installed = read_installed_plugins(installed_path).await?;
    if installed.iter().any(Value::is_null) {
        return Err(JsError::type_error("Cannot read properties of null (reading 'id')"));
    }
    let ours = |plugin: &Value| plugin.str_prop("id") == Some(PLUGIN_ID);
    let existing = installed.iter().find(|plugin| ours(plugin));
    let now = time::now_iso();
    let changed = existing.is_none_or(|plugin| {
        plugin.str_prop("root") != Some(plugin_root)
            || plugin.str_prop("source") != Some("local-path")
            || plugin.bool_prop("enabled") != Some(true)
            || plugin.str_prop("originalSource") != Some(plugin_root)
    });
    if !changed {
        return Ok(());
    }
    let known = existing.and_then(Value::as_object).cloned().unwrap_or_default();
    let installed_at = known.get("installedAt").filter(|at| !at.is_null()).cloned().unwrap_or_else(|| json!(now));
    let record = obj! {
        ..known,
        "id": PLUGIN_ID,
        "root": plugin_root,
        "source": "local-path",
        "enabled": true,
        "installedAt": installed_at,
        "updatedAt": now,
        "originalSource": plugin_root,
    };
    let plugins: Vec<Value> = if existing.is_some() {
        installed.iter().map(|plugin| if ours(plugin) { record.clone() } else { plugin.clone() }).collect()
    } else {
        installed.iter().cloned().chain([record]).collect()
    };
    let next = stringify_pretty(&json!({ "version": 1, "plugins": plugins })) + "\n";
    fs::mkdir_all(plugins_dir, Some(0o700)).await?;
    write_file_atomically(installed_path, &next, 0o600).await
}

/// Installs the plugin that runs `node` for each hook. Other plugins in the
/// registry stay as they are.
pub async fn ensure_kimi_hook_relay_plugin(engine_home: &str, node: &str) -> Res<String> {
    let plugins_dir = path::join(&[engine_home, "plugins"]);
    let plugin_root = path::join(&[&plugins_dir, PLUGIN_ID]);
    let forwarder_path = path::join(&[&plugin_root, "forward.mjs"]);
    let manifest_path = path::join(&[&plugin_root, "kimi.plugin.json"]);
    let installed_path = path::join(&[&plugins_dir, "installed.json"]);
    fs::mkdir_all(&plugin_root, Some(0o700)).await?;
    let _ = fs::chmod(&plugin_root, 0o700).await;

    let command = format!("{} {}", shell_quote(node), shell_quote(&forwarder_path));
    write_file_atomically(&forwarder_path, &forwarder_source(), 0o700).await?;
    let _ = fs::chmod(&forwarder_path, 0o700).await;
    write_file_atomically(&manifest_path, &relay_manifest(&command), 0o600).await?;

    let (root, installed) = (plugin_root.clone(), installed_path.clone());
    let task = move || async move { register_plugin(&plugins_dir, &root, &installed).await };
    with_file_mutex(&installed_path, task, FileMutexOptions::stale(30_000)).await?;
    Ok(plugin_root)
}

pub type OnKimiHookEvent = Rc<dyn Fn(KimiHookEvent) -> LocalFuture<'static, Res>>;

/// The running relay, as the adapter uses it.
pub trait KimiHookRelayRuntime {
    fn env(&self) -> Vec<(String, String)>;
    fn drain_accepted_events(&self) -> Promise<()>;
    /// Whether `pending_for_session` is implemented.
    fn tells_sessions_apart(&self) -> bool {
        true
    }
    /// The last accepted event of this session that is still being handled.
    fn pending_for_session(&self, session_id: &str) -> Option<Promise<()>>;
    fn close(&self) -> Promise<()>;
}

struct Relay {
    token: String,
    on_event: OnKimiHookEvent,
    event_chain: RefCell<Promise<()>>,
    pending_by_session: RefCell<HashMap<String, Promise<()>>>,
    closing: Cell<bool>,
}

struct Runtime {
    relay: Rc<Relay>,
    server: Rc<Server>,
    closed: RefCell<Option<Promise<()>>>,
}

pub async fn start_kimi_hook_relay(engine_home: &str, on_event: OnKimiHookEvent) -> Res<Rc<dyn KimiHookRelayRuntime>> {
    // The hook is a Node program; the worker itself is not one any more.
    let Some(node) = NodeRuntime::current() else { bail!("TAROBOT_NODE_EXECUTABLE does not name a Node program") };
    ensure_kimi_hook_relay_plugin(engine_home, &node.executable).await?;
    let relay = Rc::new(Relay {
        token: hash::random_hex(32),
        on_event,
        event_chain: RefCell::new(Promise::resolved(())),
        pending_by_session: RefCell::default(),
        closing: Cell::new(false),
    });
    let shared = relay.clone();
    let server = Server::listen(Rc::new(move |request| {
        let relay = shared.clone();
        Box::pin(async move { relay.answer(request).await })
    }))
    .await?;
    Ok(Rc::new(Runtime { relay, server: Rc::new(server), closed: RefCell::new(None) }))
}

impl Relay {
    async fn answer(self: Rc<Self>, request: &mut Request) -> Answer {
        if self.closing.get() {
            return Answer::new(503, "shutting down");
        }
        if request.method != "POST" || request.url != "/kimi-hook" {
            return Answer::new(404, "not found");
        }
        let token = request.header("x-tarocub-kimi-hook-token").unwrap_or_default();
        if token.is_empty() || !hash::timing_safe_equal(token.as_bytes(), self.token.as_bytes()) {
            return Answer::new(403, "forbidden");
        }
        let length = request.header("content-length").and_then(|length| length.parse::<f64>().ok());
        if length.is_some_and(|length| length > MAX_HOOK_BODY_BYTES as f64) {
            return Answer::new(413, "payload too large");
        }
        let body = request.body(MAX_HOOK_BODY_BYTES, "Kimi hook payload exceeded the relay limit").await;
        let Ok(parsed) = body.and_then(|body| tb_js::json::parse(&String::from_utf8_lossy(&body))) else {
            return Answer::new(400, "invalid payload");
        };
        let Some(event) = parse_kimi_hook_event(&parsed) else { return Answer::new(422, "unsupported hook event") };
        Answer { status: 202, text: "accepted", then: Some(Box::new(move || self.accept(event))) }
    }

    fn accept(self: Rc<Self>, event: KimiHookEvent) {
        let session_id = event.session_id.clone();
        let previous = self.event_chain.borrow().clone();
        let on_event = self.on_event.clone();
        let accepted = Promise::start(async move {
            let _ = previous.await;
            let _ = on_event(event).await;
            Ok(())
        });
        self.pending_by_session.borrow_mut().insert(session_id.clone(), accepted.clone());
        let relay = self.clone();
        let next = Promise::start(async move {
            let _ = accepted.clone().await;
            let mut pending = relay.pending_by_session.borrow_mut();
            if pending.get(&session_id).is_some_and(|current| current.same(&accepted)) {
                pending.remove(&session_id);
            }
            Ok(())
        });
        *self.event_chain.borrow_mut() = next;
    }

    async fn drain(&self) {
        loop {
            let accepted_through = self.event_chain.borrow().clone();
            let _ = accepted_through.clone().await;
            if accepted_through.same(&self.event_chain.borrow()) {
                return;
            }
        }
    }
}

impl KimiHookRelayRuntime for Runtime {
    fn env(&self) -> Vec<(String, String)> {
        vec![
            (KIMI_HOOK_RELAY_URL_ENV.to_owned(), format!("http://127.0.0.1:{}/kimi-hook", self.server.port)),
            (KIMI_HOOK_RELAY_TOKEN_ENV.to_owned(), self.relay.token.clone()),
        ]
    }

    fn drain_accepted_events(&self) -> Promise<()> {
        let relay = self.relay.clone();
        Promise::start(async move {
            relay.drain().await;
            Ok(())
        })
    }

    fn pending_for_session(&self, session_id: &str) -> Option<Promise<()>> {
        self.relay.pending_by_session.borrow().get(session_id).cloned()
    }

    fn close(&self) -> Promise<()> {
        if let Some(closed) = self.closed.borrow().clone() {
            return closed;
        }
        self.relay.closing.set(true);
        let (relay, server) = (self.relay.clone(), self.server.clone());
        let closed = Promise::start(async move {
            server.close().await;
            relay.drain().await;
            Ok(())
        });
        *self.closed.borrow_mut() = Some(closed.clone());
        closed
    }
}

/// The event with the names of the original, for logs of tests and recorded results.
pub fn kimi_hook_event_value(event: &KimiHookEvent) -> Value {
    let (session, cwd) = (&event.session_id, event.cwd.as_ref());
    match &event.hook {
        KimiHook::PreCompact { turn_id } => {
            obj! { "hookEventName": "PreCompact", "sessionId": session, "cwd" ?: cwd, "turnId" ?: turn_id.as_ref() }
        }
        KimiHook::PostCompact { turn_id } => {
            obj! { "hookEventName": "PostCompact", "sessionId": session, "cwd" ?: cwd, "turnId" ?: turn_id.as_ref() }
        }
        KimiHook::TurnStarted { turn_id, origin_kind, origin_name, origin_task_id, prompt } => obj! {
            "hookEventName": "TurnStarted", "sessionId": session, "turnId": turn_id, "originKind": origin_kind, "cwd" ?: cwd,
            "originName" ?: origin_name.as_ref(), "originTaskId" ?: origin_task_id.as_ref(), "prompt" ?: prompt.as_ref(),
        },
        KimiHook::Stop { turn_id, stop_hook_active } => obj! {
            "hookEventName": "Stop", "sessionId": session, "cwd" ?: cwd, "turnId" ?: turn_id.as_ref(), "stopHookActive" ?: *stop_hook_active,
        },
        KimiHook::StopFailure { turn_id, error_type, error_message } => obj! {
            "hookEventName": "StopFailure", "sessionId": session, "cwd" ?: cwd, "turnId" ?: turn_id.as_ref(),
            "errorType" ?: error_type.as_ref(), "errorMessage" ?: error_message.as_ref(),
        },
        KimiHook::Interrupt { turn_id, reason } => obj! {
            "hookEventName": "Interrupt", "sessionId": session, "cwd" ?: cwd, "turnId" ?: turn_id.as_ref(), "reason" ?: reason.as_ref(),
        },
        KimiHook::TaskStarted { task_id, kind, description, status, detached, started_at } => obj! {
            "hookEventName": "TaskStarted", "sessionId": session, "cwd" ?: cwd, "taskId": task_id, "kind" ?: kind.as_ref(),
            "description" ?: description.as_ref(), "status" ?: status.as_ref(), "detached" ?: *detached, "startedAt" ?: *started_at,
        },
        KimiHook::Notification { notification_type, source_id, title, body, severity, source_kind } => obj! {
            "hookEventName": "Notification", "sessionId": session, "cwd" ?: cwd, "notificationType": notification_type, "sourceId": source_id,
            "title" ?: title.as_ref(), "body" ?: body.as_ref(), "severity" ?: severity.as_ref(), "sourceKind" ?: source_kind.as_ref(),
        },
        KimiHook::UserPromptQueued { prompt_id, prompt, queue_length } => obj! {
            "hookEventName": "UserPromptQueued", "sessionId": session, "cwd" ?: cwd, "promptId" ?: prompt_id.as_ref(),
            "prompt" ?: prompt.as_ref(), "queueLength" ?: *queue_length,
        },
        KimiHook::SubagentStop { agent_name, response } => obj! {
            "hookEventName": "SubagentStop", "sessionId": session, "cwd" ?: cwd, "agentName" ?: agent_name.as_ref(), "response" ?: response.as_ref(),
        },
    }
}
