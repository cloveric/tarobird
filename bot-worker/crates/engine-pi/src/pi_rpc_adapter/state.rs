//! What the adapter keeps for a process and for a turn.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use tb_engine_api::{AppPlatformTools, EngineStreamEvent, EventSink, Locale, UserMessageInput};
use tb_engine_kit::engine_children::EngineChildren;
use tb_js::json::ValueExt;
use tb_js::promise::Chain;
use tb_js::time::now_ms;
use tb_js::timer::Timer;
use tb_js::{AbortController, AbortSignal, Deferred, Promise, Res, Value, hash, spawn};

use super::locale_or_en;
use crate::pi_bridge_host::{PiBridgeConnection, PiBridgeEndpoint};
use crate::pi_native_types::{PiEditorText, PiExtensionError, PiQueue, PiUiState};
use crate::pi_rpc_client::PiRpcClient;
use crate::pi_rpc_protocol::{PiExtensionUiRequest, PiModelRef, to_pi_model_ref};
use crate::pi_turn_mapper::PiTurnMapper;

/// A small map that keeps the order of insertion.
pub(super) struct Registry<V>(RefCell<Vec<(String, V)>>);

impl<V> Default for Registry<V> {
    fn default() -> Self {
        Self(RefCell::new(Vec::new()))
    }
}

impl<V: Clone> Registry<V> {
    pub fn get(&self, key: &str) -> Option<V> {
        self.0.borrow().iter().find(|(known, _)| known == key).map(|(_, value)| value.clone())
    }

    pub fn set(&self, key: &str, value: V) {
        let mut entries = self.0.borrow_mut();
        match entries.iter_mut().find(|(known, _)| known == key) {
            Some((_, current)) => *current = value,
            None => entries.push((key.to_owned(), value)),
        }
    }

    pub fn remove(&self, key: &str) -> Option<V> {
        let mut entries = self.0.borrow_mut();
        let index = entries.iter().position(|(known, _)| known == key)?;
        Some(entries.remove(index).1)
    }

    pub fn values(&self) -> Vec<V> {
        self.0.borrow().iter().map(|(_, value)| value.clone()).collect()
    }

    pub fn take(&self) -> Vec<V> {
        self.0.take().into_iter().map(|(_, value)| value).collect()
    }

    pub fn keys(&self) -> Vec<String> {
        self.0.borrow().iter().map(|(key, _)| key.clone()).collect()
    }

    pub fn len(&self) -> usize {
        self.0.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }
}

/// `PiSessionState`: what `get_state` answers.
#[derive(Clone, Debug, Default)]
pub(super) struct PiState {
    pub session_id: String,
    pub session_name: Option<String>,
    pub session_file: Option<String>,
    pub model: Option<Value>,
    pub thinking_level: Option<String>,
    pub is_streaming: bool,
    pub is_compacting: bool,
    pub steering_mode: String,
    pub follow_up_mode: String,
    pub auto_compaction_enabled: bool,
    pub pending_message_count: f64,
}

impl PiState {
    pub fn read(data: &Value) -> Self {
        let text = |key: &str| data.str_prop(key).filter(|text| !text.is_empty()).map(str::to_owned);
        let flag = |key: &str| data.bool_prop(key) == Some(true);
        Self {
            session_id: text("sessionId").unwrap_or_default(),
            session_name: text("sessionName"),
            session_file: text("sessionFile"),
            model: data.prop("model").filter(|model| !model.is_null()).cloned(),
            thinking_level: text("thinkingLevel"),
            is_streaming: flag("isStreaming"),
            is_compacting: flag("isCompacting"),
            steering_mode: text("steeringMode").unwrap_or_default(),
            follow_up_mode: text("followUpMode").unwrap_or_default(),
            auto_compaction_enabled: flag("autoCompactionEnabled"),
            pending_message_count: data.f64_prop("pendingMessageCount").unwrap_or(0.0),
        }
    }

    pub fn model_ref(&self) -> Option<PiModelRef> {
        to_pi_model_ref(self.model.as_ref())
    }

    pub fn accepts_images(&self) -> bool {
        let input = self.model.as_ref().and_then(|model| model.arr_prop("input"));
        input.is_some_and(|input| input.iter().any(|kind| kind == "image"))
    }
}

