//! `src/core/bus.ts`: the team commands in a conversation of the App, and which
//! turn holds the conversation while several run.
//!
//! `CoreGoalRunController` is `tb_core_api::RunController::goal()`.
use std::cell::Cell;
use std::rc::Rc;

use tb_board::board_service::BoardService;
use tb_board::board_store::normalize_board_task_id;
use tb_config::instance_config::{InstanceConfig, load_instance_config, resolve_instance_workspace_path};
pub use tb_core_api::{ActiveRun, ApprovalInput, RequestApproval, RunController};
use tb_core_api::{AgentBusRun, Bridge, BridgeOpenSide, Card, Channel, SendOptions, ServiceRuntime, TurnInput};
use tb_engine_api::{ApprovalHandler, ApprovalRequest, Engine, EngineStreamEvent, EventSink, Locale, SideMessage, TaskNotification};
use tb_engine_kit::env::Env;
use tb_js::json::ValueExt;
use tb_js::string::{join_present, trim};
use tb_js::{AbortSignal, Promise, Res, Value, hash, obj, re, time};
use tb_locale::core_locale::{render_core_background_task_header, resolve_core_locale};
use tb_locale::host_t;
use tb_media::message_normalizer::{BridgeChatType, NormalizedBridgeMessage, stable_core_numeric_id};
use tb_media::platform_policy::{AgentInstructionContext, AgentInstructionOptions};
use tb_state::timeline_log::TimelineEventType;

use crate::board_commands::handle_board_core_command;
use crate::bus_config::{BusCrewConfig, BusCrewRoles};
use crate::crew_workflow::{CrewWorkflow, handle_crew_core_workflow};
use crate::delegation_commands::handle_delegation_core_command;
use crate::delegation_plan::delegation_command;
use crate::mini_bus_commands::handle_mini_bus_core_command;
use crate::turn_bookkeeping::{AskAside, CommandContext, CommandMessage, HandleAuthorizedMessage, OnHandleOutcome, SendMessage};
use tb_cards::background_task_notice::{background_task_body, background_task_context, background_task_reply_to};
use tb_cards::board_card::{BoardTaskCardInput, render_core_board_task_card};
use tb_cards::scoped_run_presentation::{ScopedRunContext, ScopedRunOptions, create_scoped_run_presentation, finish_scoped_run_presentation};
use tb_cards::timeline::{CoreTimelineInput, append_core_timeline_event};
use tb_delivery::background_task_delivery::deliver_background_task_response;
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};
use tb_delivery::delivery::{DeliverResponse, deliver_core_response, has_core_post_turn_delivery, reply_to_message, send_core_markdown};
use tb_delivery::engine_question::{EngineQuestion, deliver_engine_question};
use tb_delivery::redaction::redact_core_error_detail;
use tb_media::agent_instructions_core::{lark_agent_instructions, lark_media_task_instruction};
use tb_runtime::timeline_events::{engine_event_timeline_metadata, should_persist_engine_timeline_event};

/// Questions belong to the turn that asked them, including when that turn is
/// attached to a longer-lived goal or promoted after the goal ends.
pub fn is_core_run_active(runtime: &ServiceRuntime, conversation_key: &str, controller: &RunController) -> bool {
    if controller.signal().is_aborted() {
        return false;
    }
    let holder = runtime.active_runs.get(conversation_key);
    let turn = match holder {
        Some(holder) if holder.abort_controller.is_goal() => holder.abort_controller.live_concurrent_turn(),
        holder => holder,
    };
    let same = |run: &Rc<ActiveRun>| run.abort_controller.same(controller);
    turn.as_ref().is_some_and(same) || runtime.concurrent_runs.get(conversation_key).unwrap_or_default().iter().any(same)
}

/// The turn that /stop reaches while this run holds the conversation.
pub fn live_concurrent_turn(run: &ActiveRun) -> Option<Rc<ActiveRun>> {
    run.abort_controller.live_concurrent_turn()
}

