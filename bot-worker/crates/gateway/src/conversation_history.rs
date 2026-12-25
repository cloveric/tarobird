//! `src/gateway/conversation-history.ts`
use std::rc::Rc;

use tb_core_api::{Bridge, CoreChannel, HistoryApply, HistoryDestination, HistoryFinalize, HistoryScope, ServiceRuntime, SharedMap};
use tb_engine_api::IsCurrentSession;
use tb_js::json::{ValueExt, stringify};
use tb_js::promise::{LocalFuture, spawn_quiet};
use tb_js::string::trim;
use tb_js::{JsError, Promise, Res, Value, bail, json, obj, path, schema, time, z};
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};
use tb_protocol::conversation_history::{
    CONVERSATION_HISTORY_CAPABILITY, history_action_schema, history_internal_snapshot_schema, history_native_result_schema,
};
use tb_protocol::index::{id_schema, json_schema};
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};

use crate::app_tool_registration::{capture_app_tool_version, inherit_app_tool_version};
use crate::channel::GatewayChannel;
use crate::receipts::{Authorize, Receipt, ReceiptResult, Receipts};
use tb_config::instance_config::{ReadOptions, read_validated_config_file};
use tb_runtime::timeline_events::append_timeline_event_best_effort;

schema! {
    fn snapshot_read_schema() = history_internal_snapshot_schema().extend([("cachedWhilePending", z::literal(true).optional())]);
    fn read_schema() = z::object([("userId", id_schema()), ("botId", id_schema()), ("conversationId", id_schema())]).strict();
    fn snapshot_request() = read_schema().extend([("preview", z::literal(true).optional()), ("bound", z::literal(true).optional())]);
    fn apply_schema() = read_schema().extend([
        ("operationId", id_schema()),
        ("expectedRevision", id_schema()),
        ("action", history_action_schema()),
        ("nativeAnchor", z::json().optional()),
        ("anchorGeneration", id_schema().optional()),
        ("anchorSessionId", z::string().min(1).max(4096).optional()),
    ])
    .strict();
    fn command_schema() = apply_schema().strip();
    fn finalize_schema() =
        apply_schema().extend([("result", history_native_result_schema()), ("destinationConversationId", id_schema().optional())]).strict();
    fn reservation_schema() = z::object([
        ("identity", z::string()),
        ("workspaceOverride", z::string().optional()),
        ("workspaceUnreadable", z::literal(true).optional()),
    ])
    .strict();
    fn tools_schema() =
        z::object([("sourceSessionId", z::string().min(1).max(4096)), ("toolVersion", z::string().min(1).max(256).nullable())]).strict();
    fn permission_schema() = z::object([("allowed", z::boolean())]).strict();
}

/// Native snapshot reads slower than this are recorded in the timeline.
const HISTORY_READ_LOG_AFTER_MS: f64 = 1_000.0;

/// Gives history work the native reader an optional title summary may hold:
/// `(work, blocked, snapshot)`, see `GatewayTitleSummary::with_foreground`.
/// Without the reader the answer is `blocked()` and `work` never starts.
pub type PrioritizeHistory = Rc<dyn Fn(LocalFuture<'static, Res<Value>>, Box<dyn FnOnce() -> Res<Value>>, bool) -> LocalFuture<'static, Res<Value>>>;

struct Inner {
    bridge: Bridge,
    channel: GatewayChannel,
    runtime: ServiceRuntime,
    state_dir: String,
    bot_id: String,
    side_busy: Rc<dyn Fn(&str) -> bool>,
    prioritize: Option<PrioritizeHistory>,
    receipts: Receipts,
    idle_reads: SharedMap<Promise<Value>>,
}

/// The calls `history.*` of the Hub.
#[derive(Clone)]
pub struct GatewayConversationHistory(Rc<Inner>);

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.str_prop(key).unwrap_or_default()
}

fn unknown() -> Value {
    json!({ "outcome": "unknown", "reason": "uncertain" })
}

