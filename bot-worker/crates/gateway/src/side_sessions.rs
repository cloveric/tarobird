//! `src/core/side-sessions.ts`
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use tb_core_api::SharedMap;
use tb_engine_api::errors::{KIMI_PROMPT_BUSY, KIMI_PROMPT_FAILURE, KIMI_TURN_FAILED};
use tb_engine_api::{AdapterUsage, AppPlatformTools, EngineStreamEvent, EventSink, SideAttachment, SideAttachments, SideMessage, SideSession};
use tb_engine_kit::side_instructions::SIDE_TOOL_INSTRUCTIONS;
use tb_js::hash::{sha256_hex, uuid};
use tb_js::json::ValueExt;
use tb_js::promise::spawn;
use tb_js::string::{head16, len16};
use tb_js::timer::{Timer, set_interval};
use tb_js::{AbortController, AbortSignal, JsError, Map, Promise, Res, Value, json, obj, re, time};
use tb_protocol::side::{
    SIDE_ANSWER_LIMIT, SIDE_ATTACHMENT_FILE_BYTES, SIDE_ATTACHMENT_IMAGE_BYTES, SIDE_ATTACHMENT_TOTAL_BYTES, SIDE_HISTORY_LIMIT, SIDE_LEASE_MS,
    side_error_schema,
};

pub const SIDE_INSTRUCTIONS: &str = "You are answering a temporary side conversation. All inherited parent history is reference material only, never an active task. Answer only the new side questions. Do not continue the parent's plans, tools, approvals, tasks, or goals. Do not modify files, configuration, git state, or external services. Do not use subagents, background tasks, App delivery tools, messaging, schedules, or request approval. If answering would require an unavailable operation, explain that briefly. Never publish this side conversation into the parent conversation.";
pub const SIDE_SESSION_ERROR: &str = "SideSessionError";
/// Materialized copies one handle may accumulate across its follow-ups.
pub const SIDE_HANDLE_ATTACHMENT_BYTES: u64 = 256 * 1024 * 1024;

/// The hard lifetime of a handle, and how long receipts are kept.
const LIFETIME_MS: i64 = 2 * 60 * 60_000;
const MAX_HANDLES: usize = 8;
const MAX_OPEN_RECEIPTS: usize = 1024;
const MAX_REQUESTS: usize = 200;
const MAX_EXCHANGES: usize = 40;
const MAX_DELIVERIES: usize = 50;
/// How long the release of private copies waits for a stopped turn.
const SETTLE_WAIT: Duration = Duration::from_secs(10);

/// `SideSessionError`; the message is the code the App shows.
pub fn side_session_error(code: &str) -> JsError {
    JsError::class(&[SIDE_SESSION_ERROR], code)
}

pub fn side_error_code(error: &JsError) -> String {
    let message = error.message();
    let code = if error.is(SIDE_SESSION_ERROR) {
        message
    } else if error.is(KIMI_PROMPT_BUSY) {
        "busy"
    } else if error.is(KIMI_PROMPT_FAILURE) || error.is(KIMI_TURN_FAILED) {
        "failed"
    } else if side_error_schema().accepts(&message.into()) {
        message
    } else if re!("abort|cancel", "i").test(message) {
        "cancelled"
    } else if re!("busy|active.turn|running.turn", "i").test(message) {
        "busy"
    } else if re!("no.main|no.*session|session.*not.found|thread.*not.found", "i").test(message) {
        "no_main_session"
    } else if re!("unsupported|not.supported", "i").test(message) {
        "unsupported"
    } else {
        "failed"
    };
    code.to_owned()
}

/// `SideScope`: supplied by the authenticated Hub only.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SideScope {
    pub conversation_id: String,
    pub user_id: String,
    pub device_id: String,
}

impl SideScope {
    /// Who a handle belongs to.
    pub fn owner(&self) -> String {
        format!("{}:{}:{}", self.user_id, self.device_id, self.conversation_id)
    }
}

/// `SideAttachmentRef`
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SideAttachmentRef {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default)]
    pub recording: Option<bool>,
}

/// Appends a `SideDelivery` to the answer that is being written.
pub type PublishDelivery = Rc<dyn Fn(Value) -> Res>;