/// The claim of a turn on its conversation; dropping it releases the claim. It
/// deletes the slot only while this turn still owns it (so a newer handle is
/// never clobbered) and detaches from a goal pursuit otherwise.
#[must_use = "dropping this releases the slot"]
pub struct RunSlot {
    runtime: ServiceRuntime,
    conversation_key: String,
    run: Rc<ActiveRun>,
    goal: Option<RunController>,
}

impl Drop for RunSlot {
    fn drop(&mut self) {
        let (runs, key) = (&self.runtime.active_runs, self.conversation_key.as_str());
        if let Some(goal) = &self.goal {
            goal.detach_concurrent_turn(&self.run);
        }
        // A resumed goal may have adopted this turn after its original claim.
        if let Some(holder) = runs.get(key) {
            holder.abort_controller.detach_concurrent_turn(&self.run);
        }
        self.runtime.remove_concurrent_run(key, &self.run);
        // The pursuit may have ended mid-turn and promoted this turn into the
        // slot (the /goal watcher's finally), so the guarded delete applies to
        // the attached case too.
        if runs.get(key).is_some_and(|holder| holder.abort_controller.same(&self.run.abort_controller)) {
            runs.delete(key);
            let waiting = self.runtime.concurrent_runs.get(key).unwrap_or_default();
            if let Some(next) = waiting.into_iter().find(|run| !run.abort_controller.signal().is_aborted()) {
                runs.set(key, next);
            }
        }
    }
}

/// Claim the conversation's `active_runs` slot for a turn — or, when a live
/// /goal pursuit holds the slot, attach the turn to the pursuit as its
/// concurrent turn instead (a pursuit must survive ordinary traffic; see
/// `RunController`). A `goal_watch` holder without routing support (not created
/// by the /goal watcher) is left untouched; the turn still keeps its own
/// cancellation handle in `concurrent_runs`.
///
/// `leave` is `onOccupied: "leave"` and controls what happens when a live
/// NON-goal run already holds the slot. `false` ("replace": chat-queue turns
/// and cron, where serialization guarantees any occupant is stale) overwrites
/// it; `true` (the bus command handlers, which claim speculatively before their
/// command even parses) keeps the occupant and registers a separate
/// cancellation handle, so e.g. a /status probe or an unrelated detached run is
/// never clobbered by a command that turns out to be a no-op.
pub fn claim_core_run_slot(runtime: &ServiceRuntime, conversation_key: &str, run: Rc<ActiveRun>, leave: bool) -> RunSlot {
    let active = runtime.active_runs.get(conversation_key);
    let pursuit = active.as_ref().filter(|active| active.goal_watch.get());
    let goal = pursuit.map(|active| active.abort_controller.clone()).filter(RunController::is_goal);
    if let Some(goal) = &goal {
        goal.attach_concurrent_turn(&run);
    }
    if pursuit.is_some() || active.is_some() && leave {
        runtime.add_concurrent_run(conversation_key, run.clone());
    } else {
        runtime.active_runs.set(conversation_key, run.clone());
    }
    RunSlot { runtime: runtime.clone(), conversation_key: conversation_key.to_owned(), run, goal }
}

/// `CoreBusCommandInput`
#[derive(Clone)]
pub struct BusCommandInput {
    pub channel: Channel,
    pub bridge: Bridge,
    pub runtime: ServiceRuntime,
    pub state_dir: String,
    pub instance_name: Option<String>,
    pub request_approval: RequestApproval,
}

/// What the handlers of one command share.
struct Request {
    input: BusCommandInput,
    normalized: NormalizedBridgeMessage,
    config: InstanceConfig,
    locale: Locale,
}

/// Which turn asks the questions of a command.
#[derive(Clone)]
enum TurnOwner {
    Controller(RunController),
    Signal(Option<AbortSignal>),
}

impl TurnOwner {
    fn signal(&self) -> Option<AbortSignal> {
        match self {
            Self::Controller(controller) => Some(controller.signal()),
            Self::Signal(signal) => signal.clone(),
        }
    }

