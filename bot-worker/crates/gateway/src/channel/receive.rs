//! From a Hub delivery to a turn: admission order, receipts, the settings of
//! the conversation, and calls of the Hub.
use std::cell::Cell;
use std::rc::Rc;

use crate::route_alert::route_alert_schema;
use tb_core_api::{CardActionEvent, CoreChannel, RECEIPT_DEFERRED_ERROR, SharedMap, receipt_deferred};
use tb_engine_api::{Effort, EngineOverride, NativeInputObserver};
use tb_engine_kit::turn_cancellation::app_user_stop_reason;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, bail, obj, re, schema, spawn, z};
use tb_media::message_normalizer::{GroupTaskTurn, IncomingMessage, ResourceDescriptor, build_core_group_task_key};
use tb_protocol::bot_messages::delivery_turn_outcome_schema;
use tb_protocol::group_discussion_peer::GROUP_DISCUSSION_PEER_ADMISSION_CAPABILITY;
use tb_protocol::index::blocks_text;
use tb_protocol::instance::DEFERRED_DELIVERY_CAPABILITY;
use tb_protocol::plugin_agent::plugin_agent_turn_summary_schema;
use tb_protocol::workbench::{workbench_context_omitted_schema, workbench_context_schema};
use tb_protocol::workbench_design::WORKBENCH_DESIGN_OPEN_CAPABILITY;

use super::{GatewayChannel, GroupTask, TURN, TeamworkTurn, TurnScope, blocks, delete_same, hook, is_type};
use crate::group_discussion::group_discussion_prompt;
use crate::receipts::ReceiptResult;
use crate::transport::{Delivery, GatewayCallMeta};

const ROUTE_ALERT_RETRY_MS: i64 = 45 * 60_000;

/// `{ reviewAdmission: "native", nativeInput }`
#[derive(Clone)]
pub struct NativeTurnAdmission {
    pub native_input: Option<NativeInputObserver>,
}

schema! {
    fn turn_begin_schema() = z::object([
        ("workbench", workbench_context_schema().optional()),
        ("workbenchContextOmitted", workbench_context_omitted_schema().optional()),
        ("canvasConnected", z::literal(true).optional()),
        ("connectedPlugins", z::array(plugin_agent_turn_summary_schema()).max(8).optional()),
    ]);
    fn interaction_schema() = z::object([
        ("receiptId", z::string()),
        ("conversationId", z::string()),
        ("messageId", z::string()),
        ("userId", z::string()),
        ("actionId", z::string()),
        ("tag", z::string().default("button")),
        ("name", z::string().optional()),
        ("value", z::unknown()),
        ("values", z::record(z::string(), z::unknown())),
    ]);
    fn restart_schema() = z::object([("receiptId", z::string().min(1).max(128))]);
    fn call_params_schema() = z::record(z::string(), z::json());
}

/// `raceAbort(work, signal, () => undefined)`
async fn until_abort<T>(signal: &AbortSignal, work: impl Future<Output = Res<T>>) -> Res<Option<T>> {
    if signal.is_aborted() {
        return Ok(None);
    }
    tokio::select! {
        biased;
        _ = signal.cancelled() => Ok(None),
        result = work => result.map(Some),
    }
}

fn owned(value: &Value, key: &str) -> Option<String> {
    value.str_prop(key).map(str::to_owned)
}

fn has(value: &Value, key: &str) -> bool {
    value.prop(key).is_some_and(ValueExt::truthy)
}

/// A place in a conversation's order of arrival, given up once.
struct Admission {
    previous: Option<Promise<()>>,
    admit: Rc<dyn Fn()>,
}

impl Admission {
    fn take(admissions: &SharedMap<Promise<()>>, key: &str) -> Self {
        let previous = admissions.get(key);
        let release = Deferred::<()>::new();
        let admitted = release.promise();
        admissions.set(key, admitted.clone());
        let (admissions, key) = (admissions.clone(), key.to_owned());
        let admit = Rc::new(move || {
            release.resolve(());
            delete_same(&admissions, &key, &admitted);
        });
        Self { previous, admit }
    }
}

/// The folder of the session a group turn runs in, instead of the
/// conversation's own.
struct SessionFolder(Option<String>);

/// One delivery on its way through the receipt.
struct Turn {
    message: Rc<Value>,
    conversation: Rc<Value>,
    agent_bus: Option<Value>,
    group_discussion: Option<Value>,
    /// The dispatch, once it is known to belong to this conversation.
    discussion: Option<Value>,
    group_session: Option<Value>,
    group_task: Option<GroupTaskTurn>,
    scheduled: Option<Value>,
    ticket_notice: bool,
    teamwork_turn: Option<Value>,
    teamwork_background: bool,
    teamwork: Option<Rc<TeamworkTurn>>,
}

fn cancelled() -> Value {
    obj! { "turnOutcome": obj! { "outcome": "cancelled" } }
}

