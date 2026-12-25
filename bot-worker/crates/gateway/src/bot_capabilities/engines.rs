//! Where each engine declares its skills and MCP servers.
use std::collections::HashSet;

use tb_engine_kit::Env;
use tb_engine_kit::omp_executable::omp_agent_dir;
use tb_engine_kit::opencode_executable::opencode_config_dir;
use tb_engine_pi::pi_session_store::pi_agent_dir;
use tb_js::json::{Map, Value};
use tb_js::string::trim;
use tb_js::{json::ValueExt, path};

use super::scanner::{Disabled, Format, Scanner, canonical, clean, fields, real_path, strings};

/// One registered Bot: its own state, workspace and project-scoped settings.
pub(super) struct Scope {
    pub state_dir: String,
    pub workspace: String,
    /// Leaves out what belongs to the user of the host.
    pub offline: bool,
}

pub(super) struct Host {
    pub env: Env,
    pub home: String,
}

impl Host {
    /// `env.NAME || otherwise`
    fn folder(&self, name: &str, otherwise: &str) -> String {
        match self.env.get(name).filter(|value| !value.is_empty()) {
            Some(folder) => folder.to_owned(),
            None => self.home(otherwise),
        }
    }
    fn home(&self, relative: &str) -> String {
        path::join(&[&self.home, relative])
    }
    fn set(&self, name: &str) -> Option<&str> {
        self.env.get(name).map(trim).filter(|value| !value.is_empty())
    }
}

const USER: &str = "user";
const WORKSPACE: &str = "workspace";

/// Native skill/MCP declarations of one engine.
pub(super) fn scan_engine(scan: &mut Scanner, engine: &str, host: &Host, bot: &Scope) {
    match engine {
        "codex" => codex(scan, host, bot),
        "claude" => claude(scan, host, bot),
        "kimi" => kimi(scan, host, bot),
        "antigravity" => antigravity(scan, host, bot),
        "pi" => pi(scan, host, bot),
        "omp" => omp(scan, host, bot),
        "opencode" => opencode(scan, host, bot),
        _ => deepseek(scan, bot),
    }
}

impl Scope {
    fn file(&self, relative: &str) -> String {
        path::join(&[&self.workspace, relative])
    }
}

/// A file or folder of the workspace, labelled by its own path.
fn workspace_mcp(scan: &mut Scanner, bot: &Scope, relative: &str, disabled: &[String]) {
    scan.json_mcp(&bot.file(relative), &format!("workspace/{relative}"), WORKSPACE, disabled);
}
fn workspace_skills(scan: &mut Scanner, bot: &Scope, relative: &str) {
    scan.skills(&bot.file(relative), &format!("workspace/{relative}"), WORKSPACE, false);
}
fn workspace_pi_skills(scan: &mut Scanner, bot: &Scope, relative: &str) {
    scan.pi_skills(&bot.file(relative), &format!("workspace/{relative}"), WORKSPACE);
}

fn codex(scan: &mut Scanner, host: &Host, bot: &Scope) {
    let codex_home = host.folder("CODEX_HOME", ".codex");
    let user = (path::join(&[&codex_home, "config.toml"]), "$CODEX_HOME/config.toml", USER);
    let workspace = (bot.file(".codex/config.toml"), "workspace/.codex/config.toml", WORKSPACE);
    for (file, label, scope) in (!bot.offline).then_some(user).into_iter().chain([workspace]) {
        let data = scan.document(&file, label, Format::Toml);
        scan.mcp(data.get("mcp_servers"), label, scope, Disabled::default());
        let overrides = data.get("skills").and_then(|skills| skills.arr_prop("config"));
        for skill in overrides.into_iter().flatten().filter(|skill| skill.bool_prop("enabled") == Some(false)) {
            let Some(skill) = skill.str_prop("path") else { continue };
            let skill = path::resolve(&[&path::dirname(&file), skill]);
            scan.disabled_skills.insert(real_path(&skill));
            scan.disabled_skills.insert(skill);
        }
    }
    if !bot.offline {
        scan.skills(&path::join(&[&codex_home, "skills"]), "$CODEX_HOME/skills", USER, false);
        scan.skills(&host.home(".agents/skills"), "~/.agents/skills", USER, false);
    }
    workspace_skills(scan, bot, ".agents/skills");
}

