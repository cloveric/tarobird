//! The tool definitions of `src/gateway/app-tools.ts`, in every version ever
//! given to an engine. Engines store the exact set with a session and resume it
//! by its digest, so each version stays byte for byte as it is: extend the
//! contract only through a new one.
use std::rc::Rc;

use tb_engine_api::ToolDefinition;
use tb_js::hash::sha256_hex;
use tb_js::json::stringify;
use tb_js::{Value, obj};
use tb_protocol::infinite_canvas::CANVAS_TOOL_NAMES;
use tb_protocol::workbench::WORKBENCH_OPERATIONS;

use crate::agent_instructions::APP_CAPABILITIES;
use crate::app_batch::batch_definition;
use crate::app_widget::{WidgetContract, widget_definition};

pub fn definition(name: &str, description: &str, input_schema: Value) -> ToolDefinition {
    let Value::Object(input_schema) = input_schema else { unreachable!("an object literal") };
    ToolDefinition { name: name.to_owned(), description: description.to_owned(), input_schema }
}

pub fn text_property(description: &str) -> Value {
    obj! { "type": "string", "description": description }
}

pub fn kind_property() -> Value {
    obj! { "type": "string", "enum": ["file", "image", "audio", "video"] }
}

/// v3 on: persisted v1/v2 schemas remain compatible; updating the policy never
/// resets a native thread.
pub const PERMISSION_AWARE_PATH: &str =
    "Absolute readable artifact path. Full-access Bots allow external paths by default; other modes require an allowed workspace/output path.";

fn file_definition(permission_aware: bool) -> ToolDefinition {
    let path = if permission_aware { PERMISSION_AWARE_PATH } else { "Absolute path inside this Bot's workspace or current output directory." };
    let properties = obj! {
        "path": text_property(path),
        "kind": kind_property(),
        "caption": text_property("Optional text published together with the attachment.")
    };
    definition(
        "app_send_file",
        "Deliver a verified local artifact and optional caption to the current App conversation. Returns a delivery receipt. Never send the same artifact again using text markers.",
        obj! { "type": "object", "properties": properties, "required": ["path", "kind"], "additionalProperties": false },
    )
}

fn capability_definition(widgets: bool) -> ToolDefinition {
    let topics = if widgets { &APP_CAPABILITIES[..] } else { &APP_CAPABILITIES[..6] };
    definition(
        "app_capability",
        "Read App procedures on demand: files, Google documents, speech/transcription, browsers, schedules or native questions. This tool provides guidance and performs no action.",
        obj! {
            "type": "object", "properties": obj! { "topic": obj! { "type": "string", "enum": topics } }, "required": ["topic"],
            "additionalProperties": false
        },
    )
}

/// The operation lists grew in this order; `WORKBENCH_OPERATIONS` keeps it.
const V6_OPERATIONS: usize = 10;
const V7_OPERATIONS: usize = 16;
const V9_OPERATIONS: usize = 19;
const V10_OPERATIONS: usize = 20;

