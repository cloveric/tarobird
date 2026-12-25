//! `src/gateway/channel.ts`: the App conversations of this Bot. Turns Hub
//! frames into engine turns and cards into Hub messages.
mod cards;
mod http;
mod receive;
mod scope;
mod send;
mod workbench;

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use indexmap::IndexMap;
use tb_core_api::{BoundConversation, Card, CardActionEvent, CoreChannel, FetchedMessage, InactiveQuestion, MessageId, SendInput, SendOptions, SharedMap};
use tb_engine_kit::turn_cancellation::app_user_stop_reason;
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, bail, hash, json, obj, spawn};
use tb_media::message_normalizer::{ChatMode, IncomingMessage};
use tb_protocol::bot_messages::delivery_turn_outcome_schema;
use tb_protocol::forwarding::message_attachment_ids;
use tb_protocol::index::{blocks_text, conversation_schema, message_schema};
use tb_protocol::run::{RUN_CAPABILITY, RUN_SCOPES_CAPABILITY};
use tb_runtime::cron_scheduler::CronExecutor;
use tb_state::pinned_folder::{group_workspace_unavailable_error, pinned_folder_problem};

use crate::receipts::Receipts;
use crate::run_writer::RunWriter;
use crate::transport::{GatewayCallMeta, GatewayTransport};

pub use http::{ARTIFACT_UPLOAD_ERROR, artifact_upload_error};
pub use receive::NativeTurnAdmission;
use scope::TURN;
pub use scope::TurnScope;
pub use send::{ArtifactBatch, GatewayArtifact, WidgetPublication};
pub use workbench::PluginTarget;

const MAX_ACTIVE_GROUP_TASK_TURNS: usize = 2;
const MESSAGE_CACHE_BYTES: usize = 8 * 1024 * 1024;
const MESSAGE_CACHE_ENTRY_BYTES: usize = 1024 * 1024;
const MESSAGE_CACHE_ENTRIES: usize = 128;

pub type Hook = Rc<dyn Fn()>;
pub type AsyncHook = Rc<dyn Fn() -> LocalFuture<'static, Res>>;

/// What the service adds to the channel after both exist.
#[derive(Default)]
pub struct Hooks {
    pub on_message: RefCell<Option<Rc<dyn Fn(IncomingMessage) -> LocalFuture<'static, Res>>>>,
    pub on_card_action: RefCell<Option<Rc<dyn Fn(CardActionEvent) -> LocalFuture<'static, Res>>>>,
    pub on_error: RefCell<Option<Rc<dyn Fn(&JsError)>>>,
    pub on_call: RefCell<Option<Rc<dyn Fn(String, Value, GatewayCallMeta) -> LocalFuture<'static, Res<Value>>>>>,
    pub prepare_conversation: RefCell<Option<Rc<dyn Fn(String) -> LocalFuture<'static, Res<Option<BoundConversation>>>>>>,
    pub can_steer_conversation: RefCell<Option<Rc<dyn Fn(String) -> LocalFuture<'static, Res<bool>>>>>,
    /// A replayed Agent Bus input can carry a stop issued while it was running.
    pub on_agent_bus_stop_requested: RefCell<Option<Rc<dyn Fn(&str)>>>,
    /// Runs one scheduled job in its conversation.
    pub run_cron: RefCell<Option<CronExecutor>>,
    pub before_disconnect: RefCell<Option<AsyncHook>>,
    /// Drain service-owned work after pending transport requests are cancelled.
    pub after_disconnect: RefCell<Option<AsyncHook>>,
    /// Stops pulling new queued prompts while waiting for an idle restart or drain.
    pub pause_queue_admission: RefCell<Option<Hook>>,
    /// Resumes pulling queued prompts if a drain is cancelled with no restart pending.
    pub resume_queue_admission: RefCell<Option<Hook>>,
    /// True when the worker is retiring/draining and must defer unstarted inputs for replay.
    pub should_defer_new_input: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    /// A successful durable receipt can outlive its final run-card publication.
    pub on_recovered_delivery: RefCell<Option<AsyncHook>>,
    /// Graceful restart must not retire the worker while a title owns a native reader.
    pub has_title_reader: RefCell<Option<Rc<dyn Fn() -> bool>>>,
}

