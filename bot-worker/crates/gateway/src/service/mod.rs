//! `src/gateway/service.ts`: connects one Bot's engine to the Hub. A surface
//! adapter, not another engine/runtime. All maps, the queue, session store,
//! usage ledger, cron runtime and native session lock stay shared.
mod calls;
mod queue;
mod surface;
mod swarm;

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use tb_cards::tools::cron_add_tool::build_cron_input;
use tb_config::instance_config::{load_instance_config, resolve_instance_workspace_path};
use tb_config::model_sources::ModelSources;
use tb_core::card_actions::{CardActionInput, handle_core_card_action, request_core_approval, stop_core_run_for_message};
use tb_core::commands::{extract_core_message_body, is_stop_command};
use tb_core::cron::{CronExecutorInput, build_core_cron_executor};
use tb_core::message_handler::{MessageInput, handle_core_message};
use tb_core::run_card::{CreateRunCard, create_run_card_controller};
use tb_core_api::{BoundConversation, Bridge, Channel, CoreChannel, RECEIPT_DEFERRED_ERROR, RestartResult, ServiceRuntime, receipt_deferred};
use tb_delivery::delivery_recovery::{Redelivery, redeliver_recovered_core_obligations};
use tb_engine_api::Engine;
use tb_engine_codex::codex_picker_catalog::CodexPickerCatalog;
use tb_engine_deepseek::deepseek_settings_catalog::DeepSeekSettingsCatalog;
use tb_engine_kit::env::Env;
use tb_js::json::ValueExt;
use tb_js::promise::spawn_quiet;
use tb_js::{Promise, Res, Value, hash, json, obj, spawn, time};
use tb_locale::core_locale::resolve_core_locale;
use tb_media::cron_snapshot::CronSnapshotter;
use tb_media::message_normalizer::{IncomingMessage, build_core_conversation_key};
use tb_protocol::engine_quota::quota_engine_schema;
use tb_protocol::index::conversation_schema;
use tb_protocol::model::CODEX_PICKER_CATALOG_CAPABILITY;
use tb_protocol::run::RUN_RECOVERY_CAPABILITY;
use tb_runtime::bot_dashboard::{read_bot_dashboard, read_dashboard_usage};
use tb_runtime::cron_scheduler::CronExecutor;
use tb_state::cron_store::CronStore;
use tb_state::delivery_obligation_store::delivery_ledger_enabled;
use tb_state::pinned_folder::GROUP_WORKSPACE_UNAVAILABLE_ERROR;

use crate::activity::gateway_active_work_count;
use crate::agent_bus::{GatewayAgentBusRuns, ObserveInput, ObservedAgentBusRun, observe_agent_bus_run};
use crate::app_tools::{AppToolsInput, create_app_platform_tools};
use crate::bot_capabilities::{CapabilityOptions, read_bot_capabilities};
use crate::bridge_layer::BridgeLayer;
use crate::channel::GatewayChannel;
use crate::context_usage::GatewayContextUsage;
use crate::conversation_history::GatewayConversationHistory;
use crate::conversation_title::{ForegroundPriority, GatewayTitleSummary, TitleSummaryOptions, bridge_can_write_title};
use crate::engine_quota::{EngineQuotaOptions, GatewayEngineQuota};
use crate::engine_tasks::GatewayEngineTasks;
use crate::environment::load_gateway_configuration;
use crate::group_schedules::with_group_schedule_runs;
use crate::group_workspaces::require_group_main_folder;
use crate::isolated_answer::{GatewayIsolatedAnswers, IsolatedAnswerOptions};
use crate::media::gateway_media_runtime;
use crate::operations::{GatewayOperations, OperationReports};
use crate::pi_session::GatewayPiSession;
use crate::receipts::Receipts;
use crate::schedules::{GatewaySchedules, ScheduleSource};
use crate::session_binding::{
    GATEWAY_SESSION_BINDING_ERROR, gateway_session_binding_allows_steering, prepare_gateway_session_binding, session_binding_user_message,
};
use crate::side::{GatewaySideSessions, SideServices, instance_attachment_download};
use crate::steering::GatewaySteering;
use crate::teamwork_stop::GatewayTeamworkStop;
use crate::transport::{GatewayTransport, GatewayTransportOptions};
use queue::Pulls;
use swarm::SwarmSupport;