impl GatewayChannel {
    pub(super) fn listen(&self) {
        // The transport owns the channel's handlers; only it is kept alive here.
        let weak = Rc::downgrade(&self.0);
        self.0.transport.on_message({
            let weak = weak.clone();
            move |delivery| {
                let channel = weak.upgrade().map(GatewayChannel);
                Box::pin(async move {
                    let Some(channel) = channel else { return Ok(()) };
                    let receiving = channel.receive(delivery, false);
                    spawn(async move {
                        if receiving.await.is_err() {
                            channel.0.transport.reconnect_after_delivery_failure();
                        }
                    });
                    Ok(())
                })
            }
        });
        self.0.transport.on_call(move |method, params, meta| {
            let channel = weak.upgrade().map(GatewayChannel);
            Box::pin(async move {
                match channel {
                    Some(channel) => channel.call_received(method, params, meta).await,
                    None => bail!("gateway_disconnected"),
                }
            })
        });
    }

    async fn forward_call(&self, method: String, params: Value, meta: GatewayCallMeta) -> Res<Value> {
        match hook(&self.0.hooks.on_call) {
            Some(on_call) => on_call(method, params, meta).await,
            None => Ok(Value::Null),
        }
    }

    async fn call_received(&self, method: String, params: Value, meta: GatewayCallMeta) -> Res<Value> {
        let fields = call_params_schema().parse(&params)?;
        let channel = self.clone();
        let (key, retry_ms, receipt) = match method.as_str() {
            "interaction" => {
                let data = interaction_schema().parse(&fields)?;
                return self.interaction(data).await;
            }
            "route.alert" => {
                let alert = route_alert_schema().parse(&params)?;
                if hook(&self.0.hooks.on_call).is_none() {
                    bail!("route_alert_handler_unavailable");
                }
                ("route-alert", ROUTE_ALERT_RETRY_MS, owned(&alert, "id"))
            }
            "restart" => ("restart", 0, owned(&restart_schema().parse(&params)?, "receiptId")),
            _ => return self.forward_call(method, params, meta).await,
        };
        let key = format!("{key}:{}", receipt.unwrap_or_default());
        let operation = async move { channel.forward_call(method, params, meta).await };
        Ok(self.0.receipts.run_with(&key, operation, retry_ms, None).await?.value())
    }

    async fn interaction(&self, data: Value) -> Res<Value> {
        let own = |key: &str| owned(&data, key).unwrap_or_default();
        let (receipt_id, chat_id, message_id) = (own("receiptId"), own("conversationId"), own("messageId"));
        let selected = data["values"].prop(data.str_prop("name").unwrap_or(&own("actionId"))).cloned();
        let action = obj! {
            "tag": own("tag"),
            "name" ?: data.str_prop("name"),
            "value": data["value"].clone(),
            "option" ?: selected.as_ref().filter(|selected| selected.is_string()),
            "options" ?: selected.as_ref().filter(|selected| selected.is_array()),
            "form_value": data["values"].clone(),
        };
        let event = CardActionEvent {
            receipt_id: Some(receipt_id.clone()),
            message_id: message_id.clone(),
            chat_id: chat_id.clone(),
            operator_id: format!("gwuser_{}", own("userId")),
            action,
        };
        let handler = hook(&self.0.hooks.on_card_action);
        let scope = TurnScope { conversation_id: chat_id, message_id: Some(message_id), ..Default::default() };
        let operation = TURN.scope(scope, async move {
            if let Some(handler) = handler {
                handler(event).await?;
            }
            Ok(Value::Null)
        });
        Ok(self.0.receipts.run(&format!("interaction:{receipt_id}"), operation).await?.value())
    }

    async fn report_deferred_delivery(&self, message_id: &str, conversation_id: &str) {
        let transport = &self.0.transport;
        if self.0.disconnecting.get() || !transport.supports(DEFERRED_DELIVERY_CAPABILITY) {
            return;
        }
        let paused = self.should_defer_new_input();
        let report = async {
            // Scope proof to the live worker. A persisted request could arrive after
            // a replacement has already admitted the same message.
            let proof = obj! { "messageId": message_id, "conversationId": conversation_id, "admissionPaused": paused };
            transport.request_live("delivery.defer", proof, Some(&AbortSignal::timeout(3_000))).await?;
            // Parent IPC can resume the Hub before this notice reaches it. Wake the
            // recorded claims without reporting this input a second time.
            if paused && !self.0.disconnecting.get() && !self.should_defer_new_input() {
                transport.request_live("delivery.defer", obj! { "wake": true }, Some(&AbortSignal::timeout(3_000))).await?;
            }
            Ok::<_, JsError>(())
        };
        if report.await.is_err() && !self.0.disconnecting.get() {
            transport.reconnect_after_delivery_failure();
        }
    }