/// The hook, cloned so that no borrow is held while it runs.
pub(crate) fn hook<T: ?Sized>(slot: &RefCell<Option<Rc<T>>>) -> Option<Rc<T>> {
    slot.borrow().clone()
}

/// A Teamwork input of this worker that can be stopped by itself.
pub struct TeamworkTurn {
    pub conversation_id: String,
    pub controller: AbortController,
    pub engine_entered: Cell<bool>,
}

struct GroupTask {
    conversation_id: String,
    controller: AbortController,
}

/// Running work that `disconnect` waits for.
#[derive(Clone, Default)]
struct Tasks(Rc<RefCell<(u64, IndexMap<u64, Promise<()>>)>>);

impl Tasks {
    fn add(&self, task: Promise<()>) {
        let id = {
            let mut state = self.0.borrow_mut();
            state.0 += 1;
            let id = state.0;
            state.1.insert(id, task.clone());
            id
        };
        let tasks = self.0.clone();
        spawn(async move {
            let _ = task.await;
            tasks.borrow_mut().1.shift_remove(&id);
        });
    }

    fn is_empty(&self) -> bool {
        self.0.borrow().1.is_empty()
    }

    fn all(&self) -> Vec<Promise<()>> {
        self.0.borrow().1.values().cloned().collect()
    }
}

#[derive(Default)]
struct MessageCache {
    /// Oldest use first.
    entries: IndexMap<String, (Rc<Value>, usize)>,
    bytes: usize,
}

impl MessageCache {
    fn forget(&mut self, id: &str) {
        if let Some((_, bytes)) = self.entries.shift_remove(id) {
            self.bytes -= bytes;
        }
    }

    fn remember(&mut self, message: Rc<Value>) {
        let id = message.str_prop("id").unwrap_or("").to_owned();
        self.forget(&id);
        let bytes = json::stringify(&*message).len();
        // Keep recent stream updates fast, but never retain an unbounded transcript
        // in a long-running worker. Oversized messages remain available from Hub.
        if bytes > MESSAGE_CACHE_ENTRY_BYTES {
            return;
        }
        self.entries.insert(id, (message, bytes));
        self.bytes += bytes;
        while self.entries.len() > MESSAGE_CACHE_ENTRIES || self.bytes > MESSAGE_CACHE_BYTES {
            let Some(oldest) = self.entries.keys().next().cloned() else { break };
            self.forget(&oldest);
        }
    }

    fn get(&mut self, id: &str) -> Option<Rc<Value>> {
        let entry = self.entries.shift_remove(id)?;
        let message = entry.0.clone();
        self.entries.insert(id.to_owned(), entry);
        Some(message)
    }
}

struct Inner {
    transport: GatewayTransport,
    hooks: Hooks,
    messages: RefCell<MessageCache>,
    conversations: SharedMap<Rc<Value>>,
    processing: RefCell<HashSet<String>>,
    /// Conversation of each input this worker is running, by message id.
    processing_conversations: SharedMap<String>,
    processing_agent_bus: SharedMap<String>,
    admissions: SharedMap<Promise<()>>,
    group_task_turns: SharedMap<Rc<GroupTask>>,
    active_group_tasks: Cell<usize>,
    group_task_waiters: RefCell<VecDeque<Deferred<bool>>>,
    pending_turn_startups: SharedMap<Promise<()>>,
    receipts: Receipts,
    run_writer: RefCell<RunWriter>,
    scoped_run_writer: RefCell<RunWriter>,
    updates: SharedMap<Promise<()>>,
    segment_card_seq: Cell<u64>,
    tasks: Tasks,
    disconnecting: Cell<bool>,
    teamwork_turns: SharedMap<Rc<TeamworkTurn>>,
    /// `(conversation id, engine conversation key)` by message id.
    teamwork_sessions: SharedMap<(String, String)>,
    client: reqwest::Client,
}

