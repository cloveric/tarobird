//! A scripted engine, session manager and access store.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::{ConversationScope, CoreBridge, HistoryApply, HistoryScope, TurnInput};
use tb_engine_api::*;
use tb_js::hash::uuid;
use tb_js::promise::LocalFuture;
use tb_js::{Deferred, JsError, Map, Promise, Res, Value, json, path, time};
use tb_runtime::{AccessSource, BridgeOptions, EngineBridge, SessionManager, Sessions};
use tb_state::access_store::{AccessPolicy, AccessState, PairedUser, PendingPair};
use tb_state::conversation_history::{ConversationHistoryScope, HistorySessionManager};
use tb_state::session_store::{SessionHistoryBinding, SessionHistoryFinalization, SessionStore};
use tb_state::turn_lock::{BridgeTurnLockOptions, bridge_conversation_lock_id, with_bridge_turn_lock};

pub type Reply<T> = LocalFuture<'static, Res<T>>;

pub fn reply<T>(work: impl Future<Output = Res<T>> + 'static) -> Reply<T> {
    Box::pin(work)
}
pub fn ok<T: 'static>(value: T) -> Reply<T> {
    reply(async move { Ok(value) })
}
pub fn fail<T: 'static>(error: impl Into<JsError>) -> Reply<T> {
    let error = error.into();
    reply(async move { Err(error) })
}
pub fn answer(text: &str) -> AdapterResponse {
    AdapterResponse { text: text.to_owned(), ..AdapterResponse::default() }
}
pub fn answer_from(text: &str, session_id: &str) -> AdapterResponse {
    AdapterResponse { session_id: Some(session_id.to_owned()), ..answer(text) }
}

type Answer<A, R> = Rc<dyn Fn(A) -> R>;

/// `vi.fn()`: records its calls and answers as told. An optional method of the
/// engine exists once it has an answer.
pub struct Script<A, R> {
    calls: RefCell<Vec<A>>,
    once: RefCell<VecDeque<Answer<A, R>>>,
    always: RefCell<Option<Answer<A, R>>>,
}

impl<A, R> Default for Script<A, R> {
    fn default() -> Self {
        Self { calls: RefCell::default(), once: RefCell::default(), always: RefCell::default() }
    }
}

impl<A: Clone + 'static, R: 'static> Script<A, R> {
    pub fn new(answer: impl Fn(A) -> R + 'static) -> Self {
        let script = Self::default();
        script.always(answer);
        script
    }
    pub fn always(&self, answer: impl Fn(A) -> R + 'static) {
        *self.always.borrow_mut() = Some(Rc::new(answer));
    }
    /// Answers one call, before `always` does.
    pub fn once(&self, answer: impl Fn(A) -> R + 'static) {
        self.once.borrow_mut().push_back(Rc::new(answer));
    }
    pub fn exists(&self) -> bool {
        self.always.borrow().is_some() || !self.once.borrow().is_empty()
    }
    pub fn calls(&self) -> Vec<A> {
        self.calls.borrow().clone()
    }
    pub fn last(&self) -> A {
        self.calls.borrow().last().expect("no call was made").clone()
    }
    pub fn count(&self) -> usize {
        self.calls.borrow().len()
    }
    pub fn clear(&self) {
        self.calls.borrow_mut().clear();
    }
    pub fn call(&self, input: A) -> R {
        self.calls.borrow_mut().push(input.clone());
        let next = self.once.borrow_mut().pop_front();
        let next = next.or_else(|| self.always.borrow().clone());
        next.expect("unexpected call")(input)
    }
}