    fn is_current(&self, runtime: &ServiceRuntime, conversation_key: &str) -> bool {
        match self {
            Self::Controller(controller) => is_core_run_active(runtime, conversation_key, controller),
            Self::Signal(None) => false,
            Self::Signal(Some(signal)) => {
                let same = |run: &Rc<ActiveRun>| run.abort_controller.signal().same(signal);
                !signal.is_aborted()
                    && (runtime.active_runs.get(conversation_key).as_ref().is_some_and(same)
                        || runtime.concurrent_runs.get(conversation_key).unwrap_or_default().iter().any(same))
            }
        }
    }
}

async fn request(input: &BusCommandInput, normalized: &NormalizedBridgeMessage) -> Rc<Request> {
    let config = load_instance_config(&input.state_dir).await;
    let locale = resolve_core_locale(&input.state_dir).await;
    Rc::new(Request { input: input.clone(), normalized: normalized.clone(), config, locale })
}

impl Request {
    fn instance_name(&self) -> String {
        self.input.instance_name.clone().unwrap_or_else(|| "default".to_owned())
    }

    fn workspace(&self) -> Option<String> {
        resolve_instance_workspace_path(&self.config).map(str::to_owned)
    }

    fn reply_options(&self) -> SendOptions {
        reply_to_message(&self.normalized)
    }

    /// Everything but how the command answers and runs its own turns.
    fn context(self: &Rc<Self>, command_text: &str, source: &'static str, owner: TurnOwner, abort_signal: Option<AbortSignal>) -> CommandContext {
        let normalized = &self.normalized;
        let request = self.clone();
        let bridge = self.input.bridge.clone();
        CommandContext {
            state_dir: self.input.state_dir.clone(),
            instance_name: self.instance_name(),
            started_at: time::now_ms(),
            locale: self.locale,
            budget_usd: self.config.budget_usd,
            disable_runtime_timeout: self.config.disable_runtime_timeout == Some(true),
            resume_workspace_path: self.config.resume.as_ref().map(|resume| resume.workspace_path.clone()),
            message: CommandMessage {
                chat_id: normalized.bridge_chat_id,
                user_id: normalized.bridge_user_id,
                chat_type: normalized.bridge_chat_type.as_str().to_owned(),
                message_thread_id: None,
                conversation_key: normalized.conversation_key.clone(),
                text: command_text.to_owned(),
            },
            send_message: Rc::new(move |text| {
                let request = request.clone();
                Box::pin(async move { request.deliver_reply(text).await.map(|_| ()) })
            }),
            handle_authorized_message: Rc::new(move |turn| {
                let bridge = bridge.clone();
                Box::pin(async move { bridge.handle_authorized_message(turn).await })
            }),
            ask_aside: None,
            chat_queue: self.input.runtime.chat_queue.clone(),
            abort_signal,
            on_approval_request: None,
            on_engine_event: Some(self.engine_event_handler(source, owner)),
            on_handle_outcome: None,
            delegate_to_instance: self.input.runtime.bus.delegate_to_instance.clone(),
        }
    }

    /// `bridge.handleAuthorizedMessage` with the App's rules for Bus turns.
    fn instructed_bridge(self: &Rc<Self>, adjust: impl Fn(&mut TurnInput) + 'static) -> HandleAuthorizedMessage {
        let request = self.clone();
        Rc::new(move |mut turn| {
            turn.instructions = Some(lark_agent_instructions(&AgentInstructionOptions {
                engine: Some(request.config.engine),
                claude_chrome: Some(request.config.claude_chrome),
                timezone: Some(request.config.timezone.clone()),
                context: Some(AgentInstructionContext::Bus),
            }));
            turn.turn_instructions = lark_media_task_instruction(&turn.text, &Env::current());
            adjust(&mut turn);
            let bridge = request.input.bridge.clone();
            Box::pin(async move { bridge.handle_authorized_message(turn).await })
        })
    }