#[derive(Clone)]
pub struct GatewayChannel(Rc<Inner>);

pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", hash::uuid().replace('-', ""))
}

fn blocks(message: &Value) -> &[Value] {
    message.arr_prop("blocks").map_or(&[], Vec::as_slice)
}

fn is_type(value: &Value, name: &str) -> bool {
    value.str_prop("type") == Some(name)
}

/// `map.delete(key)` if the entry is still this promise.
fn delete_same(map: &SharedMap<Promise<()>>, key: &str, value: &Promise<()>) {
    if map.get(key).is_some_and(|current| current.same(value)) {
        map.delete(key);
    }
}

fn run_writer(transport: &GatewayTransport, method: &'static str) -> RunWriter {
    let transport = transport.clone();
    RunWriter::new(move |input| {
        let transport = transport.clone();
        Box::pin(async move { transport.request(method, input).await.map(drop) })
    })
}

/// The client for the Hub's files, with the limits of Node's `fetch`: a Hub
/// that hangs must not hold a reply forever, nor an old connection be used
/// again. The Hub is on this computer, so no proxy settings apply.
pub(crate) fn hub_client() -> Res<reqwest::Client> {
    tb_engine_kit::http::local_client()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(300))
        .pool_idle_timeout(Duration::from_secs(4))
        .build()
        .map_err(|error| JsError::new(error.to_string()))
}

impl GatewayChannel {
    pub fn new(transport: GatewayTransport) -> Res<Self> {
        let client = hub_client()?;
        let channel = Self(Rc::new(Inner {
            hooks: Hooks::default(),
            messages: RefCell::default(),
            conversations: SharedMap::new(),
            processing: RefCell::default(),
            processing_conversations: SharedMap::new(),
            processing_agent_bus: SharedMap::new(),
            admissions: SharedMap::new(),
            group_task_turns: SharedMap::new(),
            active_group_tasks: Cell::new(0),
            group_task_waiters: RefCell::default(),
            pending_turn_startups: SharedMap::new(),
            receipts: Receipts::new(&transport.options().state_dir),
            run_writer: RefCell::new(run_writer(&transport, "run.write")),
            scoped_run_writer: RefCell::new(run_writer(&transport, "run.scope.write")),
            updates: SharedMap::new(),
            segment_card_seq: Cell::new(0),
            tasks: Tasks::default(),
            disconnecting: Cell::new(false),
            teamwork_turns: SharedMap::new(),
            teamwork_sessions: SharedMap::new(),
            client,
            transport,
        }));
        channel.listen();
        Ok(channel)
    }

    pub fn transport(&self) -> &GatewayTransport {
        &self.0.transport
    }

    pub fn hooks(&self) -> &Hooks {
        &self.0.hooks
    }

    fn run_writer(&self) -> RunWriter {
        self.0.run_writer.borrow().clone()
    }

    fn scoped_run_writer(&self) -> RunWriter {
        self.0.scoped_run_writer.borrow().clone()
    }

    /// `events.emit("error")`
    fn report_error(&self, error: &JsError) {
        if let Some(on_error) = hook(&self.0.hooks.on_error) {
            on_error(error);
        }
    }

    pub async fn connect(&self) -> Res {
        self.0.disconnecting.set(false);
        self.0.transport.connect().await
    }

