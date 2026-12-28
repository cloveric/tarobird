//! The engine's part of a turn: run card, prompt, the first call and what a
//! streamed answer can still save of a failed one. `repair` and `deliver` go
//! on from there.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use indexmap::IndexSet;
use tb_core_api::{AppDeliveryCache, AppDeliveryReceipt, ReplyContext, SplitRunCard, TurnInput, TurnResponse};
use tb_engine_api::errors::{NATIVE_INPUT_UNSENT, failed_turn_usage};
use tb_engine_api::{AdapterResponse, ApprovalDecision, ApprovalRequest, Engine};
use tb_engine_kit::env::Env;
use tb_js::string::{trim, trim_start};
use tb_js::{AbortSignal, JsError, Res, obj, path, time};
use tb_locale::host_t;
use tb_media::delivery_preflight::{CoreDeliveryPreflightInput, group_delivery_folders};
use tb_media::message_normalizer::BridgeChatType;
use tb_media::platform_policy::{AgentInstructionContext, AgentInstructionOptions};
use tb_protocol::teamwork::TeamworkQuestionPolicy;
use tb_state::file_workflow_store::FileWorkflowOutcome;
use tb_state::timeline_log::TimelineEventType;

use super::events::StreamCopy;
use super::goal::NativeGoal;
use super::prepare::Request;
use super::{Entry, Turn};
use crate::card_actions::ApprovalInput;
use crate::run_card::{AnswerScope, RunCard, RunCardInput, RunPhase};
use tb_cards::card_renderer::resolve_core_final_answer_text;
use tb_cards::scoped_run_presentation::{Foreground, ScopedRunContext, ScopedRunPresentation, create_scoped_run_presentation};
use tb_cards::teamwork_question::{AutonomousTurnRegistration, TeamworkAutonomousTurnContext, register_teamwork_autonomous_turn};
use tb_cards::turn_termination::{CoreTurnTermination, classify_core_turn_termination};
use tb_delivery::app_delivery::strip_already_delivered_app_artifacts;
use tb_delivery::delivery_followup::{core_delivery_followup_instruction, is_core_delivery_followup_request, preflight_core_response_delivery_directives};
use tb_delivery::redaction::redact_core_error_detail;
use tb_delivery::teamwork_background_answer::{TEAMWORK_BACKGROUND_ANSWER_ERROR, await_teamwork_background_answer};
use tb_media::agent_instructions_core::{lark_agent_instructions, lark_media_task_instruction, merge_turn_instructions};

/// How far the turn came: what its error paths go by.
pub(super) struct Progress {
    pub run_card: RefCell<Option<RunCard>>,
    /// Set once the engine's answer exists, repairs included.
    pub completed_engine_text: RefCell<Option<String>>,
    pub run_card_finished: Cell<bool>,
    pub obligation_id: RefCell<Option<String>>,
    pub obligation_requires_recovery: Cell<bool>,
    /// True once the FULL answer is visible to the user (card or markdown).
    /// Artifact obligations remain recoverable until every requested upload has
    /// a definite platform acknowledgement.
    pub answer_visible_to_user: Cell<bool>,
    pub goal: NativeGoal,
}

impl Progress {
    fn new(goal: NativeGoal) -> Self {
        Self {
            run_card: RefCell::default(),
            completed_engine_text: RefCell::default(),
            run_card_finished: Cell::new(false),
            obligation_id: RefCell::default(),
            obligation_requires_recovery: Cell::new(false),
            answer_visible_to_user: Cell::new(false),
            goal,
        }
    }

    pub(super) fn run_card(&self) -> Option<RunCard> {
        self.run_card.borrow().clone()
    }
    pub(super) fn completed_engine_text(&self) -> Option<String> {
        self.completed_engine_text.borrow().clone()
    }
}

/// The run card of this turn, for the work of its sub-agents.
struct ForegroundCard(RunCard);

impl Foreground for ForegroundCard {
    fn apply(&self, event: tb_engine_api::EngineStreamEvent) -> tb_js::promise::LocalFuture<'static, Res> {
        Box::pin(self.0.apply(event))
    }
    fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
}

