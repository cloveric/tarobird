//! What the engine reports while it works, and long after: progress for the
//! run card, questions, and results of background tasks.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_core_api::SendOptions;
use tb_engine_api::{EngineStreamEvent, EventSink, TaskNotification};
use tb_js::string::{join_present, trim};
use tb_js::{JsError, Map, Promise, Res, Value, obj};
use tb_locale::core_locale::render_core_background_task_header;
use tb_media::message_normalizer::{BridgeChatType, NormalizedBridgeMessage};
use tb_state::delivery_obligation_store::{
    DeliveryChannel, DeliveryObligationInput, delivery_ledger_enabled, mark_delivery_attempting, mark_delivery_delivered, mark_delivery_failed,
    record_delivery_obligation,
};
use tb_state::timeline_log::TimelineEventType;

use super::Entry;
use super::engine_turn::{EngineTurn, split_run_card};
use crate::shared_turn::is_whole_response_file_block_text;
use tb_bus::bus::is_core_run_active;
use tb_cards::background_task_notice::{background_task_body, background_task_context, background_task_reply_to};
use tb_cards::card_renderer::{
    BackgroundNotice, CoreRunState, apply_core_engine_event, clean_card_text, initial_core_run_state, render_core_notification_card,
};
use tb_cards::scoped_run_presentation::{ScopedRunOptions, finish_scoped_run_presentation};
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};
use tb_delivery::delivery::{CronMutations, DeliverResponse, UserInputRequest, deliver_core_response, deliver_core_user_input_request, reply_options};
use tb_delivery::engine_question::answer_active_turn;
use tb_delivery::redaction::redact_core_error_detail;
use tb_delivery::stale_response_guard::is_replay_safe_core_tool_name;
use tb_runtime::timeline_events::{engine_event_timeline_metadata, should_persist_engine_timeline_event};

/// A private copy of the first engine stream. It is normally only needed by
/// the delivery-followup guard, but it also lets a turn safely recover complete
/// artifact directives when an engine dies before its result event.
pub(super) struct StreamCopy {
    state: RefCell<Option<CoreRunState>>,
    conversation_key: String,
    chat_type: BridgeChatType,
    followup_guard: bool,
    saw_tool: Cell<bool>,
    saw_unsafe_tool: Cell<bool>,
}

impl StreamCopy {
    pub(super) fn new(normalized: &NormalizedBridgeMessage, followup_guard: bool) -> Self {
        let copy = Self {
            state: RefCell::default(),
            conversation_key: normalized.conversation_key.clone(),
            chat_type: normalized.bridge_chat_type,
            followup_guard,
            saw_tool: Cell::new(false),
            saw_unsafe_tool: Cell::new(false),
        };
        copy.reset();
        copy
    }

    fn reset(&self) {
        self.state.replace(Some(initial_core_run_state(&self.conversation_key, Some(self.chat_type), false)));
    }

    fn apply(&self, event: &EngineStreamEvent) {
        if let Some(state) = &mut *self.state.borrow_mut() {
            apply_core_engine_event(state, event);
        }
        if let EngineStreamEvent::ToolUse(tool) = event {
            self.saw_tool.set(true);
            if !is_replay_safe_core_tool_name(&tool.tool_name) {
                self.saw_unsafe_tool.set(true);
            }
        }
    }

    /// The first engine call is over: nothing reads the copy any more, while
    /// its background work may go on reporting for hours.
    pub(super) fn close(&self) {
        self.state.replace(None);
    }

    pub(super) fn with_state<T>(&self, read: impl FnOnce(&CoreRunState) -> T) -> Option<T> {
        self.state.borrow().as_ref().map(read)
    }

    /// The message asks for a file of an earlier answer.
    pub(super) fn followup_guard(&self) -> bool {
        self.followup_guard
    }
    pub(super) fn saw_tool(&self) -> bool {
        self.saw_tool.get()
    }
    pub(super) fn saw_unsafe_tool(&self) -> bool {
        self.saw_unsafe_tool.get()
    }
}

fn is_retrying(event: &EngineStreamEvent) -> bool {
    matches!(event, EngineStreamEvent::EngineRetry { status, .. } if status == "retrying")
}