/// Without a script a method is missing, as an optional method of the original.
#[derive(Default)]
pub struct Adapter {
    pub send: Script<(String, UserMessageInput), Reply<AdapterResponse>>,
    pub steer: Script<(String, SteerInput), Reply<bool>>,
    pub steer_goal: Script<(String, SteerInput), Reply<bool>>,
    pub control_input: Script<(String, String, NativeInputAction), Reply<NativeInputControlResult>>,
    pub tasks: Script<String, Reply<TaskSnapshot>>,
    pub restart_tasks: Script<String, Reply<Vec<EngineTask>>>,
    pub stop_task: Script<(String, String), Reply<TaskControlResult>>,
    pub recover: Script<(String, String), Reply<TaskControlResult>>,
    pub restart: Script<(String, RestartOptions), Reply<RestartOutcome>>,
    pub validate: Script<String, Reply<Option<ExternalSession>>>,
    pub side: Script<OpenSideInput, Reply<Rc<dyn SideSession>>>,
    pub title: Script<OpenTitleInput, Reply<Rc<dyn SideSession>>>,
    pub title_capability: Cell<bool>,
    pub isolated: Script<String, Reply<IsolatedAnswerResult>>,
    pub get_goal: Script<String, Reply<ThreadGoalResponse>>,
    pub set_goal: Script<(String, SetGoal), Reply<ThreadGoalResponse>>,
    pub update_goal: Script<(String, UpdateGoal), Reply<ThreadGoalResponse>>,
    pub watch_goal: Script<(String, WatchGoal), Reply<ThreadGoalResponse>>,
    pub clear_goal: Script<(String, ClearGoal), Reply<(bool, Option<String>)>>,
    pub history: Script<(String, HistoryStateInput), Reply<HistoryState>>,
    pub fork: Script<(String, HistoryChange), Reply<HistoryResult>>,
    pub rewind: Script<(String, HistoryChange), Reply<HistoryResult>>,
    pub pi: Script<String, Option<Rc<dyn PiLiveSession>>>,
    pub restart_pending: RefCell<Option<Promise<()>>>,
    pub capability: Cell<Option<NativeInputCapability>>,
    pub steers_in_flight: Cell<bool>,
    pub session_steering: Cell<Option<bool>>,
    pub goal_steering: Cell<bool>,
    pub input_blocked: Cell<bool>,
    pub interruptible_history: Cell<bool>,
    pub no_turn_env: Cell<bool>,
    pub runtime_limit: Cell<Option<u64>>,
    pub released: RefCell<Vec<String>>,
}

impl Adapter {
    pub fn new(send: impl Fn(String, UserMessageInput) -> Reply<AdapterResponse> + 'static) -> Rc<Self> {
        Rc::new(Self { send: Script::new(move |(session_id, input)| send(session_id, input)), ..Self::default() })
    }
    pub fn answering(text: &'static str) -> Rc<Self> {
        Self::new(move |_, _| ok(answer(text)))
    }
    /// The input of the nth message.
    pub fn sent(&self, index: usize) -> UserMessageInput {
        self.send.calls()[index].1.clone()
    }
    pub fn texts(&self) -> Vec<String> {
        self.send.calls().into_iter().map(|(_, input)| input.text).collect()
    }
    pub fn sessions(&self) -> Vec<String> {
        self.send.calls().into_iter().map(|(session_id, _)| session_id).collect()
    }
}