    pub async fn disconnect(&self) -> Res {
        self.0.disconnecting.set(true);
        for turn in self.0.group_task_turns.values() {
            turn.controller.abort();
        }
        if let Some(before) = hook(&self.0.hooks.before_disconnect) {
            before().await?;
        }
        // Both writers register their pending durable batches before transport stop.
        let (journal, scoped) = (self.run_writer().stop(), self.scoped_run_writer().stop());
        self.0.transport.disconnect().await?;
        for work in [journal, scoped].into_iter().chain(self.0.tasks.all()) {
            let _ = work.await;
        }
        if let Some(after) = hook(&self.0.hooks.after_disconnect) {
            after().await?;
        }
        self.0.messages.take();
        self.0.conversations.clear();
        self.0.run_writer.replace(run_writer(&self.0.transport, "run.write"));
        self.0.scoped_run_writer.replace(run_writer(&self.0.transport, "run.scope.write"));
        Ok(())
    }

    /// Stops pulling queued prompts, see `Hooks::pause_queue_admission`.
    pub fn pause_queue_admission(&self) {
        if let Some(pause) = hook(&self.0.hooks.pause_queue_admission) {
            pause();
        }
    }

    pub fn resume_queue_admission(&self) {
        if let Some(resume) = hook(&self.0.hooks.resume_queue_admission) {
            resume();
        }
    }

    pub fn is_busy(&self) -> bool {
        !self.0.processing.borrow().is_empty()
            || !self.0.tasks.is_empty()
            || !self.0.updates.is_empty()
            || self.run_writer().is_busy()
            || self.scoped_run_writer().is_busy()
            || self.0.transport.is_busy()
            || hook(&self.0.hooks.has_title_reader).is_some_and(|reading| reading())
    }

    // --- conversations and messages ---

    async fn fetch_conversation(&self, id: &str) -> Res<Rc<Value>> {
        let found = self.0.transport.request("conversation", obj! { "conversationId": id }).await?;
        Ok(Rc::new(conversation_schema().parse(&found)?))
    }

    fn remember_conversation(&self, conversation: &Rc<Value>) {
        self.0.conversations.set(conversation.str_prop("id").unwrap_or(""), conversation.clone());
    }

    fn remember_message(&self, message: Rc<Value>) {
        self.0.messages.borrow_mut().remember(message);
    }

    async fn message(&self, id: &str) -> Res<Rc<Value>> {
        let cached = self.0.messages.borrow_mut().get(id);
        if let Some(message) = cached {
            return Ok(message);
        }
        let found = self.0.transport.request("fetch", obj! { "messageId": id }).await?;
        Ok(Rc::new(message_schema().parse(&found)?))
    }

    async fn publish(&self, params: Value) -> Res<Rc<Value>> {
        let published = self.0.transport.request("publish", params).await?;
        Ok(Rc::new(message_schema().parse(&published)?))
    }

    /// Side chats, scheduled runs and recovery also start here, so a replaced link stops them too.
    async fn pinned_main_folder(conversation: &Value, folder: Option<&str>) -> Res<Option<String>> {
        if let Some(folder) = folder.filter(|folder| !folder.is_empty() && conversation.prop("extraWorkspacePaths").is_some())
            && let Some(problem) = pinned_folder_problem(folder).await
        {
            return Err(group_workspace_unavailable_error(Some(problem), Some(folder)));
        }
        Ok(folder.map(str::to_owned))
    }

