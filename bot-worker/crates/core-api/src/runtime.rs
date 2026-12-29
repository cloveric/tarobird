//! `src/core/runtime.ts`: what the turns of one Bot share while they run.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::{ApprovalDecision, ApprovalRequest, ApprovalScopes, Engine, Locale};
use tb_js::promise::LocalFuture;
use tb_js::timer::Timer;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value};
use tb_media::chat_queue::{ChatQueue, OnQueueWait};
use tb_media::message_normalizer::{ChatMode, NormalizedBridgeMessage};

use crate::{Channel, SharedMap};

/// Where a run's answer continues after a message or card of the user.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContinuationAnchor {
    pub after_message_id: Option<String>,
    pub after_action_id: Option<String>,
    /// `(user id, request id)`
    pub after_client_msg: Option<(String, String)>,
}

/// `SteerInputIdentity`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SteerInputIdentity {
    pub request_id: String,
    pub user_id: String,
    pub target_id: String,
}

pub type SplitRunCard = Rc<dyn Fn(Option<ContinuationAnchor>) -> LocalFuture<'static, Res>>;
pub type MarkSteer = Rc<dyn Fn(SteerInputIdentity) -> LocalFuture<'static, Res>>;

/// `abortController` of a run: an `AbortController`, or the
/// `CoreGoalRunController` of `src/core/bus.ts` for an autonomous goal.
///
/// A running /goal holds the `active_runs` slot of its conversation for the
/// whole pursuit. Ordinary turns that run meanwhile attach here, and `abort` —
/// what /stop and every stop button call — goes to the attached turns first:
/// the pursuit survives, and only ends when nothing else runs. `/goal clear`
/// and a replacing /goal use `abort_goal` and `abort_all`.
#[derive(Clone, Default)]
pub struct RunController {
    own: AbortController,
    concurrent_turns: Option<Rc<RefCell<Vec<Rc<ActiveRun>>>>>,
}

impl From<AbortController> for RunController {
    fn from(own: AbortController) -> Self {
        Self { own, concurrent_turns: None }
    }
}

impl RunController {
    /// `new CoreGoalRunController()`
    pub fn goal() -> Self {
        Self { own: AbortController::new(), concurrent_turns: Some(Rc::default()) }
    }

    /// `instanceof CoreGoalRunController`
    pub fn is_goal(&self) -> bool {
        self.concurrent_turns.is_some()
    }

    pub fn signal(&self) -> AbortSignal {
        self.own.signal()
    }

    /// The same controller object.
    pub fn same(&self, other: &RunController) -> bool {
        self.signal().same(&other.signal())
    }

    fn turns(&self) -> Vec<Rc<ActiveRun>> {
        self.concurrent_turns.as_ref().map(|turns| turns.borrow().clone()).unwrap_or_default()
    }

    /// The turn attached last that is still live (not yet aborted).
    pub fn live_concurrent_turn(&self) -> Option<Rc<ActiveRun>> {
        self.turns().into_iter().rev().find(|turn| !turn.abort_controller.signal().is_aborted())
    }

    /// Attaches a turn to the goal. Undo it with `detach_concurrent_turn` for
    /// this exact turn, so completion cannot discard another cancellation handle.
    pub fn attach_concurrent_turn(&self, turn: &Rc<ActiveRun>) {
        if let Some(turns) = &self.concurrent_turns {
            let mut turns = turns.borrow_mut();
            if !turns.iter().any(|known| Rc::ptr_eq(known, turn)) {
                turns.push(turn.clone());
            }
        }
    }

    pub fn detach_concurrent_turn(&self, turn: &Rc<ActiveRun>) {
        if let Some(turns) = &self.concurrent_turns {
            turns.borrow_mut().retain(|known| !Rc::ptr_eq(known, turn));
        }
    }

    pub fn abort(&self) {
        self.stop(None);
    }

    pub fn abort_with(&self, reason: JsError) {
        self.stop(Some(reason));
    }

    fn stop(&self, reason: Option<JsError>) {
        if self.live_concurrent_turn().is_some() {
            self.stop_turns(reason);
        } else {
            self.stop_own(reason);
        }
    }

    fn stop_turns(&self, reason: Option<JsError>) {
        for turn in self.turns() {
            turn.abort_controller.stop(reason.clone());
        }
    }

    fn stop_own(&self, reason: Option<JsError>) {
        match reason {
            Some(reason) => self.own.abort_with(reason),
            None => self.own.abort(),
        }
    }

    /// Ends the pursuit itself, bypassing the routing to attached turns.
    pub fn abort_goal(&self) {
        self.stop_own(None);
    }