fn rejected(reason: &str) -> Value {
    json!({ "outcome": "rejected", "reason": reason })
}

/// The stored result of an operation that has certainly finished.
fn finished(receipt: Option<Receipt>) -> Option<Value> {
    match receipt? {
        Receipt { complete: true, result: Some(ReceiptResult::Done(result)), .. } => result.or(Some(Value::Null)),
        _ => None,
    }
}

fn authorize(allowed: &IsCurrentSession) -> Authorize {
    let allowed = allowed.clone();
    Rc::new(move || {
        let allowed = allowed.clone();
        Box::pin(async move { if allowed().await? { Ok(()) } else { Err(JsError::new("history_forbidden")) } })
    })
}

impl GatewayConversationHistory {
    /// `side_busy`: whether a side session uses the conversation's native
    /// session.
    pub fn new(
        bridge: Bridge,
        channel: GatewayChannel,
        runtime: ServiceRuntime,
        state_dir: &str,
        bot_id: &str,
        side_busy: Rc<dyn Fn(&str) -> bool>,
        prioritize: Option<PrioritizeHistory>,
    ) -> Self {
        let receipts = Receipts::new(state_dir);
        let (state_dir, bot_id) = (state_dir.to_owned(), bot_id.to_owned());
        Self(Rc::new(Inner { bridge, channel, runtime, state_dir, bot_id, side_busy, prioritize, receipts, idle_reads: SharedMap::new() }))
    }

    pub async fn call(&self, method: &str, raw: Value) -> Res<Value> {
        let request = match method {
            "history.snapshot" => snapshot_request(),
            "history.finalize" => finalize_schema(),
            _ => apply_schema(),
        }
        .parse(&raw)?;
        let request = Rc::new(request);
        let authorized: IsCurrentSession = {
            let (history, request) = (self.clone(), request.clone());
            Rc::new(move || {
                let (history, request) = (history.clone(), request.clone());
                Box::pin(async move { Ok(history.is_authorized(&request).await) })
            })
        };
        if !authorized().await? {
            bail!("history_forbidden");
        }
        let work = {
            let (history, method) = (self.clone(), method.to_owned());
            async move { history.run_authorized(&method, request, authorized).await }
        };
        let Some(prioritize) = self.0.prioritize.as_ref().filter(|_| method != "history.receipt") else { return work.await };
        let blocked = match method {
            "history.snapshot" => Ok(json!({ "supported": true, "blocked": "side_session" })),
            "history.apply" => Ok(rejected("side_session")),
            _ => Err(JsError::new("history_side_session")),
        };
        prioritize(Box::pin(work), Box::new(move || blocked), method == "history.snapshot").await
    }

    async fn is_authorized(&self, request: &Value) -> bool {
        let Inner { channel, bot_id, .. } = &*self.0;
        if request.str_prop("botId") != Some(bot_id) || !channel.transport().supports(CONVERSATION_HISTORY_CAPABILITY) {
            return false;
        }
        let ask = obj! {
            "userId" ?: request.prop("userId"),
            "conversationId" ?: request.prop("conversationId"),
            "operationId" ?: request.prop("operationId"),
        };
        let answer = channel.transport().request_live("history.authorize", ask, None).await;
        answer.and_then(|answer| permission_schema().parse(&answer)).is_ok_and(|answer| answer["allowed"] == true)
    }

    fn busy(&self, conversation_id: &str, key: &str) -> bool {
        let Inner { runtime, channel, .. } = &*self.0;
        runtime.chat_queue.is_busy(key)
            || runtime.active_runs.has(key)
            || runtime.concurrent_runs.get(key).is_some_and(|runs| !runs.is_empty())
            || runtime.pending_batches.has(key)
            || runtime
                .pending_approvals
                .values()
                .iter()
                .any(|approval| approval.conversation_key.as_deref() == Some(key) || approval.chat_id == conversation_id)
            || channel.is_conversation_processing(conversation_id)
    }

