//! `codex exec`, one process per turn (`codexRuntime: "process"`). Whatever exec
//! cannot do (goals, history, account limits) a temporary app-server does.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ops::Deref;
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::errors::with_failed_turn_usage;
use tb_engine_api::{
    AdapterResponse, ApprovalDecision, ApprovalRequest, ApprovalScopes, ClearGoal, Engine, EngineAdapter, ExternalSession, HistoryChange, HistoryResult,
    HistoryState, HistoryStateInput, InstructionMode, Method, QuotaOptions, QuotaResult, SetGoal, SpeedTier, ThreadGoalResponse, UserMessageInput, WatchGoal,
};
use tb_engine_kit::turn_env::merge_allowed_turn_extra_env;
use tb_engine_kit::turn_instructions::{combine_instructions, prepend_private_turn_instructions};
use tb_engine_kit::{Env, SpawnFn, spawn_engine_fn};
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::string::trim;
use tb_js::{JsError, Res, bail, fs, json, path};
use tb_protocol::approval_mode::{ApprovalMode, DEFAULT_APPROVAL_MODE, normalize_approval_mode};
use tb_protocol::speed::normalize_codex_service_tier;
use tb_state::logical_session::is_logical_session_id;

use crate::app_server::{CodexAppServerAdapter, CodexAppServerOptions, ModelSettings, WriteGuard, default_child_env, load_instructions, service_tier_args};
use crate::codex_quota_process::{OwnedQuotaRead, quota_cache, read_owned_codex_quota};
use crate::read_config_for_execution;
use tb_config::custom_catalog_max::{is_custom_codex_max, verify_custom_codex_max};
use tb_config::instance_config::{resolve_engine_override, unsupported_engine_effort_error};
use tb_engine_kit::adapter_account_quota::AdapterQuotaCache;
use tb_media::native_search_mcp::{NativeSearchMcpPlanner, codex_managed_search_cli_overrides, collect_codex_search_mcp_entries, search_mcp_blocks_managed};

mod exec;
mod history;
#[cfg(test)]
mod tests;

use exec::{ExecInput, is_non_blocking_codex_diagnostic, run_codex_json_command};
use history::HistoryOperation;

const MAX_CODEX_ROLLOUT_SCAN_DEPTH: usize = 16;
pub const CODEX_PROCESS_TURN_TIMEOUT_MS: u64 = 60 * 60_000;
pub const CODEX_PROCESS_INACTIVITY_TIMEOUT_MS: u64 = 30 * 60_000;

/// Everything besides the executable; the defaults are those of the product.
#[derive(Clone, Default)]
pub struct ProcessCodexOptions {
    /// Without one the child gets this process's environment, minus the
    /// Telegram token.
    pub child_env: Option<Env>,
    pub spawn: Option<SpawnFn>,
    /// The file contents are prepended to every prompt sent to Codex (loaded
    /// fresh on each call so edits take effect without restarting the service).
    pub instructions_path: Option<String>,
    /// config.json, loaded on each call to pick up approvalMode ("normal" |
    /// "full-auto" | "bypass") for YOLO mode.
    pub config_path: Option<String>,
    pub engine_home_path: Option<String>,
    pub workspace_path: Option<String>,
    pub turn_timeout_ms: Option<u64>,
    /// `Some(None)` never ends a turn for being silent.
    pub inactivity_timeout_ms: Option<Option<u64>>,
    pub native_search_mcp: Option<NativeSearchMcpPlanner>,
}

/// First-pass adapter that runs Codex as a process. The returned session id is
/// a logical binding key for now, not persisted Codex conversation continuity.
/// Cheap to clone; every clone is the same adapter.
#[derive(Clone)]
pub struct ProcessCodexAdapter(Rc<Inner>);

impl Deref for ProcessCodexAdapter {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

#[doc(hidden)]
pub struct Inner {
    codex_executable: String,
    child_env: Env,
    spawn_codex: SpawnFn,
    instructions_path: Option<String>,
    config_path: Option<String>,
    workspace_path: Option<String>,
    turn_timeout_ms: u64,
    inactivity_timeout_ms: Option<u64>,
    native_search_mcp: Option<NativeSearchMcpPlanner>,
    quota_cache: Rc<AdapterQuotaCache>,
    /// Turns this adapter has running in `codex exec`. The temporary app-server cannot see them.
    running_turns: Cell<usize>,
    history_epoch: Cell<u64>,
    history_operations: RefCell<Vec<Rc<HistoryOperation>>>,
}

struct EngineOptions {
    approval_mode: ApprovalMode,
    settings: ModelSettings,
    service_tier: Option<SpeedTier>,
}

/// Lives as long as one goal call and ends with it, however that ends.
struct TemporaryAppServer(CodexAppServerAdapter);

impl TemporaryAppServer {
    /// Ends the app-server and waits until it is gone: it keeps the thread's writer lock until then, and the
    /// `codex exec resume` that follows a goal check would be refused ("already has an active writer").
    async fn closed<T>(self, result: Res<T>) -> Res<T> {
        drop(self.0.shut_down(None, None));
        self.0.child_ended().await;
        result
    }
}

impl Drop for TemporaryAppServer {
    fn drop(&mut self) {
        drop(self.0.shut_down(None, None));
    }
}

struct RunningTurn<'a>(&'a Cell<usize>);

