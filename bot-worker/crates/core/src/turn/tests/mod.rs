//! One Bot with a scripted channel, bridge and run card and a state directory
//! of its own. Each file holds the cases of one part of a turn; the names in
//! their comments are the test files of the original.
mod access;
mod background;
mod delivery;
mod ending;
mod goals;
mod input;
mod media;
mod repair;
mod replay;
mod streamed;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tb_core_api::{
    AccessDecision, AccessInput, BoundConversation, BridgeSteer, BridgeUpdateGoal, Card, CoreBridge, CoreChannel, GoalScope, MessageId, SendInput, SendOptions,
    ServiceRuntime, TurnInput, TurnResponse, receipt_deferred,
};
use tb_engine_api::{AdapterResponse, EngineStreamEvent, ThreadGoalResponse};
use tb_js::promise::LocalFuture;
use tb_js::{JsError, Promise, Res, Value, bail, json, path};
use tb_media::message_normalizer::{ChatMode, IncomingMessage, NormalizedBridgeMessage, normalize_core_message};
use tb_state::delivery_obligation_store::{DeliveryObligationRecord, read_delivery_obligations};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::timeline_log::{parse_timeline_events, resolve_timeline_log_path};
use tb_state::usage_store::{UsageStore, UsageTotals};

use super::{TurnContext, TurnHooks, run_normalized_core_message_with};
use crate::run_card::{AnswerScope, FinishOptions, RunCardController, RunCardInput, RunFinishReason, RunFinishResult, RunPhase};

const CHAT: &str = "oc_chat";
const KEY: &str = "lark:oc_chat";

/// Runs a test with paused time: it moves on by itself, to the next timer, when
/// nothing else is left to do. File access counts as something to do.
fn local(test: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        // The first lock on a thread asks another program about this process,
        // which does not stop the clock.
        let dir = TempDir::new();
        with_file_mutex(&dir.path("lock"), async || Ok(()), FileMutexOptions::default()).await.unwrap();
        tokio::time::pause();
        // Of paused time: a test that waits for nothing fails instead of hanging.
        tokio::time::timeout(Duration::from_secs(365 * 24 * 60 * 60), test).await.expect("the test hangs");
    });
}

