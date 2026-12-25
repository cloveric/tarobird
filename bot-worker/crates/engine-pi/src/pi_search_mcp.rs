//! The Host-managed Search MCP for a Pi session. It is registered for one
//! process through the bridge (`pi.registerMcpServer`), never written to the
//! owner's `mcp.json`. Credentials travel over the bridge socket as the MCP
//! child's environment; they are not placed in Pi's own environment (which the
//! model's shell tool inherits), in arguments, in logs or in the session file.
use tb_engine_kit::env::Env;
use tb_js::fs::{is_missing, read_text, stat};
use tb_js::json::{ValueExt, parse};
use tb_js::{JsError, Map, Res, Value, json, path, warn};
use tb_media::native_search_mcp::{NativeSearchMcpPlan, SearchMcpEntry, search_mcp_blocks_managed};

use crate::pi_bridge_host::escape_pi_config_literal;
use crate::pi_session_store::pi_agent_dir;

const MAX_CONFIG_BYTES: u64 = 2 * 1024 * 1024;

async fn read_mcp_servers(file: &str) -> Res<Map<String, Value>> {
    // Contents never enter diagnostics; the caller only learns the file was unusable.
    let unreadable = || JsError::class(&["UnreadablePiMcpConfig"], "");
    let info = match stat(file).await {
        Ok(info) => info,
        Err(error) if is_missing(&error) => return Ok(Map::new()),
        Err(_) => return Err(unreadable()),
    };
    if !info.is_file || info.size > MAX_CONFIG_BYTES {
        return Err(unreadable());
    }
    let text = match read_text(file).await {
        Ok(text) => text,
        Err(error) if is_missing(&error) => return Ok(Map::new()),
        Err(_) => return Err(unreadable()),
    };
    let config = parse(&text).map_err(|_| unreadable())?;
    Ok(config.obj_prop("mcpServers").cloned().unwrap_or_default())
}

/// The owner's Pi MCP registrations for this workspace: global `mcp.json` and the project's `.pi/mcp.json`.
pub async fn collect_pi_search_mcp_entries(env: &Env, workspace_path: &str, home_dir: &str) -> Res<Vec<SearchMcpEntry>> {
    // Pi runs in the workspace, so a relative PI_CODING_AGENT_DIR is read from there.
    let agent_dir = pi_agent_dir(env, home_dir, Some(workspace_path));
    let mut entries = Vec::new();
    for file in [path::join(&[&agent_dir, "mcp.json"]), path::join(&[workspace_path, ".pi", "mcp.json"])] {
        for (name, server) in read_mcp_servers(&file).await? {
            let server = match server {
                Value::Object(server) => server,
                _ => Map::new(),
            };
            let disabled = server.get("enabled") == Some(&Value::Bool(false));
            entries.push(SearchMcpEntry { name, server, disabled });
        }
    }
    Ok(entries)
}

/// Contains credential values: never log it.
#[derive(Clone, PartialEq)]
pub struct PiManagedSearchServer {
    pub name: String,
    /// For `PiBridgeConnection::set_mcp_servers`.
    pub config: Value,
    /// Pi names MCP tools `mcp__<server>__<tool>`.
    pub tool_prefix: String,
}

/// The managed server to register, or `None` when there is no plan or the owner
/// already has a search server (working or deliberately disabled). An
/// unreadable configuration also yields `None`: a duplicate cannot be ruled out.
pub async fn pi_managed_search_server(plan: Option<NativeSearchMcpPlan>, env: &Env, workspace_path: &str, home_dir: &str) -> Option<PiManagedSearchServer> {
    let plan = plan?;
    match collect_pi_search_mcp_entries(env, workspace_path, home_dir).await {
        Ok(entries) if search_mcp_blocks_managed(&entries) => return None,
        Ok(_) => {}
        Err(_) => {
            warn!("[search] Pi MCP configuration unreadable; not adding the managed Search MCP.");
            return None;
        }
    }
    // Pi treats env values as templates ($NAME, !command); a credential must be taken literally.
    let value = |key: &String| plan.process_env.get(key).or_else(|| env.get(key)).map(escape_pi_config_literal);
    let child_env: Map<String, Value> = plan.env_keys.iter().filter_map(|key| Some((key.clone(), value(key)?.into()))).collect();
    Some(PiManagedSearchServer {
        tool_prefix: format!("mcp__{}__", plan.name.replace('-', "_")),
        config: json!({
            "command": plan.command, "args": plan.args, "env": child_env,
            // Pi's default exposure hides MCP tools behind codemode; search has to be callable directly.
            "exposure": "direct",
            "description": "Web search and page extraction provided by TaroBird.",
        }),
        name: plan.name,
    })
}
