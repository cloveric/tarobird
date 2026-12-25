//! `src/core/cron.ts`: runs scheduled jobs in their conversation.
//!
//! The channel is always the App, whose cards hold an answer of any length:
//! continuation cards and overflow documents are gone, and so are the checks
//! that a job of the App (`gw_…`) runs on it.
use std::rc::Rc;

use tb_config::instance_config::{InstanceConfig, load_instance_config, resolve_instance_workspace_path};
use tb_core_api::{
    AccessDecision, AccessInput, ActiveRun, Bridge, Card, Channel, RunController, SendInput, SendOptions, ServiceRuntime, TurnInput, TurnResponse,
};
use tb_engine_api::{ApprovalHandler, EngineStreamEvent, EventSink, Locale};
use tb_engine_kit::Env;
use tb_js::promise::LocalFuture;
use tb_js::string::{head16, join_present, len16, trim, trim_end};
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, Value, bail, fs, obj, path, re, time};
use tb_locale::background_task_header::render_background_task_header;
use tb_locale::{host_t, normalize_locale};
use tb_media::artifact_paths::{ArtifactKind, workspace_artifact_root};
use tb_media::cron_session::create_fresh_cron_session_id;
use tb_media::message_normalizer::{core_access_chat_id_from_conversation_key, stable_core_numeric_id};
use tb_media::platform_policy::{AgentInstructionContext, AgentInstructionOptions};
use tb_runtime::bridge_turn::{ExhaustedBudget, check_budget_availability, record_bridge_turn_usage, record_failed_turn_usage};
use tb_runtime::conversation_resume::{CLAUDE_TURN_WORKSPACE_UNAVAILABLE, apply_conversation_resume_scope, resolve_conversation_turn_workspace};
use tb_runtime::cron_scheduler::{CronExecutionOutcome, CronExecutor, StartCronRun};
use tb_runtime::timeline_events::{TIMELINE_EVENT, append_timeline_event_best_effort};
use tb_state::cron_errors::cron_access_denied_error;
use tb_state::cron_store::{CronChannel, CronDeliveryMode, CronJobRecord, CronSessionMode};
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};

use crate::card_actions::{ApprovalInput, RequestApproval, request_core_approval};
use crate::run_card::{CreateRunCard, FinishOptions, ForegroundCard, RunCard, RunCardInput, RunPhase, create_run_card_controller};
use tb_bus::bus::{claim_core_run_slot, is_core_run_active};
use tb_cards::background_task_notice::{background_task_body, background_task_context, background_task_reply_to};
use tb_cards::card_renderer::{clean_card_text, render_core_reminder_card};
use tb_cards::scoped_run_presentation::{
    Foreground, ScopedRunContext, ScopedRunOptions, ScopedRunPresentation, create_scoped_run_presentation, finish_scoped_run_presentation,
};
use tb_delivery::background_task_delivery::deliver_background_task_response;
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};
use tb_delivery::delivery::{CronMutations, DeliverResponse, DeliveryResult, deliver_core_response, has_core_post_turn_delivery, send_core_markdown};
use tb_delivery::engine_question::{EngineQuestion, deliver_engine_question};
use tb_delivery::errors::{ErrorPhase, render_core_user_facing_error};
use tb_media::agent_instructions_core::{lark_agent_instructions, lark_media_task_instruction};

const CRON_TEXT_LIMIT: usize = 3500;
const CRON_FAILURE_PROMPT_LIMIT: usize = 700;

pub type DeliverCoreResponse = Rc<dyn Fn(DeliverResponse) -> LocalFuture<'static, Res<DeliveryResult>>>;

/// Input of `buildCoreCronExecutor`. The optional parts are injected where
/// tests replace them.
#[derive(Clone)]
pub struct CronExecutorInput {
    pub channel: Channel,
    pub bridge: Bridge,
    pub runtime: ServiceRuntime,
    pub state_dir: String,
    pub instance_name: Option<String>,
    pub workspace_override: Option<String>,
    /// `None`: the answer is sent as text only.
    pub deliver_response: Option<DeliverCoreResponse>,
    /// The card an AI task renders its result into; `None`: no card.
    pub create_run_card: Option<CreateRunCard>,
    pub request_approval: Option<RequestApproval>,
}

