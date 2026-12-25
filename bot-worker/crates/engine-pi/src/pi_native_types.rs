//! Pi-native session controls exposed by the Pi adapter. Every method acts on
//! exactly one native session. Methods that replace the session return the new
//! id; the adapter re-keys its live worker to it before resolving.
use std::rc::Rc;

use async_trait::async_trait;
use serde::Serialize;
use tb_engine_api::PiLiveSession;
pub use tb_engine_api::errors::{PI_NATIVE_REJECTED, pi_native_rejected};
use tb_js::{AbortSignal, JsError, Map, Res, Value, json};

use crate::pi_rpc_client::Unsubscribe;
use crate::pi_rpc_protocol::PiModelRef;

fn to_value(value: &impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiNativeModel {
    pub provider: String,
    pub model_id: String,
    pub name: String,
    pub reasoning: bool,
    pub input: Vec<String>,
    pub context_window: f64,
}

impl PiNativeModel {
    pub fn reference(&self) -> PiModelRef {
        PiModelRef::new(&self.provider, &self.model_id)
    }
}

/// Who chose the model the session currently runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PiModelSource {
    /// A dispatcher override for this turn's session.
    Ticket,
    /// Chosen in this conversation (native `/model`).
    Session,
    /// Applied from the Bot-wide setting.
    BotDefault,
    /// Pi's own default or the model recorded in the session file.
    Native,
}

impl PiModelSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ticket => "ticket",
            Self::Session => "session",
            Self::BotDefault => "bot-default",
            Self::Native => "native",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Ticket, Self::Session, Self::BotDefault, Self::Native].into_iter().find(|source| source.as_str() == name)
    }
}

/// Messages that wait inside Pi.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiQueue {
    pub steering: Vec<String>,
    pub follow_up: Vec<String>,
}

/// Text an extension proposed for the composer. A proposal only: never overwrite the owner's draft with it. `revision` grows with each proposal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PiEditorText {
    pub text: String,
    pub revision: u64,
}

/// What extensions currently show in Pi's status line, widgets and window title.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiUiState {
    /// Text by key.
    pub status: Map<String, Value>,
    /// `{ lines, placement }` by key; placement is aboveEditor or belowEditor.
    pub widgets: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_text: Option<PiEditorText>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiNativeState {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    /// Absent when Pi has no usable model (no provider is signed in).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<PiNativeModel>,
    pub model_source: PiModelSource,
    pub thinking_level: String,
    pub available_thinking_levels: Vec<String>,
    pub is_streaming: bool,
    pub is_compacting: bool,
    /// all or one-at-a-time
    pub steering_mode: String,
    pub follow_up_mode: String,
    pub auto_compaction_enabled: bool,
    pub pending: PiQueue,
    /// connected, or unavailable: no App tools, approvals fail closed, tree navigation and reload are off.
    pub bridge: &'static str,
    pub ui: PiUiState,
}

