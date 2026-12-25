//! `src/gateway/teamwork-stop.ts`
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::{Bridge, ControlScope, CoreChannel, ServiceRuntime};
use tb_engine_api::{EngineTask, IsCurrentSession, TaskSnapshot, TaskStatus};
use tb_engine_kit::task_input::engine_task_input;
use tb_engine_kit::turn_cancellation::teamwork_stop_reason;
use tb_js::json::ValueExt;
use tb_js::{AbortSignal, Res, Value, json, obj, time};
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};
use tb_protocol::teamwork_question::is_side_effect_confirmation_card;
use tb_protocol::teamwork_stop::teamwork_stop_input_schema;

use crate::channel::{GatewayChannel, TeamworkTurn};
use crate::receipts::{ReceiptResult, Receipts};

/// What these calls ask of the App connection.
#[async_trait(?Send)]
pub trait TeamworkChannel {
    fn teamwork_turn(&self, conversation_id: &str, message_id: &str) -> Option<Rc<TeamworkTurn>>;
    /// The conversation key of the group session the input runs in.
    fn teamwork_engine_session(&self, conversation_id: &str, message_id: &str) -> Option<String>;
    fn is_input_processing(&self, conversation_id: &str, message_id: &str) -> bool;
    fn is_input_queued(&self, conversation_id: &str, message_id: &str) -> bool;
    fn should_defer_new_input(&self) -> bool;
    async fn can_steer_conversation(&self, conversation_id: &str) -> Res<bool>;
}

#[async_trait(?Send)]
impl TeamworkChannel for GatewayChannel {
    fn teamwork_turn(&self, conversation_id: &str, message_id: &str) -> Option<Rc<TeamworkTurn>> {
        GatewayChannel::teamwork_turn(self, conversation_id, message_id)
    }
    fn teamwork_engine_session(&self, conversation_id: &str, message_id: &str) -> Option<String> {
        GatewayChannel::teamwork_engine_session(self, conversation_id, message_id)
    }
    fn is_input_processing(&self, conversation_id: &str, message_id: &str) -> bool {
        GatewayChannel::is_input_processing(self, conversation_id, message_id)
    }
    fn is_input_queued(&self, conversation_id: &str, message_id: &str) -> bool {
        GatewayChannel::is_input_queued(self, conversation_id, message_id)
    }
    fn should_defer_new_input(&self) -> bool {
        CoreChannel::should_defer_new_input(self)
    }
    async fn can_steer_conversation(&self, conversation_id: &str) -> Res<bool> {
        CoreChannel::can_steer_conversation(self, conversation_id).await
    }
}

fn may_be_running(task: &EngineTask) -> bool {
    matches!(task.status, TaskStatus::Running | TaskStatus::Unknown)
}

fn is_background(task: &EngineTask) -> bool {
    task.mode == "background"
}

fn is_owned(task: &EngineTask, message_id: &str) -> bool {
    is_background(task) && engine_task_input(task).as_deref() == Some(message_id)
}

/// `(conversationId, messageId)`
fn read_input(raw: &Value) -> Res<(String, String)> {
    let input = teamwork_stop_input_schema().parse(raw)?;
    let text = |key: &str| input.str_prop(key).unwrap_or_default().to_owned();
    Ok((text("conversationId"), text("messageId")))
}