pub use swarm::EngineEnvironment;

/// What the program gives the service: the engine, and the parts of the worker
/// that decide whether it may start new work.
pub struct GatewayServiceOptions {
    pub transport: GatewayTransportOptions,
    pub state_dir: String,
    pub bot_id: String,
    pub engine: Engine,
    pub bridge: Bridge,
    pub runtime: ServiceRuntime,
    pub require_mention_in_group: bool,
    pub recover_deliveries: bool,
    /// Work that the shared runtime does not know of.
    pub get_active_work_count: Rc<dyn Fn() -> usize>,
    pub is_queue_admission_paused: Rc<dyn Fn() -> bool>,
    pub assert_cli_ready_for_child_spawn: Rc<dyn Fn() -> bool>,
    pub confirm_engine_input_committed: Rc<dyn Fn()>,
    pub engine_environment: EngineEnvironment,
    /// The model lists that only the engine programs can give.
    pub model_sources: ModelSources,
    /// `None` until the scheduler has started.
    pub cron_store: Rc<RefCell<Option<CronStore>>>,
    /// The global limit of concurrent turns; 0 without one.
    pub max_concurrent_turns: usize,
}

/// Everything that needs the finished surface.
struct Parts {
    bridge: Bridge,
    side_sessions: GatewaySideSessions,
    title_summary: GatewayTitleSummary,
    isolated_answers: GatewayIsolatedAnswers,
    history: GatewayConversationHistory,
    steering: GatewaySteering,
    engine_tasks: GatewayEngineTasks,
    stop_teamwork: GatewayTeamworkStop,
    context_usage: GatewayContextUsage,
    pi_session: GatewayPiSession,
    schedules: GatewaySchedules,
    operations: GatewayOperations,
    quotas: Option<GatewayEngineQuota>,
}

struct Service {
    options: GatewayServiceOptions,
    channel: GatewayChannel,
    /// Shares all state; a new message never interrupts a running one here.
    runtime: ServiceRuntime,
    surface: Bridge,
    parts: OnceCell<Parts>,
    app_receipts: Receipts,
    agent_bus_runs: GatewayAgentBusRuns,
    pulls: Pulls,
    swarm: SwarmSupport,
    codex_catalog: Option<CodexPickerCatalog>,
    deepseek_catalog: Option<DeepSeekSettingsCatalog>,
    attached_at: i64,
    disconnecting: Cell<bool>,
    queue_admission_paused: Cell<bool>,
}

fn create_run_card() -> CreateRunCard {
    Rc::new(|input| Box::pin(create_run_card_controller(input)))
}

/// The reports of the Bot's own files.
fn reports(state_dir: &str) -> OperationReports {
    let (first, second, third) = (state_dir.to_owned(), state_dir.to_owned(), state_dir.to_owned());
    OperationReports {
        capabilities: Rc::new(move || {
            let state_dir = first.clone();
            Box::pin(async move {
                let options = CapabilityOptions { env: Env::current(), offline: false };
                let bot = state_dir.clone();
                let load = |env: Env| async move { Ok(load_gateway_configuration(&bot, "capabilities", &env).await?.env) };
                read_bot_capabilities(&state_dir, options, load).await
            })
        }),
        dashboard: Rc::new(move |live| {
            let state_dir = second.clone();
            Box::pin(async move { read_bot_dashboard(&state_dir, live).await })
        }),
        usage: Rc::new(move || {
            let state_dir = third.clone();
            Box::pin(async move { read_dashboard_usage(&state_dir).await })
        }),
    }
}

