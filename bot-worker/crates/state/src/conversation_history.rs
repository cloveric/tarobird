//! Reading, forking and rewinding the native history of a conversation.
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tb_engine_api::{
    EngineAdapter, EngineStreamEvent, HistoryAnchor, HistoryBoundary, HistoryChange, HistoryResult, HistoryState, HistoryStateInput, IsCurrentSession, Method,
};
use tb_js::hash::sha256_hex;
use tb_js::json::{Value, json, stringify};
use tb_js::{AbortController, Res, bail, obj};

use crate::session_history_error::session_history_pending_error;
use crate::session_store::{ResumeState, SessionHistoryBinding, SessionHistoryFinalization, SessionRecord};
use crate::turn_lock::{bridge_conversation_lock_id, busy_when_held, with_bridge_history_snapshot_lock, with_bridge_turn_lock};
use tb_protocol::conversation_history::{HISTORY_REASONS, history_native_anchor_schema, history_native_result_schema};

/// Conversations whose last capabilities are remembered for busy answers.
const KNOWN_CAPABILITIES_MAX: usize = 512;

#[derive(Clone, Default)]
pub struct ConversationHistoryScope {
    pub chat_id: i64,
    pub conversation_key: String,
    pub workspace_override: Option<String>,
    pub history_preview: bool,
    pub history_bound: bool,
    pub is_current_session: Option<IsCurrentSession>,
}

impl ConversationHistoryScope {
    async fn is_current(&self) -> Res<bool> {
        match &self.is_current_session {
            Some(check) => check().await,
            None => Ok(true),
        }
    }
    fn workspace(&self, record: &SessionRecord) -> Option<String> {
        self.workspace_override.clone().or_else(|| record.resume_state().map(|resume| resume.workspace_path.clone()))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryCapabilities {
    pub rewind: bool,
    pub fork: bool,
    pub anchored_fork: bool,
}

/// `HistoryInternalSnapshot` with the bridge-only `cachedWhilePending`, which
/// the Gateway strips before it sends the snapshot. Reasons are the texts of
/// the protocol.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConversationHistoryRead {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deferred: bool,
    pub supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<HistoryCapabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_generation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_revision: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cached_while_pending: bool,
}

impl ConversationHistoryRead {
    fn unsupported() -> Self {
        Self::default()
    }
    fn blocked(reason: &str) -> Self {
        Self { supported: true, blocked: Some(reason.to_owned()), ..Self::default() }
    }
}

/// What the App asked for; its own ids and titles do not matter here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryAction {
    Rewind,
    ForkWhole,
    ForkAnchor,
}