/// `running`, `queued`, `unknown` or `inactive`. An exact run of the message
/// core or a native, attributed task can keep its Teamwork input alive.
pub async fn gateway_teamwork_input_status(bridge: &Bridge, channel: &dyn TeamworkChannel, runtime: &ServiceRuntime, raw: &Value) -> Res<&'static str> {
    let (conversation_id, message_id) = read_input(raw)?;
    let core_key = build_core_conversation_key(&conversation_id, None);
    let runs = runtime.active_runs.get(&core_key).into_iter().chain(runtime.concurrent_runs.get(&core_key).into_iter().flatten());
    let active = runs.into_iter().find(|run| run.source_message_id.borrow().as_deref() == Some(&message_id));
    let turn = channel.teamwork_turn(&conversation_id, &message_id);
    let signal: Option<AbortSignal> = turn.map(|turn| turn.controller.signal()).or_else(|| active.as_ref().map(|active| active.abort_controller.signal()));
    let cancelled = || signal.as_ref().is_some_and(AbortSignal::is_aborted) || runtime.chat_queue.is_cancelled(&core_key, &message_id);
    if cancelled() {
        return Ok("inactive");
    }
    if active.is_some() && channel.is_input_processing(&conversation_id, &message_id) {
        return Ok("running");
    }
    let asks_owner = runtime.pending_approvals.values().iter().any(|pending| {
        pending.async_question.is_some()
            && !pending.cancelled.get()
            && pending.conversation_key.as_deref() == Some(&core_key)
            && pending.reply_to.as_deref() == Some(&message_id)
            && pending.ask_user_question_input.as_ref().is_some_and(is_side_effect_confirmation_card)
    });
    if asks_owner {
        return Ok("running");
    }
    if channel.is_input_queued(&conversation_id, &message_id) {
        return Ok("queued");
    }
    let key = channel.teamwork_engine_session(&conversation_id, &message_id).unwrap_or(core_key.clone());
    let snapshot = bridge.list_tasks(stable_core_numeric_id(&key), &key).await?;
    if cancelled() {
        return Ok("inactive");
    }
    let tasks: Vec<_> = snapshot.tasks.iter().filter(|task| snapshot.supported && is_owned(task, &message_id)).collect();
    if tasks.iter().any(|task| task.status == TaskStatus::Running) {
        return Ok("running");
    }
    // A push may already be marked dispatched while a draining worker defers
    // its admission.
    if channel.should_defer_new_input() || tasks.iter().any(|task| task.status == TaskStatus::Unknown) {
        return Ok("unknown");
    }
    Ok("inactive")
}

/// `stopCoreRunForMessage(runtime, key, messageId)`
pub type StopRunForMessage = Rc<dyn Fn(&str, &str)>;

/// Stops exactly one Teamwork input: its turn and the background tasks that
/// are known to belong to it.
pub struct GatewayTeamworkStop {
    bridge: Bridge,
    channel: Rc<dyn TeamworkChannel>,
    receipts: Receipts,
    engine: String,
    stop_run_for_message: StopRunForMessage,
}

impl GatewayTeamworkStop {
    pub fn new(bridge: Bridge, channel: Rc<dyn TeamworkChannel>, state_dir: &str, engine: &str, stop_run_for_message: StopRunForMessage) -> Self {
        Self { bridge, channel, receipts: Receipts::new(state_dir), engine: engine.to_owned(), stop_run_for_message }
    }

    /// Whether interrupting the foreground turn could end other work. Some
    /// engines stop more than the turn; without a usable task list for those,
    /// the other work is preserved.
    fn is_unsafe_foreground_stop(&self, snapshot: Option<&TaskSnapshot>, message_id: &str) -> bool {
        let snapshot = snapshot.filter(|snapshot| snapshot.supported);
        let impact = snapshot.and_then(|snapshot| snapshot.foreground_stop_scope.as_deref());
        match self.engine.as_str() {
            // The Harness cancels only the exact prompt claim and its subagents.
            "deepseek" => return false,
            "codex" => {}
            "claude" if impact == Some("subagents") => {}
            _ => return true,
        }
        let Some(snapshot) = snapshot else { return false };
        let unrelated = |task: &EngineTask| is_background(task) && may_be_running(task) && !is_owned(task, message_id);
        matches!(impact, Some("all" | "subagents"))
            && (snapshot.tasks.len() == 128 || snapshot.tasks.iter().any(|task| unrelated(task) && (impact == Some("all") || task.kind != "shell")))
    }