#[async_trait(?Send)]
impl EngineAdapter for Adapter {
    fn release_session(&self, session_id: &str) {
        self.released.borrow_mut().push(session_id.to_owned());
    }
    fn supports(&self, method: Method) -> bool {
        match method {
            Method::SteerActiveTurn => self.steer.exists(),
            Method::NativeInputCapability => self.capability.get().is_some(),
            Method::ControlNativeInput => self.control_input.exists(),
            Method::ListTasks => self.tasks.exists(),
            Method::ListRestartTasks => self.restart_tasks.exists(),
            Method::StopTask => self.stop_task.exists(),
            Method::RecoverSession => self.recover.exists(),
            Method::RestartSession => self.restart.exists(),
            Method::ValidateExternalSession => self.validate.exists(),
            Method::OpenSideSession => self.side.exists(),
            Method::OpenTitleSession => self.title.exists(),
            Method::AnswerIsolated => self.isolated.exists(),
            Method::GetThreadGoal => self.get_goal.exists(),
            Method::SetThreadGoal => self.set_goal.exists(),
            Method::UpdateThreadGoal => self.update_goal.exists(),
            Method::WatchThreadGoal => self.watch_goal.exists(),
            Method::ClearThreadGoal => self.clear_goal.exists(),
            Method::GetHistoryState => self.history.exists(),
            Method::ForkHistory => self.fork.exists(),
            Method::RewindHistory => self.rewind.exists(),
            Method::PiLiveSession => self.pi.exists(),
            _ => false,
        }
    }
    fn turn_runtime_limit_ms(&self) -> Option<Option<u64>> {
        self.runtime_limit.get().map(Some)
    }
    fn supports_turn_scoped_env(&self) -> bool {
        !self.no_turn_env.get()
    }
    fn steers_in_flight_sends(&self) -> bool {
        self.steers_in_flight.get()
    }
    fn supports_session_steering(&self, _: &str) -> Option<bool> {
        self.session_steering.get()
    }
    fn supports_goal_steering(&self, _: &str) -> bool {
        self.goal_steering.get()
    }
    fn is_session_input_blocked(&self, _: &str) -> bool {
        self.input_blocked.get()
    }
    fn native_input_capability(&self, _: &str) -> Option<NativeInputCapability> {
        self.capability.get()
    }
    fn can_interrupt_history_snapshot(&self) -> bool {
        self.interruptible_history.get()
    }
    fn session_restart_pending(&self, _: &str) -> Option<Promise<()>> {
        self.restart_pending.borrow().clone()
    }

    async fn create_session(&self, _: i64) -> Res<String> {
        panic!("the bridge never creates native sessions itself")
    }
    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        self.send.call((session_id.to_owned(), input)).await
    }
    async fn steer_active_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        self.steer.call((session_id.to_owned(), input)).await
    }
    async fn steer_goal_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        self.steer_goal.call((session_id.to_owned(), input)).await
    }
    async fn control_native_input(&self, session_id: &str, input_id: &str, action: NativeInputAction) -> Res<NativeInputControlResult> {
        self.control_input.call((session_id.to_owned(), input_id.to_owned(), action)).await
    }
    async fn list_tasks(&self, session_id: &str) -> Res<TaskSnapshot> {
        self.tasks.call(session_id.to_owned()).await
    }
    async fn list_restart_tasks(&self, session_id: &str) -> Res<Vec<EngineTask>> {
        self.restart_tasks.call(session_id.to_owned()).await
    }
    async fn stop_task(&self, session_id: &str, task_id: &str, _: Option<&str>) -> Res<TaskControlResult> {
        self.stop_task.call((session_id.to_owned(), task_id.to_owned())).await
    }
    async fn recover_session(&self, session_id: &str, token: &str) -> Res<TaskControlResult> {
        self.recover.call((session_id.to_owned(), token.to_owned())).await
    }
    async fn restart_session(&self, session_id: &str, options: RestartOptions) -> Res<RestartOutcome> {
        self.restart.call((session_id.to_owned(), options)).await
    }
    async fn validate_external_session(&self, session_id: &str, _: Option<&str>) -> Res<Option<ExternalSession>> {
        self.validate.call(session_id.to_owned()).await
    }
    async fn open_side_session(&self, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
        self.side.call(input).await
    }
    fn title_capability(&self) -> bool {
        self.title_capability.get()
    }
    async fn open_title_session(&self, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        self.title.call(input).await
    }
    async fn answer_isolated(&self, input: IsolatedAnswerInput) -> Res<IsolatedAnswerResult> {
        self.isolated.call(input.instructions).await
    }
    async fn get_thread_goal(&self, session_id: &str, _: Option<&str>) -> Res<ThreadGoalResponse> {
        self.get_goal.call(session_id.to_owned()).await
    }
    async fn set_thread_goal(&self, session_id: &str, input: SetGoal) -> Res<ThreadGoalResponse> {
        self.set_goal.call((session_id.to_owned(), input)).await
    }
    async fn update_thread_goal(&self, session_id: &str, input: UpdateGoal) -> Res<ThreadGoalResponse> {
        self.update_goal.call((session_id.to_owned(), input)).await
    }
    async fn watch_thread_goal(&self, session_id: &str, input: WatchGoal) -> Res<ThreadGoalResponse> {
        self.watch_goal.call((session_id.to_owned(), input)).await
    }
    async fn clear_thread_goal(&self, session_id: &str, input: ClearGoal) -> Res<(bool, Option<String>)> {
        self.clear_goal.call((session_id.to_owned(), input)).await
    }
    async fn get_history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        self.history.call((session_id.to_owned(), input)).await
    }
    async fn fork_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        self.fork.call((session_id.to_owned(), input)).await
    }
    async fn rewind_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        self.rewind.call((session_id.to_owned(), input)).await
    }
    fn pi_live_session(&self, session_id: &str) -> Option<Rc<dyn PiLiveSession>> {
        self.pi.call(session_id.to_owned())
    }
}

