//! `src/gateway/app-tools.ts`: the App's own tools of one turn.
use std::cell::Cell;
use std::rc::Rc;

use tb_core_api::MediaKind;
use tb_engine_api::{AppPlatformTools, ToolCall, ToolCallResult};
use tb_engine_kit::Env;
use tb_engine_kit::app_artifact_args::artifact_args;
use tb_js::fs::{Flag, mkdir_all, write};
use tb_js::hash::{sha256_hex, uuid};
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortSignal, Promise, Res, Snapshot, Value, obj, path, schema, warn, z};
use tb_media::message_normalizer::build_core_conversation_key;
use tb_protocol::attachment_mime::attachment_mime;
use tb_protocol::infinite_canvas::{is_canvas_tool_name, parse_canvas_tool_input};
use tb_protocol::plugin_agent::plugin_agent_id_schema;
use tb_protocol::workbench::{workbench_request_schema, workbench_request_shape_error};
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType, append_timeline_event};

use crate::agent_instructions::{
    APP_CAPABILITIES, AppCapability, AppInstructionOptions, app_agent_instructions, app_capability_instructions, app_turn_instructions,
};
use crate::app_batch::deliver_app_batch;
use crate::app_channel::{AppToolChannel, LiveChannel, ReceiptRunner};
use crate::app_delivery::{AppDeliveryCache, AppDeliveryReceipt, app_artifact_key, read_unchanged};
use crate::app_tool_definitions::{ToolContract, newest_contract, registered_contract};
use crate::app_tool_registration::AppToolRegistration;
use crate::app_widget::deliver_app_widget;
use crate::channel::{ARTIFACT_UPLOAD_ERROR, ArtifactBatch, GatewayArtifact};
use crate::receipts::ReceiptResult;
use crate::transport::Json;
use crate::widget_policy::widgets_enabled;
use tb_media::agent_instructions_core::{cloud_asr_agent_instruction, local_asr_agent_instruction};
use tb_media::delivery_preflight::{CoreDeliveryPreflightInput, preflight_core_delivery_path, resolve_core_delivery_roots};
use tb_media::workbench_image::read_workbench_image;

#[derive(Clone)]
pub struct AppToolsInput {
    pub channel: Rc<dyn AppToolChannel>,
    pub receipts: Rc<dyn ReceiptRunner>,
    pub state_dir: String,
    pub conversation_id: String,
    pub signal: AbortSignal,
    pub reply_to: Option<String>,
    pub request_output_dir: Option<String>,
    pub workspace_override: Option<String>,
    pub group_workspaces: Vec<String>,
    pub options: AppInstructionOptions,
    pub turn_instructions: Option<String>,
    pub execution_instructions: Option<String>,
    pub turn_text: Option<String>,
    pub on_delivered: Option<Rc<dyn Fn(AppDeliveryReceipt)>>,
    pub suppress_delivery: bool,
    /// Temporary side outputs have no main-chat audit records or durable transcript.
    pub ephemeral: bool,
    /// Pass the same one to every set of tools of a user turn.
    pub delivery_cache: Option<AppDeliveryCache>,
}

impl AppToolsInput {
    pub fn new(
        channel: Rc<dyn AppToolChannel>,
        receipts: Rc<dyn ReceiptRunner>,
        state_dir: impl Into<String>,
        conversation_id: impl Into<String>,
        signal: AbortSignal,
    ) -> Self {
        Self {
            channel,
            receipts,
            state_dir: state_dir.into(),
            conversation_id: conversation_id.into(),
            signal,
            reply_to: None,
            request_output_dir: None,
            workspace_override: None,
            group_workspaces: Vec::new(),
            options: AppInstructionOptions::default(),
            turn_instructions: None,
            execution_instructions: None,
            turn_text: None,
            on_delivered: None,
            suppress_delivery: false,
            ephemeral: false,
            delivery_cache: None,
        }
    }