/// What the engine calls of one turn share. The engine keeps the callbacks for
/// background work, which can report hours later.
pub(super) struct EngineTurn {
    pub turn: Rc<Turn>,
    pub progress: Rc<Progress>,
    pub request: Request,
    pub run_card: Option<RunCard>,
    pub foreground: Option<Rc<dyn Foreground>>,
    pub workspace_override: Option<String>,
    pub scoped_runs: ScopedRunPresentation,
    /// The first call only.
    pub stream: StreamCopy,
    /// Keep confirmed side effects outside an engine result: an engine can fail
    /// after publishing, and repair attempts share the same user turn. Every
    /// receipt is listed once, in order.
    pub app_deliveries: RefCell<Vec<AppDeliveryReceipt>>,
    /// The native tool can publish before the engine returns. Keep those
    /// receipts across repair attempts, but never reuse a draft on replay.
    pub confirmed_files: RefCell<Option<IndexSet<String>>>,
}

/// An engine answer on its way to the user.
pub(super) struct Answer {
    pub response: AdapterResponse,
    /// The engine failed after it had streamed this answer.
    pub recovered_error: Option<JsError>,
    pub delivery_preflight_failed: bool,
}

/// Clears what belongs to one engine call when it ends in any way.
struct Attempt {
    progress: Rc<Progress>,
    number: u32,
    _autonomous: Option<AutonomousTurnRegistration>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.progress.goal.end_attempt(self.number);
    }
}

/// Shows the run as working again when a request is answered in any way.
struct WorkingAgain(Option<RunCard>);

impl Drop for WorkingAgain {
    fn drop(&mut self) {
        if let Some(run_card) = &self.0 {
            run_card.set_phase(RunPhase::Working);
        }
    }
}

pub(super) fn split_run_card(run_card: &RunCard) -> SplitRunCard {
    let run_card = run_card.clone();
    Rc::new(move |anchor| {
        let run_card = run_card.clone();
        Box::pin(async move { run_card.split_continuation(anchor).await })
    })
}

impl Turn {
    /// From the received message to the delivered answer or its failure.
    pub(super) async fn answer(self: Rc<Self>) -> Res<bool> {
        let Some(request) = self.prepare().await? else { return Ok(true) };
        self.input.defer_new_input(&self.normalized).await?;
        if !self.within_budget().await? {
            return Ok(true);
        }
        let progress = Rc::new(Progress::new(NativeGoal::new(self.cfg.engine, &self.normalized)));
        // `runAuthorizedCoreTurnWithReactions` salvages a completed answer; what
        // it cannot save goes to the outer handler.
        let result = match self.clone().run_engine(request, &progress).await {
            Err(error) => self.salvage(&progress, error).await,
            finished => finished,
        };
        match result {
            Err(error) => self.failed(&progress, error).await,
            finished => finished,
        }
    }

    async fn run_engine(self: Rc<Self>, request: Request, progress: &Rc<Progress>) -> Res<bool> {
        self.signal.throw_if_aborted()?;
        let run_card = self.create_run_card().await?;
        progress.run_card.replace(run_card.clone());
        // Record whether a live run card exists so the stop handlers can skip the
        // redundant "已停止。" text — the card itself updates in place to "已中断".
        // Guarded on ownership: when this turn is ATTACHED to a /goal pursuit the
        // slot (and its hasRunCard flag) belongs to the goal's card, not ours.
        let active = self.input.runtime.active_runs.get(&self.normalized.conversation_key);
        if let Some(active) = active.filter(|active| active.abort_controller.signal().same(&self.signal)) {
            active.has_run_card.set(run_card.is_some());
            if let Some(card) = &run_card {
                crate::run_card::bind_goal_stop(&active, card);
            }
            active.split_run_card.replace(run_card.as_ref().map(split_run_card));
            active.mark_steer.replace(run_card.clone().map(|run_card| -> tb_core_api::MarkSteer {
                Rc::new(move |input| {
                    let run_card = run_card.clone();
                    Box::pin(async move { run_card.mark_steer(input).await })
                })
            }));
        }
        let workspace_override = self.workspace.resolve().await?;
        let scoped_runs = create_scoped_run_presentation(ScopedRunContext {
            channel: self.input.channel.clone(),
            chat_id: self.normalized.chat_id.clone(),
            conversation_key: self.normalized.conversation_key.clone(),
            reply_to: Some(self.normalized.message_id.clone()),
            reply_in_thread: self.normalized.in_thread(),
            locale: self.locale,
        });
        let stream = StreamCopy::new(&self.normalized, is_core_delivery_followup_request(&self.command_text));
        let engine_turn = Rc::new(EngineTurn {
            foreground: run_card.clone().map(|run_card| Rc::new(ForegroundCard(run_card)) as Rc<dyn Foreground>),
            turn: self,
            progress: progress.clone(),
            request,
            run_card,
            workspace_override,
            scoped_runs,
            stream,
            app_deliveries: RefCell::default(),
            confirmed_files: RefCell::default(),
        });
        engine_turn.pause_unwatched_goal().await?;
        engine_turn.answer().await
    }