    pub async fn call(&self, raw: Value) -> Res<Value> {
        let (conversation_id, message_id) = read_input(&raw)?;
        let session = self.channel.teamwork_engine_session(&conversation_id, &message_id);
        let key = session.unwrap_or_else(|| build_core_conversation_key(&conversation_id, None));
        let chat_id = stable_core_numeric_id(&key);
        let read = || async { self.bridge.list_tasks(chat_id, &key).await.ok() };
        let turn = self.channel.teamwork_turn(&conversation_id, &message_id);
        let tasks = read().await;
        let is_current = |turn: &Rc<TeamworkTurn>| self.channel.teamwork_turn(&conversation_id, &message_id).is_some_and(|current| Rc::ptr_eq(&current, turn));
        let mut foreground = "settled";
        if let Some(turn) = turn.filter(|turn| is_current(turn)) {
            let entered = !turn.controller.signal().is_aborted() && turn.engine_entered.get();
            if entered && self.is_unsafe_foreground_stop(tasks.as_ref(), &message_id) {
                foreground = "unsupported";
            } else {
                turn.controller.abort_with(teamwork_stop_reason());
                (self.stop_run_for_message)(&build_core_conversation_key(&conversation_id, None), &message_id);
                foreground = "pending";
                // The worker's normal delivery acknowledgement settles fast
                // interruptions. The Hub never takes an abort for an exit.
                for _ in 0..8 {
                    if !is_current(&turn) {
                        break;
                    }
                    time::sleep(25).await;
                }
            }
        }
        let latest = read().await.or(tasks);
        let Some(latest) = latest.as_ref().filter(|latest| latest.supported) else {
            let unknown = if latest.is_none() { "pending" } else { "unsupported" };
            return Ok(json!({ "foreground": foreground, "background": [], "backgroundUnknown": unknown }));
        };
        let unattributed = |task: &EngineTask| is_background(task) && may_be_running(task) && engine_task_input(task).is_none();
        let swarm = latest.swarm.as_ref().is_some_and(|swarm| swarm.prop("active").is_some_and(ValueExt::truthy));
        let background_unknown = (swarm || latest.tasks.iter().any(unattributed)).then_some("unattributed");
        let mut background = Vec::new();
        for task in latest.tasks.iter().filter(|task| is_owned(task, &message_id)) {
            let outcome = if !may_be_running(task) {
                if task.status == TaskStatus::Stopped { "cancelled" } else { "settled" }
            } else if !task.can_stop {
                "unsupported"
            } else {
                let receipt = self.stop_task(&conversation_id, &message_id, &key, &task.id).await?;
                let current = read().await;
                let stopped = current.as_ref().and_then(|current| current.tasks.iter().find(|known| known.id == task.id && is_owned(known, &message_id)));
                match (stopped, receipt) {
                    (Some(EngineTask { status: TaskStatus::Stopped, .. }), _) => "cancelled",
                    (Some(stopped), _) if !may_be_running(stopped) => "settled",
                    (_, ReceiptResult::Done(Some(result))) if result.str_prop("reason") == Some("unsupported") => "unsupported",
                    _ => "pending",
                }
            };
            background.push(json!({ "taskId": task.id, "outcome": outcome }));
        }
        Ok(obj! { "foreground": foreground, "background": background, "backgroundUnknown" ?: background_unknown })
    }

    async fn stop_task(&self, conversation_id: &str, message_id: &str, key: &str, task_id: &str) -> Res<ReceiptResult> {
        let is_current_session: IsCurrentSession = {
            let (channel, conversation_id) = (self.channel.clone(), conversation_id.to_owned());
            Rc::new(move || {
                let (channel, conversation_id) = (channel.clone(), conversation_id.clone());
                Box::pin(async move { channel.can_steer_conversation(&conversation_id).await })
            })
        };
        let scope = ControlScope { chat_id: stable_core_numeric_id(key), conversation_key: key.to_owned(), is_current_session: Some(is_current_session) };
        let (bridge, message_id, task_id) = (self.bridge.clone(), message_id.to_owned(), task_id.to_owned());
        let receipt = format!("teamwork.stop-task:{message_id}:{task_id}");
        let stop = async move { Ok(json!(bridge.stop_task(scope, &task_id, Some(&message_id)).await?)) };
        self.receipts.run(&receipt, stop).await
    }
}