    pub(crate) fn preflight(&self) -> CoreDeliveryPreflightInput {
        CoreDeliveryPreflightInput {
            state_dir: Some(self.state_dir.clone()),
            request_output_dir: self.request_output_dir.clone(),
            workspace_override: self.workspace_override.clone(),
            group_workspaces: self.group_workspaces.clone(),
            explicit_allowed_roots: Vec::new(),
        }
    }
}

/// What all tools of one turn share, whichever contract their session has.
pub(crate) struct Turn {
    pub input: AppToolsInput,
    pub widgets_enabled: bool,
    pub publications: AppDeliveryCache,
    context: Snapshot,
}

pub(crate) fn reply(value: Value) -> Res<ToolCallResult> {
    Ok(ToolCallResult { text: stringify(&value), is_error: false })
}

pub(crate) fn refusal(value: Value) -> Res<ToolCallResult> {
    Ok(ToolCallResult { text: stringify(&value), is_error: true })
}

fn refuse(error: &str) -> Res<ToolCallResult> {
    refusal(obj! { "error": error })
}

/// The publication stored under `key`. Definite upload failures may be
/// repaired and do not count. Uncertain publishes stay cached so a fresh call
/// ID cannot duplicate the side effect.
pub(crate) fn publication(cache: &AppDeliveryCache, key: &str) -> Option<Promise<Value>> {
    let found = cache.borrow().get(key).cloned()?;
    if matches!(found.peek(), Some(Err(error)) if error.is(ARTIFACT_UPLOAD_ERROR)) {
        cache.borrow_mut().remove(key);
        return None;
    }
    Some(found)
}

/// The timeline is for diagnosis only: a file that was sent stays sent.
pub(crate) async fn record_accepted_file(turn: &Turn, path: &str, bytes: &Value, kind: &str, message_id: &str, via: &str) {
    if turn.input.ephemeral {
        return;
    }
    let metadata = obj! { "path": path, "fileBytes": bytes, "kind": kind, "messageId": message_id, "via": via };
    let event = TimelineEvent {
        channel: Some(TimelineChannel::Gateway),
        conversation_key: Some(build_core_conversation_key(&turn.input.conversation_id, None)),
        outcome: Some("success".to_owned()),
        metadata: metadata.as_object().cloned(),
        ..TimelineEvent::new(TimelineEventType::FileAccepted)
    };
    if let Err(error) = append_timeline_event(&turn.input.state_dir, event).await {
        warn!("Failed to persist timeline event: {}", error.message());
    }
}

/// The tools of one turn. New sessions on a Host announcing plugin.agent.v1 get
/// v16 (adds app_plugin_agent), Hosts with only canvas.agent.v1 get v15, and
/// older Hosts keep v13. v1-v15 stay resumable.
///
/// A persistent CLI's stdio reader may still run in the first turn's async
/// context. The caller's context is captured here once, for every later call.
pub fn create_app_platform_tools(input: AppToolsInput) -> AppPlatformTools {
    let enabled = input.options.widgets_enabled.unwrap_or_else(widgets_enabled);
    let live = input.channel.live();
    let contract = newest_contract(live.is_some_and(LiveChannel::supports_canvas_agent), live.is_some_and(LiveChannel::supports_plugin_agent), !enabled);
    let publications = input.delivery_cache.clone().unwrap_or_default();
    Rc::new(Turn { input, widgets_enabled: enabled, publications, context: Snapshot::current() }).tools(contract)
}