pub async fn attach_gateway(options: GatewayServiceOptions) -> Res<GatewayChannel> {
    let engine = options.engine;
    let quota_engine = quota_engine_schema().accepts(&engine.as_str().into());
    let transport = GatewayTransport::new(GatewayTransportOptions {
        engine_quota_account_match: quota_engine,
        external_route_alert_unconfigured: true,
        ..options.transport.clone()
    })?;
    let channel = GatewayChannel::new(transport)?;
    let codex_catalog = (engine == Engine::Codex).then(|| {
        let (environment, transport) = (options.engine_environment.clone(), channel.transport().clone());
        CodexPickerCatalog::new(
            &options.state_dir,
            &options.transport.secret,
            move || environment(),
            move || {
                if transport.supports(CODEX_PICKER_CATALOG_CAPABILITY) {
                    let transport = transport.clone();
                    spawn_quiet(async move { transport.request_live("model.codexCatalogChanged", obj! {}, None).await });
                }
            },
        )
    });
    let mut runtime = options.runtime.clone();
    runtime.queue_policy.preempt = false;
    let service = Rc::new(Service {
        // Real Bridge entrypoints re-check access internally. Give this independently
        // authenticated surface its own policy while sharing the exact engine/sessions.
        surface: options.bridge.create_authenticated_surface().unwrap_or_else(|| options.bridge.clone()),
        parts: OnceCell::new(),
        app_receipts: Receipts::new(&options.state_dir),
        agent_bus_runs: GatewayAgentBusRuns::default(),
        pulls: Pulls::default(),
        swarm: SwarmSupport::new(options.engine_environment.clone()),
        codex_catalog,
        deepseek_catalog: (engine == Engine::Deepseek).then(|| DeepSeekSettingsCatalog::new(&options.state_dir, Env::current())),
        attached_at: time::now_ms(),
        disconnecting: Cell::new(false),
        queue_admission_paused: Cell::new(false),
        runtime,
        channel: channel.clone(),
        options,
    });
    if engine == Engine::Antigravity {
        let service = service.clone();
        spawn(async move {
            let config = load_instance_config(&service.options.state_dir).await;
            if config.engine == Engine::Antigravity && config.antigravity_acp && !config.antigravity_legacy_normal {
                drop(service.swarm.start());
            }
        });
    }
    let parts = service.create_parts(quota_engine)?;
    if service.parts.set(parts).is_err() {
        unreachable!("the parts are created once");
    }
    service.connect_hooks();
    channel.connect().await?;
    Ok(channel)
}

impl Service {
    fn parts(&self) -> &Parts {
        self.parts.get().expect("the channel connects after the parts exist")
    }

    fn warn(&self, code: &str) {
        if let Some(on_warning) = &self.options.transport.on_warning {
            on_warning(code);
        }
    }

    fn admission_paused(&self) -> bool {
        self.queue_admission_paused.get() || (self.options.is_queue_admission_paused)()
    }

    fn should_defer(&self) -> bool {
        self.disconnecting.get() || self.admission_paused()
    }

    fn active_work_count(&self) -> usize {
        gateway_active_work_count(&self.options.runtime, 0).max((self.options.get_active_work_count)()) + self.parts().side_sessions.active_count(None)
    }

    fn core_channel(&self) -> Channel {
        Rc::new(self.channel.clone())
    }

    async fn conversation(&self, id: &str) -> Res<Value> {
        let found = self.channel.transport().request("conversation", obj! { "conversationId": id }).await?;
        conversation_schema().parse(&found)
    }

    fn create_bridge(self: &Rc<Self>) -> Bridge {
        let (turns, restarts) = (self.clone(), self.clone());
        Rc::new(BridgeLayer {
            inner: self.surface.clone(),
            allow_access: true,
            handle_authorized_message: Rc::new(move |input| Box::pin(turns.clone().handle_authorized_message(input))),
            restart_conversation_session: Some(Rc::new(move |input| {
                let service = restarts.clone();
                Box::pin(async move {
                    let signal = input.signal.clone();
                    let blocked = {
                        let signal = signal.clone();
                        move || Ok(if signal.is_aborted() { RestartResult::Cancelled } else { RestartResult::Busy })
                    };
                    let priority = ForegroundPriority { signal: Some(signal), snapshot: false };
                    let work = service.surface.restart_conversation_session(input);
                    service.parts().title_summary.with_foreground(work, blocked, priority).await
                })
            })),
        })
    }

