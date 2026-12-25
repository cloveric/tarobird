//! `src/gateway/worker.ts`: the life of one App worker. The shared runtime
//! comes from the core; transport and lifecycle belong to the App connection
//! and its Hub supervisor (`tb_gateway::supervision`).
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_config::antigravity_acp_support::{VersionProbeStatus, probe_antigravity_acp_version, resolve_antigravity_executable};
use tb_config::instance_config::{InstanceConfig, load_instance_config};
use tb_config::model_sources::ModelSources;
use tb_core::cron::send_core_cron_failure_notification;
use tb_core_api::{Bridge, Channel, ServiceRuntime, TranscribeOptions};
use tb_engine_antigravity::antigravity_acp_adapter::{AcpResumeProbe, probe_antigravity_acp_resume};
use tb_engine_api::Engine;
use tb_engine_kit::engine_cli_fingerprint::{EngineCliSnapshot, inspect_engine_cli, pick_engine_launch_env};
use tb_engine_kit::env::{Env, Platform};
use tb_engine_kit::process_tree::settle_process_tree_kills;
use tb_gateway::activity::{gateway_active_work_count, gateway_drain_blockers};
use tb_gateway::channel::GatewayChannel;
use tb_gateway::control::DrainBlocker;
use tb_gateway::control_channel::{ControlChannel, ControlStreams};
use tb_gateway::environment::{GATEWAY_LEGACY_IDENTITY_KEYS, load_gateway_configuration};
use tb_gateway::service::{GatewayServiceOptions, attach_gateway};
use tb_gateway::supervision::{Admission, Supervision};
use tb_gateway::transport::{GatewayTransportOptions, read_gateway_secret};
use tb_js::promise::LocalFuture;
use tb_js::{JsError, Map, Promise, Res, Value, bail, obj, warn};
use tb_media::asr_cloud::TranscribeMediaOptions;
use tb_media::telemetry::names_telemetry_module;
use tb_media::voice::{VoiceOptions, create_default_transcribe_voice};
use tb_protocol::approval_mode::ApprovalMode;
use tb_runtime::antigravity_runtime_migration::{AntigravityProbes, migrate_managed_legacy_antigravity_runtime};
use tb_runtime::cron_scheduler::{CronScheduler, CronSchedulerOptions};
use tb_runtime::recovery::recover_interrupted_core_turns;
use tb_state::audit_events::append_audit_event_best_effort;
use tb_state::audit_log::AuditEvent;
use tb_state::cron_store::CronStore;
use tb_state::file_workflow_store::FileWorkflowStore;
use tb_state::instance_lock::{InstanceLockHandle, acquire_instance_lock};
use tb_state::restart_loop_guard::{RestartLoopOptions, clear_restart_loop_state, is_restart_loop_tripped, record_unclean_boot_and_check};
use tb_state::service_lifecycle_log::{ServiceLifecycleEvent, ServiceLifecycleEventType, append_service_lifecycle_event_sync, monitor_service_crashes};

use crate::bus::{GatewayBus, start_gateway_bus};
use crate::engine_factory::{build_engine_environment, create_gateway_bridge, resolve_max_concurrent_turns};
use crate::settings::{self, model_sources};

/// The Hub starts a replacement for a worker that ends with this code.
const RESTARTING: i32 = 75;
/// The Hub starts the Node worker instead of one that ends with this code.
const UNSUPPORTED: i32 = 78;
/// An earlier worker of this Bot is still alive. The Hub tries again.
const LOCKED: i32 = 73;

struct Arguments {
    state_dir: String,
    bot_id: String,
    hub_url: String,
}

