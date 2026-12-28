//! One conversation turn, from the access check to the engine's answer.
use tb_engine_api::{EngineStreamEvent, EventSink, HistoryAnchor, UserMessageInput, errors};
use tb_engine_kit::task_input::bind_task_event_sink;
use tb_engine_kit::turn_retry::RetryMode;
use tb_js::json::stringify;
use tb_js::{AbortSignal, Promise, Snapshot, obj};
use tb_protocol::run_tools::{ToolAction, run_tool_action};
use tb_state::conversation_history::native_history_anchor;
use tokio::time::Instant;

use super::ownership::Ownership;
use super::*;
use crate::engine_recovery::{
    ENGINE_RECOVERY_CONTINUATION, Progress, RecoveryOptions, RuntimeBudget, UnconfirmedReason, recover_engine_turn, recovery_unconfirmed,
};

fn should_disable_runtime_timeout(text: &str) -> bool {
    let normalized = text.to_lowercase();
    ["不设超时", "无超时", "不要超时"].iter().any(|keyword| text.contains(keyword))
        || ["no timeout", "disable timeout", "without timeout"].iter().any(|keyword| normalized.contains(keyword))
}

/// What this turn has observed of its engine, and what it has bound.
struct Turn {
    bridge: EngineBridge,
    input: TurnInput,
    scope: ConversationScope,
    scope_lock_id: String,
    ownership: Rc<Ownership>,
    text: RefCell<String>,
    files: RefCell<Vec<String>>,
    continuation: Cell<bool>,
    native_session_id: RefCell<String>,
    /// Set only while the turn runs: the report leads back to this turn.
    report_progress: RefCell<Option<Progress>>,
    attempt_session_id: RefCell<Option<String>>,
    attempt_has_output: Cell<bool>,
    unfinished_agents: RefCell<HashSet<String>>,
    unfinished_background: RefCell<HashSet<String>>,
    /// In the order of their start; a call without an id has no key.
    unfinished_tools: RefCell<Vec<(Option<String>, String)>>,
    disable_runtime_timeout: bool,
    native_started_at: Cell<Option<Instant>>,
    bound_session_id: RefCell<Option<String>>,
    pending_session_binds: RefCell<Vec<(String, Promise<()>)>>,
    history_observer_open: Cell<bool>,
    history_attempt: Cell<u32>,
    history_publications: RefCell<Vec<(String, Promise<()>)>>,
}

fn is_text(text: &str) -> bool {
    !trim(text).is_empty()
}

fn is_output(event: &EngineStreamEvent) -> bool {
    use EngineStreamEvent as E;
    match event {
        E::AssistantText(text) | E::Thinking(text) => is_text(&text.text),
        E::ToolUse(_)
        | E::ToolResult(_)
        | E::ToolProgress(_)
        | E::PermissionRequest(_)
        | E::UserInputRequest { .. }
        | E::BackgroundTaskStarted { .. }
        | E::Result(_) => true,
        _ => false,
    }
}

/// Events that arrive before the engine has taken the user's input.
fn precedes_input(event: &EngineStreamEvent) -> bool {
    use EngineStreamEvent as E;
    matches!(event, E::EngineRetry { .. } | E::Session { .. } | E::BackgroundReviewWait { .. } | E::NativeInputWait { .. } | E::ContextCompaction { .. })
}

impl Turn {
    async fn bind_engine_session(self: &Rc<Self>, session_id: &str) -> Res {
        if self.bound_session_id.borrow().as_deref() == Some(session_id) {
            return Ok(());
        }
        let existing = self.pending_session_binds.borrow().iter().find(|(id, _)| id == session_id).map(|(_, bind)| bind.clone());
        if let Some(existing) = existing {
            return existing.await;
        }
        let (turn, id) = (self.clone(), session_id.to_owned());
        let bind = Promise::start(async move {
            let bound = turn.bridge.sessions().bind_session(&turn.scope, &id).await;
            if bound.is_ok() {
                *turn.bound_session_id.borrow_mut() = Some(id.clone());
            }
            turn.pending_session_binds.borrow_mut().retain(|(pending, _)| *pending != id);
            bound
        });
        if !bind.is_settled() {
            self.pending_session_binds.borrow_mut().push((session_id.to_owned(), bind.clone()));
        }
        bind.await
    }

