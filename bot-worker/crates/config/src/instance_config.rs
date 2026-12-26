//! `src/state/instance-config.ts`: reading and changing a Bot's `config.json`.
use tb_engine_api::{Effort, Engine, Locale, SpeedTier};
use tb_engine_kit::Env;
use tb_js::fs::Flag;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Map, Res, Value, bail, fs};
use tb_locale::normalize_locale;
use tb_protocol::approval_mode::{ApprovalMode, normalize_approval_mode, resolve_approval_mode_for_engine};
use tb_protocol::config_file_schema::{config_file_schema, format_schema_error};
use tb_protocol::speed::{normalize_codex_service_tier, normalize_omp_service_tier};
use tb_state::cron_timezone::{normalize_cron_timezone, resolve_default_cron_timezone};
use tb_state::engine_config_error::{EngineConfigSetting, engine_config_error};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
pub use tb_state::session_store::ResumeState;
use tb_state::state_permissions::STATE_FILE_MODE;

use crate::config_text::{config_file_text, integer, is_true, parse_config, trimmed};
use crate::custom_catalog_max::declares_codex_max;
use crate::deepseek_config_source::DeepSeekConfigSource;
pub use crate::effort_rules::*;
use crate::files::{self, log, now_ms};

/// The settings as they are in the file, checked against `config_file_schema`.
pub type ConfigFile = Map<String, Value>;

/// Copy on read; the next explicit settings update writes only canonical keys.
fn normalize_config_names(record: &mut ConfigFile) {
    for (old_key, key) in [("larkElementStream", "elementStream"), ("larkSteerEnabled", "steerEnabled"), ("larkSteerWindowSeconds", "steerWindowSeconds")] {
        if let Some(value) = record.shift_remove(old_key)
            && !record.contains_key(key)
        {
            record.insert(key.to_owned(), value);
        }
    }
}

/// Default steer eligibility window: a running turn accepts mid-turn steering for
/// its first 30s; later messages queue as their own turn. `/steer <seconds>` tunes it,
/// 0 = unlimited, `/steer off` disables steering entirely.
pub const DEFAULT_STEER_WINDOW_SECONDS: u64 = 30;

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceProfile {
    pub name: String,
    pub path: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GroupModeConfig {
    pub enabled: bool,
    pub allowed_chat_ids: Vec<i64>,
    pub listen_all_chat_ids: Vec<i64>,
}

impl Default for GroupModeConfig {
    fn default() -> Self {
        Self { enabled: true, allowed_chat_ids: Vec::new(), listen_all_chat_ids: Vec::new() }
    }
}

/// The settings with their defaults filled in. `meeting` of the original is
/// left out: only the Feishu profile reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct InstanceConfig {
    pub deepseek_config_source: Option<DeepSeekConfigSource>,
    pub engine: Engine,
    /// Host-local custom ACP agent ID when `engine` is `custom-acp`.
    pub custom_agent_id: Option<String>,
    /// `role === "dispatcher"`: this Bot receives the host-owned dispatcher contract each turn.
    pub is_dispatcher: bool,
    /// Claude native Chrome integration. Only meaningful for the Claude engine.
    pub claude_chrome: bool,
    /// `antigravityRuntime === "acp"`: the Antigravity ACP runtime is selected (applied at Bot start).
    pub antigravity_acp: bool,
    /// The saved Normal policy still requires approval for a whole sandboxed turn.
    pub antigravity_legacy_normal: bool,
    pub locale: Locale,
    /// 0, 1 or 2.
    pub verbosity: u8,
    pub budget_usd: Option<f64>,
    pub effort: Option<Effort>,
    pub model: Option<String>,
    pub codex_service_tier: Option<SpeedTier>,
    pub claude_fast_mode: Option<bool>,
    pub omp_service_tier: Option<SpeedTier>,
    /// Element-level streaming (native typewriter). `None` = on (default); `false` = /stream off.
    pub element_stream: Option<bool>,
    /// Lift the bridge runtime watchdog. `None`/`false` = cap enforced; `true` = /timeout off.
    pub disable_runtime_timeout: Option<bool>,
    /// Mid-turn steering. `None`/`true` = enabled (default); `false` = /steer off (mid-turn messages always queue).
    pub steer_enabled: Option<bool>,
    /// Steer eligibility window in seconds. `None` = default (30); 0 = unlimited (steer any time).
    pub steer_window_seconds: Option<u64>,
    pub timezone: String,
    pub resume: Option<ResumeState>,
    pub workspace_path: Option<String>,
    pub workspace_profiles: Vec<WorkspaceProfile>,
    pub group_mode: GroupModeConfig,
}