/// Lets everything run that does not wait for a timer.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!("tb-core-turn-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
    /// A folder in this one whose path has this length.
    fn within(&self, length: usize) -> Self {
        let name = "0".repeat(length - self.folder().len() - 1);
        std::fs::create_dir(self.0.join(&name)).unwrap();
        Self(self.0.join(name))
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }
    fn folder(&self) -> String {
        self.0.to_str().unwrap().to_owned()
    }
    /// Writes a file with its folder and returns its path.
    fn write(&self, name: &str, content: impl AsRef<[u8]>) -> String {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        self.path(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `expect.objectContaining` at every level.
fn matches(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => expected.iter().all(|(key, value)| actual.get(key).is_some_and(|actual| matches(actual, value))),
        (Value::Number(actual), Value::Number(expected)) => actual.as_f64() == expected.as_f64(),
        _ => actual == expected,
    }
}

type SendGate = Rc<dyn Fn(&SendInput) -> Option<Promise<()>>>;

/// Records what it is asked to do.
#[derive(Default)]
struct ScriptedChannel {
    sent: RefCell<Vec<(String, SendInput, SendOptions)>>,
    recalled: RefCell<Vec<String>>,
    /// The contents a sent card got later.
    updates: RefCell<Vec<String>>,
    outcomes: RefCell<Vec<Value>>,
    defers: Cell<bool>,
    /// What a message waits for before it arrives; a rejection refuses it.
    gate: RefCell<Option<SendGate>>,
    download_fails: RefCell<Option<JsError>>,
    prepared: RefCell<Option<Res<BoundConversation>>>,
    group_workspaces: RefCell<Vec<String>>,
}

impl ScriptedChannel {
    fn refuse(&self, refused: impl Fn(&SendInput) -> bool + 'static) {
        self.gate.replace(Some(Rc::new(move |input| refused(input).then(|| Promise::rejected(JsError::new("send failed"))))));
    }

    /// Texts and Markdown in the order they were sent.
    fn texts(&self) -> Vec<String> {
        let text = |input: &SendInput| match input {
            SendInput::Text(text) | SendInput::Markdown(text) => Some(text.clone()),
            _ => None,
        };
        self.sent.borrow().iter().filter_map(|(_, input, _)| text(input)).collect()
    }

    fn cards(&self) -> Vec<String> {
        let card = |input: &SendInput| match input {
            SendInput::Card(card) => Some(card.body.to_string()),
            _ => None,
        };
        self.sent.borrow().iter().filter_map(|(_, input, _)| card(input)).collect()
    }

    /// `(kind, name, content)` of every attachment.
    fn media(&self) -> Vec<(&'static str, Option<String>, String)> {
        let media = |input: &SendInput| match input {
            SendInput::Media { kind, source, file_name, .. } => Some((kind.as_str(), file_name.clone(), String::from_utf8_lossy(source).into_owned())),
            _ => None,
        };
        self.sent.borrow().iter().filter_map(|(_, input, _)| media(input)).collect()
    }

    fn files(&self) -> Vec<String> {
        self.media().into_iter().filter_map(|(_, name, _)| name).collect()
    }
}

#[async_trait(?Send)]
impl CoreChannel for ScriptedChannel {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<MessageId> {
        let gate = self.gate.borrow().clone().and_then(|gate| gate(&input));
        if let Some(gate) = gate {
            gate.await?;
        }
        self.sent.borrow_mut().push((to.to_owned(), input, options));
        Ok(format!("sent_{}", self.sent.borrow().len()))
    }
    async fn update_card(&self, _message_id: &str, card: Card, _run_plan_refresh: bool) -> Res {
        self.updates.borrow_mut().push(card.body.to_string());
        Ok(())
    }
    async fn recall_message(&self, message_id: &str) -> Res {
        self.recalled.borrow_mut().push(message_id.to_owned());
        Ok(())
    }
    fn should_defer_new_input(&self) -> bool {
        self.defers.get()
    }
    async fn prepare_conversation(&self, _chat_id: &str) -> Res<Option<BoundConversation>> {
        self.prepared.borrow().clone().transpose()
    }
    async fn group_workspaces(&self, _conversation_id: &str) -> Res<Vec<String>> {
        Ok(self.group_workspaces.borrow().clone())
    }
    fn record_turn_outcome(&self, outcome: Value) {
        self.outcomes.borrow_mut().push(outcome);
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
        match self.download_fails.borrow().clone() {
            Some(error) => Err(error),
            None => Ok(Bytes::from(format!("content of {file_key}"))),
        }
    }
    async fn get_chat_mode(&self, _chat_id: &str) -> Res<ChatMode> {
        Ok(ChatMode::Group)
    }
}

type Answer = Rc<dyn Fn(TurnInput) -> LocalFuture<'static, Res<TurnResponse>>>;

/// Gives the scripted answers one after the other, the last one again and again.
#[derive(Default)]
struct ScriptedBridge {
    answers: RefCell<VecDeque<Answer>>,
    inputs: RefCell<Vec<TurnInput>>,
    denied: RefCell<Option<AccessDecision>>,
    checks: RefCell<Vec<AccessInput>>,
    steers: Cell<bool>,
    /// Whether the engine tells when it took a steered message.
    reports_adoption: Cell<bool>,
    steered: RefCell<Vec<BridgeSteer>>,
    /// The saved goal of the session; without one it cannot be read.
    goal: RefCell<Option<ThreadGoalResponse>>,
    goal_updates: RefCell<Vec<BridgeUpdateGoal>>,
    goals_cleared: Cell<usize>,
}

impl ScriptedBridge {
    fn turns(&self) -> usize {
        self.inputs.borrow().len()
    }
    fn input(&self, index: usize) -> TurnInput {
        self.inputs.borrow()[index].clone()
    }
}

#[async_trait(?Send)]
impl CoreBridge for ScriptedBridge {
    async fn check_access(&self, input: AccessInput) -> Res<AccessDecision> {
        self.checks.borrow_mut().push(input);
        Ok(self.denied.borrow().clone().unwrap_or(AccessDecision::Allow))
    }
    async fn handle_authorized_message(&self, input: TurnInput) -> Res<TurnResponse> {
        self.inputs.borrow_mut().push(input.clone());
        let answer = {
            let mut answers = self.answers.borrow_mut();
            if answers.len() > 1 { answers.pop_front() } else { answers.front().cloned() }
        };
        answer.expect("no answer was scripted")(input).await
    }
    fn supports_steering(&self) -> bool {
        self.steers.get()
    }
    fn supports_steer_outcome(&self) -> bool {
        self.reports_adoption.get()
    }
    async fn steer_active_turn(&self, input: BridgeSteer) -> Res<bool> {
        self.steered.borrow_mut().push(input);
        Ok(true)
    }
    async fn get_thread_goal(&self, _scope: GoalScope) -> Res<ThreadGoalResponse> {
        self.goal.borrow().clone().ok_or_else(|| JsError::new("unsupported goal API"))
    }
    async fn update_thread_goal(&self, input: BridgeUpdateGoal) -> Res<ThreadGoalResponse> {
        self.goal_updates.borrow_mut().push(input);
        Ok(self.goal.borrow().clone().unwrap_or_default())
    }
    async fn clear_thread_goal(&self, _scope: GoalScope, _automatic: bool) -> Res<bool> {
        self.goals_cleared.set(self.goals_cleared.get() + 1);
        Ok(true)
    }
}

/// Keeps the text of the current attempt like the real card, and writes down
/// every call as `name: text`.
#[derive(Default)]
struct ScriptedCard {
    calls: RefCell<Vec<String>>,
    text: RefCell<String>,
    events: RefCell<Vec<EngineStreamEvent>>,
    options: RefCell<Option<FinishOptions>>,
    /// The channel takes no more updates of the card.
    hidden: Cell<bool>,
    finish_fails: Cell<bool>,
}

impl ScriptedCard {
    fn note(&self, call: &str, text: &str) {
        self.calls.borrow_mut().push(if text.is_empty() { call.to_owned() } else { format!("{call}: {text}") });
    }
    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
    /// The calls of these names.
    fn only(&self, names: &[&str]) -> Vec<String> {
        self.calls().into_iter().filter(|call| names.contains(&call.split(": ").next().unwrap_or_default())).collect()
    }
    fn last(&self) -> String {
        self.calls().pop().unwrap_or_default()
    }
    fn shown(&self) -> RunFinishResult {
        let (shown, reason) = if self.hidden.get() { (false, RunFinishReason::UpdateFailed) } else { (true, RunFinishReason::Fit) };
        RunFinishResult { shown, notice_shown: None, progress_shown: None, unpublished_progress: None, backup_attempted: false, reason }
    }
}

#[async_trait(?Send)]
impl RunCardController for ScriptedCard {
    fn apply(&self, event: EngineStreamEvent) -> Promise<()> {
        match &event {
            EngineStreamEvent::AssistantText(text) if text.delta => self.text.borrow_mut().push_str(&text.text),
            EngineStreamEvent::AssistantText(text) => *self.text.borrow_mut() = text.text.clone(),
            _ => {}
        }
        self.events.borrow_mut().push(event);
        Promise::resolved(())
    }
    fn set_phase(&self, phase: RunPhase) {
        self.note("phase", &format!("{phase:?}"));
    }
    async fn split_continuation(&self, anchor: Option<tb_core_api::ContinuationAnchor>) -> Res {
        self.note("split", &anchor.and_then(|anchor| anchor.after_action_id).unwrap_or_default());
        Ok(())
    }
    fn begin_answer_attempt(&self) {
        self.text.borrow_mut().clear();
        self.note("attempt", "");
    }
    fn resolve_final_text(&self, text: &str, _scope: Option<AnswerScope>) -> String {
        if text.is_empty() { self.text.borrow().clone() } else { text.to_owned() }
    }
    async fn begin_delivery(&self, text: &str) -> Res<RunFinishResult> {
        self.note("delivering", text);
        Ok(self.shown())
    }
    async fn finish(&self, text: &str, options: FinishOptions) -> Res<RunFinishResult> {
        self.note("done", text);
        self.options.replace(Some(options));
        if self.finish_fails.get() { Err(JsError::new("card update failed")) } else { Ok(self.shown()) }
    }
    async fn fail_delivery(&self, text: &str, error_text: &str) -> Res<RunFinishResult> {
        self.note("not delivered", &format!("{text} / {error_text}"));
        Ok(self.shown())
    }
    async fn finish_partial(&self, text: &str, error_text: &str) -> Res<RunFinishResult> {
        self.note("partial", &format!("{text} / {error_text}"));
        Ok(self.shown())
    }
    async fn fail(&self, text: &str) -> Res<bool> {
        self.note("failed", text);
        Ok(!self.text.borrow().is_empty())
    }
    async fn interrupt(&self, text: Option<&str>) -> Res {
        self.note("interrupted", text.unwrap_or_default());
        Ok(())
    }
    fn set_goal_objective(&self, objective: &str) {
        self.note("goal", objective);
    }
    async fn discard(&self, withdrawn: bool) -> Res {
        self.note("discarded", if withdrawn { "withdrawn" } else { "not admitted" });
        Ok(())
    }
    async fn idle_timeout(&self, minutes: f64) -> Res {
        self.note("idle", &minutes.to_string());
        Ok(())
    }
    async fn runtime_limit(&self, minutes: f64) -> Res {
        self.note("limit", &minutes.to_string());
        Ok(())
    }
}

struct Bot {
    dir: TempDir,
    channel: Rc<ScriptedChannel>,
    bridge: Rc<ScriptedBridge>,
    card: Rc<ScriptedCard>,
    /// What each run card was created with.
    cards: Rc<RefCell<Vec<RunCardInput>>>,
    runtime: ServiceRuntime,
    hooks: TurnHooks,
    workspace_override: Option<String>,
}

impl Bot {
    fn new(config: Value) -> Self {
        let dir = TempDir::new();
        dir.write("config.json", config.to_string());
        let (card, cards): (Rc<ScriptedCard>, Rc<RefCell<Vec<RunCardInput>>>) = Default::default();
        let mut bot = Self {
            dir,
            channel: Rc::default(),
            bridge: Rc::default(),
            card: card.clone(),
            cards: cards.clone(),
            runtime: ServiceRuntime::new(None),
            hooks: TurnHooks::default(),
            workspace_override: None,
        };
        bot.hooks.create_run_card = Some(Rc::new(move |input| {
            cards.borrow_mut().push(input);
            let card: crate::run_card::RunCard = card.clone();
            Box::pin(async move { Ok(Some(card)) })
        }));
        bot
    }

    fn codex() -> Self {
        Self::new(json!({ "engine": "codex" }))
    }
    /// May send files of its workspace only. In the App a Bot with full access
    /// may send any file.
    fn confined() -> Self {
        let bot = Self::codex();
        bot.dir.write("bot.env", "TAROBOT_ALLOW_ANY_FILE_PATH=0\n");
        bot
    }
    fn claude() -> Self {
        Self::new(json!({ "engine": "claude", "locale": "en" }))
    }

    /// The channel can show no live card.
    fn without_card(mut self) -> Self {
        self.hooks.create_run_card = Some(Rc::new(|_| Box::pin(async { Ok(None) })));
        self
    }

    fn state_dir(&self) -> String {
        path::dirname(&self.dir.path("config.json")).to_owned()
    }

    /// The engine's next answer.
    fn answer<Fut: Future<Output = Res<TurnResponse>> + 'static>(&self, answer: impl Fn(TurnInput) -> Fut + 'static) {
        self.bridge.answers.borrow_mut().push_back(Rc::new(move |input| Box::pin(answer(input))));
    }
    fn says(&self, answer: impl Into<String>) {
        let answer = said(answer);
        self.answer(move |_| std::future::ready(Ok(answer.clone())));
    }
    fn fails(&self, error: JsError) {
        self.answer(move |_| std::future::ready(Err(error.clone())));
    }

    async fn run(&self, message: IncomingMessage) -> Res<bool> {
        self.run_normalized(normalize_core_message(message, false).unwrap()).await
    }
    async fn run_normalized(&self, message: NormalizedBridgeMessage) -> Res<bool> {
        let input = TurnContext {
            channel: self.channel.clone(),
            bridge: self.bridge.clone(),
            runtime: self.runtime.clone(),
            state_dir: self.state_dir(),
            instance_name: None,
            require_mention_in_group: None,
            workspace_override: self.workspace_override.clone(),
        };
        run_normalized_core_message_with(&input, &message, self.hooks.clone()).await
    }
    /// The turn of an ordinary message, from its start to its end.
    async fn ask(&self, text: &str) {
        assert!(self.run(message("om_1", text)).await.unwrap());
        assert!(self.runtime.active_runs.get(KEY).is_none(), "the turn left its slot claimed");
    }

    fn timeline(&self) -> Vec<Value> {
        let log = std::fs::read_to_string(resolve_timeline_log_path(&self.state_dir())).unwrap_or_default();
        parse_timeline_events(&log).iter().map(|event| json!(event)).collect()
    }
    fn logged(&self, expected: Value) -> bool {
        let timeline = self.timeline();
        let found = timeline.iter().any(|event| matches(event, &expected));
        if !found {
            // Tells why an assertion failed; the output of a passed test is hidden.
            eprintln!("not logged: {expected}\n{}", timeline.iter().map(Value::to_string).collect::<Vec<_>>().join("\n"));
        }
        found
    }
    fn outcomes(&self) -> Vec<Value> {
        self.channel.outcomes.borrow().clone()
    }
    async fn obligations(&self) -> Vec<DeliveryObligationRecord> {
        read_delivery_obligations(&self.state_dir()).await
    }
    async fn usage(&self) -> UsageTotals {
        UsageStore::new(&self.state_dir()).load().await.unwrap().totals
    }
}