    /// Ends the pursuit and any attached turn. Used by a replacing /goal, which
    /// claims the slot: leaving either running would orphan it where no stop
    /// control can reach it.
    pub fn abort_all(&self) {
        self.stop_turns(None);
        self.stop_own(None);
    }
}

/// `CoreActiveRun`. Compare runs with `Rc::ptr_eq`.
#[derive(Default)]
pub struct ActiveRun {
    pub abort_controller: RunController,
    /// A live run card exists; a stop updates it and sends no extra text.
    pub has_run_card: Cell<bool>,
    /// An autonomous Codex goal watcher, the only run `/goal clear` aborts.
    pub goal_watch: Cell<bool>,
    pub live_goal: RefCell<Option<tb_engine_api::LiveGoalControl>>,
    pub update_goal_objective: RefCell<Option<Rc<dyn Fn(&str)>>>,
    /// Epoch milliseconds; without it the run may always be steered.
    pub started_at: Cell<Option<i64>>,
    /// The queued input this run executes, for an exactly targeted stop.
    pub source_message_id: RefCell<Option<String>>,
    /// The `/goal` input a pursuit answers. Names the reply a steer went into, never a stop target.
    pub goal_message_id: RefCell<Option<String>>,
    /// Volatile identity for outbound dispatch, revoked when this pursuit ends.
    pub goal_dispatch_id: RefCell<Option<String>>,
    /// A run started from a card replies to that card. Display only.
    pub reply_to_message_id: RefCell<Option<String>>,
    /// Preparing attachments or transcribing before any engine turn.
    pub preparing_media: Cell<bool>,
    pub split_run_card: RefCell<Option<SplitRunCard>>,
    pub mark_steer: RefCell<Option<MarkSteer>>,
    /// Recheck the current card synchronously. A continuation gets a new run ID.
    pub matches_goal: RefCell<Option<Rc<dyn Fn(&str) -> bool>>>,
}

/// `ManagedCardHandle`: a sent card that is updated in place, one update after
/// the other. The App has no separate card id.
#[derive(Clone)]
pub struct ManagedCard(pub Rc<ManagedCardState>);

pub struct ManagedCardState {
    pub message_id: String,
    pub sequence: Cell<u64>,
    pub updates: tb_js::promise::Chain,
}

