//! What every turn started from a card shares: its settings, its place in the
//! conversation, its run card, and how its approvals, questions and background
//! results reach the person.
use std::cell::RefCell;
use std::rc::Rc;

use tb_config::instance_config::{InstanceConfig, load_instance_config};
use tb_core_api::{ActiveRun, ApprovalInput, Bridge, Channel, RunController, SendInput, ServiceRuntime, SplitRunCard, TurnInput};
use tb_engine_api::{ApprovalDecision, ApprovalHandler, ApprovalRequest, EngineStreamEvent, EventSink, Locale, TaskNotification};
use tb_engine_kit::Env;
use tb_js::json::assign;
use tb_js::promise::LocalFuture;
use tb_js::string::{join_present, trim};
use tb_js::time::now_ms;
use tb_js::{AbortSignal, JsError, Map, Promise, Res, Value, obj, path, spawn};
use tb_locale::core_locale::{render_core_background_task_header, render_core_queued_task_skipped};
use tb_media::artifact_paths::{ArtifactKind, workspace_artifact_root};
use tb_media::chat_queue::EnqueueOptions;
use tb_media::message_normalizer::{core_access_chat_id_from_conversation_key, stable_core_numeric_id};
use tb_media::platform_policy::{AgentInstructionContext, AgentInstructionOptions};

use super::answer::receipt_anchor;
use super::approval::request_core_approval;
use super::common::{ActionEvent, ActionScope, chat_type, object};
use crate::run_card::{CreateRunCard, RunCard, RunCardInput, RunPhase};
use tb_bus::bus::{RunSlot, claim_core_run_slot, is_core_run_active};
use tb_cards::background_task_notice::{background_task_body, background_task_context, background_task_reply_to};
use tb_cards::scoped_run_presentation::{
    Foreground, ScopedRunContext, ScopedRunOptions, ScopedRunPresentation, create_scoped_run_presentation, finish_scoped_run_presentation,
};
use tb_delivery::background_task_delivery::deliver_background_task_response;
use tb_delivery::delivery::{CronMutations, DeliverResponse, reply_options};
use tb_delivery::errors::{ErrorPhase, render_core_user_facing_error};
use tb_delivery::files::safe_segment;
use tb_delivery::redaction::redact_core_error_detail;
use tb_media::agent_instructions_core::{lark_agent_instructions, lark_media_task_instruction};
use tb_runtime::conversation_resume::{apply_conversation_resume_scope, resolve_conversation_turn_workspace};
use tb_runtime::timeline_events::engine_event_timeline_metadata;

/// A turn that a card starts: whose it is and where it answers.
#[derive(Clone)]
pub(super) struct CardTurn {
    pub scope: ActionScope,
    pub channel: Channel,
    pub bridge: Bridge,
    pub runtime: ServiceRuntime,
    pub reply_in_thread: bool,
    pub locale: Locale,
    pub instance_name: Option<String>,
    pub create_run_card: Option<CreateRunCard>,
}

/// The settings of the conversation for one turn.
pub(super) struct TurnSettings {
    pub config: InstanceConfig,
    pub workspace: Option<String>,
}

impl CardTurn {
    pub(super) async fn send(&self, text: String) -> Res {
        let options = reply_options(Some(&self.scope.reply_to), self.reply_in_thread);
        self.channel.send(&self.scope.chat_id, SendInput::Text(text), options).await.map(drop)
    }

    pub(super) fn output_dir(&self) -> String {
        path::join(&[&workspace_artifact_root(&self.scope.state_dir, ArtifactKind::Output), &safe_segment(&self.scope.reply_to)])
    }

    /// Card-driven turns must see the CONVERSATION's resumed workspace, not the
    /// raw instance config — see `apply_conversation_resume_scope`.
    pub(super) async fn settings(&self) -> Res<TurnSettings> {
        let state_dir = &self.scope.state_dir;
        let mut config = load_instance_config(state_dir).await;
        apply_conversation_resume_scope(state_dir, &self.scope.conversation_key, &mut config).await?;
        let workspace = resolve_conversation_turn_workspace(state_dir, &config, || self.channel.conversation_workspace(&self.scope.chat_id), None).await?;
        Ok(TurnSettings { config, workspace })
    }