pub(super) struct Worker {
    session_id: RefCell<String>,
    generation: Cell<u64>,
    /// Random identity of this process and session generation, for live handles.
    token: RefCell<String>,
    editor_revision: Cell<u64>,
    /// Model and thinking changes to this process run one at a time, whoever asks.
    pub settings_queue: Chain,
    /// Set when a model or thinking write got no confirmed answer. Never cleared for this process.
    pub settings_uncertain: Cell<bool>,
    pub cwd: String,
    pub client: PiRpcClient,
    pub children: EngineChildren,
    pub endpoint: Option<PiBridgeEndpoint>,
    pub bridge: RefCell<Option<PiBridgeConnection>>,
    pub state: RefCell<PiState>,
    pub queue: RefCell<PiQueue>,
    /// `None` until a turn has told the bridge. The extension itself starts gated.
    pub gate: Cell<Option<bool>>,
    /// Whether Pi loaded this project's own files; `None` when the bridge could not say.
    pub trusted: Cell<Option<bool>>,
    turn: RefCell<Option<Rc<Turn>>>,
    /// A native control that needs the session idle is running.
    pub exclusive: Cell<Option<&'static str>>,
    pub dialogs: Registry<()>,
    /// Tool-name prefix of the Host's search server when it is registered in this process.
    pub managed_search_prefix: RefCell<Option<String>>,
    pub ui: RefCell<PiUiState>,
    /// Extension notices that arrived while no turn was running.
    pub backlog: RefCell<VecDeque<String>>,
    pub extension_errors: RefCell<VecDeque<PiExtensionError>>,
    /// When the last turn ended (or the process started); with `touched_by`, says what keeps an idle worker fresh.
    pub last_turn_at: Cell<i64>,
    /// The last call outside a turn that refreshed `last_used_at` (a history read, a native control).
    pub touched_by: Cell<Option<&'static str>>,
    pub last_used_at: Cell<i64>,
    pub closed: Cell<bool>,
    /// Why this expired idle worker was last kept, so a reason is logged once and again only when it changes.
    pub sweep_reason: RefCell<Option<String>>,
}

impl Worker {
    pub fn new(
        session_id: &str,
        cwd: String,
        client: PiRpcClient,
        endpoint: Option<PiBridgeEndpoint>,
        bridge: Option<PiBridgeConnection>,
        state: PiState,
    ) -> Self {
        Self {
            session_id: RefCell::new(session_id.to_owned()),
            generation: Cell::new(1),
            token: RefCell::new(hash::uuid()),
            editor_revision: Cell::new(0),
            settings_queue: Chain::new(),
            settings_uncertain: Cell::new(false),
            cwd,
            children: EngineChildren::new(client.pid()),
            client,
            endpoint,
            bridge: RefCell::new(bridge),
            state: RefCell::new(state),
            queue: RefCell::default(),
            gate: Cell::new(None),
            trusted: Cell::new(None),
            turn: RefCell::new(None),
            exclusive: Cell::new(None),
            dialogs: Registry::default(),
            managed_search_prefix: RefCell::default(),
            ui: RefCell::default(),
            backlog: RefCell::default(),
            extension_errors: RefCell::default(),
            last_turn_at: Cell::new(now_ms()),
            touched_by: Cell::new(None),
            last_used_at: Cell::new(now_ms()),
            closed: Cell::new(false),
            sweep_reason: RefCell::default(),
        }
    }

    pub fn session_id(&self) -> String {
        self.session_id.borrow().clone()
    }

    pub fn serves(&self, session_id: &str) -> bool {
        *self.session_id.borrow() == session_id
    }

    pub fn generation(&self) -> u64 {
        self.generation.get()
    }

    pub fn token(&self) -> String {
        self.token.borrow().clone()
    }

    pub fn has_token(&self, token: &str) -> bool {
        *self.token.borrow() == token
    }

    /// The process moves to another session.
    pub fn move_to(&self, session_id: &str) {
        *self.session_id.borrow_mut() = session_id.to_owned();
        self.generation.set(self.generation.get() + 1);
        *self.token.borrow_mut() = hash::uuid();
        *self.queue.borrow_mut() = PiQueue::default();
    }

    pub fn is_live(&self) -> bool {
        !self.closed.get() && self.client.is_alive()
    }

    pub fn turn(&self) -> Option<Rc<Turn>> {
        self.turn.borrow().clone()
    }

    pub fn set_turn(&self, turn: Option<Rc<Turn>>) {
        let previous = self.turn.replace(turn);
        drop(previous);
    }

