//! `src/core/engine-factory.ts`: which program answers for this Bot, with which
//! environment and settings, and the bridge around it.
use std::path::Path;
use std::rc::Rc;

use tb_config::bot_instructions::prepare_bot_instructions;
use tb_config::config::{AppConfig, resolve_bridge_config, resolve_instance_name, resolve_instance_state_dir};
use tb_config::deepseek_config_source::{DeepSeekConfigSource, resolve_deep_seek_config_home};
use tb_config::deepseek_models::decode_deep_seek_model;
use tb_config::instance_config::{InstanceConfig, ReadOptions, configured_engine, load_instance_config, read_validated_config_file};
use tb_core_api::Bridge;
use tb_delivery::delivery::has_core_post_turn_delivery;
use tb_engine_antigravity::antigravity_acp_adapter::{AntigravityAcpAdapter, AntigravityAcpAdapterOptions};
use tb_engine_antigravity::antigravity_adapter::{ProcessAntigravityAdapter, ProcessAntigravityAdapterOptions};
use tb_engine_api::{Engine, EngineAdapter};
use tb_engine_claude::stream_adapter::{ClaudeStreamAdapter, ClaudeStreamAdapterOptions};
use tb_engine_codex::app_server::{CodexAppServerAdapter, CodexAppServerOptions};
use tb_engine_codex::process_adapter::{ProcessCodexAdapter, ProcessCodexOptions};
use tb_engine_deepseek::deepseek_harness_adapter::{
    DeepSeekHarnessAdapter, DeepSeekHarnessAdapterOptions, DeepSeekHarnessModelSelection, DeepSeekHarnessPermissionPreset,
};
use tb_engine_deepseek::deepseek_harness_host::{DeepSeekHarnessHost, DeepSeekHarnessHostOptions, DeepSeekHarnessSearchMcp, SharedHome};
use tb_engine_kimi::kimi_acp_adapter::{KimiAcpAdapter, KimiAcpAdapterOptions};
use tb_engine_kit::custom_acp_agents::read_custom_agent_by_id;
use tb_engine_kit::engine_recovery::recovery_budget;
use tb_engine_kit::env::Env;
use tb_engine_omp::omp_rpc_adapter::{OmpRpcAdapter, OmpRpcAdapterOptions};
use tb_engine_omp::omp_rpc_client::OmpLaunchSpec;
use tb_engine_opencode::custom_acp_adapter::{CustomAcpAdapter, CustomAcpAdapterOptions};
use tb_engine_opencode::opencode_acp_adapter::{OpenCodeAcpAdapter, OpenCodeAcpAdapterOptions};
use tb_engine_pi::pi_rpc_adapter::{PiRpcAdapter, PiRpcAdapterOptions};
use tb_engine_pi::pi_rpc_client::PiLaunchSpec;
use tb_gateway::agent_instructions::{AppInstructionOptions, app_agent_instructions};
use tb_gateway::app_tool_registration::capture_app_tool_version;
use tb_js::path::{dirname, join};
use tb_js::string::trim;
use tb_js::{Map, Res, Value, bail, fs, re, warn};
use tb_media::native_search_mcp::create_native_search_mcp_planner;
use tb_media::search_mcp_server::resolve_search_mcp_server_invocation;
use tb_media::search_routing::resolve_search_routing;
use tb_media::telemetry::load_telemetry_adapter_from_env;
use tb_media::turn_pool::{FileTurnPool, FileTurnPoolOptions, TurnPoolMetadata};
use tb_protocol::approval_mode::{ApprovalMode, resolve_approval_mode_for_engine};
use tb_runtime::bridge::{BridgeOptions, EngineBridge, GroupMode};
use tb_runtime::bridge_turn::{check_budget_availability, record_bridge_turn_usage};
use tb_runtime::session_manager::SessionManager;
use tb_state::access_store::AccessStore;
use tb_state::session_store::SessionStore;

const CHANNEL: &str = "gateway";
const TODO_TOOLS: &str = "CLAUDE_CODE_ENABLE_TODO_TOOLS";