    /// omp has a native /btw, answered in the process of the conversation. A fresh session would know nothing of it.
    fn omp_aside(self: &Rc<Self>, on_engine_event: EventSink, abort_signal: AbortSignal) -> AskAside {
        let request = self.clone();
        Rc::new(move |text| {
            let (request, on_engine_event, abort_signal) = (request.clone(), on_engine_event.clone(), abort_signal.clone());
            Box::pin(async move {
                let normalized = &request.normalized;
                let opened = request.input.bridge.open_side_session(BridgeOpenSide {
                    chat_id: normalized.bridge_chat_id,
                    user_id: normalized.bridge_user_id,
                    chat_type: "bus".to_owned(),
                    conversation_key: normalized.conversation_key.clone(),
                    workspace_override: normalized.workspace_override.clone().or_else(|| request.workspace()),
                    inherit_tools: false,
                    locale: Some(request.locale),
                    abort_signal: Some(abort_signal.clone()),
                });
                let side = match opened.await {
                    Err(error) if error.message() == "no_main_session" => return Ok(None),
                    side => side?,
                };
                let question = SideMessage { text, attachments: Vec::new(), app_platform_tools: None, turn_instructions: None, on_engine_event, abort_signal };
                let answer = side.send(question).await;
                side.dispose().await?;
                answer.map(Some)
            })
        })
    }

    fn approval_handler(self: &Rc<Self>, turn: Option<AbortSignal>) -> ApprovalHandler {
        let shared = self.clone();
        Rc::new(move |request: ApprovalRequest| {
            let (input, normalized) = (&shared.input, &shared.normalized);
            let abort_signal = AbortSignal::any(turn.iter().chain(&request.abort_signal).cloned());
            (input.request_approval)(ApprovalInput {
                channel: input.channel.clone(),
                runtime: input.runtime.clone(),
                chat_id: normalized.chat_id.clone(),
                conversation_key: Some(normalized.conversation_key.clone()),
                group: Some(is_group(normalized)),
                requester_user_id: Some(normalized.bridge_user_id),
                reply_to: Some(normalized.message_id.clone()),
                reply_in_thread: normalized.in_thread(),
                locale: Some(shared.locale),
                request,
                async_question: None,
                on_presented: None,
                on_submitted: None,
                abort_signal: Some(abort_signal),
            })
        })
    }

    /// `deliverCoreResponse` and its input for a text of this command.
    fn response(&self, text: String) -> DeliverResponse {
        let (input, normalized) = (&self.input, &self.normalized);
        DeliverResponse {
            reply_to: Some(normalized.message_id.clone()),
            reply_in_thread: normalized.in_thread(),
            workspace_override: self.workspace(),
            conversation_key: Some(normalized.conversation_key.clone()),
            group: Some(is_group(normalized)),
            bridge_chat_id: Some(normalized.bridge_chat_id),
            bridge_user_id: Some(normalized.bridge_user_id),
            lark_thread_id: normalized.thread_id.clone(),
            lark_message_id: Some(normalized.message_id.clone()),
            instance_name: input.instance_name.clone(),
            ..DeliverResponse::new(input.channel.clone(), input.runtime.clone(), normalized.chat_id.as_str(), text, input.state_dir.as_str())
        }
    }

    /// `false`: something the text asked for was not delivered.
    async fn deliver_reply(&self, text: String) -> Res<bool> {
        if !has_core_post_turn_delivery(&text) {
            send_core_markdown(&self.input.channel, &self.normalized.chat_id, &text, self.reply_options()).await?;
            return Ok(true);
        }
        Ok(deliver_core_response(self.response(text)).await?.ok)
    }