    /// The folder of the conversation, or the Bot's. A legacy global resume
    /// belongs to one conversation only: its scoped fallback is resolved by the
    /// controller, not copied into every request.
    async fn workspace(&self, conversation_id: &str) -> Res<Option<String>> {
        let Inner { channel, state_dir, .. } = &*self.0;
        let config = read_validated_config_file(&path::join(&[state_dir, "config.json"]), ReadOptions::execution()).await?;
        let given = |workspace: Option<&str>| workspace.map(trim).filter(|workspace| !workspace.is_empty()).map(str::to_owned);
        let own = channel.conversation_workspace(conversation_id).await?;
        Ok(given(own.as_deref()).or_else(|| given(config.get("workspacePath").and_then(Value::as_str))))
    }

    async fn run_authorized(&self, method: &str, request: Rc<Value>, authorized: IsCurrentSession) -> Res<Value> {
        let conversation_key = build_core_conversation_key(text(&request, "conversationId"), None);
        let scope = HistoryScope {
            chat_id: stable_core_numeric_id(&conversation_key),
            conversation_key,
            is_current_session: Some(authorized.clone()),
            ..HistoryScope::default()
        };
        if method == "history.snapshot" {
            return self.snapshot(&request, scope, authorized).await;
        }
        let command = Rc::new(command_schema().parse(&request)?);
        let key = format!("history:{}:{}", text(&command, "userId"), text(&command, "operationId"));
        match method {
            "history.receipt" => self.receipt(&key, &command, &authorized).await,
            "history.finalize" => self.finalize(&key, &command, &request, scope, &authorized).await,
            "history.apply" => self.apply(&key, command, scope, &authorized).await,
            _ => bail!("history_method_unsupported"),
        }
    }

    async fn read_snapshot(self, scope: HistoryScope, turn_pending: bool) -> Res<Value> {
        let started_at = time::monotonic_ms();
        let (chat_id, conversation_key) = (scope.chat_id, scope.conversation_key.clone());
        let read = self.0.bridge.get_conversation_history(scope, turn_pending).await.and_then(|read| snapshot_read_schema().parse(&read));
        let elapsed = time::monotonic_ms() - started_at;
        if turn_pending || elapsed >= HISTORY_READ_LOG_AFTER_MS {
            let outcome = match &read {
                Ok(read) if read.str_prop("revision").is_some() => "read",
                Ok(read) => read.str_prop("blocked").unwrap_or("unavailable"),
                Err(_) => "error",
            };
            let metadata = obj! {
                "source": "gateway.history",
                "turnPending": turn_pending,
                "durationMs": elapsed.round() as i64,
                "failureCategory" ?: read.is_err().then_some("snapshot_read_failed"),
            };
            // Use an event type understood by 1.6.0 when it reopens this log.
            self.record(TimelineEventType::EngineEvent, conversation_key, chat_id, outcome, "history.snapshot", metadata).await;
        }
        read
    }

    async fn record(&self, kind: TimelineEventType, conversation_key: String, chat_id: i64, outcome: &str, detail: &str, metadata: Value) {
        let event = TimelineEvent {
            channel: Some(TimelineChannel::Gateway),
            conversation_key: Some(conversation_key),
            chat_id: Some(chat_id),
            outcome: Some(outcome.to_owned()),
            detail: Some(detail.to_owned()),
            metadata: metadata.as_object().cloned(),
            ..TimelineEvent::new(kind)
        };
        append_timeline_event_best_effort(&self.0.state_dir, event, "history timeline event").await;
    }