    fn create_parts(self: &Rc<Self>, quota_engine: bool) -> Res<Parts> {
        let options = &self.options;
        let (channel, runtime) = (&self.channel, &self.runtime);
        let (state_dir, bot_id, engine) = (options.state_dir.as_str(), options.bot_id.as_str(), options.engine);
        let bridge = self.create_bridge();
        let busy = self.clone();
        // Optional titles must not queue in, or occupy a slot from, a configured
        // global engine-turn pool shared by foreground work.
        let title_unavailable = self.clone();
        let has_turn_pool = options.max_concurrent_turns > 0;
        let transport = channel.transport().clone();
        // Reported at hello, so the App offers a generated title only for Bots
        // whose engine can write one. A host turn limit is not the engine's: it
        // is named on request.
        transport.set_title_summary(bridge_can_write_title(&self.surface));
        let title_summary = GatewayTitleSummary::new(TitleSummaryOptions {
            state_dir: state_dir.to_owned(),
            bot_id: bot_id.to_owned(),
            bridge: self.surface.clone(),
            unavailable: Some(Rc::new(move || {
                let service = &title_unavailable;
                service.disconnecting.get() || has_turn_pool || !service.queue_admission_paused.get() && service.admission_paused()
            })),
            turn_limited: has_turn_pool,
            foreground_busy: Some(Rc::new(move || busy.queue_admission_paused.get() || busy.channel.has_pending_turn_startups())),
            read_conversation: Rc::new(move |id, signal| {
                let transport = transport.clone();
                Box::pin(async move {
                    let found = transport.request_live("conversation", obj! { "conversationId": id }, Some(&signal)).await?;
                    conversation_schema().parse(&found)
                })
            }),
        });
        let defer = self.clone();
        let isolated_answers = GatewayIsolatedAnswers::new(IsolatedAnswerOptions {
            state_dir: state_dir.to_owned(),
            bot_id: bot_id.to_owned(),
            bridge: bridge.clone(),
            unavailable: Rc::new(move || defer.should_defer()),
        });
        // Side audio uses the main transcriber and cloud policy, without its chat progress cards.
        let binding = self.clone();
        let side_sessions = GatewaySideSessions::new(
            self.surface.clone(),
            state_dir,
            bot_id,
            Rc::new(move |id| {
                let service = binding.clone();
                Box::pin(async move { service.channel.can_steer_conversation(&id).await })
            }),
            SideServices {
                download: Some(instance_attachment_download(channel.transport())?),
                transcribe: runtime.transcribe_media.clone(),
                channel: Some(Rc::new(channel.clone())),
                create_tools: Some(Rc::new(|input: crate::side_delivery::SideToolsInput| {
                    create_app_platform_tools(AppToolsInput {
                        ephemeral: true,
                        workspace_override: input.workspace_override,
                        options: crate::agent_instructions::AppInstructionOptions { widgets_enabled: Some(false), ..Default::default() },
                        ..AppToolsInput::new(input.channel, input.receipts, input.state_dir, input.conversation_id, input.signal)
                    })
                })),
            },
        );
        let (sides, titles) = (Rc::downgrade(self), Rc::downgrade(self));
        let history = GatewayConversationHistory::new(
            bridge.clone(),
            channel.clone(),
            runtime.clone(),
            state_dir,
            bot_id,
            Rc::new(move |id| sides.upgrade().is_some_and(|service| service.parts().side_sessions.has_open_session(id))),
            Some(Rc::new(move |work, blocked, snapshot| {
                let service = titles.upgrade();
                Box::pin(async move {
                    match service {
                        Some(service) => service.parts().title_summary.with_foreground(work, blocked, ForegroundPriority { signal: None, snapshot }).await,
                        None => blocked(),
                    }
                })
            })),
        );
        let quotas = quota_engine.then(|| {
            let (quota_bridge, transport) = (bridge.clone(), channel.transport().clone());
            GatewayEngineQuota::new(EngineQuotaOptions {
                read: Some(Rc::new(move |options| {
                    let bridge = quota_bridge.clone();
                    Box::pin(async move { bridge.read_account_quota(options).await })
                })),
                get_account_proof_key: Some(Rc::new(move || transport.quota_proof_key())),
                ..EngineQuotaOptions::new(bot_id, engine)
            })
        });
        let stops = runtime.clone();
        Ok(Parts {
            steering: GatewaySteering::new(
                bridge.clone(),
                runtime.clone(),
                channel.clone(),
                state_dir,
                Some(engine.as_str().to_owned()),
                Rc::new(|run| run.abort_controller.live_concurrent_turn()),
            ),
            engine_tasks: GatewayEngineTasks::new(bridge.clone(), channel.clone(), state_dir),
            stop_teamwork: GatewayTeamworkStop::new(
                bridge.clone(),
                Rc::new(channel.clone()),
                state_dir,
                engine.as_str(),
                Rc::new(move |key, message_id| {
                    stop_core_run_for_message(&stops, key, message_id);
                }),
            ),
            context_usage: GatewayContextUsage { bridge: bridge.clone(), channel: channel.clone() },
            pi_session: GatewayPiSession::new(bridge.clone(), channel.clone(), state_dir, bot_id),
            schedules: GatewaySchedules::new(
                options.runtime.clone(),
                channel.clone(),
                ScheduleSource {
                    store: options.cron_store.clone(),
                    build_input: Rc::new(|payload, context| Box::pin(async move { build_cron_input(&payload, &context).await })),
                    next_runs: Rc::new(|| {
                        let snapshotter = CronSnapshotter::default();
                        Box::new(move |job| snapshotter.snapshot(job)["nextRunAt"].clone())
                    }),
                },
                state_dir,
                bot_id,
            ),
            operations: GatewayOperations::new(options.bridge.clone(), options.runtime.clone(), state_dir, reports(state_dir), None),
            side_sessions,
            title_summary,
            isolated_answers,
            history,
            quotas,
            bridge,
        })
    }