    /// A completed engine turn does not prove its requested output was delivered.
    /// Keep this receipt separate from stage execution and preserve failed/stopped
    /// workflow outcomes. Throwing on an incomplete receipt would enter the chain
    /// or verify recovery path and could resend already delivered artifact markers.
    fn reply_context(self: &Rc<Self>) -> (SendMessage, Option<OnHandleOutcome>) {
        let delivery_failed = Rc::new(Cell::new(false));
        let (request, failed) = (self.clone(), delivery_failed.clone());
        let send_message: SendMessage = Rc::new(move |text| {
            let (request, failed) = (request.clone(), failed.clone());
            Box::pin(async move {
                if !request.deliver_reply(text).await? {
                    failed.set(true);
                }
                Ok(())
            })
        });
        let on_handle_outcome = self.input.runtime.bus.agent_bus_run.clone().map(|run: AgentBusRun| -> OnHandleOutcome {
            Rc::new(move |outcome, detail| {
                if delivery_failed.get() && outcome == "success" {
                    (run.outcome)("error", Some("agent_bus_output_not_delivered"));
                } else {
                    (run.outcome)(outcome, detail);
                }
            })
        });
        (send_message, on_handle_outcome)
    }

    async fn timeline(&self, kind: TimelineEventType, input: CoreTimelineInput) {
        append_core_timeline_event(&self.input.state_dir, &self.normalized, kind, input).await;
    }

    /// `createCoreBusEngineEventHandler`
    fn engine_event_handler(self: &Rc<Self>, source: &'static str, owner: TurnOwner) -> EventSink {
        let normalized = &self.normalized;
        let scoped_runs = Rc::new(create_scoped_run_presentation(ScopedRunContext {
            channel: self.input.channel.clone(),
            chat_id: normalized.chat_id.clone(),
            conversation_key: normalized.conversation_key.clone(),
            reply_to: Some(normalized.message_id.clone()),
            reply_in_thread: normalized.in_thread(),
            locale: self.locale,
        }));
        let request = self.clone();
        Rc::new(move |event| {
            let (request, scoped_runs, owner) = (request.clone(), scoped_runs.clone(), owner.clone());
            Promise::start(async move {
                if matches!(event, EngineStreamEvent::Scoped(_)) {
                    scoped_runs.apply(&event, ScopedRunOptions::default()).await?;
                    return Ok(());
                }
                request.engine_event(event, source, owner).await
            })
        })
    }

    async fn engine_event(&self, event: EngineStreamEvent, source: &'static str, owner: TurnOwner) -> Res {
        let (input, normalized, locale) = (&self.input, &self.normalized, self.locale);
        if should_persist_engine_timeline_event(&event) {
            let metadata = obj! { "source": source, ..engine_event_timeline_metadata(&event) };
            let detail = Some(event.type_name().to_owned());
            self.timeline(TimelineEventType::EngineEvent, CoreTimelineInput { outcome: None, detail, metadata: object(metadata) }).await;
        }

        let (runtime, key, asker) = (input.runtime.clone(), normalized.conversation_key.clone(), owner.clone());
        let question = EngineQuestion {
            bridge: input.bridge.clone(),
            channel: input.channel.clone(),
            runtime: input.runtime.clone(),
            chat_id: normalized.chat_id.clone(),
            conversation_key: normalized.conversation_key.clone(),
            group: Some(is_group(normalized)),
            reply_to: Some(normalized.message_id.clone()),
            reply_in_thread: normalized.in_thread(),
            locale,
            is_current_turn: Rc::new(move || asker.is_current(&runtime, &key)),
            abort_signal: owner.signal(),
        };
        if deliver_engine_question(&event, question).await? {
            return Ok(());
        }

        let EngineStreamEvent::TaskNotification(event) = event else { return Ok(()) };
        let reply_to = background_task_reply_to(&event, Some(&normalized.message_id));
        if event.settles_current_turn == Some(true) || event.suppress_user_delivery == Some(true) {
            finish_scoped_run_presentation(&input.channel, &normalized.conversation_key, reply_to.as_deref(), &event, true).await;
            return Ok(());
        }

        let header = render_core_background_task_header(locale, event.status.as_deref());
        let body = background_task_body(&event, locale);
        let parts = [header, background_task_context(event.origin, locale).unwrap_or_default(), trim(&body).to_owned()];
        let text = join_present(parts, "\n");
        if let Err(error) = self.deliver_background_task(&event, text, reply_to).await {
            let metadata = obj! { "source": source, "eventType": "task_notification" };
            let failed = CoreTimelineInput { outcome: Some("error".to_owned()), detail: Some(redact_core_error_detail(&error)), metadata: object(metadata) };
            self.timeline(TimelineEventType::EngineEventDeliveryFailed, failed).await;
        }
        Ok(())
    }