/// A session manager without storage or history. Its conversation locks are
/// its own, so tests that use the same chat do not wait for each other.
pub struct ScriptedSessions {
    pub namespace: String,
    pub create: Script<ConversationScope, Reply<String>>,
    pub existing: Script<ConversationScope, Reply<Option<String>>>,
    pub bind: Script<(ConversationScope, String), Reply<()>>,
    pub available: Script<ConversationScope, Reply<()>>,
}

impl ScriptedSessions {
    /// Every conversation has this session, whatever is bound.
    pub fn of(session_id: &str) -> Rc<Self> {
        let (created, found) = (session_id.to_owned(), session_id.to_owned());
        Rc::new(Self {
            namespace: uuid(),
            create: Script::new(move |_| ok(created.clone())),
            existing: Script::new(move |_| ok(Some(found.clone()))),
            bind: Script::new(|_| ok(())),
            available: Script::new(|_| ok(())),
        })
    }
    pub fn bound(&self) -> Vec<String> {
        self.bind.calls().into_iter().map(|(_, session_id)| session_id).collect()
    }
}

#[async_trait(?Send)]
impl HistorySessionManager for ScriptedSessions {
    fn supports_history(&self) -> bool {
        false
    }
    async fn get_lock_namespace(&self) -> Res<Option<String>> {
        Ok(Some(self.namespace.clone()))
    }
    async fn get_history_binding(&self, _: &ConversationHistoryScope) -> Res<Option<SessionHistoryBinding>> {
        panic!("no history")
    }
    async fn reserve_history(&self, _: &ConversationHistoryScope, _: &str, _: &str) -> Res<SessionHistoryBinding> {
        panic!("no history")
    }
    async fn release_history(&self, _: &ConversationHistoryScope, _: &str) -> Res {
        panic!("no history")
    }
    async fn finalize_history(&self, _: &ConversationHistoryScope, _: SessionHistoryFinalization) -> Res<String> {
        panic!("no history")
    }
}

#[async_trait(?Send)]
impl Sessions for ScriptedSessions {
    async fn get_or_create_session(&self, scope: &ConversationScope) -> Res<String> {
        self.create.call(scope.clone()).await
    }
    async fn get_existing_session(&self, scope: &ConversationScope) -> Res<Option<String>> {
        self.existing.call(scope.clone()).await
    }
    async fn is_session_shared(&self, _: &str, _: &str) -> Res<bool> {
        Ok(false)
    }
    async fn bind_session(&self, scope: &ConversationScope, session_id: &str) -> Res {
        self.bind.call((scope.clone(), session_id.to_owned())).await
    }
    async fn assert_history_available(&self, scope: &ConversationScope) -> Res {
        self.available.call(scope.clone()).await
    }
}

/// The real session manager on a file of its own, counting what is bound.
pub struct Stored {
    pub store: Rc<SessionStore>,
    pub manager: SessionManager,
    pub bound: RefCell<Vec<String>>,
}