/// What `createAdapter` reads of the settings before it starts an engine.
struct RuntimeConfig {
    engine: Engine,
    custom_agent_id: Option<String>,
    approval_mode: ApprovalMode,
    codex_process: bool,
    antigravity_acp: bool,
    claude_chrome: bool,
}

async fn read_instance_runtime_config(config_path: &str) -> Res<RuntimeConfig> {
    let parsed = read_validated_config_file(config_path, ReadOptions::default()).await?;
    let engine = configured_engine(&parsed).unwrap_or(Engine::Codex);
    let text = |name: &str| parsed.get(name).and_then(Value::as_str);
    let is_set = |name: &str| parsed.get(name) == Some(&Value::Bool(true));
    let agent = text("customAgentId").map(trim).filter(|id| engine == Engine::CustomAcp && !id.is_empty());
    Ok(RuntimeConfig {
        engine,
        custom_agent_id: agent.map(str::to_owned),
        approval_mode: resolve_approval_mode_for_engine(engine.as_str(), parsed.get("approvalMode"), is_set("kimiAutoNeverAskAcknowledged")),
        codex_process: text("codexRuntime") == Some("process"),
        // Print mode stays the default until the ACP runtime is accepted.
        antigravity_acp: text("antigravityRuntime") == Some("acp"),
        claude_chrome: is_set("claudeChrome"),
    })
}

fn exists(file: &str) -> bool {
    Path::new(file).exists()
}

async fn is_present(file: &str) -> bool {
    fs::lstat(file).await.is_ok()
}

/// Best effort: Windows may refuse links without developer mode.
async fn symlink_if_missing(source: &str, target: &str) {
    if is_present(target).await {
        return;
    }
    if !is_present(source).await {
        return;
    }
    #[cfg(unix)]
    let _ = tokio::fs::symlink(source, target).await;
    #[cfg(windows)]
    let _ = if std::fs::symlink_metadata(source).is_ok_and(|info| info.is_dir()) {
        tb_engine_deepseek::junction::create(Path::new(source), Path::new(target))
    } else {
        std::os::windows::fs::symlink_file(source, target)
    };
}

fn shared_codex_home(env: &Env) -> Option<String> {
    if let Some(home) = env.get("CODEX_HOME").map(trim).filter(|home| !home.is_empty()) {
        return Some(home.to_owned());
    }
    user_home(env).map(|home| join(&[&home, ".codex"]))
}

/// An empty first variable hides the second one, as in the original.
fn user_home(env: &Env) -> Option<String> {
    let (first, second) = if cfg!(windows) { ("USERPROFILE", "HOME") } else { ("HOME", "USERPROFILE") };
    env.get(first).or_else(|| env.get(second)).filter(|home| !home.is_empty()).map(str::to_owned)
}

async fn link_kimi_shared_skills(env: &Env, workspace_path: &str) -> Res {
    let Some(shared) = shared_codex_home(env) else { return Ok(()) };
    let config_dir = join(&[workspace_path, ".kimi-code"]);
    let (source, target) = (join(&[&shared, "skills"]), join(&[&config_dir, "skills"]));
    fs::mkdir_all(&config_dir, None).await?;
    let Ok(info) = fs::lstat(&target).await else {
        // Missing target gets the simplest zero-copy whole-directory link.
        symlink_if_missing(&source, &target).await;
        return Ok(());
    };
    if !info.is_dir || info.is_symlink {
        return Ok(());
    }
    // Preserve project-owned Kimi skills while exposing missing shared Codex
    // skills one entry at a time. Existing names always win.
    for entry in fs::names(&source).await.unwrap_or_default() {
        symlink_if_missing(&join(&[&source, &entry]), &join(&[&target, &entry])).await;
    }
    Ok(())
}

