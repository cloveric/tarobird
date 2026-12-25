//! Antigravity through print mode with `stream-json`, the runtime before
//! `agy acp`. One process is kept per conversation; a native slash command has
//! a process of its own.
//!
//! From `src/codex/antigravity-adapter.ts`. A turn runs to its end whatever its
//! caller does, as a call of the original does.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};

use async_trait::async_trait;
use futures_util::future::join_all;
use indexmap::IndexMap;
use tb_config::antigravity_acp_support::apply_antigravity_child_env;
use tb_config::antigravity_models::AntigravityQuotaScope;
use tb_config::antigravity_turn_model::resolve_antigravity_turn_model;
use tb_config::instance_config::{ANTIGRAVITY_EFFORT_LEVELS, ReadOptions, read_validated_config_file};
use tb_engine_api::{
    AdapterResponse, AdapterUsage, ApprovalDecision, ApprovalRequest, ApprovalScopes, Effort, Engine, EngineAdapter, EngineStreamEvent, EventSink,
    InstructionMode, Method, QuotaOptions, QuotaResult, UserMessageInput,
};
use tb_engine_kit::adapter_account_quota::{AdapterQuotaCache, QuotaCacheOptions};
use tb_engine_kit::child::{ChildProcess, SpawnFn, SpawnOptions};
use tb_engine_kit::command_invocation::build_command_invocation;
use tb_engine_kit::process_tree::{KillOptions, kill_process_tree};
use tb_engine_kit::turn_instructions::render_private_turn_instructions;
use tb_engine_kit::{Env, Platform, paths, spawn_engine_fn};
use tb_js::promise::Chain;
use tb_js::string::{head16, len16, trim, trim_start};
use tb_js::timer::{self, Timer};
use tb_js::{JsError, Promise, Res, Value, bail, fs, hash, json, obj, re, time};
use tb_protocol::approval_mode::{ApprovalMode, DEFAULT_APPROVAL_MODE, normalize_approval_mode};
use tb_state::logical_session::is_logical_session_id;
use tb_state::session_folder_grants::{SessionFolderGrants, session_folder_grants};

use crate::antigravity_account_quota::{AntigravityQuotaRead, QuotaMemory, read_owned_antigravity_quota};
use crate::antigravity_acp_adapter::parse::{STOPPED_BY_USER, is_slash_command, permission_flags, wrap_private_instructions};
use crate::antigravity_acp_adapter::{KillTreeFn, catalog_reader};
use crate::antigravity_local_server::AntigravityLocalProbeDeps;

mod one_shot;
mod stream;
mod worker;

use one_shot::OneShot;
use worker::Worker;

const MAX_INSTRUCTIONS_CHARS: usize = 16_000;
const ANTIGRAVITY_NATIVE_TURN_TIMEOUT: &str = "6h";
const ANTIGRAVITY_NATIVE_UNBOUNDED_CEILING: &str = "168h";
const ANTIGRAVITY_RESULT_CLOSE_GRACE_MS: u64 = 250;
const DEFAULT_IDLE_WORKER_TTL_MS: u64 = 2 * 60 * 60_000;
const DEFAULT_IDLE_SWEEP_INTERVAL_MS: u64 = 60_000;

pub const ANTIGRAVITY_PROCESS_TURN_TIMEOUT_MS: u64 = 6 * 60 * 60_000;
pub const ANTIGRAVITY_PROCESS_INACTIVITY_TIMEOUT_MS: u64 = 30 * 60_000;

/// Everything may stay at its default.
#[derive(Clone, Default)]
pub struct ProcessAntigravityAdapterOptions {
    pub child_env: Option<Env>,
    pub spawn_fn: Option<SpawnFn>,
    pub instructions_path: Option<String>,
    pub config_path: Option<String>,
    pub workspace_path: Option<String>,
    /// Ordinary Antigravity turns have no default elapsed wall-time cap;
    /// verifiable progress keeps active turns running while the inactivity watchdog
    /// catches stalled work. An explicit positive value is still enforced.
    pub turn_timeout_ms: Option<u64>,
    /// `Some(None)` is no limit.
    pub inactivity_timeout_ms: Option<Option<u64>>,
    pub idle_worker_ttl_ms: Option<u64>,
    pub idle_sweep_interval_ms: Option<u64>,
    /// `Some(None)` turns the local probe off.
    pub local_quota_probe: Option<Option<AntigravityLocalProbeDeps>>,
    pub kill_process_tree_fn: Option<KillTreeFn>,
    /// `Date.now`; tests have their own.
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

/// The configuration one turn runs with.
struct RuntimeConfig {
    approval_mode: ApprovalMode,
    model: Option<String>,
    effort: Option<String>,
}

/// What of a turn goes into the command line of its process.
#[derive(Clone)]
struct Launch {
    permission_flags: &'static [&'static str],
    model: Option<String>,
    effort: Option<String>,
    workspace: Option<String>,
    extra_workspaces: Vec<String>,
    timeout_disabled: bool,
}