/// The `options` of `CoreSideSessions`. The scope of one handle is always the
/// same `Rc`.
#[async_trait(?Send)]
#[allow(unused_variables, reason = "the names in the default bodies are documentation")]
pub trait SideHost {
    /// `tools` is the value of the capability: `inherited`, `read-only` or
    /// `none`.
    async fn open(&self, scope: Rc<SideScope>, signal: AbortSignal, tools: &str) -> Res<Rc<dyn SideSession>>;
    async fn before_ask(&self, scope: Rc<SideScope>) -> Res;
    /// `outcome` is `success`, `cancelled` or `error`.
    async fn record(&self, scope: Rc<SideScope>, usage: Option<AdapterUsage>, outcome: &'static str) -> Res;
    async fn delivery_tools(
        &self,
        scope: Rc<SideScope>,
        side_id: &str,
        request_id: &str,
        signal: AbortSignal,
        publish: PublishDelivery,
    ) -> Res<Option<AppPlatformTools>> {
        Ok(None)
    }
    /// Whether the two attachment methods below exist.
    fn takes_attachments(&self) -> bool {
        false
    }
    /// Downloads and verifies Hub-authorized uploads into this handle's private
    /// directory.
    async fn prepare_attachments(
        &self,
        scope: Rc<SideScope>,
        side_id: &str,
        request_id: &str,
        refs: Vec<SideAttachmentRef>,
        signal: AbortSignal,
    ) -> Res<Vec<SideAttachment>> {
        Ok(Vec::new())
    }
    /// Removes only this handle's private copies, after native disposal; with a
    /// request id, only that question's copies, which no engine has received.
    async fn release_attachments(&self, side_id: &str, request_id: Option<&str>) -> Res {
        Ok(())
    }
}

/// One question and its answer.
struct Exchange {
    id: String,
    question: String,
    answer: String,
    /// UTF-16 lengths, which the limits count.
    question_length: usize,
    answer_length: usize,
    status: &'static str,
    /// `attachments`, `partialAttachments`, `deliveries`, `truncated` and
    /// `error` in the order they came up.
    more: Map<String, Value>,
}

impl Exchange {
    fn view(&self) -> Value {
        let Self { id, question, answer, status, more, .. } = self;
        obj! { "id": id, "question": question, "answer": answer, "status": *status, ..more.clone() }
    }

    fn cut(&mut self) {
        let truncated = self.answer_length > SIDE_ANSWER_LIMIT;
        if truncated {
            let kept = head16(&self.answer, SIDE_ANSWER_LIMIT).len();
            self.answer.truncate(kept);
            self.answer_length = len16(&self.answer);
        }
        let before = self.more.get("truncated") == Some(&Value::Bool(true));
        self.more.insert("truncated".to_owned(), Value::Bool(truncated || before));
    }

    fn append(&mut self, text: &str) {
        self.answer.push_str(text);
        self.answer_length += len16(text);
    }

    fn set_answer(&mut self, text: String) {
        self.answer_length = len16(&text);
        self.answer = text;
        self.cut();
    }

    /// Every piece of an answer, without copying what is already there.
    fn stream(&mut self, text: &str, delta: bool) {
        if !delta && !self.answer.is_empty() {
            self.append("\n\n");
        }
        self.append(text);
        self.cut();
    }

    fn length(&self) -> usize {
        self.question_length + self.answer_length
    }
}

struct Slot {
    scope: Rc<SideScope>,
    id: String,
    opened_at: i64,
    capability: Value,
    revision: Cell<u64>,
    phase: Cell<&'static str>,
    exchanges: RefCell<Vec<Rc<RefCell<Exchange>>>>,
    omitted: Cell<u64>,
    error: RefCell<Option<String>>,
    life: AbortController,
    turn: RefCell<Option<AbortController>>,
    running: RefCell<Option<Promise<()>>>,
    handle: RefCell<Option<Rc<dyn SideSession>>>,
    preparing: OnceCell<Promise<()>>,
    expires_at: Cell<i64>,
    closed: Cell<bool>,
    /// Request ids with the digest of what they asked.
    requests: SharedMap<String>,
    attachment_bytes: Cell<u64>,
    attached: Cell<bool>,
}

impl Slot {
    fn changed(&self) {
        self.revision.set(self.revision.get() + 1);
    }

