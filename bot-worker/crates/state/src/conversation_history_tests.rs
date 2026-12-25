use std::collections::VecDeque;

use tb_engine_api::{AdapterResponse, HistoryBlocked, HistoryRejection, UserMessageInput};
use tb_js::{Deferred, JsError, Promise};

use super::*;
use crate::session_store::SessionStore;
use crate::testing::{Temp, local, temp};
use crate::turn_lock::{BridgeTurnLockOptions, session_lock_namespace};

const KEY: &str = "lark:source";
const SESSION: &str = "native-source";

fn native(head: Option<&str>) -> HistoryState {
    HistoryState { fork: Some((true, true)), rewind: Some(true), head: head.map(str::to_owned), blocked: None }
}

fn applied(session: &str, head: &str, boundary: HistoryBoundary, excluded: &[&str]) -> HistoryResult {
    let excluded_input_ids = (!excluded.is_empty()).then(|| excluded.iter().map(|id| (*id).to_owned()).collect());
    HistoryResult::Applied { session_id: session.into(), head: Some(head.into()), boundary, excluded_input_ids }
}

fn anchor() -> Value {
    json!({ "sessionId": SESSION, "inputId": "native-input-1", "rewind": true, "fork": true, "forkBoundary": "after-turn" })
}

/// Answers queued values first and the default afterwards.
struct Script<T> {
    default: RefCell<T>,
    once: RefCell<VecDeque<Res<T>>>,
    calls: Cell<usize>,
}

impl<T: Clone> Script<T> {
    fn new(default: T) -> Self {
        Self { default: RefCell::new(default), once: RefCell::default(), calls: Cell::new(0) }
    }
    fn push(&self, value: T) {
        self.once.borrow_mut().push_back(Ok(value));
    }
    fn fail(&self, message: &str) {
        self.once.borrow_mut().push_back(Err(JsError::new(message)));
    }
    fn call(&self) -> Res<T> {
        self.calls.set(self.calls.get() + 1);
        self.once.borrow_mut().pop_front().unwrap_or_else(|| Ok(self.default.borrow().clone()))
    }
}

type Held = (Method, Deferred<()>, Promise<()>);

struct Adapter {
    methods: Vec<Method>,
    interruptible: bool,
    preview: Script<HistoryState>,
    state: Script<HistoryState>,
    fork: Script<HistoryResult>,
    rewind: Script<HistoryResult>,
    /// Entered, then held until released.
    gates: RefCell<Vec<Held>>,
    cached: RefCell<Vec<bool>>,
}

impl Adapter {
    fn new(methods: &[Method]) -> Self {
        Self {
            methods: methods.to_vec(),
            interruptible: false,
            preview: Script::new(HistoryState { fork: Some((true, true)), ..HistoryState::default() }),
            state: Script::new(native(Some("head-1"))),
            fork: Script::new(applied("native-fork", "fork-head", HistoryBoundary::Whole, &[])),
            rewind: Script::new(applied(SESSION, "head-before", HistoryBoundary::BeforeInput, &["native-input-1"])),
            gates: RefCell::default(),
            cached: RefCell::default(),
        }
    }
    fn hold(&self, method: Method) -> (Promise<()>, Deferred<()>) {
        let (entered, release) = (Deferred::new(), Deferred::new());
        self.gates.borrow_mut().push((method, entered.clone(), release.promise()));
        (entered.promise(), release)
    }
    async fn pass(&self, method: Method) {
        let gate = {
            let mut gates = self.gates.borrow_mut();
            gates.iter().position(|(held, ..)| *held == method).map(|index| gates.remove(index))
        };
        if let Some((_, entered, release)) = gate {
            entered.resolve(());
            release.await.unwrap();
        }
    }
}