    /// A menu-open read and an activity-driven refresh may arrive together.
    /// Share only the in-flight idle read, scoped to the owner and workspace.
    fn read_idle(&self, user_id: &str, scope: &HistoryScope) -> Promise<Value> {
        let HistoryScope { conversation_key, workspace_override, history_preview, history_bound, .. } = scope;
        let key = stringify(&(user_id, conversation_key, workspace_override, history_preview, history_bound));
        let reads = &self.0.idle_reads;
        if let Some(existing) = reads.get(&key) {
            return existing;
        }
        let (history, scope, finished, own) = (self.clone(), scope.clone(), reads.clone(), key.clone());
        let read = Promise::start(async move {
            let read = history.read_snapshot(scope, false).await;
            finished.delete(&own);
            read
        });
        if !read.is_settled() {
            reads.set(key, read.clone());
        }
        read
    }

    async fn snapshot(&self, request: &Value, mut scope: HistoryScope, authorized: IsCurrentSession) -> Res<Value> {
        let (conversation_id, user_id) = (text(request, "conversationId"), text(request, "userId"));
        scope.history_preview = request.prop("preview").is_some();
        scope.history_bound = request.prop("bound").is_some();
        scope.workspace_override = self.workspace(conversation_id).await?;
        let key = scope.conversation_key.clone();
        let busy = || self.busy(conversation_id, &key);
        let side_busy = || (self.0.side_busy)(conversation_id);
        // Cached answers while a turn is queued or running avoid the turn lock.
        // If it drained during the read, finish this request with one idle read.
        // The App may already have received its final activity update.
        let mut read = if busy() { self.clone().read_snapshot(scope.clone(), true).await? } else { self.read_idle(user_id, &scope).await? };
        if !authorized().await? {
            bail!("history_forbidden");
        }
        if read.prop("cachedWhilePending").is_some() && !busy() && !side_busy() {
            read = self.read_idle(user_id, &scope).await?;
            if !authorized().await? {
                bail!("history_forbidden");
            }
        }
        if let Value::Object(result) = &mut read {
            result.shift_remove("cachedWhilePending");
            let blocked = if busy() { Some("busy") } else { side_busy().then_some("side_session") };
            if let Some(blocked) = blocked {
                result.insert("blocked".to_owned(), blocked.into());
            }
        }
        json_schema().parse(&read)
    }

    async fn receipt(&self, key: &str, command: &Value, authorized: &IsCurrentSession) -> Res<Value> {
        let receipts = &self.0.receipts;
        // Do not call run(): even its interrupted-state rewrite is not a read.
        let stored = finished(receipts.inspect(&format!("{key}:identity")).await?).filter(ValueExt::truthy);
        let Some(stored) = stored else { return Ok(json!({})) };
        if reservation_schema().parse(&stored)?.str_prop("identity") != Some(&stringify(command)) {
            return Ok(json!({}));
        }
        let receipt = receipts.inspect(&format!("{key}:native")).await?;
        authorize(authorized)().await?;
        Ok(match finished(receipt) {
            Some(result) => json!({ "result": history_native_result_schema().parse(&result)? }),
            None => json!({}),
        })
    }