    /// Records that this turn's own message can later be rewound or forked.
    async fn publish_history_anchor(self: Rc<Self>, anchor: HistoryAnchor) -> Res {
        self.bind_engine_session(&anchor.session_id).await?;
        let (Some(conversation_key), Some(message_id), Some(publish)) =
            (&self.input.conversation_key, &self.input.history_input_message_id, &self.input.on_history_anchor)
        else {
            return Ok(());
        };
        let scope = ConversationHistoryScope { chat_id: self.input.chat_id, conversation_key: conversation_key.clone(), ..ConversationHistoryScope::default() };
        let Some(binding) = self.bridge.sessions().get_history_binding(&scope).await? else { return Ok(()) };
        let present = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
        let (Some(generation), Some(revision)) = (present(&binding.record.history_generation), present(&binding.record.history_revision)) else {
            return Ok(());
        };
        if binding.record.codex_session_id != anchor.session_id {
            return Ok(());
        }
        publish(obj! {
            "messageId": message_id.as_str(),
            "sessionId": anchor.session_id.as_str(),
            "bindingGeneration": generation,
            "revision": revision,
            "nativeAnchor": serde_json::to_value(&anchor)?,
        })
        .await
    }

    fn observe(&self, event: &EngineStreamEvent) {
        use EngineStreamEvent as E;
        match event {
            E::SubagentActivity { kind, terminal, agent_id, .. } => {
                if kind == "completed" || (kind == "interrupted" && *terminal == Some(true)) {
                    self.unfinished_agents.borrow_mut().remove(agent_id);
                } else {
                    // An interrupt request alone is not a terminal receipt.
                    self.unfinished_agents.borrow_mut().insert(agent_id.clone());
                }
            }
            E::BackgroundTaskStarted { task_id, .. } => {
                self.unfinished_background.borrow_mut().insert(task_id.clone());
            }
            E::BackgroundTaskFinished { task_id, .. } => {
                self.unfinished_background.borrow_mut().remove(task_id);
            }
            E::ToolUse(tool) if run_tool_action(&tool.tool_name, None) != ToolAction::Plan => {
                let mut tools = self.unfinished_tools.borrow_mut();
                match tools.iter_mut().find(|(id, _)| id.is_some() && *id == tool.tool_use_id) {
                    Some((_, name)) => name.clone_from(&tool.tool_name),
                    None => tools.push((tool.tool_use_id.clone(), tool.tool_name.clone())),
                }
            }
            E::ToolResult(result) => {
                let mut tools = self.unfinished_tools.borrow_mut();
                if let Some(id) = result.tool_use_id.as_ref().filter(|id| !id.is_empty()) {
                    tools.retain(|(known, _)| known.as_ref() != Some(id));
                } else {
                    let named = result.tool_name.as_ref().filter(|name| !name.is_empty());
                    let mut candidates = tools.iter().enumerate().filter(|(_, (_, name))| named.is_none_or(|wanted| wanted == name)).map(|(index, _)| index);
                    if let (Some(index), None) = (candidates.next(), candidates.next()) {
                        tools.remove(index);
                    }
                }
            }
            E::Session { session_id: Some(session_id) } if !session_id.is_empty() => {
                *self.attempt_session_id.borrow_mut() = Some(session_id.clone());
                self.ownership.own(session_id);
            }
            _ => {}
        }
        if is_output(event) {
            self.attempt_has_output.set(true);
        }
    }