impl Turn {
    fn tools(self: Rc<Self>, contract: Rc<ToolContract>) -> AppPlatformTools {
        let input = &self.input;
        let options = Rc::new(AppInstructionOptions {
            native_delivery: true,
            native_batch_delivery: contract.version != 1,
            native_widgets: contract.version >= 4 && !contract.minimal,
            widgets_enabled: Some(self.widgets_enabled),
            ..input.options.clone()
        });
        let mut instructions = app_agent_instructions(&options);
        if input.suppress_delivery {
            instructions.push('\n');
            instructions.push_str("This scheduled run is muted: keep artifacts locally; do not publish attachments or emit delivery directives.");
        }
        let given = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
        let topics = given(&input.turn_text).and_then(|text| app_turn_instructions(&text, &options));
        let turn_instructions: Vec<String> = [given(&input.turn_instructions), topics].into_iter().flatten().collect();
        // Codex persists dynamic tools with NEW threads. /resume of an older thread
        // must keep the compatible contract; never reset history to install tools.
        let known = {
            let turn = self.clone();
            Rc::new(move |id: String| {
                let turn = turn.clone();
                async move { registered_contract(&AppToolRegistration::new(&turn.input.state_dir, &id).read().await.ok()??) }
            })
        };
        let (is_known, turn, own, caller) = (known.clone(), self.clone(), contract.clone(), self.clone());
        AppPlatformTools {
            background_artifact_signal: None,
            codex_background_artifacts: None,
            definitions: contract.definitions.clone(),
            instructions,
            turn_instructions: Some(turn_instructions.join("\n\n")).filter(|text| !text.is_empty()),
            execution_instructions: input.execution_instructions.clone(),
            is_registered: Rc::new(move |id| {
                let known = is_known(id);
                Box::pin(async move { Ok(known.await.is_some()) })
            }),
            for_session: Some(Rc::new(move |id| {
                let (known, turn) = (known(id), turn.clone());
                Box::pin(async move { Ok(known.await.map(|contract| turn.tools(contract))) })
            })),
            register: Rc::new({
                let state_dir = input.state_dir.clone();
                move |id| {
                    let (registration, own) = (AppToolRegistration::new(&state_dir, &id), own.clone());
                    Box::pin(async move { registration.write(&own.digest).await })
                }
            }),
            // The work starts with the call and ends by itself, also when an
            // engine no longer waits for the answer.
            call: Rc::new(move |call| {
                let work = caller.clone().call(contract.clone(), options.clone(), call);
                Box::pin(Promise::start(caller.context.bind(work)))
            }),
        }
    }

    async fn call(self: Rc<Self>, contract: Rc<ToolContract>, options: Rc<AppInstructionOptions>, call: ToolCall) -> Res<ToolCallResult> {
        let input = &self.input;
        let signal = AbortSignal::any([input.signal.clone(), call.abort_signal.clone()]);
        if signal.is_aborted() {
            return refuse("turn_ended");
        }
        match (call.name.as_str(), contract.version) {
            ("app_plugin_agent", 16..) => self.plugin_agent(&call.arguments, &signal).await,
            ("app_canvas_agent", 15..) => self.canvas_agent(&call.arguments, &signal).await,
            ("app_workbench", 6..) => self.workbench(&call.arguments, &signal).await,
            ("app_capability", _) => self.capability(&call.arguments, &options).await,
            ("app_show_widget", 4..) if input.suppress_delivery => refuse("delivery_disabled"),
            ("app_show_widget", 4..) if input.channel.live().is_none() => refuse("widget_delivery_unavailable"),
            ("app_show_widget", 4..) => deliver_app_widget(self, call, signal).await,
            ("app_send_file", _) | ("app_send_batch", 2..) if input.suppress_delivery => refusal(obj! {
                "error": "delivery_disabled",
                "hint": "This scheduled run is muted. Keep generated artifacts locally; do not send them or emit delivery directives."
            }),
            ("app_send_batch", 2..) => deliver_app_batch(self, call, signal).await,
            ("app_send_file", _) => deliver_app_file(self, call, signal).await,
            _ => refuse("unknown_app_tool"),
        }
    }

    /// Whether the tools that act in the user's App are out of reach.
    fn outside_user_turn(&self) -> bool {
        self.input.suppress_delivery || self.input.ephemeral
    }