    pub fn has_turn(&self, turn: &Rc<Turn>) -> bool {
        self.turn.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, turn))
    }

    /// The bridge, while it is connected.
    pub fn open_bridge(&self) -> Option<PiBridgeConnection> {
        self.bridge.borrow().clone().filter(PiBridgeConnection::is_open)
    }

    /// A call outside a turn uses this worker.
    pub fn touch(&self, by: &'static str) {
        if self.turn.borrow().is_none() {
            self.touched_by.set(Some(by));
        }
    }

    /// Text for the composer, kept for `get_state`.
    pub fn propose_editor_text(&self, text: &str) {
        self.editor_revision.set(self.editor_revision.get() + 1);
        self.ui.borrow_mut().editor_text = Some(PiEditorText { text: text.to_owned(), revision: self.editor_revision.get() });
    }

    pub fn add_dialog(&self, request: &PiExtensionUiRequest) {
        self.dialogs.set(&request.id, ());
    }
}

/// A process that is starting, by the session it is started for.
pub(super) struct Startup {
    pub controller: AbortController,
    pub client: RefCell<Option<PiRpcClient>>,
    pub work: Deferred<Rc<Worker>>,
}

/// The stream events of one turn, handed to the receiver one after another.
pub(super) struct EventQueue {
    sink: Option<EventSink>,
    waiting: RefCell<VecDeque<EngineStreamEvent>>,
    pushed: Cell<u64>,
    handled: Cell<u64>,
    running: Cell<bool>,
    marks: RefCell<Vec<(u64, Deferred<()>)>>,
}

impl EventQueue {
    fn new(sink: Option<EventSink>) -> Self {
        Self { sink, waiting: RefCell::default(), pushed: Cell::new(0), handled: Cell::new(0), running: Cell::new(false), marks: RefCell::default() }
    }

    pub fn push(self: &Rc<Self>, event: EngineStreamEvent) {
        let Some(sink) = &self.sink else { return };
        self.pushed.set(self.pushed.get() + 1);
        self.waiting.borrow_mut().push_back(event);
        if self.running.replace(true) {
            return;
        }
        let (queue, sink) = (self.clone(), sink.clone());
        spawn(async move {
            // As a promise callback in the original: after the caller's own step.
            tb_js::next_turn().await;
            loop {
                let Some(event) = queue.waiting.borrow_mut().pop_front() else { break };
                let _ = sink(event).await;
                queue.handled.set(queue.handled.get() + 1);
                queue.settle_marks();
            }
            queue.running.set(false);
        });
    }

    fn settle_marks(&self) {
        if self.marks.borrow().is_empty() {
            return;
        }
        let handled = self.handled.get();
        let (reached, open): (Vec<_>, Vec<_>) = self.marks.take().into_iter().partition(|(position, _)| *position <= handled);
        *self.marks.borrow_mut() = open;
        for (_, mark) in reached {
            mark.resolve(());
        }
    }

    /// Resolves when everything pushed so far has been handled.
    pub fn handled(&self) -> Promise<()> {
        if self.handled.get() == self.pushed.get() {
            return Promise::resolved(());
        }
        let mark = Deferred::new();
        self.marks.borrow_mut().push((self.pushed.get(), mark.clone()));
        mark.promise()
    }
}

/// How Pi answered a prompt; `None` when it failed.
pub(super) type PromptOutcome = Option<String>;