impl Default for InstanceConfig {
    /// `DEFAULT_INSTANCE_CONFIG`
    fn default() -> Self {
        // Decided once, when the program starts to use it, as in the original.
        thread_local!(static TIMEZONE: String = resolve_default_cron_timezone());
        Self {
            deepseek_config_source: None,
            engine: Engine::Codex,
            custom_agent_id: None,
            is_dispatcher: false,
            claude_chrome: false,
            antigravity_acp: false,
            antigravity_legacy_normal: false,
            locale: Locale::En,
            verbosity: 1,
            budget_usd: None,
            effort: None,
            model: None,
            codex_service_tier: None,
            claude_fast_mode: None,
            omp_service_tier: None,
            element_stream: None,
            disable_runtime_timeout: None,
            steer_enabled: None,
            steer_window_seconds: None,
            timezone: TIMEZONE.with(Clone::clone),
            resume: None,
            workspace_path: None,
            workspace_profiles: Vec::new(),
            group_mode: GroupModeConfig::default(),
        }
    }
}

/// The engine a settings file names, if it is one.
pub fn configured_engine(config: &ConfigFile) -> Option<Engine> {
    config.get("engine").and_then(Value::as_str).and_then(Engine::from_name)
}

fn configured_effort(config: &ConfigFile) -> Option<Effort> {
    config.get("effort").and_then(Value::as_str).and_then(Effort::from_name)
}

async fn sanitize_config_compatibility(mut config: ConfigFile, config_path: &str, env: Option<&Env>) -> ConfigFile {
    let effort = configured_effort(&config);
    let engine = configured_engine(&config).unwrap_or(Engine::Codex);
    let model = config.get("model").and_then(Value::as_str);
    let (Some(reason), Some(effort)) = (engine_effort_validation_error(engine, effort, model), effort) else { return config };
    // Recheck the explicit catalog on reload without spawning an engine on
    // every config read. Never erase the saved choice if a file disappears.
    if engine == Engine::Codex && declares_codex_max(model, Some(effort.as_str()), env).await {
        return config;
    }
    let log_reason = match engine {
        Engine::Antigravity => "Antigravity supports only low, medium, high, xhigh, and max",
        Engine::Deepseek => "DeepSeek Harness effort is not recognized",
        Engine::Kimi => "Kimi ACP supports only low, high, and max",
        Engine::Claude | Engine::Pi | Engine::Omp | Engine::Opencode => reason,
        Engine::Codex | Engine::CustomAcp => "the selected Codex model does not advertise that effort",
    };
    log(format!("Ignored incompatible effort {effort} in {config_path}; {log_reason}."));
    config.shift_remove("effort");
    config
}

fn parse_resume_state(raw: Option<&Value>) -> Option<ResumeState> {
    let text = |key: &str| raw?.str_prop(key).map(str::to_owned);
    Some(ResumeState { session_id: text("sessionId")?, dir_name: text("dirName")?, workspace_path: text("workspacePath")?, symlink_path: text("symlinkPath") })
}

fn parse_group_mode(raw: Option<&Value>) -> GroupModeConfig {
    let Some(raw) = raw.filter(|raw| raw.is_object()) else { return GroupModeConfig::default() };
    let ids = |key: &str| {
        let mut out: Vec<i64> = Vec::new();
        for id in raw.arr_prop(key).into_iter().flatten().filter_map(integer).map(|id| id as i64) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
        out
    };
    let enabled = raw.bool_prop("enabled") != Some(false);
    GroupModeConfig { enabled, allowed_chat_ids: ids("allowedChatIds"), listen_all_chat_ids: if enabled { ids("listenAllChatIds") } else { Vec::new() } }
}