/// `parseArgs`: `--name value` and `--name=value`, unknown options refused.
fn parse_arguments(argv: &[String]) -> Res<Arguments> {
    let (mut state_dir, mut bot_id, mut hub_url, mut positionals) = (None, None, None, Vec::new());
    // The Hub starts both workers with the arguments of `tarobot gateway run`.
    let mut rest = argv.strip_prefix(&["gateway".to_owned()]).unwrap_or(argv).iter();
    while let Some(argument) = rest.next() {
        let Some(option) = argument.strip_prefix("--") else {
            positionals.push(argument.as_str());
            continue;
        };
        let (name, value) = match option.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (option, None),
        };
        let slot = match name {
            "state-dir" => &mut state_dir,
            "bot-id" => &mut bot_id,
            "hub-url" => &mut hub_url,
            _ => bail!("Unknown option '--{name}'"),
        };
        let value = value.or_else(|| rest.next().cloned());
        *slot = Some(value.ok_or_else(|| JsError::type_error(format!("Option '--{name} <value>' argument missing")))?);
    }
    let given = |value: Option<String>| value.filter(|value| !value.is_empty());
    match (positionals.first(), given(state_dir), given(bot_id), given(hub_url)) {
        (Some(&"run"), Some(state_dir), Some(bot_id), Some(hub_url)) => Ok(Arguments { state_dir: tb_js::path::resolve(&[&state_dir]), bot_id, hub_url }),
        _ => bail!("gateway run requires state-dir, bot-id and hub-url"),
    }
}

/// Runs the worker to its end and returns the exit code. Belongs on a thread
/// with `tb_gateway::STACK_BYTES`.
pub fn run(argv: &[String], streams: Option<ControlStreams>) -> Res<i32> {
    let arguments = parse_arguments(argv)?;
    end_process_on_panic();
    tb_engine_kit::child::raise_open_file_limit();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .thread_name("worker-io")
        // As deep as the JSON parser of `tb_js` goes; only touched pages take memory.
        .thread_stack_size(2 * 1024 * 1024)
        .build()
        .map_err(|error| JsError::new(error.to_string()))?;
    tokio::task::LocalSet::new().block_on(&runtime, run_gateway_worker(arguments, streams))
}

/// A panic is Node's uncaught exception: the state it leaves behind is unknown,
/// so the process ends and the Hub starts a new one. The event loop would
/// otherwise contain the panic and leave a Bot that no longer answers.
/// `monitor_service_crashes` records it first.
fn end_process_on_panic() {
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        print(info);
        std::process::exit(1);
    }));
}

fn remove_process_variable(name: &str) {
    // SAFETY: only during startup, when the threads of the control channel are
    // the only others and neither reads the environment.
    unsafe { std::env::remove_var(name) };
}

fn set_process_variable(name: &str, value: &str) {
    // SAFETY: as above.
    unsafe { std::env::set_var(name, value) };
}

#[cfg(unix)]
fn listen_for_signals(supervision: &Supervision) -> Res {
    use tokio::signal::unix::{SignalKind, signal};
    for kind in [SignalKind::interrupt(), SignalKind::terminate()] {
        let mut signals = signal(kind).map_err(|error| JsError::new(error.to_string()))?;
        let supervision = supervision.clone();
        tb_js::spawn(async move {
            // `once`: the second signal ends the process, like Node's default.
            if signals.recv().await.is_some() {
                supervision.stop();
            }
            if signals.recv().await.is_some() {
                std::process::exit(128 + kind.as_raw_value());
            }
        });
    }
    Ok(())
}

#[cfg(windows)]
fn listen_for_signals(supervision: &Supervision) -> Res {
    let mut signals = tokio::signal::windows::ctrl_c().map_err(|error| JsError::new(error.to_string()))?;
    let supervision = supervision.clone();
    tb_js::spawn(async move {
        if signals.recv().await.is_some() {
            supervision.stop();
        }
        if signals.recv().await.is_some() {
            std::process::exit(130);
        }
    });
    Ok(())
}

/// The parts of the running worker, present once they have been created.
#[derive(Default)]
struct Parts {
    channel: RefCell<Option<GatewayChannel>>,
    scheduler: RefCell<Option<CronScheduler>>,
    /// Set once the scheduler has started.
    cron_store: Rc<RefCell<Option<CronStore>>>,
    bus: RefCell<Option<GatewayBus>>,
    bridge: RefCell<Option<Bridge>>,
}

impl Parts {
    fn channel(&self) -> Option<GatewayChannel> {
        self.channel.borrow().clone()
    }
    fn scheduler(&self) -> Option<CronScheduler> {
        self.scheduler.borrow().clone()
    }
    fn bus(&self) -> Option<GatewayBus> {
        self.bus.borrow().clone()
    }
}