    /// Runs updates of one message strictly in order, whatever became of the
    /// earlier ones.
    fn after_updates(&self, message_id: &str, work: impl Future<Output = Res> + 'static) -> Promise<()> {
        let previous = self.0.updates.get(message_id);
        let work = Promise::start(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            work.await
        });
        self.0.updates.set(message_id, work.clone());
        let (updates, id, running) = (self.0.updates.clone(), message_id.to_owned(), work.clone());
        spawn(async move {
            let _ = running.clone().await;
            delete_same(&updates, &id, &running);
        });
        work
    }

    // --- the running turn ---

    /// Work outside a message, such as a scheduled run, in a conversation.
    pub async fn in_conversation<T>(&self, conversation_id: &str, operation: impl Future<Output = T>) -> T {
        TURN.scope(TurnScope { conversation_id: conversation_id.to_owned(), ..Default::default() }, operation).await
    }

    /// Everything about the running turn.
    pub fn current_turn(&self) -> Option<Rc<TurnScope>> {
        TurnScope::current()
    }

    pub fn current_conversation_id(&self) -> Option<String> {
        Some(TurnScope::current()?.conversation_id.clone())
    }

    pub fn current_message_id(&self) -> Option<String> {
        TurnScope::current()?.message_id.clone()
    }

    pub fn has_recorded_turn_outcome(&self) -> bool {
        TurnScope::current().is_some_and(|turn| turn.turn_outcome.borrow().is_some())
    }

    pub fn is_conversation_processing(&self, conversation_id: &str) -> bool {
        self.0.processing_conversations.values().iter().any(|known| known == conversation_id)
    }

    pub fn is_input_processing(&self, conversation_id: &str, message_id: &str) -> bool {
        self.0.processing_conversations.get(message_id).is_some_and(|known| known == conversation_id)
    }

    pub fn is_input_queued(&self, conversation_id: &str, message_id: &str) -> bool {
        self.is_input_processing(conversation_id, message_id) && self.0.pending_turn_startups.has(message_id)
    }

    pub fn is_processing_agent_bus(&self, run_id: &str, message_id: &str) -> bool {
        self.0.processing_agent_bus.get(message_id).is_some_and(|known| known == run_id)
    }

    pub fn teamwork_turn(&self, conversation_id: &str, message_id: &str) -> Option<Rc<TeamworkTurn>> {
        self.0.teamwork_turns.get(message_id).filter(|turn| turn.conversation_id == conversation_id)
    }

    pub fn teamwork_engine_session(&self, conversation_id: &str, message_id: &str) -> Option<String> {
        self.0.teamwork_sessions.get(message_id).filter(|(conversation, _)| conversation == conversation_id).map(|(_, key)| key)
    }

    pub fn record_teamwork_engine_entry(&self, conversation_key: &str) -> Res {
        let Some(id) = self.current_message_id() else { return Ok(()) };
        let Some(turn) = self.0.teamwork_turns.get(&id) else { return Ok(()) };
        turn.controller.signal().throw_if_aborted()?;
        turn.engine_entered.set(true);
        let sessions = &self.0.teamwork_sessions;
        sessions.set(&id, (turn.conversation_id.clone(), conversation_key.to_owned()));
        if sessions.len() > 1024
            && let Some(oldest) = sessions.first_key()
        {
            sessions.delete(&oldest);
        }
        Ok(())
    }

    /// Read-only: an input for this conversation was received but its Core turn
    /// has not been admitted to the Core queue yet.
    pub fn has_pending_admission(&self, conversation_id: &str) -> bool {
        self.0.admissions.has(conversation_id)
    }

    pub fn has_pending_turn_startups(&self) -> bool {
        !self.0.pending_turn_startups.is_empty()
    }

    pub async fn wait_for_pending_turn_startups(&self, meta: Option<&GatewayCallMeta>) -> Res {
        let timeout = || JsError::new("gateway_call_timeout");
        let signal = meta.and_then(|meta| meta.signal.clone());
        let deadline_at = meta.and_then(|meta| meta.deadline_at);
        loop {
            if let Some(signal) = signal.as_ref().filter(|signal| signal.is_aborted()) {
                return Err(signal.reason().unwrap_or_else(timeout));
            }
            if deadline_at.is_some_and(|deadline| tb_js::time::now_ms() >= deadline) {
                return Err(timeout());
            }
            let pending = self.0.pending_turn_startups.values();
            if pending.is_empty() {
                return Ok(());
            }
            let aborted = async {
                match &signal {
                    Some(signal) => signal.cancelled().await,
                    None => std::future::pending().await,
                }
            };
            let expired = async {
                match deadline_at {
                    Some(deadline) => tokio::time::sleep(Duration::from_millis((deadline - tb_js::time::now_ms()).max(0) as u64)).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                done = futures_util::future::try_join_all(pending) => { done?; }
                reason = aborted => return Err(reason),
                () = expired => return Err(timeout()),
            }
        }
    }

    /// A slot for a task turn, freed when the guard is dropped.
    async fn reserve_group_task_slot(&self, signal: &AbortSignal) -> Option<GroupTaskSlot> {
        if signal.is_aborted() {
            return None;
        }
        if self.0.active_group_tasks.get() < MAX_ACTIVE_GROUP_TASK_TURNS {
            self.0.active_group_tasks.set(self.0.active_group_tasks.get() + 1);
        } else {
            let waiter = Deferred::<bool>::new();
            self.0.group_task_waiters.borrow_mut().push_back(waiter.clone());
            let cancelled = waiter.clone();
            let _listener = signal.on_abort(move |_| {
                cancelled.resolve(false);
            });
            if !waiter.promise().await.unwrap_or(false) {
                return None;
            }
        }
        Some(GroupTaskSlot(self.0.clone()))
    }
}