fn parse_workspace_profiles(raw: Option<&Value>) -> Vec<WorkspaceProfile> {
    let mut profiles: Vec<WorkspaceProfile> = Vec::new();
    for record in raw.and_then(Value::as_array).into_iter().flatten() {
        let (Some(name), Some(path)) = (trimmed(record.prop("name")), trimmed(record.prop("path"))) else { continue };
        let updated_at = record.str_prop("updatedAt").filter(|at| !trim(at).is_empty()).unwrap_or("1970-01-01T00:00:00.000Z").to_owned();
        let profile = WorkspaceProfile { name, path, updated_at };
        match profiles.iter_mut().find(|known| known.name == profile.name) {
            Some(known) => *known = profile,
            None => profiles.push(profile),
        }
    }
    profiles.sort_by(|a, b| tb_js::string::locale_compare(&a.name, &b.name));
    profiles
}

/// `resolveInstanceWorkspacePath`
pub fn resolve_instance_workspace_path(config: &InstanceConfig) -> Option<&str> {
    config.workspace_path.as_deref().or_else(|| config.resume.as_ref().map(|resume| resume.workspace_path.as_str()))
}

/// What `apply_engine_selection` did. `enabledFullAuto` of the original is
/// always false and left out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EngineSelection {
    pub cleared_model: bool,
}

/// Switches the settings to an engine. Overrides of the previous engine that
/// mean something else, or nothing, there are removed.
pub fn apply_engine_selection(config: &mut ConfigFile, engine: Engine) -> Res<EngineSelection> {
    if config.get("role").and_then(Value::as_str) == Some("dispatcher") {
        match engine {
            Engine::Omp => bail!("omp is available for ordinary Bots, not Superagent Bots."),
            Engine::CustomAcp => bail!("Custom ACP agents are available for ordinary Bots, not Superagent Bots."),
            Engine::Pi => bail!("Pi is available for ordinary Bots, not Superagent Bots."),
            _ => {}
        }
    }
    let previous = configured_engine(config);
    let same = previous == Some(engine);
    let had_model_override = trimmed(config.get("model")).is_some();

    config.insert("engine".into(), engine.as_str().into());
    if engine != Engine::CustomAcp {
        config.shift_remove("customAgentId");
    }
    if matches!(engine, Engine::Pi | Engine::Omp | Engine::Opencode | Engine::CustomAcp) && !same {
        // Follow Pi/omp/OpenCode/custom-acp's own default, not another engine's reasoning override.
        config.shift_remove("effort");
        if config.get("approvalMode").and_then(Value::as_str) == Some("full-auto") {
            config.insert("approvalMode".into(), "normal".into());
        }
    }
    let cleared_model = previous.is_some() && !same && had_model_override;
    if cleared_model {
        config.shift_remove("model");
    }
    for (owner, key) in [(Engine::Codex, "codexServiceTier"), (Engine::Claude, "claudeFastMode"), (Engine::Omp, "ompServiceTier")] {
        if engine != owner {
            config.shift_remove(key);
        }
    }
    let effort = configured_effort(config);
    match engine {
        Engine::Claude => {
            let model = trimmed(config.get("model")).filter(|_| same).unwrap_or_else(|| DEFAULT_CLAUDE_MODEL.to_owned());
            config.insert("model".into(), model.into());
            if !same || !effort.is_some_and(|effort| !matches!(effort, Effort::Ultra | Effort::Persistent)) {
                config.insert("effort".into(), DEFAULT_CLAUDE_EFFORT.as_str().into());
            }
        }
        // Pin effort explicitly so a bot's strength cannot silently drift when
        // ~/.codex/config.toml changes (edits or codex upgrades). The model is
        // deliberately NOT pinned: codex model names churn with CLI releases, and
        // following the engine's own current default is the safer behavior there.
        Engine::Codex if !same || effort.is_none() => {
            config.insert("effort".into(), DEFAULT_CODEX_EFFORT.as_str().into());
        }
        // Kimi publishes model-specific defaults. Leave this unset so both new
        // and resumed sessions follow native metadata at their next safe boundary.
        Engine::Kimi if !same || !effort.is_some_and(|effort| KIMI_EFFORT_LEVELS.contains(&effort)) => {
            config.shift_remove("effort");
        }
        Engine::Deepseek if !same => {
            config.shift_remove("effort");
        }
        Engine::Antigravity if !same || !effort.is_some_and(|effort| ANTIGRAVITY_EFFORT_LEVELS.contains(&effort)) => {
            config.shift_remove("effort");
        }
        _ => {}
    }
    if engine != Engine::Kimi {
        config.shift_remove("kimiAutoNeverAskAcknowledged");
    } else if normalize_approval_mode(config.get("approvalMode")) == Some(ApprovalMode::Bypass) && !is_true(config.get("kimiAutoNeverAskAcknowledged")) {
        config.insert("approvalMode".into(), "full-auto".into());
    }
    if normalize_approval_mode(config.get("approvalMode")).is_none() {
        // Missing means a new/default config; present-but-invalid means damaged
        // permissions. An unrelated engine change must not widen the latter.
        let missing = !config.contains_key("approvalMode");
        let mode = if missing { resolve_approval_mode_for_engine(engine.as_str(), None, false) } else { ApprovalMode::Normal };
        config.insert("approvalMode".into(), mode.as_str().into());
    }
    // Antigravity normal now supports explicit whole-turn approval followed by
    // sandboxed execution. Selecting/reselecting an engine must not skip it.
    Ok(EngineSelection { cleared_model })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ReadOptions<'a> {
    /// The settings are about to start an engine: damage stops the turn
    /// instead of falling back to defaults.
    pub for_execution: bool,
    pub require_valid_budget: bool,
    /// The environment Codex runs with; `process.env` when left out.
    pub codex_env: Option<&'a Env>,
}

