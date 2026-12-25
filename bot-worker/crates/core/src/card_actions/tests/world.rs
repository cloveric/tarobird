//! A scripted App conversation: what the card actions send, ask and start is
//! recorded in the shape that `vectors/card-actions.ts` records.
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

use async_trait::async_trait;
use bytes::Bytes;
use tb_core_api::{
    AccessDecision, AccessInput, ActiveRun, Bridge, BridgeSteer, Card, CardActionEvent, Channel, ContinuationAnchor, CoreBridge, CoreChannel, InactiveQuestion,
    SendInput, SendOptions, ServiceRuntime, TurnInput, TurnResponse,
};
use tb_engine_api::errors::{turn_cancelled, with_failed_turn_usage};
use tb_engine_api::{
    AdapterResponse, AdapterUsage, ApprovalDecision, ApprovalRequest, Engine, EngineStreamEvent, ExternalSession, Locale, StopBackground, StopBackgroundResult,
};
use tb_js::promise::LocalFuture;
use tb_js::{AbortController, Deferred, JsError, Map, Promise, Res, Value, json, obj};
use tb_media::message_normalizer::ChatMode;

use crate::run_card::{AnswerScope, CreateRunCard, FinishOptions, RunCardController, RunFinishReason, RunFinishResult, RunPhase};

use super::super::{ApprovalInput, CardActionInput, connect_core_approvals, handle_core_card_action, request_core_approval};

pub const KEY: &str = "lark:oc_chat";