    async fn finalize(&self, key: &str, command: &Value, request: &Value, mut scope: HistoryScope, authorized: &IsCurrentSession) -> Res<Value> {
        let Inner { receipts, state_dir, bridge, .. } = &*self.0;
        let native = format!("{key}:native");
        let reservation = finished(receipts.inspect(&format!("{key}:identity")).await?);
        let receipt = finished(receipts.inspect(&native).await?);
        let reservation = reservation.map(|reservation| reservation_schema().parse(&reservation)).transpose()?;
        let confirmed = receipt.map(|result| history_native_result_schema().parse(&result)).transpose()?;
        let result = &request["result"];
        // The Hub releases an operation left unconfirmed past its time as a
        // rejection, without a matching receipt; never one still running here.
        let releasing = text(result, "outcome") == "rejected" && confirmed.as_ref().is_none_or(|confirmed| text(confirmed, "outcome") == "unknown");
        if releasing && receipts.is_running(&native) {
            bail!("history_operation_running");
        }
        let conflict = match &reservation {
            Some(reservation) => text(reservation, "identity") != stringify(command),
            None => !releasing,
        };
        if conflict {
            bail!("history_request_conflict");
        }
        scope.workspace_override = reservation.as_ref().and_then(reserved_workspace);
        if !releasing && confirmed.is_none_or(|confirmed| stringify(&confirmed) != stringify(result)) {
            bail!("history_receipt_unconfirmed");
        }
        let action = &command["action"];
        if text(action, "kind") == "fork" && text(result, "outcome") == "applied" {
            let Some(saved) = finished(receipts.inspect(&format!("{key}:app-tools")).await?) else { bail!("history_app_tools_unconfirmed") };
            let tools = tools_schema().parse(&saved)?;
            let (source, destination) = (tools.str_prop("sourceSessionId"), result.str_prop("destinationSessionId"));
            let Some(destination) = destination.filter(|_| source == result.str_prop("sourceSessionId") && source != destination) else {
                bail!("history_app_tools_conflict");
            };
            authorize(authorized)().await?;
            inherit_app_tool_version(state_dir, destination, tools.str_prop("toolVersion")).await?;
        }
        authorize(authorized)().await?;
        // Local binding CAS is retryable; this path has no native mutation call.
        let destination = request.str_prop("destinationConversationId").map(|id| {
            let conversation_key = build_core_conversation_key(id, None);
            HistoryDestination { conversation_id: id.to_owned(), chat_id: stable_core_numeric_id(&conversation_key), conversation_key }
        });
        let input = HistoryFinalize {
            scope,
            operation_id: text(command, "operationId").to_owned(),
            expected_revision: text(command, "expectedRevision").to_owned(),
            action: action.clone(),
            result: result.clone(),
            destination,
        };
        Ok(json!({ "revision": bridge.finalize_conversation_history(input).await? }))
    }

    async fn apply(&self, key: &str, command: Rc<Value>, mut scope: HistoryScope, authorized: &IsCurrentSession) -> Res<Value> {
        let receipts = &self.0.receipts;
        let identity = stringify(&*command);
        let reserve = {
            let (history, command, identity) = (self.clone(), command.clone(), identity.clone());
            async move {
                Ok(match history.workspace(text(&command, "conversationId")).await {
                    Ok(workspace) => obj! { "identity": identity, "workspaceOverride" ?: workspace },
                    Err(_) => json!({ "identity": identity, "workspaceUnreadable": true }),
                })
            }
        };
        let allowed = authorize(authorized);
        let reservation = receipts.run_with(&format!("{key}:identity"), reserve, 0, Some(allowed.clone())).await?;
        let ReceiptResult::Done(reservation) = reservation else { return Ok(unknown()) };
        let reservation = reservation_schema().parse(&reservation.unwrap_or_default())?;
        if text(&reservation, "identity") != identity {
            return Ok(unknown());
        }
        // Finish a confirmed fork in the directory used for its native creation,
        // even after restart or a later change to the Bot's workspace setting.
        scope.workspace_override = reserved_workspace(&reservation);
        let (chat_id, conversation_key) = (scope.chat_id, scope.conversation_key.clone());
        let change = {
            let (history, command, allowed, key) = (self.clone(), command.clone(), allowed.clone(), key.to_owned());
            let unreadable = reservation.prop("workspaceUnreadable").is_some();
            async move { if unreadable { Ok(rejected("storage_unavailable")) } else { history.change(&key, &command, scope, allowed).await } }
        };
        let receipt = receipts.run_with(&format!("{key}:native"), change, 0, Some(allowed)).await?;
        let (result, failure) = match receipt {
            ReceiptResult::Done(result) => (history_native_result_schema().parse(&result.unwrap_or_default())?, None),
            ReceiptResult::Failed => (unknown(), Some("operation_failed")),
            ReceiptResult::Interrupted => (unknown(), Some("operation_interrupted")),
        };
        let action = &command["action"];
        let kind = text(action, "kind");
        let metadata = obj! {
            "source": "gateway.history",
            "operationId" ?: command.prop("operationId"),
            "scope" ?: action.prop("scope").filter(|_| kind == "fork"),
            "reason" ?: result.prop("reason"),
            "receipt" ?: failure,
        };
        let detail = format!("history.{kind}");
        self.record(TimelineEventType::CommandHandled, conversation_key, chat_id, text(&result, "outcome"), &detail, metadata).await;
        // Publication is replayable evidence. Persist it before returning, but do
        // not await the Hub response in the RPC frame chain.
        let told = obj! { "operationId" ?: command.prop("operationId"), "result": result.clone() };
        let publication = self.0.channel.transport().enqueue("history.result", told)?;
        spawn_quiet(publication.response);
        publication.persisted.await?;
        json_schema().parse(&result)
    }