#[async_trait(?Send)]
impl EngineAdapter for Adapter {
    fn supports(&self, method: Method) -> bool {
        self.methods.contains(&method)
    }
    async fn create_session(&self, _: i64) -> Res<String> {
        unreachable!()
    }
    async fn send_user_message(&self, _: &str, _: UserMessageInput) -> Res<AdapterResponse> {
        unreachable!()
    }
    fn can_interrupt_history_snapshot(&self) -> bool {
        self.interruptible
    }
    fn get_history_preview(&self, _: &str, _: Option<&str>) -> Option<HistoryState> {
        self.preview.call().ok()
    }
    async fn get_history_state(&self, _: &str, input: HistoryStateInput) -> Res<HistoryState> {
        let answer = self.state.call();
        self.cached.borrow_mut().push(input.allow_cached);
        self.pass(Method::GetHistoryState).await;
        answer
    }
    async fn fork_history(&self, _: &str, _: HistoryChange) -> Res<HistoryResult> {
        let answer = self.fork.call();
        self.pass(Method::ForkHistory).await;
        answer
    }
    async fn rewind_history(&self, _: &str, _: HistoryChange) -> Res<HistoryResult> {
        self.rewind.call()
    }
}

struct Sessions {
    store: SessionStore,
    /// Runs once after the next binding has been read.
    after_read: RefCell<Option<Box<dyn FnOnce()>>>,
}

#[async_trait(?Send)]
impl HistorySessionManager for Sessions {
    async fn get_lock_namespace(&self) -> Res<Option<String>> {
        session_lock_namespace(self.store.file_path()).await.map(Some)
    }
    async fn get_history_binding(&self, scope: &ConversationHistoryScope) -> Res<Option<SessionHistoryBinding>> {
        let binding = self.store.inspect_history(&scope.conversation_key).await;
        if let Some(then) = self.after_read.take() {
            then();
        }
        binding
    }
    async fn reserve_history(&self, scope: &ConversationHistoryScope, revision: &str, operation_id: &str) -> Res<SessionHistoryBinding> {
        self.store.reserve_history(&scope.conversation_key, revision, operation_id).await
    }
    async fn release_history(&self, scope: &ConversationHistoryScope, operation_id: &str) -> Res {
        self.store.release_history(&scope.conversation_key, operation_id).await
    }
    async fn finalize_history(&self, scope: &ConversationHistoryScope, input: SessionHistoryFinalization) -> Res<String> {
        self.store.finalize_history(&scope.conversation_key, input).await
    }
}

/// Every fixture uses the same engine session, whose lock is machine-wide.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Fixture {
    _alone: tokio::sync::MutexGuard<'static, ()>,
    _root: Temp,
    store: SessionStore,
    sessions: Rc<Sessions>,
    adapter: Rc<Adapter>,
    controller: ConversationHistoryController,
    request: ConversationHistoryApply,
}

const FULL: [Method; 3] = [Method::GetHistoryState, Method::ForkHistory, Method::RewindHistory];

fn scope() -> ConversationHistoryScope {
    ConversationHistoryScope { chat_id: 7, conversation_key: KEY.into(), ..ConversationHistoryScope::default() }
}

fn guarded(check: impl Fn() -> bool + 'static) -> ConversationHistoryScope {
    let check = Rc::new(check);
    ConversationHistoryScope {
        is_current_session: Some(Rc::new(move || {
            let check = check.clone();
            Box::pin(async move { Ok(check()) })
        })),
        ..scope()
    }
}

async fn setup_with(adapter: Adapter) -> Fixture {
    let alone = ONE_AT_A_TIME.lock().await;
    let root = temp("bridge-history");
    let store = SessionStore::new(&root.join("session.json"));
    let record = SessionRecord {
        telegram_chat_id: 7,
        conversation_key: Some(KEY.into()),
        codex_session_id: SESSION.into(),
        updated_at: "2026-01-01T00:00:00.000Z".into(),
        ..SessionRecord::default()
    };
    store.upsert(record).await.unwrap();
    let sessions = Rc::new(Sessions { store: store.clone(), after_read: RefCell::default() });
    let adapter = Rc::new(adapter);
    let controller = ConversationHistoryController::new(sessions.clone(), adapter.clone());
    let snapshot = controller.get(&scope(), false).await.unwrap();
    let request = ConversationHistoryApply {
        scope: scope(),
        operation_id: "op1".into(),
        expected_revision: snapshot.revision.unwrap(),
        action: HistoryAction::ForkWhole,
        native_anchor: None,
    };
    Fixture { _alone: alone, _root: root, store, sessions, adapter, controller, request }
}

async fn setup() -> Fixture {
    setup_with(Adapter::new(&FULL)).await
}