    fn connect_hooks(self: &Rc<Self>) {
        let hooks = self.channel.hooks();
        let transport = self.channel.transport();
        macro_rules! hook {
            ($slot:expr, |$service:ident $(, $argument:ident)*| $body:expr) => {{
                let $service = self.clone();
                *$slot.borrow_mut() = Some(Rc::new(move |$($argument),*| $body));
            }};
        }
        hook!(hooks.pause_queue_admission, |service| {
            service.queue_admission_paused.set(true);
            service.parts().title_summary.preempt();
            service.pulls.clear_blocked();
        });
        hook!(hooks.resume_queue_admission, |service| service.queue_admission_paused.set(false));
        hook!(hooks.should_defer_new_input, |service| service.should_defer());
        hook!(hooks.before_disconnect, |service| Box::pin(service.clone().before_disconnect()));
        // A post-delivery admission read can outlive the channel's message task.
        // Stop the transport first so an active queue.take RPC rejects, then drain
        // only our already-started pulls, never unrelated work in the shared queue.
        hook!(hooks.after_disconnect, |service| {
            let service = service.clone();
            Box::pin(async move {
                service.pulls.settled().await;
                Ok(())
            })
        });
        hook!(hooks.on_recovered_delivery, |service| {
            let service = service.clone();
            Box::pin(async move {
                if service.channel.transport().supports(RUN_RECOVERY_CAPABILITY) && service.recover_runs().await.is_err() {
                    service.warn("gateway_run_recovery_failed");
                }
                Ok(())
            })
        });
        hook!(hooks.prepare_conversation, |service, id| Box::pin(service.clone().prepare_conversation(id)));
        hook!(hooks.can_steer_conversation, |service, id| {
            let service = service.clone();
            Box::pin(async move {
                let conversation = service.conversation(&id).await?;
                Ok(gateway_session_binding_allows_steering(&service.options.state_dir, &conversation).await)
            })
        });
        let runs = self.agent_bus_runs.clone();
        *hooks.on_agent_bus_stop_requested.borrow_mut() = Some(Rc::new(move |run_id| {
            runs.stop(run_id, false);
        }));
        hook!(hooks.on_message, |service, message| Box::pin(service.clone().on_message(message)));
        hook!(hooks.on_card_action, |service, event| {
            let input = CardActionInput {
                channel: service.core_channel(),
                bridge: Some(service.parts().bridge.clone()),
                runtime: service.runtime.clone(),
                state_dir: Some(service.options.state_dir.clone()),
                instance_name: Some(service.options.bot_id.clone()),
                create_run_card: Some(create_run_card()),
                event,
            };
            Box::pin(async move { handle_core_card_action(input).await.map(drop) })
        });
        hook!(hooks.on_error, |service, _error| service.warn("gateway_dispatch_failed"));
        hook!(hooks.has_title_reader, |service| service.parts().title_summary.has_reader());
        hook!(hooks.on_call, |service, method, raw, meta| Box::pin(service.clone().call(method, raw, meta)));
        *hooks.run_cron.borrow_mut() = Some(self.cron_executor());
        let queued = self.clone();
        transport.on_queue(move |id| queued.pull_queued(id));
        let boot = self.clone();
        transport.on_boot(move || Box::pin(boot.clone().on_boot()));
    }

