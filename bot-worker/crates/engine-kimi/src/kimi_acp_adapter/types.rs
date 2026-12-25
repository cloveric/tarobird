//! The state of the adapter: one worker per live Kimi process, its foreground
//! turn, and the work Kimi does on its own beside it.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use indexmap::IndexMap;
use tb_engine_api::{ApprovalHandler, EngineStreamEvent, EventSink, Origin};
use tb_engine_kit::acp_connection::AcpConnection;
use tb_engine_kit::{ChildProcess, TextTail, Utf8Decoder};
use tb_js::abort::ListenerGuard;
use tb_js::timer::Timer;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, next_turn, spawn};
use tokio::sync::Notify;
use tokio::time::Instant;

use super::parse::RetryProgress;
use super::wire::ForegroundScope;
use crate::kimi_hook_relay::KimiHook;
use crate::kimi_plan_wire::KimiContinuationPlanReader;

pub type Handler = Option<EventSink>;
pub type Approval = Option<ApprovalHandler>;

/// A property of an object many tasks hold: read as a copy, written whole, so
/// no borrow can outlive one statement.
#[derive(Default)]
pub struct Field<T>(RefCell<T>);

impl<T: Clone> Field<T> {
    pub fn new(value: T) -> Self {
        Self(RefCell::new(value))
    }
    pub fn get(&self) -> T {
        self.0.borrow().clone()
    }
}

impl<T> Field<T> {
    pub fn set(&self, value: T) {
        // The old value may own something whose drop looks at this field.
        drop(self.0.replace(value));
    }
}

impl<T: Clone> Field<Option<T>> {
    pub fn is_some(&self) -> bool {
        self.0.borrow().is_some()
    }
    pub fn is_none(&self) -> bool {
        self.0.borrow().is_none()
    }
    pub fn take(&self) -> Option<T> {
        self.0.take()
    }
    /// `this.field ??= value`
    pub fn fill(&self, value: Option<T>) {
        if self.is_none() {
            self.set(value);
        }
    }
    /// `this.field = value ?? this.field`
    pub fn update(&self, value: Option<T>) {
        if value.is_some() {
            self.set(value);
        }
    }
}

impl Field<Option<String>> {
    pub fn is(&self, value: &str) -> bool {
        self.0.borrow().as_deref() == Some(value)
    }
}

/// `Map<string, V>`
pub struct Table<V>(RefCell<IndexMap<String, V>>);

impl<V> Default for Table<V> {
    fn default() -> Self {
        Self(RefCell::new(IndexMap::new()))
    }
}

impl<V: Clone> Table<V> {
    pub fn get(&self, key: &str) -> Option<V> {
        self.0.borrow().get(key).cloned()
    }
    pub fn has(&self, key: &str) -> bool {
        self.0.borrow().contains_key(key)
    }
    pub fn set(&self, key: &str, value: V) {
        let old = self.0.borrow_mut().insert(key.to_owned(), value);
        drop(old);
    }
    pub fn delete(&self, key: &str) -> Option<V> {
        self.0.borrow_mut().shift_remove(key)
    }
    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }
    pub fn clear(&self) {
        drop(self.0.take());
    }
    pub fn values(&self) -> Vec<V> {
        self.0.borrow().values().cloned().collect()
    }
    pub fn keys(&self) -> Vec<String> {
        self.0.borrow().keys().cloned().collect()
    }
    pub fn entries(&self) -> Vec<(String, V)> {
        self.0.borrow().iter().map(|(key, value)| (key.clone(), value.clone())).collect()
    }
    /// The table must not be used inside `change`.
    pub fn each_mut(&self, change: impl Fn(&mut V)) {
        self.0.borrow_mut().values_mut().for_each(change);
    }
    /// Whether any value passes, without copying the map.
    pub fn any(&self, test: impl Fn(&V) -> bool) -> bool {
        self.0.borrow().values().any(test)
    }
}

/// `clearTimeout(this.timer)`, or the timer that replaces it.
#[derive(Default)]
pub struct TimerSlot(RefCell<Option<Timer>>);