impl Fixture {
    async fn fence(&self) -> Option<String> {
        self.store.inspect_history(KEY).await.unwrap().unwrap().record.history_fence.map(|fence| fence.operation_id)
    }
    async fn revision(&self) -> Option<String> {
        self.store.inspect_history(KEY).await.unwrap().unwrap().record.history_revision
    }
    fn finalize(&self, result: &HistoryNativeResult, destination: Option<&str>) -> ConversationHistoryFinalize {
        ConversationHistoryFinalize {
            scope: scope(),
            operation_id: self.request.operation_id.clone(),
            expected_revision: self.request.expected_revision.clone(),
            action: self.request.action,
            result: result.clone(),
            destination: destination.map(|key| HistoryDestination { chat_id: 8, conversation_key: key.into() }),
        }
    }
}

fn refused(result: &HistoryNativeResult) -> &str {
    assert_eq!(result.outcome, HistoryOutcome::Rejected);
    result.reason.as_deref().unwrap()
}

/// Holds a turn lock until released.
async fn hold(id: &str) -> (Promise<()>, Deferred<()>) {
    let (entered, release) = (Deferred::new(), Deferred::<()>::new());
    let (inside, open) = (entered.clone(), release.promise());
    let held = Promise::start(with_bridge_turn_lock(
        id,
        move || async move {
            inside.resolve(());
            open.await
        },
        BridgeTurnLockOptions::default(),
    ));
    entered.promise().await.unwrap();
    (held, release)
}

async fn conversation_lock(f: &Fixture) -> String {
    bridge_conversation_lock_id(7, None, Some(KEY), f.sessions.get_lock_namespace().await.unwrap().as_deref())
}

#[test]
fn previews_without_an_executable_revision_even_while_a_full_read_holds_the_lock() {
    local(async {
        let mut adapter = Adapter::new(&[Method::GetHistoryState, Method::ForkHistory, Method::RewindHistory, Method::GetHistoryPreview]);
        adapter.interruptible = true;
        let f = setup_with(adapter).await;
        f.adapter.state.calls.set(0);
        let mut preview = scope();
        preview.history_preview = true;
        let mut outdated = guarded(|| false);
        outdated.history_preview = true;
        assert_eq!(f.controller.get(&outdated, false).await.unwrap(), ConversationHistoryRead::default());
        assert_eq!(f.adapter.preview.calls.get(), 0);
        let menu = f.controller.get(&preview, false).await.unwrap();
        assert!(menu.supported && menu.deferred && menu.revision.is_none());
        assert_eq!(menu.capabilities, Some(HistoryCapabilities { rewind: false, fork: true, anchored_fork: true }));
        assert_eq!(f.adapter.state.calls.get(), 0);
        let (started, finish) = f.adapter.hold(Method::GetHistoryState);
        let pending = {
            let controller = f.controller.clone();
            Promise::start(async move { controller.get(&scope(), false).await })
        };
        started.await.unwrap();
        assert_eq!(f.controller.get(&preview, false).await.unwrap(), menu);
        let queued = f.controller.get(&preview, true).await.unwrap();
        assert!(queued.cached_while_pending && queued.blocked.as_deref() == Some("busy"));
        finish.resolve(());
        assert_eq!(pending.await.unwrap().revision.as_ref(), Some(&f.request.expected_revision));
        assert_eq!(f.adapter.state.calls.get(), 1);
        f.adapter.state.push(HistoryState { head: Some("external-change".into()), fork: Some((true, true)), ..HistoryState::default() });
        assert_eq!(refused(&f.controller.apply(&f.request).await), "source_changed");
        assert_eq!(*f.adapter.cached.borrow(), [true, true, false]);
        assert_eq!(f.adapter.fork.calls.get(), 0);
    });
}

#[test]
fn a_turn_interrupts_an_interruptible_read() {
    local(async {
        let mut adapter = Adapter::new(&FULL);
        adapter.interruptible = true;
        let f = setup_with(adapter).await;
        let (started, finish) = f.adapter.hold(Method::GetHistoryState);
        let controller = f.controller.clone();
        let reading = Promise::start(async move { controller.get(&scope(), false).await });
        started.await.unwrap();
        let options = BridgeTurnLockOptions { interrupt_history_snapshot: true, ..BridgeTurnLockOptions::default() };
        let turn = Promise::start(with_bridge_turn_lock(SESSION, || async { Ok(()) }, options));
        finish.resolve(());
        let answer = reading.await.unwrap();
        assert_eq!(answer.blocked.as_deref(), Some("busy"));
        assert!(!answer.cached_while_pending && answer.revision.is_none() && answer.capabilities.is_some());
        turn.await.unwrap();
    });
}