impl PiNativeState {
    pub fn to_value(&self) -> Value {
        to_value(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PiNativeCommand {
    /// Without the leading slash; skills are `skill:<name>`.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// extension, prompt or skill
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

impl PiNativeCommand {
    pub fn to_value(&self) -> Value {
        to_value(self)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiTokens {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub total: f64,
}

/// tokens/percent are null right after a compaction, until the next reply reports usage.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiContextStats {
    pub tokens: Option<f64>,
    pub context_window: f64,
    pub percent: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiModelCost {
    pub key: String,
    pub cost_usd: f64,
    pub tokens: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiNativeStats {
    pub user_messages: f64,
    pub assistant_messages: f64,
    pub tool_calls: f64,
    pub total_messages: f64,
    pub tokens: PiTokens,
    /// US dollars at list price; a subscription login still reports this notional figure.
    pub cost_usd: f64,
    /// Cost and tokens per `provider/model` that actually answered, most expensive first, as Pi's `/session` shows them.
    /// Usage with no model of its own (tool and summary calls) is grouped under "Tools/summaries". Absent when it could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_by_model: Option<Vec<PiModelCost>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<PiContextStats>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiNativeTreeNode {
    pub id: String,
    pub parent_id: Option<String>,
    /// Session entry type: message, model_change, compaction, branch_summary, label …
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Single-line, bounded excerpt of the entry's text.
    pub preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    pub child_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiNativeTree {
    /// Flat, in append order. Roots have no parent.
    pub nodes: Vec<PiNativeTreeNode>,
    pub leaf_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PiNativeTool {
    pub name: String,
    pub active: bool,
    /// direct, model-only, codemode, deferred or hidden.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiNativeCompaction {
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_before: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_tokens_after: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiNativeBashResult {
    pub output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<f64>,
    pub cancelled: bool,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_output_path: Option<String>,
}

/// Project-local Pi files (`.pi/…`, `.agents/skills`) are loaded only from a trusted project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiNativeProjectTrust {
    /// The workspace has such files.
    pub has_project_files: bool,
    /// The owner's answer (yes or no) for this Bot and workspace; absent when never asked. Pi's own trust store is separate and untouched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    /// Whether the running process loaded them; absent when it could not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loaded: Option<bool>,
}

/// Models offered first and cycled through, like the terminal's `/scoped-models`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiNativeModelScope {
    /// This Bot's scope, applied to its Pi processes with `--models`. Empty: no Bot scope.
    pub scope: Vec<PiModelRef>,
    /// `enabledModels` patterns from the owner's Pi settings, which apply when the Bot has no scope of its own. Read-only here.
    pub native_patterns: Vec<String>,
}

/// The four RPC setters that write the owner's global Pi `settings.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiNativeGlobalSetting {
    /// `all` or `one-at-a-time`
    SteeringMode(String),
    FollowUpMode(String),
    AutoCompaction(bool),
    AutoRetry(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub enum PiNativeEvent {
    State(Box<PiNativeState>),
    /// `level`: info, warning or error.
    Notify {
        level: String,
        text: String,
    },
    Status {
        key: String,
        text: Option<String>,
    },
    Widget {
        key: String,
        lines: Option<Vec<String>>,
        placement: String,
    },
    Title(String),
    EditorText(String),
    ExtensionError(PiExtensionError),
    /// `reason`: fork, clone, new, or native: an extension or Pi itself changed
    /// the session (ctx.newSession, ctx.fork, ctx.switchSession).
    SessionReplaced {
        previous_session_id: String,
        session_id: String,
        reason: &'static str,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiExtensionError {
    pub extension_path: String,
    pub event: String,
    pub error: String,
}

/// What importing a local session file would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiImportInspection {
    pub session_id: String,
    pub name: Option<String>,
    pub same_workspace: bool,
    pub already_present: bool,
}

/// The result of a fork; `text` is what the new session's composer starts with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiReplacedSession {
    pub session_id: String,
    pub text: String,
    pub cancelled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PiTreeNavigation {
    pub target_id: String,
    pub summarize: bool,
    pub custom_instructions: Option<String>,
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiNavigated {
    pub cancelled: bool,
    pub leaf_id: Option<String>,
    pub editor_text: Option<String>,
}

#[derive(Clone, Default)]
pub struct PiUserBash {
    pub command: String,
    pub exclude_from_context: bool,
    pub on_output: Option<Rc<dyn Fn(&str)>>,
    pub abort_signal: Option<AbortSignal>,
}

/// `PiNativeControls`. `get_live_session` is synchronous and `None` unless a
/// process is alive for this session right now; it never starts one.
#[async_trait(?Send)]
pub trait PiNativeControls {
    fn get_live_session(&self, session_id: &str) -> Option<Rc<dyn PiLiveSession>>;
    async fn get_state(&self, session_id: &str) -> Res<PiNativeState>;
    /// `get_available_models` of this session's process, unfiltered. Pass it through `parse_pi_models` before it leaves the Host.
    async fn list_models(&self, session_id: &str) -> Res<Vec<Value>>;
    /// Extension commands, prompt templates and skills. Terminal built-ins are not session commands.
    async fn list_commands(&self, session_id: &str) -> Res<Vec<PiNativeCommand>>;
    async fn get_stats(&self, session_id: &str) -> Res<PiNativeStats>;
    async fn get_tree(&self, session_id: &str) -> Res<PiNativeTree>;
    /// Entry ids with their text.
    async fn list_fork_points(&self, session_id: &str) -> Res<Vec<(String, String)>>;
    async fn get_last_assistant_text(&self, session_id: &str) -> Res<Option<String>>;
    async fn list_tools(&self, session_id: &str) -> Res<Vec<PiNativeTool>>;
    fn subscribe(&self, session_id: &str, listener: Rc<dyn Fn(&PiNativeEvent)>) -> Unsubscribe;

    /// Session-only; allowed mid-run (takes effect at the next model call).
    /// `None` drops the conversation's own choice at once: the session takes the Bot default, or Pi's own default when the Bot has none.
    async fn set_model(&self, session_id: &str, model: Option<PiModelRef>) -> Res<PiNativeState>;
    /// Rejects a level the current model does not support instead of letting Pi clamp it silently.
    /// `None` drops the conversation's own choice: the Bot effort applies if there is one; otherwise the level stays as it is.
    async fn set_thinking_level(&self, session_id: &str, level: Option<&str>) -> Res<PiNativeState>;
    async fn set_session_name(&self, session_id: &str, name: &str) -> Res;
    /// `queued` or `handled`
    async fn follow_up(&self, session_id: &str, text: &str, files: Vec<String>) -> Res<String>;
    async fn clear_queue(&self, session_id: &str) -> Res<PiQueue>;
    async fn compact(&self, session_id: &str, instructions: Option<&str>) -> Res<PiNativeCompaction>;
    async fn abort_retry(&self, session_id: &str) -> Res;
    async fn run_user_bash(&self, session_id: &str, input: PiUserBash) -> Res<PiNativeBashResult>;
    /// Returns the path of the file.
    async fn export_html(&self, session_id: &str, output_path: Option<&str>) -> Res<String>;
    async fn set_active_tools(&self, session_id: &str, names: Vec<String>) -> Res<Vec<PiNativeTool>>;
    async fn reload(&self, session_id: &str) -> Res;
    async fn set_label(&self, session_id: &str, entry_id: &str, label: Option<&str>) -> Res;
    /// In place: the session id and file do not change, only the active leaf.
    async fn navigate_tree(&self, session_id: &str, input: PiTreeNavigation) -> Res<PiNavigated>;

    async fn fork(&self, session_id: &str, entry_id: &str) -> Res<PiReplacedSession>;
    async fn clone_session(&self, session_id: &str) -> Res<PiReplacedSession>;
    async fn new_session(&self, session_id: &str) -> Res<PiReplacedSession>;

    async fn get_project_trust(&self, session_id: &str) -> Res<PiNativeProjectTrust>;
    /// Records the answer (yes or no) for this workspace and restarts the idle process so it takes effect. Nothing is written to Pi's own trust store.
    async fn set_project_trust(&self, session_id: &str, decision: &str) -> Res<PiNativeProjectTrust>;
    /// The current branch as a native session file (header plus entries), as the terminal's `/export file.jsonl` writes it. Returns the path and the number of entries.
    async fn export_jsonl(&self, session_id: &str, output_path: &str) -> Res<(String, usize)>;
    /// What importing a local session file would do. Reads its header only; changes nothing. `None`: not a Pi session file.
    async fn inspect_import(&self, session_id: &str, path: &str) -> Res<Option<PiImportInspection>>;
    /// Copy a local native session file into the Bot's session directory and switch this conversation to it. Nothing leaves the machine.
    async fn import_session(&self, session_id: &str, path: &str) -> Res<PiReplacedSession>;
    async fn get_model_scope(&self, session_id: &str) -> Res<PiNativeModelScope>;
    /// Sets this Bot's scope (empty clears it) and restarts the idle process. The owner's global Pi settings are not written.
    async fn set_model_scope(&self, session_id: &str, models: Vec<PiModelRef>) -> Res<PiNativeModelScope>;

    /// Changes the owner's native Pi defaults for every Pi session, terminal included.
    async fn set_native_global_setting(&self, session_id: &str, setting: PiNativeGlobalSetting) -> Res;
}

pub const PI_NATIVE_BUSY: &str = "PiNativeBusyError";
pub const PI_NATIVE_BRIDGE_UNAVAILABLE: &str = "PiNativeBridgeUnavailableError";
pub const PI_NATIVE_UNCERTAIN: &str = "PiNativeUncertainError";

/// The operation needs an idle session (Pi refuses tree navigation, reload and compaction mid-run).
pub fn pi_native_busy(operation: &str) -> JsError {
    JsError::class(&[PI_NATIVE_BUSY], format!("Pi session is busy; {operation} needs an idle session")).with("operation", operation)
}

/// The operation needs the bridge extension, which is not connected for this session.
pub fn pi_native_bridge_unavailable(operation: &str) -> JsError {
    JsError::class(&[PI_NATIVE_BRIDGE_UNAVAILABLE], format!("Pi bridge is unavailable; {operation} cannot run")).with("operation", operation)
}

/// An earlier model or thinking write to this Pi process got no confirmed
/// answer, so it may still take effect later. Nothing further is written to
/// that process: a second write could be overwritten by the first one landing
/// late. The state lasts until the process is replaced (the Bot restarts, or
/// the idle process is retired).
pub fn pi_native_uncertain(operation: &str, cause: Option<JsError>) -> JsError {
    let message =
        format!("An earlier model or thinking change in this Pi session has no confirmed result and may still take effect; {operation} was not attempted");
    let error = JsError::class(&[PI_NATIVE_UNCERTAIN], message).with("operation", operation);
    match cause {
        Some(cause) => error.with_cause(cause),
        None => error,
    }
}

/// `{ lines, placement }`
pub(crate) fn widget_value(lines: &[String], placement: &str) -> Value {
    json!({ "lines": lines, "placement": placement })
}