impl Drop for RunningTurn<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

fn current_dir() -> String {
    path::plain(std::env::current_dir().unwrap_or_default()).to_string_lossy().into_owned()
}

/// `sessions` and `archived_sessions` have one file per thread somewhere below.
fn has_local_rollout_file(codex_home: &str, session_id: &str) -> bool {
    let suffix = format!("-{session_id}.jsonl");
    let mut pending = vec![(path::join(&[codex_home, "sessions"]), 0), (path::join(&[codex_home, "archived_sessions"]), 0)];
    let mut visited = HashSet::new();
    while let Some((current, depth)) = pending.pop() {
        // Reading the directory handles missing or unreadable paths.
        let key = std::fs::canonicalize(&current).unwrap_or_else(|_| current.clone().into());
        if !visited.insert(key) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&current) else { continue };
        for entry in entries.flatten() {
            let (name, Ok(kind)) = (entry.file_name(), entry.file_type()) else { continue };
            let name = name.to_string_lossy();
            if kind.is_dir() {
                if depth < MAX_CODEX_ROLLOUT_SCAN_DEPTH {
                    pending.push((path::join(&[&current, &name]), depth + 1));
                }
            } else if kind.is_file() && name.starts_with("rollout-") && name.ends_with(&suffix) {
                return true;
            }
        }
    }
    false
}

impl ProcessCodexAdapter {
    pub fn new(codex_executable: &str, options: ProcessCodexOptions) -> Self {
        let child_env = options.child_env.unwrap_or_else(|| default_child_env(options.engine_home_path.as_deref()));
        let config_path = options.config_path.filter(|path| !path.is_empty());
        Self(Rc::new(Inner {
            quota_cache: quota_cache(codex_executable, &child_env, options.workspace_path.as_deref(), config_path.as_deref()),
            codex_executable: codex_executable.to_owned(),
            child_env,
            spawn_codex: options.spawn.unwrap_or_else(spawn_engine_fn),
            instructions_path: options.instructions_path.filter(|path| !path.is_empty()),
            config_path,
            workspace_path: options.workspace_path,
            turn_timeout_ms: options.turn_timeout_ms.unwrap_or(CODEX_PROCESS_TURN_TIMEOUT_MS),
            inactivity_timeout_ms: options.inactivity_timeout_ms.unwrap_or(Some(CODEX_PROCESS_INACTIVITY_TIMEOUT_MS)),
            native_search_mcp: options.native_search_mcp,
            running_turns: Cell::new(0),
            history_epoch: Cell::new(0),
            history_operations: RefCell::default(),
        }))
    }

    fn workspace(&self, workspace_override: Option<&str>) -> String {
        workspace_override.map(str::to_owned).or_else(|| self.workspace_path.clone()).unwrap_or_else(current_dir)
    }

    fn create_app_server(&self, workspace_override: Option<&str>, spawn: Option<SpawnFn>, write_guard: Option<WriteGuard>) -> CodexAppServerAdapter {
        CodexAppServerAdapter::new(
            &self.codex_executable,
            &self.workspace(workspace_override),
            CodexAppServerOptions {
                child_env: Some(self.child_env.clone()),
                spawn: Some(spawn.unwrap_or_else(|| self.spawn_codex.clone())),
                instructions_path: self.instructions_path.clone(),
                config_path: self.config_path.clone(),
                native_search_mcp: self.native_search_mcp.clone(),
                write_guard,
                ..Default::default()
            },
        )
    }

    fn temporary_app_server(&self, workspace_override: Option<&str>) -> TemporaryAppServer {
        TemporaryAppServer(self.create_app_server(workspace_override, None, None))
    }