impl Admission for Parts {
    fn pause(&self) {
        if let Some(scheduler) = self.scheduler() {
            scheduler.pause_admission();
        }
        if let Some(channel) = self.channel() {
            channel.pause_queue_admission();
        }
    }
    fn resume_schedules(&self) -> LocalFuture<'static, Res> {
        let scheduler = self.scheduler();
        Box::pin(async move {
            match scheduler {
                Some(scheduler) => scheduler.resume_admission().await,
                None => Ok(()),
            }
        })
    }
    fn resume_queue(&self) {
        if let Some(channel) = self.channel() {
            channel.resume_queue_admission();
        }
    }
    fn disconnect(&self) -> Option<Promise<()>> {
        let channel = self.channel()?;
        Some(Promise::start(async move { channel.disconnect().await }))
    }
}

/// `inspectEngineCli` for the engine the Bot is set to.
struct CliCheck {
    launch_env: Env,
    required: bool,
}

impl CliCheck {
    fn inspect(&self, engine: Engine) -> EngineCliSnapshot {
        inspect_engine_cli(engine.as_str(), &self.launch_env)
    }

    /// The program is missing, or no longer the one of `baseline`.
    fn changed(&self, current: &EngineCliSnapshot, baseline: &EngineCliSnapshot) -> bool {
        current.fingerprint.is_none() || (baseline.engine == current.engine && baseline.fingerprint.is_some() && current.fingerprint != baseline.fingerprint)
    }
}

fn channel_metadata(more: impl IntoIterator<Item = (&'static str, Value)>) -> Option<Map<String, Value>> {
    let mut metadata = Map::from_iter([("channel".to_owned(), Value::from("gateway"))]);
    metadata.extend(more.into_iter().map(|(key, value)| (key.to_owned(), value)));
    Some(metadata)
}

async fn run_gateway_worker(arguments: Arguments, streams: Option<ControlStreams>) -> Res<i32> {
    let Arguments { state_dir, bot_id, hub_url } = arguments;
    let require_cli_ready = std::env::var_os("TAROBOT_REQUIRE_CLI_READY").is_some_and(|value| value == "1");
    remove_process_variable("TAROBOT_REQUIRE_CLI_READY");
    let crash_monitor = monitor_service_crashes(&state_dir, &bot_id, "gateway");
    let supervision = Supervision::new(&bot_id);
    let control = match streams {
        Some(streams) => {
            let (messages, disconnected) = (supervision.clone(), supervision.clone());
            ControlChannel::start(streams, move |value| messages.message(&value), move || disconnected.stop())
                .map_err(|error| JsError::new(error.to_string()))?
        }
        None => ControlChannel::detached(),
    };
    listen_for_signals(&supervision)?;
    supervision.attach_control(control);

    let worker = Worker {
        state_dir,
        bot_id,
        hub_url,
        require_cli_ready,
        supervision,
        parts: Rc::new(Parts::default()),
        sources: model_sources(),
        unsupported: Cell::new(false),
    };
    settings::connect(&worker.sources);
    let lock = RefCell::new(None);
    let mut result = worker.serve(&lock).await;
    if let Err(error) = &result {
        if lock.borrow().is_some() {
            record_unclean_boot_and_check(&worker.state_dir, RestartLoopOptions::default()).await;
        }
        append_service_lifecycle_event_sync(
            &worker.state_dir,
            &ServiceLifecycleEvent {
                success: Some(false),
                detail: Some(error.message().to_owned()),
                metadata: channel_metadata([]),
                ..ServiceLifecycleEvent::new(ServiceLifecycleEventType::ServiceFatal, &worker.bot_id)
            },
        );
    }
    let held = lock.take();
    if let Some(lock) = held
        && let Err(error) = lock.release().await
    {
        result = Err(error);
    }
    drop(crash_monitor);
    if let Err(error) = &result
        && error.message().starts_with("Instance lock already held")
    {
        warn!("{}", error.message());
        return Ok(LOCKED);
    }
    result?;
    if let Some(notice) = worker.supervision.cli_not_ready_notice() {
        let _ = notice.await;
    }
    Ok(match () {
        () if worker.unsupported.get() => UNSUPPORTED,
        () if worker.supervision.restarting() => RESTARTING,
        () => 0,
    })
}

/// The installed `agy`, for the migration of old Bots.
struct AntigravityPrograms;

#[async_trait::async_trait(?Send)]
impl AntigravityProbes for AntigravityPrograms {
    fn resolve_antigravity_executable(&self, env: &Env) -> String {
        resolve_antigravity_executable(env)
    }
    async fn probe_antigravity_acp_version(&self, executable: &str, env: &Env) -> &'static str {
        match probe_antigravity_acp_version(executable, env).await {
            VersionProbeStatus::Supported => "supported",
            VersionProbeStatus::TimedOut => "timed_out",
            VersionProbeStatus::Unavailable => "unavailable",
            VersionProbeStatus::Unsupported => "unsupported",
        }
    }
    async fn probe_antigravity_acp_resume(&self, executable: &str, env: &Env, mode: ApprovalMode) -> &'static str {
        match probe_antigravity_acp_resume(executable, env, mode, None).await {
            Ok(AcpResumeProbe::Supported) => "supported",
            Ok(AcpResumeProbe::TimedOut) => "timed_out",
            Ok(AcpResumeProbe::ResumeUnsupported) => "resume_unsupported",
            Ok(AcpResumeProbe::ProtocolUnsupported) => "protocol_unsupported",
            Ok(AcpResumeProbe::ExitUnconfirmed) => "exit_unconfirmed",
            Ok(AcpResumeProbe::Unavailable) | Err(_) => "unavailable",
        }
    }
}

