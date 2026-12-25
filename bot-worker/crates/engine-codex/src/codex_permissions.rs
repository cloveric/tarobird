//! Installed Codex 0.159.3 PermissionsRequestApprovalParams. Never strip unknown
//! permission constraints: an unsupported profile must receive no grant.
use std::rc::Rc;

use tb_engine_api::{ApprovalDecision, ApprovalScopes};
use tb_js::json::{ValueExt, stringify_pretty};
use tb_js::z::{self, Schema};
use tb_js::{Value, json, obj, schema};

use crate::interaction::NativeQuestion;

fn text() -> Schema {
    z::string().min(1).max(4096)
}

schema! {
    fn file_path() = z::tagged("type", [
        z::strict([("type", z::literal("path")), ("path", text())]),
        z::strict([("type", z::literal("glob_pattern")), ("pattern", text())]),
        z::strict([("type", z::literal("special")), ("value", z::union([
            z::strict([("kind", z::choice(["root", "minimal", "tmpdir", "slash_tmp"]))]),
            z::strict([("kind", z::literal("project_roots")), ("subpath", text().nullish())]),
            z::strict([("kind", z::literal("unknown")), ("path", text()), ("subpath", text().nullish())]),
        ]))]),
    ]);
    fn permissions() = z::strict([
        ("fileSystem", z::strict([
            ("entries", z::array(z::strict([("path", file_path()), ("access", z::choice(["read", "write", "deny"]))])).max(128).nullish()),
            ("globScanMaxDepth", z::number().int().positive().nullish()),
            ("read", z::array(text()).max(128).nullish()), ("write", z::array(text()).max(128).nullish()),
        ]).nullish()),
        ("network", z::strict([("enabled", z::boolean().nullish())]).nullish()),
    ]);
    fn request_schema() = z::object([
        ("threadId", text()), ("turnId", text()), ("itemId", text()), ("cwd", text()),
        ("environmentId", text().nullish()), ("reason", z::string().max(4096).nullish()),
        ("startedAtMs", z::number().int()), ("permissions", permissions()),
    ]);
}

pub fn denied_codex_permissions() -> Value {
    json!({ "permissions": {}, "scope": "turn" })
}

pub const TOOL_NAME: &str = "Codex additional permissions";
pub const APPROVAL_SCOPES: ApprovalScopes = ApprovalScopes { once: Some("turn"), session: Some("session") };

pub struct CodexPermissions {
    pub cwd: String,
    pub question: NativeQuestion,
}

pub fn normalize_codex_permissions(value: &Value) -> Option<CodexPermissions> {
    let request = request_schema().ok(value)?;
    let granted = request.prop("permissions")?.clone();
    let tool_input = obj! {
        "reason" ?: request.prop("reason"), "cwd" ?: request.prop("cwd"), "environmentId" ?: request.prop("environmentId"),
        "permissions": granted,
    };
    // The shared approval card has a 16k UTF-8 element budget. Do not offer an
    // approval button for a profile whose complete details would be truncated.
    if stringify_pretty(&tool_input).len() > 14_000 {
        return None;
    }
    let field = |key: &str| request.str_prop(key).unwrap_or_default().to_owned();
    // Ignore updatedInput: users approve exactly the displayed native profile,
    // not a callback-supplied replacement or an adapter-created superset.
    let response = move |decision: &ApprovalDecision| match decision {
        ApprovalDecision::Allow { session, .. } => json!({ "permissions": granted, "scope": if *session { "session" } else { "turn" } }),
        ApprovalDecision::Deny | ApprovalDecision::DenyWith(_) => denied_codex_permissions(),
    };
    Some(CodexPermissions {
        cwd: field("cwd"),
        question: NativeQuestion {
            thread_id: field("threadId"),
            turn_id: Some(field("turnId")),
            item_id: Some(field("itemId")),
            is_blocking: None,
            tool_input,
            response: Rc::new(response),
        },
    })
}