    /// `-c` overrides adding the managed search MCP for one exec turn: paths and
    /// variable names only. Existing or disabled search registrations win.
    async fn managed_search_overrides(&self, cwd: Option<&str>) -> (Vec<String>, Env) {
        let none = || (Vec::new(), Env::new());
        let plan = self.native_search_mcp.as_ref().and_then(|plan| plan());
        let (Some(plan), Some(cwd)) = (plan, cwd.filter(|cwd| !cwd.is_empty())) else { return none() };
        match collect_codex_search_mcp_entries(&self.child_env, cwd).await {
            Ok(entries) if search_mcp_blocks_managed(&entries) => none(),
            Ok(_) => (codex_managed_search_cli_overrides(&plan), plan.process_env),
            Err(_) => {
                tb_js::warn!("[search] Codex configuration unreadable; not adding the managed Search MCP.");
                none()
            }
        }
    }

    fn resolve_codex_home(&self) -> String {
        if let Some(home) = self.child_env.get("CODEX_HOME").filter(|home| !home.is_empty()) {
            return home.to_owned();
        }
        let (first, second) = if cfg!(windows) { ("USERPROFILE", "HOME") } else { ("HOME", "USERPROFILE") };
        let home = self.child_env.get(first).or_else(|| self.child_env.get(second)).map_or_else(path::home, str::to_owned);
        path::join(&[&home, ".codex"])
    }

    async fn validate_session(&self, session_id: &str) -> Res {
        let codex_home = self.resolve_codex_home();
        if let Ok(raw) = fs::read_text(&path::join(&[&codex_home, "session_index.jsonl"])).await {
            // Malformed index rows are ignored.
            let names_it = |line: &str| !trim(line).is_empty() && parse(line).is_ok_and(|row| row.str_prop("id") == Some(session_id));
            if raw.split('\n').any(names_it) {
                return Ok(());
            }
        }
        let wanted = session_id.to_owned();
        if tokio::task::spawn_blocking(move || has_local_rollout_file(&codex_home, &wanted)).await.unwrap_or(false) {
            return Ok(());
        }
        bail!("codex process could not resume thread {session_id}");
    }

    async fn load_engine_options(&self) -> Res<EngineOptions> {
        let Some(config_path) = &self.config_path else {
            return Ok(EngineOptions { approval_mode: ApprovalMode::Normal, settings: (None, None), service_tier: None });
        };
        // Permissions and model settings must come from the same file snapshot.
        let parsed = read_config_for_execution(config_path, Some(&self.child_env)).await?;
        let text = |key: &str| parsed.str_prop(key).map(str::to_owned);
        Ok(EngineOptions {
            approval_mode: normalize_approval_mode(parsed.prop("approvalMode")).unwrap_or(DEFAULT_APPROVAL_MODE),
            settings: (text("model"), text("effort")),
            service_tier: normalize_codex_service_tier(parsed.prop("codexServiceTier")),
        })
    }

    /// The model and effort of this turn: the Bot's, those it was committed
    /// with, or the conversation's own.
    async fn turn_settings(&self, configured: ModelSettings, input: &UserMessageInput) -> Res<ModelSettings> {
        let base = input.committed_config.clone().unwrap_or(configured);
        let requested = input.engine_override.as_ref();
        let requested_model = requested.and_then(|requested| requested.model.as_deref()).filter(|model| !model.is_empty());
        let model = requested_model.map(str::to_owned).or_else(|| base.0.clone());
        let effort = requested.and_then(|requested| requested.effort).map(|effort| effort.as_str().to_owned()).or_else(|| base.1.clone());
        if is_custom_codex_max(model.as_deref(), effort.as_deref()) {
            let mut env = self.child_env.clone();
            env.set("CODEX_EXECUTABLE", &self.codex_executable);
            let cwd = input.workspace_override.as_deref().or(self.workspace_path.as_deref());
            if verify_custom_codex_max(model.as_deref(), effort.as_deref(), &env, cwd).await {
                return Ok((model, effort));
            }
            // The Bot's own model may not run with an unverified max. For another
            // model, an explicit max is refused below and an inherited one dropped.
            if requested_model.is_none() {
                return Err(unsupported_engine_effort_error(Engine::Codex, "max", model.as_deref()));
            }
        }
        resolve_engine_override(Engine::Codex, base, requested)
    }