    fn cron_executor(self: &Rc<Self>) -> CronExecutor {
        let options = &self.options;
        let execute = build_core_cron_executor(CronExecutorInput {
            channel: self.core_channel(),
            bridge: self.parts().bridge.clone(),
            runtime: self.runtime.clone(),
            state_dir: options.state_dir.clone(),
            instance_name: Some(options.bot_id.clone()),
            workspace_override: None,
            deliver_response: None,
            create_run_card: Some(create_run_card()),
            request_approval: Some(Rc::new(|input| Box::pin(request_core_approval(input)))),
        });
        let execute = with_group_schedule_runs(Rc::new(self.channel.transport().clone()), options.cron_store.clone(), execute);
        let channel = self.channel.clone();
        Rc::new(move |job, signal, lifecycle| {
            let (channel, execute) = (channel.clone(), execute.clone());
            Box::pin(async move {
                let chat_id = job.lark_chat_id.clone().unwrap_or_default();
                channel.in_conversation(&chat_id, async move { execute(job, signal, lifecycle).await }).await
            })
        })
    }

    async fn before_disconnect(self: Rc<Self>) -> Res {
        self.disconnecting.set(true);
        if let Some(catalog) = &self.codex_catalog {
            catalog.dispose();
        }
        self.pulls.clear_blocked();
        let parts = self.parts();
        let titles = {
            let service = self.clone();
            Promise::start(async move {
                service.parts().title_summary.shutdown().await;
                Ok(())
            })
        };
        parts.isolated_answers.shutdown();
        let runtime = &self.options.runtime;
        let is_ours = |key: &str| key.starts_with("lark:gw_");
        runtime.chat_queue.abort_pauses(is_ours);
        for (_, run) in runtime.active_runs.entries().into_iter().filter(|(key, _)| is_ours(key)) {
            run.abort_controller.abort();
        }
        for (_, runs) in runtime.concurrent_runs.entries().into_iter().filter(|(key, _)| is_ours(key)) {
            runs.iter().for_each(|run| run.abort_controller.abort());
        }
        for pending in runtime.pending_approvals.values() {
            if pending.async_question.is_some() && pending.conversation_key.as_deref().is_some_and(is_ours) {
                let abort = pending.abort_handler.borrow().clone();
                if let Some(abort) = abort {
                    abort();
                }
            }
        }
        parts.side_sessions.close().await;
        titles.await
    }

    async fn recover_runs(&self) -> Res {
        self.channel.transport().request("run.recover", obj! { "before": self.attached_at }).await.map(drop)
    }