    /// The native mutation, at most once.
    async fn change(&self, key: &str, command: &Value, scope: HistoryScope, allowed: Authorize) -> Res<Value> {
        let Inner { bridge, channel, state_dir, receipts, .. } = &*self.0;
        let conversation_id = text(command, "conversationId");
        if self.busy(conversation_id, &scope.conversation_key) {
            return Ok(rejected("busy"));
        }
        if (self.0.side_busy)(conversation_id) {
            return Ok(rejected("side_session"));
        }
        if !channel.can_steer_conversation(conversation_id).await? {
            return Ok(rejected("binding_pending"));
        }
        let snapshot = history_internal_snapshot_schema().parse(&bridge.get_conversation_history(scope.clone(), false).await?)?;
        if let Some(blocked @ ("busy" | "side_session")) = snapshot.str_prop("blocked") {
            return Ok(rejected(blocked));
        }
        let source = snapshot.str_prop("sourceSessionId");
        let generation = command.str_prop("anchorGeneration");
        if generation.is_some() && (snapshot.str_prop("bindingGeneration") != generation || source != command.str_prop("anchorSessionId")) {
            return Ok(rejected("source_changed"));
        }
        let ask = obj! {
            "userId" ?: command.prop("userId"),
            "conversationId" ?: command.prop("conversationId"),
            "operationId" ?: command.prop("operationId"),
            "purpose": "apply",
        };
        let permission = permission_schema().parse(&*channel.transport().request_live("history.authorize", ask, None).await?)?;
        if permission["allowed"] != true {
            return Ok(unknown());
        }
        if text(&command["action"], "kind") == "fork" {
            let Some(source) = source else { return Ok(rejected("not_ready")) };
            // Native Codex forks inherit the source's frozen dynamic definitions.
            // Persist their local version before native mutation; restart/finalize
            // must never substitute today's definitions or a later source record.
            let (state_dir, session) = (state_dir.clone(), source.to_owned());
            let capture = async move {
                let version = capture_app_tool_version(&state_dir, &session).await?;
                Ok(json!({ "sourceSessionId": session, "toolVersion": version }))
            };
            let tools = receipts.run_with(&format!("{key}:app-tools"), capture, 0, Some(allowed)).await?;
            let ReceiptResult::Done(tools) = tools else { return Ok(rejected("storage_unavailable")) };
            if tools_schema().parse(&tools.unwrap_or_default())?.str_prop("sourceSessionId") != Some(source) {
                return Ok(rejected("source_changed"));
            }
        }
        let input = HistoryApply {
            scope,
            operation_id: text(command, "operationId").to_owned(),
            expected_revision: text(command, "expectedRevision").to_owned(),
            action: command["action"].clone(),
            native_anchor: command.prop("nativeAnchor").filter(|anchor| anchor.truthy()).cloned(),
        };
        let applied = bridge.apply_conversation_history(input).await;
        Ok(applied.and_then(|result| history_native_result_schema().parse(&result)).unwrap_or_else(|_| unknown()))
    }
}

fn reserved_workspace(reservation: &Value) -> Option<String> {
    reservation.str_prop("workspaceOverride").filter(|workspace| !workspace.is_empty()).map(str::to_owned)
}