    async fn approve_whole_turn(&self, input: &UserMessageInput) -> Res {
        let Some(ask) = &input.on_approval_request else {
            if self.config_path.is_some() {
                bail!("Codex normal mode requires a whole-turn approval handler");
            }
            return Ok(());
        };
        // The request alone: the instructions around it are private.
        let request: Vec<String> = [input.text.clone()].into_iter().chain(input.files.iter().map(|file| format!("Attachment: {file}"))).collect();
        let decision = ask(ApprovalRequest {
            engine: Engine::Codex,
            tool_name: "Codex full-auto turn (grants the WHOLE turn, not one command)".to_owned(),
            tool_input: json!({ "prompt": request.join("\n") }),
            worker_name: None,
            cwd: input.workspace_override.clone().or_else(|| self.workspace_path.clone()),
            session_id: None,
            abort_signal: input.abort_signal.clone(),
            permission_suggestions: None,
            approval_scopes: Some(ApprovalScopes { once: Some("turn"), session: None }),
            supports_answer_progress: false,
        })
        .await?;
        if !matches!(decision, ApprovalDecision::Allow { .. }) {
            bail!("Codex turn was denied from Telegram");
        }
        Ok(())
    }

    async fn run_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        let persona = match &self.instructions_path {
            Some(path) => load_instructions(path).await,
            None => None,
        };
        let mut parts = Vec::new();
        if let Some(instructions) = combine_instructions(persona.as_deref(), input.instructions.as_deref()) {
            parts.extend([instructions, "---".to_owned()]);
        }
        parts.push(prepend_private_turn_instructions(&input.text, input.turn_instructions.as_deref()));
        parts.extend(input.files.iter().map(|file| format!("Attachment: {file}")));
        let prompt = parts.join("\n");

        let EngineOptions { approval_mode, settings, service_tier } = self.load_engine_options().await?;
        let (model, effort) = self.turn_settings(settings, &input).await?;
        if let Some(captured) = &input.on_turn_config_captured {
            captured();
        }
        const FULL_AUTO: &[&str] = &["--sandbox", "workspace-write", "-c", "approval_policy=\"never\""];
        let approval_flags = match approval_mode {
            ApprovalMode::Bypass => &["--dangerously-bypass-approvals-and-sandbox"],
            ApprovalMode::FullAuto => FULL_AUTO,
            ApprovalMode::Normal => {
                self.approve_whole_turn(&input).await?;
                if input.on_approval_request.is_some() { FULL_AUTO } else { &[] }
            }
        };
        let is_new = is_logical_session_id(session_id);
        let start: &[&str] =
            if is_new { &["exec", "--json", "--skip-git-repo-check"] } else { &["exec", "resume", "--json", "--skip-git-repo-check", "--all"] };
        let mut args: Vec<String> = start.iter().chain(approval_flags).map(|arg| (*arg).to_owned()).collect();
        let mut option = |value: String| args.extend(["-c".to_owned(), value]);
        // `exec resume` has no --add-dir; this setting works for both forms. JSON strings are valid TOML.
        if !input.extra_workspaces.is_empty() && approval_flags.contains(&"workspace-write") {
            option(format!("sandbox_workspace_write.writable_roots={}", stringify(&json!(input.extra_workspaces))));
        }
        if let Some(effort) = effort.filter(|effort| !effort.is_empty()) {
            option(format!("model_reasoning_effort=\"{effort}\""));
        }
        if let Some(model) = model.filter(|model| !model.is_empty()) {
            args.extend(["-m".to_owned(), model]);
        }
        args.extend(service_tier_args(service_tier).iter().map(|arg| (*arg).to_owned()));
        let cwd = input.workspace_override.clone().or_else(|| self.workspace_path.clone());
        // No await without a planner: spawn timing stays unchanged for other callers.
        let (search_flags, search_env) =
            if self.native_search_mcp.is_some() { self.managed_search_overrides(cwd.as_deref()).await } else { (Vec::new(), Env::new()) };
        args.extend(search_flags);
        if !is_new {
            args.push(session_id.to_owned());
        }
        args.push("-".to_owned());

        let mut env = merge_allowed_turn_extra_env(&self.child_env, input.extra_env.as_deref());
        env.assign(&search_env);
        let run = ExecInput {
            args,
            prompt,
            cwd,
            env,
            timeout_ms: (!input.disable_runtime_timeout).then_some(self.turn_timeout_ms),
            inactivity_timeout_ms: self.inactivity_timeout_ms.filter(|_| !input.disable_runtime_timeout),
            abort_signal: input.abort_signal,
            on_engine_event: input.on_engine_event,
        };
        let result = run_codex_json_command(&self.codex_executable, &self.spawn_codex, run).await?;
        let (state, exit_code) = (result.state, result.exit_code);
        let failed = |message: String| Err(with_failed_turn_usage(JsError::new(message), state.usage.as_ref()));
        if let Some(message) = state.last_turn_failure_message.clone() {
            return failed(message);
        }
        let text = state.last_agent_message.as_deref().map(trim).filter(|text| !text.is_empty());
        if exit_code != Some(0) {
            let stderr = trim(&result.stderr_tail);
            let is_harmless = text.is_some() && state.last_error_message.is_none() && is_non_blocking_codex_diagnostic(stderr);
            if !is_harmless {
                return failed(state.last_error_message.clone().unwrap_or_else(|| match (stderr, exit_code) {
                    ("", Some(code)) => format!("codex exited with code {code}"),
                    ("", None) => "codex exited with code null".to_owned(),
                    (stderr, _) => stderr.to_owned(),
                }));
            }
        }
        Ok(AdapterResponse {
            text: text.map_or_else(|| format!("Session {session_id} completed."), str::to_owned),
            session_id: state.thread_id.clone(),
            usage: state.usage.clone(),
            ..AdapterResponse::default()
        })
    }
}