impl HistoryAction {
    /// From a validated protocol action.
    pub fn of(action: &Value) -> Option<Self> {
        match (action["kind"].as_str()?, action["scope"].as_str()) {
            ("rewind", _) => Some(Self::Rewind),
            ("fork", Some("whole")) => Some(Self::ForkWhole),
            ("fork", Some("anchor")) => Some(Self::ForkAnchor),
            _ => None,
        }
    }
    fn is_fork(self) -> bool {
        self != Self::Rewind
    }
    fn needs_anchor(self) -> bool {
        self != Self::ForkWhole
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryOutcome {
    Applied,
    Rejected,
    Unknown,
}

/// `HistoryNativeResult`: serialises as the protocol message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryNativeResult {
    pub outcome: HistoryOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excluded_native_input_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_boundary: Option<HistoryBoundary>,
}

impl HistoryNativeResult {
    fn bare(outcome: HistoryOutcome, reason: &str) -> Self {
        Self {
            outcome,
            reason: Some(reason.to_owned()),
            source_session_id: None,
            destination_session_id: None,
            native_head: None,
            excluded_native_input_ids: None,
            fork_boundary: None,
        }
    }
    pub fn rejected(reason: &str) -> Self {
        debug_assert!(HISTORY_REASONS.contains(&reason));
        Self::bare(HistoryOutcome::Rejected, reason)
    }
    pub fn unknown() -> Self {
        Self::bare(HistoryOutcome::Unknown, "uncertain")
    }
}

#[derive(Clone)]
pub struct ConversationHistoryApply {
    pub scope: ConversationHistoryScope,
    pub operation_id: String,
    pub expected_revision: String,
    pub action: HistoryAction,
    pub native_anchor: Option<Value>,
}

#[derive(Clone, Debug)]
pub struct HistoryDestination {
    pub chat_id: i64,
    pub conversation_key: String,
}

#[derive(Clone)]
pub struct ConversationHistoryFinalize {
    pub scope: ConversationHistoryScope,
    pub operation_id: String,
    pub expected_revision: String,
    pub action: HistoryAction,
    pub result: HistoryNativeResult,
    pub destination: Option<HistoryDestination>,
}

/// The anchor of a `history_anchor` event, if it is well formed.
pub fn native_history_anchor(event: &EngineStreamEvent) -> Option<HistoryAnchor> {
    match event {
        EngineStreamEvent::HistoryAnchor { anchor } => parse_anchor(&serde_json::to_value(anchor).ok()?),
        _ => None,
    }
}

fn parse_anchor(value: &Value) -> Option<HistoryAnchor> {
    serde_json::from_value(history_native_anchor_schema().ok(value)?).ok()
}

/// The part of the session manager that history needs. A manager without
/// history support answers `false` and never sees the other calls.
#[async_trait(?Send)]
pub trait HistorySessionManager {
    fn supports_history(&self) -> bool {
        true
    }
    async fn get_lock_namespace(&self) -> Res<Option<String>> {
        Ok(None)
    }
    async fn get_history_binding(&self, scope: &ConversationHistoryScope) -> Res<Option<SessionHistoryBinding>>;
    async fn reserve_history(&self, scope: &ConversationHistoryScope, revision: &str, operation_id: &str) -> Res<SessionHistoryBinding>;
    async fn release_history(&self, scope: &ConversationHistoryScope, operation_id: &str) -> Res;
    /// Answers the revision of the source conversation.
    async fn finalize_history(&self, scope: &ConversationHistoryScope, input: SessionHistoryFinalization) -> Res<String>;
}

fn capabilities(native: &HistoryState) -> HistoryCapabilities {
    let (whole, anchored) = native.fork.unwrap_or_default();
    HistoryCapabilities { rewind: native.rewind == Some(true), fork: whole, anchored_fork: anchored }
}

fn token(record: &SessionRecord, head: &str, workspace: Option<&str>) -> String {
    sha256_hex(stringify(&json!([record.history_generation, record.history_revision, record.codex_session_id, head, workspace])))
}

pub type SessionProbe = Rc<dyn Fn(&str) -> bool>;
/// Takes the native session for one change; the returned call gives it back.
pub type SessionClaim = Rc<dyn Fn(&str) -> Option<Box<dyn FnOnce()>>>;

struct Release(Option<Box<dyn FnOnce()>>);
impl Drop for Release {
    fn drop(&mut self) {
        if let Some(release) = self.0.take() {
            release();
        }
    }
}

struct Inner {
    sessions: Rc<dyn HistorySessionManager>,
    adapter: Rc<dyn EngineAdapter>,
    has_native_reader: SessionProbe,
    claim: Option<SessionClaim>,
    has_side_reader: SessionProbe,
    /// What each conversation could do when last read, oldest first. A busy
    /// answer carries it (without a revision, so nothing can be admitted) so
    /// the App can show the entry disabled with a reason instead of hiding it
    /// during a reply.
    known: RefCell<Vec<(String, HistoryCapabilities)>>,
}

/// Coordinates native history with the same locks used by ordinary turns.
/// Gateway receipts own at-most-once invocation. This type never retries a
/// native mutation or treats a missing result as proof that nothing changed.
#[derive(Clone)]
pub struct ConversationHistoryController(Rc<Inner>);

impl ConversationHistoryController {
    pub fn new(sessions: Rc<dyn HistorySessionManager>, adapter: Rc<dyn EngineAdapter>) -> Self {
        Self::with_readers(sessions, adapter, Rc::new(|_| false), None, Rc::new(|_| false))
    }