    /// A native engine can accept the provisional ID as its durable ID (Harness
    /// does). Persist that confirmation too, otherwise the conversation stays
    /// absent from session state, backups and runtime controls despite real turns.
    async fn handle_engine_event(self: Rc<Self>, event: EngineStreamEvent, anchor_attempt: Option<u32>) -> Res {
        let input = &self.input;
        let observes_anchor = self.history_observer_open.get()
            && anchor_attempt == Some(self.history_attempt.get())
            && !self.continuation.get()
            && input.history_input_message_id.as_ref().is_some_and(|id| !id.is_empty())
            && input.on_history_anchor.is_some()
            && input.session_id_override.is_none()
            && input.conversation_key.as_ref().is_some_and(|key| !key.is_empty())
            && self.bridge.sessions().supports_history();
        if observes_anchor && let Some(anchor) = native_history_anchor(&event) {
            let key = stringify(&[&anchor.session_id, &anchor.input_id]);
            let known = self.history_publications.borrow().iter().find(|(published, _)| *published == key).map(|(_, publication)| publication.clone());
            let publication = known.unwrap_or_else(|| {
                let turn = self.clone();
                let publication = Promise::start(async move {
                    if turn.clone().publish_history_anchor(anchor).await.is_err() {
                        turn.bridge.record_error(&JsError::new("history_anchor_not_recorded"), &TelemetryTags::new()).await;
                    }
                    Ok(())
                });
                self.history_publications.borrow_mut().push((key, publication.clone()));
                publication
            });
            return publication.await;
        }
        self.observe(&event);
        // Native adapters do not await observers between stream fragments. Start
        // delivery without waiting for recovery bookkeeping: otherwise standalone
        // whitespace, tool progress and results can overtake useful output.
        let useful = match &event {
            EngineStreamEvent::AssistantText(text) => is_text(&text.text),
            EngineStreamEvent::ToolUse(_) | EngineStreamEvent::ToolResult(_) => true,
            _ => false,
        };
        // The report may call the observer, so it must not run inside the borrow.
        let report = if useful { self.report_progress.borrow().clone() } else { None };
        let progress = report.map(|report| report());
        let turn = self.clone();
        let deliver = async move {
            if let EngineStreamEvent::Session { session_id: Some(session_id) } = &event
                && !session_id.is_empty()
                && turn.input.session_id_override.is_none()
            {
                turn.bind_engine_session(session_id).await?;
            }
            match &turn.input.on_engine_event {
                Some(observe) => observe(event).await,
                None => Ok(()),
            }
        };
        match progress {
            Some(progress) => tokio::try_join!(progress, Promise::start(deliver)).map(|_| ()),
            None => deliver.await,
        }
    }

    fn event_sink(self: &Rc<Self>, anchor_attempt: Option<u32>) -> EventSink {
        let turn = self.clone();
        Rc::new(move |event| Promise::start(turn.clone().handle_engine_event(event, anchor_attempt)))
    }

    /// The events of one call to the adapter.
    fn attempt_sink(self: &Rc<Self>, anchor_attempt: u32) -> EventSink {
        let turn = self.clone();
        let sink: EventSink = Rc::new(move |event| {
            if !precedes_input(&event)
                && let Some(committed) = &turn.input.on_engine_input_committed
            {
                committed();
            }
            Promise::start(turn.clone().handle_engine_event(event, Some(anchor_attempt)))
        });
        bind_task_event_sink(sink, self.input.task_input_message_id.as_deref())
    }

