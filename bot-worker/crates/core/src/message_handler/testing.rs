//! A scripted channel and bridge, and an injected turn.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tb_core_api::{
    AccessDecision, AccessInput, Card, CoreBridge, CoreChannel, FetchedMessage, GoalScope, MessageId, QueuePolicy, SendInput, SendOptions, ServiceRuntime,
    TurnInput, TurnResponse,
};
use tb_js::promise::LocalFuture;
use tb_js::{Deferred, Promise, Res, Value, bail, json};
use tb_media::message_normalizer::{ChatMode, IncomingMessage, NormalizedBridgeMessage, ResourceDescriptor};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::timeline_log::{TimelineEvent, parse_timeline_events, resolve_timeline_log_path};

use super::{MessageInput, handle_core_message};
use crate::turn::TurnContext;

/// Runs a test with paused time: it moves on by itself, to the next timer, when
/// nothing else is left to do. File access counts as something to do.
pub(crate) fn local(test: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        // The first lock on a thread asks another program about this process,
        // which does not stop the clock.
        let dir = TempDir::new();
        with_file_mutex(&dir.path(), async || Ok(()), FileMutexOptions::default()).await.unwrap();
        tokio::time::pause();
        test.await;
    });
}

/// Lets everything run that does not wait for a timer.
pub(crate) async fn settle() {
    sleep(1).await;
}

pub(crate) async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!("tb-core-message-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    pub fn path(&self) -> String {
        self.0.to_str().unwrap().to_owned()
    }
    pub fn write(&self, name: &str, text: &str) {
        std::fs::write(self.0.join(name), text).unwrap();
    }
    pub fn read(&self, name: &str) -> Value {
        json::parse(&std::fs::read_to_string(self.0.join(name)).unwrap()).unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) type InjectedTurn = Rc<dyn Fn(TurnContext, NormalizedBridgeMessage) -> LocalFuture<'static, Res<bool>>>;

thread_local! {
    static TURN: RefCell<Option<InjectedTurn>> = const { RefCell::new(None) };
}

/// Every message whose turn has come goes to `turn` instead of `crate::turn`.
pub(crate) fn inject_turn(turn: impl Fn(TurnContext, NormalizedBridgeMessage) -> LocalFuture<'static, Res<bool>> + 'static) {
    TURN.set(Some(Rc::new(turn)));
}