    pub async fn take_queued(&self, conversation_id: &str) -> Res<bool> {
        let matches = |delivery: &Delivery| {
            delivery.conversation.str_prop("id") == Some(conversation_id) && delivery.message.str_prop("conversationId") == Some(conversation_id)
        };
        let mut task = None;
        let next = self
            .0
            .transport
            .take_queued(conversation_id, |delivery| {
                if matches(delivery) {
                    let delivery = Delivery { agent_bus: None, group_discussion: None, group_task_stopped: None, ..delivery.clone() };
                    task = Some(self.receive(delivery, true));
                }
            })
            .await?;
        let Some(next) = next else { return Ok(false) };
        // An in-flight queue.take response that lands after restart/drain paused
        // admission must not start on this retiring CLI. `receive` reports
        // this exact unstarted claim for replay after admission resumes.
        if self.should_defer_new_input() {
            return Ok(false);
        }
        if !matches(&next) {
            bail!("gateway_queue_scope_mismatch");
        }
        if let Some(task) = task {
            task.await?;
        }
        Ok(true)
    }

    /// `receiveMessage`: everything up to the first wait has happened when
    /// this returns.
    pub(super) fn receive(&self, delivery: Delivery, queue_slot: bool) -> Promise<()> {
        let mut message = delivery.message;
        let mut take = |key: &str| message.as_object_mut().and_then(|message| message.shift_remove(key));
        let teamwork_turn = take("teamworkTurn").filter(ValueExt::truthy);
        let teamwork_background = take("teamworkBackground").is_some_and(|value| value.truthy());
        let teamwork_handoff = take("teamworkHandoff") == Some(Value::Bool(true));
        let teamwork_scoped = take("teamworkScoped").is_some_and(|value| value.truthy());
        let group_schedule = take("groupSchedule");
        let (message, conversation) = (Rc::new(message), Rc::new(delivery.conversation));
        let id = owned(&message, "id").unwrap_or_default();
        let conversation_id = owned(&conversation, "id").unwrap_or_default();
        let agent_bus = delivery.agent_bus;
        let bus_run = agent_bus.as_ref().and_then(|dispatch| owned(dispatch, "runId"));

        if self.0.processing.borrow().contains(&id) {
            if agent_bus.as_ref().is_some_and(|dispatch| has(dispatch, "stopRequested"))
                && let Some(stop) = hook(&self.0.hooks.on_agent_bus_stop_requested)
            {
                stop(bus_run.as_deref().unwrap_or(""));
            }
            return Promise::resolved(());
        }
        if self.should_defer_new_input() {
            let channel = self.clone();
            return Promise::start(async move {
                channel.report_deferred_delivery(&id, &conversation_id).await;
                Ok(())
            });
        }
        // Only an explicit Host delivery can create one of these scopes. A
        // request ID, system-looking text, or clientMsgId cannot select it.
        let group_session = delivery.group_session;
        let group_task = group_session.as_ref().filter(|session| has(session, "taskId")).map(|session| GroupTaskTurn {
            id: owned(session, "taskId").unwrap_or_default(),
            member_conversation_id: owned(session, "sessionId").unwrap_or_default(),
            controller: AbortController::new(),
        });
        if let Some(task) = &group_task {
            if delivery.group_task_stopped == Some(true) {
                task.controller.abort_with(app_user_stop_reason());
            }
            let turn = GroupTask { conversation_id: conversation_id.clone(), controller: task.controller.clone() };
            self.0.group_task_turns.set(&id, Rc::new(turn));
        }
        let teamwork = (teamwork_scoped && group_task.is_none()).then(|| {
            let turn = TeamworkTurn { conversation_id: conversation_id.clone(), controller: AbortController::new(), engine_entered: Cell::new(false) };
            Rc::new(turn)
        });
        if let Some(teamwork) = &teamwork {
            self.0.teamwork_turns.set(&id, teamwork.clone());
        }
        self.0.processing.borrow_mut().insert(id.clone());
        self.0.processing_conversations.set(&id, conversation_id.clone());
        if let Some(run) = bus_run {
            self.0.processing_agent_bus.set(&id, run);
        }
        self.remember_message(message.clone());
        self.remember_conversation(&conversation);
        let admission_key = match &group_task {
            Some(task) => build_core_group_task_key(&conversation_id, &task.member_conversation_id, &task.id),
            None => conversation_id.clone(),
        };
        let admission = Admission::take(&self.0.admissions, &admission_key);

        let startup = Deferred::<()>::new();
        let starting = startup.promise();
        if group_task.is_none() {
            self.0.pending_turn_startups.set(&id, starting.clone());
        }
        let turn_config_ready: Rc<dyn Fn()> = {
            let (startups, id, starting) = (self.0.pending_turn_startups.clone(), id.clone(), starting.clone());
            Rc::new(move || {
                delete_same(&startups, &id, &starting);
                startup.resolve(());
            })
        };

        let is_group = is_type(&conversation, "group");
        let bot_source = message.prop("botSource").cloned();
        let client_id = message.str_prop("clientMsgId").unwrap_or("");
        let in_conversation = message.str_prop("conversationId") == Some(&conversation_id);
        // Only a Hub-dispatched turn record selects discussion execution, and only
        // for the conversation the Hub froze it for.
        let discussion = delivery.group_discussion.clone().filter(|dispatch| {
            let peer = has(dispatch, "peer");
            let direct = || {
                is_type(&conversation, "direct")
                    && !["parentId", "ticket", "archived", "hidden"].iter().any(|key| has(&conversation, key))
                    && in_conversation
                    && bot_source.as_ref().and_then(|source| source.str_prop("requestId")) == dispatch.str_prop("turnId")
                    && client_id.starts_with("gdpeer_")
            };
            dispatch.str_prop("conversationId") == Some(&conversation_id) && if peer { direct() } else { is_group }
        });
        // Prefer the explicit Hub-stamped ticketNotice signal; when talking to an
        // older Hub, require the Hub-owned `tn_` clientMsgId prefix so caller-controlled
        // Bot-message request IDs (`bm_*`) can never spoof a Host ticket notice.
        let from_user = message.str_prop("authorType") == Some("user");
        let ticket_notice = delivery.ticket_notice.unwrap_or_else(|| {
            let request = bot_source.as_ref().and_then(|source| source.str_prop("requestId"));
            from_user && client_id.starts_with("tn_") && request.is_some_and(|request| request.starts_with("tk_"))
        });
        // A Hub-stamped firing of this Bot's own group schedule: the creator's
        // ordinary room post, never a task, discussion, delegated or ticket turn.
        let scheduled = group_schedule.filter(|_| {
            is_group
                && !has(&conversation, "ticket")
                && in_conversation
                && from_user
                && bot_source.is_none()
                && agent_bus.is_none()
                && delivery.group_discussion.is_none()
                && group_task.is_none()
                && teamwork_turn.is_none()
        });
        let scope = TurnScope {
            conversation_id,
            message_id: Some(id),
            workbench: delivery.workbench.filter(|_| delivery.workbench_context_omitted.is_none()),
            workbench_context_omitted: delivery.workbench_context_omitted,
            queue_slot: queue_slot && group_task.is_none(),
            canvas_connected: delivery.canvas_connected,
            connected_plugins: delivery.connected_plugins.filter(|plugins| plugins.as_array().is_some_and(|plugins| !plugins.is_empty())),
            ticket: conversation.prop("ticket").cloned(),
            bot_source,
            teamwork_handoff,
            ticket_notice,
            group_discussion: discussion.clone(),
            group_session: group_session.clone(),
            admit: group_task.is_none().then(|| admission.admit.clone()),
            turn_config_ready: Some(turn_config_ready.clone()),
            ..Default::default()
        };
        let turn = Rc::new(Turn {
            message,
            conversation,
            agent_bus,
            group_discussion: delivery.group_discussion,
            discussion,
            group_session,
            group_task,
            scheduled,
            ticket_notice,
            teamwork_turn,
            teamwork_background,
            teamwork,
        });
        let task = Promise::start(TURN.scope(scope, self.clone().run_turn(turn, admission, turn_config_ready, starting)));
        self.0.tasks.add(task.clone());
        task
    }