impl Stored {
    pub fn new() -> Rc<Self> {
        let store = Rc::new(SessionStore::new(&temp("sessions").join("session.json")));
        Rc::new(Self { manager: SessionManager::new(store.clone()), store, bound: RefCell::default() })
    }
    pub async fn session(&self, scope: &ConversationScope) -> Option<String> {
        self.manager.get_existing_session(scope).await.unwrap()
    }
    /// Binds without counting, as a selection in the App does.
    pub async fn select(&self, scope: &ConversationScope, session_id: &str) {
        self.manager.bind_session(scope, session_id).await.unwrap();
    }
    pub async fn lock_id(&self, scope: &ConversationScope) -> String {
        let namespace = self.manager.get_lock_namespace().await.unwrap();
        bridge_conversation_lock_id(scope.chat_id, scope.message_thread_id, scope.conversation_key.as_deref(), namespace.as_deref())
    }
    /// `/resume thread …`, or `/reset` without a session. Both commands of the
    /// App wait for the conversation.
    pub async fn command(self: &Rc<Self>, scope: &ConversationScope, session_id: Option<&str>) -> Promise<()> {
        let (this, lock_id, scope, session_id) = (self.clone(), self.lock_id(scope).await, scope.clone(), session_id.map(str::to_owned));
        Promise::start(with_bridge_turn_lock(
            &lock_id,
            move || async move {
                match session_id {
                    Some(session_id) => this.manager.bind_session(&scope, &session_id).await,
                    None => this.manager.clear_session(&scope).await.map(|_| ()),
                }
            },
            BridgeTurnLockOptions::default(),
        ))
    }
}

#[async_trait(?Send)]
impl HistorySessionManager for Stored {
    async fn get_lock_namespace(&self) -> Res<Option<String>> {
        self.manager.get_lock_namespace().await
    }
    async fn get_history_binding(&self, scope: &ConversationHistoryScope) -> Res<Option<SessionHistoryBinding>> {
        self.manager.get_history_binding(scope).await
    }
    async fn reserve_history(&self, scope: &ConversationHistoryScope, revision: &str, operation_id: &str) -> Res<SessionHistoryBinding> {
        self.manager.reserve_history(scope, revision, operation_id).await
    }
    async fn release_history(&self, scope: &ConversationHistoryScope, operation_id: &str) -> Res {
        self.manager.release_history(scope, operation_id).await
    }
    async fn finalize_history(&self, scope: &ConversationHistoryScope, input: SessionHistoryFinalization) -> Res<String> {
        self.manager.finalize_history(scope, input).await
    }
}

#[async_trait(?Send)]
impl Sessions for Stored {
    async fn get_or_create_session(&self, scope: &ConversationScope) -> Res<String> {
        self.manager.get_or_create_session(scope).await
    }
    async fn get_existing_session(&self, scope: &ConversationScope) -> Res<Option<String>> {
        self.manager.get_existing_session(scope).await
    }
    async fn is_session_shared(&self, conversation_key: &str, session_id: &str) -> Res<bool> {
        self.manager.is_session_shared(conversation_key, session_id).await
    }
    async fn bind_session(&self, scope: &ConversationScope, session_id: &str) -> Res {
        self.bound.borrow_mut().push(session_id.to_owned());
        self.manager.bind_session(scope, session_id).await
    }
    async fn assert_history_available(&self, scope: &ConversationScope) -> Res {
        self.manager.assert_history_available(scope).await
    }
}

pub struct Access {
    pub load: Script<(), Reply<AccessState>>,
    /// `(user, chat)`
    pub codes: Script<(i64, i64), Reply<PendingPair>>,
}

impl Access {
    pub fn new(state: AccessState) -> Rc<Self> {
        Rc::new(Self { load: Script::new(move |()| ok(state.clone())), codes: Script::default() })
    }
    /// The next pairing requests get this code.
    pub fn code(self: Rc<Self>, code: &'static str) -> Rc<Self> {
        self.codes.always(move |(user_id, chat_id)| ok(pending(code, user_id, chat_id)));
        self
    }
}