    async fn deliver_background_task(&self, event: &TaskNotification, text: String, reply_to: Option<String>) -> Res {
        let mut response = self.response(text);
        response.reply_in_thread = reply_to.as_deref().is_some_and(|reply_to| !reply_to.is_empty()) && response.reply_in_thread;
        response.reply_to = reply_to;
        deliver_background_task_response(response, event, self.locale).await
    }

    async fn send_board_reply(&self, command_text: &str, reply: &str) -> Res {
        let (channel, normalized, locale) = (&self.input.channel, &self.normalized, self.locale);
        let shown = re!(r"^\/(?:board|kanban)(?:@\w+)?\s+(?:show|view)\s+(\S+)", "i").exec(trim(command_text));
        if let Some(task_id) = shown.and_then(|shown| normalize_board_task_id(shown.at(1)))
            && let Some(task) = BoardService::new(&self.input.state_dir).get_task(&task_id).await?
        {
            let card = render_core_board_task_card(&BoardTaskCardInput {
                task: &task,
                markdown: reply,
                locale,
                conversation_key: &normalized.conversation_key,
                bridge_chat_type: normalized.bridge_chat_type,
                bridge_chat_id: normalized.bridge_chat_id,
                reply_in_thread: normalized.in_thread(),
            });
            let card =
                CardWithFallback { channel, chat_id: &normalized.chat_id, card: Card::from(card), fallback_text: reply, options: self.reply_options(), locale };
            return send_core_card_with_fallback(card).await.map(|_| ());
        }
        send_core_markdown(channel, &normalized.chat_id, reply, self.reply_options()).await
    }
}

fn is_group(normalized: &NormalizedBridgeMessage) -> bool {
    normalized.bridge_chat_type == BridgeChatType::Group
}

fn object(value: Value) -> tb_js::Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => tb_js::Map::new(),
    }
}

/// Register the command's turn(s) under the ORIGINATING conversation so /stop
/// (and the stop button) can reach a running /board run — previously this
/// controller existed but nothing could ever abort it, so /stop reported
/// "nothing running" while the board turn kept going. `claim_core_run_slot`
/// attaches to a live /goal pursuit instead of stealing its slot; "leave" keeps
/// any other live occupant (this claim happens before the command even parses).
fn claim_for_command(input: &BusCommandInput, normalized: &NormalizedBridgeMessage, controller: &RunController) -> RunSlot {
    let run = ActiveRun { abort_controller: controller.clone(), ..ActiveRun::default() };
    run.started_at.set(Some(time::now_ms()));
    claim_core_run_slot(&input.runtime, &normalized.conversation_key, Rc::new(run), true)
}

/// `false`: the message is no `/board` command.
pub async fn handle_core_board_command(input: BusCommandInput, normalized: &NormalizedBridgeMessage, command_text: &str) -> Res<bool> {
    let request = request(&input, normalized).await;
    let controller = RunController::default();
    let pending_replies: Rc<std::cell::RefCell<Vec<String>>> = Rc::default();
    let mut context = request.context(command_text, "board", TurnOwner::Controller(controller.clone()), Some(controller.signal()));
    let replies = pending_replies.clone();
    context.send_message = Rc::new(move |text| {
        replies.borrow_mut().push(text);
        Box::pin(async { Ok(()) })
    });
    context.on_approval_request = Some(request.approval_handler(Some(controller.signal())));
    // The original gives this command no replacement for the peer connection.
    context.delegate_to_instance = None;

    let slot = claim_for_command(&input, normalized, &controller);
    let handled = handle_board_core_command(&context).await;
    drop(slot);
    if !handled? {
        return Ok(false);
    }
    for reply in pending_replies.take() {
        request.send_board_reply(command_text, &reply).await?;
    }
    Ok(true)
}