    async fn plugin_agent(&self, arguments: &Value, signal: &AbortSignal) -> Res<ToolCallResult> {
        if self.outside_user_turn() {
            return refuse("plugin_agent_user_turn_required");
        }
        let Some(args) = plugin_agent_args().ok(arguments) else { return refuse("invalid_plugin_agent_request") };
        let (action, tool) = (&args["action"], args.str_prop("tool"));
        let calls = action == "call_tool";
        if calls && tool.is_none() {
            return refuse("plugin_agent_tool_required");
        }
        let Some(channel) = self.input.channel.live() else { return refuse("plugin_agent_unavailable") };
        let (plugin_id, tab_id) = (args.str_prop("pluginId"), args.str_prop("tabId"));
        let result = match tool {
            Some(tool) if calls => channel.plugin_agent_call(tool, tool_arguments(&args), plugin_id, tab_id, signal).await,
            _ if action == "list_sessions" => channel.plugin_agent_sessions(signal).await,
            _ => channel.plugin_agent_tools(plugin_id, tab_id, signal).await,
        };
        outcome(obj! { "action": action, "tool" ?: tool.filter(|_| calls) }, result)
    }

    async fn canvas_agent(&self, arguments: &Value, signal: &AbortSignal) -> Res<ToolCallResult> {
        if self.outside_user_turn() {
            return refuse("canvas_agent_user_turn_required");
        }
        let Some(args) = canvas_agent_args().ok(arguments) else { return refuse("invalid_canvas_agent_request") };
        let tool = args.str_prop("tool").unwrap_or("");
        let Some(channel) = self.input.channel.live() else { return refuse("canvas_agent_unavailable") };
        let result = if tool == "canvas_list_tools" {
            channel.canvas_agent_tools(signal).await
        } else if !is_canvas_tool_name(tool) {
            return refuse("canvas_unknown_tool");
        } else {
            let Ok(checked) = parse_canvas_tool_input(tool, args.prop("arguments")) else {
                return refusal(obj! { "error": "invalid_canvas_tool_arguments", "tool": tool });
            };
            channel.canvas_agent_call(tool, checked, args.str_prop("projectId"), signal).await
        };
        outcome(obj! { "tool": tool }, result)
    }

    async fn workbench(&self, arguments: &Value, signal: &AbortSignal) -> Res<ToolCallResult> {
        if self.outside_user_turn() {
            return refuse("workbench_user_turn_required");
        }
        let Some(channel) = self.input.channel.live() else { return refuse("workbench_unavailable") };
        let Some(request) = workbench_args().ok(arguments) else { return refuse("invalid_workbench_request") };
        let operation = request.str_prop("operation").unwrap_or("");
        if let Some(error) = workbench_request_shape_error(&request) {
            let hint = match error {
                "invalid_workbench_source" => {
                    "Unwrap the publication receipt and use its source:{messageId,blockIndex,version}; chart.update also needs previousSource. Read app_capability topic=widgets. No command or file upload was dispatched."
                }
                "design_canvas_removed" => CANVAS_REMOVED_HINT,
                _ if operation.starts_with("design.") => {
                    "Design requests use the exact payload in app_capability topic=browser; design.publish needs expectedRevision from the latest design.read. Nothing was dispatched."
                }
                _ => {
                    "Markdown requests use the exact payload in app_capability topic=browser; replace/patch/undo/redo need expectedRevision from the latest markdown.read. Nothing was dispatched."
                }
            };
            return refusal(obj! { "requestId": request["requestId"], "status": "not_executed", "error": error, "hint": hint });
        }
        let dispatched = Cell::new(false);
        match self.run_workbench(channel, &request, signal, &dispatched).await {
            Ok(result) => Ok(result),
            Err(error) => {
                let code = error.message();
                let (status, hint) = workbench_failure(code, operation, dispatched.get());
                refusal(obj! { "requestId": request["requestId"], "status": status, "error": code, "hint": hint })
            }
        }
    }