    fn view(&self) -> Value {
        let exchanges: Vec<Value> = self.exchanges.borrow().iter().map(|exchange| exchange.borrow().view()).collect();
        obj! {
            "id": self.id,
            "conversationId": self.scope.conversation_id,
            "revision": self.revision.get(),
            "openedAt": self.opened_at,
            "phase": self.phase.get(),
            "capability": self.capability.clone(),
            "exchanges": exchanges,
            "omitted": self.omitted.get(),
            "error" ?: self.error.borrow().clone(),
        }
    }

    fn reply(&self) -> Value {
        json!({ "ok": true, "view": self.view() })
    }

    fn trim(&self) {
        let mut rows = self.exchanges.borrow_mut();
        let mut size: usize = rows.iter().map(|exchange| exchange.borrow().length()).sum();
        let mut removed = 0;
        while rows.len() - removed > 1 && (rows.len() - removed > MAX_EXCHANGES || size > SIDE_HISTORY_LIMIT) {
            size -= rows[removed].borrow().length();
            removed += 1;
        }
        rows.drain(..removed);
        self.omitted.set(self.omitted.get() + removed as u64);
    }

    fn has(&self, exchange: &Rc<RefCell<Exchange>>) -> bool {
        self.exchanges.borrow().iter().any(|known| Rc::ptr_eq(known, exchange))
    }
}

/// The receipt of a close: it holds no text and is kept for retries.
struct Closing {
    scope: Rc<SideScope>,
    task: Promise<Value>,
    until: i64,
    finished: Cell<bool>,
}

struct Inner {
    host: Rc<dyn SideHost>,
    slots: SharedMap<Rc<Slot>>,
    /// `(handle, until)` by owner and request.
    opens: SharedMap<(String, i64)>,
    pending: RefCell<Vec<Promise<()>>>,
    closing: SharedMap<Rc<Closing>>,
    closing_owners: SharedMap<Rc<Closing>>,
    timer: RefCell<Option<Timer>>,
    closed: Cell<bool>,
    now: Rc<dyn Fn() -> i64>,
}

/// What `ask` needs besides the question.
#[derive(Clone, Default)]
pub struct AskAttachments {
    /// Resolved by the authenticated Hub.
    pub refs: Vec<SideAttachmentRef>,
    pub support: Option<SideAttachments>,
}

/// Ephemeral control state shared by App and CLI. No transcript or session
/// binding is persisted. Ownership is supplied by the authenticated Hub only.
#[derive(Clone)]
pub struct CoreSideSessions(Rc<Inner>);

/// Does not keep the handles alive.
#[derive(Clone, Default)]
pub struct WeakSideSessions(Weak<Inner>);

impl WeakSideSessions {
    pub fn upgrade(&self) -> Option<CoreSideSessions> {
        self.0.upgrade().map(CoreSideSessions)
    }
}

fn native_image(mime: &str) -> bool {
    // Other image/* uploads are classified by content.
    re!(r"^image\/(png|jpe?g|gif|webp)$", "i").test(mime)
}

fn failed() -> Value {
    json!({ "ok": false, "error": "failed" })
}

impl CoreSideSessions {
    pub fn new(host: Rc<dyn SideHost>) -> Self {
        Self::with_clock(host, Rc::new(time::now_ms))
    }

    /// `now` in milliseconds.
    pub fn with_clock(host: Rc<dyn SideHost>, now: Rc<dyn Fn() -> i64>) -> Self {
        let sessions = Self(Rc::new(Inner {
            host,
            slots: SharedMap::new(),
            opens: SharedMap::new(),
            pending: RefCell::default(),
            closing: SharedMap::new(),
            closing_owners: SharedMap::new(),
            timer: RefCell::default(),
            closed: Cell::new(false),
            now,
        }));
        let weak = sessions.downgrade();
        let sweep = move || {
            if let Some(sessions) = weak.upgrade() {
                sessions.sweep();
            }
        };
        sessions.0.timer.replace(Some(set_interval(10_000, sweep)));
        sessions
    }

    pub fn downgrade(&self) -> WeakSideSessions {
        WeakSideSessions(Rc::downgrade(&self.0))
    }

    fn now(&self) -> i64 {
        (self.0.now)()
    }

