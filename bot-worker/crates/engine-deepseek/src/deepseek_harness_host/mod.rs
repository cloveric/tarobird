//! `src/codex/deepseek-harness-host.ts`: the private `dsh web` process of one
//! Bot, and starting it again when it ends.
//!
//! `home` prepares the directory it runs in, `search_mcp` and `connectors` the
//! tools in there, `startup` waits for its address and ends it.
mod connectors;
mod diagnostic;
mod home;
mod search_mcp;
mod startup;
#[cfg(test)]
mod tests;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use async_trait::async_trait;
use diagnostic::diagnostic_text;
pub use search_mcp::{DeepSeekHarnessSearchMcp, DeepSeekHarnessSearchMcpOwner};
pub use startup::{STARTUP_TIMEOUT_ERROR, startup_timeout_error, stop_child, wait_for_startup_url};
use tb_config::deepseek_config_source::DeepSeekConfigSource;
use tb_engine_kit::engine_children::EngineChildren;
use tb_engine_kit::engine_process::uses_windows_deepseek_desktop;
use tb_engine_kit::{ChildProcess, Env, Exit, Signal, SpawnFn, SpawnOptions, Stdio, spawn_engine};
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortSignal, JsError, Promise, Res, Value, bail};

use crate::deepseek_app_tools::{
    DeepSeekAppToolBinding, DeepSeekAppTools, DeepSeekBudgetPause, DeepSeekPromptSteer, DeepSeekPromptStop, DeepSeekSteerInput, GoalRef,
};
use crate::deepseek_harness_failure::EXITED_ERROR;
use crate::deepseek_harness_protocol::{DeepSeekHarnessProtocolClient, HistoryPage, ProtocolHandlers, ProtocolOptions, Receipt, ReconnectReason, ReplyError};
use crate::deepseek_office_fonts::read_deep_seek_office_config;
use crate::deepseek_parent_guard::deepseek_parent_guard_environment;
use crate::deepseek_title::{DeepSeekTitleReply, DeepSeekTitleRequest};
pub use home::{PrepareDeepSeekHarnessHomeOptions, PreparedDeepSeekHarnessHome, ReadOfficeConfig, prepare_deep_seek_harness_home};

/// The connection to one started harness.
#[async_trait(?Send)]
pub trait DeepSeekHarnessProtocol {
    async fn connect(&self, handlers: ProtocolHandlers) -> Res;
    async fn request(&self, method: &str, payload: Value, signal: Option<&AbortSignal>) -> Res<Value>;
    async fn history(&self, payload: Value, signal: Option<&AbortSignal>) -> Res<HistoryPage>;
    async fn respond(&self, rpc_id: &str, value: Value, signal: Option<&AbortSignal>) -> Res<Receipt>;
    async fn respond_error(&self, rpc_id: &str, error: &ReplyError, signal: Option<&AbortSignal>) -> Res<Receipt>;
    async fn close(&self);
}

#[async_trait(?Send)]
impl DeepSeekHarnessProtocol for DeepSeekHarnessProtocolClient {
    async fn connect(&self, handlers: ProtocolHandlers) -> Res {
        self.connect(handlers).await
    }
    async fn request(&self, method: &str, payload: Value, signal: Option<&AbortSignal>) -> Res<Value> {
        self.request(method, payload, signal).await
    }
    async fn history(&self, payload: Value, signal: Option<&AbortSignal>) -> Res<HistoryPage> {
        self.history(payload, signal).await
    }
    async fn respond(&self, rpc_id: &str, value: Value, signal: Option<&AbortSignal>) -> Res<Receipt> {
        self.respond(rpc_id, value, signal).await
    }
    async fn respond_error(&self, rpc_id: &str, error: &ReplyError, signal: Option<&AbortSignal>) -> Res<Receipt> {
        self.respond_error(rpc_id, error, signal).await
    }
    async fn close(&self) {
        self.close().await;
    }
}

pub type ProtocolFactory = Rc<dyn Fn(&str) -> Res<Rc<dyn DeepSeekHarnessProtocol>>>;
type OnDiagnostic = Rc<dyn Fn(&str)>;

