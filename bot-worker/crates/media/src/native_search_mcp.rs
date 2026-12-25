//! The search server that is added to Claude and Codex sessions. It never
//! replaces a registration of the user, the project or a plugin.
use std::cell::Cell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;

use futures_util::future::join_all;
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::string::trim;
use tb_js::{JsError, Map, Res, Value, fs, json, path, re, warn};

use crate::search_mcp_server::{SearchMcpServerInvocation, resolve_search_mcp_server_invocation};
use crate::search_routing::{SEARCH_CREDENTIAL_FALLBACK, SEARCH_CREDENTIAL_KEYS, resolve_search_routing};
use tb_engine_kit::env::Env;
use tb_engine_kit::toml_text::parse_toml;

/// Server name for the host-managed Brave/Tavily MCP.
pub const MANAGED_SEARCH_MCP_NAME: &str = "tarobot_search";
const MAX_CONFIG_BYTES: u64 = 2 * 1024 * 1024;

/// Credential-free description of the managed server: paths and env-var NAMES
/// only. Values stay in the engine process environment.
#[derive(Clone, Debug, PartialEq)]
pub struct NativeSearchMcpPlan {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// Variables the MCP child must receive from the engine process.
    pub env_keys: Vec<String>,
    /// Resolved values the engine process lacks; merge into its spawn env only.
    pub process_env: Env,
}

pub type NativeSearchMcpPlanner = Rc<dyn Fn() -> Option<NativeSearchMcpPlan>>;

#[derive(Clone, Debug, PartialEq)]
pub struct SearchMcpEntry {
    pub name: String,
    pub server: Map<String, Value>,
    pub disabled: bool,
}

/// Resolve per engine launch. A changed bot.env/integrations.env is loaded by
/// the next Bot worker, consistent with other engine environment settings.
/// Without effective credentials the native default is kept.
pub fn create_native_search_mcp_planner(env: Env) -> NativeSearchMcpPlanner {
    planner_with(env, resolve_search_mcp_server_invocation)
}

fn planner_with(env: Env, resolve_invocation: impl Fn() -> Res<SearchMcpServerInvocation> + 'static) -> NativeSearchMcpPlanner {
    let warned = Cell::new(false);
    Rc::new(move || {
        let routing = resolve_search_routing(&env);
        if !routing.enabled {
            return None;
        }
        let Ok(SearchMcpServerInvocation { command, args }) = resolve_invocation() else {
            // A damaged package must cost search only, never the Bot.
            if !warned.replace(true) {
                warn!("[search] Managed Search MCP entrypoint unavailable; keeping native search.");
            }
            return None;
        };
        let (mut env_keys, mut process_env) = (Vec::new(), Env::new());
        for key in SEARCH_CREDENTIAL_KEYS.into_iter().chain([SEARCH_CREDENTIAL_FALLBACK]) {
            let Some(value) = routing.env.get(key) else { continue };
            env_keys.push(key.to_owned());
            if env.get(key) != Some(value) {
                process_env.set(key, value);
            }
        }
        Some(NativeSearchMcpPlan { name: MANAGED_SEARCH_MCP_NAME.to_owned(), command, args, env_keys, process_env })
    })
}

fn strings(value: Option<&Value>) -> impl Iterator<Item = &str> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
}

/// Same purpose: the TaroBot search entrypoints (any checkout or package) or a
/// Brave/Tavily server. Name matches count even for third-party commands.
fn is_search_mcp_server(name: &str, server: &Map<String, Value>) -> bool {
    if re!(r"^(?:web[-_]?search|cctb[-_]search|tarobot[-_]search|brave[-_]?search|tavily(?:[-_][a-z0-9]+)*)$", "i").test(name) {
        return true;
    }
    let argument = re!(r"(?:^search-mcp$|(?:^|[\\/])search-mcp(?:\.mjs|\.js|-server\.js)$|server-brave-search|tavily-mcp|mcp-server-tavily)", "i");
    let command = server.get("command").and_then(Value::as_str);
    command.into_iter().chain(strings(server.get("args"))).any(|value| argument.test(trim(value)))
}

/// A stdio registration whose absolute command or script path is gone cannot
/// start; any other shape (bare command, URL, unknown) is taken as usable.
fn is_broken_stdio_registration(server: &Map<String, Value>) -> bool {
    let gone = |file: &str| path::is_absolute(file) && !Path::new(file).exists();
    server.get("command").and_then(Value::as_str).is_some_and(gone)
        || strings(server.get("args")).any(|arg| re!(r"\.(?:[cm]?js|ts)$", "i").test(arg) && gone(arg))
}