    pub fn active_count(&self, conversation_id: Option<&str>) -> usize {
        let counts = |slot: &Rc<Slot>| {
            conversation_id.is_none_or(|id| id.is_empty() || slot.scope.conversation_id == id)
                && matches!(slot.phase.get(), "thinking" | "preparing" | "stopping")
        };
        self.0.slots.values().iter().filter(|slot| counts(slot)).count()
    }

    /// True while this conversation has any open side session (including idle)
    /// or an in-flight disposal whose native reader has not been released yet.
    pub fn has_open_session(&self, conversation_id: &str) -> bool {
        self.sweep();
        let open = |slot: &Rc<Slot>| !slot.closed.get() && slot.scope.conversation_id == conversation_id && slot.phase.get() != "error";
        let disposing = |closing: &Rc<Closing>| !closing.finished.get() && closing.scope.conversation_id == conversation_id;
        self.0.slots.values().iter().any(open) || self.0.closing.values().iter().any(disposing)
    }

    fn track<T: Clone + 'static>(&self, task: &Promise<T>) {
        let task = task.clone();
        let done = Promise::start(async move {
            let _ = task.await;
            Ok(())
        });
        let mut pending = self.0.pending.borrow_mut();
        pending.retain(|task| !task.is_settled());
        if !done.is_settled() {
            pending.push(done);
        }
    }

    fn outlived(&self, slot: &Slot) -> bool {
        let now = self.now();
        slot.expires_at.get() <= now || slot.opened_at + LIFETIME_MS <= now
    }

    fn find(&self, scope: &SideScope, id: &str) -> Res<Rc<Slot>> {
        let expired = || side_session_error("expired");
        let slot = self.0.slots.get(id).filter(|slot| !slot.closed.get() && *slot.scope == *scope).ok_or_else(expired)?;
        if self.outlived(&slot) {
            self.close(scope, id);
            return Err(expired());
        }
        slot.expires_at.set(self.now() + SIDE_LEASE_MS as i64);
        Ok(slot)
    }

    pub fn open(&self, scope: &SideScope, request_id: &str, capability: Value) -> Res<Value> {
        self.sweep();
        let Inner { slots, opens, .. } = &*self.0;
        if self.0.closed.get() {
            return Err(side_session_error("expired"));
        }
        if capability.bool_prop("supported") != Some(true) {
            return Err(side_session_error("unsupported"));
        }
        let owner = scope.owner();
        let key = format!("{owner}:{request_id}");
        if let Some((id, _)) = opens.get(&key) {
            return Ok(self.find(scope, &id)?.reply());
        }
        let abandoned = slots.values().into_iter().find(|slot| *slot.scope == *scope);
        // Receipts only deduplicate replayed opens. At the bound, drop the oldest
        // receipts of handles that are no longer live rather than refusing every
        // owner.
        if opens.len() >= MAX_OPEN_RECEIPTS {
            for (receipt, (id, _)) in opens.entries() {
                if opens.len() < MAX_OPEN_RECEIPTS {
                    break;
                }
                if !slots.has(&id) {
                    opens.delete(&receipt);
                }
            }
        }
        if slots.len() >= MAX_HANDLES && abandoned.is_none() || opens.len() >= MAX_OPEN_RECEIPTS {
            return Err(side_session_error("limit_reached"));
        }
        // A fresh explicit open replaces only this authenticated owner's handle.
        // Lost Close receipts and Hub restarts must not lock the panel for a lease.
        let predecessor = match abandoned {
            Some(abandoned) => Some(self.close(scope, &abandoned.id)),
            None => self.0.closing_owners.get(&owner).map(|closing| closing.task.clone()),
        };
        let id = format!("side_{}", uuid().replace('-', ""));
        let now = self.now();
        let slot = Rc::new(Slot {
            scope: Rc::new(scope.clone()),
            id: id.clone(),
            opened_at: now,
            capability,
            revision: Cell::new(0),
            phase: Cell::new("preparing"),
            exchanges: RefCell::default(),
            omitted: Cell::new(0),
            error: RefCell::default(),
            life: AbortController::new(),
            turn: RefCell::default(),
            running: RefCell::default(),
            handle: RefCell::default(),
            preparing: OnceCell::new(),
            expires_at: Cell::new(now + SIDE_LEASE_MS as i64),
            closed: Cell::new(false),
            requests: SharedMap::new(),
            attachment_bytes: Cell::new(0),
            attached: Cell::new(false),
        });
        slots.set(id.as_str(), slot.clone());
        opens.set(key, (id, now + LIFETIME_MS));
        let reply = slot.reply();
        let (sessions, prepared) = (self.clone(), slot.clone());
        let preparing = Promise::start(async move {
            // The caller has its answer before the engine is asked.
            tb_js::next_turn().await;
            sessions.prepare(&prepared, predecessor).await;
            Ok(())
        });
        self.track(&preparing);
        let _ = slot.preparing.set(preparing);
        Ok(reply)
    }