/// What the timeline log keeps of an event: its type and its metadata.
fn persisted(event: &EngineStreamEvent) -> Option<(&'static str, Map<String, Value>)> {
    should_persist_engine_timeline_event(event).then(|| (event.type_name(), engine_event_timeline_metadata(event)))
}

/// What is left to do with an event after the card has it.
enum Delivery {
    Nothing,
    Question { tool_input: Value, request_id: Option<String>, session_id: Option<String> },
    Notification(Box<TaskNotification>),
}

impl Delivery {
    fn of(event: &EngineStreamEvent) -> Self {
        match event {
            EngineStreamEvent::UserInputRequest { tool_input, request_id, session_id, .. } => {
                Self::Question { tool_input: tool_input.clone(), request_id: request_id.clone(), session_id: session_id.clone() }
            }
            EngineStreamEvent::TaskNotification(notification) => Self::Notification(notification.clone()),
            _ => Self::Nothing,
        }
    }
}

impl EngineTurn {
    /// `handleInitialEngineEvent`
    pub(super) fn initial_event_sink(self: &Rc<Self>) -> EventSink {
        let this = self.clone();
        Rc::new(move |event| Promise::start(this.clone().handle_initial_engine_event(event)))
    }

    /// `handleEngineEvent`
    pub(super) fn event_sink(self: &Rc<Self>) -> EventSink {
        let this = self.clone();
        Rc::new(move |event| Promise::start(this.clone().handle_engine_event(event)))
    }

    async fn handle_initial_engine_event(self: Rc<Self>, event: EngineStreamEvent) -> Res {
        if let EngineStreamEvent::Scoped(_) = &event {
            return self.handle_engine_event(event).await;
        }
        if is_retrying(&event) && self.stream.with_state(|_| ()).is_some() {
            self.stream.reset();
        }
        self.stream.apply(&event);
        // A stale session can stream "already sent; scroll up" before the
        // post-turn guard inspects the complete answer. Keep only answer text
        // off the card here; tools, thinking, errors, and tasks still flow.
        if self.stream.followup_guard() && matches!(event, EngineStreamEvent::AssistantText(_) | EngineStreamEvent::Result(_)) {
            if let Some((kind, mut metadata)) = persisted(&event) {
                metadata.insert("suppressedBy".to_owned(), "delivery-followup-guard".into());
                self.turn.timeline(TimelineEventType::EngineEvent, Entry::default().detail(kind).metadata(Value::Object(metadata))).await;
            }
            return Ok(());
        }
        self.handle_engine_event(event).await
    }

    /// `handleEngineEvent`
    async fn handle_engine_event(self: Rc<Self>, event: EngineStreamEvent) -> Res {
        if let EngineStreamEvent::Scoped(_) = &event {
            let options = ScopedRunOptions { foreground: self.foreground.clone(), ..ScopedRunOptions::default() };
            return self.scoped_runs.apply(&event, options).await.map(|_| ());
        }
        if is_retrying(&event) {
            self.begin_answer_attempt();
        }
        let (persisted, delivery) = (persisted(&event), Delivery::of(&event));
        let suppressed = matches!(&delivery, Delivery::Notification(notification) if notification.suppress_user_delivery == Some(true));
        if let Some(run_card) = self.run_card.as_ref().filter(|_| !suppressed) {
            run_card.apply(event).await?;
        }
        if let Some((kind, metadata)) = persisted {
            self.turn.timeline(TimelineEventType::EngineEvent, Entry::default().detail(kind).metadata(Value::Object(metadata))).await;
        }
        match delivery {
            Delivery::Nothing => {}
            Delivery::Question { tool_input, request_id, session_id } => {
                if let Err(error) = self.deliver_question(tool_input, request_id.clone(), session_id).await {
                    self.delivery_failed(&error, obj! { "eventType": "user_input_request", "requestId" ?: request_id }).await;
                }
            }
            Delivery::Notification(event) if suppressed || event.settles_current_turn == Some(true) => {
                let reply_to = background_task_reply_to(&event, Some(&self.turn.normalized.message_id));
                self.finish_scoped_run(reply_to.as_deref(), &event, true).await;
            }
            Delivery::Notification(event) => self.deliver_notification(&event).await,
        }
        Ok(())
    }