fn workbench_definition(version: u8) -> ToolDefinition {
    let (operations, description) = match version {
        6 => (
            V6_OPERATIONS,
            "Operate the current user's trusted App workbench (whiteboard, chart or browser). Requires a live App; a successful receipt is actual App execution. Read before patching and pass expectedRevision; preserve requestId on uncertain results and never automatically replay. Browser payload has action, never arbitrary JavaScript. Does not grant authority beyond the user's task.",
        ),
        7 | 8 => (
            V7_OPERATIONS,
            "Operate the current user's trusted App workbench (whiteboard, markdown note, chart or browser). Requires a live App; a successful receipt is actual App execution. Read before changing and pass expectedRevision; preserve requestId on uncertain results and never automatically replay. Markdown notes are App workbench objects, not local files. Browser payload has action, never arbitrary JavaScript. Does not grant authority beyond the user's task.",
        ),
        9 => (
            V9_OPERATIONS,
            "Operate the current user's App workbench: design canvases, whiteboards, Markdown notes, charts and browser. Read app_capability before use. Design files are local App objects, never Host paths. Read the exact target and revision before changing, preserve requestId on uncertainty. Only applied with saved:true confirms a saved change.",
        ),
        // Adds design.open: open this turn's Workbench on the sending App device.
        10 => (
            V10_OPERATIONS,
            "Operate the current user's App workbench: design canvases, whiteboards, Markdown notes, charts and browser. Read app_capability before use. design.open opens this turn's Workbench on the sending App only when the user asks to use Design. Design files are local App objects, never Host paths. Read the exact target and revision before changing, preserve requestId on uncertainty. Only applied with saved:true confirms a saved change.",
        ),
        // Names the optional Baoyu routes.
        11 => (
            V10_OPERATIONS,
            "Operate the current user's App workbench: Baoyu Design canvases, Baoyu PPT slide decks, whiteboards, Markdown notes, charts and browser. Read app_capability before use. Use Baoyu only when requested or continuing the explicitly selected Baoyu project; ordinary PPT/design requests keep the engine's usual skills. design.open/create payload.format selects canvas (default) or slides. Read exact target and revision before changing; preserve requestId on uncertainty. Only applied with saved:true confirms persistence, not rendered output.",
        ),
        // Exposes the five explicitly selected Baoyu formats.
        12 => (
            WORKBENCH_OPERATIONS.len(),
            "Operate the current user's App workbench. Explicit Baoyu requests select design.open/create payload.format: canvas or slides. Ordinary presentation/design tasks retain the engine's native skills. Read app_capability first; use exact target and revision. Only applied with saved:true confirms persistence; verify actual rendering separately. ADHD never auto-opens.",
        ),
        // Separates the editor destination from the authoring skill.
        _ => (
            WORKBENCH_OPERATIONS.len(),
            "Operate the current user's App workbench: canvases, PPT slide decks, whiteboards, Markdown notes, charts and browser. Workbench is a destination, independent of the authoring skill. PPT requests use the engine's native presentation skill unless the user explicitly selects another. An explicit request to put a PPT in Workbench can use design.open/create payload.format: slides. Read app_capability first, use exact target and revision, and preserve requestId on uncertainty. Only applied with saved:true confirms persistence; verify rendering separately. ADHD never auto-opens.",
        ),
    };
    let text = || obj! { "type": "string" };
    let target = obj! {
        "type": "object", "properties": obj! { "deviceId": text(), "windowId": text(), "tabId": text() }, "required": ["deviceId", "windowId"],
        "additionalProperties": false
    };
    let properties = obj! {
        "imagePath": text_property("Only for image.insert: absolute generated image path, securely uploaded to this conversation before execution. Does not publish a chat attachment."),
        "requestId": text(),
        "operation": obj! { "type": "string", "enum": &WORKBENCH_OPERATIONS[..operations] },
        "target": target,
        "expectedRevision": obj! { "type": "integer", "minimum": 0 },
        "payload": obj! { "type": "object" }
    };
    definition(
        "app_workbench",
        description,
        obj! { "type": "object", "properties": properties, "required": ["requestId", "operation"], "additionalProperties": false },
    )
}

/// v15 on: Infinite Canvas tabs in the active user turn.
fn canvas_agent_definition() -> ToolDefinition {
    let tools: Vec<&str> = CANVAS_TOOL_NAMES.into_iter().chain(["canvas_list_tools"]).collect();
    let properties = obj! {
        "tool": obj! { "type": "string", "enum": tools },
        "arguments": obj! { "type": "object" },
        "projectId": text_property("Optional target canvas project ID returned by canvas_get_state.")
    };
    definition(
        "app_canvas_agent",
        "Read or edit the user's connected Infinite Canvas tab in this conversation via TaroBird Host Canvas Agent (protocol v12). Pass tool (one of the 13 Infinite Canvas tools or canvas_list_tools), optional arguments, and optional projectId. Requires an active user turn.",
        obj! { "type": "object", "properties": properties, "required": ["tool"], "additionalProperties": false },
    )
}