    async fn on_boot(self: Rc<Self>) -> Res {
        let transport = self.channel.transport();
        if transport.supports(RUN_RECOVERY_CAPABILITY) {
            // An unavailable orphan sweep must not suppress independently durable
            // final answers/files that still need their delivery receipt.
            if let Err(error) = self.recover_runs().await {
                if error.message() == "gateway_stopped" {
                    return Err(error);
                }
                transport.throw_if_stopped()?;
                self.warn("gateway_run_recovery_failed");
            }
        }
        if !self.options.recover_deliveries || !delivery_ledger_enabled() {
            return Ok(());
        }
        let config = load_instance_config(&self.options.state_dir).await;
        // Configuration IO can overlap shutdown even when the sweep succeeded.
        // Do not claim obligations (and spend their retry budget) on a stopped worker.
        transport.throw_if_stopped()?;
        let result = redeliver_recovered_core_obligations(Redelivery {
            channel: self.core_channel(),
            state_dir: self.options.state_dir.clone(),
            runtime: self.runtime.clone(),
            instance_name: Some(self.options.bot_id.clone()),
            workspace_override: resolve_instance_workspace_path(&config).map(str::to_owned),
            locale: config.locale,
            in_conversation: {
                let channel = self.channel.clone();
                Rc::new(move |id, work| {
                    let channel = channel.clone();
                    Box::pin(async move { channel.in_conversation(&id, work).await })
                })
            },
            log: None,
        })
        .await;
        if result.failed > 0 {
            self.warn("gateway_delivery_recovery_failed");
        }
        Ok(())
    }

    async fn prepare_conversation(self: Rc<Self>, conversation_id: String) -> Res<Option<BoundConversation>> {
        let turn = self.channel.current_turn();
        let session = turn
            .as_ref()
            .filter(|turn| turn.conversation_id == conversation_id && turn.group_discussion.is_none())
            .and_then(|turn| turn.group_session.as_ref());
        let field = |value: &Value, key: &str| value.str_prop(key).map(str::to_owned);
        let target_id = session.and_then(|session| field(session, "sessionId")).unwrap_or_else(|| conversation_id.clone());
        if session.is_some_and(|session| session.str_prop("taskId").is_some())
            && let Some(binding) = turn.as_ref().and_then(|turn| turn.group_task_binding.borrow().clone())
        {
            // The task borrows the member's settings but never adopts that native
            // session or applies a pending native-session selection to the direct chat.
            return Ok(Some(BoundConversation {
                conversation_id: field(&binding, "id").unwrap_or_default(),
                workspace_path: session.and_then(|session| field(session, "workspacePath")).or_else(|| field(&binding, "workspacePath")),
            }));
        }
        let conversation = self.conversation(&target_id).await?;
        if self.channel.current_message_id().is_some() && self.should_defer() {
            return Err(receipt_deferred());
        }
        prepare_gateway_session_binding(&self.options.state_dir, &conversation).await?;
        let Some(session) = session.filter(|_| target_id != conversation_id) else { return Ok(None) };
        let workspace_path = field(session, "workspacePath")
            .or_else(|| conversation.prop("ticket").and_then(|ticket| field(ticket, "workspace")))
            .or_else(|| field(&conversation, "workspacePath"));
        Ok(Some(BoundConversation { conversation_id: target_id, workspace_path }))
    }