    pub(super) async fn delivery_failed(&self, error: &JsError, metadata: Value) {
        let entry = Entry::outcome("error").detail(redact_core_error_detail(error)).metadata(metadata);
        self.turn.timeline(TimelineEventType::EngineEventDeliveryFailed, entry).await;
    }

    /// Whether this turn still holds its conversation.
    pub(super) fn is_current_turn(&self) -> bool {
        is_core_run_active(&self.turn.input.runtime, &self.turn.normalized.conversation_key, &self.turn.run.abort_controller)
    }

    async fn deliver_question(self: &Rc<Self>, tool_input: Value, request_id: Option<String>, session_id: Option<String>) -> Res {
        let (input, normalized) = (&self.turn.input, &self.turn.normalized);
        let (current, answered) = (self.clone(), self.clone());
        let is_current_turn: Rc<dyn Fn() -> bool> = Rc::new(move || current.is_current_turn());
        let own_split = Rc::new(move || answered.run_card.as_ref().map(split_run_card));
        deliver_core_user_input_request(UserInputRequest {
            channel: input.channel.clone(),
            runtime: input.runtime.clone(),
            chat_id: normalized.chat_id.clone(),
            tool_input,
            request_id,
            session_id,
            abort_signal: Some(self.turn.signal.clone()),
            is_current_turn: Some(is_current_turn.clone()),
            answer_active_turn: answer_active_turn(&input.bridge, &normalized.conversation_key, is_current_turn, own_split),
            conversation_key: Some(normalized.conversation_key.clone()),
            group: Some(normalized.bridge_chat_type == BridgeChatType::Group),
            reply_to: Some(normalized.message_id.clone()),
            reply_in_thread: normalized.in_thread(),
            locale: self.turn.locale,
        })
        .await
    }

    async fn finish_scoped_run(&self, reply_to: Option<&str>, event: &TaskNotification, delivery_confirmed: bool) -> bool {
        finish_scoped_run_presentation(&self.turn.input.channel, &self.turn.normalized.conversation_key, reply_to, event, delivery_confirmed).await
    }

    /// What `deliverCoreResponse` gets from this turn.
    pub(super) fn response_delivery(&self, text: String, reply_to: Option<String>) -> DeliverResponse {
        let (input, normalized) = (&self.turn.input, &self.turn.normalized);
        DeliverResponse {
            channel: input.channel.clone(),
            runtime: input.runtime.clone(),
            chat_id: normalized.chat_id.clone(),
            reply_in_thread: reply_to.is_some() && normalized.in_thread(),
            reply_to,
            text,
            state_dir: input.state_dir.clone(),
            request_output_dir: Some(self.request.output_dir.clone()),
            workspace_override: self.workspace_override.clone(),
            conversation_key: Some(normalized.conversation_key.clone()),
            group: Some(normalized.bridge_chat_type == BridgeChatType::Group),
            bridge_chat_id: Some(normalized.bridge_chat_id),
            bridge_user_id: Some(normalized.bridge_user_id),
            lark_thread_id: normalized.thread_id.clone(),
            lark_message_id: Some(normalized.message_id.clone()),
            instance_name: input.instance_name.clone(),
            send_text: true,
            // A group discussion turn speaks; it never creates or changes schedules.
            cron_mutations: if normalized.group_discussion.is_some() {
                CronMutations::Discussion
            } else if normalized.group_schedule.is_some() {
                CronMutations::Scheduled
            } else {
                CronMutations::Allowed
            },
        }
    }