    async fn run_turn(self, turn: Rc<Turn>, admission: Admission, turn_config_ready: Rc<dyn Fn()>, starting: Promise<()>) -> Res {
        let id = owned(&turn.message, "id").unwrap_or_default();
        let mut slot = None;
        let ran = async {
            match &turn.group_task {
                Some(task) => {
                    let signal = task.controller.signal();
                    if let Some(previous) = admission.previous.clone() {
                        until_abort(&signal, previous).await?;
                    }
                    slot = self.reserve_group_task_slot(&signal).await;
                    if slot.is_some() {
                        self.0.pending_turn_startups.set(&id, starting);
                    }
                }
                None => {
                    if let Some(previous) = admission.previous.clone() {
                        previous.await?;
                    }
                }
            }
            self.run_admitted(&turn, &id).await
        }
        .await;
        let deferred = match ran {
            Err(error) if error.is(RECEIPT_DEFERRED_ERROR) => true,
            Err(error) => {
                // A receipt/outbox write may have failed after execution. Reattach so
                // the durable receipt can settle the fence without repeating work.
                self.0.transport.reconnect_after_delivery_failure();
                self.report_error(&error);
                false
            }
            Ok(()) => false,
        };
        drop(slot);
        // A cancelled revision can finish while its predecessor is still
        // unwinding. Later revisions must continue to wait for that turn.
        match admission.previous.filter(|_| turn.group_task.is_some()) {
            Some(previous) => {
                let admit = admission.admit.clone();
                spawn(async move {
                    let _ = previous.await;
                    admit();
                });
            }
            None => (admission.admit)(),
        }
        self.0.group_task_turns.delete(&id);
        self.0.teamwork_turns.delete(&id);
        turn_config_ready();
        self.0.processing.borrow_mut().remove(&id);
        self.0.processing_conversations.delete(&id);
        self.0.processing_agent_bus.delete(&id);
        // The receipt was rolled back and this attempt no longer owns the
        // input. A resend can now take admission on this same Gateway.
        if deferred {
            self.report_deferred_delivery(&id, turn.conversation.str_prop("id").unwrap_or("")).await;
        }
        self.0.transport.refresh_status().await
    }