#[async_trait(?Send)]
impl EngineAdapter for ProcessCodexAdapter {
    fn supports(&self, method: Method) -> bool {
        matches!(
            method,
            Method::GetAccountQuota
                | Method::ValidateExternalSession
                | Method::GetThreadGoal
                | Method::SetThreadGoal
                | Method::WatchThreadGoal
                | Method::ClearThreadGoal
                | Method::GetHistoryPreview
                | Method::GetHistoryState
                | Method::ForkHistory
        )
    }

    fn bridge_instruction_mode(&self) -> Option<InstructionMode> {
        Some(InstructionMode::OutputDirectory)
    }

    fn supports_turn_scoped_env(&self) -> bool {
        true
    }

    fn has_pending_native_work(&self) -> bool {
        !self.history_operations.borrow().is_empty()
    }

    async fn create_session(&self, chat_id: i64) -> Res<String> {
        Ok(format!("tarobot-{chat_id}"))
    }

    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        self.wait_for_history(input.abort_signal.as_ref()).await?;
        self.running_turns.set(self.running_turns.get() + 1);
        let _running = RunningTurn(&self.running_turns);
        self.run_user_message(session_id, input).await
    }

    async fn get_account_quota(&self, options: QuotaOptions) -> Res<QuotaResult> {
        let scope = self.quota_cache.capture("process");
        if let Some(cached) = self.quota_cache.response(&scope, &options) {
            return Ok(cached);
        }
        let cache = self.quota_cache.clone();
        let read = OwnedQuotaRead {
            executable: self.codex_executable.clone(),
            cwd: self.workspace(None),
            env: self.child_env.clone(),
            spawn: self.spawn_codex.clone(),
            cache: self.quota_cache.clone(),
            scope,
            options,
            capture_scope: Rc::new(move || cache.capture("process")),
        };
        Ok(read_owned_codex_quota(read).await)
    }

    /// Codex can load the session or not; it reports nothing about it.
    async fn validate_external_session(&self, session_id: &str, _workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        self.validate_session(session_id).await.map(|()| None)
    }

    async fn get_thread_goal(&self, session_id: &str, workspace_override: Option<&str>) -> Res<ThreadGoalResponse> {
        let server = self.temporary_app_server(workspace_override);
        let result = server.0.get_thread_goal(session_id, workspace_override).await;
        server.closed(result).await
    }

    async fn set_thread_goal(&self, session_id: &str, input: SetGoal) -> Res<ThreadGoalResponse> {
        let server = self.temporary_app_server(input.workspace_override.as_deref());
        let result = server.0.set_thread_goal(session_id, input).await;
        server.closed(result).await
    }

    /// Goals require the app-server protocol; delegate to a temp app-server like the
    /// other goal methods. The await holds it open for the whole autonomous pursuit
    /// (it streams events to on_engine_event), then dropping it tears it down. Without
    /// this, the process/antigravity Codex runtimes had no watch_thread_goal at all, so
    /// /goal threw "Structured goal API is not available" before it could run.
    async fn watch_thread_goal(&self, session_id: &str, input: WatchGoal) -> Res<ThreadGoalResponse> {
        let server = self.temporary_app_server(input.workspace_override.as_deref());
        let result = server.0.watch_thread_goal(session_id, input).await;
        server.closed(result).await
    }

    async fn clear_thread_goal(&self, session_id: &str, input: ClearGoal) -> Res<(bool, Option<String>)> {
        let server = self.temporary_app_server(input.workspace_override.as_deref());
        let result = server.0.clear_thread_goal(session_id, input).await;
        server.closed(result).await
    }

    fn get_history_preview(&self, session_id: &str, _workspace_override: Option<&str>) -> Option<HistoryState> {
        Some(self.history_preview(session_id))
    }

    async fn get_history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        self.history_state(session_id, input).await
    }

    async fn fork_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        self.fork(session_id, input).await
    }

    async fn destroy(&self) -> Res {
        self.shut_down().await
    }
}