fn resolve_claude_executable(env: &Env) -> String {
    if let Some(configured) = env.get("CLAUDE_EXECUTABLE").filter(|path| !path.is_empty()) {
        return configured.to_owned();
    }
    if cfg!(windows) {
        let profile = || env.get("USERPROFILE").filter(|path| !path.is_empty()).map(|home| join(&[home, "AppData", "Roaming"]));
        let app_data = env.get("APPDATA").map(str::to_owned).or_else(profile).filter(|path| !path.is_empty());
        let shim = app_data.and_then(|folder| ["claude.cmd", "claude.ps1"].into_iter().map(|name| join(&[&folder, "npm", name])).find(|file| exists(file)));
        if let Some(shim) = shim {
            return shim;
        }
    }
    "claude".to_owned()
}

/// Recursively copies a tree, skipping links and never overwriting an existing
/// file. Returns how many files were copied; safe to repeat.
fn copy_tree(source: &Path, target: &Path) -> usize {
    let Ok(info) = std::fs::symlink_metadata(source) else { return 0 };
    if info.is_file() {
        return usize::from(!target.exists() && std::fs::copy(source, target).is_ok());
    }
    if !info.is_dir() || std::fs::create_dir_all(target).is_err() {
        return 0;
    }
    let entries = std::fs::read_dir(source).into_iter().flatten().flatten();
    entries.map(|entry| copy_tree(&entry.path(), &target.join(entry.file_name()))).sum()
}

/// One-shot migration for upgraders: conversation history and auto-memory of
/// the former engine home move to the directory the spawned Claude CLI uses.
async fn migrate_claude_engine_home(state_dir: &str, env: &Env) -> Res {
    let source = join(&[state_dir, "engine-home", "projects"]);
    if !exists(&source) {
        return Ok(());
    }
    let configured = env.get("CLAUDE_CONFIG_DIR").filter(|path| !path.is_empty()).map(str::to_owned);
    let Some(config_dir) = configured.or_else(|| user_home(env).map(|home| join(&[&home, ".claude"]))) else { return Ok(()) };
    let target = join(&[&config_dir, "projects"]);
    fs::mkdir_all(&target, None).await?;
    let copied = tokio::task::spawn_blocking(move || copy_tree(Path::new(&source), Path::new(&target))).await;
    if copied.is_ok_and(|files| files > 0) {
        // Parked, not deleted: evidence for the operator and a cheap way back.
        // If the rename fails the next start scans again harmlessly.
        let parked = join(&[state_dir, &format!("engine-home.migrated-{}", tb_js::time::now_ms())]);
        let _ = fs::rename(&join(&[state_dir, "engine-home"]), &parked).await;
    }
    Ok(())
}

/// Variables of `env` that replace those of this process in an engine.
const OVERLAY: [&str; 26] = [
    "BRAVE_API_KEY",
    "BRAVE_SEARCH_API_KEY",
    "TAVILY_API_KEY",
    "HOME",
    "APPDATA",
    "USERPROFILE",
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
    "KIMI_CODE_HOME",
    "DSH_HOME",
    "TAROBOT_DSH_DESKTOP_HOME",
    "PI_CODING_AGENT_DIR",
    "PI_CODING_AGENT_SESSION_DIR",
    "PI_CONFIG_DIR",
    "OMP_EXECUTABLE",
    "OMP_CONFIG_DIR",
    "OMP_PROFILE",
    "OPENCODE_EXECUTABLE",
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_DIR",
    "OPENCODE_CONFIG_CONTENT",
    "TAROBOT_STATE_DIR",
    "TAROBOT_INSTANCE",
    "TAROCUB_INSTANCE",
    "CODEX_TELEGRAM_INSTANCE",
    "ANTIGRAVITY_EXECUTABLE",
];

