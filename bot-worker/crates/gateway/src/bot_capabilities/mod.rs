//! `src/runtime/bot-capabilities.ts`: the skills and MCP servers an engine
//! declares for a Bot.
//!
//! Metadata only. Never starts a CLI/server, executes YAML tags, repairs config,
//! expands environment values, or returns commands, URLs, headers or file bodies.
//! Paths come from the registered Bot and its host, never from a request.
use std::future::Future;

use tb_engine_kit::Env;
use tb_js::json::{Map, Value};
use tb_js::{Res, blocking, obj, path, time};
use tb_media::native_search_mcp::{
    MANAGED_SEARCH_MCP_NAME, collect_claude_search_mcp_entries, collect_codex_search_mcp_entries, create_native_search_mcp_planner, search_mcp_blocks_managed,
};
use tb_media::search_routing::resolve_search_routing;

mod engines;
mod front_matter;
mod scanner;

use engines::{Host, Scope, scan_engine};
use scanner::{Format, Row, Scanner, clean};
use tb_engine_pi::pi_search_mcp::collect_pi_search_mcp_entries;

const ENGINES: [&str; 8] = ["codex", "claude", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode"];

pub struct CapabilityOptions {
    /// The environment of the worker.
    pub env: Env,
    /// Only what the Bot and its workspace declare.
    pub offline: bool,
}

/// `BotCapabilities`. `load_environment` is
/// `loadGatewayEnvironment(stateDir, "capabilities", env)`, which is ported in
/// `tb_gateway::environment`, above this crate.
pub async fn read_bot_capabilities<F>(state_dir: &str, options: CapabilityOptions, load_environment: impl FnOnce(Env) -> F) -> Res<Value>
where
    F: Future<Output = Res<Env>>,
{
    read_with(state_dir, options, load_environment, |env| create_native_search_mcp_planner(env.clone())().is_some()).await
}

/// What the settings of the Bot say.
struct Settings {
    engine: &'static str,
    /// `None` when they name no usable folder.
    workspace: Option<String>,
}

fn read_settings(scan: &mut Scanner, state_dir: &str) -> Option<Settings> {
    let config = scan.document(&path::join(&[state_dir, "config.json"]), "Bot/config.json", Format::Json);
    let engine = match config.get("engine") {
        None => Some("codex"),
        Some(engine) => ENGINES.into_iter().find(|known| engine.as_str() == Some(*known)),
    };
    let Some(engine) = engine.filter(|_| scan.first_source_was_read()) else {
        scan.warn("config_unreadable");
        return None;
    };
    let workspace = match workspace_override(&config) {
        None => Some(path::join(&[state_dir, "workspace"])),
        Some(chosen) => chosen.as_str().filter(|folder| path::is_absolute(folder)).map(str::to_owned),
    };
    if workspace.is_none() {
        scan.warn("workspace_unknown");
    }
    Some(Settings { engine, workspace })
}

/// `config.workspacePath ?? config.resume?.workspacePath`
fn workspace_override(config: &Map<String, Value>) -> Option<&Value> {
    config.get("workspacePath").filter(|folder| !folder.is_null()).or_else(|| config.get("resume")?.get("workspacePath"))
}

fn page(settings: Option<&Settings>, scan: Scanner) -> Value {
    let (entries, sources, found) = scan.finish();
    let workspace = settings.and_then(|settings| settings.workspace.as_deref());
    obj! {
        "generatedAt": time::now_iso(),
        "engine": settings.map(|settings| settings.engine),
        "workspace": workspace.map(|folder| clean(folder, 1000)),
        "runtime": "unverified",
        "coverage": "partial",
        "entries": entries,
        "sources": sources,
        "warnings": ["runtime_unverified", "partial_catalog"].into_iter().chain(found).collect::<Vec<_>>(),
    }
}

async fn read_with<F>(state_dir: &str, options: CapabilityOptions, load_environment: impl FnOnce(Env) -> F, has_server: impl Fn(&Env) -> bool) -> Res<Value>
where
    F: Future<Output = Res<Env>>,
{
    let CapabilityOptions { env, offline } = options;
    let named = |name: &str| env.get(name).filter(|value| !value.is_empty()).map(str::to_owned);
    let home = named("HOME").or_else(|| named("USERPROFILE")).unwrap_or_else(path::home);
    let folder = state_dir.to_owned();
    let (mut scan, settings) = blocking(move || {
        let mut scan = Scanner::default();
        let settings = read_settings(&mut scan, &folder);
        (scan, settings)
    })
    .await?;
    let Some(Settings { engine, workspace: Some(workspace) }) = &settings else { return Ok(page(settings.as_ref(), scan)) };
    let (engine, workspace) = (*engine, workspace.clone());

    let mut search_env = None;
    if !offline && ["kimi", "deepseek", "claude", "codex", "pi", "opencode"].contains(&engine) {
        match load_environment(env.clone()).await {
            Ok(loaded) => search_env = Some(resolve_search_routing(&loaded)).filter(|routing| routing.enabled).map(|routing| routing.env),
            Err(_) => scan.warn("config_unreadable"),
        }
    }
    if offline {
        scan.warn("offline_workspace_only");
    }
    let (host, bot) = (Host { env, home: home.clone() }, Scope { state_dir: state_dir.to_owned(), workspace: workspace.clone(), offline });
    let mut scan = blocking(move || {
        scan_engine(&mut scan, engine, &host, &bot);
        scan
    })
    .await?;
    if let Some(search_env) = search_env {
        add_managed_search(&mut scan, engine, &search_env, &workspace, &home, has_server).await;
    }
    Ok(page(settings.as_ref(), scan))
}

/// The search server of the program itself, where it is added at launch.
async fn add_managed_search(scan: &mut Scanner, engine: &str, env: &Env, workspace: &str, home: &str, has_server: impl Fn(&Env) -> bool) {
    let mut add = |name: &str, source: &str| {
        scan.add(&Row { kind: "mcp", name, description: "", scope: "bridge", source, status: "configured", transport: Some("stdio") });
    };
    let (existing, source) = match engine {
        "kimi" => return add("cctb_search", "TaroBird / Kimi ACP"),
        "opencode" => return add("cctb_search", "TaroBird / OpenCode ACP"),
        "deepseek" => return add("cctb_search", "TaroBird / DeepSeek Harness"),
        "pi" => (collect_pi_search_mcp_entries(env, workspace, home).await, "TaroBird / Pi"),
        "claude" => (collect_claude_search_mcp_entries(env, workspace).await, "TaroBird / Claude Code"),
        _ => (collect_codex_search_mcp_entries(env, workspace).await, "TaroBird / Codex"),
    };
    // Match launch-time suppression for existing/disabled registrations.
    // This remains a partial config catalog, never a live health claim.
    match existing {
        Ok(existing) if has_server(env) && !search_mcp_blocks_managed(&existing) => add(MANAGED_SEARCH_MCP_NAME, source),
        Ok(_) => {}
        Err(_) => scan.warn("config_unreadable"),
    }
}

#[cfg(test)]
mod tests;