    fn message(self: &Rc<Self>, fresh: bool, anchor_attempt: u32, signal: Option<AbortSignal>) -> UserMessageInput {
        let (input, options) = (&self.input, &self.bridge.0.options);
        let continuation = self.continuation.get();
        let guidance = options.bot_instructions_path.as_deref().map(bot_instructions_guidance);
        let runtime = options.runtime_instructions.as_ref().and_then(|read| read());
        // Only the first attempt may be refused or rolled back by the Host.
        let first = fresh && !continuation;
        UserMessageInput {
            input_owner_key: Some(self.scope_lock_id.clone()),
            teamwork_background_artifact_signal: input.teamwork_background_artifact_signal.clone(),
            native_review_admission: input.native_review_admission && first,
            native_input: input.native_input.clone().filter(|_| input.native_review_admission && first),
            text: self.text.borrow().clone(),
            // A recovery continuation is the Host's own prompt, not something the owner typed.
            authored_text: input.authored_text.clone().filter(|_| !continuation),
            files: self.files.borrow().clone(),
            locale: input.locale,
            instructions: sections([runtime.as_deref().map(trim), input.instructions.as_deref().map(trim)]),
            turn_instructions: sections([guidance.as_deref(), input.turn_instructions.as_deref()]),
            await_background_answer: input.await_background_answer,
            app_platform_tools: input.app_platform_tools.clone().map(|tools| match &guidance {
                Some(guidance) => with_bot_file_guidance(tools, guidance),
                None => tools,
            }),
            on_progress: input.on_progress.clone(),
            on_approval_request: input.on_approval_request.clone(),
            on_engine_event: Some(self.attempt_sink(anchor_attempt)),
            on_native_goal: input.on_native_goal.clone(),
            on_live_goal: input.on_live_goal.clone(),
            request_output_dir: input.request_output_dir.clone(),
            workspace_override: input.workspace_override.clone(),
            extra_workspaces: input.extra_workspaces.clone(),
            extra_env: input.extra_env.clone().filter(|_| self.bridge.adapter().supports_turn_scoped_env()),
            abort_signal: signal,
            disable_runtime_timeout: self.disable_runtime_timeout,
            engine_recovery_continuation: continuation,
            assert_before_child_spawn: input.assert_before_child_spawn.clone().filter(|_| first),
            assert_before_input_commit: input.assert_before_input_commit.clone().filter(|_| first),
            on_pre_input_startup_failure: input.on_pre_input_startup_failure.clone().filter(|_| first),
            on_engine_input_committed: input.on_engine_input_committed.clone(),
            engine_override: input.engine_override.clone(),
            committed_config: input.committed_config.clone(),
            on_turn_config_captured: input.on_turn_config_captured.clone(),
            conversation_key: input.conversation_key.clone().filter(|key| !key.is_empty()),
        }
    }

    async fn send_message(self: Rc<Self>, fresh: bool, signal: Option<AbortSignal>) -> Res<AdapterResponse> {
        let (input, bridge) = (&self.input, &self.bridge);
        abort::check(signal.as_ref())?;
        if !fresh && let Some(before_retry) = &bridge.0.options.before_retry {
            before_retry(input.locale.unwrap_or(Locale::En)).await?;
        }
        abort::check(signal.as_ref())?;
        if fresh
            && !self.continuation.get()
            && let Some(assert) = &input.assert_before_engine_start
        {
            assert()?;
        }
        if self.native_started_at.get().is_none() {
            self.native_started_at.set(Some(Instant::now()));
        }
        let anchor_attempt = self.history_attempt.get() + 1;
        self.history_attempt.set(anchor_attempt);
        self.history_observer_open.set(true);
        let session_id = self.native_session_id.borrow().clone();
        let message = self.message(fresh, anchor_attempt, signal);
        let response = bridge.adapter().send_user_message(&session_id, message).await;
        if anchor_attempt == self.history_attempt.get() {
            self.history_observer_open.set(false);
        }
        let publications: Vec<_> = self.history_publications.borrow().iter().map(|(_, publication)| publication.clone()).collect();
        for publication in publications {
            let _ = publication.await;
        }
        let response = response?;
        if let Some(committed) = &input.on_engine_input_committed {
            committed();
        }
        if input.session_id_override.is_none()
            && let Some(session_id) = response.session_id.as_deref().filter(|id| !id.is_empty())
        {
            let bound = || self.bound_session_id.borrow().as_deref() == Some(session_id);
            if !bound() {
                let pending = self.pending_session_binds.borrow().iter().find(|(id, _)| id == session_id).map(|(_, bind)| bind.clone());
                if let Some(pending) = pending {
                    let _ = pending.await;
                }
                if !bound() {
                    bridge.sessions().bind_session(&self.scope, session_id).await?;
                }
            }
        }
        Ok(response)
    }