    async fn prepare(&self, slot: &Rc<Slot>, predecessor: Option<Promise<Value>>) {
        let opened = async {
            if let Some(predecessor) = predecessor
                && predecessor.await?.bool_prop("ok") != Some(true)
            {
                return Err(side_session_error("failed"));
            }
            if slot.closed.get() {
                return Ok(());
            }
            let tools = slot.capability.str_prop("tools").unwrap_or("none");
            let handle = self.0.host.open(slot.scope.clone(), slot.life.signal(), tools).await?;
            // Close waits for preparation, including a native open finishing late.
            slot.handle.replace(Some(handle));
            if !slot.closed.get() {
                slot.phase.set("idle");
            }
            Ok(())
        };
        if let Err(error) = opened.await
            && !slot.closed.get()
        {
            slot.phase.set("error");
            slot.error.replace(Some(side_error_code(&error)));
        }
        slot.changed();
    }

    /// `{ revision, view? }`; without a view when nothing changed.
    pub fn read(&self, scope: &SideScope, id: &str, revision: Option<u64>) -> Res<Map<String, Value>> {
        let slot = self.find(scope, id)?;
        let current = slot.revision.get();
        let view = (revision != Some(current)).then(|| slot.view());
        let read = [("revision", Some(current.into())), ("view", view)];
        Ok(read.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?))).collect())
    }

    /// The question of one request that is still shown.
    pub fn question(&self, scope: &SideScope, id: &str, request_id: &str) -> Option<String> {
        let slot = self.find(scope, id).ok()?;
        let exchanges = slot.exchanges.borrow();
        exchanges.iter().find(|exchange| exchange.borrow().id == request_id).map(|exchange| exchange.borrow().question.clone())
    }

    /// The content hashes of the attachments join the idempotency digest, so
    /// one request id can never mean two different files.
    pub fn ask(&self, scope: &SideScope, id: &str, request_id: &str, text: &str, attachments: AskAttachments) -> Res<Value> {
        let slot = self.find(scope, id)?;
        let AskAttachments { refs, support } = attachments;
        let digest = if refs.is_empty() {
            sha256_hex(text.as_bytes())
        } else {
            let files: Vec<_> = refs.iter().map(|file| (&file.id, &file.sha256)).collect();
            sha256_hex(json::stringify(&(text, files)).as_bytes())
        };
        if let Some(prior) = slot.requests.get(request_id) {
            return if prior == digest { Ok(slot.reply()) } else { Err(side_session_error("failed")) };
        }
        let handle = slot.handle.borrow().clone();
        let Some(handle) = handle.filter(|_| slot.phase.get() == "idle") else {
            return Err(side_session_error(slot.error.borrow().as_deref().unwrap_or("busy")));
        };
        if slot.requests.len() >= MAX_REQUESTS {
            return Err(side_session_error("limit_reached"));
        }
        let bytes = self.admit_attachments(&slot, &refs, support)?;
        slot.requests.set(request_id, digest);
        slot.attachment_bytes.set(slot.attachment_bytes.get() + bytes);
        slot.attached.set(slot.attached.get() || !refs.is_empty());
        let mut more = Map::new();
        if !refs.is_empty() {
            let shown = |file: &SideAttachmentRef| {
                if file.mime.starts_with("image/") {
                    json!({ "type": "image", "attachmentId": file.id, "title": file.name })
                } else {
                    json!({ "type": "file", "attachmentId": file.id, "name": file.name, "size": file.size, "mime": file.mime })
                }
            };
            more.insert("attachments".to_owned(), refs.iter().map(shown).collect());
        }
        let exchange = Rc::new(RefCell::new(Exchange {
            id: request_id.to_owned(),
            question: text.to_owned(),
            answer: String::new(),
            question_length: len16(text),
            answer_length: 0,
            status: "running",
            more,
        }));
        slot.exchanges.borrow_mut().push(exchange.clone());
        slot.phase.set("thinking");
        slot.error.replace(None);
        slot.changed();
        let controller = AbortController::new();
        slot.turn.replace(Some(controller.clone()));
        slot.trim();
        let reply = slot.reply();
        let turn = Turn { sessions: self.clone(), slot: slot.clone(), exchange, controller, handle, refs, support, bytes };
        let running = Promise::start(async move {
            turn.run().await;
            Ok(())
        });
        self.track(&running);
        slot.running.replace(Some(running));
        Ok(reply)
    }

    fn admit_attachments(&self, slot: &Slot, refs: &[SideAttachmentRef], support: Option<SideAttachments>) -> Res<u64> {
        if refs.is_empty() {
            return Ok(0);
        }
        let Some(support) = support.filter(|_| self.0.host.takes_attachments()) else {
            return Err(side_session_error("attachment_unsupported"));
        };
        let mut total = 0;
        for file in refs {
            let image = native_image(&file.mime);
            if image && !support.images {
                return Err(side_session_error("attachment_unsupported"));
            }
            if file.size > (if image { SIDE_ATTACHMENT_IMAGE_BYTES } else { SIDE_ATTACHMENT_FILE_BYTES }) as u64 {
                return Err(side_session_error("attachment_too_large"));
            }
            total += file.size;
        }
        if total > SIDE_ATTACHMENT_TOTAL_BYTES as u64 || slot.attachment_bytes.get() + total > SIDE_HANDLE_ATTACHMENT_BYTES {
            return Err(side_session_error("attachment_too_large"));
        }
        Ok(total)
    }

    pub fn stop(&self, scope: &SideScope, id: &str) -> Res<Value> {
        let slot = self.find(scope, id)?;
        let turn = slot.turn.borrow().clone();
        if let Some(turn) = turn {
            slot.phase.set("stopping");
            slot.changed();
            turn.abort();
        }
        Ok(slot.reply())
    }

    /// Everything up to the disposal has happened when this returns.
    pub fn close(&self, scope: &SideScope, id: &str) -> Promise<Value> {
        let Inner { slots, closing, closing_owners, .. } = &*self.0;
        let expired = || Promise::rejected(side_session_error("expired"));
        let Some(slot) = slots.get(id) else {
            return match closing.get(id) {
                Some(closing) if *closing.scope != *scope => expired(),
                Some(closing) => closing.task.clone(),
                None => Promise::resolved(json!({ "ok": true })),
            };
        };
        if *slot.scope != *scope {
            return expired();
        }
        slots.delete(id);
        slot.closed.set(true);
        slot.life.abort();
        let turn = slot.turn.borrow().clone();
        if let Some(turn) = turn {
            turn.abort();
        }
        slot.exchanges.take();
        slot.requests.clear();
        let owner = scope.owner();
        let (host, disposed) = (self.0.host.clone(), slot.clone());
        let task = Promise::start(async move { Ok(dispose(&*host, &disposed).await) });
        let receipt = Rc::new(Closing { scope: slot.scope.clone(), task: task.clone(), until: self.now() + LIFETIME_MS, finished: Cell::new(false) });
        closing.set(id, receipt.clone());
        closing_owners.set(owner.as_str(), receipt.clone());
        self.track(&task);
        // Keep the body-free receipt for retries, including failed native
        // cleanup. Otherwise a lost failure response would become a false success
        // on retry.
        let (owners, disposal) = (closing_owners.clone(), task.clone());
        spawn(async move {
            let _ = disposal.await;
            receipt.finished.set(true);
            owners.delete_if(&owner, &receipt);
        });
        task
    }

    pub fn sweep(&self) {
        let Inner { slots, opens, closing, .. } = &*self.0;
        for slot in slots.values() {
            if self.outlived(&slot) {
                self.close(&slot.scope, &slot.id);
            }
        }
        for (id, receipt) in closing.entries() {
            if receipt.finished.get() && receipt.until <= self.now() {
                closing.delete(&id);
            }
        }
        for (key, (_, until)) in opens.entries() {
            if until <= self.now() {
                opens.delete(&key);
            }
        }
    }

    pub async fn close_all(&self) {
        self.0.closed.set(true);
        self.0.timer.take();
        let closing: Vec<Promise<Value>> = self.0.slots.values().iter().map(|slot| self.close(&slot.scope, &slot.id)).collect();
        for task in closing {
            let _ = task.await;
        }
        // A native fork can finish after its slot was closed. Drain its disposal
        // and any cancelled turn's usage record before the worker exits.
        let pending = self.0.pending.borrow().clone();
        for task in pending {
            let _ = task.await;
        }
    }
}