    async fn run_workbench(&self, channel: &dyn LiveChannel, request: &Value, signal: &AbortSignal, dispatched: &Cell<bool>) -> Res<ToolCallResult> {
        let mut command = request.as_object().cloned().unwrap_or_default();
        command.shift_remove("imagePath");
        if let Some(image) = request.str_prop("imagePath").filter(|image| !image.is_empty()) {
            if request["operation"] != "image.insert" {
                return refuse("workbench_image_insert_required");
            }
            let image = read_workbench_image(image, &self.input.preflight(), false, &Env::current()).await?;
            let attachment_id = channel.workbench_image(image, signal).await?;
            let mut payload = request.obj_prop("payload").cloned().unwrap_or_default();
            if payload.get("attachmentId").is_some_and(|given| given.truthy() && *given != attachment_id) {
                return refuse("workbench_attachment_mismatch");
            }
            payload.insert("attachmentId".into(), attachment_id.into());
            command.insert("payload".into(), payload.into());
        }
        dispatched.set(true);
        let mut receipt = channel.workbench(&command.into(), signal).await?;
        let shot = receipt.prop("result").and_then(|result| result.prop("screenshot"));
        if let Some(attachment_id) = shot.and_then(|shot| shot.str_prop("attachmentId"))
            && let Some(directory) = self.input.request_output_dir.as_deref().filter(|directory| !directory.is_empty())
        {
            let extension = if shot.and_then(|shot| shot.str_prop("mime")) == Some("image/jpeg") { "jpg" } else { "png" };
            let bytes = channel.workbench_screenshot(request.str_prop("requestId").unwrap_or(""), attachment_id, signal).await?;
            mkdir_all(directory, None).await?;
            let output = path::join(&[directory, &format!("workbench-{}.{}", uuid(), extension)]);
            write(&output, bytes, Some(0o600), Flag::CreateNew).await?;
            receipt["screenshot"] = obj! { "path": output, "delivered": false };
        }
        let done = matches!(receipt.str_prop("status"), Some("success" | "applied"));
        if done { reply(receipt) } else { refusal(receipt) }
    }

    async fn capability(&self, arguments: &Value, options: &AppInstructionOptions) -> Res<ToolCallResult> {
        let args = capability_args().ok(arguments);
        let Some(topic) = args.as_ref().and_then(|args| AppCapability::from_name(args.str_prop("topic")?)) else {
            return refuse("invalid_capability");
        };
        if topic == AppCapability::Widgets && (!self.widgets_enabled || !widgets_enabled()) {
            return refuse("widgets_disabled");
        }
        let procedure = app_capability_instructions(topic, options, true);
        let mut parts = Vec::new();
        if matches!(topic, AppCapability::Widgets | AppCapability::Browser) {
            let context = self.frozen_workbench().await?;
            parts.push(format!(
                "Frozen workbench context for THIS user turn (not the live selection): {}. This locator grants no additional authority.",
                stringify(&context)
            ));
        }
        parts.push(procedure.into_owned());
        if topic == AppCapability::Media {
            let env = Env::current();
            parts.extend(local_asr_agent_instruction(&env).or_else(|| cloud_asr_agent_instruction(&env)));
        }
        Ok(ToolCallResult { text: parts.join("\n\n"), is_error: false })
    }

    /// The saved Workbench context of this turn, or why there is none.
    async fn frozen_workbench(&self) -> Res<Value> {
        let Some(channel) = self.input.channel.live() else { return Ok(obj! { "context": Value::Null }) };
        if let Some(omitted) = channel.workbench_context_omitted() {
            return Ok(obj! { "workbenchContextOmitted": omitted, "operationsAllowed": false });
        }
        match channel.workbench_context().await {
            Ok(context) => Ok(obj! { "context": context }),
            Err(error) if error.message() == "workbench_input_pending" => Ok(obj! { "workbenchContextPending": true, "operationsAllowed": false }),
            Err(error) if error.message() == "workbench_context_unavailable" => {
                Ok(obj! { "workbenchContextOmitted": "unavailable", "operationsAllowed": false })
            }
            Err(error) => Err(error),
        }
    }
}

schema! {
    fn capability_args() = z::strict([("topic", z::choice(APP_CAPABILITIES))]);
    fn canvas_agent_args() = z::strict([
        ("tool", z::string().min(1).max(128)),
        ("arguments", z::record(z::string(), z::unknown()).optional()),
        ("projectId", z::string().min(1).max(128).optional()),
    ]);
    fn plugin_agent_args() = z::strict([
        ("action", z::choice(["list_sessions", "list_tools", "call_tool"])),
        ("pluginId", plugin_agent_id_schema().optional()),
        ("tabId", z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "").optional()),
        ("tool", z::string().min(1).max(160).optional()),
        ("arguments", z::record(z::string(), z::unknown()).optional()),
    ]);
    fn workbench_args() = workbench_request_schema().omit(&["contextMessageId"]).extend([("imagePath", z::string().max(4096).optional())]);
    fn saved_file_schema() = z::object([("fingerprint", z::string()), ("error", z::string().optional())]).passthrough();
}