#[derive(Clone)]
struct RunResponse {
    text: String,
    session_id: Option<String>,
    usage: Option<AdapterUsage>,
}

struct Adapter {
    this: Weak<Adapter>,
    executable: String,
    options: ProcessAntigravityAdapterOptions,
    child_env: Rc<Env>,
    spawn_fn: SpawnFn,
    kill_process_tree: KillTreeFn,
    workers: RefCell<IndexMap<String, Rc<Worker>>>,
    pending_workers: RefCell<IndexMap<String, Promise<Rc<Worker>>>>,
    native_goal_sessions: RefCell<HashSet<String>>,
    folder_grants: Rc<SessionFolderGrants>,
    one_shots: RefCell<Vec<Rc<OneShot>>>,
    quota_cache: Rc<AdapterQuotaCache>,
    quota_memory: Rc<QuotaMemory>,
    inactivity_timeout_ms: Option<u64>,
    idle_worker_ttl_ms: u64,
    idle_sweep_timer: RefCell<Option<Timer>>,
    destroy_promise: RefCell<Option<Promise<()>>>,
    destroyed: Cell<bool>,
    omit_log_file: Cell<bool>,
}

fn is_unsupported_log_file_flag_error(error: &JsError) -> bool {
    !error.is(tb_engine_api::errors::INCOMPLETE_RESPONSE)
        && (re!(r"(?:flag provided but not defined|unknown flag).*log-file", "i").test(error.message())
            || re!(r"log-file.*(?:not defined|unknown flag)", "i").test(error.message()))
}

fn is_recoverable_startup_auth_error(error: &JsError) -> bool {
    let message = error.message();
    !error.is(tb_engine_api::errors::INCOMPLETE_RESPONSE)
        && re!(r"antigravity emitted result before init", "i").test(message)
        && (re!(r"authentication required", "i").test(message)
            || re!(r"authentication failed or timed out", "i").test(message)
            || re!(r"not logged (?:in to|into) antigravity", "i").test(message)
            || re!(r"\bunauthenticated\b", "i").test(message)
            || re!(r"invalid authentication credentials", "i").test(message))
}

fn is_native_goal_command(text: &str) -> bool {
    re!(r"^\/goal(?:\s|$)", "i").test(trim_start(text))
}

/// A native slash command (`/swarm`, `/grill-me`, `/plan`, `/goal`, etc.) must
/// stand first in the prompt.
fn build_antigravity_prompt(instructions: Option<&str>, input: &UserMessageInput) -> String {
    let mut parts = Vec::new();
    let native_slash = is_slash_command(&input.text);
    if native_slash {
        parts.push(trim_start(&input.text).to_owned());
    }
    parts.extend(instructions.map(wrap_private_instructions));
    parts.extend(render_private_turn_instructions(input.turn_instructions.as_deref()));
    if !native_slash {
        parts.push(["<user_message>", &input.text, "</user_message>"].join("\n"));
    }
    if !input.files.is_empty() {
        let files: Vec<String> = input.files.iter().map(|file| format!("Attachment: {file}")).collect();
        parts.push(files.join("\n"));
    }
    parts.join("\n\n")
}

/// The log of an ended process may still be held open for a moment.
async fn remove_log_dir(dir: &str) {
    let _ = fs::rm_all_retry(dir, 5, 20).await;
}