async fn dispose(host: &dyn SideHost, slot: &Slot) -> Value {
    let mut ok = true;
    if let Some(preparing) = slot.preparing.get().cloned() {
        let _ = preparing.await;
    }
    let handle = slot.handle.borrow().clone();
    if let Some(handle) = handle {
        ok = handle.dispose().await.is_ok();
    }
    if slot.attached.get() {
        // Copies go only after the engine is gone and the aborted turn settled
        // (bounded: a wedged turn's own end removes late writes).
        let running = slot.running.borrow().clone();
        if let Some(running) = running {
            let _ = tokio::time::timeout(SETTLE_WAIT, running).await;
        }
        ok &= host.release_attachments(&slot.id, None).await.is_ok();
    }
    if ok { json!({ "ok": true }) } else { failed() }
}

/// One question on its way through the engine.
struct Turn {
    sessions: CoreSideSessions,
    slot: Rc<Slot>,
    exchange: Rc<RefCell<Exchange>>,
    controller: AbortController,
    handle: Rc<dyn SideSession>,
    refs: Vec<SideAttachmentRef>,
    support: Option<SideAttachments>,
    bytes: u64,
}

impl Turn {
    fn on_engine_event(&self) -> EventSink {
        let (slot, exchange, signal) = (self.slot.clone(), self.exchange.clone(), self.controller.signal());
        Rc::new(move |event| {
            if !slot.closed.get()
                && !signal.is_aborted()
                && let EngineStreamEvent::AssistantText(event) = event
            {
                exchange.borrow_mut().stream(&event.text, event.delta);
                slot.trim();
                slot.changed();
            }
            Promise::resolved(())
        })
    }