impl TimerSlot {
    pub fn set(&self, timer: Timer) {
        drop(self.0.replace(Some(timer)));
    }
    pub fn clear(&self) {
        drop(self.0.take());
    }
    pub fn is_set(&self) -> bool {
        self.0.borrow().is_some()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HookTerminal {
    pub failed: bool,
    /// What Kimi itself said about the failure.
    pub error_text: Option<String>,
    /// Why the review did not end normally when Kimi said nothing: the App writes that line.
    /// `review_timeout`, `review_failed` or `review_interrupted`.
    pub note: Option<&'static str>,
    pub safety_expiry: bool,
}

impl HookTerminal {
    pub const COMPLETED: Self = Self { failed: false, error_text: None, note: None, safety_expiry: false };
    pub const FAILED: Self = Self { failed: true, ..Self::COMPLETED };

    pub fn of(failed: bool) -> Self {
        if failed { Self::FAILED } else { Self::COMPLETED }
    }
}

/// Events of one turn, delivered one after another and never inside the code
/// that queued them: what that code reports itself comes first.
#[derive(Default)]
pub struct EventChain(Rc<Events>);

#[derive(Default)]
struct Events {
    waiting: RefCell<VecDeque<EngineStreamEvent>>,
    delivering: Cell<bool>,
    queued: Cell<u64>,
    delivered: Cell<u64>,
    changed: Notify,
}

impl EventChain {
    pub fn push(&self, handler: &Handler, event: EngineStreamEvent) {
        let Some(handler) = handler.clone() else { return };
        let events = self.0.clone();
        events.waiting.borrow_mut().push_back(event);
        events.queued.set(events.queued.get() + 1);
        if events.delivering.replace(true) {
            return;
        }
        spawn(async move {
            next_turn().await;
            loop {
                let next = events.waiting.borrow_mut().pop_front();
                let Some(event) = next else { break };
                // Engine event rendering is best-effort and must not break the turn.
                let _ = handler(event).await;
                events.delivered.set(events.delivered.get() + 1);
                events.changed.notify_waiters();
            }
            events.delivering.set(false);
        });
    }

    pub fn is_idle(&self) -> bool {
        self.0.delivered.get() == self.0.queued.get()
    }

    /// Everything queued so far has been delivered.
    pub async fn idle(&self) {
        let events = self.0.clone();
        let last = events.queued.get();
        loop {
            let changed = events.changed.notified();
            if events.delivered.get() >= last {
                return;
            }
            changed.await;
        }
    }
}

pub struct Turn {
    pub turn_id: i64,
    /// Exact ACP prompt text; Kimi hooks echo it for a queued or started turn.
    pub prompt_text: String,
    pub compaction_id: Field<Option<String>>,
    /// A turn-content ACP update was routed to this turn.
    pub engine_activity: Cell<bool>,
    /// User-visible reply text or activity that may already have run a tool.
    pub observed_work: Cell<bool>,
    pub retry: RefCell<RetryProgress>,
    pub prompt_sent: Cell<bool>,
    pub foreground_scope: Field<Option<Rc<ForegroundScope>>>,
    /// The ACP session/prompt request itself has settled.
    pub prompt_returned: Cell<bool>,
    /// UserPromptQueued carried this prompt: Kimi queued it behind its own turn.
    pub queued_prompt_id: Field<Option<String>>,
    /// TurnStarted(origin user) carried this prompt.
    pub kimi_turn_id: Field<Option<String>>,
    /// End of the Kimi turn `kimi_turn_id` (hook, next TurnStarted or wire).
    pub kimi_turn_terminal: Field<Option<HookTerminal>>,
    /// ACP returned at once and Kimi runs this prompt later, without an ACP driver.
    pub awaiting_queued_turn: Cell<bool>,
    pub kimi_turn_changed: Notify,
    pub assistant_text: RefCell<String>,
    pub assistant_boundary_pending: Cell<bool>,
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
    pub on_approval_request: Approval,
    pub on_engine_event: Handler,
    pub approval_abort: AbortController,
    pub abort_signal: Option<AbortSignal>,
    pub abort_listener: RefCell<Option<ListenerGuard>>,
    pub total_timeout: TimerSlot,
    pub inactivity_timeout: TimerSlot,
    pub inactivity_since: Cell<Instant>,
    pub cancel_grace_timeout: TimerSlot,
    pub timeouts_disabled: bool,
    pub stop_error: Field<Option<JsError>>,
    pub stop_requested: Cell<bool>,
    failure: Deferred<()>,
    interruption: Deferred<()>,
    pub events: EventChain,
}

pub struct TurnInput {
    pub turn_id: i64,
    pub prompt_text: String,
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
    pub on_approval_request: Approval,
    pub on_engine_event: Handler,
    pub abort_signal: Option<AbortSignal>,
    pub timeouts_disabled: bool,
}

/// `Promise.race([work, failurePromise])`
pub async fn or_rejected<T>(work: impl Future<Output = Res<T>>, failure: &Deferred<()>) -> Res<T> {
    tokio::select! {
        biased;
        result = work => result,
        error = rejection(failure.promise()) => Err(error),
    }
}

/// `Promise<never>`: settles only with the rejection.
async fn rejection(promise: Promise<()>) -> JsError {
    match promise.await {
        Err(error) => error,
        Ok(()) => std::future::pending().await,
    }
}

impl Turn {
    pub fn new(input: TurnInput) -> Self {
        Self {
            turn_id: input.turn_id,
            prompt_text: input.prompt_text,
            compaction_id: Field::default(),
            engine_activity: Cell::new(false),
            observed_work: Cell::new(false),
            retry: RefCell::default(),
            prompt_sent: Cell::new(false),
            foreground_scope: Field::default(),
            prompt_returned: Cell::new(false),
            queued_prompt_id: Field::default(),
            kimi_turn_id: Field::default(),
            kimi_turn_terminal: Field::default(),
            awaiting_queued_turn: Cell::new(false),
            kimi_turn_changed: Notify::new(),
            assistant_text: RefCell::default(),
            assistant_boundary_pending: Cell::new(false),
            on_progress: input.on_progress,
            on_approval_request: input.on_approval_request,
            on_engine_event: input.on_engine_event,
            approval_abort: AbortController::new(),
            abort_signal: input.abort_signal,
            abort_listener: RefCell::new(None),
            total_timeout: TimerSlot::default(),
            inactivity_timeout: TimerSlot::default(),
            inactivity_since: Cell::new(Instant::now()),
            cancel_grace_timeout: TimerSlot::default(),
            timeouts_disabled: input.timeouts_disabled,
            stop_error: Field::default(),
            stop_requested: Cell::new(false),
            failure: Deferred::new(),
            interruption: Deferred::new(),
            events: EventChain::default(),
        }
    }

    pub fn reject_failure(&self, error: JsError) {
        self.failure.reject(error);
    }

    pub fn reject_interruption(&self, error: JsError) {
        self.interruption.reject(error);
    }

    /// `Promise.race([work, failurePromise])`. What is raced here is never
    /// settled yet in the original, so an earlier failure wins.
    pub async fn or_failure<T>(&self, work: impl Future<Output = T>) -> Res<T> {
        if let Some(Err(error)) = self.failure.promise().peek() {
            return Err(error);
        }
        tokio::select! {
            biased;
            result = work => Ok(result),
            error = rejection(self.failure.promise()) => Err(error),
        }
    }

    /// `Promise.race([work, failurePromise, interruptionPromise])`
    pub async fn or_stopped<T>(&self, work: impl Future<Output = T>) -> Res<T> {
        for earlier in [&self.failure, &self.interruption] {
            if let Some(Err(error)) = earlier.promise().peek() {
                return Err(error);
            }
        }
        tokio::select! {
            biased;
            result = work => Ok(result),
            error = rejection(self.failure.promise()) => Err(error),
            error = rejection(self.interruption.promise()) => Err(error),
        }
    }

    pub fn queue_event(&self, event: EngineStreamEvent) {
        self.events.push(&self.on_engine_event, event);
    }

    /// `Promise.race([this.eventChain, failurePromise, interruptionPromise])`
    pub async fn events_delivered(&self) -> Res {
        if self.events.is_idle() {
            return Ok(());
        }
        self.or_stopped(self.events.idle()).await
    }
}

/// An update with its admission captured at arrival.
#[derive(Clone)]
pub struct AcceptedUpdate {
    /// `SessionNotification`
    pub notification: Value,
    pub pending: Option<Rc<Turn>>,
    pub at: i64,
}

/// What one linked terminal proved about a tool call.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TerminalEvidence {
    pub output: Option<String>,
    pub exit_code: Option<i64>,
    pub truncated: bool,
}

#[derive(Default)]
pub struct ToolState {
    pub tool_call_id: String,
    pub tool_name: String,
    pub raw_input: Option<Rc<Value>>,
    pub raw_output: Option<Value>,
    pub latest_content_text: Option<Rc<str>>,
    /// The newest content text that arrived while the call's input was not known yet: the arguments being written.
    pub argument_text: Option<Rc<str>>,
    /// `ToolCallContent[]`
    pub content: Option<Vec<Value>>,
    pub terminal_ids: Vec<String>,
    pub emitted_input: Option<Rc<Value>>,
    pub emitted_name: Option<String>,
    pub progress_text: Rc<str>,
    pub terminal_evidence: Option<TerminalEvidence>,
    pub emitted_use: bool,
    pub emitted_result: bool,
}

pub type Tool = Rc<RefCell<ToolState>>;

pub struct DetachedQuestion {
    pub state: Tool,
    pub started_in_turn_id: Cell<Option<i64>>,
    pub task_id: Field<Option<String>>,
    pub owner_turn_id: Option<i64>,
    pub on_engine_event: Handler,
    pub on_approval_request: Approval,
    pub last_seen_at: Cell<i64>,
}

#[derive(Clone)]
pub struct DetachedApproval {
    pub controller: AbortController,
    pub task_id: Option<String>,
    pub started_at: i64,
}

pub struct Task {
    pub task_id: String,
    pub workflow_id: Field<String>,
    pub session_id: Field<Option<String>>,
    pub description: Field<Option<String>>,
    pub kind: Field<Option<String>>,
    pub status: Field<Option<String>>,
    pub owner_agent_id: Field<Option<String>>,
    pub subagent_id: Field<Option<String>>,
    pub subagent_name: Field<Option<String>>,
    pub subagent_response: Field<Option<String>>,
    pub owner_turn_id: Cell<Option<i64>>,
    /// Confirmed launch provenance for the App. Notification receipt alone may occur in an unrelated turn.
    pub started_in_turn_id: Cell<Option<i64>>,
    pub on_engine_event: Field<Handler>,
    pub on_approval_request: Field<Approval>,
    pub continuation_task_id: Field<Option<String>>,
    pub internal_continuation_stage: Cell<bool>,
    pub suppress_user_delivery: Cell<bool>,
    pub start_emitted: Cell<bool>,
    pub last_seen_at: Cell<i64>,
    /// A `Notification` hook.
    pub pending_notification: Field<Option<Rc<KimiHook>>>,
    pub notification_timer: TimerSlot,
    pub terminal_observed: Cell<bool>,
}

impl Task {
    pub fn new(task_id: &str, workflow_id: String, now: i64) -> Self {
        Self {
            task_id: task_id.to_owned(),
            workflow_id: Field::new(workflow_id),
            session_id: Field::default(),
            description: Field::default(),
            kind: Field::default(),
            status: Field::default(),
            owner_agent_id: Field::default(),
            subagent_id: Field::default(),
            subagent_name: Field::default(),
            subagent_response: Field::default(),
            owner_turn_id: Cell::new(None),
            started_in_turn_id: Cell::new(None),
            on_engine_event: Field::default(),
            on_approval_request: Field::default(),
            continuation_task_id: Field::default(),
            internal_continuation_stage: Cell::new(false),
            suppress_user_delivery: Cell::new(false),
            start_emitted: Cell::new(false),
            last_seen_at: Cell::new(now),
            pending_notification: Field::default(),
            notification_timer: TimerSlot::default(),
            terminal_observed: Cell::new(false),
        }
    }