    async fn create_run_card(&self) -> Res<Option<RunCard>> {
        let (input, normalized) = (&self.input, &self.normalized);
        // If a "queued" card was already shown for this conversation, take it over
        // as the run card so it transitions in place instead of being orphaned.
        let queued = input.runtime.queue_cards.take(&normalized.message_id);
        let create = self.hooks.create_run_card();
        create(RunCardInput {
            channel: input.channel.clone(),
            chat_id: normalized.chat_id.clone(),
            conversation_key: normalized.conversation_key.clone(),
            group: normalized.bridge_chat_type == BridgeChatType::Group,
            group_discussion: normalized.group_discussion.is_some(),
            teamwork_input: self.teamwork_input,
            reply_to: Some(normalized.message_id.clone()),
            reply_in_thread: normalized.in_thread(),
            locale: self.locale,
            existing_card: queued,
            goal_objective: normalized.goal_objective.clone().filter(|objective| self.cfg.engine != Engine::Claude && !objective.is_empty()),
            element_stream: self.cfg.element_stream != Some(false),
            abort_signal: Some(self.signal.clone()),
            settled_by_delivery_ack: !normalized.message_id.is_empty(),
        })
        .await
    }
}

impl EngineTurn {
    pub(super) fn begin_answer_attempt(&self) {
        if let Some(run_card) = &self.run_card {
            run_card.begin_answer_attempt();
        }
    }

    pub(super) fn has_app_deliveries(&self) -> bool {
        !self.app_deliveries.borrow().is_empty()
    }

    fn on_app_delivery(&self, receipt: AppDeliveryReceipt) {
        let mut deliveries = self.app_deliveries.borrow_mut();
        if deliveries.contains(&receipt) {
            return;
        }
        if let Some(files) = &mut *self.confirmed_files.borrow_mut() {
            files.insert(receipt.message_id.clone());
        }
        deliveries.push(receipt);
    }

    pub(super) async fn clean_app_delivery_text(&self, text: &str) -> String {
        let deliveries = self.app_deliveries.borrow().clone();
        let cleaned = strip_already_delivered_app_artifacts(text, &deliveries, &[]).await;
        if cleaned.is_empty() && self.has_app_deliveries() { host_t!(self.turn.locale, "附件已发送。") } else { cleaned }
    }

    /// `resolveFinalText`
    pub(super) async fn resolve_final_text(&self, response: &AdapterResponse) -> Res<String> {
        let scope = response.segment.then_some(AnswerScope::Segment);
        match &self.run_card {
            Some(run_card) => {
                run_card.settle_pending_splits().await?;
                Ok(self.clean_app_delivery_text(&run_card.resolve_final_text(&response.text, scope)).await)
            }
            None => Ok(self.clean_app_delivery_text(&response.text).await),
        }
    }