struct GroupTaskSlot(Rc<Inner>);

impl Drop for GroupTaskSlot {
    fn drop(&mut self) {
        // Transfer the reservation directly to the next waiting turn so a new
        // arrival cannot jump the queue while that turn's promise resumes.
        loop {
            let next = self.0.group_task_waiters.borrow_mut().pop_front();
            match next {
                // A cancelled waiter no longer takes the slot.
                Some(next) if next.is_settled() => {}
                Some(next) => {
                    next.resolve(true);
                    return;
                }
                None => break,
            }
        }
        self.0.active_group_tasks.set(self.0.active_group_tasks.get() - 1);
    }
}

#[async_trait(?Send)]
impl CoreChannel for GatewayChannel {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<MessageId> {
        self.send_message(to, input, options).await
    }

    async fn update_card(&self, message_id: &str, card: Card, run_plan_refresh: bool) -> Res {
        self.publish_card_update(message_id, card, run_plan_refresh).await
    }

    async fn recall_message(&self, id: &str) -> Res {
        let message = self.message(id).await?;
        let version = |message: &Value| message.i64_prop("version").unwrap_or(0) + 1;
        let tombstone = |message: &Value| {
            obj! {
                "id": id, "conversationId": message["conversationId"].clone(), "blocks": Value::Array(Vec::new()),
                "status": "deleted", "version": version(message)
            }
        };
        let mut published = self.publish(tombstone(&message)).await?;
        if published.str_prop("status") != Some("deleted") {
            // Hub version advanced (e.g. atomic auto-seal before recall or restart
            // recovery) while Gateway held a stale cached version; retry once against
            // the returned current Hub version and verify the tombstone took effect.
            published = self.publish(tombstone(&published)).await?;
            if published.str_prop("status") != Some("deleted") {
                self.remember_message(published);
                bail!("recall_not_applied");
            }
        }
        self.0.messages.borrow_mut().forget(id);
        Ok(())
    }

    fn supports_scoped_run_presentation(&self) -> bool {
        self.0.transport.supports(RUN_CAPABILITY) && self.0.transport.supports(RUN_SCOPES_CAPABILITY)
    }

    fn release_message_admission(&self) {
        if let Some(admit) = TurnScope::current().and_then(|turn| turn.admit.clone()) {
            admit();
        }
    }

    fn mark_turn_config_ready(&self) {
        if let Some(ready) = TurnScope::current().and_then(|turn| turn.turn_config_ready.clone()) {
            ready();
        }
    }

    fn owns_message_queue_slot(&self, chat_id: &str, message_id: &str) -> bool {
        TurnScope::current().is_some_and(|turn| turn.queue_slot && turn.conversation_id == chat_id && turn.message_id.as_deref() == Some(message_id))
    }