pub(super) struct Turn {
    /// The process serving this turn. It changes when the turn restarts Pi (project trust).
    worker: RefCell<Rc<Worker>>,
    pub input: UserMessageInput,
    pub mapper: RefCell<PiTurnMapper>,
    /// Aborts approvals, dialogs and App tool calls that belong to this turn.
    pub scope: AbortController,
    /// Resolves when the native run settled (or there was none to wait for).
    pub done: Deferred<()>,
    /// Resolves when a stop or timeout was requested, so every wait in the turn can be raced against it.
    pub stopped: Deferred<()>,
    /// The prompt command in flight, if any. Pi answers it only after extension and input preflight.
    pub prompt_outcome: RefCell<Option<Promise<PromptOutcome>>>,
    /// Pi answered that prompt, taken in stream order: an agent_settled before it ended a run this turn did not start.
    pub prompt_answered: Cell<bool>,
    pub instructions: RefCell<Option<String>>,
    pub app_tools: RefCell<Option<AppPlatformTools>>,
    /// An extension or Pi itself showed something.
    pub noticed: Cell<bool>,
    pub extension_errors: Cell<usize>,
    pub events: Rc<EventQueue>,
    /// Open human waits; the inactivity timer does not run while the owner is deciding.
    human_waits: Cell<usize>,
    /// Input this turn accepted while its run was going (live commands, `!`, steers). The turn ends
    /// only after each has been answered, so a reply joins this turn and nothing outlives it unseen.
    pub live_work: RefCell<Vec<Promise<()>>>,
    /// Live commands and `!` run one after another, like input typed into Pi's own editor.
    pub live_chain: Chain,
    pub live_queued: Cell<usize>,
    /// The run's last reply needed no tools, so Pi is finishing: a steer arriving now is parked and
    /// then delivered into the next, unrelated run (observed on Pi 1.5.2, opus-probe o03).
    pub wrapping_up: Cell<bool>,
    /// Pi may still consume steers after its last reply, during automatic compaction before agent_settled.
    pub auto_compacting: Cell<bool>,
    /// Additions taken back from Pi's queue in this turn; the final answer says how many, never what.
    pub handed_back: Cell<usize>,
    /// Pi could not confirm its queue at the end of this turn and the process was ended.
    pub queue_unconfirmed: Cell<bool>,
    pub stop_requested: Cell<bool>,
    pub stopping: RefCell<Option<Promise<()>>>,
    pub timed_out: RefCell<Option<String>>,
    /// When something last happened; one timer measures from here instead of a new one for every event.
    pub active_at: Cell<tokio::time::Instant>,
    pub inactivity_timer: RefCell<Option<Timer>>,
    pub turn_timer: RefCell<Option<Timer>>,
    pub stop_listener: RefCell<Option<tb_js::abort::ListenerGuard>>,
}

impl Turn {
    pub fn new(worker: &Rc<Worker>, mut input: UserMessageInput) -> Self {
        let sink = input.on_engine_event.take();
        Self {
            worker: RefCell::new(worker.clone()),
            mapper: RefCell::new(PiTurnMapper::new(&worker.session_id())),
            scope: AbortController::new(),
            done: Deferred::new(),
            stopped: Deferred::new(),
            prompt_outcome: RefCell::default(),
            prompt_answered: Cell::new(false),
            instructions: RefCell::default(),
            app_tools: RefCell::default(),
            noticed: Cell::new(false),
            extension_errors: Cell::new(0),
            events: Rc::new(EventQueue::new(sink)),
            human_waits: Cell::new(0),
            live_work: RefCell::default(),
            live_chain: Chain::new(),
            live_queued: Cell::new(0),
            wrapping_up: Cell::new(false),
            auto_compacting: Cell::new(false),
            handed_back: Cell::new(0),
            queue_unconfirmed: Cell::new(false),
            stop_requested: Cell::new(false),
            stopping: RefCell::default(),
            timed_out: RefCell::default(),
            active_at: Cell::new(tokio::time::Instant::now()),
            inactivity_timer: RefCell::default(),
            turn_timer: RefCell::default(),
            stop_listener: RefCell::default(),
            input,
        }
    }

    pub fn worker(&self) -> Rc<Worker> {
        self.worker.borrow().clone()
    }

    pub fn move_to(&self, worker: &Rc<Worker>) {
        let previous = self.worker.replace(worker.clone());
        drop(previous);
    }

    pub fn locale(&self) -> Locale {
        locale_or_en(self.input.locale)
    }

    pub fn signal(&self) -> AbortSignal {
        self.scope.signal()
    }

    /// A native run has begun and has not settled.
    pub fn run_going(&self) -> bool {
        let mapper = self.mapper.borrow();
        mapper.run_started && mapper.settled.is_none()
    }

    pub fn run_settled(&self) -> bool {
        self.mapper.borrow().settled.is_some()
    }

    pub fn emit(&self, event: EngineStreamEvent) -> Promise<()> {
        self.events.push(event);
        self.events.handled()
    }

    pub fn waits_for_owner(&self) -> bool {
        self.human_waits.get() > 0
    }

    pub fn begin_wait(&self) {
        self.human_waits.set(self.human_waits.get() + 1);
    }

    pub fn end_wait(&self) {
        self.human_waits.set(self.human_waits.get().saturating_sub(1));
    }

    /// Await `work`, but give up as soon as the turn is stopped. The work itself is not cancelled by this.
    pub async fn unless_stopped<T: 'static>(&self, work: impl Future<Output = Res<T>> + 'static) -> Res<T> {
        let work = super::detached(work);
        tokio::select! {
            biased;
            result = work => result,
            _ = self.stopped.promise() => Err(super::abort_error()),
        }
    }
}