/// `false`: the message is no `/mini` command.
pub async fn handle_core_mini_bus_command(input: BusCommandInput, normalized: &NormalizedBridgeMessage, command_text: &str) -> Res<bool> {
    let request = request(&input, normalized).await;
    let controller = RunController::default();
    let mut context = request.context(command_text, "mini", TurnOwner::Controller(controller.clone()), Some(controller.signal()));
    context.on_approval_request = Some(request.approval_handler(Some(controller.signal())));
    context.handle_authorized_message = request.instructed_bridge(|_| {});
    // Historical salts are persisted Mini Bus routing identities, not transports.
    if is_group(normalized) {
        context.message.chat_id = stable_core_numeric_id(&format!("lark-group:{}", normalized.chat_id));
        context.message.chat_type = "supergroup".to_owned();
    }
    if let Some(thread_id) = normalized.thread_id.as_deref().filter(|thread| !thread.is_empty()) {
        context.message.message_thread_id = Some(stable_core_numeric_id(&format!("lark-thread:{thread_id}")));
    }

    // Same stop wiring as the board handler above: register under the originating
    // conversation so a running /mini or /ask turn is abortable via /stop and the
    // stop button instead of being an untracked controller nothing ever aborts.
    let _slot = claim_for_command(&input, normalized, &controller);
    handle_mini_bus_core_command(&context).await
}

/// `/ask`, `/fan`, `/chain`, `/verify` and `/btw`. `false`: another message.
pub async fn handle_core_delegation_command(input: BusCommandInput, normalized: &NormalizedBridgeMessage, command_text: &str) -> Res<bool> {
    delegation(input, None, normalized, command_text).await
}

/// `agent_bus_members` comes from the Hub's run and counts only during one.
async fn delegation(input: BusCommandInput, agent_bus_members: Option<&[String]>, normalized: &NormalizedBridgeMessage, command_text: &str) -> Res<bool> {
    let request = request(&input, normalized).await;
    // /ask (cross-instance delegation) previously ran with NO abort signal at
    // all: /stop said "nothing running" while the delegated turn kept going.
    // Same stop wiring as the board/mini handlers: a controller registered under
    // the originating conversation, its signal threaded through the context.
    let controller = RunController::default();
    let agent_bus_run = input.runtime.bus.agent_bus_run.clone();
    if agent_bus_run.as_ref().is_some_and(|run| run.signal.is_aborted()) {
        controller.abort();
    }
    let _stop = agent_bus_run.as_ref().map(|run| {
        let controller = controller.clone();
        run.signal.on_abort(move |_| controller.abort())
    });

    let mut context = request.context(command_text, "delegation", TurnOwner::Signal(None), Some(controller.signal()));
    (context.send_message, context.on_handle_outcome) = request.reply_context();
    let (in_run, conversation_key) = (agent_bus_run.is_some(), normalized.conversation_key.clone());
    context.handle_authorized_message = request.instructed_bridge(move |turn| {
        if turn.chat_type != "bus" {
            turn.conversation_key = Some(conversation_key.clone());
        }
        // An Agent Bus run is self-contained: its local answer also uses an
        // independent temporary session, like its members and crew coordinator.
        // The conversation key still orders the turn behind other chat work.
        if in_run && turn.session_id_override.is_none() {
            turn.session_id_override = Some(format!("tarobot-bus-{}", hash::uuid()));
        }
    });
    if request.config.engine == Engine::Omp {
        context.ask_aside = context.on_engine_event.clone().map(|on_engine_event| request.omp_aside(on_engine_event, controller.signal()));
    }

    let _slot = claim_for_command(&input, normalized, &controller);
    handle_delegation_core_command(&context, agent_bus_members.filter(|_| in_run)).await
}

