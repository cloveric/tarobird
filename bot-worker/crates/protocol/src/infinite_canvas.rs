//! `src/client-protocol/infinite-canvas.ts`
use tb_js::z::Schema;
use tb_js::{JsError, Res, Value, json, schema, z};

/// Compatible with basketikun/infinite-canvas Canvas Agent protocol v12 (MIT).
pub const CANVAS_AGENT_HOST_CAPABILITY: &str = "canvas.agent.v1";

schema! {
    fn record_schema() = z::record(z::string(), z::unknown());
    fn position_schema() = z::object([("x", z::number()), ("y", z::number())]);
    fn viewport_schema() = z::object([("x", z::number()), ("y", z::number()), ("k", z::number())]);
    /// Native v12 tools accept built-in node types. Bundled UI contributions use
    /// separate namespaced identifiers that are not exposed as Agent node types.
    fn node_type_schema() = z::choice(["image", "text", "video", "audio", "group"]);
    fn node_patch_schema() = z::object([
        ("title", z::string().optional()),
        ("position", position_schema().optional()),
        ("width", z::number().optional()),
        ("height", z::number().optional()),
        ("metadata", record_schema().optional()),
    ])
    .strict();
    fn generation_mode_schema() = z::choice(["text", "image", "video", "audio"]);
}

pub const CANVAS_TOOL_NAMES: [&str; 13] = [
    "canvas_get_state",
    "canvas_get_nodes",
    "canvas_list_models",
    "canvas_apply_ops",
    "canvas_list_references",
    "canvas_insert_media",
    "canvas_view_image",
    "canvas_create_text_nodes",
    "canvas_create_generation_flow",
    "generation_get_status",
    "prompts_search",
    "assets_list",
    "assets_add",
];

schema! {
    pub fn canvas_op_schema() = z::tagged(
        "type",
        [
            z::object([
                ("type", z::literal("add_node")),
                ("nodeType", node_type_schema().optional()),
                ("id", z::string().optional()),
                ("title", z::string().optional()),
                ("x", z::number().optional()),
                ("y", z::number().optional()),
                ("width", z::number().optional()),
                ("height", z::number().optional()),
                ("position", position_schema().optional()),
                ("metadata", record_schema().optional()),
            ])
            .passthrough(),
            z::object([
                ("type", z::literal("update_node")),
                ("id", z::string()),
                ("patch", node_patch_schema().optional()),
                ("metadata", record_schema().optional()),
            ])
            .passthrough(),
            z::object([
                ("type", z::literal("move_nodes")),
                (
                    "items",
                    z::array(z::object([
                        ("id", z::string()),
                        ("x", z::number().optional()),
                        ("y", z::number().optional()),
                        ("dx", z::number().optional()),
                        ("dy", z::number().optional()),
                    ]))
                    .min(1),
                ),
            ]),
            z::object([
                ("type", z::literal("group_nodes")),
                ("ids", z::array(z::string()).min(1)),
                ("title", z::string().optional()),
                ("id", z::string().optional()),
            ]),
            z::object([("type", z::literal("ungroup_nodes")), ("ids", z::array(z::string()).min(1))]),
            z::object([("type", z::literal("set_group_members")), ("groupId", z::string()), ("nodeIds", z::array(z::string()))]),
            z::object([("type", z::literal("delete_node")), ("id", z::string().optional()), ("ids", z::array(z::string()).optional())])
                .passthrough(),
            z::object([
                ("type", z::literal("delete_connections")),
                ("id", z::string().optional()),
                ("ids", z::array(z::string()).optional()),
                ("all", z::boolean().optional()),
            ])
            .passthrough(),
            z::object([
                ("type", z::literal("connect_nodes")),
                ("id", z::string().optional()),
                ("fromNodeId", z::string()),
                ("toNodeId", z::string()),
            ])
            .passthrough(),
            z::object([("type", z::literal("set_viewport")), ("viewport", viewport_schema())]).passthrough(),
            z::object([("type", z::literal("select_nodes")), ("ids", z::array(z::string()))]).passthrough(),
            z::object([
                ("type", z::literal("run_generation")),
                ("nodeId", z::string()),
                ("mode", generation_mode_schema().optional()),
                ("prompt", z::string().optional()),
            ])
            .passthrough(),
        ],
    );
    fn text_node_schema() = z::object([
        ("text", z::string()),
        ("title", z::string().optional()),
        ("x", z::number().optional()),
        ("y", z::number().optional()),
        ("width", z::number().optional()),
        ("height", z::number().optional()),
    ]);
    fn generation_options_schema() = z::object([
        ("model", z::string().optional()),
        ("size", z::string().optional()),
        ("quality", z::string().optional()),
        ("count", z::number().optional()),
        ("seconds", z::string().optional()),
        ("vquality", z::string().optional()),
        ("generateAudio", z::string().optional()),
        ("watermark", z::string().optional()),
        ("videoMode", z::string().optional()),
        ("audioVoice", z::string().optional()),
        ("audioFormat", z::string().optional()),
        ("audioSpeed", z::string().optional()),
        ("audioInstructions", z::string().optional()),
    ]);
}