#[derive(Clone)]
pub enum SharedHome {
    At(String),
    /// Looked up again before every start.
    Resolve(Rc<dyn Fn() -> LocalFuture<'static, Res<String>>>),
}

#[derive(Clone)]
pub struct DeepSeekHarnessHostOptions {
    pub executable: String,
    pub shared_home: SharedHome,
    pub source: Option<DeepSeekConfigSource>,
    pub state_dir: String,
    pub workspace_path: String,
    pub search_mcp: Option<DeepSeekHarnessSearchMcp>,
    /// The `deepseek-app-plugin.js` the harness loads for the App's own tools.
    pub app_plugin_path: Option<String>,
    pub instructions_path: Option<String>,
    pub child_env: Option<Env>,
    pub spawn_dsh: Option<SpawnFn>,
    pub protocol_factory: Option<ProtocolFactory>,
    /// Asks the installed program for its composed configuration.
    pub read_office_config: Option<ReadOfficeConfig>,
    pub startup_timeout_ms: u64,
    pub shutdown_timeout_ms: u64,
    pub restart_delay_ms: u64,
    pub on_diagnostic: Option<OnDiagnostic>,
}

impl DeepSeekHarnessHostOptions {
    pub fn new(executable: impl Into<String>, shared_home: SharedHome, state_dir: impl Into<String>, workspace_path: impl Into<String>) -> Self {
        Self {
            executable: executable.into(),
            shared_home,
            source: None,
            state_dir: state_dir.into(),
            workspace_path: workspace_path.into(),
            search_mcp: None,
            app_plugin_path: None,
            instructions_path: None,
            child_env: None,
            spawn_dsh: None,
            protocol_factory: None,
            read_office_config: None,
            startup_timeout_ms: 45_000,
            shutdown_timeout_ms: 2_000,
            restart_delay_ms: 500,
            on_diagnostic: None,
        }
    }
}

const WEB_ARGS: [&str; 6] = ["web", "--no-open", "--host", "127.0.0.1", "--port", "0"];
const MAX_RESTART_DELAY_MS: u64 = 30_000;

pub fn create_deep_seek_harness_protocol_options(on_diagnostic: Option<OnDiagnostic>) -> ProtocolOptions {
    let report = |what: &'static str| {
        let on_diagnostic = on_diagnostic.clone();
        let report: Rc<dyn Fn(&JsError)> = Rc::new(move |error| {
            if let Some(on_diagnostic) = &on_diagnostic {
                on_diagnostic(&format!("DeepSeek Harness {what}: {}", diagnostic_text(error.message())));
            }
        });
        Some(report)
    };
    ProtocolOptions {
        on_malformed_frame: report("ignored a malformed downlink frame"),
        on_handler_error: report("downlink handler failed"),
        ..ProtocolOptions::default()
    }
}

struct Host {
    executable: String,
    options: DeepSeekHarnessHostOptions,
    spawn_dsh: SpawnFn,
    protocol_factory: ProtocolFactory,
    office_timeout: Cell<Option<u64>>,
    handlers: RefCell<Option<ProtocolHandlers>>,
    child: RefCell<Option<ChildProcess>>,
    children: RefCell<Option<EngineChildren>>,
    protocol: RefCell<Option<Rc<dyn DeepSeekHarnessProtocol>>>,
    /// The start in progress and its generation.
    ready: RefCell<Option<(u64, Promise<()>)>>,
    restart_timer: RefCell<Option<Timer>>,
    restart_attempts: Cell<u32>,
    generation: Cell<u64>,
    restart_required: Cell<bool>,
    closing: Cell<bool>,
    app_tools: RefCell<Option<Rc<DeepSeekAppTools>>>,
    this: Weak<Host>,
}

#[derive(Clone)]
pub struct DeepSeekHarnessHost(Rc<Host>);