#[async_trait(?Send)]
impl AccessSource for Access {
    async fn load(&self) -> Res<AccessState> {
        self.load.call(()).await
    }
    async fn issue_pairing_code(&self, user_id: i64, chat_id: i64, _: i64) -> Res<PendingPair> {
        self.codes.call((user_id, chat_id)).await
    }
}

pub fn pending(code: &str, user_id: i64, chat_id: i64) -> PendingPair {
    PendingPair {
        code: code.to_owned(),
        telegram_user_id: user_id,
        telegram_chat_id: chat_id,
        expires_at: time::iso(time::now_ms() + 300_000),
        extra: Map::new(),
    }
}
pub fn allowlist(chats: &[i64]) -> AccessState {
    AccessState { policy: AccessPolicy::Allowlist, allowlist: chats.to_vec(), ..AccessState::default() }
}
/// Pairing policy with `(user, chat)` paired.
pub fn paired(users: &[(i64, i64)]) -> AccessState {
    let paired_users = users
        .iter()
        .map(|(user, chat)| PairedUser {
            telegram_user_id: *user,
            telegram_chat_id: *chat,
            paired_at: "2026-04-08T00:00:00.000Z".to_owned(),
            extra: Map::new(),
        })
        .collect();
    AccessState { paired_users, ..AccessState::default() }
}

/// A bridge whose chat 84 is allowed.
pub fn bridge(sessions: Rc<dyn Sessions>, adapter: &Rc<Adapter>) -> EngineBridge {
    bridge_with(sessions, adapter, BridgeOptions::default())
}
pub fn bridge_with(sessions: Rc<dyn Sessions>, adapter: &Rc<Adapter>, options: BridgeOptions) -> EngineBridge {
    EngineBridge::new(Access::new(allowlist(&[84, 85])), sessions, adapter.clone(), options)
}

/// A message in chat 84 without a conversation key.
pub fn message(text: &str) -> TurnInput {
    TurnInput { chat_id: 84, user_id: 42, chat_type: "private".to_owned(), text: text.to_owned(), ..TurnInput::default() }
}
pub fn message_in(scope: &ConversationScope, text: &str) -> TurnInput {
    TurnInput { chat_id: scope.chat_id, message_thread_id: scope.message_thread_id, conversation_key: scope.conversation_key.clone(), ..message(text) }
}

/// Calls the bridge now; the turn runs whether or not anyone waits for it.
pub fn start(bridge: &EngineBridge, input: TurnInput) -> Promise<AdapterResponse> {
    let bridge = bridge.clone();
    Promise::start(async move { bridge.handle_authorized_message(input).await.map(|answer| answer.response) })
}
pub async fn run(bridge: &EngineBridge, input: TurnInput) -> Res<AdapterResponse> {
    bridge.handle_authorized_message(input).await.map(|answer| answer.response)
}

pub fn session_event(session_id: &str) -> EngineStreamEvent {
    EngineStreamEvent::Session { session_id: Some(session_id.to_owned()) }
}
pub fn text_event(text: &str) -> EngineStreamEvent {
    EngineStreamEvent::AssistantText(TextEvent { text: text.to_owned(), delta: true, session_id: None })
}
/// Reads an event in the form of the original.
pub fn event(value: Value) -> EngineStreamEvent {
    serde_json::from_value(value).unwrap()
}
pub fn emit(input: &UserMessageInput, event: EngineStreamEvent) -> Promise<()> {
    input.on_engine_event.as_ref().expect("the bridge observes every turn")(event)
}