/// One thread with a stopped clock: it moves on once nothing else can run.
pub fn local<T>(work: impl Future<Output = T>) -> T {
    // The stores ask `ps` once per thread who this process is and keep the
    // promise. A stopped clock does not wait for a child process, and a runtime
    // that ends too early would leave that promise open for the next one.
    thread_local!(static KNOWN: () = {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let me = i64::from(std::process::id());
        tokio::task::LocalSet::new().block_on(&runtime, async { tb_state::process_epoch::read_process_epoch(me).await });
    });
    KNOWN.with(|()| ());
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

/// Until everything that was started waits for something new.
pub async fn quiet() {
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
}

pub struct Temp(pub String);

impl Temp {
    pub fn new() -> Self {
        let path = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("tb-card-actions-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(path.join("workspace")).unwrap();
        Self(tb_js::path::plain(path).to_string_lossy().into_owned())
    }
    pub fn write(&self, name: &str, value: &Value) {
        std::fs::write(tb_js::path::join(&[&self.0, name]), json::stringify(value)).unwrap();
    }
    pub fn read(&self, name: &str) -> Option<Value> {
        json::parse(&std::fs::read_to_string(tb_js::path::join(&[&self.0, name])).ok()?).ok()
    }
    /// The timeline without its times.
    pub fn timeline(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(tb_js::path::join(&[&self.0, "timeline.log.jsonl"])).unwrap_or_default();
        text.lines()
            .map(|line| {
                let mut entry = json::parse(line).unwrap();
                entry.as_object_mut().unwrap().shift_remove("timestamp");
                entry
            })
            .collect()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Default)]
pub struct Calls(Rc<RefCell<Vec<Value>>>);

impl Calls {
    pub fn push(&self, call: Value) {
        self.0.borrow_mut().push(call);
    }
    pub fn take(&self) -> Vec<Value> {
        self.0.take()
    }
    /// The calls of one kind.
    pub fn of(&self, kind: &str) -> Vec<Value> {
        self.0.borrow().iter().filter(|call| call.get(kind).is_some()).cloned().collect()
    }
    /// The last card shown on a message, as JSON.
    pub fn card(&self, message_id: &str) -> String {
        let calls = self.0.borrow();
        let shown =
            |call: &&Value| call.get("update").or(call.get("id")).and_then(Value::as_str) == Some(message_id) && call.get("failed") != Some(&Value::Bool(true));
        let call = calls.iter().rev().find(shown).unwrap_or_else(|| panic!("no card {message_id}"));
        json::stringify(call.get("card").or(call.pointer("/input/card")).unwrap_or(&Value::Null))
    }
}

/// What waits until a step of the test lets it go on.
#[derive(Clone, Default)]
pub struct Holds(Rc<RefCell<Vec<(String, Deferred<()>)>>>);

impl Holds {
    pub fn hold(&self, name: &str) -> Promise<()> {
        let release = Deferred::new();
        self.0.borrow_mut().push((name.to_owned(), release.clone()));
        release.promise()
    }
    /// Lets one go on, or all of them.
    pub fn release(&self, name: Option<&str>) {
        let released: Vec<_> = self.0.borrow_mut().extract_if(.., |(held, _)| name.is_none_or(|name| name == held)).collect();
        for (_, release) in released {
            release.resolve(());
        }
    }
}

type Before = Rc<dyn Fn(&Value) -> Option<LocalFuture<'static, Res>>>;

/// Runs with each call before it takes effect; its future holds the call.
#[derive(Clone, Default)]
pub struct Hook(Rc<RefCell<Option<Before>>>);

impl Hook {
    pub fn set(&self, hook: impl Fn(&Value) -> Option<LocalFuture<'static, Res>> + 'static) {
        *self.0.borrow_mut() = Some(Rc::new(hook));
    }
    async fn run(&self, call: &Value) -> Res {
        let hook = self.0.borrow().clone();
        match hook.and_then(|hook| hook(call)) {
            Some(work) => work.await,
            None => Ok(()),
        }
    }
}

pub struct TestChannel {
    pub calls: Calls,
    pub hook: Hook,
    pub fail_sends: Vec<u64>,
    pub fail_updates: Vec<u64>,
    /// The answers of `canSteerConversation`; the last one stays.
    pub can_steer: Vec<bool>,
    pub group_chat: bool,
    sends: Cell<u64>,
    updates: Cell<u64>,
    steer_checks: Cell<usize>,
    serial: Rc<Cell<u64>>,
}

pub fn card_body(card: &Card) -> Value {
    card.body.clone()
}

#[async_trait(?Send)]
impl CoreChannel for TestChannel {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<String> {
        self.sends.set(self.sends.get() + 1);
        let failed = self.fail_sends.contains(&self.sends.get());
        let id = (!failed).then(|| {
            self.serial.set(self.serial.get() + 1);
            format!("m{}", self.serial.get())
        });
        let input = match input {
            SendInput::Text(text) => obj! { "text": text },
            SendInput::Markdown(markdown) => obj! { "markdown": markdown },
            SendInput::Card(card) => obj! { "card": card_body(&card) },
            _ => obj! { "other": true },
        };
        let options = obj! { "replyTo" ?: options.reply_to, "replyInThread" ?: options.reply_in_thread.then_some(true) };
        let call = obj! { "send": to, "input": input, "options": options, "id" ?: id.clone() };
        self.calls.push(call.clone());
        self.hook.run(&call).await?;
        id.ok_or_else(|| JsError::new("fixture send failure"))
    }
    async fn update_card(&self, message_id: &str, card: Card, _run_plan_refresh: bool) -> Res {
        self.updates.set(self.updates.get() + 1);
        let failed = self.fail_updates.contains(&self.updates.get());
        let call = obj! { "update": message_id, "card": card_body(&card), "failed": failed };
        self.calls.push(call.clone());
        self.hook.run(&call).await?;
        if failed { Err(JsError::new("fixture update failure")) } else { Ok(()) }
    }
    async fn recall_message(&self, message_id: &str) -> Res {
        self.calls.push(obj! { "recall": message_id });
        Ok(())
    }
    async fn add_reaction(&self, _: &str, _: &str) -> Res<String> {
        Err(JsError::new("unexpected reaction"))
    }
    async fn remove_reaction(&self, _: &str, _: &str) -> Res {
        Err(JsError::new("unexpected reaction"))
    }
    async fn remove_reaction_by_emoji(&self, _: &str, _: &str) -> Res<bool> {
        Err(JsError::new("unexpected reaction"))
    }
    async fn download_resource(&self, _: &str) -> Res<Bytes> {
        Ok(Bytes::new())
    }
    async fn close_inactive_question(&self, input: InactiveQuestion) -> Res<bool> {
        self.calls.push(obj! { "closeInactiveQuestion": obj! {
            "chatId": input.chat_id, "messageId": input.message_id, "requestId": input.request_id, "card": card_body(&input.card),
        } });
        Ok(true)
    }
    async fn get_chat_mode(&self, _: &str) -> Res<ChatMode> {
        Ok(if self.group_chat { ChatMode::Group } else { ChatMode::P2p })
    }
    async fn can_steer_conversation(&self, _: &str) -> Res<bool> {
        self.hook.run(&obj! { "canSteer": true }).await?;
        let check = self.steer_checks.replace(self.steer_checks.get() + 1);
        Ok(self.can_steer.get(check).or(self.can_steer.last()).copied().unwrap_or(true))
    }
}

/// What the engine does in one turn.
#[derive(Clone, Default)]
pub struct Script {
    /// Engine events, and `approve` (a request), `hold` (a name) or `hang`.
    pub events: Vec<Value>,
    pub text: Option<String>,
    pub error: Option<JsError>,
    pub usage: Option<AdapterUsage>,
}

type Steer = Rc<dyn Fn(BridgeSteer) -> LocalFuture<'static, Res<bool>>>;
type RunTurn = Rc<dyn Fn(TurnInput) -> LocalFuture<'static, Res<TurnResponse>>>;

#[derive(Default)]
pub struct TestBridge {
    pub calls: Calls,
    /// `Err` is a refusal: `(deny, text)`.
    pub access: RefCell<Option<(bool, Option<String>)>>,
    pub on_access: RefCell<Option<Rc<dyn Fn()>>>,
    pub scripts: RefCell<Vec<Script>>,
    pub validated: Option<Value>,
    pub external: Vec<ExternalSession>,
    pub background: StopBackgroundResult,
    /// Replaces the scripts.
    pub run_turn: RefCell<Option<RunTurn>>,
    pub steer: RefCell<Option<Steer>>,
    pub holds: Holds,
}

#[async_trait(?Send)]
impl CoreBridge for TestBridge {
    async fn check_access(&self, input: AccessInput) -> Res<AccessDecision> {
        self.calls.push(obj! { "checkAccess": obj! {
            "chatId": input.chat_id, "conversationChatId" ?: input.conversation_chat_id, "userId": input.user_id, "chatType": input.chat_type,
            "messageThreadId" ?: input.message_thread_id, "conversationKey" ?: input.conversation_key, "locale" ?: input.locale.map(Locale::as_str),
        } });
        let on_access = self.on_access.borrow().clone();
        if let Some(on_access) = on_access {
            on_access();
        }
        Ok(match self.access.borrow().clone() {
            None => AccessDecision::Allow,
            Some((true, text)) => AccessDecision::Deny { text, single_chat_locked: false },
            Some((false, text)) => AccessDecision::Reply { text, single_chat_locked: false },
        })
    }
    async fn handle_authorized_message(&self, input: TurnInput) -> Res<TurnResponse> {
        self.calls.push(obj! {
            "turn": obj! {
                "disableRuntimeTimeout": input.disable_runtime_timeout, "chatId": input.chat_id, "userId": input.user_id, "chatType": input.chat_type.as_str(),
                "conversationKey" ?: input.conversation_key.as_deref(), "locale" ?: input.locale.map(Locale::as_str), "text": input.text.as_str(), "files": input.files.clone(),
                "requestOutputDir" ?: input.request_output_dir.as_deref(), "workspaceOverride" ?: input.workspace_override.as_deref(),
            },
            "instructions": if input.instructions.is_some() { "string" } else { "undefined" },
            "turnInstructions": input.turn_instructions.as_deref(),
        });
        let run_turn = self.run_turn.borrow().clone();
        if let Some(run_turn) = run_turn {
            return run_turn(input).await;
        }
        let script = if self.scripts.borrow().is_empty() { Script::default() } else { self.scripts.borrow_mut().remove(0) };
        for event in script.events {
            if let Some(request) = event.get("approve") {
                let decision = input.on_approval_request.as_ref().unwrap()(request_of(request)).await?;
                self.calls.push(obj! { "decided": decision_value(&Ok(decision)) });
            } else if let Some(name) = event.get("hold").and_then(Value::as_str) {
                self.holds.hold(name).await?;
            } else if event.get("hang").is_some() {
                input.abort_signal.as_ref().unwrap().cancelled().await;
                return Err(turn_cancelled("stopped by user"));
            } else if let Some(on_event) = &input.on_engine_event {
                on_event(event_of(event)).await?;
            }
        }
        match script.error {
            Some(error) => Err(with_failed_turn_usage(error, script.usage.as_ref())),
            None => Ok(AdapterResponse { text: script.text.unwrap_or_else(|| "Done".to_owned()), usage: script.usage, ..AdapterResponse::default() }.into()),
        }
    }
    async fn validate_codex_thread(&self, session_id: &str, workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        let options = workspace_override.map(|path| obj! { "workspaceOverride": path });
        self.calls.push(obj! { "validate": session_id, "options" ?: options });
        let found = self.validated.clone().ok_or_else(|| JsError::new("unknown session"))?;
        Ok(Some(serde_json::from_value(found)?))
    }
    async fn list_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        self.calls.push(obj! { "listExternalSessions": obj! { "cwd" ?: cwd, "limit" ?: limit } });
        Ok(self.external.clone())
    }
    async fn stop_background_work(&self, chat_id: i64, conversation_key: &str, options: StopBackground) -> Res<StopBackgroundResult> {
        self.calls.push(obj! { "stopBackgroundWork": obj! {
            "chatId": chat_id, "conversationKey": conversation_key, "scope" ?: options.scope, "locale" ?: options.locale.map(Locale::as_str),
        } });
        Ok(self.background.clone())
    }
    fn supports_steering(&self) -> bool {
        self.steer.borrow().is_some()
    }
    async fn steer_active_turn(&self, input: BridgeSteer) -> Res<bool> {
        let steer = self.steer.borrow().clone();
        match steer {
            Some(steer) => steer(input).await,
            None => Ok(false),
        }
    }
}

/// `{ engine, toolName, toolInput, workerName }`
pub fn request_of(request: &Value) -> ApprovalRequest {
    let text = |key: &str| request.get(key).and_then(Value::as_str);
    ApprovalRequest {
        engine: Engine::from_name(text("engine").unwrap()).unwrap(),
        tool_name: text("toolName").unwrap().to_owned(),
        tool_input: request.get("toolInput").cloned().unwrap_or_default(),
        worker_name: text("workerName").map(str::to_owned),
        cwd: None,
        session_id: None,
        abort_signal: None,
        permission_suggestions: None,
        approval_scopes: None,
        supports_answer_progress: false,
    }
}

pub fn event_of(event: Value) -> EngineStreamEvent {
    serde_json::from_value(event.clone()).unwrap_or_else(|error| panic!("{error}: {event}"))
}

pub fn decision_value(decision: &Res<ApprovalDecision>) -> Value {
    match decision {
        Err(error) => obj! { "error": error.message() },
        Ok(ApprovalDecision::Deny) => obj! { "behavior": "deny" },
        Ok(ApprovalDecision::DenyWith(message)) => obj! { "behavior": "deny", "message": message.as_str() },
        Ok(ApprovalDecision::Allow { session, updated_input, .. }) => {
            // An answered question has no scope in the original, which is `once`.
            let scope = if *session { Some("session") } else { updated_input.is_none().then_some("once") };
            obj! { "behavior": "allow", "scope" ?: scope, "updatedInput" ?: updated_input.clone() }
        }
    }
}

/// One Bot with one conversation.
pub struct World {
    pub calls: Calls,
    pub channel: Rc<TestChannel>,
    pub bridge: Option<Rc<TestBridge>>,
    pub runtime: ServiceRuntime,
    pub state: Temp,
    /// Without it the actions get no state folder.
    pub with_state: bool,
    pub create_run_card: Option<CreateRunCard>,
    pub holds: Holds,
}

/// A run card that only records what is asked of it.
#[derive(Clone, Default)]
pub struct Shape {
    /// The names of the calls that fail.
    pub throws: Vec<String>,
    pub hold_create: bool,
    pub unseen: bool,
    pub partial: bool,
    pub resolve: Option<String>,
}

struct TestRunCard {
    calls: Calls,
    shape: Shape,
}

impl TestRunCard {
    fn did(&self, name: &str, more: Value) -> Res {
        let mut call = map(obj! { "run": name });
        json::assign(&mut call, &map(more));
        self.calls.push(Value::Object(call));
        if self.shape.throws.iter().any(|known| known == name) { Err(JsError::new(format!("fixture {name} failure"))) } else { Ok(()) }
    }
    fn result(&self) -> Res<RunFinishResult> {
        Ok(RunFinishResult {
            shown: !self.shape.unseen,
            notice_shown: None,
            progress_shown: None,
            unpublished_progress: None,
            backup_attempted: false,
            reason: RunFinishReason::Fit,
        })
    }
}

#[async_trait(?Send)]
impl RunCardController for TestRunCard {
    fn apply(&self, event: EngineStreamEvent) -> Promise<()> {
        match self.did("apply", obj! { "event": serde_json::to_value(&event).unwrap() }) {
            Ok(()) => Promise::resolved(()),
            Err(error) => Promise::rejected(error),
        }
    }
    fn set_phase(&self, phase: RunPhase) {
        let phase = match phase {
            RunPhase::WaitingApproval => "waiting_approval",
            RunPhase::WaitingAnswer => "waiting_answer",
            RunPhase::Working => "working",
        };
        self.calls.push(obj! { "run": "phase", "phase": phase });
    }
    async fn split_continuation(&self, anchor: Option<ContinuationAnchor>) -> Res {
        self.did("split", obj! { "anchor" ?: anchor_value(anchor) })
    }
    async fn settle_pending_splits(&self) -> Res {
        self.did("settle", obj! {})
    }
    fn begin_answer_attempt(&self) {
        self.calls.push(obj! { "run": "attempt" });
    }
    fn resolve_final_text(&self, text: &str, _scope: Option<AnswerScope>) -> String {
        self.shape.resolve.clone().unwrap_or_else(|| text.to_owned())
    }
    async fn begin_delivery(&self, text: &str) -> Res<RunFinishResult> {
        self.did("begin", obj! { "text": text })?;
        self.result()
    }
    async fn finish(&self, text: &str, _options: FinishOptions) -> Res<RunFinishResult> {
        self.did("finish", obj! { "text": text })?;
        self.result()
    }
    async fn fail_delivery(&self, text: &str, error: &str) -> Res<RunFinishResult> {
        self.did("failDelivery", obj! { "text": text, "error": error })?;
        self.result()
    }
    async fn finish_partial(&self, _: &str, _: &str) -> Res<RunFinishResult> {
        panic!("a turn of a card has no such end")
    }
    async fn fail(&self, text: &str) -> Res<bool> {
        self.did("fail", obj! { "text": text })?;
        Ok(self.shape.partial)
    }
    async fn interrupt(&self, _: Option<&str>) -> Res {
        self.did("interrupt", obj! {})
    }
    async fn idle_timeout(&self, minutes: f64) -> Res {
        self.did("idleTimeout", obj! { "minutes": minutes })
    }
    async fn runtime_limit(&self, minutes: f64) -> Res {
        self.did("runtimeLimit", obj! { "minutes": minutes })
    }
}

impl World {
    /// The turns of cards get a run card of this kind.
    pub fn show_runs(&mut self, shape: Shape) {
        let (calls, holds) = (self.calls.clone(), self.holds.clone());
        self.create_run_card = Some(Rc::new(move |input| {
            let (calls, holds, shape) = (calls.clone(), holds.clone(), shape.clone());
            Box::pin(async move {
                calls.push(obj! {
                    "run": "create", "replyTo" ?: input.reply_to, "replyInThread": input.reply_in_thread, "elementStream": input.element_stream, "locale": input.locale.as_str(),
                });
                if shape.hold_create {
                    holds.hold("create").await?;
                }
                if shape.throws.iter().any(|name| name == "create") {
                    return Err(JsError::new("fixture create failure"));
                }
                Ok(Some(Rc::new(TestRunCard { calls, shape }) as Rc<dyn RunCardController>))
            })
        }));
    }

    pub fn new() -> Self {
        connect_core_approvals();
        let calls = Calls::default();
        let channel = TestChannel {
            calls: calls.clone(),
            hook: Hook::default(),
            fail_sends: Vec::new(),
            fail_updates: Vec::new(),
            can_steer: Vec::new(),
            group_chat: false,
            sends: Cell::default(),
            updates: Cell::default(),
            steer_checks: Cell::default(),
            serial: Rc::default(),
        };
        let holds = Holds::default();
        let bridge = TestBridge { calls: calls.clone(), holds: holds.clone(), ..TestBridge::default() };
        Self {
            calls,
            channel: Rc::new(channel),
            bridge: Some(Rc::new(bridge)),
            runtime: ServiceRuntime::new(None),
            state: Temp::new(),
            with_state: false,
            create_run_card: None,
            holds,
        }
    }

    /// With this `config.json`.
    pub fn with(config: Value) -> Self {
        let world = Self { with_state: true, ..Self::new() };
        world.state.write("config.json", &config);
        world
    }

    pub fn channel(&self) -> Channel {
        self.channel.clone()
    }
    pub fn bridge(&self) -> Option<Bridge> {
        self.bridge.clone().map(|bridge| bridge as Bridge)
    }
    /// The id of the message sent last.
    pub fn last_message(&self) -> String {
        format!("m{}", self.channel.serial.get())
    }
    pub fn pending(&self) -> String {
        self.runtime.pending_approvals.keys().pop().expect("a pending request")
    }

    pub fn input(&self, message_id: &str, action: Value) -> CardActionInput {
        CardActionInput {
            channel: self.channel(),
            bridge: self.bridge(),
            runtime: self.runtime.clone(),
            state_dir: self.with_state.then(|| self.state.0.clone()),
            instance_name: Some("alpha".to_owned()),
            create_run_card: self.create_run_card.clone(),
            event: CardActionEvent {
                receipt_id: None,
                message_id: message_id.to_owned(),
                chat_id: "oc_chat".to_owned(),
                operator_id: "ou_user".to_owned(),
                action,
            },
        }
    }

    pub async fn tap(&self, message_id: &str, value: Value) -> bool {
        handle_core_card_action(self.input(message_id, obj! { "value": value })).await.unwrap()
    }

    pub fn request(&self, engine: Engine, tool_name: &str, tool_input: Value) -> ApprovalInput {
        ApprovalInput {
            channel: self.channel(),
            runtime: self.runtime.clone(),
            chat_id: "oc_chat".to_owned(),
            conversation_key: Some(KEY.to_owned()),
            group: None,
            requester_user_id: None,
            reply_to: Some("om_1".to_owned()),
            reply_in_thread: false,
            locale: None,
            request: request_of(&obj! { "engine": engine.as_str(), "toolName": tool_name, "toolInput": tool_input }),
            async_question: None,
            on_presented: None,
            on_submitted: None,
            abort_signal: None,
        }
    }

    /// Asks and leaves the request waiting.
    pub fn ask(&self, input: ApprovalInput) -> Promise<ApprovalDecision> {
        Promise::start(request_core_approval(input))
    }

    /// A turn of the conversation that is running now.
    pub fn active(&self, message: Option<&str>) -> (Rc<ActiveRun>, AbortController) {
        let controller = AbortController::new();
        let run = Rc::new(ActiveRun { abort_controller: controller.clone().into(), ..ActiveRun::default() });
        run.started_at.set(Some(1));
        *run.source_message_id.borrow_mut() = message.map(str::to_owned);
        self.runtime.active_runs.set(KEY, run.clone());
        (run, controller)
    }
}

pub fn anchor_value(anchor: Option<ContinuationAnchor>) -> Option<Value> {
    anchor.map(|anchor| {
        obj! {
            "afterMessageId" ?: anchor.after_message_id, "afterActionId" ?: anchor.after_action_id,
            "afterClientMsg" ?: anchor.after_client_msg.map(|(user, request)| obj! { "userId": user, "requestId": request }),
        }
    })
}

/// `{ question, header, options: [labels] }`
pub fn question(text: &str, header: &str, options: &[&str]) -> Value {
    obj! { "question": text, "header": header, "options": options.iter().map(|label| obj! { "label": *label }).collect::<Vec<_>>() }
}

pub fn questions(list: impl IntoIterator<Item = Value>) -> Value {
    obj! { "questions": list.into_iter().collect::<Vec<_>>() }
}

pub fn map(value: Value) -> Map<String, Value> {
    super::super::common::object(value)
}