#[test]
fn keeps_the_fence_when_finalization_authorization_changes_during_binding_readback() {
    local(async {
        let f = setup().await;
        let result = f.controller.apply(&f.request).await;
        let allowed = Rc::new(Cell::new(true));
        let (seen, change) = (allowed.clone(), allowed.clone());
        f.sessions.after_read.replace(Some(Box::new(move || change.set(false))));
        let mut input = f.finalize(&result, Some("lark:fork"));
        input.scope = guarded(move || seen.get());
        assert_eq!(f.controller.finalize(&input).await.unwrap_err().message(), "history_source_changed");
        assert_eq!(f.fence().await.as_deref(), Some("op1"));
        assert_eq!(f.store.find_by_conversation_key("lark:fork").await.unwrap(), None);
        assert_eq!(f.adapter.fork.calls.get(), 1);
    });
}

#[test]
fn binds_only_after_a_native_receipt_is_supplied_and_preserves_the_source() {
    local(async {
        let f = setup().await;
        let result = f.controller.apply(&f.request).await;
        assert_eq!(
            serde_json::to_string(&result).unwrap(),
            r#"{"outcome":"applied","sourceSessionId":"native-source","destinationSessionId":"native-fork","nativeHead":"fork-head"}"#
        );
        assert_eq!(f.store.load().await.unwrap().chats.len(), 1);
        let input = f.finalize(&result, Some("lark:new-chat"));
        let revision = f.controller.finalize(&input).await.unwrap();
        assert_eq!(f.controller.finalize(&input).await.unwrap(), revision);
        let source = f.store.find_by_conversation_key(KEY).await.unwrap().unwrap();
        assert_eq!(source.codex_session_id, SESSION);
        let fork = f.store.find_by_conversation_key("lark:new-chat").await.unwrap().unwrap();
        assert_eq!((fork.codex_session_id.as_str(), fork.telegram_chat_id, fork.resume), ("native-fork", 8, Some(None)));
        assert_eq!(f.adapter.fork.calls.get(), 1);
        let nowhere = ConversationHistoryFinalize { operation_id: "op9".into(), destination: None, ..input };
        assert_eq!(f.controller.finalize(&nowhere).await.unwrap_err().message(), "history_destination_missing");
    });
}

#[test]
fn a_fork_keeps_the_project_of_its_source() {
    local(async {
        let f = setup().await;
        let mut request = f.request.clone();
        request.scope.workspace_override = Some("/srv/project".into());
        request.expected_revision = f.controller.get(&request.scope, false).await.unwrap().revision.unwrap();
        let result = f.controller.apply(&request).await;
        let input = ConversationHistoryFinalize { scope: request.scope, ..f.finalize(&result, Some("lark:new-chat")) };
        f.controller.finalize(&input).await.unwrap();
        let fork = f.store.find_by_conversation_key("lark:new-chat").await.unwrap().unwrap();
        let expected = ResumeState { session_id: "native-fork".into(), dir_name: String::new(), workspace_path: "/srv/project".into(), symlink_path: None };
        assert_eq!(fork.resume, Some(Some(expected)));
    });
}

#[test]
fn rejects_a_rebound_conversation_and_an_externally_changed_head_before_the_write() {
    local(async {
        let f = setup().await;
        f.adapter.state.push(native(Some("external-change")));
        assert_eq!(refused(&f.controller.apply(&f.request).await), "source_changed");
        let record = f.store.find_by_conversation_key(KEY).await.unwrap().unwrap();
        f.store.upsert(SessionRecord { codex_session_id: "another".into(), ..record.clone() }).await.unwrap();
        f.store.upsert(record).await.unwrap();
        assert_eq!(refused(&f.controller.apply(&f.request).await), "source_changed");
        assert_eq!(f.adapter.fork.calls.get(), 0);
    });
}