    pub fn with_readers(
        sessions: Rc<dyn HistorySessionManager>,
        adapter: Rc<dyn EngineAdapter>,
        has_native_reader: SessionProbe,
        claim: Option<SessionClaim>,
        has_side_reader: SessionProbe,
    ) -> Self {
        Self(Rc::new(Inner { sessions, adapter, has_native_reader, claim, has_side_reader, known: RefCell::default() }))
    }

    fn supported(&self) -> bool {
        self.0.adapter.supports(Method::GetHistoryState) && self.0.sessions.supports_history()
    }

    fn known(&self, conversation_key: &str) -> Option<HistoryCapabilities> {
        self.0.known.borrow().iter().find(|(key, _)| key == conversation_key).map(|(_, found)| *found)
    }

    /// `turn_pending`: a turn for this conversation is queued or running.
    /// Answers as when busy, from the binding and the capabilities last read,
    /// without the turn lock or a native read. Interruptible readers also skip
    /// the first read while a turn is pending.
    pub async fn get(&self, input: &ConversationHistoryScope, turn_pending: bool) -> Res<ConversationHistoryRead> {
        if !self.supported() {
            return Ok(ConversationHistoryRead::unsupported());
        }
        let interruptible = self.0.adapter.can_interrupt_history_snapshot();
        if turn_pending && (interruptible || self.known(&input.conversation_key).is_some()) {
            return Ok(ConversationHistoryRead { cached_while_pending: true, ..self.busy_snapshot(input).await });
        }
        let controller = interruptible.then(AbortController::new);
        // A capability-only preview neither reads the transcript nor issues a
        // revision. It must not contend with an in-progress native inspection.
        let read = if input.history_preview && self.0.adapter.supports(Method::GetHistoryPreview) {
            self.inspect(input, None).await
        } else {
            let (this, scope, inner) = (self.clone(), input.clone(), controller.clone());
            self.idle_lock(Lock::Conversation(input), move || async move { this.inspect(&scope, inner).await }, controller).await
        };
        match read {
            Ok(snapshot) => {
                let mut known = self.0.known.borrow_mut();
                known.retain(|(key, _)| *key != input.conversation_key);
                if let Some(found) = snapshot.capabilities.filter(|_| snapshot.supported) {
                    known.push((input.conversation_key.clone(), found));
                    if known.len() > KNOWN_CAPABILITIES_MAX {
                        known.remove(0);
                    }
                }
                Ok(snapshot)
            }
            Err(error) if error.message() == "history_busy" => Ok(self.busy_snapshot(input).await),
            Err(error) => Err(error),
        }
    }

    async fn busy_snapshot(&self, input: &ConversationHistoryScope) -> ConversationHistoryRead {
        let capabilities = self.known(&input.conversation_key);
        // The binding is a store read, not a turn. With it the Hub still lists
        // this session's anchors, so message entries show disabled as well.
        let binding = self.0.sessions.get_history_binding(input).await.ok().flatten();
        let bound = binding.filter(|binding| binding.record.history_generation.as_ref().is_some_and(|generation| !generation.is_empty()));
        let mut busy = ConversationHistoryRead { capabilities, ..ConversationHistoryRead::blocked("busy") };
        if let Some(binding) = bound {
            busy.source_session_id = Some(binding.record.codex_session_id);
            busy.binding_generation = binding.record.history_generation;
        }
        busy
    }