    /// If restart/drain paused admission while waiting behind an earlier
    /// turn's admission slot, leave this input un-acked for the replacement worker.
    fn assert_admitted(&self) -> Res {
        if self.should_defer_new_input() { Err(receipt_deferred()) } else { Ok(()) }
    }

    async fn run_admitted(&self, turn: &Rc<Turn>, id: &str) -> Res {
        self.assert_admitted()?;
        let transport = &self.0.transport;
        let executed = Rc::new(Cell::new(false));
        let operation = {
            let (channel, turn, executed) = (self.clone(), turn.clone(), executed.clone());
            async move {
                executed.set(true);
                channel.execute(&turn).await
            }
        };
        let authorize = {
            let channel = self.clone();
            Rc::new(move || -> tb_js::promise::LocalFuture<'static, Res> {
                let channel = channel.clone();
                Box::pin(async move { channel.assert_admitted() })
            })
        };
        let receipt = self.0.receipts.run_with(&format!("message:{id}"), operation, 0, Some(authorize)).await?;
        if !receipt.is_ok() {
            let reason = if receipt == ReceiptResult::Interrupted { "interrupted" } else { "failed" };
            transport.request("delivery.fail", obj! { "messageId": id, "reason": reason }).await?;
        }
        let outcome = match &receipt {
            ReceiptResult::Done(Some(result)) => result.prop("turnOutcome").and_then(|outcome| delivery_turn_outcome_schema().ok(outcome)),
            _ => None,
        };
        transport.request("ack", obj! { "messageId": id, "turnOutcome" ?: outcome }).await?;
        transport.delivery_settled();
        // The boot sweep deliberately skips pending inputs. A cached success
        // retires that fence without executing the turn, so sweep once more
        // after its ack. The service retains the original boot cutoff; live
        // turns and autonomous work from this worker remain untouched.
        if !executed.get()
            && receipt.is_ok()
            && let Some(recovered) = hook(&self.0.hooks.on_recovered_delivery)
        {
            recovered().await?;
        }
        Ok(())
    }

    /// Asks the current Hub whether this claimed input may still run. A socket
    /// handoff or the worker's receipt queue can outlive its lease.
    async fn admit_live(&self, method: &str, turn: &Turn) -> Res<Rc<Value>> {
        let scope = obj! { "conversationId": turn.conversation["id"].clone(), "messageId": turn.message["id"].clone() };
        let admitted = self.0.transport.request_live(method, scope, Some(&AbortSignal::timeout(4_000))).await.map_err(|_| {
            self.0.transport.reconnect_after_delivery_failure();
            receipt_deferred()
        })?;
        self.assert_admitted()?;
        Ok(admitted)
    }

    /// Runs inside the receipt: returns what is stored about the turn.
    async fn execute(&self, turn: &Turn) -> Res<Value> {
        let transport = &self.0.transport;
        let (message, conversation) = (&turn.message, &turn.conversation);
        let conversation_id = conversation.str_prop("id").unwrap_or("");
        let in_conversation = message.str_prop("conversationId") == Some(conversation_id);
        let scope = TurnScope::current();
        let is_stopped = || turn.group_task.as_ref().is_some_and(|task| task.controller.signal().is_aborted());
        if is_stopped() {
            return Ok(cancelled());
        }
        if turn.group_discussion.is_some() && turn.discussion.is_none() {
            bail!("group_discussion_invalid_delivery_scope");
        }
        let session = turn.group_session.as_ref();
        let peer_task = session.is_some_and(|session| has(session, "peerTask"));
        if peer_task && turn.group_task.is_none() {
            bail!("group_task_invalid_delivery_scope");
        }
        let mut binding = None;
        if let Some(task) = &turn.group_task {
            let target = task.member_conversation_id.as_str();
            let source = message.prop("botSource");
            let request = source.and_then(|source| source.str_prop("requestId"));
            let client_id = message.str_prop("clientMsgId");
            let one_hop = source.and_then(|source| source.i64_prop("hops")) == Some(1);
            let valid_source = if peer_task {
                is_type(conversation, "direct")
                    && !has(conversation, "parentId")
                    && !has(conversation, "ticket")
                    && target == conversation_id
                    && message.str_prop("authorType") == Some("user")
                    && one_hop
                    && request.is_some_and(|request| client_id == Some(&format!("gmail_{request}")))
            } else {
                is_type(conversation, "group")
                    && message.str_prop("authorType") == Some("system")
                    && message.str_prop("authorId") == Some("system")
                    && one_hop
                    && client_id.is_some_and(|id| request == Some(id) && re!("^gho_[a-f0-9]{32}$").test(id))
            };
            let plain = !has(conversation, "ticket")
                && !turn.ticket_notice
                && turn.group_discussion.is_none()
                && turn.agent_bus.is_none()
                && turn.teamwork_turn.is_none();
            if !valid_source || !in_conversation || message.str_prop("status") != Some("complete") || !plain {
                bail!("group_task_invalid_delivery_scope");
            }
            let Some(bound) = until_abort(&task.controller.signal(), self.fetch_conversation(target)).await? else {
                return Ok(cancelled());
            };
            let expected = if target == conversation_id { conversation.str_prop("type") } else { Some("direct") };
            let member = bound.arr_prop("botIds").is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(&transport.options().bot_id)));
            let usable = !is_type(&bound, "direct") || !["hidden", "ticket", "parentId"].iter().any(|key| has(&bound, key));
            if bound.str_prop("id") != Some(target) || has(&bound, "archived") || !member || bound.str_prop("type") != expected || !usable {
                bail!("group_task_member_binding_unavailable");
            }
            if let Some(scope) = &scope {
                scope.group_task_binding.replace(Some((*bound).clone()));
            }
            binding = Some(bound);
        }
        // A session-bound local group turn runs inside the member's single-chat session:
        // use that session's saved workspace folder rather than the group conversation's folder.
        let folder = match (&binding, session) {
            (Some(bound), session) => {
                let folder = session.and_then(|session| session.str_prop("workspacePath")).or(bound.str_prop("workspacePath"));
                Some(SessionFolder(folder.map(str::to_owned)))
            }
            (None, Some(session)) if turn.discussion.is_none() && session.str_prop("sessionId") != Some(conversation_id) => {
                let folder = match session.str_prop("workspacePath") {
                    Some(folder) => Some(folder.to_owned()),
                    None => self.conversation_workspace(session.str_prop("sessionId").unwrap_or("")).await?,
                };
                Some(SessionFolder(folder))
            }
            _ => None,
        };
        let mut incoming = self.incoming(message, conversation, folder, binding.as_deref());
        incoming.teamwork_turn = turn.teamwork_turn.clone();
        incoming.teamwork_background = turn.teamwork_background;
        incoming.teamwork_controller = turn.teamwork.as_ref().map(|teamwork| teamwork.controller.clone());
        if let Some(task) = &turn.group_task {
            incoming.group_task = Some(task.clone());
            incoming.mentioned_bot = true;
        } else if let Some(discussion) = &turn.discussion {
            // A discussion input is addressed to this Bot by the Hub. Its engine
            // text is the user's topic; the topic message is the reference parent
            // for attachments only, not a quoted reply context.
            incoming.reply_to_message_id = None;
            incoming.content = Some(group_discussion_prompt(discussion));
            incoming.mentioned_bot = true;
            incoming.group_discussion = Some(discussion.clone());
        } else {
            incoming.agent_bus = turn.agent_bus.clone();
            incoming.group_schedule = turn.scheduled.clone();
        }
        if let Some(reply_to) = message.str_prop("replyTo").filter(|id| !id.is_empty()) {
            let parent = self.message(reply_to).await?;
            if parent.str_prop("conversationId") == Some(conversation_id) {
                // The topic itself is not quoted, but an explicit user quote on
                // that topic still uses Core's normal quoted-context handling.
                if turn.discussion.is_some() && has(&parent, "replyTo") {
                    incoming.reply_to_message_id = owned(&parent, "replyTo");
                }
                for resource in resources(&parent) {
                    if !incoming.resources.iter().any(|known| known.file_key == resource.file_key) {
                        incoming.resources.push(resource);
                    }
                }
            }
        }
        // Final synchronous admission boundary immediately before invoking listeners:
        // if restart/drain paused during receipt read/write or read-only reply/workspace
        // lookups, abort without side effects and restore the prior receipt state.
        self.assert_admitted()?;
        if is_stopped() {
            return Ok(cancelled());
        }
        if turn.discussion.as_ref().is_some_and(|discussion| has(discussion, "peer"))
            && transport.supports(GROUP_DISCUSSION_PEER_ADMISSION_CAPABILITY)
            && *self.admit_live("groupDiscussion.peer.admit", turn).await? != Value::Bool(true)
        {
            return Ok(cancelled());
        }
        if let Some(teamwork) = &turn.teamwork {
            let admitted = self.admit_live("teamwork.admitInput", turn).await?;
            if teamwork.controller.signal().is_aborted() || admitted.as_str() == Some("cancelled") {
                return Ok(cancelled());
            }
            if admitted.as_str() != Some("open") {
                return Ok(obj! { "turnOutcome": obj! { "outcome": "failed", "cancellationUnconfirmed": true } });
            }
        }
        self.deliver(incoming).await?;
        let outcome = scope.and_then(|scope| scope.turn_outcome.borrow().clone()).filter(|outcome| !outcome.is_null());
        Ok(outcome.map_or(Value::Null, |outcome| obj! { "turnOutcome": outcome }))
    }

    async fn deliver(&self, message: IncomingMessage) -> Res {
        match hook(&self.0.hooks.on_message) {
            Some(on_message) => on_message(message).await,
            None => Ok(()),
        }
    }

    /// A Hub steering record sent to a background-review target becomes a new
    /// foreground turn that replies to it, with the admission fields set by the
    /// steering handler. The record has no delivery row: it is never acknowledged
    /// or failed as a delivery, and its own receipt runs the turn at most once.
    pub fn dispatch_native_turn(&self, message: Value, conversation: Value, admission: NativeTurnAdmission) -> Promise<()> {
        let id = owned(&message, "id").unwrap_or_default();
        if !self.0.processing.borrow_mut().insert(id.clone()) {
            return Promise::resolved(());
        }
        let (message, conversation) = (Rc::new(message), Rc::new(conversation));
        let conversation_id = owned(&conversation, "id").unwrap_or_default();
        self.remember_message(message.clone());
        self.remember_conversation(&conversation);
        let place = Admission::take(&self.0.admissions, &conversation_id);
        let channel = self.clone();
        let task = Promise::start(async move {
            let transport = channel.0.transport.clone();
            // Optional: this turn's own frozen opener, under a live-only Hub lease that
            // ends with the turn. Any failure only leaves Workbench unauthorized.
            let design_open = transport.supports(WORKBENCH_DESIGN_OPEN_CAPABILITY);
            let lease = obj! { "conversationId": conversation_id.as_str(), "messageId": id.as_str() };
            let begin = async {
                if !design_open {
                    return None;
                }
                let turn = transport.request_live("workbench.turn.begin", lease.clone(), Some(&AbortSignal::timeout(5_000))).await.ok()?;
                turn_begin_schema().ok(&turn)
            };
            let turn = begin.await.unwrap_or_default();
            let omitted = turn.prop("workbenchContextOmitted").cloned();
            let scope = TurnScope {
                conversation_id,
                message_id: Some(id.clone()),
                admit: Some(place.admit.clone()),
                canvas_connected: turn.prop("canvasConnected").is_some(),
                connected_plugins: turn.prop("connectedPlugins").filter(|plugins| plugins.as_array().is_some_and(|plugins| !plugins.is_empty())).cloned(),
                workbench: turn.prop("workbench").filter(|_| omitted.is_none()).cloned(),
                workbench_context_omitted: omitted,
                ..Default::default()
            };
            TURN.scope(scope, async move {
                let ran = async {
                    if let Some(previous) = place.previous {
                        previous.await?;
                    }
                    let running = channel.clone();
                    let operation = async move {
                        let mut incoming = running.incoming(&message, &conversation, None, None);
                        incoming.native_review_admission = true;
                        incoming.native_input = admission.native_input;
                        running.deliver(incoming).await?;
                        Ok(Value::Null)
                    };
                    channel.0.receipts.run(&format!("native-turn:{id}"), operation).await.map(drop)
                };
                if let Err(error) = ran.await {
                    channel.report_error(&error);
                }
                // Also after an uncertain begin; before the turn releases its slot.
                if design_open {
                    let _ = transport.request_live("workbench.turn.end", lease, Some(&AbortSignal::timeout(2_000))).await;
                }
                (place.admit)();
                channel.0.processing.borrow_mut().remove(&id);
                transport.refresh_status().await
            })
            .await
        });
        self.0.tasks.add(task.clone());
        task
    }

    /// `settings` is the conversation whose ticket, model, effort and folder
    /// apply when that is not `conversation` itself.
    fn incoming(&self, message: &Value, conversation: &Value, session: Option<SessionFolder>, settings: Option<&Value>) -> IncomingMessage {
        let settings = settings.unwrap_or(conversation);
        let own = |key: &str| message.str_prop(key).unwrap_or("");
        let content = blocks_text(blocks(message));
        // Forwarded slash-prefixed content is reference material, not a fresh command.
        // Cross-Host forwards carry client-supplied origin labels the target Hub cannot verify.
        let forwarded = message.prop("forwardedFrom");
        let prefix = forwarded.map_or(String::new(), |origin| {
            let own = |key: &str| origin.str_prop(key).unwrap_or("");
            let (author, title) = (own("authorName"), own("conversationTitle"));
            if has(origin, "crossHost") {
                let host = match own("sourceHostName") {
                    "" => String::new(),
                    host => format!(" · {host}"),
                };
                format!("[Forwarded by user (unverified origin: {author}{host} · {title})]\n")
            } else {
                format!("[Forwarded message from {author} · {title}]\n")
            }
        });
        // Routing consent comes from this human's text, not a forwarded caption,
        // Bot delegation, card label, filename or any other presentation envelope.
        let bot_source = message.prop("botSource").cloned();
        let asr_routing_text = if own("authorType") == "user" && forwarded.is_none() && bot_source.is_none() {
            let texts: Vec<&str> = blocks(message).iter().filter(|block| is_type(block, "text")).filter_map(|block| block.str_prop("text")).collect();
            texts.join("\n")
        } else {
            String::new()
        };
        // Hub-owned ticket marker, per-conversation model/effort overrides (#343), and conversation-pinned folder:
        // the Bot's own config.json stays unchanged.
        let options = self.0.transport.options();
        let ticket = |key: &str| settings.prop("ticket").and_then(|ticket| ticket.str_prop(key));
        let override_of = |key: &str| {
            let of = |conversation: &Value| conversation.prop(key).and_then(|all| owned(all, &options.bot_id));
            if options.engine.as_deref() == Some("pi") { None } else { of(conversation).or_else(|| of(settings)) }
        };
        let trimmed = |text: Option<&str>| text.map(trim).filter(|text| !text.is_empty()).map(str::to_owned);
        let model = trimmed(ticket("model")).or_else(|| trimmed(override_of("modelOverrides").as_deref()));
        let effort = ticket("effort").map(str::to_owned).filter(|effort| !effort.is_empty()).or_else(|| override_of("effortOverrides"));
        let effort = effort.as_deref().and_then(Effort::from_name);
        let antigravity_conversation =
            options.engine.as_deref() == Some("antigravity") && ticket("model").is_none_or(str::is_empty) && ticket("effort").is_none_or(str::is_empty);
        let folder = match session {
            _ if ticket("workspace").is_some() => ticket("workspace").map(str::to_owned),
            Some(SessionFolder(folder)) => folder,
            None => owned(settings, "workspacePath"),
        };
        let direct = is_type(conversation, "direct");
        let mentioned = || message.arr_prop("mentions").is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(&options.bot_id)));
        IncomingMessage {
            bot_source,
            engine_override: (model.is_some() || effort.is_some() || antigravity_conversation).then_some(EngineOverride {
                model,
                effort,
                antigravity_conversation,
            }),
            workspace_override: folder.filter(|folder| !folder.is_empty()),
            message_id: own("id").to_owned(),
            chat_id: own("conversationId").to_owned(),
            chat_type: if direct { "p2p" } else { "group" }.to_owned(),
            sender_id: format!("gwuser_{}", own("authorId")),
            content: Some(prefix + &content),
            asr_routing_text: Some(asr_routing_text),
            raw_content_type: Some("text".into()),
            resources: resources(message),
            mentioned_bot: direct || mentioned(),
            reply_to_message_id: owned(message, "replyTo").filter(|id| !id.is_empty()),
            create_time: message.f64_prop("createdAt"),
            ..Default::default()
        }
    }
}