fn tool_arguments(args: &Value) -> Value {
    args.prop("arguments").cloned().unwrap_or_else(|| obj! {})
}

/// `{ ok, ...call, result }` or `{ ok, ...call, error }`
fn outcome(call: Value, result: Res<Json>) -> Res<ToolCallResult> {
    let call = call.as_object().cloned().unwrap_or_default();
    match result {
        Ok(result) => reply(obj! { "ok": true, ..call, "result": &*result }),
        Err(error) => refusal(obj! { "ok": false, ..call, "error": error.message() }),
    }
}

const CANVAS_REMOVED_HINT: &str = "The Baoyu Design canvas has been removed from the Workbench (design_canvas_removed). Do not retry canvas creation or opening. Explain to the user that the Baoyu Design canvas was removed; a canvas project already saved in their App can only be exported by the user, from its tab or from Settings > Workbench files. Workbench PPT remains available with payload:{format:'slides'}. Nothing was dispatched.";

/// What became of a Workbench request that ended with an error, and what the
/// model should do about it.
fn workbench_failure(code: &str, operation: &str, dispatched: bool) -> (&'static str, &'static str) {
    // Channel capability/context failures and these Host rejections cannot
    // have dispatched an App command. Transport failures can, and so can
    // turn/Bot validation, which also runs after an App receipt.
    let not_executed = match code {
        "workbench_context_unavailable" => {
            "This turn has no saved workbench context. Do not reuse a previous target or retry this turn; continue ordinary chat."
        }
        "design_canvas_removed" => CANVAS_REMOVED_HINT,
        "workbench_input_pending" => {
            "Nothing was dispatched: a newer user input reached this turn but is not yet proven read by you, so its App is unknown. Retry shortly with the same requestId and identical arguments; never pass an explicit opener target."
        }
        // design.open has exactly one possible target: this turn's sending App.
        "workbench_open_target_required" | "workbench_open_target_mismatch" | "workbench_open_target_unavailable" => {
            "Nothing was dispatched. design.open can only open the Workbench of the App chat that sent the latest adopted input of THIS turn (always omit target). That App did not freeze an opener, has left this chat or closed the panel since. Never open another device or window; ask the user to open Design in the App or resend from it."
        }
        "workbench_slides_host_update_required"
        | "workbench_markdown_host_update_required"
        | "workbench_design_host_update_required"
        | "workbench_design_open_host_update_required"
        | "workbench_design_suite_host_update_required" => {
            "This Host is too old for Bot access to this workbench content. Nothing was dispatched; tell the user to update the Host. The user can still edit locally; whiteboard, chart and browser operations are unaffected."
        }
        "workbench_target_required" => {
            "No App command was dispatched. List this conversation's targets, choose the intended tab, and retry with its exact target (deviceId/windowId/tabId)."
        }
        // The Host throws these only before it records or dispatches anything.
        "workbench_busy" => {
            "Nothing was dispatched: the Host's Workbench command capacity is currently full. Retry later with the same requestId and identical arguments."
        }
        "workbench_target_closed" | "workbench_app_unavailable" | "workbench_target_ambiguous" | "workbench_capability_unsupported" => {
            "Nothing was dispatched: the requested App target is closed, unavailable, ambiguous or lacks this capability. Never switch to another target automatically; recheck this turn's frozen context or list targets, and ask the user if the intended one is gone."
        }
        _ if !dispatched => "No workbench command was dispatched. Resolve the file/upload problem and retry the same requestId.",
        // A read's durable receipt keeps only a summary, so replaying its ID
        // cannot return content. Reads have no side effects: fresh content
        // needs a new ID. Writes keep their ID and are only reconciled.
        _ => {
            let read_only = matches!(
                operation,
                "design.read" | "design.comments.read" | "design.history.list" | "design.history.diff" | "markdown.read" | "whiteboard.read" | "tabs.list"
            );
            let hint = if read_only {
                "This read has no side effects. For fresh content, issue it again in this same turn with a new requestId and the same exact target; it still needs this turn's authorization and that target, never another one. A replayed read receipt may omit its result, which does not mean the content is empty. This never applies to writes or browser actions."
            } else {
                "Do not replay with a new requestId. Reconcile the existing operation."
            };
            return ("unknown", hint);
        }
    };
    ("not_executed", not_executed)
}