    async fn inspect(&self, input: &ConversationHistoryScope, controller: Option<AbortController>) -> Res<ConversationHistoryRead> {
        let Inner { sessions, adapter, .. } = &*self.0;
        if !input.is_current().await? {
            return Ok(ConversationHistoryRead::unsupported());
        }
        let Some(binding) = sessions.get_history_binding(input).await? else { return Ok(ConversationHistoryRead::unsupported()) };
        let record = binding.record;
        if let Some(fence) = record.history_fence {
            return Ok(ConversationHistoryRead { pending_operation: Some(fence.operation_id), ..ConversationHistoryRead::blocked("outcome_unknown") });
        }
        let workspace_override = input.workspace(&record);
        // Some native reads load/replay a session. They must not race an owned
        // prompt even though they do not change its conversation history.
        let can_preview = adapter.supports(Method::GetHistoryPreview);
        let preview = input.history_preview && can_preview;
        let native = if preview {
            match adapter.get_history_preview(&record.codex_session_id, workspace_override.as_deref()) {
                Some(native) => native,
                None => return Ok(ConversationHistoryRead::unsupported()),
            }
        } else {
            let (reader, session) = (adapter.clone(), record.codex_session_id.clone());
            let state = HistoryStateInput {
                workspace_override: workspace_override.clone(),
                signal: controller.as_ref().map(AbortController::signal),
                allow_cached: can_preview,
            };
            self.idle_lock(Lock::Session(&record.codex_session_id), move || async move { reader.get_history_state(&session, state).await }, controller).await?
        };
        if native.head.is_none() && !(preview && native.fork.is_some()) {
            return Ok(ConversationHistoryRead {
                capabilities: Some(capabilities(&native)),
                ..ConversationHistoryRead::blocked(native.blocked.map_or("not_ready", |blocked| blocked.as_str()))
            });
        }
        let current = sessions.get_history_binding(input).await?.filter(|current| current.record.history_revision == record.history_revision);
        let Some(current) = current else { return Ok(ConversationHistoryRead::blocked("source_changed")) };
        if !input.is_current().await? {
            return Ok(ConversationHistoryRead::blocked("source_changed"));
        }
        let pending_operation = current.record.history_fence.map(|fence| fence.operation_id);
        let blocked = if pending_operation.is_some() {
            Some("outcome_unknown")
        } else if binding.shared {
            Some("shared_session")
        } else if (self.0.has_native_reader)(&record.codex_session_id) {
            Some("busy")
        } else if (self.0.has_side_reader)(&record.codex_session_id) {
            Some("side_session")
        } else {
            native.blocked.map(|blocked| blocked.as_str())
        };
        Ok(ConversationHistoryRead {
            supported: true,
            deferred: preview,
            revision: native.head.as_ref().filter(|_| !preview).map(|head| token(&record, head, workspace_override.as_deref())),
            capabilities: Some(capabilities(&native)),
            blocked: blocked.map(str::to_owned),
            pending_operation,
            binding_revision: record.history_revision.filter(|_| input.history_bound),
            source_session_id: Some(record.codex_session_id),
            binding_generation: record.history_generation,
            cached_while_pending: false,
        })
    }

    pub async fn apply(&self, input: &ConversationHistoryApply) -> HistoryNativeResult {
        let reject = HistoryNativeResult::rejected;
        if !self.supported() {
            return reject("unsupported");
        }
        let reserved = Rc::new(Cell::new(false));
        let (this, request, mark) = (self.clone(), input.clone(), reserved.clone());
        let work = move || async move {
            if !request.scope.is_current().await? {
                return Ok(reject("source_changed"));
            }
            let Some(binding) = this.0.sessions.get_history_binding(&request.scope).await? else { return Ok(reject("not_ready")) };
            if binding.record.history_fence.is_some() {
                return Ok(reject("outcome_unknown"));
            }
            if binding.shared {
                return Ok(reject("shared_session"));
            }
            let (inner, session) = (this.clone(), binding.record.codex_session_id.clone());
            this.idle_lock(Lock::Session(&session), move || async move { inner.apply_locked(&request, &binding.record, &mark).await }, None).await
        };
        match self.idle_lock(Lock::Conversation(&input.scope), work, None).await {
            Ok(result) => result,
            Err(_) if reserved.get() => HistoryNativeResult::unknown(),
            Err(error) => reject(match error.message() {
                "history_busy" => "busy",
                "history_source_changed" => "source_changed",
                "history_shared_session" => "shared_session",
                "history_outcome_pending" => "outcome_unknown",
                _ => "storage_unavailable",
            }),
        }
    }