/// The environment of engine processes: this process's own, with the given
/// values on top. The secrets of the worker are left out, so an engine child
/// and the tools it runs cannot read them.
pub fn build_engine_environment(env: &Env) -> Res<Env> {
    let mut child = Env::current();
    // A worker merges loaded values with its own environment; absence in the
    // loaded map cannot erase an inherited MCP-only marker.
    for name in ["TELEGRAM_BOT_TOKEN", "CCTB_SEND_TOKEN", "TAROBOT_SEARCH_CREDENTIAL_FALLBACK"] {
        child.remove(name);
    }
    for name in OVERLAY {
        if let Some(value) = env.get(name) {
            child.set(name, value);
        }
    }
    let mut identity = env.clone();
    for name in ["HOME", "USERPROFILE"] {
        if let (None, Some(value)) = (env.get(name), child.get(name)) {
            identity.set(name, value);
        }
    }
    child.set("TAROBOT_INSTANCE", resolve_instance_name(env, "default")?);
    child.set("TAROBOT_STATE_DIR", resolve_instance_state_dir(&identity)?);
    for name in [
        "CCTB_LARK_STATE_DIR",
        "CODEX_TELEGRAM_STATE_DIR",
        "CCTB_LARK_INSTANCE",
        "CODEX_TELEGRAM_INSTANCE",
        "TAROCUB_INSTANCE",
        "CCTB_LARK_ACTIVE_TURN",
        "CCTB_LARK_ACTIVE_INSTANCE",
        "CCTB_LARK_ACTIVE_STATE_DIR",
    ] {
        child.remove(name);
    }
    Ok(child)
}

/// Claude keeps its todo list to itself when it runs without a terminal. Bots
/// show it on the card; a value the user set themselves stays.
fn claude_environment(mut child: Env) -> Env {
    if !child.has(TODO_TOOLS) {
        child.set(TODO_TOOLS, "1");
    }
    child
}

/// How many turns of all Bots may run at once; 0 means no limit.
pub fn resolve_max_concurrent_turns(env: &Env) -> usize {
    let raw =
        ["TAROBOT_MAX_CONCURRENT_TURNS", "TAROCUB_MAX_CONCURRENT_TURNS", "CODEX_TELEGRAM_MAX_CONCURRENT_TURNS"].into_iter().find_map(|name| env.get(name));
    // `parseInt`: leading digits count, words such as "off" mean no limit.
    let digits = raw.and_then(|raw| re!(r"^\+?\d+").exec(trim(raw)).map(|found| found.at(0).trim_start_matches('+').to_owned()));
    digits.map_or(0, |digits| digits.parse().unwrap_or(usize::MAX))
}

fn deep_seek_permission_preset(approval_mode: ApprovalMode) -> DeepSeekHarnessPermissionPreset {
    match approval_mode {
        ApprovalMode::Bypass => DeepSeekHarnessPermissionPreset::DangerFullAccess,
        ApprovalMode::FullAuto => DeepSeekHarnessPermissionPreset::FullAuto,
        _ => DeepSeekHarnessPermissionPreset::WorkspaceWrite,
    }
}

fn deep_seek_model_selection(config: &InstanceConfig) -> Res<Option<DeepSeekHarnessModelSelection>> {
    let model = config.model.as_deref().map(trim).filter(|model| !model.is_empty());
    let reasoning_effort = config.effort.map(|effort| effort.as_str().to_owned());
    let Some(model) = model else {
        return Ok(reasoning_effort.map(|effort| DeepSeekHarnessModelSelection { reasoning_effort: Some(effort), ..Default::default() }));
    };
    let (provider, model) = match decode_deep_seek_model(model) {
        Some((provider, model_id)) => (Some(provider), model_id),
        None if model.starts_with("dsh-model:") => bail!("DeepSeek Harness model_id_invalid"),
        None => (None, model.to_owned()),
    };
    Ok(Some(DeepSeekHarnessModelSelection { provider, model: Some(model), reasoning_effort }))
}

/// A bad host folder reads as "not registered", like the original's own error.
fn custom_agent(env: &Env, state_dir: &str, id: Option<&str>) -> Res<tb_engine_kit::custom_acp_agents::StoredCustomAgent> {
    let Some(id) = id else { bail!("Bot is configured for custom-acp without a customAgentId.") };
    let host_dir = env.get("TAROBOT_HOST_DIR").filter(|folder| !folder.is_empty()).map(str::to_owned);
    let host_dir = host_dir.unwrap_or_else(|| tb_js::path::resolve(&[state_dir, "..", ".."]));
    match read_custom_agent_by_id(&host_dir, id)? {
        Some(agent) => Ok(agent),
        None => bail!("Host-local custom ACP agent \"{id}\" is not registered on this Host."),
    }
}