    /// Takes the conversation's slot. A live NON-goal run would be orphaned by
    /// overwriting (where /stop can't reach it) — abort it before claiming. A
    /// pursued /goal is NOT aborted: `claim_core_run_slot` attaches this turn to
    /// the pursuit so the goal survives a card-triggered turn, same as ordinary
    /// messages and crons.
    pub(super) fn claim(&self, controller: &RunController) -> RunSlot {
        let key = &self.scope.conversation_key;
        if let Some(active) = self.runtime.active_runs.get(key).filter(|active| !active.goal_watch.get()) {
            active.abort_controller.abort();
        }
        let run = ActiveRun { abort_controller: controller.clone(), ..ActiveRun::default() };
        run.started_at.set(Some(now_ms()));
        *run.reply_to_message_id.borrow_mut() = Some(self.scope.reply_to.clone());
        claim_core_run_slot(&self.runtime, key, Rc::new(run), false)
    }

    /// Records the start and shows the run card. The metadata goes with every
    /// later event of the turn.
    pub(super) async fn start(
        self,
        action: &'static str,
        metadata: Map<String, Value>,
        controller: &RunController,
        settings: TurnSettings,
    ) -> Res<RunningTurn> {
        self.scope.turn_started(action, metadata.clone()).await;
        let (scope, signal) = (&self.scope, controller.signal());
        let run_card = match &self.create_run_card {
            Some(create) => {
                let input = RunCardInput {
                    channel: self.channel.clone(),
                    chat_id: scope.chat_id.clone(),
                    conversation_key: scope.conversation_key.clone(),
                    group: scope.group,
                    group_discussion: false,
                    teamwork_input: false,
                    reply_to: Some(scope.reply_to.clone()),
                    reply_in_thread: self.reply_in_thread,
                    locale: self.locale,
                    existing_card: None,
                    goal_objective: None,
                    element_stream: settings.config.element_stream != Some(false),
                    abort_signal: Some(signal),
                    settled_by_delivery_ack: false,
                };
                create(input).await?
            }
            None => None,
        };
        if let Some(active) = self.runtime.active_runs.get(&scope.conversation_key).filter(|active| active.abort_controller.same(controller)) {
            active.has_run_card.set(run_card.is_some());
            *active.split_run_card.borrow_mut() = run_card.clone().map(split_of);
            *active.mark_steer.borrow_mut() = run_card.clone().map(|card| -> tb_core_api::MarkSteer {
                Rc::new(move |input| {
                    let card = card.clone();
                    Box::pin(async move { card.mark_steer(input).await })
                })
            });
        }
        let scoped_runs = Rc::new(create_scoped_run_presentation(ScopedRunContext {
            channel: self.channel.clone(),
            chat_id: scope.chat_id.clone(),
            conversation_key: scope.conversation_key.clone(),
            reply_to: Some(scope.reply_to.clone()),
            reply_in_thread: self.reply_in_thread,
            locale: self.locale,
        }));
        Ok(RunningTurn {
            output_dir: self.output_dir(),
            turn: self,
            action,
            metadata,
            controller: controller.clone(),
            run_card,
            scoped_runs,
            settings: Rc::new(settings),
        })
    }

    /// Queues work of this turn behind the conversation's other work. Nobody
    /// waits for it: the App keeps the tapped card interaction-locked until its
    /// callback returns. The queue still owns ordering and error delivery, while
    /// the handler acknowledges immediately.
    pub(super) fn enqueue(self, action: &'static str, run: impl FnOnce(CardTurn) -> LocalFuture<'static, ()> + 'static) {
        let queue = self.runtime.chat_queue.clone();
        let (job, skipped) = (self.clone(), self.clone());
        let on_skipped = move || -> LocalFuture<'static, Res<()>> {
            Box::pin(async move {
                let (outcome, detail) = (Some("skipped"), Some("queued turn skipped".to_owned()));
                skipped.scope.turn_completed(ActionEvent { action, outcome, detail, metadata: object(obj! { "phase": "queue" }) }).await;
                skipped.send(render_core_queued_task_skipped(skipped.locale)).await
            })
        };
        let options = EnqueueOptions { on_skipped: Some(Box::new(on_skipped)), ..EnqueueOptions::default() };
        let queued = queue.enqueue(
            &self.scope.conversation_key,
            move || async move {
                run(job).await;
                Ok(())
            },
            options,
        );
        spawn(async move {
            let Err(error) = queued.await else { return };
            let detail = Some(redact_core_error_detail(&error));
            self.scope.turn_completed(ActionEvent { action, outcome: Some("error"), detail, metadata: object(obj! { "phase": "queue" }) }).await;
            let _ = self.send(render_core_user_facing_error(&error, ErrorPhase::Engine, self.locale)).await;
        });
    }
}

fn split_of(card: RunCard) -> SplitRunCard {
    Rc::new(move |anchor| {
        let card = card.clone();
        Box::pin(async move { card.split_continuation(anchor).await })
    })
}