struct Worker {
    state_dir: String,
    bot_id: String,
    hub_url: String,
    require_cli_ready: bool,
    supervision: Supervision,
    parts: Rc<Parts>,
    sources: ModelSources,
    /// The Bot is set up in a way that only the Node worker can run.
    unsupported: Cell<bool>,
}

impl Worker {
    /// Everything between taking and releasing the instance lock.
    async fn serve(&self, lock: &RefCell<Option<InstanceLockHandle>>) -> Res {
        let acquired = acquire_instance_lock(&self.state_dir).await?;
        let recovered_stale = acquired.recovered_stale;
        *lock.borrow_mut() = Some(acquired);
        // Use the same persisted window as the Feishu service. A stale lock counts
        // hard kills; handled fatal exits count even though they release it.
        let options = RestartLoopOptions::default();
        let restart_loop = if recovered_stale {
            record_unclean_boot_and_check(&self.state_dir, options).await
        } else {
            is_restart_loop_tripped(&self.state_dir, options).await
        };
        if restart_loop.tripped {
            self.report_skipped_recovery(restart_loop.recent_boots.len()).await;
        }
        let started = self.start(restart_loop.tripped).await;
        let stopped = self.tear_down().await;
        // Like `finally`: a failure of the teardown replaces the first error.
        stopped.and(started)?;
        // Only a fully clean shutdown forgives the history. Cleanup failures must
        // retain it, otherwise a fatal startup/teardown loop never trips the guard.
        if self.supervision.startup_complete() {
            clear_restart_loop_state(&self.state_dir).await;
        }
        Ok(())
    }

    async fn report_skipped_recovery(&self, unclean_boots: usize) {
        let detail = "连续异常退出，已暂缓本次启动恢复；仍可接收新消息。";
        let metadata = channel_metadata([("recoverySkipped", true.into()), ("uncleanBoots", unclean_boots.into())]);
        append_service_lifecycle_event_sync(
            &self.state_dir,
            &ServiceLifecycleEvent {
                success: Some(true),
                detail: Some(detail.to_owned()),
                metadata: metadata.clone(),
                ..ServiceLifecycleEvent::new(ServiceLifecycleEventType::ServiceStartupMaintenance, &self.bot_id)
            },
        );
        let event = AuditEvent {
            kind: "service.startup_maintenance".to_owned(),
            instance_name: Some(self.bot_id.clone()),
            outcome: Some("success".to_owned()),
            detail: Some(detail.to_owned()),
            metadata,
            ..AuditEvent::default()
        };
        append_audit_event_best_effort(&self.state_dir, event, "audit event").await;
        warn!("{detail}");
    }