/// Checked arguments for one file.
pub(crate) struct Artifact {
    pub path: String,
    pub kind: MediaKind,
    pub caption: Option<String>,
}

impl Artifact {
    /// `args` has passed `artifact_args`.
    pub fn new(args: &Value) -> Self {
        Self {
            path: args.str_prop("path").unwrap_or("").to_owned(),
            kind: match args.str_prop("kind") {
                Some("image") => MediaKind::Image,
                Some("audio") => MediaKind::Audio,
                Some("video") => MediaKind::Video,
                _ => MediaKind::File,
            },
            caption: args.str_prop("caption").map(str::to_owned),
        }
    }

    fn key(&self, conversation_id: &str, real_path: &str, sha256: &str) -> String {
        app_artifact_key(conversation_id, real_path, sha256, self.kind.as_str(), self.caption.as_deref())
    }
}

struct FileDelivery {
    turn: Rc<Turn>,
    artifact: Rc<Artifact>,
    fingerprint: String,
    message_id: String,
    signal: AbortSignal,
    on_activity: Option<Rc<dyn Fn()>>,
    /// From here on an error may mean that the message is visible.
    sending: Cell<bool>,
}

async fn deliver_app_file(turn: Rc<Turn>, call: ToolCall, signal: AbortSignal) -> Res<ToolCallResult> {
    let Some(args) = artifact_args().ok(&call.arguments) else {
        return refusal(obj! { "error": "invalid_file_arguments", "expected": "absolute path, kind, optional caption; no recipient override" });
    };
    let artifact = Rc::new(Artifact::new(&args));
    let fingerprint = sha256_hex(stringify(&args));
    let key = format!("app-file:{}:{}:{}", turn.input.conversation_id, call.session_id, call.call_id);
    let delivery = FileDelivery {
        turn: turn.clone(),
        artifact: artifact.clone(),
        fingerprint: fingerprint.clone(),
        message_id: format!("msg_{}", &sha256_hex(&key)[..32]),
        signal: signal.clone(),
        on_activity: call.on_activity,
        sending: Cell::new(false),
    };
    let ReceiptResult::Done(saved) = turn.input.receipts.run(&key, Box::pin(async move { delivery.run().await })).await? else {
        let error = if signal.is_aborted() { "turn_ended" } else { "delivery_uncertain" };
        return refusal(obj! { "error": error, "hint": "Check the conversation before retrying with a new call. This call will not publish twice." });
    };
    let saved = saved_file_schema().parse_opt(saved.as_ref())?.unwrap_or(Value::Null);
    if saved.str_prop("fingerprint") != Some(fingerprint.as_str()) {
        return refuse("tool_call_id_reused_with_different_arguments");
    }
    if saved["delivered"] == true
        && let (Some(message_id), Some(sha256)) = (saved.str_prop("messageId"), saved.str_prop("sha256"))
    {
        let path = saved.str_prop("path").unwrap_or(&artifact.path);
        let key = artifact.key(&turn.input.conversation_id, path, sha256);
        // A durable call replay also seeds the current turn's content cache.
        if publication(&turn.publications, &key).is_none() {
            let mut seed = saved.clone();
            seed["path"] = path.into();
            turn.publications.borrow_mut().insert(key, Promise::resolved(seed));
        }
        if let Some(on_delivered) = &turn.input.on_delivered {
            on_delivered(AppDeliveryReceipt { path: path.to_owned(), message_id: message_id.to_owned(), sha256: sha256.to_owned() });
        }
    }
    let mut public = saved.as_object().cloned().unwrap_or_default();
    public.shift_remove("fingerprint");
    public.shift_remove("path");
    let failed = public.get("error").is_some_and(ValueExt::truthy);
    if failed { refusal(public.into()) } else { reply(public.into()) }
}