impl CronExecutorInput {
    /// As the App service sets it up.
    pub fn new(channel: Channel, bridge: Bridge, runtime: ServiceRuntime, state_dir: impl Into<String>) -> Self {
        Self {
            channel,
            bridge,
            runtime,
            state_dir: state_dir.into(),
            instance_name: None,
            workspace_override: None,
            deliver_response: Some(Rc::new(|input| Box::pin(deliver_core_response(input)))),
            create_run_card: Some(Rc::new(|input| Box::pin(create_run_card_controller(input)))),
            request_approval: Some(Rc::new(|input| Box::pin(request_core_approval(input)))),
        }
    }
}

pub fn build_core_cron_executor(input: CronExecutorInput) -> CronExecutor {
    let input = Rc::new(input);
    Rc::new(move |job, abort_signal, lifecycle| {
        let start = lifecycle.map(|lifecycle| (lifecycle.defer_timeout_until_started)());
        Box::pin(execute(input.clone(), job, abort_signal, start))
    })
}

/// Admits the run at the scheduler, whose time limit begins now.
async fn admit(start: Option<&StartCronRun>) -> Res {
    match start {
        Some(start) => start().await,
        None => Ok(()),
    }
}

async fn execute(
    input: Rc<CronExecutorInput>,
    job: CronJobRecord,
    abort_signal: Option<AbortSignal>,
    start: Option<StartCronRun>,
) -> Res<Option<CronExecutionOutcome>> {
    tb_js::abort::check(abort_signal.as_ref())?;
    if job.channel != CronChannel::Lark {
        bail!("cannot execute non-Lark cron job {} on Lark service", job.id);
    }
    let Some(chat_id) = job.lark_chat_id.clone().filter(|id| !id.is_empty()) else {
        bail!("Lark cron job {} is missing larkChatId", job.id);
    };
    let conversation_key = job.conversation_key.clone().unwrap_or_else(|| format!("lark:{chat_id}"));
    let locale = normalize_locale(job.locale.as_deref(), Locale::Zh);
    let turn = CronTurn {
        access_chat_id: core_access_chat_id_from_conversation_key(&conversation_key),
        reply: reply_options(&job),
        group: job.chat_type == "group",
        input: input.clone(),
        chat_id,
        conversation_key,
        locale,
        job,
    };
    let decision = turn.input.bridge.check_access(AccessInput {
        chat_id: turn.access_chat_id,
        conversation_chat_id: Some(stable_core_numeric_id(&turn.conversation_key)),
        user_id: turn.job.user_id,
        chat_type: turn.chat_type().to_owned(),
        message_thread_id: None,
        conversation_key: Some(turn.conversation_key.clone()),
        locale: Some(locale),
    });
    if let AccessDecision::Reply { text, .. } | AccessDecision::Deny { text, .. } = decision.await? {
        let reason = text.filter(|text| !text.is_empty()).map(|text| format!("cron access denied: {text}"));
        return Err(cron_access_denied_error(reason.as_deref()));
    }
    if turn.job.delivery_mode == CronDeliveryMode::Notify {
        admit(start.as_ref()).await?;
        tb_js::abort::check(abort_signal.as_ref())?;
        return turn.remind().await.map(Some);
    }
    // Scheduled AI turns share the same conversation queue as chat messages.
    // This prevents cron from racing a user turn before the bridge session bind is
    // visible, and makes the run card's Stop button target the cron controller.
    let conversation_key = turn.conversation_key.clone();
    let outcome = input.runtime.chat_queue.enqueue(&conversation_key, move || Rc::new(turn).run(abort_signal, start), Default::default());
    outcome.await
}

/// One run of a job.
struct CronTurn {
    input: Rc<CronExecutorInput>,
    job: CronJobRecord,
    chat_id: String,
    conversation_key: String,
    access_chat_id: i64,
    group: bool,
    locale: Locale,
    reply: SendOptions,
}