pub(super) fn injected_turn() -> Option<InjectedTurn> {
    TURN.with_borrow(Clone::clone)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sent {
    pub chat_id: String,
    pub input: SendInput,
    pub options: SendOptions,
}

/// Records what it is asked to do.
#[derive(Default)]
pub(crate) struct ScriptedChannel {
    pub sent: RefCell<Vec<Sent>>,
    pub updates: RefCell<Vec<(String, Value)>>,
    pub recalled: RefCell<Vec<String>>,
    pub outcomes: RefCell<Vec<Value>>,
    /// `release` and `ready`, with the messages in the queue at that moment.
    pub admission: RefCell<Vec<(&'static str, usize)>>,
    pub messages: RefCell<HashMap<String, String>>,
    pub defers: Cell<bool>,
    pub owns_slot: Cell<bool>,
    /// How often a conversation is still the one on the screen; always without it.
    pub steerable: Cell<Option<usize>>,
    pub stops_group_tasks: Cell<bool>,
    /// The next cards cannot be sent.
    pub refuse_cards: Cell<usize>,
    pub refuse_updates: Cell<bool>,
    pub offline: Cell<bool>,
    /// The next card waits for this before it arrives.
    pub hold_card: RefCell<Option<Promise<()>>>,
    pub hold_update: RefCell<Option<Promise<()>>>,
    pub queue: RefCell<Option<(ServiceRuntime, String)>>,
}

impl ScriptedChannel {
    pub fn texts(&self) -> Vec<String> {
        self.sent
            .borrow()
            .iter()
            .filter_map(|sent| match &sent.input {
                SendInput::Text(text) | SendInput::Markdown(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }
    pub fn cards(&self) -> Vec<Value> {
        self.sent
            .borrow()
            .iter()
            .filter_map(|sent| match &sent.input {
                SendInput::Card(card) => Some(card.body.clone()),
                _ => None,
            })
            .collect()
    }
    fn note_admission(&self, event: &'static str) {
        let waiting = self.queue.borrow().as_ref().map_or(0, |(runtime, key)| runtime.chat_queue.pending_count(key));
        self.admission.borrow_mut().push((event, waiting));
    }
}

#[async_trait(?Send)]
impl CoreChannel for ScriptedChannel {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<MessageId> {
        if self.offline.get() {
            bail!("gateway_stopped");
        }
        if matches!(input, SendInput::Card(_)) {
            if self.refuse_cards.get() > 0 {
                self.refuse_cards.set(self.refuse_cards.get() - 1);
                bail!("card refused: {}=sk-test1234567890abcdef", "api_key");
            }
            let hold = self.hold_card.borrow_mut().take();
            if let Some(hold) = hold {
                hold.await?;
            }
        }
        self.sent.borrow_mut().push(Sent { chat_id: to.to_owned(), input, options });
        Ok(format!("om_sent_{}", self.sent.borrow().len()))
    }
    async fn update_card(&self, message_id: &str, card: Card, _run_plan_refresh: bool) -> Res {
        let hold = self.hold_update.borrow_mut().take();
        if let Some(hold) = hold {
            hold.await?;
        }
        if self.refuse_updates.get() {
            bail!("patch rejected");
        }
        self.updates.borrow_mut().push((message_id.to_owned(), card.body));
        Ok(())
    }
    async fn recall_message(&self, message_id: &str) -> Res {
        self.recalled.borrow_mut().push(message_id.to_owned());
        Ok(())
    }
    fn release_message_admission(&self) {
        self.note_admission("release");
    }
    fn mark_turn_config_ready(&self) {
        self.note_admission("ready");
    }
    fn owns_message_queue_slot(&self, _chat_id: &str, _message_id: &str) -> bool {
        self.owns_slot.get()
    }
    fn should_defer_new_input(&self) -> bool {
        self.defers.get()
    }
    fn record_turn_outcome(&self, outcome: Value) {
        self.outcomes.borrow_mut().push(outcome);
    }
    async fn can_steer_conversation(&self, _chat_id: &str) -> Res<bool> {
        let left = self.steerable.get();
        self.steerable.set(left.map(|left| left.saturating_sub(1)));
        Ok(left != Some(0))
    }
    fn stop_group_task_turns(&self, _chat_id: &str, _message_id: Option<&str>) -> bool {
        self.stops_group_tasks.get()
    }
    async fn add_reaction(&self, _message_id: &str, _emoji_type: &str) -> Res<String> {
        bail!("the App has no reactions")
    }
    async fn remove_reaction(&self, _message_id: &str, _reaction_id: &str) -> Res {
        Ok(())
    }
    async fn remove_reaction_by_emoji(&self, _message_id: &str, _emoji_type: &str) -> Res<bool> {
        Ok(false)
    }
    async fn download_resource(&self, file_key: &str) -> Res<Bytes> {
        Ok(Bytes::from(format!("content-of-{file_key}")))
    }
    async fn fetch_message(&self, message_id: &str) -> Res<Option<FetchedMessage>> {
        let content = self.messages.borrow().get(message_id).cloned();
        if content.as_deref() == Some("unreadable") {
            bail!("message_unavailable");
        }
        Ok(content.map(|content| FetchedMessage {
            message_id: message_id.to_owned(),
            message_type: Some("text".into()),
            content: Some(content),
            ..Default::default()
        }))
    }
    async fn get_chat_mode(&self, _chat_id: &str) -> Res<ChatMode> {
        Ok(ChatMode::Group)
    }
}

type Access = Rc<dyn Fn(AccessInput) -> LocalFuture<'static, Res<AccessDecision>>>;

#[derive(Default)]
pub(crate) struct ScriptedBridge {
    pub checks: RefCell<Vec<AccessInput>>,
    pub access: RefCell<Option<Access>>,
    /// The conversations whose goal was cleared.
    pub cleared_goals: RefCell<Vec<String>>,
}

#[async_trait(?Send)]
impl CoreBridge for ScriptedBridge {
    async fn check_access(&self, input: AccessInput) -> Res<AccessDecision> {
        self.checks.borrow_mut().push(input.clone());
        let access = self.access.borrow().clone();
        match access {
            Some(access) => access(input).await,
            None => Ok(AccessDecision::Allow),
        }
    }
    async fn handle_authorized_message(&self, _input: TurnInput) -> Res<TurnResponse> {
        bail!("only the injected turn runs here")
    }
    async fn clear_thread_goal(&self, scope: GoalScope, _automatic: bool) -> Res<bool> {
        self.cleared_goals.borrow_mut().extend(scope.conversation_key);
        Ok(true)
    }
}

pub(crate) fn denied(text: Option<&str>) -> AccessDecision {
    AccessDecision::Reply { text: text.map(str::to_owned), single_chat_locked: false }
}

/// One Bot with a state directory of its own. Its turns are recorded; each one
/// waits for `gate` when there is one.
pub(crate) struct Fixture {
    pub state: TempDir,
    pub channel: Rc<ScriptedChannel>,
    pub bridge: Rc<ScriptedBridge>,
    pub runtime: ServiceRuntime,
    pub require_mention: Option<bool>,
    pub turns: Rc<RefCell<Vec<NormalizedBridgeMessage>>>,
    pub gate: Rc<RefCell<Option<Promise<()>>>>,
}

impl Fixture {
    pub fn new() -> Self {
        Self::with_policy(QueuePolicy::default())
    }

    pub fn with_policy(queue_policy: QueuePolicy) -> Self {
        let turns: Rc<RefCell<Vec<NormalizedBridgeMessage>>> = Rc::default();
        let gate: Rc<RefCell<Option<Promise<()>>>> = Rc::default();
        {
            let (turns, gate) = (turns.clone(), gate.clone());
            inject_turn(move |_, message| {
                turns.borrow_mut().push(message);
                let gate = gate.borrow().clone();
                Box::pin(async move {
                    if let Some(gate) = gate {
                        gate.await?;
                    }
                    Ok(true)
                })
            });
        }
        Self {
            state: TempDir::new(),
            channel: Rc::default(),
            bridge: Rc::default(),
            runtime: ServiceRuntime { queue_policy, ..ServiceRuntime::new(None) },
            require_mention: None,
            turns,
            gate,
        }
    }

    pub fn deny(&self, text: Option<&str>) {
        let decision = denied(text);
        *self.bridge.access.borrow_mut() = Some(Rc::new(move |_| {
            let decision = decision.clone();
            Box::pin(async move { Ok(decision) })
        }));
    }

    /// Hands the message to the core at once.
    pub fn send(&self, message: IncomingMessage) -> Promise<bool> {
        Promise::start(handle_core_message(MessageInput {
            channel: self.channel.clone(),
            bridge: self.bridge.clone(),
            runtime: self.runtime.clone(),
            state_dir: self.state.path(),
            instance_name: None,
            message,
            require_mention_in_group: self.require_mention,
            workspace_override: None,
        }))
    }

    /// Keeps the conversation busy until the result is resolved.
    pub async fn occupy(&self, key: &str) -> Deferred<()> {
        let (gate, entered) = (Deferred::new(), Deferred::new());
        let (wait, started) = (gate.promise(), entered.clone());
        drop(self.runtime.chat_queue.enqueue(
            key,
            move || async move {
                started.resolve(());
                wait.await
            },
            Default::default(),
        ));
        entered.promise().await.unwrap();
        gate
    }

    pub fn turn_texts(&self) -> Vec<String> {
        self.turns.borrow().iter().map(|turn| turn.text.clone()).collect()
    }

    pub fn timeline(&self) -> Vec<TimelineEvent> {
        parse_timeline_events(&std::fs::read_to_string(resolve_timeline_log_path(&self.state.path())).unwrap_or_default())
    }

    /// `type outcome detail` of each event of this message, without `None`.
    pub fn events_of(&self, message_id: &str) -> Vec<String> {
        let of_message = |event: &TimelineEvent| metadata(event, "messageId") == json!(message_id);
        self.timeline().iter().filter(|event| of_message(event)).map(summary).collect()
    }

    pub fn event(&self, summary_text: &str) -> TimelineEvent {
        let timeline = self.timeline();
        let found = timeline.iter().find(|event| summary(event) == summary_text);
        found.unwrap_or_else(|| panic!("no {summary_text:?} in {:#?}", timeline.iter().map(summary).collect::<Vec<_>>())).clone()
    }
}

pub(crate) fn summary(event: &TimelineEvent) -> String {
    let parts = [Some(event.kind.as_str()), event.outcome.as_deref(), event.detail.as_deref()];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" | ")
}

pub(crate) fn metadata(event: &TimelineEvent, key: &str) -> Value {
    event.metadata.as_ref().and_then(|metadata| metadata.get(key)).cloned().unwrap_or_default()
}

pub(crate) fn message(id: &str, content: &str) -> IncomingMessage {
    IncomingMessage {
        message_id: id.into(),
        chat_id: "oc_chat".into(),
        chat_type: "p2p".into(),
        sender_id: "ou_user".into(),
        content: Some(content.into()),
        raw_content_type: Some("text".into()),
        ..Default::default()
    }
}

pub(crate) fn group_message(id: &str, content: &str, mentioned_bot: bool) -> IncomingMessage {
    IncomingMessage { chat_id: "oc_group".into(), chat_type: "group".into(), mentioned_bot, ..message(id, content) }
}

pub(crate) fn with_image(message: IncomingMessage, key: &str) -> IncomingMessage {
    let image = ResourceDescriptor { kind: "image".into(), file_key: Some(key.into()), ..Default::default() };
    IncomingMessage { resources: vec![image], ..message }
}