fn claude(scan: &mut Scanner, host: &Host, bot: &Scope) {
    let claude_home = host.folder("CLAUDE_CONFIG_DIR", ".claude");
    let mut settings = Vec::new();
    if !bot.offline {
        settings.push(scan.document(&path::join(&[&claude_home, "settings.json"]), "$CLAUDE_CONFIG_DIR/settings.json", Format::Json));
    }
    for name in [".claude/settings.json", ".claude/settings.local.json"] {
        settings.push(scan.document(&bot.file(name), &format!("workspace/{name}"), Format::Json));
    }
    let mut disabled: Vec<String> = settings.iter().flat_map(|settings| strings(settings.get("disabledMcpjsonServers"))).collect();
    if !bot.offline {
        disabled.extend(claude_user(scan, host, bot, &claude_home, &settings));
    }
    workspace_mcp(scan, bot, ".mcp.json", &disabled);
    workspace_skills(scan, bot, ".claude/skills");
}

/// Which keys of the user's files mean the workspace of this Bot.
struct Workspace {
    keys: HashSet<String>,
    physical: String,
}

impl Workspace {
    fn new(workspace: &str) -> Self {
        let physical = real_path(workspace);
        let keys = [workspace, physical.as_str()].into_iter().flat_map(|name| [name.to_owned(), name.replace('\\', "/")]).collect();
        Self { keys, physical }
    }
    fn is(&self, name: &str) -> bool {
        self.keys.contains(name) || path::is_absolute(name) && canonical(name).is_ok_and(|real| real == self.physical)
    }
}

/// `data.projects[workspace]`
fn claude_project(scan: &mut Scanner, data: &Map<String, Value>, workspace: &Workspace) -> Map<String, Value> {
    let object = |value: &Value| value.as_object().cloned().unwrap_or_default();
    let projects: Vec<(&String, &Value)> = fields(data.get("projects")).collect();
    let mut project = projects.iter().find(|(key, _)| workspace.keys.contains(*key)).map(|(_, value)| object(value)).unwrap_or_default();
    if project.is_empty() {
        if let Some((_, value)) = projects.iter().take(512).find(|(key, _)| workspace.is(key)) {
            project = object(value);
        }
        if projects.len() > 512 && project.is_empty() {
            scan.warn("scan_limited");
        }
    }
    project
}