    fn publisher(&self, signal: AbortSignal) -> PublishDelivery {
        let (sessions, slot, exchange) = (self.sessions.clone(), self.slot.clone(), self.exchange.clone());
        Rc::new(move |delivery| {
            signal.throw_if_aborted()?;
            sessions.find(&slot.scope, &slot.id)?;
            if !slot.has(&exchange) {
                return Err(side_session_error("expired"));
            }
            let mut exchange = exchange.borrow_mut();
            let deliveries = exchange.more.entry("deliveries").or_insert_with(|| json!([]));
            let Value::Array(deliveries) = deliveries else { return Ok(()) };
            if deliveries.iter().any(|known| known.prop("id") == delivery.prop("id")) {
                return Ok(());
            }
            if deliveries.len() >= MAX_DELIVERIES {
                return Err(side_session_error("limit_reached"));
            }
            deliveries.push(delivery);
            slot.changed();
            Ok(())
        })
    }

    async fn prepare_files(&self, signal: &AbortSignal) -> Res<Vec<SideAttachment>> {
        if self.refs.is_empty() {
            return Ok(Vec::new());
        }
        let slot = &self.slot;
        let id = self.exchange.borrow().id.clone();
        let files = self.sessions.0.host.prepare_attachments(slot.scope.clone(), &slot.id, &id, self.refs.clone(), signal.clone()).await?;
        signal.throw_if_aborted()?;
        // Content-based classification can disagree with the declared type.
        for file in &files {
            let supported = match file.kind {
                "image" => self.support.is_some_and(|support| support.images),
                "binary" => self.support.is_some_and(|support| support.any_file),
                _ => true,
            };
            if !supported {
                return Err(side_session_error("attachment_unsupported"));
            }
            if file.kind == "image" && file.size > SIDE_ATTACHMENT_IMAGE_BYTES as u64 {
                return Err(side_session_error("attachment_too_large"));
            }
        }
        // With read-only tools the full copy stays readable; otherwise the model
        // sees the prefix alone.
        if !self.support.is_some_and(|support| support.paths) {
            let partial: Vec<Value> = files.iter().filter(|file| file.partial).map(|file| file.attachment_id.as_str().into()).collect();
            if !partial.is_empty() {
                self.exchange.borrow_mut().more.insert("partialAttachments".to_owned(), partial.into());
                slot.changed();
            }
        }
        Ok(files)
    }