    async fn apply_locked(&self, input: &ConversationHistoryApply, record: &SessionRecord, reserved: &Cell<bool>) -> Res<HistoryNativeResult> {
        let reject = |reason: &str| Ok(HistoryNativeResult::rejected(reason));
        let Inner { sessions, adapter, .. } = &*self.0;
        let session_id = record.codex_session_id.as_str();
        if (self.0.has_native_reader)(session_id) {
            return reject("busy");
        }
        if (self.0.has_side_reader)(session_id) {
            return reject("side_session");
        }
        let _release = match &self.0.claim {
            Some(claim) => match claim(session_id) {
                Some(release) => Release(Some(release)),
                None => return reject(if (self.0.has_side_reader)(session_id) { "side_session" } else { "busy" }),
            },
            None => Release(None),
        };
        let workspace_override = input.scope.workspace(record);
        let native =
            adapter.get_history_state(session_id, HistoryStateInput { workspace_override: workspace_override.clone(), ..HistoryStateInput::default() }).await?;
        if let Some(blocked) = native.blocked {
            return reject(blocked.as_str());
        }
        let Some(head) = &native.head else { return reject("not_ready") };
        if token(record, head, workspace_override.as_deref()) != input.expected_revision {
            return reject("source_changed");
        }
        let (action, can) = (input.action, capabilities(&native));
        let possible = match action {
            HistoryAction::Rewind => can.rewind && adapter.supports(Method::RewindHistory),
            HistoryAction::ForkWhole => adapter.supports(Method::ForkHistory) && can.fork,
            HistoryAction::ForkAnchor => adapter.supports(Method::ForkHistory) && can.anchored_fork,
        };
        if !possible {
            return reject("unsupported");
        }
        let anchor = if action.needs_anchor() {
            let usable = input.native_anchor.as_ref().and_then(parse_anchor).filter(|anchor| {
                anchor.session_id == session_id
                    && match action {
                        HistoryAction::Rewind => anchor.rewind,
                        _ => anchor.fork && anchor.fork_boundary.is_some(),
                    }
            });
            if usable.is_none() {
                return reject("anchor_unavailable");
            }
            usable
        } else {
            None
        };
        if !input.scope.is_current().await? {
            return reject("source_changed");
        }
        sessions.reserve_history(&input.scope, record.history_revision.as_deref().unwrap_or_default(), &input.operation_id).await?;
        reserved.set(true);
        // Recheck authorization after the durable reservation but before the
        // native boundary. An exact refusal can be safely finalized later.
        if !input.scope.is_current().await? {
            return reject("source_changed");
        }
        let change = HistoryChange { anchor: anchor.clone(), expected_head: Some(native.head.clone()), workspace_override, signal: None };
        let result = match action {
            HistoryAction::Rewind => adapter.rewind_history(session_id, change).await?,
            _ => adapter.fork_history(session_id, change).await?,
        };
        let (destination, head, boundary, excluded) = match result {
            HistoryResult::Applied { session_id, head, boundary, excluded_input_ids } => (session_id, head, boundary, excluded_input_ids),
            HistoryResult::Rejected { reason, .. } => return reject(reason.as_str()),
            HistoryResult::Unknown { .. } => return Ok(HistoryNativeResult::unknown()),
        };
        let expected = match action {
            HistoryAction::Rewind => Some(HistoryBoundary::BeforeInput),
            HistoryAction::ForkAnchor => anchor.as_ref().and_then(|anchor| anchor.fork_boundary),
            HistoryAction::ForkWhole => Some(HistoryBoundary::Whole),
        };
        let removed = |id: Option<&String>| id.is_some_and(|id| excluded.as_ref().is_some_and(|list| list.contains(id)));
        let exact = Some(boundary) == expected
            && match action {
                HistoryAction::Rewind => removed(anchor.as_ref().map(|anchor| &anchor.input_id)) && destination == session_id,
                _ => !destination.is_empty() && destination != session_id,
            };
        if !exact {
            return Ok(HistoryNativeResult::unknown());
        }
        let translated = obj! {
            "outcome": "applied",
            "sourceSessionId": session_id,
            "destinationSessionId" ?: action.is_fork().then_some(destination),
            "nativeHead" ?: head,
            "excludedNativeInputIds" ?: excluded,
            "forkBoundary" ?: (boundary != HistoryBoundary::Whole).then(|| boundary.as_str()),
        };
        // An answer the protocol cannot carry proves nothing.
        let parsed = history_native_result_schema().ok(&translated).and_then(|value| serde_json::from_value(value).ok());
        Ok(parsed.unwrap_or_else(HistoryNativeResult::unknown))
    }