/// What a run has set up when the engine starts.
#[derive(Clone)]
struct Started {
    controller: RunController,
    run_card: Option<RunCard>,
    scoped_runs: Rc<ScopedRunPresentation>,
    request_output_dir: String,
    workspace_override: Option<String>,
}

impl CronTurn {
    fn chat_type(&self) -> &'static str {
        if self.group { "group" } else { "private" }
    }

    /// Each fire sends its own card, so it is still a separate push (never
    /// batched). Falls back to the plain "⏰ 提醒" text if the card can't be
    /// sent, so a reminder is never silently dropped.
    async fn remind(&self) -> Res<CronExecutionOutcome> {
        if self.job.mute {
            return Ok(CronExecutionOutcome::ReminderMuted);
        }
        let body = reminder_body(&self.job.prompt);
        let card = CardWithFallback {
            channel: &self.input.channel,
            chat_id: &self.chat_id,
            card: Card::from(render_core_reminder_card(&body, self.locale)),
            fallback_text: &render_notification(&body, self.locale),
            options: self.reply.clone(),
            locale: self.locale,
        };
        send_core_card_with_fallback(card).await?;
        Ok(CronExecutionOutcome::ReminderSent)
    }

    async fn run(self: Rc<Self>, abort_signal: Option<AbortSignal>, start: Option<StartCronRun>) -> Res<CronExecutionOutcome> {
        let controller = RunController::from(AbortController::new());
        let _forward_abort = abort_signal.as_ref().map(|signal| {
            if signal.is_aborted() {
                controller.abort();
            }
            let controller = controller.clone();
            signal.on_abort(move |_| controller.abort())
        });
        // Claim the conversation's active run slot — or ATTACH to a live /goal
        // pursuit instead of aborting it (a scheduled firing used to kill the
        // pursuit exactly like an ordinary message did; a pursued goal must
        // survive cron traffic and only /stop or /goal clear may end it). See
        // `claim_core_run_slot` for the stop routing. The slot is given back when
        // this returns: it detaches from a pursuit when attached, and frees the
        // slot only while this cron turn still owns it.
        let run = Rc::new(ActiveRun { abort_controller: controller.clone(), started_at: Some(time::now_ms()).into(), ..Default::default() });
        let _slot = claim_core_run_slot(&self.input.runtime, &self.conversation_key, run, false);

        controller.signal().throw_if_aborted()?;
        admit(start.as_ref()).await?;
        controller.signal().throw_if_aborted()?;
        // A pending App session selection and its workspace belong to this
        // queued conversation, just as they do for ordinary message turns.
        self.input.channel.prepare_conversation(&self.chat_id).await?;
        let state_dir = &self.input.state_dir;
        let request_output_dir = path::join(&[&workspace_artifact_root(state_dir, ArtifactKind::Output), &format!("cron-{}", self.job.id)]);
        fs::mkdir_all(&request_output_dir, None).await?;
        let mut config = load_instance_config(state_dir).await;
        apply_conversation_resume_scope(state_dir, &self.conversation_key, &mut config).await?;
        if let Some(exhausted) = check_budget_availability(state_dir, config.budget_usd, self.locale).await? {
            return self.report_exhausted_budget(exhausted).await;
        }
        // Render the AI task's result into a run card (same UX as a chat reply):
        // open the card, run the turn, then finish it with the answer.
        let run_card = match self.input.create_run_card.as_ref().filter(|_| !self.job.mute) {
            Some(create) => create(self.run_card_input(&config, controller.signal())).await?,
            None => None,
        };
        let active = self.input.runtime.active_runs.get(&self.conversation_key);
        if let Some(active) = active.filter(|active| active.abort_controller.same(&controller)) {
            active.has_run_card.set(run_card.is_some());
        }
        let scoped_runs = Rc::new(create_scoped_run_presentation(ScopedRunContext {
            channel: self.input.channel.clone(),
            chat_id: self.chat_id.clone(),
            conversation_key: self.conversation_key.clone(),
            reply_to: self.reply.reply_to.clone(),
            reply_in_thread: self.reply.reply_in_thread,
            locale: self.locale,
        }));
        let mut started = Started { controller, run_card, scoped_runs, request_output_dir, workspace_override: None };
        let response = match self.ask_engine(&config, &mut started).await {
            Ok(response) => response,
            Err(error) => {
                self.report_failure(&config, &started, &error).await;
                return Err(error);
            }
        };
        started.scoped_runs.mark_foreground_ended();
        record_bridge_turn_usage(state_dir, response.response.usage.as_ref(), config.budget_usd).await?;
        if !self.job.mute {
            self.deliver(started, response.response.text).await?;
        }
        Ok(CronExecutionOutcome::Completed)
    }

    fn run_card_input(&self, config: &InstanceConfig, abort_signal: AbortSignal) -> RunCardInput {
        RunCardInput {
            channel: self.input.channel.clone(),
            chat_id: self.chat_id.clone(),
            conversation_key: self.conversation_key.clone(),
            group: self.group,
            group_discussion: false,
            teamwork_input: false,
            reply_to: self.reply.reply_to.clone(),
            reply_in_thread: self.reply.reply_in_thread,
            locale: self.locale,
            existing_card: None,
            goal_objective: None,
            element_stream: config.element_stream != Some(false),
            abort_signal: Some(abort_signal),
            settled_by_delivery_ack: false,
        }
    }

    async fn report_exhausted_budget(&self, exhausted: ExhaustedBudget) -> Res<CronExecutionOutcome> {
        let metadata = obj! {
            "cronJobId": self.job.id.clone(),
            "budgetUsd": exhausted.budget_usd,
            "totalCostUsd": exhausted.usage.totals.total_cost_usd,
        };
        let event = TimelineEvent {
            instance_name: self.input.instance_name.clone(),
            channel: Some(TimelineChannel::Lark),
            chat_id: Some(self.job.chat_id),
            conversation_key: Some(self.conversation_key.clone()),
            user_id: Some(self.job.user_id),
            detail: Some("budget exhausted".to_owned()),
            metadata: if let Value::Object(metadata) = metadata { Some(metadata) } else { None },
            ..TimelineEvent::new(TimelineEventType::BudgetBlocked)
        };
        append_timeline_event_best_effort(&self.input.state_dir, event, TIMELINE_EVENT).await;
        if !self.job.mute {
            send_core_markdown(&self.input.channel, &self.chat_id, &exhausted.message, self.reply.clone()).await?;
        }
        Ok(CronExecutionOutcome::BudgetExhausted)
    }

    async fn ask_engine(self: &Rc<Self>, config: &InstanceConfig, started: &mut Started) -> Res<TurnResponse> {
        let CronTurn { input, job, .. } = &**self;
        let conversation_workspace = || async { input.channel.conversation_workspace(&self.chat_id).await };
        let fresh_session = job.session_mode == CronSessionMode::NewPerRun;
        let chosen = input.workspace_override.clone();
        started.workspace_override = if fresh_session {
            let resumed = config.resume.as_ref().map(|resume| resume.workspace_path.clone());
            match chosen.or(resumed) {
                Some(workspace) => Some(workspace),
                None => conversation_workspace().await?.or_else(|| resolve_instance_workspace_path(config).map(str::to_owned)),
            }
        } else {
            resolve_conversation_turn_workspace(&input.state_dir, config, conversation_workspace, chosen.as_deref()).await?
        };
        let instructions = lark_agent_instructions(&AgentInstructionOptions {
            engine: Some(config.engine),
            claude_chrome: Some(config.claude_chrome),
            timezone: Some(config.timezone.clone()),
            context: Some(AgentInstructionContext::Cron),
        });
        let turn = TurnInput {
            chat_id: self.access_chat_id,
            user_id: job.user_id,
            chat_type: self.chat_type().to_owned(),
            text: job.prompt.clone(),
            conversation_key: Some(self.conversation_key.clone()),
            locale: Some(self.locale),
            request_output_dir: Some(started.request_output_dir.clone()),
            workspace_override: started.workspace_override.clone(),
            session_id_override: fresh_session.then(|| create_fresh_cron_session_id(&job.id)),
            abort_signal: Some(started.controller.signal()),
            disable_runtime_timeout: config.disable_runtime_timeout == Some(true),
            suppress_app_delivery: job.mute,
            app_delivery_reply_to: self.reply.reply_to.clone(),
            instructions: Some(instructions),
            turn_instructions: lark_media_task_instruction(&job.prompt, &Env::current()),
            on_engine_event: if job.mute { None } else { Some(self.event_sink(started)) },
            on_approval_request: input.request_approval.clone().map(|request| self.approval_handler(started, request)),
            ..TurnInput::default()
        };
        input.bridge.handle_authorized_message(turn).await
    }

    fn event_sink(self: &Rc<Self>, started: &Started) -> EventSink {
        let (turn, started) = (self.clone(), started.clone());
        let foreground = started.run_card.clone().map(ForegroundCard::shared);
        Rc::new(move |event| match &event {
            EngineStreamEvent::Scoped(_) | EngineStreamEvent::UserInputRequest { .. } | EngineStreamEvent::TaskNotification(_) => {
                Promise::start(turn.clone().present(started.clone(), foreground.clone(), event))
            }
            _ => started.run_card.as_ref().map_or_else(|| Promise::resolved(()), |card| card.apply(event)),
        })
    }

    /// Events with a message of their own.
    async fn present(self: Rc<Self>, started: Started, foreground: Option<Rc<dyn Foreground>>, event: EngineStreamEvent) -> Res {
        let CronTurn { input, reply, locale, .. } = &*self;
        let EngineStreamEvent::TaskNotification(notification) = &event else {
            if matches!(event, EngineStreamEvent::Scoped(_)) {
                return started.scoped_runs.apply(&event, ScopedRunOptions { foreground, foreground_inactive: false }).await.map(|_| ());
            }
            let (runtime, key, controller) = (input.runtime.clone(), self.conversation_key.clone(), started.controller.clone());
            let question = EngineQuestion {
                bridge: input.bridge.clone(),
                channel: input.channel.clone(),
                runtime: input.runtime.clone(),
                chat_id: self.chat_id.clone(),
                conversation_key: self.conversation_key.clone(),
                group: Some(self.group),
                reply_to: reply.reply_to.clone(),
                reply_in_thread: reply.reply_in_thread,
                locale: *locale,
                is_current_turn: Rc::new(move || is_core_run_active(&runtime, &key, &controller)),
                abort_signal: Some(started.controller.signal()),
            };
            let delivered = deliver_engine_question(&event, question).await?;
            return match started.run_card.filter(|_| !delivered) {
                Some(card) => card.apply(event).await,
                None => Ok(()),
            };
        };
        let reply_to = background_task_reply_to(notification, reply.reply_to.as_deref());
        if notification.settles_current_turn == Some(true) || notification.suppress_user_delivery == Some(true) {
            finish_scoped_run_presentation(&input.channel, &self.conversation_key, reply_to.as_deref(), notification, true).await;
            return Ok(());
        }
        let text = [
            render_background_task_header(*locale, notification.status.as_deref()),
            background_task_context(notification.origin, *locale).unwrap_or_default(),
            background_task_body(notification, *locale),
        ];
        let text = join_present(text, "\n");
        let mut response = self.response(&started, text);
        response.reply_in_thread = reply_to.is_some() && reply.reply_in_thread;
        response.reply_to = reply_to;
        deliver_background_task_response(response, notification, *locale).await
    }

    fn response(&self, started: &Started, text: String) -> DeliverResponse {
        let input = &self.input;
        DeliverResponse {
            reply_to: self.reply.reply_to.clone(),
            reply_in_thread: self.reply.reply_in_thread,
            request_output_dir: Some(started.request_output_dir.clone()),
            workspace_override: started.workspace_override.clone(),
            conversation_key: Some(self.conversation_key.clone()),
            group: Some(self.group),
            bridge_chat_id: Some(self.job.chat_id),
            bridge_user_id: Some(self.job.user_id),
            lark_thread_id: self.job.lark_thread_id.clone(),
            lark_message_id: self.job.lark_message_id.clone(),
            ..DeliverResponse::new(input.channel.clone(), input.runtime.clone(), &self.chat_id, text, &input.state_dir)
        }
    }

    fn approval_handler(self: &Rc<Self>, started: &Started, request_approval: RequestApproval) -> ApprovalHandler {
        let (turn, signal, run_card) = (self.clone(), started.controller.signal(), started.run_card.clone());
        Rc::new(move |request| {
            let input = ApprovalInput {
                channel: turn.input.channel.clone(),
                runtime: turn.input.runtime.clone(),
                chat_id: turn.chat_id.clone(),
                conversation_key: Some(turn.conversation_key.clone()),
                group: Some(turn.group),
                requester_user_id: Some(turn.job.user_id),
                reply_to: turn.reply.reply_to.clone(),
                reply_in_thread: turn.reply.reply_in_thread,
                locale: Some(turn.locale),
                abort_signal: Some(AbortSignal::any([signal.clone()].into_iter().chain(request.abort_signal.clone()))),
                async_question: None,
                on_presented: None,
                on_submitted: None,
                request,
            };
            let (run_card, request_approval) = (run_card.clone(), request_approval.clone());
            Box::pin(async move {
                if let Some(card) = &run_card {
                    card.set_phase(if input.request.tool_name == "AskUserQuestion" { RunPhase::WaitingAnswer } else { RunPhase::WaitingApproval });
                }
                let decision = request_approval(input).await;
                if let Some(card) = &run_card {
                    card.set_phase(RunPhase::Working);
                }
                decision
            })
        })
    }

    async fn report_failure(&self, config: &InstanceConfig, started: &Started, error: &JsError) {
        // Model calls made before the failure were billed.
        record_failed_turn_usage(&self.input.state_dir, error, config.budget_usd).await;
        let Some(card) = &started.run_card else { return };
        if started.controller.signal().is_aborted() {
            let _ = card.interrupt(None).await;
        } else if error.is(CLAUDE_TURN_WORKSPACE_UNAVAILABLE) {
            let _ = card.fail(&render_core_user_facing_error(error, ErrorPhase::Engine, self.locale)).await;
        } else {
            let _ = card.fail(&host_t!(self.locale, "定时任务执行失败。")).await;
        }
    }

    async fn deliver(&self, started: Started, text: String) -> Res {
        let final_text = if text.is_empty() { host_t!(self.locale, "（空回复）") } else { text.clone() };
        let card_text = started.run_card.as_ref().map(|card| clean_card_text(&card.resolve_final_text(&final_text, None), self.locale));
        let delivered = self.deliver_answer(&started, text, &final_text, card_text).await;
        if let (Err(_), Some(card)) = (&delivered, &started.run_card) {
            let _ = card.fail_delivery(&final_text, &host_t!(self.locale, "定时任务结果已生成，但交付未完成。")).await;
        }
        delivered
    }

    /// `card_text`: the answer as the run card shows it, if there is one.
    async fn deliver_answer(&self, started: &Started, text: String, final_text: &str, card_text: Option<String>) -> Res {
        let needs_visible_delivery_phase = has_core_post_turn_delivery(&text);
        let run_card = started.run_card.as_ref().zip(card_text);
        let shown_in_card = match &run_card {
            Some((card, answer)) if needs_visible_delivery_phase => card.begin_delivery(answer).await?.shown,
            Some((card, answer)) => card.finish(answer, FinishOptions::default()).await?.shown,
            None => false,
        };
        if let Some(deliver_response) = &self.input.deliver_response {
            let response = DeliverResponse { send_text: !shown_in_card, cron_mutations: CronMutations::Scheduled, ..self.response(started, text) };
            if !deliver_response(response).await?.ok {
                bail!("scheduled post-turn delivery remained unconfirmed");
            }
        } else if run_card.is_none() {
            send_core_markdown(&self.input.channel, &self.chat_id, final_text, self.reply.clone()).await?;
        }
        if let Some((card, answer)) = run_card.filter(|_| needs_visible_delivery_phase) {
            card.finish(&answer, FinishOptions::default()).await?;
        }
        Ok(())
    }
}