impl ReadOptions<'_> {
    /// `{ forExecution: true }`
    pub fn execution() -> Self {
        Self { for_execution: true, ..Self::default() }
    }

    /// `{ forExecution: true, requireValidBudget: true }`
    pub fn budgeted_execution() -> Self {
        Self { require_valid_budget: true, ..Self::execution() }
    }
}

/// Settings that decide what an engine may do.
const PERMISSION_KEYS: [&str; 9] = [
    "engine",
    "customAgentId",
    "approvalMode",
    "claudePermissionMode",
    "kimiAutoNeverAskAcknowledged",
    "codexRuntime",
    "antigravityRuntime",
    "antigravityAcpLegacyTurnApproval",
    "deepseekConfigSource",
];

/// `readValidatedConfigFile`. Fails only with an `EngineConfigError`, and only
/// when `options` ask for it.
pub async fn read_validated_config_file(config_path: &str, options: ReadOptions<'_>) -> Res<ConfigFile> {
    let blocked = || engine_config_error(EngineConfigSetting::Permissions);
    let raw = match fs::read_text(config_path).await {
        Ok(raw) => raw,
        Err(_) if options.for_execution => return Err(blocked()),
        Err(error) if options.require_valid_budget && !fs::is_missing(&error) => return Err(engine_config_error(EngineConfigSetting::Budget)),
        Err(error) => {
            if !fs::is_missing(&error) {
                log(format!("Failed to read {config_path}, falling back to defaults: {}", error.message()));
            }
            return Ok(ConfigFile::new());
        }
    };
    let mut parsed = match parse_config(&raw) {
        Ok(parsed) => parsed,
        Err(_) if options.for_execution => return Err(blocked()),
        Err(_) if options.require_valid_budget => return Err(engine_config_error(EngineConfigSetting::Budget)),
        Err(error) => {
            log(format!("Malformed {config_path} ({}); running on defaults until this is repaired.", error.message()));
            return Ok(ConfigFile::new());
        }
    };
    let schema = config_file_schema();
    let is_valid = |key: &str, value: Option<&Value>| schema.field(key).is_none_or(|field| field.safe_parse(value).is_ok());
    if options.for_execution {
        // Legacy defaults apply only to a readable, valid config. Never salvage an
        // invalid approval value by dropping it and thereby selecting Bypass/YOLO.
        let Value::Object(record) = &parsed else { return Err(blocked()) };
        let is_native_only = matches!(record.get("engine").and_then(Value::as_str), Some("pi" | "omp" | "custom-acp"));
        if is_native_only && record.get("role").and_then(Value::as_str) == Some("dispatcher") {
            return Err(blocked());
        }
        if !PERMISSION_KEYS.iter().all(|key| is_valid(key, record.get(*key))) {
            return Err(blocked());
        }
    }
    if options.require_valid_budget && (!parsed.is_object() || !is_valid("budgetUsd", parsed.prop("budgetUsd"))) {
        return Err(engine_config_error(EngineConfigSetting::Budget));
    }
    if let Value::Object(record) = &mut parsed {
        normalize_config_names(record);
    }
    let issues = match schema.safe_parse(Some(&parsed)) {
        Ok(Some(Value::Object(config))) => return Ok(sanitize_config_compatibility(config, config_path, options.codex_env).await),
        Ok(_) => return Ok(ConfigFile::new()),
        Err(issues) => issues,
    };
    // One invalid field must not discard the WHOLE config (engine would silently
    // flip to codex, the group allowlist would empty, ...). Salvage field by field:
    // keep every known field that validates on its own, drop only the bad ones.
    let Value::Object(record) = parsed else {
        log(format!("Malformed {config_path} ({}); running on defaults until this is repaired.", format_schema_error(&issues)));
        return Ok(ConfigFile::new());
    };
    let (mut salvaged, mut dropped) = (ConfigFile::new(), Vec::new());
    for (key, value) in record {
        // Unknown keys pass through, matching the schema's passthrough behavior.
        let kept = match schema.field(&key) {
            Some(field) => field.safe_parse(Some(&value)),
            None => Ok(Some(value)),
        };
        match kept {
            Ok(value) => drop(value.map(|value| salvaged.insert(key, value))),
            Err(_) => dropped.push(key),
        }
    }
    log(format!(
        "Malformed {config_path} ({}); dropped invalid field(s) [{}] and kept the rest until this is repaired.",
        format_schema_error(&issues),
        dropped.join(", ")
    ));
    Ok(sanitize_config_compatibility(salvaged, config_path, options.codex_env).await)
}