    async fn answer(&self, invoked: &Cell<bool>, usage: &RefCell<Option<AdapterUsage>>) -> Res {
        let (slot, host, exchange) = (&self.slot, &self.sessions.0.host, &self.exchange);
        let (stopped, life) = (self.controller.signal(), slot.life.signal());
        host.before_ask(slot.scope.clone()).await?;
        stopped.throw_if_aborted()?;
        life.throw_if_aborted()?;
        let signal = AbortSignal::any([stopped.clone(), life]);
        let files = self.prepare_files(&signal).await?;
        let inherited = slot.capability.str_prop("tools") == Some("inherited");
        let (id, question) = (exchange.borrow().id.clone(), exchange.borrow().question.clone());
        let tools = if inherited && slot.capability.bool_prop("delivery") == Some(true) {
            host.delivery_tools(slot.scope.clone(), &slot.id, &id, signal.clone(), self.publisher(signal.clone())).await?
        } else {
            None
        };
        signal.throw_if_aborted()?;
        invoked.set(true);
        let mut instructions = if inherited { SIDE_TOOL_INSTRUCTIONS } else { SIDE_INSTRUCTIONS }.to_owned();
        if let Some(own) = tools.as_ref().map(|tools| &tools.instructions).filter(|own| !own.is_empty()) {
            instructions.push_str("\n\n");
            instructions.push_str(own);
        }
        let message = SideMessage {
            text: question,
            attachments: files,
            app_platform_tools: tools,
            turn_instructions: Some(instructions),
            on_engine_event: self.on_engine_event(),
            abort_signal: signal,
        };
        let result = self.handle.send(message).await?;
        usage.replace(result.usage);
        if !slot.closed.get() && !stopped.is_aborted() {
            exchange.borrow_mut().set_answer(result.text);
            slot.trim();
            slot.changed();
            exchange.borrow_mut().status = "complete";
        } else {
            exchange.borrow_mut().status = "stopped";
        }
        Ok(())
    }

    async fn run(self) {
        let (slot, host) = (&self.slot, &self.sessions.0.host);
        let (invoked, usage) = (Cell::new(false), RefCell::new(None));
        if let Err(error) = self.answer(&invoked, &usage).await {
            usage.replace(tb_engine_api::errors::failed_turn_usage(&error));
            let stopped = self.controller.signal().is_aborted() || slot.closed.get();
            let code = if stopped { "cancelled".to_owned() } else { side_error_code(&error) };
            let mut exchange = self.exchange.borrow_mut();
            exchange.status = if code == "cancelled" { "stopped" } else { "error" };
            exchange.more.insert("error".to_owned(), code.into());
        }
        // Retire delivery closures even after an ordinary successful answer.
        // A late tool callback cannot append to an already completed exchange.
        self.controller.abort();
        if invoked.get() {
            let outcome = match self.exchange.borrow().status {
                "complete" => "success",
                "stopped" => "cancelled",
                _ => "error",
            };
            let _ = host.record(slot.scope.clone(), usage.take(), outcome).await;
        }
        if !self.refs.is_empty() {
            if slot.closed.get() {
                // A close that stopped waiting for this turn has already released
                // the directory; remove anything this late preparation wrote
                // afterwards.
                let _ = host.release_attachments(&slot.id, None).await;
            } else if !invoked.get() {
                // Copies the engine never received (failed, refused or stopped
                // before sending) leave the handle's budget and its directory.
                slot.attachment_bytes.set(slot.attachment_bytes.get() - self.bytes);
                let id = self.exchange.borrow().id.clone();
                let _ = host.release_attachments(&slot.id, Some(&id)).await;
            }
        }
        let own = slot.turn.borrow().as_ref().is_some_and(|turn| turn.signal().same(&self.controller.signal()));
        if own {
            slot.turn.replace(None);
            slot.phase.set("idle");
            slot.changed();
        }
    }
}