pub async fn send_core_cron_failure_notification(channel: &Channel, job: &CronJobRecord, detail: &str) -> Res {
    let Some(chat_id) = job.lark_chat_id.as_deref().filter(|id| !id.is_empty() && job.channel == CronChannel::Lark && !job.mute) else {
        return Ok(());
    };
    channel.send(chat_id, SendInput::Text(failure_message(job, detail)), reply_options(job)).await.map(|_| ())
}

fn failure_message(job: &CronJobRecord, detail: &str) -> String {
    let locale = normalize_locale(job.locale.as_deref(), Locale::Zh);
    let prompt = truncate(&job.prompt, CRON_FAILURE_PROMPT_LIMIT, if locale == Locale::En { "..." } else { "…" });
    let prefix = host_t!(locale, "⚠️ 定时任务执行失败\nID  {0}\n📝 {1}\n错误：", &job.id, prompt);
    let truncation_notice = host_t!(locale, "\n…（错误详情过长，已截断；完整详情见服务日志或 timeline。）");
    let detail = truncate(detail, CRON_TEXT_LIMIT.saturating_sub(len16(&prefix)), &truncation_notice);
    prefix + &detail
}

fn truncate(value: &str, limit: usize, truncation_notice: &str) -> String {
    let text = trim(value);
    if len16(text) <= limit {
        return text.to_owned();
    }
    let notice = len16(truncation_notice);
    if limit <= notice {
        return head16(truncation_notice, limit).to_owned();
    }
    format!("{}{truncation_notice}", trim_end(head16(text, limit - notice)))
}