/// `path.join(stateDir, "config.json")`
pub fn config_path(state_dir: &str) -> String {
    tb_engine_kit::paths::HOST.join(&[state_dir, "config.json"])
}

/// The settings for the next turn. Never fails: damage is logged, and what
/// cannot be read has its default.
pub async fn load_instance_config(state_dir: &str) -> InstanceConfig {
    let config = read_validated_config_file(&config_path(state_dir), ReadOptions::default()).await.unwrap_or_default();
    instance_config(&config)
}

/// Fills in the defaults of settings that have been checked.
pub fn instance_config(config: &ConfigFile) -> InstanceConfig {
    let engine = configured_engine(config).unwrap_or(Engine::Codex);
    let text = |key: &str| config.get(key).and_then(Value::as_str);
    let flag = |key: &str| config.get(key).and_then(Value::as_bool);
    let antigravity_acp = text("antigravityRuntime") == Some("acp");
    InstanceConfig {
        deepseek_config_source: DeepSeekConfigSource::from_config(config.get("deepseekConfigSource")),
        engine,
        custom_agent_id: trimmed(config.get("customAgentId")).filter(|_| engine == Engine::CustomAcp),
        is_dispatcher: text("role") == Some("dispatcher"),
        claude_chrome: flag("claudeChrome") == Some(true),
        antigravity_acp,
        antigravity_legacy_normal: engine == Engine::Antigravity
            && antigravity_acp
            && text("approvalMode") == Some("normal")
            && flag("antigravityAcpLegacyTurnApproval") == Some(true),
        locale: normalize_locale(config.get("locale"), Locale::En),
        verbosity: match config.get("verbosity").and_then(integer) {
            Some(0.0) => 0,
            Some(2.0) => 2,
            _ => 1,
        },
        budget_usd: config.get("budgetUsd").and_then(Value::as_f64).filter(|budget| *budget > 0.0),
        effort: configured_effort(config),
        model: trimmed(config.get("model")),
        codex_service_tier: if text("codexServiceTier") == Some("fast") {
            Some(SpeedTier::Fast)
        } else {
            normalize_codex_service_tier(config.get("codexServiceTier"))
        },
        claude_fast_mode: flag("claudeFastMode"),
        omp_service_tier: normalize_omp_service_tier(config.get("ompServiceTier")),
        element_stream: flag("elementStream"),
        disable_runtime_timeout: flag("disableRuntimeTimeout"),
        steer_enabled: flag("steerEnabled"),
        steer_window_seconds: config.get("steerWindowSeconds").and_then(integer).filter(|seconds| *seconds >= 0.0).map(|seconds| seconds as u64),
        timezone: normalize_cron_timezone(text("timezone")).unwrap_or_else(|| InstanceConfig::default().timezone),
        resume: parse_resume_state(config.get("resume")),
        workspace_path: trimmed(config.get("workspacePath")),
        workspace_profiles: parse_workspace_profiles(config.get("workspaceProfiles")),
        group_mode: parse_group_mode(config.get("groupMode")),
    }
}