    async fn answer(self: &Rc<Self>) -> Res<bool> {
        let (input, normalized) = (&self.turn.input, &self.turn.normalized);
        let workspace_override = self.workspace_override.clone();
        let folders = input.channel.group_workspaces(&normalized.chat_id).await;
        let preflight = CoreDeliveryPreflightInput {
            state_dir: Some(input.state_dir.clone()),
            request_output_dir: Some(self.request.output_dir.clone()),
            group_workspaces: group_delivery_folders(Some(folders), workspace_override.as_deref()),
            workspace_override,
            explicit_allowed_roots: Vec::new(),
        };
        let turn_input = self.bridge_turn_input();
        self.begin_answer_attempt();
        self.turn.workflow.outcome.set(FileWorkflowOutcome::Failed);
        let mut answer = match self.run_bridge_turn(self.first_turn_input(&turn_input)).await {
            Ok(response) => Answer { response, recovered_error: None, delivery_preflight_failed: false },
            Err(error) => self.recover_streamed_answer(error, &preflight).await?,
        };
        self.stream.close();
        answer.response.text = self.resolve_final_text(&answer.response).await?;
        self.note_stale_answer(&answer.response.text).await;
        self.repair_delivery_followup(&mut answer, &turn_input, &preflight).await?;
        self.repair_rejected_artifacts(&mut answer, &turn_input, &preflight).await?;
        self.deliver(answer).await
    }

    /// Only this first turn is the owner's message as typed. The request text
    /// may already carry transcripts and the bridge adds a quoted message; the
    /// repair prompts are the Host's own. A Bot's message, an agent-bus prompt
    /// and a group-discussion turn were not typed by the owner of this
    /// conversation.
    fn first_turn_input(&self, turn_input: &TurnInput) -> TurnInput {
        let normalized = &self.turn.normalized;
        let mut input = turn_input.clone();
        if normalized.bot_source.is_some() || normalized.agent_bus.is_some() || normalized.group_discussion.is_some() {
            return input;
        }
        input.authored_text = Some(normalized.text.clone());
        let own_boundary = normalized.bridge_chat_type == BridgeChatType::Private && !normalized.history_input_merged;
        if own_boundary && !trim_start(&normalized.text).starts_with('/') && normalized.goal_objective.as_deref().is_none_or(str::is_empty) {
            input.history_input_message_id = Some(normalized.message_id.clone());
        }
        input
    }

    /// `bridgeTurnInput`
    fn bridge_turn_input(self: &Rc<Self>) -> TurnInput {
        let turn = &self.turn;
        let (context, normalized, cfg) = (&turn.input, &turn.normalized, &turn.cfg);
        let native_review = cfg.engine == Engine::Claude
            && normalized.native_review_admission
            && normalized.bot_source.is_none()
            && normalized.agent_bus.is_none()
            && normalized.group_discussion.is_none()
            && normalized.reply_context.is_none()
            && self.request.files.is_empty()
            && !trim_start(&normalized.text).starts_with('/');
        let instance = context.instance_name.clone().unwrap_or_else(|| path::basename(&context.state_dir).to_owned());
        let environment =
            [("TAROBOT_ACTIVE_TURN", "1".to_owned()), ("TAROBOT_ACTIVE_INSTANCE", instance), ("TAROBOT_ACTIVE_STATE_DIR", context.state_dir.clone())];
        let media_instruction = lark_media_task_instruction(&self.request.text, &Env::current());
        // One native batch message can contain several distinct file versions.
        let deliveries = self.clone();
        let approvals = self.clone();
        TurnInput {
            chat_id: normalized.bridge_access_chat_id,
            user_id: normalized.bridge_user_id,
            chat_type: normalized.bridge_chat_type.as_str().to_owned(),
            locale: Some(turn.locale),
            text: self.request.text.clone(),
            reply_context: normalized.reply_context.as_ref().map(|reply| ReplyContext { message_id: reply.message_id.clone(), text: reply.text.clone() }),
            conversation_key: Some(normalized.conversation_key.clone()),
            native_review_admission: native_review,
            native_input: normalized.native_input.clone().filter(|_| native_review),
            files: self.request.files.clone(),
            request_output_dir: Some(self.request.output_dir.clone()),
            workspace_override: self.workspace_override.clone(),
            allow_pre_engine_defer: true,
            engine_override: normalized.engine_override.clone(),
            on_app_delivery: Some(Rc::new(move |receipt| deliveries.on_app_delivery(receipt))),
            app_delivery_reply_to: Some(normalized.message_id.clone()),
            app_delivery_cache: Some(AppDeliveryCache::default()),
            abort_signal: Some(turn.signal.clone()),
            disable_runtime_timeout: cfg.disable_runtime_timeout == Some(true),
            on_approval_request: Some(Rc::new(move |request| {
                let this = approvals.clone();
                Box::pin(async move { this.request_approval(request).await })
            })),
            on_engine_event: Some(self.initial_event_sink()),
            on_turn_lock_wait: Some(self.on_turn_lock_wait()),
            on_turn_lock_acquired: Some(self.on_turn_lock_acquired()),
            turn_pool_wait_notify_after_ms: Some(10_000),
            on_turn_pool_wait: Some(self.on_turn_pool_wait()),
            instructions: Some(lark_agent_instructions(&AgentInstructionOptions {
                engine: Some(cfg.engine),
                claude_chrome: Some(cfg.claude_chrome),
                timezone: Some(cfg.timezone.clone()),
                // A Hub-stamped group schedule firing follows the scheduled-run rules.
                context: Some(if normalized.group_schedule.is_some() { AgentInstructionContext::Cron } else { AgentInstructionContext::Chat }),
            })),
            turn_instructions: merge_turn_instructions([core_delivery_followup_instruction(&turn.command_text), media_instruction.as_deref()]),
            extra_env: Some(environment.map(|(name, value)| (name.to_owned(), value)).to_vec()),
            ..TurnInput::default()
        }
    }