fn strip_reminder_prefix(prompt: &str) -> String {
    let trimmed = trim(prompt);
    let stripped = re!(r"^(?:提醒我|提醒一下我|提醒一下|提醒)[\s:：,，。.]*", "u").replace(trimmed, "");
    let stripped = re!(r"^remind me(?:\s+to)?[\s:：,，.]*", "i").replace(&stripped, "");
    let stripped = trim(&stripped);
    if stripped.is_empty() { trimmed } else { stripped }.to_owned()
}

fn strip_leading_time_anchors(prompt: &str) -> String {
    let mut body = trim(prompt).to_owned();
    for _ in 0..3 {
        let stripped = re!(
            r"^(?:(?:大后天|明上午|明下午|明晚上|今天|明天|后天|今晚|今早|明早|明晚|早上|上午|中午|下午|晚上|凌晨)(?:的)?|(?:下下|本|这|下)?周[一二三四五六日天](?:的)?|\d{1,2}\s*月\s*\d{1,2}\s*[日号]?(?:的)?)[\s:：,，。.]*",
            "u"
        )
        .replace(&body, "");
        let stripped = re!(r"^(?:today|tomorrow|tonight|this\s+(?:morning|afternoon|evening)|next\s+\w+)(?:'s)?[\s:：,，.]*", "i").replace(&stripped, "");
        let stripped = trim(&stripped);
        if stripped == body || stripped.is_empty() {
            break;
        }
        body = stripped.to_owned();
    }
    body
}

/// The reminder text with the "提醒我…" prefix and leading time anchors
/// stripped, for the card and the plain text.
fn reminder_body(prompt: &str) -> String {
    strip_leading_time_anchors(&strip_reminder_prefix(prompt))
}

fn render_notification(body: &str, locale: Locale) -> String {
    let prefix = host_t!(locale, "⏰ 提醒\n");
    let truncation_notice = host_t!(locale, "\n…（提醒内容过长，已截断。）");
    let body = truncate(body, CRON_TEXT_LIMIT - len16(&prefix), &truncation_notice);
    prefix + &body
}

fn reply_options(job: &CronJobRecord) -> SendOptions {
    let filled = |id: &Option<String>| id.clone().filter(|id| !id.is_empty());
    match (filled(&job.lark_thread_id), filled(&job.lark_message_id)) {
        (Some(_), Some(message_id)) => SendOptions { reply_to: Some(message_id), reply_in_thread: true },
        _ => SendOptions::default(),
    }
}