/// Changes `config.json` while no other process does. `updater` gets the
/// settings as they are in the file, unknown keys included; its error leaves
/// the file as it was.
pub async fn update_instance_config<T: 'static>(state_dir: &str, updater: impl FnOnce(&mut ConfigFile) -> Res<T> + 'static) -> Res<T> {
    let path = config_path(state_dir);
    let target = path.clone();
    with_file_mutex(&target, move || async move { update(&path, updater).await }, FileMutexOptions::default()).await
}

async fn update<T>(config_path: &str, updater: impl FnOnce(&mut ConfigFile) -> Res<T>) -> Res<T> {
    let existing = match fs::read_text(config_path).await {
        Ok(existing) => Some(existing),
        // Missing file — start fresh.
        Err(error) if fs::is_missing(&error) => None,
        // Transient I/O — don't clobber the intact file.
        Err(error) => return Err(error),
    };
    let mut config = match existing.map(|existing| parse_config(&existing)) {
        None => ConfigFile::new(),
        Some(Ok(Value::Object(mut config))) => {
            normalize_config_names(&mut config);
            config
        }
        Some(_) => {
            back_up_damaged_config(config_path).await?;
            log(format!("Corrupt {config_path}; backed up and recovering with normal approvals."));
            ConfigFile::from_iter([("approvalMode".to_owned(), Value::from("normal"))])
        }
    };
    let result = updater(&mut config)?;
    let temporary = format!("{config_path}.{}.{}.tmp", std::process::id(), now_ms());
    let written = async {
        files::write(&temporary, config_file_text(&config), STATE_FILE_MODE, Flag::Replace).await?;
        // fsync before rename (matching JsonStore.write) so a crash right after the
        // rename can't leave an empty/truncated config.json behind.
        files::sync_file(&temporary).await?;
        files::rename(&temporary, config_path).await
    };
    if let Err(error) = written.await {
        let _ = fs::unlink(&temporary).await;
        return Err(error);
    }
    Ok(result)
}

/// Copy, never move: a failed updater/write or a crash must leave the bad
/// config in place, so the next command cannot mistake it for first setup.
/// Backup errors propagate; never overwrite an existing backup or proceed
/// with default Bypass after a transient copy failure.
async fn back_up_damaged_config(config_path: &str) -> Res {
    let backup_path = format!("{config_path}.corrupt.{}.bak", now_ms());
    files::copy_new(config_path, &backup_path).await?;
    // copyFile preserves read-only modes; the private backup needs a writable
    // handle for Windows FlushFileBuffers without changing the original.
    fs::chmod(&backup_path, STATE_FILE_MODE).await?;
    // The backup becomes the only copy of the old settings after replacement.
    // Sync its bytes and directory entry first; keep the original on failure.
    files::sync_file(&backup_path).await?;
    files::sync_dir(&tb_engine_kit::paths::HOST.dirname(config_path)).await
}

/// Sets the approval mode and returns the engine it was set for.
pub async fn update_instance_approval_mode(state_dir: &str, approval_mode: ApprovalMode) -> Res<Engine> {
    update_instance_config(state_dir, move |config| {
        let engine = configured_engine(config).unwrap_or(Engine::Codex);
        config.insert("approvalMode".into(), approval_mode.as_str().into());
        config.shift_remove("claudePermissionMode");
        if approval_mode == ApprovalMode::Bypass && engine == Engine::Kimi {
            config.insert("kimiAutoNeverAskAcknowledged".into(), true.into());
        } else {
            config.shift_remove("kimiAutoNeverAskAcknowledged");
        }
        Ok(engine)
    })
    .await
}