#[test]
fn does_not_call_a_native_mutation_when_the_session_is_occupied() {
    for blocked in [HistoryBlocked::Busy, HistoryBlocked::GoalActive, HistoryBlocked::BackgroundWork] {
        local(async {
            let f = setup().await;
            f.adapter.state.default.replace(HistoryState { blocked: Some(blocked), ..native(Some("head-1")) });
            assert_eq!(refused(&f.controller.apply(&f.request).await), blocked.as_str());
            assert_eq!(f.controller.get(&scope(), false).await.unwrap().blocked.as_deref(), Some(blocked.as_str()));
            assert_eq!(f.adapter.fork.calls.get(), 0);
            assert_eq!(f.fence().await, None);
        });
    }
}

#[test]
fn a_changed_workspace_invalidates_a_displayed_revision() {
    local(async {
        let f = setup().await;
        let mut request = f.request.clone();
        request.scope.workspace_override = Some("/srv/original-project".into());
        request.expected_revision = f.controller.get(&request.scope, false).await.unwrap().revision.unwrap();
        request.scope.workspace_override = Some("/srv/changed-project".into());
        assert_eq!(refused(&f.controller.apply(&request).await), "source_changed");
        assert_eq!(f.adapter.fork.calls.get(), 0);
    });
}

#[test]
fn does_not_read_or_change_native_history_during_an_owned_turn() {
    for native_turn in [false, true] {
        local(async {
            let f = setup().await;
            f.adapter.state.calls.set(0);
            let generation = f.store.inspect_history(KEY).await.unwrap().unwrap().record.history_generation;
            let id = if native_turn { SESSION.to_owned() } else { conversation_lock(&f).await };
            let (held, release) = hold(&id).await;
            let busy = f.controller.get(&scope(), false).await.unwrap();
            let expected = ConversationHistoryRead {
                capabilities: Some(HistoryCapabilities { rewind: true, fork: true, anchored_fork: true }),
                source_session_id: Some(SESSION.into()),
                binding_generation: generation,
                ..ConversationHistoryRead::blocked("busy")
            };
            assert_eq!(busy, expected);
            assert_eq!(refused(&f.controller.apply(&f.request).await), "busy");
            assert_eq!((f.adapter.state.calls.get(), f.adapter.fork.calls.get()), (0, 0));
            release.resolve(());
            held.await.unwrap();
        });
    }
}

#[test]
fn an_uncertain_result_stays_fenced_across_a_restart_without_running_twice() {
    local(async {
        let f = setup().await;
        f.adapter.fork.fail("connection closed after write");
        assert_eq!(f.controller.apply(&f.request).await, HistoryNativeResult::unknown());
        let sessions = Rc::new(Sessions { store: SessionStore::new(f.store.file_path()), after_read: RefCell::default() });
        let restarted = ConversationHistoryController::new(sessions, f.adapter.clone());
        let snapshot = restarted.get(&scope(), false).await.unwrap();
        assert_eq!((snapshot.blocked.as_deref(), snapshot.pending_operation.as_deref()), (Some("outcome_unknown"), Some("op1")));
        let second = ConversationHistoryApply { operation_id: "op2".into(), ..f.request.clone() };
        assert_eq!(refused(&restarted.apply(&second).await), "outcome_unknown");
        let error = restarted.finalize(&f.finalize(&HistoryNativeResult::unknown(), None)).await.unwrap_err();
        assert!(error.is("SessionHistoryPendingError") && error.message() == "history_outcome_pending");
        assert_eq!(f.adapter.fork.calls.get(), 1);
    });
}

#[test]
fn requires_an_exact_native_anchor_and_exact_exclusions() {
    local(async {
        let f = setup().await;
        let mut request = ConversationHistoryApply { action: HistoryAction::Rewind, ..f.request.clone() };
        assert_eq!(refused(&f.controller.apply(&request).await), "anchor_unavailable");
        for change in [("sessionId", json!("foreign")), ("rewind", json!(false)), ("extra", json!(1)), ("inputId", json!(""))] {
            let mut wrong = anchor();
            wrong[change.0] = change.1;
            request.native_anchor = Some(wrong);
            assert_eq!(refused(&f.controller.apply(&request).await), "anchor_unavailable");
        }
        assert_eq!(f.fence().await, None);
        f.adapter.rewind.push(applied(SESSION, "head-before", HistoryBoundary::BeforeInput, &[]));
        request.native_anchor = Some(anchor());
        assert_eq!(f.controller.apply(&request).await, HistoryNativeResult::unknown());
        assert_eq!(f.adapter.rewind.calls.get(), 1);
    });
}