async fn create_adapter(env: &Env, config: &AppConfig, config_path: &str) -> Res<Rc<dyn EngineAdapter>> {
    let runtime = read_instance_runtime_config(config_path).await?;
    let state_dir = config.state_dir.as_str();
    let workspace_path = join(&[state_dir, "workspace"]);
    let child_env = build_engine_environment(env)?;
    let native_search_mcp = || Some(create_native_search_mcp_planner(child_env.clone()));
    let config_path = Some(config_path.to_owned());
    let antigravity = || env.get("ANTIGRAVITY_EXECUTABLE").filter(|path| !path.is_empty()).unwrap_or(&config.antigravity_executable).to_owned();
    if runtime.engine == Engine::Claude {
        // Bots inherit the user's own Claude directory, so all of them and the
        // user's CLI renew the same sign-in.
        migrate_claude_engine_home(state_dir, env).await?;
    }
    fs::mkdir_all(&workspace_path, None).await?;
    Ok(match runtime.engine {
        Engine::Omp => Rc::new(OmpRpcAdapter::new(OmpRpcAdapterOptions {
            launch: OmpLaunchSpec { command: config.omp_executable.clone(), args: Vec::new() },
            workspace_path,
            state_dir: state_dir.to_owned(),
            child_env,
            config_path,
            carries_host_directives: Some(Rc::new(has_core_post_turn_delivery)),
            ..Default::default()
        })),
        Engine::Opencode => Rc::new(OpenCodeAcpAdapter::new(
            &config.opencode_executable,
            OpenCodeAcpAdapterOptions {
                child_env: Some(child_env),
                config_path,
                usage_state_path: Some(join(&[state_dir, "opencode-session-usage.json"])),
                workspace_path,
                ..Default::default()
            },
        )),
        Engine::CustomAcp => {
            let agent = custom_agent(env, state_dir, runtime.custom_agent_id.as_deref())?;
            let options = CustomAcpAdapterOptions { child_env: Some(child_env), config_path, workspace_path: Some(workspace_path), ..Default::default() };
            Rc::new(CustomAcpAdapter::new(agent, options))
        }
        Engine::Pi => Rc::new(PiRpcAdapter::new(PiRpcAdapterOptions {
            native_search_mcp: native_search_mcp(),
            config_path,
            // Replies the adapter writes for Pi's own commands are shown, never executed as delivery.
            carries_host_directives: Some(Rc::new(has_core_post_turn_delivery)),
            // Pi has no native turn deadline; retain an inactivity watchdog only.
            turn_timeout_ms: Some(None),
            ..PiRpcAdapterOptions::new(PiLaunchSpec { command: config.pi_executable.clone(), args: Vec::new() }, workspace_path, state_dir, child_env.clone())
        })),
        Engine::Claude => Rc::new(ClaudeStreamAdapter::new(
            resolve_claude_executable(env),
            ClaudeStreamAdapterOptions {
                native_search_mcp: native_search_mcp(),
                child_env: Some(claude_environment(child_env)),
                config_path,
                recovery_state_path: Some(join(&[state_dir, "claude-turn-recovery.json"])),
                usage_state_path: Some(join(&[state_dir, "claude-session-usage.json"])),
                workspace_path: Some(workspace_path),
                enable_chrome_integration: runtime.claude_chrome,
                ..Default::default()
            },
        )),
        Engine::Antigravity if runtime.antigravity_acp => Rc::new(AntigravityAcpAdapter::new(
            antigravity(),
            AntigravityAcpAdapterOptions { child_env: Some(child_env), config_path, workspace_path, ..Default::default() },
        )),
        Engine::Antigravity => Rc::new(ProcessAntigravityAdapter::new(
            antigravity(),
            ProcessAntigravityAdapterOptions { child_env: Some(child_env), config_path, workspace_path: Some(workspace_path), ..Default::default() },
        )),
        Engine::Kimi => {
            link_kimi_shared_skills(env, &workspace_path).await?;
            let adapter = KimiAcpAdapter::new(
                &config.kimi_executable,
                KimiAcpAdapterOptions { child_env: Some(child_env), config_path, workspace_path: Some(workspace_path), ..Default::default() },
            );
            let instructions = app_agent_instructions(&AppInstructionOptions { engine: Some(Engine::Kimi), ..Default::default() });
            adapter.sync_default_workspace_instructions(Some(&instructions)).await?;
            Rc::new(adapter)
        }
        Engine::Deepseek => deep_seek_adapter(config, &child_env, config_path, workspace_path, runtime.approval_mode).await?,
        // Same reasons as for Claude: the user's own Codex directory is shared.
        Engine::Codex if runtime.codex_process => Rc::new(ProcessCodexAdapter::new(
            &config.codex_executable,
            ProcessCodexOptions {
                native_search_mcp: native_search_mcp(),
                child_env: Some(child_env),
                config_path,
                workspace_path: Some(workspace_path),
                ..Default::default()
            },
        )),
        Engine::Codex => {
            let state = state_dir.to_owned();
            Rc::new(CodexAppServerAdapter::new(
                &config.codex_executable,
                &workspace_path,
                CodexAppServerOptions {
                    native_search_mcp: native_search_mcp(),
                    child_env: Some(child_env),
                    config_path,
                    has_app_tool_registration: Some(Rc::new(move |thread_id| {
                        let state = state.clone();
                        Box::pin(async move { Ok(capture_app_tool_version(&state, &thread_id).await?.is_some()) })
                    })),
                    ..Default::default()
                },
            ))
        }
    })
}