    pub fn is_process(&self) -> bool {
        self.kind.is("process") || self.task_id.starts_with("bash-")
    }
}

/// A review turn Kimi starts by itself when a background task has ended.
pub struct Continuation {
    pub task_id: String,
    pub workflow_id: Field<String>,
    pub session_id: Field<Option<String>>,
    pub status: Field<Option<String>>,
    pub summary: Field<Option<String>>,
    pub raw_text: Field<Option<String>>,
    pub last_seen_at: Cell<i64>,
    pub on_engine_event: Field<Handler>,
    pub on_approval_request: Field<Approval>,
    pub approval_abort: AbortController,
    pub assistant_text: RefCell<String>,
    pub assistant_boundary_pending: Cell<bool>,
    pub active_turn_id: Field<Option<String>>,
    pub review_turn_id: Field<Option<String>>,
    pub fallback_timer: TimerSlot,
    pub terminal_timer: TimerSlot,
    pub pending_terminal: Field<Option<Rc<HookTerminal>>>,
    pub task_origin_review_started: Cell<bool>,
    pub work: Field<Option<Rc<ConversationWork>>>,
    pub late_after_fallback: bool,
    pub suppress_user_delivery: Cell<bool>,
    pub started_in_turn_id: Cell<Option<i64>>,
}

impl Continuation {
    pub fn new(task_id: &str, workflow_id: String, now: i64, late_after_fallback: bool) -> Self {
        Self {
            task_id: task_id.to_owned(),
            workflow_id: Field::new(workflow_id),
            session_id: Field::default(),
            status: Field::default(),
            summary: Field::default(),
            raw_text: Field::default(),
            last_seen_at: Cell::new(now),
            on_engine_event: Field::default(),
            on_approval_request: Field::default(),
            approval_abort: AbortController::new(),
            assistant_text: RefCell::default(),
            assistant_boundary_pending: Cell::new(false),
            active_turn_id: Field::default(),
            review_turn_id: Field::default(),
            fallback_timer: TimerSlot::default(),
            terminal_timer: TimerSlot::default(),
            pending_terminal: Field::default(),
            task_origin_review_started: Cell::new(false),
            work: Field::default(),
            late_after_fallback,
            suppress_user_delivery: Cell::new(false),
            started_in_turn_id: Cell::new(None),
        }
    }
}

pub struct ConversationWork {
    pub turn_id: String,
    pub scope_id: String,
    pub origin: Origin,
    pub handler: Handler,
}

pub struct HookTurn {
    /// A terminal hook can be observed before its ACP TaskStop result drains.
    pub terminal_observed: Cell<bool>,
    pub turn_id: Field<String>,
    pub origin_kind: String,
    pub continuation_task_id: Option<String>,
}

impl HookTurn {
    pub fn new(turn_id: &str, origin_kind: &str, continuation_task_id: Option<&str>) -> Rc<Self> {
        Rc::new(Self {
            terminal_observed: Cell::new(false),
            turn_id: Field::new(turn_id.to_owned()),
            origin_kind: origin_kind.to_owned(),
            continuation_task_id: continuation_task_id.map(str::to_owned),
        })
    }