/// Returns the servers this project turned off.
fn claude_user(scan: &mut Scanner, host: &Host, bot: &Scope, claude_home: &str, settings: &[Map<String, Value>]) -> Vec<String> {
    let own_home = host.env.get("CLAUDE_CONFIG_DIR").is_some_and(|folder| !folder.is_empty());
    let file = if own_home { path::join(&[claude_home, ".claude.json"]) } else { host.home(".claude.json") };
    let data = scan.large_document(&file, "~/.claude.json", Format::Json, 32 * 1024 * 1024);
    let workspace = Workspace::new(&bot.workspace);
    let project = claude_project(scan, &data, &workspace);
    let disabled = strings(project.get("disabledMcpServers"));
    let off = Disabled { names: &disabled, all: false };
    scan.mcp(data.get("mcpServers"), "~/.claude.json", USER, off);
    scan.mcp(project.get("mcpServers"), "~/.claude.json · workspace", WORKSPACE, off);
    scan.skills(&path::join(&[claude_home, "skills"]), "$CLAUDE_CONFIG_DIR/skills", USER, false);

    let installed =
        scan.document(&path::join(&[claude_home, "plugins/installed_plugins.json"]), "$CLAUDE_CONFIG_DIR/plugins/installed_plugins.json", Format::Json);
    // The last settings that name a plugin decide.
    let is_disabled = |plugin: &str| {
        let enabled = settings.iter().rev().find_map(|settings| settings.get("enabledPlugins")?.as_object()?.get(plugin));
        enabled == Some(&Value::Bool(false))
    };
    let mut seen = HashSet::new();
    let plugins = fields(installed.get("plugins")).flat_map(|(name, records)| records.as_array().into_iter().flatten().map(move |record| (name, record)));
    for (name, record) in plugins {
        let Some(root) = record.str_prop("installPath").filter(|root| path::is_absolute(root)) else { continue };
        // A project/local plugin belongs to its own project, never to the user scope.
        let elsewhere = match record.prop("projectPath").filter(|project| project.truthy()) {
            Some(project) => !project.as_str().is_some_and(|project| workspace.is(project)),
            None => matches!(record.str_prop("scope"), Some("project" | "local")),
        };
        if elsewhere || !seen.insert((name, real_path(root))) {
            continue;
        }
        if seen.len() > 60 {
            scan.warn("scan_limited");
            break;
        }
        claude_plugin(scan, root, &format!("plugin:{}", clean(name, 120)), is_disabled(name));
    }
    disabled
}

fn claude_plugin(scan: &mut Scanner, root: &str, label: &str, disabled: bool) {
    let off = Disabled { names: &[], all: disabled };
    scan.skills(&path::join(&[root, "skills"]), &format!("{label}/skills"), "plugin", disabled);
    let (manifest_label, servers_label) = (format!("{label}/plugin.json"), format!("{label}/.mcp.json"));
    let manifest = scan.document(&path::join(&[root, ".claude-plugin/plugin.json"]), &manifest_label, Format::Json);
    let config = scan.document(&path::join(&[root, ".mcp.json"]), &servers_label, Format::Json);
    match config.get("mcpServers").filter(|servers| !servers.is_null()) {
        Some(servers) => scan.mcp(Some(servers), &servers_label, "plugin", off),
        // The file may also be the list itself.
        None => scan.mcp(Some(&Value::Object(config)), &servers_label, "plugin", off),
    }
    scan.mcp(manifest.get("mcpServers"), &manifest_label, "plugin", off);
}

fn kimi(scan: &mut Scanner, host: &Host, bot: &Scope) {
    if !bot.offline {
        let kimi_home = host.folder("KIMI_CODE_HOME", ".kimi-code");
        scan.json_mcp(&path::join(&[&kimi_home, "mcp.json"]), "$KIMI_CODE_HOME/mcp.json", USER, &[]);
        scan.skills(&path::join(&[&kimi_home, "skills"]), "$KIMI_CODE_HOME/skills", USER, false);
        scan.skills(&host.home(".agents/skills"), "~/.agents/skills", USER, false);
    }
    workspace_mcp(scan, bot, ".kimi-code/mcp.json", &[]);
    workspace_skills(scan, bot, ".kimi-code/skills");
    workspace_skills(scan, bot, ".agents/skills");
}

fn antigravity(scan: &mut Scanner, host: &Host, bot: &Scope) {
    if !bot.offline {
        scan.json_mcp(&host.home(".gemini/config/mcp_config.json"), "~/.gemini/config/mcp_config.json", USER, &[]);
        scan.skills(&host.home(".gemini/antigravity-cli/skills"), "~/.gemini/antigravity-cli/skills", USER, false);
    }
    workspace_mcp(scan, bot, ".agents/mcp_config.json", &[]);
    workspace_skills(scan, bot, ".agents/skills");
}

