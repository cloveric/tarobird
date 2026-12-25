//! ACP `additionalDirectories` for session/new, load or resume.
use tb_engine_api::errors::extra_workspaces_unsupported;
use tb_js::json::ValueExt;
use tb_js::{Map, Res, Value, json};

/// An agent that does not advertise the field would ignore it, so the turn
/// fails instead. Nothing is sent when there are no extras. `initialized` is
/// the `initialize` response.
pub fn acp_extra_workspaces(initialized: &Value, extra_workspaces: &[String]) -> Res<Map<String, Value>> {
    let mut fields = Map::new();
    if extra_workspaces.is_empty() {
        return Ok(fields);
    }
    let advertised = initialized.pointer("/agentCapabilities/sessionCapabilities/additionalDirectories");
    if !advertised.is_some_and(ValueExt::truthy) {
        return Err(extra_workspaces_unsupported("cli_version"));
    }
    fields.insert("additionalDirectories".to_owned(), json!(extra_workspaces));
    Ok(fields)
}