/// The Bot's saved crew, if it coordinates one. `false`: it does not.
pub async fn handle_core_crew_workflow(
    input: BusCommandInput,
    abort_signal: Option<AbortSignal>,
    normalized: &NormalizedBridgeMessage,
    prompt: &str,
) -> Res<bool> {
    if !normalized.attachments.is_empty() {
        return Ok(false);
    }
    crew_workflow(&input, abort_signal, None, normalized, prompt).await
}

/// `crew_config` is a task-local crew; the Bot's saved `bus.crew` stays untouched.
async fn crew_workflow(
    input: &BusCommandInput,
    abort_signal: Option<AbortSignal>,
    crew_config: Option<BusCrewConfig>,
    normalized: &NormalizedBridgeMessage,
    prompt: &str,
) -> Res<bool> {
    let request = request(input, normalized).await;
    let mut context = request.context(prompt, "crew", TurnOwner::Signal(abort_signal.clone()), abort_signal.clone());
    (context.send_message, context.on_handle_outcome) = request.reply_context();
    context.on_approval_request = Some(request.approval_handler(abort_signal));
    context.handle_authorized_message = request.instructed_bridge(|_| {});
    let agent_bus = input.runtime.bus.agent_bus_run.is_some();
    handle_crew_core_workflow(&context, CrewWorkflow { crew_config, agent_bus, ..CrewWorkflow::default() }).await
}

/// Runs one Hub-dispatched Agent Bus input through the existing delegation or
/// research-crew workflow. Members come from the Hub run snapshot, never from
/// the prompt; Bus permission, budget and cancellation checks are unchanged.
/// `false`: the message belongs to no such run.
pub async fn handle_core_agent_bus_run(input: BusCommandInput, normalized: &NormalizedBridgeMessage, activate_run: Rc<dyn Fn() -> RunController>) -> Res<bool> {
    let Some(run) = &normalized.agent_bus else { return Ok(false) };
    let notice = async |key: &str| -> Res {
        let locale = resolve_core_locale(&input.state_dir).await;
        send_core_markdown(&input.channel, &normalized.chat_id, &host_t!(locale, key), reply_to_message(normalized)).await
    };
    let observer = &input.runtime.bus.agent_bus_run;
    if let Some(observer) = observer {
        if observer.signal.is_aborted() {
            notice("协作已停止，任务未启动。").await?;
            return Ok(true);
        }
        (observer.started)();
    }
    let prompt = trim(&normalized.text);
    let mode = run.str_prop("mode").unwrap_or("");
    let members: Vec<String> = run.arr_prop("members").into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    if mode != "crew" {
        let command = delegation_command(mode, &members, prompt);
        return delegation(input, Some(&members), normalized, &command).await;
    }

    let signal = activate_run().signal();
    let abort_signal = match observer {
        Some(observer) => AbortSignal::any([signal, observer.signal.clone()]),
        None => signal,
    };
    let count = |key: &str| run.get(key).and_then(Value::as_i64).unwrap_or(0);
    let handled = match &*members {
        [researcher, analyst, writer, reviewer, ..] if members[..4].iter().all(|name| !name.is_empty()) => {
            let crew_config = BusCrewConfig {
                coordinator: input.instance_name.clone().unwrap_or_else(|| "default".to_owned()),
                roles: BusCrewRoles { researcher: researcher.clone(), analyst: analyst.clone(), writer: writer.clone(), reviewer: reviewer.clone() },
                max_research_questions: count("maxResearchQuestions"),
                max_revision_rounds: count("maxRevisionRounds"),
            };
            crew_workflow(&input, Some(abort_signal), Some(crew_config), normalized, prompt).await?
        }
        _ => false,
    };
    if !handled {
        notice("研究团队任务未启动：成员配置无效。").await?;
    }
    Ok(true)
}