impl DeepSeekHarnessHost {
    pub fn new(options: DeepSeekHarnessHostOptions) -> Self {
        let on_diagnostic = options.on_diagnostic.clone();
        Self(Rc::new_cyclic(|this| Host {
            executable: strip_matching_quotes(&options.executable).to_owned(),
            spawn_dsh: options.spawn_dsh.clone().unwrap_or_else(|| Rc::new(spawn_deep_seek_harness)),
            protocol_factory: options.protocol_factory.clone().unwrap_or_else(|| {
                Rc::new(move |base_url| {
                    let options = create_deep_seek_harness_protocol_options(on_diagnostic.clone());
                    Ok(Rc::new(DeepSeekHarnessProtocolClient::new(base_url, options)?))
                })
            }),
            options,
            office_timeout: Cell::new(None),
            handlers: RefCell::new(None),
            child: RefCell::new(None),
            children: RefCell::new(None),
            protocol: RefCell::new(None),
            ready: RefCell::new(None),
            restart_timer: RefCell::new(None),
            restart_attempts: Cell::new(0),
            generation: Cell::new(0),
            restart_required: Cell::new(false),
            closing: Cell::new(false),
            app_tools: RefCell::new(None),
            this: this.clone(),
        }))
    }

    pub fn holds_desktop_installation(&self) -> bool {
        self.0.protocol().is_some() && self.0.child().is_some_and(|child| uses_windows_deepseek_desktop(&child))
    }

    pub async fn desktop_is_idle(&self) -> Res<bool> {
        let child = self.0.child();
        let Some(app_tools) = self.0.app_tools().filter(|_| self.holds_desktop_installation()) else { return Ok(false) };
        let idle = app_tools.is_idle().await?;
        Ok(idle
            && match (&child, &*self.0.child.borrow()) {
                (Some(child), Some(current)) => child.same(current),
                _ => false,
            })
    }

    pub fn office_tool_timeout_ms(&self) -> Option<u64> {
        self.0.office_timeout.get()
    }

    pub async fn connect(&self, handlers: ProtocolHandlers) -> Res {
        self.0.handlers.replace(Some(handlers));
        self.0.closing.set(false);
        self.0.ensure_ready(false).await
    }

    pub async fn request(&self, method: &str, payload: Value, signal: Option<&AbortSignal>) -> Res<Value> {
        self.0.ensure_ready(false).await?;
        self.0.require_protocol()?.request(method, payload, signal).await
    }

    /// `request("session.history", payload)`
    pub async fn history(&self, payload: Value, signal: Option<&AbortSignal>) -> Res<HistoryPage> {
        self.0.ensure_ready(false).await?;
        self.0.require_protocol()?.history(payload, signal).await
    }

    pub async fn install_app_tools(&self, input: DeepSeekAppToolBinding) -> Res<bool> {
        self.0.ensure_ready(false).await?;
        match self.0.app_tools() {
            Some(app_tools) => app_tools.install(input).await,
            None => Ok(false),
        }
    }

    pub async fn cancel_prompt(&self, session_id: &str, source_rpc_id: &str, keep_goal: bool) -> Res<DeepSeekPromptStop> {
        // Do not start a new native generation just to cancel work from a lost one.
        match self.0.app_tools() {
            Some(app_tools) => app_tools.cancel_prompt(session_id, source_rpc_id, keep_goal).await,
            None => Ok(DeepSeekPromptStop::Unsupported),
        }
    }

    pub async fn steer_prompt(&self, input: DeepSeekSteerInput) -> Res<DeepSeekPromptSteer> {
        // Never restart a native generation to deliver an old turn's instruction.
        match self.0.app_tools() {
            Some(app_tools) => app_tools.steer_prompt(input).await,
            None => Ok(DeepSeekPromptSteer::Unsupported),
        }
    }

    pub async fn pause_goal_for_budget(&self, session_id: &str, goal: &GoalRef) -> Res<DeepSeekBudgetPause> {
        match self.0.app_tools() {
            Some(app_tools) => app_tools.pause_goal_for_budget(session_id, goal).await,
            None => Ok(DeepSeekBudgetPause::Unsupported),
        }
    }

    /// One model call without tools or a session. No pipe to the harness means it cannot be made here.
    pub async fn write_title(&self, input: DeepSeekTitleRequest, signal: &AbortSignal) -> Res<DeepSeekTitleReply> {
        self.0.ensure_ready(false).await?;
        match self.0.app_tools() {
            Some(app_tools) => app_tools.write_title(input, signal).await,
            None => Ok(DeepSeekTitleReply::Unsupported),
        }
    }

    pub fn command_runs(&self, id: &str, runs: bool) {
        match &*self.0.children.borrow() {
            Some(children) if runs => children.started(id, false),
            Some(children) => children.finished(id),
            None => {}
        }
    }