/// The run card as the turn that started scoped work.
struct CardForeground(RunCard);

impl Foreground for CardForeground {
    fn apply(&self, event: EngineStreamEvent) -> LocalFuture<'static, Res> {
        let applied = self.0.apply(event);
        Box::pin(applied)
    }
    fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
}

/// The run card works again as soon as the request has ended, however it ended.
struct Waiting(RunCard);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.set_phase(RunPhase::Working);
    }
}

/// A turn that holds its place in the conversation and shows its run card.
#[derive(Clone)]
pub(super) struct RunningTurn {
    pub turn: CardTurn,
    pub action: &'static str,
    pub metadata: Map<String, Value>,
    pub controller: RunController,
    pub run_card: Option<RunCard>,
    pub scoped_runs: Rc<ScopedRunPresentation>,
    pub settings: Rc<TurnSettings>,
    pub output_dir: String,
}

impl RunningTurn {
    pub(super) fn is_aborted(&self) -> bool {
        self.controller.signal().is_aborted()
    }

    fn with_own_metadata(&self, more: &Map<String, Value>) -> Map<String, Value> {
        let mut metadata = self.metadata.clone();
        assign(&mut metadata, more);
        metadata
    }

    pub(super) async fn persist(&self, event: &EngineStreamEvent) {
        let metadata = self.with_own_metadata(&engine_event_timeline_metadata(event));
        self.turn.scope.engine_event(ActionEvent { action: self.action, outcome: None, detail: Some(event.type_name().to_owned()), metadata }).await;
    }

    pub(super) async fn apply_scoped(&self, event: &EngineStreamEvent) -> Res {
        let foreground = self.run_card.clone().map(|card| Rc::new(CardForeground(card)) as Rc<dyn Foreground>);
        self.scoped_runs.apply(event, ScopedRunOptions { foreground, ..ScopedRunOptions::default() }).await.map(drop)
    }

    /// Ends the card of background work whose result is not delivered apart.
    pub(super) async fn finish_scoped(&self, event: &TaskNotification) {
        let scope = &self.turn.scope;
        let reply_to = background_task_reply_to(event, Some(&scope.reply_to));
        finish_scoped_run_presentation(&self.turn.channel, &scope.conversation_key, reply_to.as_deref(), event, true).await;
    }

    /// Where the answer of this turn goes.
    pub(super) fn delivery(&self, reply_to: Option<String>, text: String, send_text: bool) -> DeliverResponse {
        let (turn, scope) = (&self.turn, &self.turn.scope);
        DeliverResponse {
            channel: turn.channel.clone(),
            runtime: turn.runtime.clone(),
            chat_id: scope.chat_id.clone(),
            reply_in_thread: turn.reply_in_thread && reply_to.is_some(),
            reply_to,
            text,
            send_text,
            state_dir: scope.state_dir.clone(),
            request_output_dir: Some(self.output_dir.clone()),
            workspace_override: self.settings.workspace.clone(),
            conversation_key: Some(scope.conversation_key.clone()),
            group: Some(scope.group),
            bridge_chat_id: Some(stable_core_numeric_id(&scope.conversation_key)),
            bridge_user_id: Some(scope.user_id),
            lark_thread_id: None,
            lark_message_id: Some(scope.reply_to.clone()),
            instance_name: turn.instance_name.clone(),
            cron_mutations: CronMutations::Allowed,
        }
    }

    pub(super) async fn deliver_background(&self, event: &TaskNotification) {
        let locale = self.turn.locale;
        let body = background_task_body(event, locale);
        let parts = [
            Some(render_core_background_task_header(locale, event.status.as_deref())),
            background_task_context(event.origin, locale),
            Some(trim(&body).to_owned()),
        ];
        let text = join_present(parts.into_iter().flatten(), "\n");
        let input = self.delivery(background_task_reply_to(event, Some(&self.turn.scope.reply_to)), text, true);
        if let Err(error) = deliver_background_task_response(input, event, locale).await {
            let metadata = self.with_own_metadata(&object(obj! { "eventType": "task_notification" }));
            let detail = Some(redact_core_error_detail(&error));
            self.turn.scope.delivery_failed(ActionEvent { action: self.action, outcome: Some("error"), detail, metadata }).await;
        }
    }

    /// Whether this turn still runs, which is what its questions belong to.
    pub(super) fn is_current_turn(&self) -> Rc<dyn Fn() -> bool> {
        let (runtime, key, controller) = (self.turn.runtime.clone(), self.turn.scope.conversation_key.clone(), self.controller.clone());
        Rc::new(move || is_core_run_active(&runtime, &key, &controller))
    }