    fn should_defer_new_input(&self) -> bool {
        hook(&self.0.hooks.should_defer_new_input).is_some_and(|defers| defers())
    }

    async fn prepare_conversation(&self, chat_id: &str) -> Res<Option<BoundConversation>> {
        match hook(&self.0.hooks.prepare_conversation) {
            Some(prepare) => prepare(chat_id.to_owned()).await,
            None => Ok(None),
        }
    }

    fn record_turn_outcome(&self, outcome: Value) {
        let Some(turn) = TurnScope::current() else { return };
        if turn.turn_outcome.borrow().as_ref().is_some_and(Value::is_null) {
            return;
        }
        if outcome.is_null() {
            turn.turn_outcome.replace(Some(Value::Null));
        } else if let Some(outcome) = delivery_turn_outcome_schema().ok(&outcome) {
            turn.turn_outcome.replace(Some(outcome));
        }
    }

    async fn can_steer_conversation(&self, chat_id: &str) -> Res<bool> {
        match hook(&self.0.hooks.can_steer_conversation) {
            Some(can_steer) => can_steer(chat_id.to_owned()).await,
            None => Ok(true),
        }
    }

    fn stop_group_task_turns(&self, conversation_id: &str, message_id: Option<&str>) -> bool {
        let mut stopped = self.0.transport.stop_pending_group_task_handoffs(conversation_id, message_id);
        for (id, turn) in self.0.group_task_turns.entries() {
            if turn.conversation_id != conversation_id || message_id.is_some_and(|message_id| message_id != id) || turn.controller.signal().is_aborted() {
                continue;
            }
            turn.controller.abort_with(app_user_stop_reason());
            stopped = true;
        }
        stopped
    }

    async fn conversation_workspace(&self, conversation_id: &str) -> Res<Option<String>> {
        let turn = TurnScope::current().filter(|turn| turn.conversation_id == conversation_id && turn.group_discussion.is_none());
        let session = turn.as_ref().and_then(|turn| turn.group_session.as_ref());
        if let Some(folder) = session.and_then(|session| session.str_prop("workspacePath")).filter(|folder| !folder.is_empty()) {
            return Ok(Some(folder.to_owned()));
        }
        let target = session.and_then(|session| session.str_prop("sessionId")).unwrap_or(conversation_id);
        let folder = |conversation: &Value| {
            let ticket = conversation.prop("ticket").and_then(|ticket| ticket.str_prop("workspace"));
            ticket.or(conversation.str_prop("workspacePath")).map(str::to_owned)
        };
        if let Some(cached) = self.0.conversations.get(target)
            && let Some(known) = folder(&cached).filter(|known| !known.is_empty())
        {
            return Self::pinned_main_folder(&cached, Some(&known)).await;
        }
        let Ok(fetched) = self.fetch_conversation(target).await else { return Ok(None) };
        self.remember_conversation(&fetched);
        Self::pinned_main_folder(&fetched, folder(&fetched).as_deref()).await
    }

    /// Every folder of the group or topic itself, main folder first; empty for all other chats.
    /// A member working in its own session still gets the folders of the group it is answering in.
    async fn group_workspaces(&self, conversation_id: &str) -> Res<Vec<String>> {
        let conversation = match self.0.conversations.get(conversation_id) {
            Some(known) => known,
            None => {
                let fetched = self.fetch_conversation(conversation_id).await?;
                self.remember_conversation(&fetched);
                fetched
            }
        };
        let main = conversation.str_prop("workspacePath").filter(|main| !main.is_empty() && is_type(&conversation, "group"));
        let (Some(main), Some(extra)) = (main, conversation.arr_prop("extraWorkspacePaths")) else { return Ok(Vec::new()) };
        Ok(std::iter::once(main).chain(extra.iter().filter_map(Value::as_str)).map(str::to_owned).collect())
    }