    pub async fn respond(&self, rpc_id: &str, value: Value, signal: Option<&AbortSignal>) -> Res<Receipt> {
        self.0.ensure_ready(false).await?;
        self.0.require_protocol()?.respond(rpc_id, value, signal).await
    }

    pub async fn respond_error(&self, rpc_id: &str, error: &ReplyError, signal: Option<&AbortSignal>) -> Res<Receipt> {
        self.0.ensure_ready(false).await?;
        self.0.require_protocol()?.respond_error(rpc_id, error, signal).await
    }

    pub async fn close(&self) {
        let host = &self.0;
        host.closing.set(true);
        host.generation.set(host.generation.get() + 1);
        host.restart_required.set(false);
        let dropped = (host.handlers.take(), host.restart_timer.take(), host.ready.take());
        drop(dropped);
        let (protocol, child, app_tools) = (host.protocol.take(), host.child.take(), host.app_tools.take());
        if let Some(app_tools) = app_tools {
            app_tools.close();
        }
        if let Some(protocol) = protocol {
            protocol.close().await;
        }
        if let Some(child) = child {
            stop_child(&child, host.options.shutdown_timeout_ms).await;
        }
    }
}

impl Host {
    fn strong(&self) -> Rc<Host> {
        self.this.upgrade().expect("in use")
    }

    fn child(&self) -> Option<ChildProcess> {
        self.child.borrow().clone()
    }

    fn protocol(&self) -> Option<Rc<dyn DeepSeekHarnessProtocol>> {
        self.protocol.borrow().clone()
    }

    fn app_tools(&self) -> Option<Rc<DeepSeekAppTools>> {
        self.app_tools.borrow().clone()
    }

    fn handlers(&self) -> Option<ProtocolHandlers> {
        self.handlers.borrow().clone()
    }

    fn diagnose(&self, message: &str) {
        if let Some(on_diagnostic) = &self.options.on_diagnostic {
            on_diagnostic(message);
        }
    }

    fn require_protocol(&self) -> Res<Rc<dyn DeepSeekHarnessProtocol>> {
        self.protocol().ok_or_else(|| JsError::new("DeepSeek Harness protocol is unavailable"))
    }

    fn is_over(&self, generation: u64) -> bool {
        self.closing.get() || generation != self.generation.get()
    }

    fn runs(&self, child: &ChildProcess) -> bool {
        self.child.borrow().as_ref().is_some_and(|current| current.same(child))
    }

    async fn ensure_ready(&self, is_restart: bool) -> Res {
        if self.closing.get() {
            bail!("DeepSeek Harness host is closed");
        }
        if self.protocol.borrow().is_some() {
            return Ok(());
        }
        if self.handlers.borrow().is_none() {
            bail!("DeepSeek Harness host is not connected");
        }
        let current = self.ready.borrow().as_ref().map(|(_, ready)| ready.clone());
        if let Some(ready) = current {
            return ready.await;
        }
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        // Any caller may be the first one to demand the replacement process after
        // a crash. Preserve the crash identity independently of the restart timer
        // so an ordinary RPC cannot accidentally turn a restart into a silent
        // "initial" start and suppress adapter recovery.
        let is_restart = is_restart || self.restart_required.get();
        let host = self.strong();
        let starting = Promise::start(async move {
            let started = host.start_generation(generation, is_restart).await;
            if host.protocol.borrow().is_none() {
                let old = host.ready.borrow_mut().take_if(|(current, _)| *current == generation);
                drop(old);
            }
            started
        });
        if !starting.is_settled() {
            self.ready.replace(Some((generation, starting.clone())));
        }
        starting.await
    }