    async fn attempt(self: Rc<Self>, receipt: Option<EngineRetryReceipt>, progress: Progress, signal: Option<AbortSignal>) -> Res<AdapterResponse> {
        *self.report_progress.borrow_mut() = Some(progress);
        *self.attempt_session_id.borrow_mut() = None;
        self.attempt_has_output.set(false);
        if let Some(receipt) = &receipt {
            *self.native_session_id.borrow_mut() = receipt.session_id.clone();
            self.ownership.own(&receipt.session_id);
            if self.input.session_id_override.is_none() {
                self.bind_engine_session(&receipt.session_id).await?;
            }
            // A pre-admission rejection repeats only the immediately preceding
            // input. After retained native work, never replay the original task.
            if receipt.mode == RetryMode::Continue {
                *self.text.borrow_mut() = ENGINE_RECOVERY_CONTINUATION.to_owned();
                self.files.borrow_mut().clear();
                self.continuation.set(true);
            }
        }
        let options = &self.bridge.0.options;
        let send = self.clone().send_message(receipt.is_none(), signal.clone());
        let Some(pool) = &options.turn_pool else { return send.await };
        let metadata = TurnPoolMetadata {
            conversation_key: self.input.conversation_key.clone(),
            session_id: Some(self.native_session_id.borrow().clone()),
            ..options.turn_pool_metadata.clone()
        };
        let wait = TurnPoolRunOptions {
            signal,
            wait_notify_after_ms: self.input.turn_pool_wait_notify_after_ms,
            on_wait: self.input.on_turn_pool_wait.clone(),
            metadata,
        };
        pool.run(send, wait).await
    }

    /// Decides whether a confirmed failure may be continued.
    async fn on_failure(self: Rc<Self>, receipt: EngineRetryReceipt, error: JsError, signal: Option<AbortSignal>) -> Res {
        if let Some(record) = &self.bridge.0.options.record_failed_attempt {
            record(receipt.clone()).await?;
        }
        let confirmed_session = self.attempt_session_id.borrow().clone().or_else(|| self.bound_session_id.borrow().clone());
        if (receipt.mode == RetryMode::Input && self.attempt_has_output.get())
            || confirmed_session.is_some_and(|session| !session.is_empty() && session != receipt.session_id)
        {
            return Err(recovery_unconfirmed(error, UnconfirmedReason::Receipt));
        }
        // Persist the confirmed context before waiting, including when Stop
        // or host shutdown prevents another attempt from starting.
        if self.input.session_id_override.is_none() {
            self.bind_engine_session(&receipt.session_id).await?;
        }
        // A confirmed failed foreground may leave a yielded command running.
        // Wait for exact native receipts, without replaying the request or
        // clearing any ledger entry merely because the foreground ended.
        let others_done = || self.unfinished_agents.borrow().is_empty() && self.unfinished_background.borrow().is_empty();
        if !receipt.unfinished_work
            && others_done()
            && receipt.mode == RetryMode::Continue
            && let Some(reconcile) = &receipt.reconcile_tools
        {
            let ids: Option<Vec<String>> = self.unfinished_tools.borrow().iter().map(|(id, _)| id.clone()).collect();
            if let Some(ids) = ids.filter(|ids| !ids.is_empty()) {
                reconcile(ids, signal, self.input.locale).await?;
            }
        }
        if !others_done() || !self.unfinished_tools.borrow().is_empty() {
            return Err(recovery_unconfirmed(error, UnconfirmedReason::UnfinishedWork));
        }
        Ok(())
    }