#[test]
fn does_not_accept_a_result_with_a_different_boundary_or_session() {
    let fork = |session: &str, boundary| applied(session, "head-fork", boundary, &[]);
    let cases = [
        (HistoryAction::Rewind, applied(SESSION, "head-before", HistoryBoundary::AfterTurn, &["native-input-1"])),
        (HistoryAction::Rewind, applied("other", "head-before", HistoryBoundary::BeforeInput, &["native-input-1"])),
        (HistoryAction::ForkWhole, fork("native-fork", HistoryBoundary::BeforeInput)),
        (HistoryAction::ForkAnchor, fork("native-fork", HistoryBoundary::Whole)),
        (HistoryAction::ForkWhole, fork(SESSION, HistoryBoundary::Whole)),
        (HistoryAction::ForkWhole, fork("", HistoryBoundary::Whole)),
        (HistoryAction::ForkWhole, fork(&"x".repeat(4097), HistoryBoundary::Whole)),
    ];
    for (action, answer) in cases {
        local(async {
            let f = setup().await;
            f.adapter.rewind.default.replace(answer.clone());
            f.adapter.fork.default.replace(answer);
            let native_anchor = (action != HistoryAction::ForkWhole).then(anchor);
            let request = ConversationHistoryApply { action, native_anchor, ..f.request.clone() };
            assert_eq!(f.controller.apply(&request).await, HistoryNativeResult::unknown());
            assert_eq!(f.fence().await.as_deref(), Some("op1"));
        });
    }
}

#[test]
fn an_anchored_only_engine_offers_no_whole_fork() {
    local(async {
        let f = setup().await;
        f.adapter.state.default.replace(HistoryState { fork: Some((false, true)), head: Some("head-1".into()), ..HistoryState::default() });
        assert_eq!(refused(&f.controller.apply(&f.request).await), "unsupported");
        f.adapter.fork.push(applied("native-fork", "native-input-1", HistoryBoundary::AfterTurn, &[]));
        let request = ConversationHistoryApply { action: HistoryAction::ForkAnchor, native_anchor: Some(anchor()), ..f.request.clone() };
        let result = f.controller.apply(&request).await;
        assert_eq!((result.outcome, result.fork_boundary), (HistoryOutcome::Applied, Some(HistoryBoundary::AfterTurn)));
    });
}

#[test]
fn a_rewind_advances_the_revision_only_on_finalization() {
    local(async {
        let mut f = setup().await;
        f.request.action = HistoryAction::Rewind;
        f.request.native_anchor = Some(anchor());
        let before = f.revision().await;
        let result = f.controller.apply(&f.request).await;
        assert_eq!(result.excluded_native_input_ids.as_deref(), Some(&["native-input-1".to_owned()][..]));
        assert_eq!(result.fork_boundary, Some(HistoryBoundary::BeforeInput));
        assert_eq!(f.revision().await, before);
        f.controller.finalize(&f.finalize(&result, None)).await.unwrap();
        assert_ne!(f.revision().await, before);
    });
}

#[test]
fn a_native_refusal_clears_only_its_own_reservation() {
    local(async {
        let f = setup().await;
        f.adapter.fork.push(HistoryResult::rejected(HistoryRejection::SourceMissing));
        let result = f.controller.apply(&f.request).await;
        assert_eq!(refused(&result), "source_missing");
        let wrong = ConversationHistoryFinalize { operation_id: "wrong".into(), ..f.finalize(&result, None) };
        assert_eq!(f.controller.finalize(&wrong).await.unwrap_err().message(), "history_source_changed");
        f.controller.finalize(&f.finalize(&result, None)).await.unwrap();
        assert_eq!(f.fence().await, None);
        let unsupported = ConversationHistoryController::new(f.sessions.clone(), Rc::new(Adapter::new(&[])));
        assert_eq!(unsupported.get(&scope(), false).await.unwrap(), ConversationHistoryRead::default());
        assert_eq!(refused(&unsupported.apply(&f.request).await), "unsupported");
        let revision = unsupported.finalize(&f.finalize(&HistoryNativeResult::rejected("unsupported"), None)).await.unwrap();
        assert_eq!(Some(revision), f.revision().await);
        let done = unsupported.finalize(&f.finalize(&f.controller.apply(&f.request).await, Some("lark:x"))).await;
        assert!(done.unwrap_err().is("SessionHistoryPendingError"));
    });
}