    async fn start_generation(&self, generation: u64, is_restart: bool) -> Res {
        let options = &self.options;
        let environment = options.child_env.clone().unwrap_or_else(Env::current);
        let shared_home = match &options.shared_home {
            SharedHome::At(home) => home.clone(),
            SharedHome::Resolve(resolve) => resolve().await?,
        };
        let read_office_config = options.read_office_config.clone().unwrap_or_else(|| {
            let (executable, workspace, env) = (self.executable.clone(), options.workspace_path.clone(), environment.clone());
            Rc::new(move |home| {
                let (executable, workspace, env) = (executable.clone(), workspace.clone(), env.clone());
                Box::pin(async move { read_deep_seek_office_config(&executable, &home, &workspace, &env).await })
            })
        });
        let prepared = prepare_deep_seek_harness_home(PrepareDeepSeekHarnessHomeOptions {
            shared_home,
            source: options.source,
            state_dir: options.state_dir.clone(),
            instructions_path: options.instructions_path.clone(),
            search_mcp: options.search_mcp.clone(),
            on_diagnostic: options.on_diagnostic.clone(),
            app_plugin_path: options.app_plugin_path.clone(),
            read_office_config: Some(read_office_config),
        })
        .await?;
        if self.is_over(generation) {
            bail!("DeepSeek Harness host closed during startup");
        }

        self.office_timeout.set(prepared.office_tool_timeout_ms);
        let mut env = environment;
        env.set("DSH_HOME", prepared.home);
        env.set("DSH_PERMISSION_MODE", "workspace-write");
        env.set("TAROCUB_SEARCH_MCP_OWNER", prepared.search_mcp_owner.as_str());
        env.set("TAROCUB_DSH_APP_PIPES", "1");
        let spawn_options = SpawnOptions {
            cwd: Some(options.workspace_path.clone()),
            env: Some(env),
            stdio: vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe, Stdio::Pipe, Stdio::Pipe],
            ..SpawnOptions::default()
        };
        let child = (self.spawn_dsh)(&self.executable, &WEB_ARGS.map(str::to_owned), spawn_options)?;
        self.child.replace(Some(child.clone()));
        let children = EngineChildren::new(child.pid());
        self.children.replace(Some(children.clone()));
        let app_tools = child.stdio(4).zip(child.stdio(3)).map(|(input, output)| Rc::new(DeepSeekAppTools::new(input.clone(), output.clone())));
        self.app_tools.replace(app_tools.clone());
        let published = Rc::new(Cell::new(false));
        // Keep both pipes flowing after startup. Leaving a piped stream unread can
        // fill the OS buffer and block an otherwise healthy long-running Harness.
        child.stdout().resume();
        child.stderr().resume();
        let (host, source, live) = (self.this.clone(), child.clone(), published.clone());
        child.on_error(move |error| {
            let Some(host) = host.upgrade().filter(|host| live.get() && !host.is_over(generation)) else { return };
            let failure = JsError::new(format!("DeepSeek Harness runtime error: {}", error.message())).with_cause(error.clone());
            tb_js::spawn(host.handle_runtime_failure(generation, source.clone(), failure, true));
        });
        let (host, source, tools, live) = (self.this.clone(), child.clone(), app_tools.clone(), published.clone());
        let runtime_close = child.on_close(move |Exit { code, signal }| {
            let Some(host) = host.upgrade() else { return };
            host.release_app_tools(tools.as_ref());
            let died = live.get() && !host.is_over(generation);
            children.end(died && host.runs(&source));
            if !died {
                return;
            }
            let code = code.map_or("null".to_owned(), |code| code.to_string());
            let signal = signal.map_or("none", Signal::name);
            let failure = JsError::class(&[EXITED_ERROR], format!("DeepSeek Harness exited unexpectedly (code={code}, signal={signal})"));
            tb_js::spawn(host.handle_runtime_failure(generation, source.clone(), failure, false));
        });