    async fn on_message(self: Rc<Self>, message: IncomingMessage) -> Res {
        self.parts().title_summary.preempt();
        let (chat_id, message_id) = (message.chat_id.clone(), message.message_id.clone());
        let mut runtime = self.runtime.clone();
        if let Some(transcribe) = self.runtime.transcribe_media.clone() {
            runtime = gateway_media_runtime(&runtime, &self.channel, &self.options.state_dir, &chat_id, &message_id, transcribe);
        }
        let bridge = self.parts().bridge.clone();
        // Only a Hub-dispatched run marker selects Agent Bus execution and observation.
        let agent_bus = message.agent_bus.clone().map(|dispatch| {
            let transport = self.channel.transport().clone();
            observe_agent_bus_run(ObserveInput {
                enqueue: Rc::new(move |method, params| transport.enqueue(method, params)),
                runs: self.agent_bus_runs.clone(),
                bot_id: self.options.bot_id.clone(),
                message_id: message_id.clone(),
                dispatch,
                runtime: runtime.clone(),
                bridge: bridge.clone(),
                on_warning: self.options.transport.on_warning.clone(),
            })
        });
        let workspace = self.session_workspace(&message).await?;
        let handled = self.handle_message(message, workspace, runtime, bridge, agent_bus.as_ref()).await;
        let result = match &handled {
            Err(error) if error.is(GATEWAY_SESSION_BINDING_ERROR) || error.is(GROUP_WORKSPACE_UNAVAILABLE_ERROR) => {
                self.channel.record_turn_outcome(obj! { "outcome": "failed" });
                let locale = resolve_core_locale(&self.options.state_dir).await;
                let text = if error.is(GATEWAY_SESSION_BINDING_ERROR) {
                    session_binding_user_message(error, locale)
                } else {
                    tb_delivery::errors::render_group_workspace_error(error, locale)
                };
                let notice = obj! {
                    "id": format!("msg_{}", hash::uuid()), "conversationId": chat_id, "replyTo": message_id,
                    "blocks": json!([{ "type": "text", "text": text }]), "version": 1, "status": "error",
                };
                self.channel.transport().request("publish", notice).await.map(drop)
            }
            handled => handled.clone(),
        };
        let deferred = handled.as_ref().is_err_and(|error| error.is(RECEIPT_DEFERRED_ERROR));
        if let Some(agent_bus) = agent_bus.filter(|_| !deferred) {
            // Like `finally`: a failure here replaces the first error.
            agent_bus.finish(handled.as_ref().err()).await?;
        }
        result
    }

    /// The folder a member's own session continues in, for a group input.
    async fn session_workspace(&self, message: &IncomingMessage) -> Res<Option<String>> {
        let turn = self.channel.current_turn();
        let session = turn.as_ref().filter(|_| message.group_discussion.is_none()).and_then(|turn| turn.group_session.as_ref());
        let Some(session) = session else { return Ok(None) };
        let session_id = session.str_prop("sessionId").unwrap_or_default();
        if message.group_task.is_none() && session_id == message.chat_id {
            return Ok(None);
        }
        let config = load_instance_config(&self.options.state_dir).await;
        if config.engine == Engine::Claude {
            return Ok(None);
        }
        let resumed = self.resumed_workspace(&build_core_conversation_key(session_id, None), &config).await?;
        let own = || message.workspace_override.clone().or_else(|| session.str_prop("workspacePath").map(str::to_owned));
        if let Some(folder) = resumed.or_else(own) {
            return Ok(Some(folder));
        }
        if message.group_task.is_none()
            && let Some(folder) = self.channel.conversation_workspace(session_id).await?
        {
            return Ok(Some(folder));
        }
        Ok(resolve_instance_workspace_path(&config).map(str::to_owned))
    }

    async fn handle_message(
        &self,
        message: IncomingMessage,
        workspace: Option<String>,
        runtime: ServiceRuntime,
        bridge: Bridge,
        agent_bus: Option<&ObservedAgentBusRun>,
    ) -> Res {
        if self.should_defer() {
            return Err(receipt_deferred());
        }
        // Commands such as /compact start in this folder without passing the message turn.
        // Stopping a task needs no folder.
        if !is_stop_command(&extract_core_message_body(message.content.as_deref().unwrap_or_default())) {
            let folders = self.channel.group_workspaces(&message.chat_id).await?;
            require_group_main_folder(&folders, workspace.as_deref().or(message.workspace_override.as_deref())).await?;
        }
        handle_core_message(MessageInput {
            channel: self.core_channel(),
            bridge: agent_bus.map_or(bridge, |run| run.bridge.clone()),
            runtime: agent_bus.map_or(runtime, |run| run.runtime.clone()),
            state_dir: self.options.state_dir.clone(),
            instance_name: Some(self.options.bot_id.clone()),
            message,
            require_mention_in_group: Some(self.options.require_mention_in_group),
            workspace_override: workspace.filter(|folder| !folder.is_empty()),
        })
        .await?;
        // Never infer success when a handled turn finishes without explicit terminal evidence.
        if !self.channel.has_recorded_turn_outcome() {
            self.channel.record_turn_outcome(obj! { "outcome": "incomplete" });
        }
        Ok(())
    }
}
