//! `src/client-protocol/workbench-design.ts`
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::z::Schema;
use tb_js::{Value, json, re, schema, z};

use crate::as_text;

/// design.open: a Bot opens this conversation's Workbench on the device that
/// sent the turn. Clients send openTarget and register an opener window only
/// when the Host advertises it; gateways only when the Host's ready lists it.
pub const WORKBENCH_DESIGN_OPEN_CAPABILITY: &str = "workbench.design.open.v1";
pub const WORKBENCH_SLIDES_CAPABILITY: &str = "workbench.design.slides.v1";
pub const WORKBENCH_DESIGN_COMMENTS_CAPABILITY: &str = "workbench.design.comments.v1";
pub const WORKBENCH_DESIGN_HISTORY_CAPABILITY: &str = "workbench.design.history.v1";
/// The extra Host capability an operation needs.
pub fn design_operation_capability(operation: &str) -> Option<&'static str> {
    if operation.starts_with("design.comments.") {
        Some(WORKBENCH_DESIGN_COMMENTS_CAPABILITY)
    } else if operation.starts_with("design.history.") || operation == "design.restore" {
        Some(WORKBENCH_DESIGN_HISTORY_CAPABILITY)
    } else {
        None
    }
}

schema! {
    pub fn design_format_schema() = z::choice(["canvas", "slides"]);
}

fn opened_format(request: &Value) -> Option<Option<&Value>> {
    let opens = matches!(request.str_prop("operation"), Some("design.create" | "design.open"));
    opens.then(|| request.prop("payload").and_then(|payload| payload.prop("format")))
}

pub fn is_canvas_request(request: &Value) -> bool {
    opened_format(request).is_some_and(|format| format.is_none_or(|format| format == "canvas"))
}

pub fn is_slides_request(request: &Value) -> bool {
    opened_format(request).flatten().is_some_and(|format| format == "slides")
}

pub const DESIGN_FILE_BYTES: usize = 8 * 1024 * 1024;

schema! {
    pub fn design_path() = z::string().max(512).refine_with(&[], "design_invalid_path", |value| {
        let path = as_text(value);
        path.starts_with("project/")
            && path.split('/').all(|part| {
                re!(r"^[\p{L}\p{N}_][\p{L}\p{N}\p{M} _().+-]*$", "u").test(part)
                    && trim(part) == part
                    && !matches!(part, "__proto__" | "constructor" | "prototype")
            })
    });
    fn text() = z::string().refine_with(&[], "design_file_too_large", |value| as_text(value).len() <= 128 * 1024);
    pub fn design_create_schema() = z::object([("title", z::string().trim().min(1).max(128).optional()), ("format", design_format_schema().optional())]).strict();
    pub fn design_read_schema() = z::object([
        ("path", design_path().optional()),
        ("offset", z::number().int().min(0).max(DESIGN_FILE_BYTES as f64).optional()),
        ("limit", z::number().int().min(1).max(32_000).optional()),
        ("afterPath", design_path().optional()),
        ("revision", z::number().int().nonnegative().int().optional()),
    ])
    .strict()
    .refine_with(&[], "design_invalid_list_cursor", |input| {
        let has = |key| input.prop(key).is_some();
        !has("afterPath") && !has("revision") || !has("path") && has("revision")
    });
    pub fn design_open_schema() = z::object([("format", design_format_schema().optional())]).strict();
    pub fn design_publish_schema() = z::object([(
        "files",
        z::record(
            design_path(),
            z::object([
                ("content", text()),
                (
                    "contentType",
                    z::choice(["text/html", "text/css", "text/javascript", "application/json", "text/plain", "image/svg+xml"])
                        .optional(),
                ),
            ])
            .strict()
            .nullable(),
        )
        .refine_with(&[], "design_file_count", |value| value.as_object().is_some_and(|files| (1..=64).contains(&files.len()))),
    )])
    .strict();
    fn comment_id() = z::string().regex(r"^c_[a-f0-9]{10,32}$", "");
    fn comment_read() = z::object([
        ("status", z::choice(["open", "all"]).optional()),
        ("threadId", comment_id().optional()),
        ("offset", z::number().int().min(0).max(500).optional()),
        ("limit", z::number().int().min(1).max(50).optional()),
        ("messageOffset", z::number().int().min(0).max(200).optional()),
        ("messageLimit", z::number().int().min(1).max(200).optional()),
    ])
    .strict();
    fn comment_reply() = z::object([("threadId", comment_id()), ("text", z::string().trim().min(1).max(10_000)), ("resolve", z::boolean().optional())])
        .strict();
    fn comment_resolve() = z::object([("threadId", comment_id()), ("status", z::choice(["open", "resolved"]))]).strict();
    pub fn design_history_list_schema() = z::object([
        ("limit", z::number().int().min(1).max(50).optional()),
        ("before", z::number().int().positive().optional()),
        ("version", z::number().int().positive().int().optional()),
        ("afterPath", design_path().optional()),
        ("revision", z::number().int().nonnegative().int().optional()),
    ])
    .strict()
    .refine_with(&[], "design_invalid_history_cursor", |input| {
        let has = |key| input.prop(key).is_some();
        if has("version") { !has("before") && (!has("afterPath") || has("revision")) } else { !has("afterPath") && !has("revision") }
    });
    fn history_diff() = z::object([("version", z::number().int().positive().int()), ("path", design_path())]).strict();
    fn restore() = z::object([("version", z::number().int().positive().int()), ("paths", z::array(design_path()).min(1).max(512).optional())]).strict();
}

fn design_payloads() -> [(&'static str, Schema); 10] {
    [
        ("design.create", design_create_schema()),
        ("design.read", design_read_schema()),
        ("design.open", design_open_schema()),
        ("design.publish", design_publish_schema()),
        ("design.comments.read", comment_read()),
        ("design.comments.reply", comment_reply()),
        ("design.comments.resolve", comment_resolve()),
        ("design.history.list", design_history_list_schema()),
        ("design.history.diff", history_diff()),
        ("design.restore", restore()),
    ]
}

pub fn workbench_design_error(request: &Value) -> Option<&'static str> {
    let operation = request.str_prop("operation").filter(|operation| operation.starts_with("design."))?;
    let payload = request.prop("payload").filter(|payload| !payload.is_null()).cloned().unwrap_or_else(|| json!({}));
    if !design_payloads().iter().any(|(name, schema)| *name == operation && schema.accepts(&payload)) {
        return Some("invalid_design_payload");
    }
    if is_canvas_request(request) {
        return Some("design_canvas_removed");
    }
    let unversioned = matches!(operation, "design.publish" | "design.restore") && request.prop("expectedRevision").is_none();
    unversioned.then_some("workbench_revision_required")
}