    /// Starts all parts and returns when the worker shall leave. An early
    /// return means that startup ended before the Bot was complete.
    async fn start(&self, recovery_skipped: bool) -> Res {
        let Self { state_dir, bot_id, supervision, parts, .. } = self;
        // Engines and the shared ASR pipeline read the process environment when
        // launched. This is a dedicated worker, so instance credentials never
        // enter the Hub.
        let loaded = load_gateway_configuration(state_dir, bot_id, &Env::current()).await?;
        if names_telemetry_module(&loaded.env) {
            self.unsupported.set(true);
            return Ok(());
        }
        for key in GATEWAY_LEGACY_IDENTITY_KEYS {
            remove_process_variable(key);
        }
        for (name, value) in loaded.env.iter() {
            set_process_variable(name, value);
        }
        let startup_config = load_instance_config(state_dir).await;
        let cli = CliCheck { launch_env: pick_engine_launch_env(&Env::current(), Platform::current()), required: self.require_cli_ready };
        let startup_snapshot = cli.inspect(startup_config.engine);
        if cli.required && startup_snapshot.fingerprint.is_none() {
            supervision.retire_for_cli(startup_config.engine.as_str());
            return Ok(());
        }
        if !recovery_skipped {
            FileWorkflowStore::new(state_dir).fail_interrupted_processing(INTERRUPTED_FILE_SUMMARY).await?;
            recover_interrupted_core_turns(state_dir, bot_id).await?;
            if supervision.stop_requested() {
                return Ok(());
            }
            let engine_env = build_engine_environment(&loaded.env)?;
            if migrate_managed_legacy_antigravity_runtime(state_dir, &engine_env, &AntigravityPrograms).await.is_err() {
                warn!("antigravity_runtime_migration_deferred");
            }
        }
        if supervision.stop_requested() {
            return Ok(());
        }
        // Re-check right before adapter creation and report the worker's
        // authoritative CLI snapshot + launch env ONCE to the parent watcher.
        let migrated_config = load_instance_config(state_dir).await;
        let cli_snapshot = cli.inspect(migrated_config.engine);
        if cli.required && cli.changed(&cli_snapshot, &startup_snapshot) {
            supervision.retire_for_cli(migrated_config.engine.as_str());
            return Ok(());
        }
        supervision.send(&cli_report(&cli_snapshot, &cli.launch_env)?);
        let bridge = create_gateway_bridge(&Env::current()).await?;
        *parts.bridge.borrow_mut() = Some(bridge.clone());

        let config = load_instance_config(state_dir).await;
        let transcribe = create_default_transcribe_voice(VoiceOptions {
            state_dir: Some(state_dir.clone()),
            default_asr_install: loaded.default_asr_install,
            // Anything but a positive number means the default limit.
            max_audio_seconds: loaded.env.get("ASR_MAX_AUDIO_SECONDS").and_then(|text| tb_js::string::trim(text).parse().ok()),
            ..Default::default()
        });
        let runtime = ServiceRuntime::new(Some(Rc::new(move |file, options| transcribe(file, media_options(options)))));
        // Re-verify CLI readiness immediately before opening the Hub connection
        // so a CLI disappearing or changing during startup never connects with a
        // mismatched baseline.
        if cli.required && cli.changed(&cli.inspect(config.engine), &cli_snapshot) {
            supervision.retire_for_cli(config.engine.as_str());
            return Ok(());
        }
        let channel = self.attach(&config, bridge.clone(), &runtime, Rc::new(cli), cli_snapshot, !recovery_skipped).await?;
        if supervision.stop_requested() || supervision.cli_not_ready_notice().is_some() {
            return Ok(());
        }
        let scheduler = self.start_scheduler(&config, &runtime, &channel).await?;
        if supervision.stop_requested() {
            return Ok(());
        }
        *parts.bus.borrow_mut() = start_gateway_bus(state_dir, bot_id, bridge.clone()).await?;
        if supervision.stop_requested() {
            return Ok(());
        }
        supervision.set_startup_complete();
        let blockers = {
            let (parts, supervision, bot_id) = (parts.clone(), supervision.clone(), bot_id.clone());
            move || {
                let mut reasons = gateway_drain_blockers(&runtime, &bot_id);
                let mut add = |kind: &'static str, count: usize| {
                    if count > 0 {
                        reasons.push(DrainBlocker { bot_id: bot_id.clone(), conversation_key: None, kind, count });
                    }
                };
                add("transport", supervision.pending_receipts() + usize::from(channel.is_busy()));
                add("cron", scheduler.active_count());
                add("bus", parts.bus().map_or(0, |bus| bus.active_count()));
                // A native background task or its result review can outlive the Core
                // foreground run. Never commit drain while the engine still owns it.
                add("worker", usize::from(bridge.has_pending_native_work()));
                reasons
            }
        };
        supervision.arm(blockers);
        supervision.wait_stopped().await;
        Ok(())
    }

    async fn attach(
        &self,
        config: &InstanceConfig,
        bridge: Bridge,
        runtime: &ServiceRuntime,
        cli: Rc<CliCheck>,
        baseline: EngineCliSnapshot,
        recover_deliveries: bool,
    ) -> Res<GatewayChannel> {
        let Self { state_dir, bot_id, supervision, parts, .. } = self;
        let required = cli.required;
        let engine = config.engine;
        let check_ready: Rc<dyn Fn() -> bool> = {
            let supervision = supervision.clone();
            Rc::new(move || {
                // Never overwrite the worker's loaded CLI baseline with a newer on-disk
                // generation: an already-spawned engine child still runs the baseline,
                // so any missing or changed on-disk fingerprint before commit must defer
                // input and hand off to BotManager's settle-and-respawn flow.
                if !cli.changed(&cli.inspect(engine), &baseline) {
                    return true;
                }
                supervision.require_restart_for_cli(engine.as_str());
                false
            })
        };
        let confirmed = Rc::new(Cell::new(!required));
        let resume_check = check_ready.clone();
        supervision.set_check_cli(move || !required || resume_check());
        let options = GatewayServiceOptions {
            transport: GatewayTransportOptions {
                url: self.hub_url.clone(),
                bot_id: bot_id.clone(),
                secret: read_gateway_secret(&tb_js::path::join(&[state_dir, "gateway.key"])).await?,
                state_dir: state_dir.clone(),
                engine: Some(engine.as_str().to_owned()),
                model: config.model.clone(),
                effort: config.effort.map(|effort| effort.as_str().to_owned()),
                engine_quota_account_match: false,
                external_route_alert_unconfigured: true,
                host_bound: std::env::var_os("TAROBOT_HOST_DIR").is_some_and(|folder| !folder.is_empty()),
                // Gateway warnings are static codes, never transport payloads or secrets.
                on_warning: Some(Rc::new(|code: &str| warn!("[{}] {code}", tb_js::time::now_iso()))),
            },
            state_dir: state_dir.clone(),
            bot_id: bot_id.clone(),
            engine,
            bridge,
            runtime: runtime.clone(),
            require_mention_in_group: true,
            recover_deliveries,
            is_queue_admission_paused: {
                let (supervision, confirmed, check) = (supervision.clone(), confirmed.clone(), check_ready.clone());
                Rc::new(move || supervision.admission_paused() || !(confirmed.get() || check()))
            },
            assert_cli_ready_for_child_spawn: {
                let supervision = supervision.clone();
                Rc::new(move || !supervision.admission_paused() && (!required || check_ready()))
            },
            confirm_engine_input_committed: Rc::new(move || confirmed.set(true)),
            get_active_work_count: {
                let (runtime, parts) = (runtime.clone(), parts.clone());
                Rc::new(move || gateway_active_work_count(&runtime, parts.bus().map_or(0, |bus| bus.active_count())))
            },
            engine_environment: Rc::new(|| build_engine_environment(&Env::current()).unwrap_or_else(|_| Env::current())),
            model_sources: self.sources.clone(),
            cron_store: self.parts.cron_store.clone(),
            max_concurrent_turns: resolve_max_concurrent_turns(&Env::current()),
        };
        let channel = attach_gateway(options).await?;
        *parts.channel.borrow_mut() = Some(channel.clone());
        supervision.set_admission(parts.clone());
        Ok(channel)
    }

    async fn start_scheduler(&self, config: &InstanceConfig, runtime: &ServiceRuntime, channel: &GatewayChannel) -> Res<CronScheduler> {
        let store = CronStore::new(&self.state_dir, Some(&config.timezone));
        let run_cron = channel.hooks().run_cron.borrow().clone();
        let notify = channel.clone();
        let scheduler = CronScheduler::new(CronSchedulerOptions {
            store: Rc::new(store.clone()),
            state_dir: self.state_dir.clone(),
            instance_name: Some(self.bot_id.clone()),
            executor_manages_admission: true,
            executor: Rc::new(move |job, signal, lifecycle| match &run_cron {
                Some(run) => run(job, signal, lifecycle),
                None => Box::pin(async { Err(JsError::new("gateway_channel_required_for_scheduled_job")) }),
            }),
            on_job_failure: Some(Rc::new(move |job, detail| {
                let channel = notify.clone();
                Box::pin(async move {
                    let core: Channel = Rc::new(channel.clone());
                    let chat_id = job.lark_chat_id.clone().unwrap_or_default();
                    channel.in_conversation(&chat_id, async move { send_core_cron_failure_notification(&core, &job, &detail).await }).await
                })
            })),
            log: None,
            timeout_ms_per_minute: None,
        });
        *self.parts.scheduler.borrow_mut() = Some(scheduler.clone());
        if self.supervision.admission_paused() {
            self.supervision.pause_admission();
        }
        scheduler.start().await?;
        *runtime.scheduler.borrow_mut() = Some(Rc::new(scheduler.clone()));
        *self.parts.cron_store.borrow_mut() = Some(store);
        Ok(scheduler)
    }

    /// Every step runs even when an earlier one fails; the last failure counts.
    async fn tear_down(&self) -> Res {
        self.supervision.begin_teardown();
        let mut result = Ok(());
        let mut settle = |step: Res| {
            if step.is_err() {
                result = step;
            }
        };
        if let Some(scheduler) = self.parts.scheduler() {
            settle(scheduler.stop().await);
        }
        if let Some(bus) = self.parts.bus() {
            settle(bus.stop().await);
        }
        match (self.supervision.channel_stop(), self.parts.channel()) {
            (Some(stopping), _) => settle(stopping.await),
            (None, Some(channel)) => settle(channel.disconnect().await),
            (None, None) => {}
        }
        // Adapters start process-tree kills without awaiting them. Their
        // SIGTERM/SIGKILL escalation must finish before exit, while this
        // worker still holds the instance lock.
        let bridge = self.parts.bridge.borrow().clone();
        if let Some(bridge) = bridge {
            settle(bridge.destroy().await);
        }
        settle_process_tree_kills(PROCESS_TREE_SETTLE_MS).await;
        result
    }
}