impl Adapter {
    fn new(executable: String, options: ProcessAntigravityAdapterOptions) -> Rc<Self> {
        let env = options.child_env.clone().unwrap_or_else(|| Env::for_engine(None));
        let child_env = Rc::new(apply_antigravity_child_env(&env, Platform::current()));
        let quota_cache = AdapterQuotaCache::new(
            Engine::Antigravity,
            executable.clone(),
            child_env.clone(),
            QuotaCacheOptions {
                cwd: options.workspace_path.clone(),
                config_path: options.config_path.clone(),
                platform: Platform::current(),
                proof_key: hash::random_bytes(32),
            },
        );
        let adapter = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            executable,
            child_env,
            spawn_fn: options.spawn_fn.clone().unwrap_or_else(spawn_engine_fn),
            kill_process_tree: options.kill_process_tree_fn.clone().unwrap_or_else(|| Rc::new(kill_process_tree)),
            workers: RefCell::default(),
            pending_workers: RefCell::default(),
            native_goal_sessions: RefCell::default(),
            folder_grants: Rc::new(session_folder_grants(options.config_path.as_deref())),
            one_shots: RefCell::default(),
            quota_cache: Rc::new(quota_cache),
            quota_memory: Rc::default(),
            inactivity_timeout_ms: options.inactivity_timeout_ms.unwrap_or(Some(ANTIGRAVITY_PROCESS_INACTIVITY_TIMEOUT_MS)),
            idle_worker_ttl_ms: options.idle_worker_ttl_ms.unwrap_or(DEFAULT_IDLE_WORKER_TTL_MS),
            idle_sweep_timer: RefCell::default(),
            destroy_promise: RefCell::default(),
            destroyed: Cell::new(false),
            omit_log_file: Cell::new(false),
            options,
        });
        let interval = adapter.options.idle_sweep_interval_ms.unwrap_or(DEFAULT_IDLE_SWEEP_INTERVAL_MS);
        if adapter.idle_worker_ttl_ms > 0 && interval > 0 {
            let this = adapter.this.clone();
            let sweep = timer::set_interval(interval, move || {
                if let Some(adapter) = this.upgrade() {
                    adapter.reap_idle_workers();
                }
            });
            *adapter.idle_sweep_timer.borrow_mut() = Some(sweep);
        }
        adapter
    }

    fn now(&self) -> i64 {
        self.options.now.as_ref().map_or_else(time::now_ms, |now| now())
    }

    fn kill(&self, child: &ChildProcess, options: Option<KillOptions>) {
        drop((self.kill_process_tree)(child.pid(), options.unwrap_or_default()));
    }

    fn spawn(&self, args: &[String], cwd: Option<String>) -> Res<ChildProcess> {
        let (command, args) = build_command_invocation(&self.executable, args, Platform::current());
        let options = SpawnOptions { cwd, env: Some((*self.child_env).clone()), windows_hide: true, ..SpawnOptions::default() };
        (self.spawn_fn)(&command, &args, options)
    }

    /// The arguments a kept worker and a one-shot command have in common.
    fn launch_args(&self, input_format: &str, launch: &Launch, log_file: Option<String>, conversation: Option<&str>) -> Vec<String> {
        let timeout = self.native_print_timeout(launch.timeout_disabled);
        let mut args = vec!["--input-format", input_format, "--output-format", "stream-json", "--print-timeout", &timeout];
        if let Some(log_file) = &log_file {
            args.extend(["--log-file", log_file]);
        }
        args.extend(launch.permission_flags);
        let options = [("--model", &launch.model), ("--effort", &launch.effort)];
        for (flag, value) in options {
            args.extend(value.iter().flat_map(|value| [flag, value.as_str()]));
        }
        args.extend(conversation.iter().flat_map(|conversation| ["--conversation", *conversation]));
        for folder in launch.workspace.iter().filter(|workspace| !workspace.is_empty()).chain(&launch.extra_workspaces) {
            args.extend(["--add-dir", folder]);
        }
        args.into_iter().map(str::to_owned).collect()
    }

    async fn get_account_quota(self: &Rc<Self>, options: QuotaOptions) -> Res<QuotaResult> {
        let cache = self.quota_cache.clone();
        let capture_scope = Rc::new(move || cache.capture("process"));
        let scope = capture_scope();
        if self.destroyed.get() {
            return Ok(self.quota_cache.failure(&scope, "cancelled"));
        }
        let credential = scope.credential_revision.clone();
        let eligible = move |worker: &Rc<Worker>| !worker.removed.get() && !worker.child.has_exited() && worker.quota_credential_at_spawn == credential;
        let workers: Vec<_> = self.workers.borrow().values().filter(|worker| eligible(worker)).cloned().collect();
        // Real spawner only: injected fakes stay hermetic.
        let real_spawner = self.options.spawn_fn.is_none();
        let cwd = self.options.workspace_path.clone().unwrap_or_else(paths::cwd);
        let model_catalog = real_spawner.then(|| {
            let quota_scope =
                AntigravityQuotaScope { executable: self.executable.clone(), credential_revision: scope.credential_revision.clone(), cwd: cwd.clone() };
            catalog_reader(self.child_env.clone(), quota_scope)
        });
        read_owned_antigravity_quota(AntigravityQuotaRead {
            executable: self.executable.clone(),
            cwd,
            env: self.child_env.clone(),
            spawn: self.spawn_fn.clone(),
            cache: self.quota_cache.clone(),
            memory: self.quota_memory.clone(),
            scope,
            options,
            capture_scope,
            preferred_pids: workers.iter().filter_map(|worker| worker.child.pid()).filter(|pid| *pid != 0).collect(),
            is_preferred_pid_live: Some(Rc::new(move |pid| workers.iter().any(|worker| worker.child.pid() == Some(pid) && eligible(worker)))),
            local_probe: self.options.local_quota_probe.clone().unwrap_or_else(|| real_spawner.then(AntigravityLocalProbeDeps::default)),
            model_catalog,
            now: Rc::new(time::now_ms),
        })
        .await
    }

    async fn load_runtime_config(&self) -> Res<RuntimeConfig> {
        let Some(path) = self.config_path() else {
            return Ok(RuntimeConfig { approval_mode: ApprovalMode::Normal, model: None, effort: None });
        };
        let parsed = read_validated_config_file(path, ReadOptions::execution()).await?;
        let text = |key: &str| parsed.get(key).and_then(Value::as_str);
        let effort = text("effort").and_then(Effort::from_name).filter(|effort| ANTIGRAVITY_EFFORT_LEVELS.contains(effort));
        Ok(RuntimeConfig {
            approval_mode: normalize_approval_mode(parsed.get("approvalMode")).unwrap_or(DEFAULT_APPROVAL_MODE),
            model: text("model").map(trim).filter(|model| !model.is_empty()).map(str::to_owned),
            effort: effort.map(|effort| effort.as_str().to_owned()),
        })
    }

    fn config_path(&self) -> Option<&str> {
        self.options.config_path.as_deref().filter(|path| !path.is_empty())
    }

    fn native_print_timeout(&self, disable_runtime_timeout: bool) -> String {
        match self.options.turn_timeout_ms.filter(|ms| *ms > 0 && !disable_runtime_timeout) {
            None => ANTIGRAVITY_NATIVE_UNBOUNDED_CEILING.to_owned(),
            Some(ANTIGRAVITY_PROCESS_TURN_TIMEOUT_MS) => ANTIGRAVITY_NATIVE_TURN_TIMEOUT.to_owned(),
            Some(ms) => format!("{}s", ms.div_ceil(1000)),
        }
    }

    async fn load_instructions(&self) -> Option<String> {
        let path = self.options.instructions_path.as_deref().filter(|path| !path.is_empty())?;
        let text = fs::read_text(path).await.ok()?;
        let trimmed = trim(&text);
        if len16(trimmed) > MAX_INSTRUCTIONS_CHARS {
            return Some(format!("{}\n\n[Instructions truncated at {MAX_INSTRUCTIONS_CHARS} characters]", head16(trimmed, MAX_INSTRUCTIONS_CHARS)));
        }
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    async fn send_user_message(self: &Rc<Self>, session_id: &str, mut input: UserMessageInput) -> Res<AdapterResponse> {
        if input.extra_workspaces.is_empty() {
            return self.run_user_message(session_id, input).await;
        }
        let extra_workspaces = Rc::new(input.extra_workspaces.clone());
        // The conversation keeps these folders, and the ACP runtime can open it later: record them.
        if !is_logical_session_id(session_id) {
            self.folder_grants.add(session_id, &extra_workspaces).await?;
        }
        let recording = Chain::new();
        let writes = recording.clone();
        let (grants, folders, observer) = (self.folder_grants.clone(), extra_workspaces.clone(), input.on_engine_event.take());
        let handler: EventSink = Rc::new(move |event| {
            // Already here, in case the turn is cut off before it can report the conversation.
            if let EngineStreamEvent::Session { session_id: Some(session_id) } = &event
                && !session_id.is_empty()
            {
                let (grants, folders, session_id) = (grants.clone(), folders.clone(), session_id.clone());
                drop(writes.push(async move { grants.add(&session_id, &folders).await }));
            }
            observer.as_ref().map_or_else(|| Promise::resolved(()), |observer| observer(event))
        });
        input.on_engine_event = Some(handler);
        // Also drain early records on cancellation or failure. A successful
        // response still checks the final grant and surfaces write failures.
        let result = self.run_user_message(session_id, input).await;
        recording.idle().await;
        let response = result?;
        if let Some(session_id) = response.session_id.as_deref().filter(|session_id| !session_id.is_empty()) {
            self.folder_grants.add(session_id, &extra_workspaces).await?;
        }
        Ok(response)
    }

    async fn run_user_message(self: &Rc<Self>, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        if self.destroyed.get() {
            bail!("Adapter destroyed");
        }
        let own = self.load_instructions().await;
        let instructions: Vec<&str> = [own.as_deref(), input.instructions.as_deref()].into_iter().flatten().map(trim).filter(|part| !part.is_empty()).collect();
        let instructions = instructions.join("\n\n");
        let prompt = build_antigravity_prompt(Some(instructions.as_str()).filter(|text| !text.is_empty()), &input);
        // The override joins the session worker's settings key: only this session gets its model selection.
        let config = self.load_runtime_config().await?;
        let configured = input.committed_config.clone().unwrap_or((config.model, config.effort));
        let (model, effort) = resolve_antigravity_turn_model(configured, input.engine_override.as_ref(), &self.executable, &self.child_env).await?;
        if let Some(captured) = &input.on_turn_config_captured {
            captured();
        }
        let mut launch = Launch {
            permission_flags: permission_flags(config.approval_mode),
            model: model.filter(|model| !model.is_empty()),
            effort: effort.filter(|effort| !effort.is_empty()),
            workspace: input.workspace_override.clone().or_else(|| self.options.workspace_path.clone()),
            extra_workspaces: input.extra_workspaces.clone(),
            timeout_disabled: input.disable_runtime_timeout,
        };
        if config.approval_mode == ApprovalMode::Normal {
            if let Some(ask) = &input.on_approval_request {
                // The request alone: the instructions around it are private.
                let request: Vec<String> = [input.text.clone()].into_iter().chain(input.files.iter().map(|file| format!("Attachment: {file}"))).collect();
                let decision = ask(ApprovalRequest {
                    engine: Engine::Antigravity,
                    tool_name: "Antigravity full-auto turn (grants the WHOLE turn, not one command)".to_owned(),
                    tool_input: json!({ "prompt": request.join("\n") }),
                    worker_name: None,
                    cwd: launch.workspace.clone(),
                    session_id: None,
                    abort_signal: input.abort_signal.clone(),
                    permission_suggestions: None,
                    approval_scopes: Some(ApprovalScopes { once: Some("turn"), session: None }),
                    supports_answer_progress: false,
                })
                .await?;
                if !matches!(decision, ApprovalDecision::Allow { .. }) {
                    bail!("Antigravity turn was denied by the user");
                }
                launch.permission_flags = permission_flags(ApprovalMode::FullAuto);
            } else if self.config_path().is_some() {
                bail!("Antigravity normal mode requires a whole-turn approval handler");
            }
        }
        if is_slash_command(&input.text) {
            return self.run_slash_command(session_id, prompt, &launch, input).await;
        }
        let settings_key = json::stringify(&obj! {
            "workspace": launch.workspace,
            "permissionFlags": launch.permission_flags,
            "model": launch.model,
            "effort": launch.effort,
            "nativeTimeout": self.native_print_timeout(launch.timeout_disabled),
            "extraWorkspaces" ?: (!launch.extra_workspaces.is_empty()).then(|| launch.extra_workspaces.clone()),
        });
        let response = self.run_persistent_message(session_id, prompt, &launch, settings_key, input).await?;
        Ok(adapter_response(response, session_id))
    }

    /// Runs in a process of its own, which takes over from the session's worker.
    async fn run_slash_command(self: &Rc<Self>, session_id: &str, prompt: String, launch: &Launch, input: UserMessageInput) -> Res<AdapterResponse> {
        let command_kind = if is_native_goal_command(&input.text) { "/goal" } else { "slash command" };
        if self.native_goal_sessions.borrow().contains(session_id) || self.pending_workers.borrow().contains_key(session_id) {
            bail!("Antigravity session already has a native {command_kind} in flight");
        }
        /// Both names of the session are free again, however the command ends.
        struct Reserved<'a>(&'a Adapter, Vec<String>);
        impl Drop for Reserved<'_> {
            fn drop(&mut self) {
                let mut sessions = self.0.native_goal_sessions.borrow_mut();
                for session_id in &self.1 {
                    sessions.remove(session_id);
                }
            }
        }
        let mut reserved = Reserved(self, vec![session_id.to_owned()]);
        self.native_goal_sessions.borrow_mut().insert(session_id.to_owned());
        let mut session_id = session_id.to_owned();
        if let Some(existing) = self.live_worker(&session_id) {
            if existing.turn.is_some() {
                bail!("Cannot run Antigravity {command_kind} while another turn is in flight");
            }
            session_id = existing.current_session_id.get().unwrap_or(session_id);
            reserved.1.push(session_id.clone());
            self.native_goal_sessions.borrow_mut().insert(session_id.clone());
            self.stop_worker(&existing, None);
        }
        let response = self.run_native_goal(&session_id, prompt, launch, input).await?;
        Ok(adapter_response(response, &session_id))
    }

    fn live_worker(&self, session_id: &str) -> Option<Rc<Worker>> {
        self.workers.borrow().get(session_id).filter(|worker| !worker.removed.get()).cloned()
    }

    /// `new Set(this.workers.values())`
    fn all_workers(&self) -> Vec<Rc<Worker>> {
        let mut workers: Vec<Rc<Worker>> = Vec::new();
        for worker in self.workers.borrow().values() {
            if !workers.iter().any(|known| Rc::ptr_eq(known, worker)) {
                workers.push(worker.clone());
            }
        }
        workers
    }

    fn destroy(self: &Rc<Self>) -> Promise<()> {
        let known = self.destroy_promise.borrow().clone();
        known.unwrap_or_else(|| {
            self.destroyed.set(true);
            let adapter = self.clone();
            let destroyed = Promise::start(async move {
                adapter.destroy_internal().await;
                Ok(())
            });
            self.destroy_promise.borrow_mut().get_or_insert(destroyed).clone()
        })
    }

    async fn destroy_internal(&self) {
        let destroyed = || JsError::new("Adapter destroyed");
        self.idle_sweep_timer.take();
        let _ = self.quota_cache.cancel_owned_reads().await;
        self.quota_cache.invalidate();
        for command in self.one_shots.take() {
            command.stop(self, destroyed());
        }
        self.native_goal_sessions.borrow_mut().clear();
        let pending: Vec<_> = self.pending_workers.borrow().values().cloned().collect();
        let created = join_all(pending).await;
        let mut workers = self.all_workers();
        for worker in created.into_iter().flatten() {
            if !workers.iter().any(|known| Rc::ptr_eq(known, &worker)) {
                workers.push(worker);
            }
        }
        for worker in workers {
            self.stop_worker(&worker, Some(destroyed()));
        }
        self.workers.borrow_mut().clear();
        self.pending_workers.borrow_mut().clear();
    }
}

