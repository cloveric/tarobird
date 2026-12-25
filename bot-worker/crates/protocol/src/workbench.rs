//! `src/client-protocol/workbench.ts`
use tb_js::json::{ValueExt, stringify};
use tb_js::z::Schema;
use tb_js::{Res, Value, json, obj, schema, z};

use crate::as_text;
use crate::widget::{read_report, read_widget};
use crate::workbench_design::workbench_design_error;

pub const WORKBENCH_CAPABILITY: &str = "workbench.v1";
/// Hosts before markdown notes reject unknown registration kinds/capabilities;
/// clients and gateways send markdown only when the Host advertises this.
pub const WORKBENCH_MARKDOWN_CAPABILITY: &str = "workbench.markdown.v1";

schema! {
    pub fn workbench_context_omitted_schema() = z::literal("history_limit");
}

pub const WORKBENCH_MAX_BYTES: usize = 256 * 1024;
pub const WORKBENCH_RESULT_BYTES: usize = 512 * 1024;
/// Markdown notes are local workbench objects (not Host files). Content is
/// bounded in UTF-8 bytes; reads page by JavaScript UTF-16 code units.
pub const WORKBENCH_MARKDOWN_BYTES: usize = 128 * 1024;
pub const WORKBENCH_MARKDOWN_READ_MAX: usize = 32_000;
pub const WORKBENCH_MARKDOWN_EDITS: usize = 64;

schema! {
    fn id() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
    fn revision() = z::number().int().nonnegative().int();
}

fn bounded_json(limit: usize) -> Schema {
    z::json().refine_with(&[], "workbench_payload_too_large", move |value| stringify(value).len() <= limit)
}

schema! {
    pub fn workbench_source_schema() = z::object([("messageId", id()), ("blockIndex", z::number().int().nonnegative().max(255)), ("version", revision())]).strict();
    pub fn workbench_target_schema() = z::object([("deviceId", id()), ("windowId", id()), ("tabId", id().optional())]).strict();
    /// The sending device's design.open opener window; never a tab. When the panel
    /// was closed, target is this same window and authorizes nothing else.
    pub fn workbench_open_target_schema() = z::object([("deviceId", id()), ("windowId", id())]).strict();
    pub fn workbench_context_schema() = z::object([
        ("target", workbench_target_schema()),
        ("openTarget", workbench_open_target_schema().optional()),
        ("kind", z::choice(["whiteboard", "chart", "browser", "markdown", "design"]).optional()),
        ("title", z::string().max(256).optional()),
        ("revision", revision().optional()),
        ("selection", z::array(id()).max(256).optional()),
        ("source", workbench_source_schema().optional()),
        (
            "imageEdit",
            z::object([
                ("requestId", id()),
                ("boardId", id()),
                ("baseRevision", revision()),
                ("originalElementId", id()),
                ("originalAttachmentId", id().optional()),
                ("referenceAttachmentIds", z::array(id()).max(16).optional()),
                ("attachmentIds", z::array(id()).max(16)),
            ])
            .strict()
            .optional(),
        ),
    ])
    .strict();
}

pub const WORKBENCH_OPERATIONS: [&str; 26] = [
    "tabs.list",
    "whiteboard.create",
    "whiteboard.read",
    "whiteboard.patch",
    "whiteboard.undo",
    "whiteboard.redo",
    "chart.open",
    "chart.update",
    "image.insert",
    "browser",
    "markdown.create",
    "markdown.read",
    "markdown.replace",
    "markdown.patch",
    "markdown.undo",
    "markdown.redo",
    "design.create",
    "design.read",
    "design.publish",
    "design.open",
    "design.comments.read",
    "design.comments.reply",
    "design.comments.resolve",
    "design.history.list",
    "design.history.diff",
    "design.restore",
];

schema! {
    fn markdown_text() = z::string().refine_with(&[], "markdown_too_large", |value| as_text(value).len() <= WORKBENCH_MARKDOWN_BYTES);
    pub fn markdown_create_schema() = z::object([("title", z::string().min(1).max(128).optional()), ("content", markdown_text().optional())]).strict();
    pub fn markdown_read_schema() = z::object([
        ("offset", z::number().int().min(0).max(WORKBENCH_MARKDOWN_BYTES as f64).optional()),
        ("limit", z::number().int().min(1).max(WORKBENCH_MARKDOWN_READ_MAX as f64).optional()),
    ])
    .strict();
    pub fn markdown_replace_schema() = z::object([("content", markdown_text())]).strict();
    /// Edits apply in order; each oldText must occur exactly once in the text at
    /// that point (overlapping occurrences count). Any miss rejects the batch.
    pub fn markdown_patch_schema() = z::object([(
        "edits",
        z::array(
            z::object([
                ("oldText", markdown_text().refine_with(&[], "markdown_old_text_required", |value| !as_text(value).is_empty())),
                ("newText", markdown_text()),
            ])
            .strict(),
        )
        .min(1)
        .max(WORKBENCH_MARKDOWN_EDITS as f64),
    )])
    .strict();
}