/// The attachments of a message, in the order it shows them.
fn resources(message: &Value) -> Vec<ResourceDescriptor> {
    fn walk(resources: &mut Vec<ResourceDescriptor>, elements: Option<&Vec<Value>>) {
        for element in elements.into_iter().flatten() {
            let key = element.str_prop("attachmentId").filter(|key| !key.is_empty());
            if let Some(key) = key.filter(|key| !resources.iter().any(|known| known.file_key.as_deref() == Some(key))) {
                resources.push(ResourceDescriptor {
                    kind: "image".into(),
                    file_key: Some(key.to_owned()),
                    file_name: owned(element, "text"),
                    ..Default::default()
                });
            }
            walk(resources, element.arr_prop("children"));
        }
    }
    let mut resources = Vec::new();
    for block in blocks(message) {
        if let Some(key) = block.str_prop("attachmentId") {
            let kind = block.str_prop("type").filter(|kind| matches!(*kind, "image" | "audio")).unwrap_or("file");
            let title = || block.str_prop("title").filter(|_| kind == "image");
            resources.push(ResourceDescriptor {
                kind: kind.to_owned(),
                file_key: Some(key.to_owned()),
                file_name: block.str_prop("name").or_else(title).map(str::to_owned),
                mime: owned(block, "mime").filter(|_| is_type(block, "file")),
                recording: block.bool_prop("recording").filter(|_| kind == "audio"),
                ..Default::default()
            });
        }
        if is_type(block, "card") {
            walk(&mut resources, block.arr_prop("elements"));
        }
    }
    resources
}