    async fn add_reaction(&self, id: &str, emoji_type: &str) -> Res<String> {
        let message = self.message(id).await?;
        let reaction_id = new_id("reaction");
        let payload = obj! { "messageId": id, "emojiType": emoji_type, "reactionId": reaction_id.as_str(), "removed": false };
        self.0.transport.request("reaction", obj! { "conversationId": message["conversationId"].clone(), "payload": payload }).await?;
        Ok(reaction_id)
    }

    async fn remove_reaction(&self, id: &str, reaction_id: &str) -> Res {
        let message = self.message(id).await?;
        let payload = obj! { "messageId": id, "reactionId": reaction_id, "removed": true };
        self.0.transport.request("reaction", obj! { "conversationId": message["conversationId"].clone(), "payload": payload }).await?;
        Ok(())
    }

    async fn remove_reaction_by_emoji(&self, id: &str, emoji_type: &str) -> Res<bool> {
        self.remove_reaction(id, emoji_type).await?;
        Ok(true)
    }

    async fn upload_image(&self, body: Bytes) -> Res<Option<String>> {
        let Some(conversation_id) = self.current_conversation_id() else { bail!("image_upload_requires_conversation") };
        self.upload(&conversation_id, &body, "image.png", "image/png", None, None).await.map(Some)
    }

    async fn download_resource(&self, id: &str) -> Res<Bytes> {
        self.download(id).await
    }

    async fn download_message_resource(&self, message_id: &str, file_key: &str) -> Res<Bytes> {
        let message = self.message(message_id).await?;
        let mut ids = message_attachment_ids(blocks(&message));
        if let Some(parent) = message.str_prop("replyTo").filter(|id| !id.is_empty()) {
            let parent = self.message(parent).await?;
            if parent.str_prop("conversationId") == message.str_prop("conversationId") {
                ids.extend(message_attachment_ids(blocks(&parent)));
            }
        }
        if !ids.iter().any(|id| id == file_key) {
            bail!("resource_not_in_message");
        }
        self.download(file_key).await
    }

    async fn close_inactive_question(&self, input: InactiveQuestion) -> Res<bool> {
        fn asks(elements: Option<&Vec<Value>>, request_id: &str) -> bool {
            elements.into_iter().flatten().any(|element| {
                let value = element.prop("value");
                let own = |key: &str| value.and_then(|value| value.str_prop(key));
                is_type(element, "button") && own("cctb_lark") == Some("ask_user_question") && own("requestId") == Some(request_id)
                    || asks(element.arr_prop("children"), request_id)
            })
        }
        let message = self.message(&input.message_id).await?;
        let own = message.str_prop("conversationId") == Some(&input.chat_id)
            && message.str_prop("authorType") == Some("bot")
            && message.str_prop("authorId") == Some(&self.0.transport.options().bot_id);
        if !own || !blocks(&message).iter().any(|block| is_type(block, "card") && asks(block.arr_prop("elements"), &input.request_id)) {
            return Ok(false);
        }
        self.publish_card_update(message.str_prop("id").unwrap_or(""), input.card, false).await?;
        Ok(true)
    }

    async fn fetch_message(&self, id: &str) -> Res<Option<FetchedMessage>> {
        let message = self.message(id).await?;
        Ok(Some(FetchedMessage {
            message_id: message.str_prop("id").unwrap_or("").to_owned(),
            message_type: Some("text".into()),
            content: Some(json::stringify(&obj! { "text": blocks_text(blocks(&message)) })),
            sender_id: message.str_prop("authorId").map(str::to_owned),
            sender_name: None,
            create_time: message.f64_prop("createdAt").map(json::number_text),
        }))
    }

    async fn get_chat_mode(&self, id: &str) -> Res<ChatMode> {
        let conversation = match self.0.conversations.get(id) {
            Some(known) => known,
            None => self.fetch_conversation(id).await?,
        };
        Ok(if is_type(&conversation, "direct") { ChatMode::P2p } else { ChatMode::Group })
    }
}