fn markdown_payloads() -> [(&'static str, Schema); 6] {
    [
        ("markdown.create", markdown_create_schema()),
        ("markdown.read", markdown_read_schema()),
        ("markdown.replace", markdown_replace_schema()),
        ("markdown.patch", markdown_patch_schema()),
        ("markdown.undo", z::object([]).strict()),
        ("markdown.redo", z::object([]).strict()),
    ]
}

pub const MARKDOWN_MUTATIONS: [&str; 4] = ["markdown.replace", "markdown.patch", "markdown.undo", "markdown.redo"];

schema! {
    pub fn workbench_request_schema() = z::object([
        ("requestId", id()),
        ("operation", z::choice(WORKBENCH_OPERATIONS)),
        ("target", workbench_target_schema().optional()),
        ("expectedRevision", revision().optional()),
        ("payload", bounded_json(WORKBENCH_MAX_BYTES).optional()),
        ("contextMessageId", id().optional()),
    ])
    .strict();
}

/// Shape validation shared by the local tool and Host. Authorization still
/// happens in the Host; missing references must never reach an older renderer.
/// `request` has passed `workbench_request_schema`.
pub fn workbench_chart_source_error(request: &Value) -> Option<&'static str> {
    let operation = request.str_prop("operation");
    if !matches!(operation, Some("chart.open" | "chart.update")) {
        return None;
    }
    let valid = |key: &str| request.prop("payload").and_then(|payload| payload.prop(key)).is_some_and(|source| workbench_source_schema().accepts(source));
    let complete = valid("source") && (operation != Some("chart.update") || valid("previousSource"));
    (!complete).then_some("invalid_workbench_source")
}

/// Markdown shape and revision rules, shared by the local tool and Host.
pub fn workbench_markdown_error(request: &Value) -> Option<&'static str> {
    let operation = request.str_prop("operation").filter(|operation| operation.starts_with("markdown."))?;
    let payload = request.prop("payload").filter(|payload| !payload.is_null()).cloned().unwrap_or_else(|| json!({}));
    if !markdown_payloads().iter().any(|(name, schema)| *name == operation && schema.accepts(&payload)) {
        return Some("invalid_markdown_payload");
    }
    let unversioned = MARKDOWN_MUTATIONS.contains(&operation) && request.prop("expectedRevision").is_none();
    unversioned.then_some("workbench_revision_required")
}

pub fn workbench_request_shape_error(request: &Value) -> Option<&'static str> {
    workbench_chart_source_error(request).or_else(|| workbench_markdown_error(request)).or_else(|| workbench_design_error(request))
}

schema! {
    pub fn workbench_receipt_schema() = z::object([
        ("requestId", id()),
        (
            "status",
            z::choice(["success", "applied", "applied_not_saved", "conflict", "not_executed", "failed", "unknown", "cancelled"]),
        ),
        ("target", workbench_target_schema()),
        ("revision", revision().optional()),
        ("saved", z::boolean().optional()),
        ("result", bounded_json(WORKBENCH_RESULT_BYTES).optional()),
        ("error", z::string().max(256).optional()),
    ])
    .strict()
    .refine_with(&[], "workbench_save_receipt_required", |value| {
        value.str_prop("status") != Some("applied") || value.bool_prop("saved") == Some(true)
    });
}

/// The context only names the window that opened a tab, not a tab of its own.
pub fn workbench_opener_only(context: Option<&Value>) -> bool {
    let Some((target, opener)) = context.and_then(|context| Some((context.prop("target")?, context.prop("openTarget")?))) else {
        return false;
    };
    let same = |key: &str| target.prop(key) == opener.prop(key);
    !target.prop("tabId").is_some_and(ValueExt::truthy) && same("deviceId") && same("windowId")
}

/// Reference only the actual published widget block; do not guess version or
/// index from a request, since the Hub can return an existing idempotent row.
pub fn workbench_published_source(message: &Value) -> Res<Option<Value>> {
    if message.str_prop("status") == Some("deleted") {
        return Ok(None);
    }
    let blocks = message.arr_prop("blocks");
    let shows = |block: &Value| read_widget(block).is_some() || read_report(block).is_some();
    let Some(index) = blocks.and_then(|blocks| blocks.iter().position(shows)).filter(|index| *index <= 255) else {
        return Ok(None);
    };
    let source = obj! { "messageId" ?: message.prop("id"), "blockIndex": index, "version" ?: message.prop("version") };
    workbench_source_schema().parse(&source).map(Some)
}