    fn recovery_options(self: &Rc<Self>) -> RecoveryOptions {
        let limit = if self.disable_runtime_timeout { None } else { self.bridge.adapter().turn_runtime_limit_ms().flatten() };
        let (failed, timed) = (self.clone(), self.clone());
        RecoveryOptions {
            signal: self.input.abort_signal.clone(),
            on_event: Some(self.event_sink(None)),
            on_failure: Some(Rc::new(move |receipt, error, signal| Promise::start(failed.clone().on_failure(receipt, error, signal)))),
            runtime_budget: limit.filter(|limit| *limit > 0).map(|limit| -> Rc<dyn Fn() -> RuntimeBudget> {
                let limit_ms = limit as i64;
                Rc::new(move || {
                    // The clock of the timers, so that both agree on the deadline.
                    let elapsed = timed.native_started_at.get().map_or(0, |started| started.elapsed().as_millis() as i64);
                    RuntimeBudget { limit_ms, remaining_ms: limit_ms - elapsed }
                })
            }),
            ..RecoveryOptions::default()
        }
    }
}

impl EngineBridge {
    pub(super) async fn run_authorized_message(&self, input: TurnInput) -> Res<TurnResponse> {
        let turn_started_at = time::now_ms();
        let access = AccessInput {
            chat_id: input.chat_id,
            conversation_chat_id: None,
            user_id: input.user_id,
            chat_type: input.chat_type.clone(),
            message_thread_id: input.message_thread_id,
            conversation_key: input.conversation_key.clone(),
            locale: input.locale,
        };
        let refusal = |text: Option<String>| text.unwrap_or_else(|| render_unauthorized_message(input.locale.unwrap_or(Locale::En)));
        match self.access(&access).await? {
            AccessDecision::Allow => {}
            AccessDecision::Deny { text, .. } => return Err(JsError::new(refusal(text))),
            AccessDecision::Reply { text, .. } => return Ok(AdapterResponse { text: refusal(text), ..AdapterResponse::default() }.into()),
        }
        let scope = ConversationScope { chat_id: input.chat_id, message_thread_id: input.message_thread_id, conversation_key: input.conversation_key.clone() };
        // Keep session resolution, engine execution, and the eventual session bind in
        // one logical-conversation critical section. Otherwise a cron entry can resolve
        // the old session id while a chat turn is rebinding it, then run a second turn
        // against the stale id after the existing session lock is released.
        let scope_lock_id = self.scope_lock_id(&scope).await?;
        let lock_requested_at = time::now_ms();
        let options = BridgeTurnLockOptions {
            signal: input.abort_signal.clone(),
            wait_notify_after_ms: input.turn_lock_wait_notify_after_ms,
            on_wait: input.on_turn_lock_wait.clone(),
            interrupt_history_snapshot: true,
        };
        let (this, lock_id) = (self.clone(), scope_lock_id.clone());
        let turn = move || async move {
            // An observer only records timing; it never delays or fails the turn.
            if let Some(acquired) = input.on_turn_lock_acquired.clone() {
                let waited_ms = time::now_ms() - lock_requested_at;
                tokio::task::spawn_local(Snapshot::current().bind(async move {
                    let _ = acquired(waited_ms).await;
                }));
            }
            let own_session = input.session_id_override.clone().filter(|session_id| !session_id.is_empty());
            let bridge = this.clone();
            let result = this.run_authorized_turn(input, turn_started_at, scope, lock_id).await;
            if let Some(session_id) = own_session {
                bridge.adapter().release_session(&session_id);
            }
            result
        };
        with_bridge_turn_lock(&scope_lock_id, turn, options).await.map(TurnResponse::from)
    }