/// `failInterruptedProcessing()` without an argument.
const INTERRUPTED_FILE_SUMMARY: &str = "Workflow failed after service restart.";
/// `settleProcessTreeKills()` without an argument.
const PROCESS_TREE_SETTLE_MS: u64 = 5_000;

fn media_options(options: TranscribeOptions) -> TranscribeMediaOptions {
    let TranscribeOptions { message_text, media_kind, state_dir, reuse, abort_signal, answers_failure: _ } = options;
    TranscribeMediaOptions { message_text, media_kind, state_dir, reuse, abort_signal }
}

/// `worker.cli`: which program this worker's engine runs, for the Hub's watcher.
fn cli_report(snapshot: &EngineCliSnapshot, launch_env: &Env) -> Res<Value> {
    let mut report = obj! { "type": "worker.cli", "pid": std::process::id() };
    let fields = tb_js::json::to_value(snapshot);
    if let (Some(report), Value::Object(fields)) = (report.as_object_mut(), fields) {
        report.extend(fields);
        let launch_env: Map<String, Value> = launch_env.iter().map(|(name, value)| (name.to_owned(), value.into())).collect();
        report.insert("launchEnv".to_owned(), launch_env.into());
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Res<Arguments> {
        parse_arguments(&arguments.iter().map(|argument| (*argument).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn reads_the_arguments_the_hub_passes() {
        let given = parse(&["gateway", "run", "--state-dir", "/tmp/bot/../bot-1", "--bot-id=client_1", "--hub-url", "ws://127.0.0.1:1/instance"]).unwrap();
        assert_eq!((given.state_dir.as_str(), given.bot_id.as_str(), given.hub_url.as_str()), ("/tmp/bot-1", "client_1", "ws://127.0.0.1:1/instance"));
        for wrong in [&["run"][..], &["serve", "--state-dir", "/a", "--bot-id", "b", "--hub-url", "c"], &["run", "--state-dir"], &["run", "--other", "x"]] {
            assert!(parse(wrong).is_err());
        }
    }
}