    async fn deliver_notification(&self, event: &TaskNotification) {
        let normalized = &self.turn.normalized;
        let (state_dir, locale) = (&self.turn.input.state_dir, self.turn.locale);
        let body = background_task_body(event, locale);
        let reply_to = background_task_reply_to(event, Some(&normalized.message_id));
        let options = reply_options(reply_to.as_deref(), normalized.in_thread());
        let context = background_task_context(event.origin, locale);
        let header = render_core_background_task_header(locale, event.status.as_deref());
        let text = join_present([&header, context.as_deref().unwrap_or_default(), trim(&body)], "\n");
        // A background-task result is the costliest thing to lose: it arrives
        // out-of-band (possibly hours after the triggering turn) and nothing
        // retries it. Ledger it like a final answer.
        let mut obligation = None;
        if delivery_ledger_enabled() {
            obligation = record_delivery_obligation(state_dir, self.obligation(&options, text.clone())).await;
            if let Some(id) = &obligation {
                mark_delivery_attempting(state_dir, id).await;
            }
        }
        match self.show_notification(event, Notification { header, context, body, text, options }).await {
            Ok(confirmed) => {
                if let Some(id) = &obligation {
                    if confirmed {
                        mark_delivery_delivered(state_dir, id).await;
                    } else {
                        mark_delivery_failed(state_dir, id, Some("background delivery remained unconfirmed")).await;
                    }
                }
            }
            Err(error) => {
                let sealed = TaskNotification { suppress_user_delivery: Some(true), ..event.clone() };
                self.finish_scoped_run(reply_to.as_deref(), &sealed, false).await;
                if let Some(id) = &obligation {
                    mark_delivery_failed(state_dir, id, Some(&redact_core_error_detail(&error))).await;
                }
                self.delivery_failed(&error, obj! { "eventType": "task_notification" }).await;
            }
        }
    }

    pub(super) fn obligation(&self, options: &SendOptions, content: String) -> DeliveryObligationInput {
        let normalized = &self.turn.normalized;
        DeliveryObligationInput {
            channel: DeliveryChannel::Lark,
            chat_id: normalized.chat_id.clone(),
            conversation_key: Some(normalized.conversation_key.clone()),
            reply_to: options.reply_to.clone(),
            reply_in_thread: Some(options.reply_in_thread),
            content,
            allow_large_content: true,
        }
    }

    /// Whether everything the notification carries has arrived. It is shown as
    /// a card; only a file block, or a body the card cannot take, goes out as
    /// text.
    async fn show_notification(&self, event: &TaskNotification, notification: Notification) -> Res<bool> {
        let Notification { header, context, body, text, options } = notification;
        let (channel, locale) = (&self.turn.input.channel, self.turn.locale);
        let reply_to = options.reply_to.clone();
        let background = event.origin.zip(context.clone()).map(|(origin, context)| BackgroundNotice {
            origin,
            context,
            status: if event.reason.as_deref() == Some("engine_exit") { Some("interrupted".to_owned()) } else { event.status.clone() },
            command_output: event.content_kind.as_deref() == Some("command_output"),
            conversation_work: false,
        });
        let Some(mut card) = render_core_notification_card(&header, &body, locale, background.as_ref()) else {
            let text = if is_whole_response_file_block_text(&body) { body } else { text };
            let confirmed = deliver_core_response(self.response_delivery(text, reply_to.clone())).await?.ok;
            self.finish_scoped_run(reply_to.as_deref(), event, confirmed).await;
            return Ok(confirmed);
        };
        let fallback_text = join_present([&header, context.as_deref().unwrap_or_default(), &clean_card_text(&body, locale)], "\n");
        // Still deliver any files/images/tool-tags embedded in the
        // notification, then post the card carrying the text.
        let artifacts = DeliverResponse { send_text: false, ..self.response_delivery(body, reply_to.clone()) };
        let confirmed = deliver_core_response(artifacts).await?.ok;
        if (!confirmed || event.note.as_deref() == Some("artifact_delivery_unconfirmed"))
            && let Some(Value::Object(task)) = card.get_mut("appBackgroundTask")
        {
            task.insert("delivery".to_owned(), "unconfirmed".into());
        }
        if !self.finish_scoped_run(reply_to.as_deref(), event, confirmed).await {
            let chat_id = &self.turn.normalized.chat_id;
            send_core_card_with_fallback(CardWithFallback { channel, chat_id, card: card.into(), fallback_text: &fallback_text, options, locale }).await?;
        }
        Ok(confirmed)
    }
}

/// The texts of a background task's result and where it is answered.
struct Notification {
    header: String,
    context: Option<String>,
    body: String,
    text: String,
    options: SendOptions,
}