    pub fn is_task(&self) -> bool {
        self.origin_kind == "task"
    }

    /// The task this review is about, when it is one.
    pub fn reviews(&self) -> Option<&str> {
        self.continuation_task_id.as_deref().filter(|_| self.is_task())
    }
}

pub struct IgnoredHookTurn {
    pub turn_id: String,
    pub started_at: i64,
    /// Its terminal already arrived: drop its late updates, never hold prompts.
    pub ended_at: Cell<Option<i64>>,
    /// Engine-owned, ACP streams it without a turn ID.
    pub native_autonomous: bool,
}

#[derive(Clone)]
pub struct PendingHookTerminal {
    pub turn_id: Option<String>,
    pub terminal: HookTerminal,
    pub received_at: i64,
}

/// What is remembered of a background task that has ended.
#[derive(Clone, Default)]
pub struct TerminalTask {
    pub terminal_at: i64,
    pub started_in_turn_id: Option<i64>,
    pub workflow_id: String,
    pub session_id: Option<String>,
    pub status: Option<String>,
    pub summary: Option<String>,
    pub on_engine_event: Handler,
    pub on_approval_request: Approval,
    pub task_origin_review_started: bool,
    pub suppress_user_delivery: bool,
}

#[derive(Clone, Default)]
pub struct TaskListEntry {
    pub label: String,
    pub kind: Option<String>,
    pub started_at: i64,
}

#[derive(Clone)]
pub struct PlanRetry {
    pub task_id: String,
    pub controller: AbortController,
}

pub struct PlanOwner {
    pub reader: KimiContinuationPlanReader,
    pub on_engine_event: EventSink,
    pub abort_signal: Option<AbortSignal>,
    pub plan_retries: Table<PlanRetry>,
    /// `(review, snapshots)`
    pub published_plan: Cell<Option<(i64, usize)>>,
}

pub type Waiter = Deferred<()>;

/// Recent stderr text of the process.
pub struct StderrTail {
    pub decoder: Utf8Decoder,
    pub text: TextTail,
}

pub struct Worker {
    /// `InitializeResponse`
    pub initialized: Field<Option<Rc<Value>>>,
    /// `kimiStreamsAutonomousTurns(initialized)`
    pub streams_autonomous_turns: Cell<bool>,
    /// `SessionConfigOption[]`
    pub config_options: Field<Option<Rc<Vec<Value>>>>,
    pub history_settings_uncertain: Cell<bool>,
    pub child: ChildProcess,
    pub connection: AcpConnection,
    pub requested_session_id: String,
    pub current_session_id: Field<Option<String>>,
    pub workspace_path: String,
    pub settings_key: String,
    /// The model this process was started for, when one was chosen.
    pub model: Option<String>,
    /// Exact ACP `additionalDirectories`, fixed for this native session.
    pub extra_workspaces: Vec<String>,
    pub runtime_mode: &'static str,
    pub deferred_settings_key: Field<Option<String>>,
    /// Set to the number of tasks when a settings change was deferred; rendered
    /// in the request locale and appended once after a successful turn.
    pub deferred_settings_notice: Cell<Option<usize>>,
    pub hook_relay_active: bool,
    pub stderr: RefCell<StderrTail>,
    pub pending_turn: Field<Option<Rc<Turn>>>,
    pub foreground_plan_owner: Field<Option<Rc<PlanOwner>>>,
    /// Foreground turns that obtained this worker and have not finished. Covers
    /// the gap before `pending_turn` is installed, so no idle release kills it.
    pub turn_reservations: Cell<u32>,
    pub session_update_tail: Field<Promise<()>>,
    pub pending_session_updates: Cell<usize>,
    pub on_engine_event: Field<Handler>,
    pub tools: Table<Tool>,
    pub background_tasks: Table<Rc<Task>>,
    pub background_continuations: Table<Rc<Continuation>>,
    pub background_continuation_waiters: RefCell<Vec<Waiter>>,
    /// Prompt texts of queued prompts whose wait ended before their turn started: Kimi still runs them.
    pub abandoned_queued_prompts: RefCell<Vec<String>>,
    pub detached_questions: Table<Rc<DetachedQuestion>>,
    pub detached_approvals: Table<DetachedApproval>,
    pub terminal_background_tasks: Table<TerminalTask>,
    /// What the App task list shows for detached work, kept while its tombstone lives.
    pub task_list_entries: Table<TaskListEntry>,
    pub terminals: Table<Rc<super::terminals::AcpTerminal>>,
    pub conversation_work: Field<Option<Rc<ConversationWork>>>,
    pub active_hook_turn: Field<Option<Rc<HookTurn>>>,
    pub ignored_hook_turn: Field<Option<Rc<IgnoredHookTurn>>>,
    pub pending_hook_terminal: Field<Option<PendingHookTerminal>>,
    pub ignored_hook_terminal_starts: RefCell<VecDeque<i64>>,
    /// Polls the wire for Kimi-owned turns whose end produced no hook.
    pub kimi_turn_watch_timer: TimerSlot,
    pub last_activity_at: Cell<i64>,
    pub removed: Cell<bool>,
    pub failure_error: Field<Option<JsError>>,
    pub failure: Deferred<()>,
    /// The signals of background questions also abort when the process fails after the answer.
    pub question_signals: RefCell<Vec<AbortController>>,
}

impl Worker {
    /// Forgets the tools of earlier turns. The hook of a started turn can arrive after its first tools, whose IDs begin with the turn.
    pub fn keep_tools_of_turn(&self, turn_id: &str) {
        for tool_call_id in self.tools.keys() {
            if tool_call_id.strip_prefix(turn_id).is_none_or(|rest| !rest.starts_with(':')) {
                self.tools.delete(&tool_call_id);
            }
        }
    }