    async fn request_approval(&self, request: ApprovalRequest) -> Res<ApprovalDecision> {
        let is_question = request.tool_name == "AskUserQuestion";
        let _waiting = self.run_card.clone().map(|card| {
            card.set_phase(if is_question { RunPhase::WaitingAnswer } else { RunPhase::WaitingApproval });
            Waiting(card)
        });
        let answer_receipt: Rc<RefCell<Option<String>>> = Rc::default();
        let receipt = answer_receipt.clone();
        let signals: Vec<AbortSignal> = [Some(self.controller.signal()), request.abort_signal.clone()].into_iter().flatten().collect();
        let (turn, scope) = (&self.turn, &self.turn.scope);
        let decision = request_core_approval(ApprovalInput {
            channel: turn.channel.clone(),
            runtime: turn.runtime.clone(),
            chat_id: scope.chat_id.clone(),
            conversation_key: Some(scope.conversation_key.clone()),
            group: Some(scope.group),
            requester_user_id: Some(scope.user_id),
            reply_to: Some(scope.reply_to.clone()),
            reply_in_thread: turn.reply_in_thread,
            locale: Some(turn.locale),
            request,
            async_question: None,
            on_presented: None,
            on_submitted: Some(Rc::new(move |receipt_id| {
                if let Some(id) = receipt_id.filter(|id| !id.is_empty()) {
                    *receipt.borrow_mut() = Some(id.to_owned());
                }
            })),
            abort_signal: Some(AbortSignal::any(signals.iter().cloned())),
        })
        .await?;
        if is_question && let Some(card) = self.run_card.as_ref().filter(|_| !signals.iter().any(AbortSignal::is_aborted)) {
            let anchor = receipt_anchor(answer_receipt.borrow().as_deref());
            card.split_continuation(anchor).await?;
        }
        Ok(decision)
    }

    /// What the bridge gets for this turn.
    pub(super) fn input(&self, text: String, files: Vec<String>, on_engine_event: EventSink) -> TurnInput {
        let (scope, config) = (&self.turn.scope, &self.settings.config);
        let this = self.clone();
        let on_approval_request: ApprovalHandler = Rc::new(move |request| {
            let this = this.clone();
            Box::pin(async move { this.request_approval(request).await })
        });
        TurnInput {
            disable_runtime_timeout: config.disable_runtime_timeout == Some(true),
            chat_id: core_access_chat_id_from_conversation_key(&scope.conversation_key),
            user_id: scope.user_id,
            chat_type: chat_type(scope.group).to_owned(),
            conversation_key: Some(scope.conversation_key.clone()),
            locale: Some(self.turn.locale),
            turn_instructions: lark_media_task_instruction(&text, &Env::current()),
            text,
            files,
            request_output_dir: Some(self.output_dir.clone()),
            workspace_override: self.settings.workspace.clone(),
            abort_signal: Some(self.controller.signal()),
            on_approval_request: Some(on_approval_request),
            instructions: Some(lark_agent_instructions(&AgentInstructionOptions {
                engine: Some(config.engine),
                claude_chrome: Some(config.claude_chrome),
                timezone: Some(config.timezone.clone()),
                context: Some(AgentInstructionContext::Card),
            })),
            on_engine_event: Some(on_engine_event),
            ..TurnInput::default()
        }
    }
}

/// An `EventSink` around an asynchronous handler. Each event is handled up to
/// its first wait before the next one arrives, as in the original.
pub(super) fn event_sink<Fut: Future<Output = Res> + 'static>(handle: impl Fn(EngineStreamEvent) -> Fut + 'static) -> EventSink {
    Rc::new(move |event| Promise::start(handle(event)))
}

impl RunningTurn {
    /// The run card of this very turn, not of the one that holds the slot.
    pub(super) fn own_split(&self) -> Rc<dyn Fn() -> Option<SplitRunCard>> {
        let card = self.run_card.clone();
        Rc::new(move || card.clone().map(split_of))
    }
}

/// A budget that is used up ends the turn before the engine starts.
pub(super) async fn report_exhausted_budget(turn: &CardTurn, action: &str, message: String, metadata: Map<String, Value>) {
    turn.scope.turn_completed(ActionEvent { action, outcome: Some("noop"), detail: Some("budget exhausted".to_owned()), metadata }).await;
    let _ = turn.send(message).await;
}

pub(super) fn user_facing(error: &JsError, locale: Locale) -> String {
    render_core_user_facing_error(error, ErrorPhase::Engine, locale)
}