pub fn canvas_tool_input_schemas() -> [(&'static str, Schema); 13] {
    [
        (
            "canvas_get_state",
            z::object([
                ("ids", z::array(z::string()).optional()),
                ("types", z::array(node_type_schema()).optional()),
                ("selectedOnly", z::boolean().optional()),
                ("groupId", z::string().optional()),
                ("keyword", z::string().optional()),
                ("includeConnections", z::boolean().optional()),
                ("offset", z::number().int().min(0).optional()),
            ]),
        ),
        ("canvas_get_nodes", z::object([("ids", z::array(z::string()).min(1).max(50))])),
        ("canvas_list_models", z::object([("capability", generation_mode_schema().optional()), ("keyword", z::string().optional())])),
        ("canvas_apply_ops", z::object([("ops", z::array(canvas_op_schema()).max(200))])),
        ("canvas_list_references", z::object([])),
        (
            "canvas_insert_media",
            z::object([
                ("assetId", z::string().optional()),
                ("storageKey", z::string().optional()),
                ("title", z::string().optional()),
                ("x", z::number().optional()),
                ("y", z::number().optional()),
            ]),
        ),
        ("canvas_view_image", z::object([("nodeId", z::string().optional()), ("storageKey", z::string().optional())])),
        (
            "canvas_create_text_nodes",
            z::object([
                ("items", z::array(text_node_schema()).min(1)),
                ("x", z::number().optional()),
                ("y", z::number().optional()),
                ("gap", z::number().optional()),
                ("direction", z::choice(["row", "column"]).optional()),
            ]),
        ),
        (
            "canvas_create_generation_flow",
            z::object([
                ("prompt", z::string()),
                ("title", z::string().optional()),
                ("x", z::number().optional()),
                ("y", z::number().optional()),
                ("referenceNodeIds", z::array(z::string()).optional()),
                ("mode", generation_mode_schema().optional()),
                ("autoRun", z::boolean().optional()),
            ])
            .merge(&generation_options_schema()),
        ),
        (
            "generation_get_status",
            z::object([
                ("scope", z::choice(["all", "canvas", "image", "video"]).optional()),
                ("taskId", z::string().optional()),
                ("nodeIds", z::array(z::string()).optional()),
                ("limit", z::number().optional()),
            ]),
        ),
        (
            "prompts_search",
            z::object([
                ("keyword", z::string().optional()),
                ("category", z::string().optional()),
                ("tags", z::array(z::string()).optional()),
                ("page", z::number().optional()),
                ("pageSize", z::number().optional()),
            ]),
        ),
        (
            "assets_list",
            z::object([
                ("ids", z::array(z::string()).optional()),
                ("includeContent", z::boolean().optional()),
                ("kind", z::choice(["all", "text", "image", "video"]).optional()),
                ("keyword", z::string().optional()),
                ("page", z::number().optional()),
                ("pageSize", z::number().optional()),
            ]),
        ),
        (
            "assets_add",
            z::object([
                ("kind", z::choice(["text", "image"])),
                ("title", z::string()),
                ("content", z::string().optional()),
                ("imageUrl", z::string().optional()),
                ("source", z::string().optional()),
                ("note", z::string().optional()),
            ]),
        ),
    ]
}

pub fn is_canvas_tool_name(name: &str) -> bool {
    CANVAS_TOOL_NAMES.contains(&name)
}

/// `name` must be one of `CANVAS_TOOL_NAMES`; missing arguments mean `{}`.
pub fn parse_canvas_tool_input(name: &str, raw: Option<&Value>) -> Res<Value> {
    let Some((_, schema)) = canvas_tool_input_schemas().into_iter().find(|(known, _)| *known == name) else {
        return Err(JsError::type_error("Cannot read properties of undefined (reading 'parse')"));
    };
    schema.parse(raw.filter(|raw| !raw.is_null()).unwrap_or(&json!({})))
}