    async fn request_approval(self: Rc<Self>, request: ApprovalRequest) -> Res<ApprovalDecision> {
        let turn = &self.turn;
        let normalized = &turn.normalized;
        let question = request.tool_name == "AskUserQuestion";
        if let Some(run_card) = &self.run_card {
            run_card.set_phase(if question { RunPhase::WaitingAnswer } else { RunPhase::WaitingApproval });
        }
        let _working = WorkingAgain(self.run_card.clone());
        let answer_receipt: Rc<RefCell<Option<String>>> = Rc::default();
        let receipt = answer_receipt.clone();
        let request_signal = request.abort_signal.clone();
        let ask = turn.hooks.request_approval();
        let decision = ask(ApprovalInput {
            channel: turn.input.channel.clone(),
            runtime: turn.input.runtime.clone(),
            chat_id: normalized.chat_id.clone(),
            conversation_key: Some(normalized.conversation_key.clone()),
            group: Some(normalized.bridge_chat_type == BridgeChatType::Group),
            requester_user_id: Some(normalized.bridge_user_id),
            reply_to: Some(normalized.message_id.clone()),
            reply_in_thread: normalized.in_thread(),
            locale: Some(turn.locale),
            request,
            async_question: None,
            on_presented: None,
            on_submitted: Some(Rc::new(move |receipt_id| {
                if let Some(receipt_id) = receipt_id.filter(|id| !id.is_empty()) {
                    receipt.replace(Some(receipt_id.to_owned()));
                }
            })),
            abort_signal: Some(AbortSignal::any([Some(turn.signal.clone()), request_signal.clone()].into_iter().flatten())),
        })
        .await?;
        if question && !turn.signal.is_aborted() && !request_signal.is_some_and(|signal| signal.is_aborted()) {
            let receipt_id = answer_receipt.take();
            if turn.teamwork_input && receipt_id.is_some() {
                self.confirmed_files.replace(Some(IndexSet::new()));
            }
            if let Some(run_card) = &self.run_card {
                let anchor = receipt_id.map(|id| tb_core_api::ContinuationAnchor { after_action_id: Some(id), ..Default::default() });
                run_card.split_continuation(anchor).await?;
            }
        }
        Ok(decision)
    }