/// v16 on: any user-authorized live plugin tab in this conversation.
fn plugin_agent_definition() -> ToolDefinition {
    let properties = obj! {
        "action": obj! { "type": "string", "enum": ["list_sessions", "list_tools", "call_tool"] },
        "pluginId": text_property("Optional target plugin ID (e.g. tarobird.arcade)."),
        "tabId": text_property("Optional target tab ID when multiple tabs of the same plugin are open."),
        "tool": text_property("Tool name to invoke when action is call_tool."),
        "arguments": obj! { "type": "object", "description": "Tool arguments object when action is call_tool." }
    };
    definition(
        "app_plugin_agent",
        "Inspect or invoke live tools on user-authorized plugin tabs connected to this conversation (e.g. tarobird.arcade live RAM/profile control) via TaroBird Host. Pass action ('list_sessions', 'list_tools', or 'call_tool'), optional pluginId/tabId, and for call_tool pass tool and arguments. Requires an active user turn.",
        obj! { "type": "object", "properties": properties, "required": ["action"], "additionalProperties": false },
    )
}

/// One frozen set of tools.
pub struct ToolContract {
    pub version: u8,
    /// Without widgets.
    pub minimal: bool,
    pub definitions: Rc<Vec<ToolDefinition>>,
    /// SHA-256 of `JSON.stringify(definitions)`; what a session registers.
    pub digest: String,
}

impl ToolContract {
    fn new(version: u8, minimal: bool) -> Self {
        let mut tools = vec![file_definition(version >= 3), capability_definition(version >= 4 && !minimal)];
        if version >= 2 {
            tools.push(batch_definition(version >= 3));
        }
        if version >= 4 && !minimal {
            tools.push(widget_definition(match version {
                4 => WidgetContract::First,
                5..=7 => WidgetContract::Report,
                // v14 was only ever on main, 2026-11-21 to 2026-11-23.
                14 => WidgetContract::Network,
                _ => WidgetContract::Html,
            }));
        }
        if version >= 6 {
            tools.push(workbench_definition(version));
        }
        if version >= 15 {
            tools.push(canvas_agent_definition());
        }
        if version >= 16 {
            tools.push(plugin_agent_definition());
        }
        let digest = sha256_hex(stringify(&tools));
        Self { version, minimal, definitions: Rc::new(tools), digest }
    }
}

/// Every version a session may be registered with. v14 changed only the
/// widget tool: without widgets it is v13.
const VERSIONS: [(u8, bool); 25] = [
    (1, false),
    (2, false),
    (3, false),
    (4, false),
    (5, false),
    (6, false),
    (6, true),
    (7, false),
    (7, true),
    (8, false),
    (9, false),
    (9, true),
    (10, false),
    (10, true),
    (11, false),
    (11, true),
    (12, false),
    (12, true),
    (13, false),
    (13, true),
    (14, false),
    (15, false),
    (15, true),
    (16, false),
    (16, true),
];

fn find(test: impl Fn(&ToolContract) -> bool) -> Option<Rc<ToolContract>> {
    thread_local!(static CONTRACTS: Vec<Rc<ToolContract>> = VERSIONS.map(|(version, minimal)| Rc::new(ToolContract::new(version, minimal))).into());
    CONTRACTS.with(|contracts| contracts.iter().find(|contract| test(contract)).cloned())
}

/// `None` for a version that never existed.
pub fn tool_contract(version: u8, minimal: bool) -> Option<Rc<ToolContract>> {
    find(|contract| contract.version == version && contract.minimal == minimal)
}

/// What a new session gets, by what the Host announces.
pub fn newest_contract(canvas_agent: bool, plugin_agent: bool, minimal: bool) -> Rc<ToolContract> {
    let version = match (plugin_agent, canvas_agent) {
        (true, _) => 16,
        (false, true) => 15,
        (false, false) => 13,
    };
    tool_contract(version, minimal).expect("listed in VERSIONS")
}

pub fn registered_contract(digest: &str) -> Option<Rc<ToolContract>> {
    find(|contract| contract.digest == digest)
}