    /// Answers the resulting revision of the source conversation.
    pub async fn finalize(&self, input: &ConversationHistoryFinalize) -> Res<String> {
        let outcome = input.result.outcome;
        if outcome == HistoryOutcome::Unknown || (outcome == HistoryOutcome::Applied && !self.supported()) {
            return Err(session_history_pending_error());
        }
        if outcome == HistoryOutcome::Rejected && !self.0.sessions.supports_history() {
            return Ok(input.expected_revision.clone());
        }
        let (this, request) = (self.clone(), input.clone());
        self.idle_lock(Lock::Conversation(&input.scope), move || async move { this.finalize_locked(request).await }, None).await
    }

    async fn finalize_locked(&self, input: ConversationHistoryFinalize) -> Res<String> {
        let sessions = &self.0.sessions;
        let rejected = input.result.outcome == HistoryOutcome::Rejected;
        let binding = sessions.get_history_binding(&input.scope).await?;
        if !input.scope.is_current().await? {
            bail!("history_source_changed");
        }
        let Some(SessionHistoryBinding { record, .. }) = binding else {
            if rejected {
                return Ok(input.expected_revision);
            }
            bail!("history_source_changed");
        };
        if rejected {
            match &record.history_fence {
                Some(fence) if fence.operation_id == input.operation_id => sessions.release_history(&input.scope, &input.operation_id).await?,
                Some(_) => bail!("history_source_changed"),
                None => {}
            }
            return Ok(record.history_revision.unwrap_or_default());
        }
        if input.result.source_session_id.as_ref() != Some(&record.codex_session_id) {
            bail!("history_source_changed");
        }
        if input.action == HistoryAction::Rewind {
            let done = SessionHistoryFinalization { operation_id: input.operation_id, rewind: true, destination: None };
            return sessions.finalize_history(&input.scope, done).await;
        }
        let fork = input.result.destination_session_id.filter(|session| !session.is_empty());
        let (Some(target), Some(session_id)) = (input.destination, fork) else { bail!("history_destination_missing") };
        let workspace = input.scope.workspace(&record).filter(|workspace| !workspace.is_empty());
        let resume = workspace.map(|workspace_path| ResumeState {
            session_id: session_id.clone(),
            workspace_path,
            dir_name: record.resume_state().map(|resume| resume.dir_name.clone()).unwrap_or_default(),
            symlink_path: None,
        });
        let destination = SessionRecord {
            telegram_chat_id: target.chat_id,
            conversation_key: Some(target.conversation_key),
            codex_session_id: session_id,
            updated_at: tb_js::time::now_iso(),
            resume: Some(resume),
            ..SessionRecord::default()
        };
        sessions
            .finalize_history(&input.scope, SessionHistoryFinalization { operation_id: input.operation_id, rewind: false, destination: Some(destination) })
            .await
    }

    /// Fails with `history_busy` instead of waiting for another holder.
    async fn idle_lock<T, F, Fut>(&self, lock: Lock<'_>, task: F, snapshot: Option<AbortController>) -> Res<T>
    where
        T: 'static,
        F: FnOnce() -> Fut + 'static,
        Fut: Future<Output = Res<T>> + 'static,
    {
        let id = match lock {
            Lock::Session(id) => id.to_owned(),
            Lock::Conversation(scope) => {
                let namespace = self.0.sessions.get_lock_namespace().await?;
                bridge_conversation_lock_id(scope.chat_id, None, Some(&scope.conversation_key), namespace.as_deref())
            }
        };
        match snapshot {
            Some(controller) => with_bridge_history_snapshot_lock(&id, &controller, task).await,
            None => with_bridge_turn_lock(&id, task, busy_when_held(&AbortController::new())).await,
        }
    }
}

enum Lock<'a> {
    Conversation(&'a ConversationHistoryScope),
    Session(&'a str),
}

#[cfg(test)]
#[path = "conversation_history_tests.rs"]
mod tests;