    /// `runBridgeTurn`: one engine call with what belongs to it alone.
    pub(super) async fn run_bridge_turn(self: &Rc<Self>, mut input: TurnInput) -> Res<AdapterResponse> {
        let turn = &self.turn;
        let (normalized, claude) = (&turn.normalized, turn.cfg.engine == Engine::Claude);
        let number = self.progress.goal.begin_attempt();
        let directive = normalized.teamwork_turn.as_ref().filter(|_| normalized.bot_source.is_none());
        let autonomous = directive.map(|directive| {
            let text = |key: &str| directive.get(key).and_then(|value| value.as_str()).map(str::to_owned);
            let context = TeamworkAutonomousTurnContext {
                run_id: text("runId").unwrap_or_default(),
                node_id: text("nodeId").unwrap_or_default(),
                policy: TeamworkQuestionPolicy::AutoResolve,
                goal: text("goal"),
                upstream_summary: None,
                node_label: None,
                started_at: time::now_ms(),
            };
            register_teamwork_autonomous_turn(&normalized.conversation_key, &normalized.message_id, context)
        });
        let waits_for_background = claude && (autonomous.is_some() || normalized.teamwork_background);
        let _attempt = Attempt { progress: self.progress.clone(), number, _autonomous: autonomous };
        if claude {
            let this = self.clone();
            input.on_native_goal = Some(Rc::new(move |update| this.on_native_goal(number, &update)));
        } else if turn.cfg.engine == Engine::Opencode && (normalized.goal_objective.is_some() || normalized.text == "/goal resume") {
            let this = self.clone();
            input.on_live_goal = Some(Rc::new(move |objective, control| {
                if this.turn.signal.is_aborted() || !this.is_current_turn() {
                    return;
                }
                this.turn.run.live_goal.replace(Some(control));
                // Set already carries the user-facing objective. A resume
                // learns it from OpenCode, never from the command text.
                if this.turn.normalized.goal_objective.is_none()
                    && let Some(card) = &this.run_card
                {
                    card.set_goal_objective(objective);
                }
            }));
        }
        let bridge = turn.input.bridge.clone();
        let response: TurnResponse = if waits_for_background {
            await_teamwork_background_answer(input, |input| async move { bridge.handle_authorized_message(input).await }, || self.begin_answer_attempt())
                .await?
        } else {
            bridge.handle_authorized_message(input).await?
        };
        if let Some(controller) = &normalized.teamwork_controller {
            controller.signal().throw_if_aborted()?;
        }
        if claude {
            self.progress.goal.answered(response.response.native_goal.clone());
        }
        Ok(response.response)
    }

    /// Some engines can stream a complete answer (including delivery tags) and
    /// then fail before their terminal result event. Recover that answer only
    /// when every referenced artifact passes preflight. Delivery-followup turns
    /// keep answer text off the live card, so the private stream snapshot is the
    /// canonical recovery source for both paths.
    async fn recover_streamed_answer(&self, error: JsError, preflight_input: &CoreDeliveryPreflightInput) -> Res<Answer> {
        if error.is(NATIVE_INPUT_UNSENT) || error.is(TEAMWORK_BACKGROUND_ANSWER_ERROR) {
            return Err(error);
        }
        if classify_core_turn_termination(&error, Some(&self.turn.signal)) != CoreTurnTermination::Error {
            return Err(error);
        }
        let streamed = self.stream.with_state(|state| resolve_core_final_answer_text(state, "", 0)).unwrap_or_default();
        let candidate = self.clean_app_delivery_text(trim(&streamed)).await;
        let preflight = match candidate.is_empty() {
            true => None,
            false => Some(preflight_core_response_delivery_directives(&candidate, preflight_input).await),
        };
        let artifacts = preflight.as_ref().map_or(0, |preflight| preflight.artifact_count);
        let names_artifacts = preflight.as_ref().is_some_and(|preflight| preflight.saw_directive) && artifacts > 0;
        if (!self.has_app_deliveries() && !names_artifacts) || preflight.is_some_and(|preflight| !preflight.issues.is_empty()) {
            return Err(error);
        }
        // Recorded with the recovered answer, like a completed turn's usage.
        let response = AdapterResponse { text: candidate, usage: failed_turn_usage(&error), ..AdapterResponse::default() };
        let detail = if self.stream.followup_guard() { "delivery_followup_partial_recovered" } else { "streamed_artifact_partial_recovered" };
        let entry = Entry::outcome("recovered").detail(detail).metadata(obj! {
            "artifactCount": artifacts + self.app_deliveries.borrow().len(), "engineError": redact_core_error_detail(&error)
        });
        self.turn.timeline(TimelineEventType::EngineEvent, entry).await;
        Ok(Answer { response, recovered_error: Some(error), delivery_preflight_failed: false })
    }
}