/// An enabled working registration keeps its own server; a disabled one is the
/// user's decision and must not be bypassed under another name. Only a broken
/// one (e.g. a moved checkout) is supplemented by the managed server.
pub fn search_mcp_blocks_managed(entries: &[SearchMcpEntry]) -> bool {
    entries.iter().filter(|entry| is_search_mcp_server(&entry.name, &entry.server)).any(|entry| {
        let (enabled, disabled) = (entry.server.get("enabled"), entry.server.get("disabled"));
        entry.disabled || enabled == Some(&Value::Bool(false)) || disabled == Some(&Value::Bool(true)) || !is_broken_stdio_registration(&entry.server)
    })
}

/// The servers of a configuration; anything that is not a table is one without
/// keys.
pub fn search_mcp_entries(servers: Option<&Value>) -> Vec<SearchMcpEntry> {
    entries(servers, |_| false)
}

fn entries(servers: Option<&Value>, disabled: impl Fn(&str) -> bool) -> Vec<SearchMcpEntry> {
    let entry = |(name, server): (&String, &Value)| SearchMcpEntry {
        name: name.clone(),
        server: server.as_object().cloned().unwrap_or_default(),
        disabled: disabled(name),
    };
    servers.and_then(Value::as_object).into_iter().flatten().map(entry).collect()
}

/// The contents never enter diagnostics; the caller only learns that the file
/// was unusable. A missing file is empty.
async fn read_config(file: &str, max_bytes: u64, read: impl FnOnce(&str) -> Res<Value>) -> Res<Value> {
    let text = async {
        let info = fs::stat(file).await?;
        if info.is_file && info.size <= max_bytes { fs::read_text(file).await } else { Err(JsError::new("unreadable")) }
    };
    match text.await {
        Ok(text) => read(&text).map(|config| if config.is_object() { config } else { json!({}) }).map_err(|_| JsError::new("unreadable")),
        Err(error) if error.has_code("ENOENT") => Ok(json!({})),
        Err(_) => Err(JsError::new("unreadable")),
    }
}

async fn read_json(file: String) -> Res<Value> {
    read_config(&file, MAX_CONFIG_BYTES, parse).await
}

async fn read_toml(file: String) -> Res<Value> {
    read_config(&file, MAX_CONFIG_BYTES, |text| parse_toml(text).map(Value::Object)).await
}

/// `env.HOME ?? env.USERPROFILE ?? ""`
fn home(env: &Env) -> &str {
    env.get("HOME").or_else(|| env.get("USERPROFILE")).unwrap_or("")
}