    async fn run_authorized_turn(self, mut input: TurnInput, turn_started_at: i64, scope: ConversationScope, scope_lock_id: String) -> Res<AdapterResponse> {
        input.session_id_override = input.session_id_override.filter(|session_id| !session_id.is_empty());
        let session_id = match &input.session_id_override {
            Some(session_id) => session_id.clone(),
            None => self.sessions().get_or_create_session(&scope).await?,
        };
        let text = match &input.reply_context {
            Some(reply) => {
                let quoted = if reply.text.is_empty() { "(no text content)" } else { &reply.text };
                format!("{}\n\n[Quoted message #{}]\n{quoted}", input.text, reply.message_id)
            }
            None => input.text.clone(),
        };
        let ownership = Ownership::new(self.clone(), &scope_lock_id);
        let lock_wait = BridgeTurnLockOptions {
            signal: input.abort_signal.clone(),
            wait_notify_after_ms: input.turn_lock_wait_notify_after_ms,
            on_wait: input.on_turn_lock_wait.clone(),
            interrupt_history_snapshot: false,
        };
        let chat_type = input.chat_type.clone();
        let turn = Rc::new(Turn {
            bridge: self.clone(),
            text: RefCell::new(text),
            files: RefCell::new(input.files.clone()),
            disable_runtime_timeout: input.disable_runtime_timeout || should_disable_runtime_timeout(&input.text),
            input,
            scope,
            scope_lock_id,
            ownership: ownership.clone(),
            continuation: Cell::new(false),
            native_session_id: RefCell::new(session_id.clone()),
            report_progress: RefCell::default(),
            attempt_session_id: RefCell::default(),
            attempt_has_output: Cell::new(false),
            unfinished_agents: RefCell::default(),
            unfinished_background: RefCell::default(),
            unfinished_tools: RefCell::default(),
            native_started_at: Cell::new(None),
            bound_session_id: RefCell::default(),
            pending_session_binds: RefCell::default(),
            history_observer_open: Cell::new(false),
            history_attempt: Cell::new(0),
            history_publications: RefCell::default(),
        });
        let (wait, held_session) = (lock_wait.clone(), session_id.clone());
        let work = move || async move {
            let run = move || async move {
                let attempts = turn.clone();
                let result = recover_engine_turn(
                    move |receipt, progress, signal| Promise::start(attempts.clone().attempt(receipt, progress, signal)),
                    turn.recovery_options(),
                )
                .await;
                // Otherwise the report and this turn would keep each other, with
                // the whole input, for as long as the worker runs.
                turn.report_progress.take();
                result
            };
            ownership.hold(held_session, run, wait).await
        };
        let result = with_bridge_turn_lock(&session_id, work, BridgeTurnLockOptions { interrupt_history_snapshot: true, ..lock_wait }).await;
        match &result {
            Ok(response) => self.record_turn_telemetry(response, turn_started_at, &chat_type).await,
            Err(error) if !error.is(errors::RECEIPT_DEFERRED) => self.record_turn_error_telemetry(error, turn_started_at, &chat_type).await,
            Err(_) => {}
        }
        result
    }

    async fn record_turn_telemetry(&self, response: &AdapterResponse, started_at: i64, chat_type: &str) {
        let tags = self.telemetry_tags(&[("outcome", "success"), ("chatType", chat_type)]);
        self.record_metric("run_e2e_ms", (time::now_ms() - started_at).max(0) as f64, &tags).await;
        let Some(usage) = &response.usage else { return };
        self.record_metric("tokens_in", usage.input_tokens as f64, &tags).await;
        self.record_metric("tokens_out", usage.output_tokens as f64, &tags).await;
        if let Some(cached) = usage.cached_tokens {
            self.record_metric("tokens_cached", cached as f64, &tags).await;
        }
        if let Some(cost) = usage.cost_usd {
            self.record_metric("cost_usd", cost, &tags).await;
        }
    }

    async fn record_turn_error_telemetry(&self, error: &JsError, started_at: i64, chat_type: &str) {
        let tags = self.telemetry_tags(&[("outcome", "error"), ("phase", "turn"), ("chatType", chat_type)]);
        self.record_metric("run_e2e_ms", (time::now_ms() - started_at).max(0) as f64, &tags).await;
        self.record_metric("command_fail", 1.0, &tags).await;
        self.record_error(error, &tags).await;
    }
}