/// The plugin with the App's own tools. The original looks next to its own
/// file; the Host names the program that would have loaded it.
fn deep_seek_app_plugin() -> Option<String> {
    let entrypoint = tb_engine_kit::env::var("TAROBOT_CLI_ENTRYPOINT").filter(|file| !file.is_empty())?;
    Some(join(&[&dirname(&entrypoint), "codex", "deepseek-app-plugin.js"]))
}

async fn deep_seek_adapter(
    config: &AppConfig,
    child_env: &Env,
    config_path: Option<String>,
    workspace_path: String,
    approval_mode: ApprovalMode,
) -> Res<Rc<dyn EngineAdapter>> {
    let search = resolve_search_routing(child_env);
    let settings = load_instance_config(&config.state_dir).await;
    let invocation = search
        .enabled
        .then(resolve_search_mcp_server_invocation)
        .and_then(|found| found.inspect_err(|_| warn!("[search] Managed Search MCP entrypoint unavailable; keeping native search.")).ok());
    let search_mcp_enabled = invocation.is_some();
    let source = settings.deepseek_config_source.unwrap_or(DeepSeekConfigSource::Web);
    let shared_home = match source {
        DeepSeekConfigSource::Desktop => {
            let env = search.env.clone();
            SharedHome::Resolve(Rc::new(move || {
                let env = env.clone();
                Box::pin(async move { resolve_deep_seek_config_home(&env, source).await })
            }))
        }
        DeepSeekConfigSource::Web => SharedHome::At(config.deepseek_home.clone()),
    };
    let host = DeepSeekHarnessHost::new(DeepSeekHarnessHostOptions {
        source: Some(source),
        search_mcp: invocation.map(|found| DeepSeekHarnessSearchMcp { command: found.command, args: found.args, cwd: workspace_path.clone() }),
        app_plugin_path: deep_seek_app_plugin(),
        child_env: Some(search.env.clone()),
        on_diagnostic: Some(Rc::new(|message: &str| warn!("{message}"))),
        ..DeepSeekHarnessHostOptions::new(&config.deepseek_executable, shared_home.clone(), &config.state_dir, &workspace_path)
    });
    Ok(Rc::new(DeepSeekHarnessAdapter::new(DeepSeekHarnessAdapterOptions {
        search_mcp_enabled,
        shared_home: Some(shared_home),
        source,
        child_env: Some(search.env),
        config_path,
        goal_state_path: Some(join(&[&config.state_dir, "deepseek-goals.json"])),
        permission_preset: deep_seek_permission_preset(approval_mode),
        model: deep_seek_model_selection(&settings)?,
        ..DeepSeekHarnessAdapterOptions::new(Rc::new(host), workspace_path)
    })))
}