impl FileDelivery {
    async fn run(self) -> Res<Value> {
        let error = match self.publish().await {
            Ok(result) => return Ok(result),
            Err(error) => error,
        };
        let upload = error.is(ARTIFACT_UPLOAD_ERROR);
        if self.sending.get() && !upload {
            return Err(error);
        }
        let ended = self.signal.is_aborted();
        let code = if ended {
            "turn_ended"
        } else if upload {
            error.message()
        } else {
            "read-error"
        };
        let hint = if code == "too-large" {
            "The Hub rejected the file size. Reduce it or check the Hub upload limit, then use a new call ID."
        } else {
            "No message was published. Correct the file or connection and retry with a new call ID."
        };
        Ok(obj! {
            "fingerprint": self.fingerprint.as_str(), "error": code, "published": false, "retryable": !ended, "hint": hint,
            "status" ?: error.get("status").filter(|status| upload && status.truthy())
        })
    }

    async fn publish(&self) -> Res<Value> {
        let input = &self.turn.input;
        let fingerprint = self.fingerprint.as_str();
        self.signal.throw_if_aborted()?;
        let roots = resolve_core_delivery_roots(&input.preflight(), &Env::current()).await;
        let checked = match preflight_core_delivery_path(&self.artifact.path, &roots).await {
            Ok(checked) => checked,
            Err(rejected) => {
                return Ok(obj! {
                    "fingerprint": fingerprint, "error": rejected.reason.as_str(), "published": false, "workspaceRoot" ?: rejected.workspace_root
                });
            }
        };
        if checked.file_bytes == 0 {
            let hint = "The Hub does not accept empty attachments. Write the file contents before sending.";
            return Ok(obj! { "fingerprint": fingerprint, "error": "empty_file", "published": false, "hint": hint });
        }
        let content = read_unchanged(&checked.real_path, checked.file_bytes, &checked.file_identity, Some(&self.signal)).await?;
        let Some(content) = content else {
            return Ok(obj! { "fingerprint": fingerprint, "error": "file_changed", "published": false });
        };
        self.signal.throw_if_aborted()?;
        let name = path::basename(&checked.real_path).to_owned();
        let mime = attachment_mime(&name);
        if self.artifact.kind == MediaKind::Image && !mime.starts_with("image/") {
            return Ok(obj! { "fingerprint": fingerprint, "error": "unsupported_image_type", "hint": "Use kind=file for this format." });
        }
        let key = self.artifact.key(&input.conversation_id, &checked.real_path, &content.sha256);
        self.sending.set(true);
        let sent = publication(&self.turn.publications, &key).unwrap_or_else(|| {
            let (kind, sha256, size) = (self.artifact.kind, content.sha256, Value::from(content.bytes.len()));
            let message = ArtifactBatch {
                conversation_id: input.conversation_id.clone(),
                message_id: self.message_id.clone(),
                reply_to: input.reply_to.clone(),
                artifacts: vec![GatewayArtifact { bytes: content.bytes, name: name.clone(), mime: mime.to_owned(), kind, caption: None }],
                caption: self.artifact.caption.clone(),
                signal: self.signal.clone(),
                on_activity: self.on_activity.clone(),
            };
            let (turn, path) = (self.turn.clone(), checked.real_path);
            let sent = Promise::start(async move {
                let message_id = turn.input.channel.send_artifact(message).await?;
                record_accepted_file(&turn, &path, &size, kind.as_str(), &message_id, "app_send_file").await;
                Ok(obj! { "delivered": true, "path": path, "messageId": message_id, "name": name, "size": size, "sha256": sha256 })
            });
            self.turn.publications.borrow_mut().insert(key, sent.clone());
            sent
        });
        let mut result = sent.await?;
        result["fingerprint"] = fingerprint.into();
        Ok(result)
    }
}