/// Lets the engine fork the history of a conversation until `release`.
/// Answers, with the native change running, what the bridge will answer.
pub async fn change_history(bridge: &EngineBridge, adapter: &Adapter, scope: &ConversationScope, release: &Deferred<()>) -> Promise<Value> {
    adapter.history.always(|_| ok(HistoryState { fork: Some((true, true)), rewind: Some(true), head: Some("head-1".to_owned()), blocked: None }));
    let (held, forked) = (release.promise(), unique("fork"));
    adapter.fork.always(move |_| {
        let (held, session_id) = (held.clone(), forked.clone());
        reply(async move {
            held.await?;
            Ok(HistoryResult::Applied { session_id, head: Some("head-2".to_owned()), boundary: HistoryBoundary::Whole, excluded_input_ids: None })
        })
    });
    let scope = history_scope(scope);
    let read = bridge.get_conversation_history(scope.clone(), false).await.unwrap();
    let change = HistoryApply {
        scope,
        operation_id: uuid(),
        expected_revision: read["revision"].as_str().unwrap_or_else(|| panic!("no history to change: {read}")).to_owned(),
        action: json!({ "kind": "fork", "scope": "whole" }),
        native_anchor: None,
    };
    let (bridge, calls) = (bridge.clone(), adapter.fork.count());
    let ended = Rc::new(RefCell::new(None));
    let end = ended.clone();
    let result = Promise::start(async move {
        let result = bridge.apply_conversation_history(change).await;
        *end.borrow_mut() = Some(result.clone());
        result
    });
    until(|| {
        assert!(ended.borrow().is_none(), "the change ended before it began: {ended:?}");
        adapter.fork.count() > calls
    })
    .await;
    result
}
pub fn history_scope(scope: &ConversationScope) -> HistoryScope {
    HistoryScope {
        chat_id: scope.chat_id,
        conversation_key: scope.conversation_key.clone().unwrap(),
        workspace_override: None,
        is_current_session: None,
        history_preview: false,
        history_bound: false,
    }
}

/// Collects what a turn reports.
pub fn recorder() -> (Rc<RefCell<Vec<EngineStreamEvent>>>, EventSink) {
    let events: Rc<RefCell<Vec<EngineStreamEvent>>> = Rc::default();
    let seen = events.clone();
    (events, event_sink(move |event| seen.borrow_mut().push(event)))
}

/// The locks of sessions live in one directory of the computer.
pub fn unique(name: &str) -> String {
    format!("{name}-{}", uuid())
}

thread_local! {
    static FOLDERS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// A folder of this test. The recorded calls of a scripted engine lead back to
/// it, so no fixture could delete its own folder when it is dropped.
pub struct Temp(String);

impl Temp {
    pub fn join(&self, name: &str) -> String {
        path::join(&[&self.0, name])
    }
}
pub fn temp(name: &str) -> Temp {
    let path = path::join(&[&path::tmp(), &unique(&format!("tb-runtime-{name}"))]);
    std::fs::create_dir_all(&path).unwrap();
    FOLDERS.with_borrow_mut(|folders| folders.push(path.clone()));
    Temp(path)
}

struct DeleteFolders;
impl Drop for DeleteFolders {
    fn drop(&mut self) {
        for folder in FOLDERS.take() {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

fn run_test<T>(paused: bool, work: impl Future<Output = T>) -> T {
    let _delete = DeleteFolders;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async move {
        if paused {
            // The first lock of a thread asks other programs who this process
            // is, and a paused clock runs ahead while a program works.
            tb_state::process_epoch::read_process_epoch(i64::from(std::process::id())).await;
            tokio::time::pause();
        }
        work.await
    })
}
/// Runs a test the way the worker runs: one thread with a local task set.
pub fn local<T>(work: impl Future<Output = T>) -> T {
    run_test(false, work)
}
/// The same with a clock that jumps to the next timer when nothing else is left
/// to do, so `sleep` means `vi.advanceTimersByTimeAsync`.
pub fn paused<T>(work: impl Future<Output = T>) -> T {
    run_test(true, work)
}
pub async fn sleep(ms: u64) {
    time::sleep(ms).await;
}
/// `vi.waitFor`
pub async fn until(condition: impl Fn() -> bool) {
    for _ in 0..1000 {
        if condition() {
            return;
        }
        sleep(5).await;
    }
    panic!("the condition was not met in time");
}