#[test]
fn does_not_admit_two_callers_while_a_native_write_is_pending() {
    local(async {
        let f = setup().await;
        let (entered, release) = f.adapter.hold(Method::ForkHistory);
        let (controller, request) = (f.controller.clone(), f.request.clone());
        let first = Promise::start(async move { Ok(controller.apply(&request).await) });
        entered.await.unwrap();
        let second = ConversationHistoryApply { operation_id: "op2".into(), ..f.request.clone() };
        assert_eq!(refused(&f.controller.apply(&second).await), "busy");
        release.resolve(());
        assert_eq!(first.await.unwrap().outcome, HistoryOutcome::Applied);
        assert_eq!(f.adapter.fork.calls.get(), 1);
    });
}

#[test]
fn answers_busy_from_what_was_last_read_while_a_turn_is_pending() {
    local(async {
        let f = setup().await;
        f.adapter.state.calls.set(0);
        let busy = f.controller.get(&scope(), true).await.unwrap();
        assert!(busy.cached_while_pending && busy.source_session_id.as_deref() == Some(SESSION) && busy.binding_generation.is_some());
        assert_eq!(busy.capabilities, Some(HistoryCapabilities { rewind: true, fork: true, anchored_fork: true }));
        assert_eq!(f.adapter.state.calls.get(), 0);
        assert!(f.controller.get(&scope(), false).await.unwrap().revision.is_some());
        assert_eq!(f.adapter.state.calls.get(), 1);
        // Nothing is known yet in a new process: read once as usual.
        let fresh = ConversationHistoryController::new(f.sessions.clone(), f.adapter.clone());
        assert!(fresh.get(&scope(), true).await.unwrap().revision.is_some());
        assert_eq!(fresh.get(&scope(), true).await.unwrap().blocked.as_deref(), Some("busy"));
        assert_eq!(f.adapter.state.calls.get(), 2);
    });
}

#[test]
fn side_sessions_and_claims_keep_a_change_away() {
    local(async {
        let f = setup().await;
        let build = |native: bool, side: bool, claim: Option<SessionClaim>| {
            ConversationHistoryController::with_readers(f.sessions.clone(), f.adapter.clone(), Rc::new(move |_| native), claim, Rc::new(move |_| side))
        };
        for (native, side, reason) in [(true, true, "busy"), (false, true, "side_session")] {
            let controller = build(native, side, None);
            assert_eq!(controller.get(&scope(), false).await.unwrap().blocked.as_deref(), Some(reason));
            assert_eq!(refused(&controller.apply(&f.request).await), reason);
        }
        assert_eq!(refused(&build(false, false, Some(Rc::new(|_| None))).apply(&f.request).await), "busy");
        let returned = Rc::new(Cell::new(0));
        let count = returned.clone();
        let claim: SessionClaim = Rc::new(move |_| {
            let count = count.clone();
            Some(Box::new(move || count.set(count.get() + 1)))
        });
        assert_eq!(build(false, false, Some(claim)).apply(&f.request).await.outcome, HistoryOutcome::Applied);
        assert_eq!(returned.get(), 1);
    });
}

#[test]
fn reads_actions_and_anchors_from_the_protocol() {
    assert_eq!(HistoryAction::of(&json!({ "kind": "rewind", "anchorId": "a" })), Some(HistoryAction::Rewind));
    assert_eq!(HistoryAction::of(&json!({ "kind": "fork", "scope": "whole", "title": "t" })), Some(HistoryAction::ForkWhole));
    assert_eq!(HistoryAction::of(&json!({ "kind": "fork", "scope": "anchor", "anchorId": "a" })), Some(HistoryAction::ForkAnchor));
    assert_eq!(HistoryAction::of(&json!({ "kind": "fork" })), None);
    let parsed = parse_anchor(&anchor()).unwrap();
    assert_eq!(native_history_anchor(&EngineStreamEvent::HistoryAnchor { anchor: parsed.clone() }), Some(parsed.clone()));
    let broken = HistoryAnchor { fork_boundary: None, ..parsed };
    assert_eq!(native_history_anchor(&EngineStreamEvent::HistoryAnchor { anchor: broken }), None);
}