        let mut protocol = None;
        let Err(error) = self.bring_up(generation, is_restart, &child, &published, &mut protocol).await else { return Ok(()) };
        self.release_app_tools(app_tools.as_ref());
        runtime_close.off();
        if self.runs(&child) {
            self.child.take();
        }
        if let Some(protocol) = protocol {
            let current = self.protocol.borrow_mut().take_if(|current| Rc::ptr_eq(current, &protocol));
            drop(current);
            protocol.close().await;
        }
        stop_child(&child, options.shutdown_timeout_ms).await;
        Err(error)
    }

    async fn bring_up(
        &self,
        generation: u64,
        is_restart: bool,
        child: &ChildProcess,
        published: &Cell<bool>,
        started: &mut Option<Rc<dyn DeepSeekHarnessProtocol>>,
    ) -> Res {
        let base_url = wait_for_startup_url(child, self.options.startup_timeout_ms).await?;
        let handlers = self.handlers().filter(|_| !self.is_over(generation));
        let Some(handlers) = handlers else { bail!("DeepSeek Harness host closed during startup") };
        let protocol = (self.protocol_factory)(&base_url)?;
        *started = Some(protocol.clone());
        protocol.connect(handlers).await?;
        if self.is_over(generation) {
            bail!("DeepSeek Harness host closed during startup");
        }
        self.protocol.replace(Some(protocol.clone()));
        published.set(true);
        if is_restart && let Some(on_reconnect) = self.handlers().and_then(|handlers| handlers.on_reconnect) {
            on_reconnect(ReconnectReason::HostRestart).await?;
        }
        let connected = self.protocol.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, &protocol));
        if self.is_over(generation) || !self.runs(child) || !connected {
            bail!("DeepSeek Harness exited during reconnect recovery");
        }
        self.restart_required.set(false);
        Ok(())
    }

    fn release_app_tools(&self, app_tools: Option<&Rc<DeepSeekAppTools>>) {
        let Some(app_tools) = app_tools else { return };
        app_tools.close();
        let current = self.app_tools.borrow_mut().take_if(|current| Rc::ptr_eq(current, app_tools));
        drop(current);
    }

    async fn handle_runtime_failure(self: Rc<Self>, generation: u64, child: ChildProcess, error: JsError, terminate_child: bool) {
        if self.is_over(generation) || !self.runs(&child) {
            return;
        }
        let (_, app_tools, protocol, ready) = (self.child.take(), self.app_tools.take(), self.protocol.take(), self.ready.take());
        drop(ready);
        if let Some(app_tools) = app_tools {
            app_tools.close();
        }
        self.restart_required.set(true);
        if let Some(protocol) = protocol {
            protocol.close().await;
        }
        self.diagnose(error.message());
        if let Some(on_disconnect) = self.handlers().and_then(|handlers| handlers.on_disconnect)
            && let Err(notify_error) = on_disconnect(error).await
        {
            self.diagnose(&format!("DeepSeek Harness disconnect handler failed: {}", notify_error.message()));
        }
        if terminate_child {
            stop_child(&child, self.options.shutdown_timeout_ms).await;
        }
        self.schedule_restart();
    }

    fn restart_delay(&self) -> u64 {
        (self.options.restart_delay_ms << self.restart_attempts.get().min(10)).min(MAX_RESTART_DELAY_MS)
    }

    fn schedule_restart(&self) {
        if self.closing.get() || self.handlers.borrow().is_none() || self.restart_timer.borrow().is_some() {
            return;
        }
        // Exponential backoff, capped: a permanently failing spawn (missing binary,
        // revoked credentials) used to retry every 500ms forever, logging twice a
        // second and spawning a process per attempt.
        let delay = self.restart_delay();
        self.restart_attempts.set(self.restart_attempts.get() + 1);
        let host = self.this.clone();
        let timer = set_timeout(delay, move || {
            let Some(host) = host.upgrade() else { return };
            let fired = host.restart_timer.take();
            drop(fired);
            tb_js::spawn(async move {
                match host.ensure_ready(true).await {
                    Ok(()) => host.restart_attempts.set(0),
                    Err(error) => {
                        let (attempt, next) = (host.restart_attempts.get(), host.restart_delay());
                        host.diagnose(&format!("DeepSeek Harness restart failed (attempt {attempt}, next in {next}ms): {}", error.message()));
                        host.schedule_restart();
                    }
                }
            });
        });
        self.restart_timer.replace(Some(timer));
    }
}

fn spawn_deep_seek_harness(executable: &str, args: &[String], options: SpawnOptions) -> Res<ChildProcess> {
    let env = options.env.as_ref().map(deepseek_parent_guard_environment);
    spawn_engine(executable, args, SpawnOptions { env, ..options })
}

fn strip_matching_quotes(value: &str) -> &str {
    let trimmed = trim(value);
    let inner = |quote: char| trimmed.strip_prefix(quote)?.strip_suffix(quote);
    inner('"').or_else(|| inner('\'')).unwrap_or(trimmed)
}