/// `createGatewayBridge`
pub async fn create_gateway_bridge(env: &Env) -> Res<Bridge> {
    let config = resolve_bridge_config(env)?;
    let state_dir = config.state_dir.clone();
    let instructions = prepare_bot_instructions(&state_dir).await?;
    let config_path = join(&[&state_dir, "config.json"]);
    let adapter = create_adapter(env, &config, &config_path).await?;
    let telemetry = load_telemetry_adapter_from_env(env);
    let tags: Map<String, Value> =
        [("channel", CHANNEL), ("instanceName", &config.instance_name)].map(|(name, value)| (name.to_owned(), value.into())).into_iter().collect();
    let max_active = resolve_max_concurrent_turns(env);
    let turn_pool = (max_active > 0).then(|| {
        FileTurnPool::new(FileTurnPoolOptions {
            max_active: max_active as f64,
            pool_path: env.get("TAROCUB_TURN_POOL_PATH").filter(|path| !path.is_empty()).map(str::to_owned),
            telemetry: Some(telemetry.clone()),
            telemetry_tags: tags.clone(),
            ..Default::default()
        })
    });
    let (groups, attempts, budget) = (state_dir.clone(), state_dir.clone(), state_dir);
    let options = BridgeOptions {
        bot_instructions_path: Some(instructions),
        load_group_mode: Some(Rc::new(move || {
            let state_dir = groups.clone();
            Box::pin(async move {
                let mode = load_instance_config(&state_dir).await.group_mode;
                Ok(GroupMode { enabled: mode.enabled, allowed_chat_ids: mode.allowed_chat_ids })
            })
        })),
        record_failed_attempt: Some(Rc::new(move |receipt| {
            let state_dir = attempts.clone();
            Box::pin(async move { record_bridge_turn_usage(&state_dir, receipt.usage.as_ref(), None).await.map(drop) })
        })),
        before_retry: Some(Rc::new(move |locale| {
            let (state_dir, config_path) = (budget.clone(), config_path.clone());
            Box::pin(async move {
                // Reload fail-closed: configuration and budget may change during a wait.
                let options = ReadOptions { for_execution: true, require_valid_budget: true, ..ReadOptions::default() };
                let latest = read_validated_config_file(&config_path, options).await?;
                let limit = latest.get("budgetUsd").and_then(Value::as_f64);
                match check_budget_availability(&state_dir, limit, locale).await? {
                    Some(exhausted) => Err(recovery_budget(&exhausted.message)),
                    None => Ok(()),
                }
            })
        })),
        turn_pool,
        turn_pool_metadata: TurnPoolMetadata { channel: Some(CHANNEL.to_owned()), instance_name: Some(config.instance_name.clone()), ..Default::default() },
        telemetry: Some(telemetry),
        telemetry_tags: tags,
        ..Default::default()
    };
    let access = Rc::new(AccessStore::new(&config.access_state_path));
    let sessions = Rc::new(SessionManager::new(Rc::new(SessionStore::new(&config.session_state_path))));
    Ok(Rc::new(EngineBridge::new(access, sessions, adapter, options)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claude_bot_shows_its_todo_list_unless_the_user_says_otherwise() {
        assert_eq!(claude_environment(Env::new()).get(TODO_TOOLS), Some("1"));
        for own in ["0", "", "1"] {
            let mut env = Env::new();
            env.set(TODO_TOOLS, own);
            assert_eq!(claude_environment(env).get(TODO_TOOLS), Some(own));
        }
    }
}