impl ManagedCard {
    pub fn new(message_id: impl Into<String>) -> Self {
        Self(Rc::new(ManagedCardState { message_id: message_id.into(), sequence: Cell::new(0), updates: Default::default() }))
    }
    pub fn message_id(&self) -> &str {
        &self.0.message_id
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueuePolicy {
    pub preempt: bool,
    pub batch_window_ms: u64,
}

/// `PendingCoreBatch`
pub struct PendingBatch {
    pub normalized: RefCell<NormalizedBridgeMessage>,
    pub members: RefCell<Vec<NormalizedBridgeMessage>>,
    pub texts: RefCell<Vec<String>>,
    pub awaiting_attachment: Cell<bool>,
    pub on_wait: RefCell<OnQueueWait>,
    pub timer: RefCell<Option<Timer>>,
    /// Settled together when the batch has run.
    pub waiting: RefCell<Vec<Deferred<bool>>>,
}

/// What commands need from the scheduler.
#[async_trait(?Send)]
pub trait Scheduler {
    async fn refresh(&self) -> Res;
    /// `false`: the job does not exist or already runs.
    async fn run_job_now(&self, job_id: &str) -> Res<bool>;
}

/// `CoreAgentBusRun`: present while one Hub-dispatched Agent Bus input runs.
#[derive(Clone)]
pub struct AgentBusRun {
    /// Stops exactly this run, whatever else happens in the conversation.
    pub signal: AbortSignal,
    pub started: Rc<dyn Fn()>,
    /// The handled outcome that the audit log records, with its detail.
    pub outcome: Rc<dyn Fn(&'static str, Option<&str>)>,
}

/// `BusDelegateInput`
#[derive(Clone, Default)]
pub struct BusDelegateInput {
    pub from_instance: String,
    pub target_instance: String,
    pub prompt: String,
    pub depth: i64,
    pub state_dir: String,
    pub timeout_ms: Option<u64>,
    pub abort_signal: Option<AbortSignal>,
    pub agent_bus_member_index: Option<usize>,
}

/// `BusTalkResponse`
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BusTalkResponse {
    pub success: bool,
    pub text: String,
    pub from_instance: Option<String>,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub retryable: Option<bool>,
    pub duration_ms: Option<f64>,
    pub protocol_version: Option<i64>,
    pub capabilities: Option<Vec<String>>,
}

pub type DelegateToInstance = Rc<dyn Fn(BusDelegateInput) -> LocalFuture<'static, Res<BusTalkResponse>>>;

#[derive(Clone, Default)]
pub struct BusRuntime {
    /// `None` uses the real peer connection.
    pub delegate_to_instance: Option<DelegateToInstance>,
    pub agent_bus_run: Option<AgentBusRun>,
}

pub type AnswerActiveTurn = Rc<dyn Fn(String, Option<ContinuationAnchor>) -> LocalFuture<'static, Res<bool>>>;

/// `AsyncQuestionDelivery`
#[derive(Clone, Default)]
pub struct AsyncQuestion {
    pub native_request_id: Option<String>,
    pub native_session_id: Option<String>,
    pub is_current_turn: Option<Rc<dyn Fn() -> bool>>,
    pub answer_active_turn: Option<AnswerActiveTurn>,
}

/// Input of `requestCoreApproval` (`src/core/card-actions.ts`).
#[derive(Clone)]
pub struct ApprovalInput {
    pub channel: Channel,
    pub runtime: ServiceRuntime,
    pub chat_id: String,
    pub conversation_key: Option<String>,
    /// `bridgeChatType === "group"`; `None` when unknown.
    pub group: Option<bool>,
    pub requester_user_id: Option<i64>,
    pub reply_to: Option<String>,
    pub reply_in_thread: bool,
    pub locale: Option<Locale>,
    pub request: ApprovalRequest,
    pub async_question: Option<AsyncQuestion>,
    /// Receives the id of the message with the card.
    pub on_presented: Option<Rc<dyn Fn(Option<&str>)>>,
    /// Receives the id of the answer's receipt.
    pub on_submitted: Option<Rc<dyn Fn(Option<&str>)>>,
    pub abort_signal: Option<AbortSignal>,
}

/// `requestCoreApproval`, handed to the team commands and replaced in tests.
pub type RequestApproval = Rc<dyn Fn(ApprovalInput) -> LocalFuture<'static, Res<ApprovalDecision>>>;

/// `PendingCoreApproval`. Its promise is `decision`; settling it is the
/// original's `resolve` and `reject`.
pub struct PendingApproval {
    pub decision: Deferred<ApprovalDecision>,
    pub async_question: Option<AsyncQuestion>,
    /// Receives the id of the answer's receipt.
    pub on_submitted: Option<Rc<dyn Fn(Option<&str>)>>,
    /// The separately cancellable follow-up with a queued answer.
    pub async_task_id: RefCell<Option<String>>,
    pub submitting: Cell<bool>,
    pub cancelled: Cell<bool>,
    pub request_id: String,
    pub chat_id: String,
    pub conversation_key: Option<String>,
    /// `bridgeChatType === "group"`; `None` when unknown.
    pub group: Option<bool>,
    pub requester_user_id: Option<i64>,
    pub reply_to: Option<String>,
    pub reply_in_thread: bool,
    pub ask_user_question_input: Option<Value>,
    pub approval_engine: Option<Engine>,
    pub approval_worker_name: Option<String>,
    pub approval_tool_name: Option<String>,
    pub approval_tool_input: Option<Value>,
    pub approval_scopes: Option<ApprovalScopes>,
    pub supports_answer_progress: bool,
    pub managed_card: RefCell<Option<ManagedCard>>,
    /// A card can be visible before its receipt has bound the handle.
    pub presentation: RefCell<Option<Promise<()>>>,
    /// Final state for a receipt that arrives after cancellation or timeout.
    pub closed_card: RefCell<Option<Value>>,
    pub timer: RefCell<Option<Timer>>,
    pub abort_signal: Option<AbortSignal>,
    /// What an abort of the turn does with this request.
    pub abort_handler: RefCell<Option<Rc<dyn Fn()>>>,
}

/// `CoreQueueCardRef`: a visible "queued" card.
#[derive(Clone)]
pub struct QueueCard {
    pub message_id: String,
    pub handle: Option<ManagedCard>,
    /// Answer receipts keep their answers when the queued work is cancelled.
    pub on_cancelled: Option<Rc<dyn Fn()>>,
}

/// `CoreChoiceCardRef`: active and answered cards, so that a second tap is
/// refused before the App shows the first.
pub struct ChoiceCard {
    pub answer_active_turn: Option<AnswerActiveTurn>,
    pub message_id: String,
    pub handle: Option<ManagedCard>,
    pub original_card: Option<Value>,
    pub preserve_body: bool,
    /// `status === "resolved"`
    pub resolved: Cell<bool>,
    pub created_at: i64,
    pub selected_label: RefCell<Option<String>>,
}

/// `TranscribeMediaOptions`
#[derive(Clone, Default)]
pub struct TranscribeOptions {
    pub message_text: Option<String>,
    /// `audio`, `video` or `unknown`.
    pub media_kind: Option<&'static str>,
    pub state_dir: Option<String>,
    /// `(conversation id, attachment id)` of an authorised resource.
    pub reuse: Option<(String, String)>,
    pub abort_signal: Option<AbortSignal>,
    /// The caller answers a failure with its reason, so a status card names
    /// only the outcome.
    pub answers_failure: bool,
}

pub type TranscribeMedia = Rc<dyn Fn(String, TranscribeOptions) -> LocalFuture<'static, Res<String>>>;

/// `CoreServiceRuntime`. A clone shares all state with the original; the
/// plain fields can be replaced in the clone, which is what the App service,
/// a media message and an Agent Bus run do.
#[derive(Clone)]
pub struct ServiceRuntime {
    pub active_runs: SharedMap<Rc<ActiveRun>>,
    /// Concurrent commands keep a cancellation of their own.
    pub concurrent_runs: SharedMap<Vec<Rc<ActiveRun>>>,
    pub pending_approvals: SharedMap<Rc<PendingApproval>>,
    pub chat_queue: ChatQueue,
    pub pending_batches: SharedMap<Rc<PendingBatch>>,
    /// `(mode, expires at)` per chat.
    pub chat_mode_cache: SharedMap<(ChatMode, i64)>,
    /// By the id of the queued message.
    pub queue_cards: SharedMap<QueueCard>,
    pub choice_cards: SharedMap<Rc<ChoiceCard>>,
    /// Queued tasks that were cancelled from their card: they end silently.
    pub cancelled_queue_task_ids: Rc<RefCell<HashSet<String>>>,
    /// Set once the scheduler has started.
    pub scheduler: Rc<RefCell<Option<Rc<dyn Scheduler>>>>,
    /// Native cleanup (not card publication) of a goal pursuit per
    /// conversation, until it drains: `goalPursuitCompletions` of `commands.ts`.
    pub goal_pursuits: SharedMap<Promise<()>>,
    /// The last goal command per conversation: `goalCommandLocks`.
    pub goal_command_locks: SharedMap<Promise<()>>,
    /// Questions already shown, so that a repeated engine event shows none
    /// twice: `<conversation>:<request id>` to the presentation.
    pub question_receipts: SharedMap<Promise<()>>,

    pub queue_policy: QueuePolicy,
    pub bus: BusRuntime,
    pub transcribe_media: Option<TranscribeMedia>,
}

impl ServiceRuntime {
    pub fn new(transcribe_media: Option<TranscribeMedia>) -> Self {
        Self {
            active_runs: SharedMap::new(),
            concurrent_runs: SharedMap::new(),
            pending_approvals: SharedMap::new(),
            chat_queue: ChatQueue::new(),
            pending_batches: SharedMap::new(),
            chat_mode_cache: SharedMap::new(),
            queue_cards: SharedMap::new(),
            choice_cards: SharedMap::new(),
            cancelled_queue_task_ids: Rc::default(),
            scheduler: Rc::default(),
            goal_pursuits: SharedMap::new(),
            goal_command_locks: SharedMap::new(),
            question_receipts: SharedMap::new(),
            queue_policy: QueuePolicy::default(),
            bus: BusRuntime::default(),
            transcribe_media,
        }
    }

    pub fn scheduler(&self) -> Option<Rc<dyn Scheduler>> {
        self.scheduler.borrow().clone()
    }

    pub fn add_concurrent_run(&self, key: &str, run: Rc<ActiveRun>) {
        let mut runs = self.concurrent_runs.get(key).unwrap_or_default();
        if !runs.iter().any(|known| Rc::ptr_eq(known, &run)) {
            runs.push(run);
            self.concurrent_runs.set(key, runs);
        }
    }

    /// Removes the run, and the key with its last run.
    pub fn remove_concurrent_run(&self, key: &str, run: &Rc<ActiveRun>) {
        let Some(mut runs) = self.concurrent_runs.get(key) else { return };
        runs.retain(|known| !Rc::ptr_eq(known, run));
        if runs.is_empty() {
            self.concurrent_runs.delete(key);
        } else {
            self.concurrent_runs.set(key, runs);
        }
    }
}