fn adapter_response(response: RunResponse, session_id: &str) -> AdapterResponse {
    let requested = || (!is_logical_session_id(session_id)).then(|| session_id.to_owned());
    AdapterResponse { text: response.text, usage: response.usage, session_id: response.session_id.or_else(requested), ..AdapterResponse::default() }
}

/// The print-mode runtime of one Bot. Cheap to clone.
#[derive(Clone)]
pub struct ProcessAntigravityAdapter(Rc<Adapter>);

impl ProcessAntigravityAdapter {
    pub fn new(executable: impl Into<String>, options: ProcessAntigravityAdapterOptions) -> Self {
        Self(Adapter::new(executable.into(), options))
    }
}

#[async_trait(?Send)]
impl EngineAdapter for ProcessAntigravityAdapter {
    fn supports(&self, method: Method) -> bool {
        method == Method::GetAccountQuota
    }

    fn bridge_instruction_mode(&self) -> Option<InstructionMode> {
        Some(InstructionMode::OutputDirectory)
    }

    async fn create_session(&self, chat_id: i64) -> Res<String> {
        Ok(format!("tarobot-{chat_id}"))
    }

    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        let (adapter, session_id) = (self.0.clone(), session_id.to_owned());
        Promise::start(async move { adapter.send_user_message(&session_id, input).await }).await
    }

    async fn get_account_quota(&self, options: QuotaOptions) -> Res<QuotaResult> {
        self.0.get_account_quota(options).await
    }

    async fn destroy(&self) -> Res {
        self.0.destroy().await
    }
}