    /// `Promise.race([work, worker.failurePromise])`
    pub async fn or_failure<T>(&self, work: impl Future<Output = Res<T>>) -> Res<T> {
        or_rejected(work, &self.failure).await
    }

    pub fn reject_failure(&self, error: JsError) {
        if self.failure.reject(error.clone()) {
            for question in self.question_signals.take() {
                question.abort_with(error.clone());
            }
        }
    }

    pub async fn failed(&self) -> JsError {
        rejection(self.failure.promise()).await
    }

    pub fn is_current_turn(&self, turn: &Rc<Turn>) -> bool {
        self.pending_turn.get().is_some_and(|current| Rc::ptr_eq(&current, turn))
    }

    pub fn session_id(&self) -> Option<String> {
        self.current_session_id.get()
    }
}

/// `emitEngineEvent`: the receiver has the event when this returns; the
/// promise settles when it is done with it.
pub fn emit(handler: &Handler, event: EngineStreamEvent) -> Promise<()> {
    match handler {
        Some(handler) => handler(event),
        None => Promise::resolved(()),
    }
}

/// `void this.emitEngineEvent(...)`
pub fn emit_later(handler: &Handler, event: EngineStreamEvent) {
    drop(emit(handler, event));
}

pub fn same_turn(a: Option<&Rc<Turn>>, b: Option<&Rc<Turn>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}