fn message(id: &str, text: &str) -> IncomingMessage {
    IncomingMessage {
        message_id: id.to_owned(),
        chat_id: CHAT.to_owned(),
        chat_type: "p2p".to_owned(),
        sender_id: "ou_user".to_owned(),
        content: Some(text.to_owned()),
        raw_content_type: Some("text".to_owned()),
        ..IncomingMessage::default()
    }
}

fn group_message(id: &str, text: &str) -> IncomingMessage {
    IncomingMessage { chat_type: "group".to_owned(), mentioned_bot: true, ..message(id, text) }
}

fn said(text: impl Into<String>) -> TurnResponse {
    AdapterResponse { text: text.into(), ..AdapterResponse::default() }.into()
}

/// An answer with `{ inputTokens, outputTokens, … }`.
fn metered(text: &str, usage: Value) -> TurnResponse {
    let usage = serde_json::from_value(usage).unwrap();
    AdapterResponse { text: text.to_owned(), usage: Some(usage), ..AdapterResponse::default() }.into()
}

/// Reports an event of the engine's stream and waits until it is taken.
async fn report(input: &TurnInput, event: Value) {
    let event: EngineStreamEvent = serde_json::from_value(event).unwrap();
    input.on_engine_event.as_ref().unwrap()(event).await.unwrap();
}

async fn stream(input: &TurnInput, text: &str) {
    report(input, json!({ "type": "assistant_text", "text": text, "delta": true })).await;
}

fn is_media(input: &SendInput) -> bool {
    matches!(input, SendInput::Media { .. })
}