fn pi(scan: &mut Scanner, host: &Host, bot: &Scope) {
    if !bot.offline {
        let agent_dir = pi_agent_dir(&host.env, &host.home, Some(&bot.workspace));
        agent_folder(scan, host, &agent_dir, "$PI_CODING_AGENT_DIR");
    }
    // Declared metadata only. Pi's native trust gate decides whether project
    // resources actually load; this scanner never grants that trust.
    workspace_mcp(scan, bot, ".pi/mcp.json", &[]);
    workspace_pi_skills(scan, bot, ".pi/skills");
    workspace_pi_skills(scan, bot, ".agents/skills");
}

fn omp(scan: &mut Scanner, host: &Host, bot: &Scope) {
    if !bot.offline {
        let agent_dir = omp_agent_dir(&host.env, &host.home, Some(&bot.workspace));
        let label = match host.set("OMP_PROFILE") {
            Some(profile) => format!("$OMP_PROFILE({})", clean(profile, 64)),
            None if host.set("PI_CODING_AGENT_DIR").is_some() => "$PI_CODING_AGENT_DIR".to_owned(),
            None if host.set("PI_CONFIG_DIR").or_else(|| host.set("OMP_CONFIG_DIR")).is_some() => "$OMP_CONFIG_DIR/agent".to_owned(),
            None => "~/.omp/agent".to_owned(),
        };
        agent_folder(scan, host, &agent_dir, &label);
    }
    workspace_mcp(scan, bot, ".omp/mcp.json", &[]);
    workspace_pi_skills(scan, bot, ".omp/skills");
    workspace_pi_skills(scan, bot, ".agents/skills");
}

/// The user's part, which Pi and omp share.
fn agent_folder(scan: &mut Scanner, host: &Host, agent_dir: &str, label: &str) {
    scan.json_mcp(&path::join(&[agent_dir, "mcp.json"]), &format!("{label}/mcp.json"), USER, &[]);
    scan.pi_skills(&path::join(&[agent_dir, "skills"]), &format!("{label}/skills"), USER);
    scan.pi_skills(&host.home(".agents/skills"), "~/.agents/skills", USER);
}

fn opencode(scan: &mut Scanner, host: &Host, bot: &Scope) {
    let config = |scan: &mut Scanner, file: &str, label: &str, scope: &'static str| {
        let format = if file.ends_with(".jsonc") { Format::Jsonc } else { Format::Json };
        let data = scan.document(file, label, format);
        let servers = data.get("mcp").filter(|servers| !servers.is_null()).or_else(|| data.get("mcpServers"));
        scan.mcp(servers, label, scope, Disabled::default());
    };
    if !bot.offline {
        let config_dir = opencode_config_dir(&host.env, &host.home, Some(&bot.workspace));
        if let Some(file) = host.set("OPENCODE_CONFIG") {
            config(scan, file, "$OPENCODE_CONFIG", USER);
        }
        for name in ["opencode.json", "opencode.jsonc"] {
            config(scan, &path::join(&[&config_dir, name]), &format!("~/.config/opencode/{name}"), USER);
        }
        scan.skills(&path::join(&[&config_dir, "skills"]), "~/.config/opencode/skills", USER, false);
        scan.skills(&host.home(".agents/skills"), "~/.agents/skills", USER, false);
    }
    for name in ["opencode.json", "opencode.jsonc"] {
        config(scan, &bot.file(name), &format!("workspace/{name}"), WORKSPACE);
    }
    workspace_skills(scan, bot, ".opencode/skills");
    workspace_skills(scan, bot, ".agents/skills");
}

/// Harness patches can contain executable !!js and profile/plugin indirection.
/// Do not evaluate them or pretend a filesystem scan knows the effective graph.
fn deepseek(scan: &mut Scanner, bot: &Scope) {
    scan.warn("deepseek_dynamic_config");
    scan.skills(&path::join(&[&bot.state_dir, "dsh-home/skills"]), "Bot/dsh-home/skills", "bot", false);
    workspace_skills(scan, bot, ".dsh/skills");
}