/// Claude's MCP sources for this workspace: user, local project, .mcp.json and
/// installed plugins, with their disable lists.
pub async fn collect_claude_search_mcp_entries(env: &Env, workspace_path: &str) -> Res<Vec<SearchMcpEntry>> {
    let home = home(env);
    let configured = env.get("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty());
    let claude_home = configured.map_or_else(|| path::join(&[home, ".claude"]), str::to_owned);
    let settings = join_all(
        [
            path::join(&[&claude_home, "settings.json"]),
            path::join(&[workspace_path, ".claude/settings.json"]),
            path::join(&[workspace_path, ".claude/settings.local.json"]),
        ]
        .map(read_json),
    );
    let settings = settings.await.into_iter().collect::<Res<Vec<Value>>>()?;
    let data_file = path::join(&[configured.unwrap_or(home), ".claude.json"]);
    let data = read_config(&data_file, 32 * 1024 * 1024, parse).await?;
    let physical = fs::realpath(workspace_path).await.unwrap_or_else(|_| workspace_path.to_owned());
    let keys: HashSet<String> = [workspace_path, &physical].into_iter().flat_map(|path| [path.to_owned(), path.replace('\\', "/")]).collect();
    let project = data.obj_prop("projects").into_iter().flatten().find(|(key, _)| keys.contains(*key)).map(|(_, project)| project);
    let of_project = |key: &str| project.and_then(|project| project.prop(key));
    let disabled_json: Vec<&str> =
        settings.iter().flat_map(|settings| strings(settings.prop("disabledMcpjsonServers"))).chain(strings(of_project("disabledMcpjsonServers"))).collect();
    let disabled_local: Vec<&str> = strings(of_project("disabledMcpServers")).collect();
    let mcp_json = read_json(path::join(&[workspace_path, ".mcp.json"])).await?;
    let mut result = entries(data.prop("mcpServers"), |name| disabled_local.contains(&name));
    result.extend(entries(of_project("mcpServers"), |name| disabled_local.contains(&name)));
    result.extend(entries(mcp_json.prop("mcpServers"), |name| disabled_json.contains(&name) || disabled_local.contains(&name)));
    // A disabled search name is a decision even where its entry is not visible
    // here (e.g. a plugin or managed name); never re-add it under another name.
    let decided = disabled_local.iter().chain(&disabled_json);
    result.extend(decided.map(|name| SearchMcpEntry { name: (*name).to_owned(), server: Map::new(), disabled: true }));

    let plugin_disabled = |plugin: &str| {
        let setting = settings.iter().rev().find_map(|settings| settings.prop("enabledPlugins")?.prop(plugin));
        setting == Some(&Value::Bool(false))
    };
    let installed = read_json(path::join(&[&claude_home, "plugins/installed_plugins.json"])).await?;
    let mut count = 0;
    for (plugin, records) in installed.obj_prop("plugins").into_iter().flatten() {
        for row in records.as_array().into_iter().flatten() {
            let Some(install_path) = row.str_prop("installPath").filter(|path| path::is_absolute(path)) else { continue };
            count += 1;
            // Project and local plugins only apply to their own workspace.
            let applies = match row.prop("projectPath").filter(|path| path.truthy()) {
                Some(Value::String(path)) => keys.contains(path) || path::is_absolute(path) && fs::realpath(path).await.is_ok_and(|real| real == physical),
                Some(_) => false,
                None => !matches!(row.str_prop("scope"), Some("project" | "local")),
            };
            if count > 60 || !applies {
                continue;
            }
            let disabled = plugin_disabled(plugin);
            let config = read_json(path::join(&[install_path, ".mcp.json"])).await.unwrap_or_default();
            let manifest = read_json(path::join(&[install_path, ".claude-plugin/plugin.json"])).await.unwrap_or_default();
            let servers = config.prop("mcpServers").filter(|servers| !servers.is_null()).unwrap_or(&config);
            result.extend(entries(Some(servers), |_| disabled));
            result.extend(entries(manifest.prop("mcpServers"), |_| disabled));
        }
    }
    Ok(result)
}

/// Managed server entry for Claude's --mcp-config. Values arrive through
/// Claude's own ${VAR:-} expansion of its process env, never through the file.
pub async fn claude_managed_search_servers(plan: Option<&NativeSearchMcpPlan>, env: &Env, workspace_path: Option<&str>) -> Option<Map<String, Value>> {
    let (plan, workspace_path) = (plan?, workspace_path.filter(|path| !path.is_empty())?);
    match collect_claude_search_mcp_entries(env, workspace_path).await {
        Ok(entries) if search_mcp_blocks_managed(&entries) => return None,
        Ok(_) => {}
        Err(_) => {
            // Without a readable configuration a duplicate cannot be ruled out.
            warn!("[search] Claude MCP configuration unreadable; not adding the managed Search MCP.");
            return None;
        }
    }
    let value = |key: &String| if key == SEARCH_CREDENTIAL_FALLBACK { "0".to_owned() } else { format!("${{{key}:-}}") };
    let server_env: Map<String, Value> = plan.env_keys.iter().map(|key| (key.clone(), value(key).into())).collect();
    let server = json!({ "type": "stdio", "command": plan.command, "args": plan.args, "env": server_env });
    Some([(plan.name.clone(), server)].into_iter().collect())
}

/// Flat Codex config keys; flat keys add one server without replacing the
/// user's `mcp_servers` table. `env_vars` passes names, never values.
pub fn codex_managed_search_config(plan: &NativeSearchMcpPlan) -> Map<String, Value> {
    let entry = |(key, value)| (format!("mcp_servers.{}.{key}", plan.name), value);
    [("command", json!(plan.command)), ("args", json!(plan.args)), ("env_vars", json!(plan.env_keys))].into_iter().map(entry).collect()
}

/// `codex exec` has no config/read; inspect the user and workspace layers.
pub async fn collect_codex_search_mcp_entries(env: &Env, workspace_path: &str) -> Res<Vec<SearchMcpEntry>> {
    let configured = env.get("CODEX_HOME").map(trim).filter(|home| !home.is_empty());
    let codex_home = configured.map_or_else(|| path::join(&[home(env), ".codex"]), str::to_owned);
    let (user, project) = tokio::join!(read_toml(path::join(&[&codex_home, "config.toml"])), read_toml(path::join(&[workspace_path, ".codex/config.toml"])));
    let mut entries = search_mcp_entries(user?.prop("mcp_servers"));
    entries.extend(search_mcp_entries(project?.prop("mcp_servers")));
    Ok(entries)
}

/// TOML values for `codex exec -c`; JSON strings/arrays are valid TOML.
pub fn codex_managed_search_cli_overrides(plan: &NativeSearchMcpPlan) -> Vec<String> {
    codex_managed_search_config(plan).iter().flat_map(|(key, value)| ["-c".to_owned(), format!("{key}={}", stringify(value))]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Temp, local};

    const BRAVE: &str = "fake-brave-value-123";
    const TAVILY: &str = "fake-tavily-value-456";

    fn invocation() -> Res<SearchMcpServerInvocation> {
        Ok(SearchMcpServerInvocation { command: "/opt/tarobot/node".into(), args: vec!["/opt/tarobot/search-mcp-server.js".into()] })
    }
    fn plan() -> NativeSearchMcpPlan {
        let SearchMcpServerInvocation { command, args } = invocation().unwrap();
        let env_keys = ["BRAVE_API_KEY", SEARCH_CREDENTIAL_FALLBACK].map(str::to_owned).to_vec();
        NativeSearchMcpPlan { name: MANAGED_SEARCH_MCP_NAME.into(), command, args, env_keys, process_env: Env::new() }
    }
    fn home() -> (Temp, Env, String) {
        let home = Temp::new();
        let workspace = home.path("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let env = [("HOME", home.0.clone()), ("CODEX_HOME", home.path(".codex"))].into_iter().collect();
        (home, env, workspace)
    }
    fn with(env: &Env, more: &[(&str, &str)]) -> Env {
        env.iter().chain(more.iter().copied()).collect()
    }

    #[test]
    fn plans_names_and_only_the_values_the_engine_lacks() {
        let (home, env, _) = home();
        assert!(planner_with(env.clone(), invocation)().is_none());
        assert!(planner_with(with(&env, &[("BRAVE_API_KEY", ""), ("TAVILY_API_KEY", "")]), invocation)().is_none());
        let planned = planner_with(with(&env, &[("BRAVE_API_KEY", BRAVE), (SEARCH_CREDENTIAL_FALLBACK, "0")]), invocation)().unwrap();
        assert_eq!(planned, plan());
        home.write(".codex/config.toml", format!("[mcp_servers.legacy.env]\nTAVILY_API_KEY = \"{TAVILY}\"\n"));
        let planned = planner_with(env.clone(), invocation)().unwrap();
        assert_eq!(planned.env_keys, ["TAVILY_API_KEY", SEARCH_CREDENTIAL_FALLBACK]);
        assert_eq!(planned.process_env.iter().collect::<Vec<_>>(), [("TAVILY_API_KEY", TAVILY), (SEARCH_CREDENTIAL_FALLBACK, "0")]);
        assert!(!format!("{planned:?}").contains(TAVILY));
        assert!(planner_with(with(&env, &[("TAVILY_API_KEY", "")]), invocation)().is_none());
        let broken = planner_with(with(&env, &[("BRAVE_API_KEY", BRAVE)]), || Err(JsError::new("missing")));
        assert!(broken().is_none() && broken().is_none());
    }

    #[test]
    fn a_working_or_disabled_registration_blocks_and_a_broken_one_does_not() {
        let home = Temp::new();
        let script = home.write("search-mcp.mjs", "");
        let live = home.write("live.ts", "");
        let blocks = |name: &str, server: Value, disabled| {
            search_mcp_blocks_managed(&[SearchMcpEntry { name: name.into(), server: server.as_object().unwrap().clone(), disabled }])
        };
        assert!(blocks("web-search", json!({ "command": "node", "args": [script] }), false));
        assert!(blocks("research", json!({ "command": "node", "args": [live, "search-mcp"] }), false));
        assert!(blocks("tavily", json!({ "command": "npx", "args": ["-y", "tavily-mcp"] }), false));
        assert!(blocks("web-search", json!({ "command": "node", "args": [script], "enabled": false }), false));
        assert!(blocks("cctb_search", json!({}), true));
        let moved = home.path("moved/dist/src/index.js");
        assert!(!blocks("web-search", json!({ "command": "node", "args": [moved, "search-mcp"] }), false));
        assert!(!blocks("web-search", json!({ "command": home.path("gone") }), false));
        assert!(!blocks("filesystem", json!({ "command": "fs-mcp" }), false));
    }

    #[test]
    fn reads_only_the_claude_sources_of_this_workspace() {
        local(async {
            let (home, env, workspace) = home();
            let blocked = async || search_mcp_blocks_managed(&collect_claude_search_mcp_entries(&env, &workspace).await.unwrap());
            assert!(!blocked().await);
            home.write("plugins/other/.mcp.json", r#"{"mcpServers":{"tavily":{"command":"npx","args":["tavily-mcp"]}}}"#);
            home.write("plugins/own/.mcp.json", r#"{"fs":{"command":"fs-mcp"}}"#);
            let installed = |scope: Value| {
                let plugins = json!({
                    "other": [{ "installPath": home.path("plugins/other"), "scope": "project", "projectPath": scope }],
                    "own": [{ "installPath": home.path("plugins/own"), "scope": "user" }],
                    "none": [{ "installPath": "relative" }, 3],
                });
                home.write(".claude/plugins/installed_plugins.json", stringify(&json!({ "plugins": plugins })));
            };
            installed(json!(home.path("elsewhere")));
            let projects = |disabled: &str| stringify(&json!({ "projects": { workspace.clone(): { "disabledMcpServers": [disabled] } } }));
            home.write(".claude.json", projects("fs"));
            assert!(!blocked().await);
            installed(json!(workspace));
            assert!(blocked().await);
            installed(Value::Null);
            assert!(!blocked().await);
            home.write(".claude.json", projects("tarobot_search"));
            assert!(blocked().await);
            home.write(".claude.json", "{}");
            home.write("workspace/.claude/settings.json", r#"{"disabledMcpjsonServers":["brave-search"]}"#);
            assert!(blocked().await);
            home.write("workspace/.claude/settings.json", "{}");
            home.write("workspace/.mcp.json", r#"{"mcpServers":{"web-search":{"command":"node","args":["x.js"]}}}"#);
            assert!(blocked().await);
        });
    }

    #[test]
    fn claude_gets_names_and_nothing_when_a_file_is_unreadable() {
        local(async {
            let (home, env, workspace) = home();
            let env = with(&env, &[("BRAVE_API_KEY", BRAVE)]);
            let servers = claude_managed_search_servers(Some(&plan()), &env, Some(&workspace)).await.unwrap();
            let expected = r#"{"tarobot_search":{"type":"stdio","command":"/opt/tarobot/node","args":["/opt/tarobot/search-mcp-server.js"],"env":{"BRAVE_API_KEY":"${BRAVE_API_KEY:-}","TAROBOT_SEARCH_CREDENTIAL_FALLBACK":"0"}}}"#;
            assert_eq!(stringify(&Value::Object(servers)), expected);
            assert!(claude_managed_search_servers(None, &env, Some(&workspace)).await.is_none());
            assert!(claude_managed_search_servers(Some(&plan()), &env, None).await.is_none());
            home.write(".claude.json", "{not json");
            assert!(claude_managed_search_servers(Some(&plan()), &env, Some(&workspace)).await.is_none());
        });
    }

    #[test]
    fn codex_gets_flat_keys_and_both_layers_are_read() {
        assert_eq!(
            codex_managed_search_cli_overrides(&plan()),
            [
                "-c",
                "mcp_servers.tarobot_search.command=\"/opt/tarobot/node\"",
                "-c",
                "mcp_servers.tarobot_search.args=[\"/opt/tarobot/search-mcp-server.js\"]",
                "-c",
                "mcp_servers.tarobot_search.env_vars=[\"BRAVE_API_KEY\",\"TAROBOT_SEARCH_CREDENTIAL_FALLBACK\"]",
            ]
        );
        local(async {
            let (home, env, workspace) = home();
            assert!(collect_codex_search_mcp_entries(&env, &workspace).await.unwrap().is_empty());
            home.write(".codex/config.toml", "[mcp_servers.fs]\ncommand = \"fs-mcp\"\n");
            assert!(!search_mcp_blocks_managed(&collect_codex_search_mcp_entries(&env, &workspace).await.unwrap()));
            home.write("workspace/.codex/config.toml", "[mcp_servers.web-search]\ncommand = \"node\"\nenabled = false\n");
            assert!(search_mcp_blocks_managed(&collect_codex_search_mcp_entries(&env, &workspace).await.unwrap()));
            home.write(".codex/config.toml", "nonsense");
            collect_codex_search_mcp_entries(&env, &workspace).await.unwrap_err();
        });
    }
}
