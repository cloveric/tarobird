//! `src/gateway/engine-tasks.ts`
use std::rc::Rc;

use tb_core_api::{Bridge, ControlScope, CoreChannel, SendInput, SendOptions};
use tb_engine_api::{IsCurrentSession, Locale, StopBackground};
use tb_js::json::ValueExt;
use tb_js::{Res, Value, bail, json, obj, schema, z};
use tb_locale::core_locale::resolve_core_locale;
use tb_locale::is_chinese_locale;
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};
use tb_protocol::engine_tasks::{
    ENGINE_TASK_DETAILS_CAPABILITY, SWARM_TASKS_CAPABILITY, engine_session_recovery_schema, engine_task_control_result_schema,
    engine_task_detail_response_schema, engine_task_snapshot_schema, engine_task_stop_schema, strip_swarm_task_fields, strip_task_detail_fields,
};
use tb_protocol::index::id_schema;

use crate::channel::GatewayChannel;
use crate::receipts::{ReceiptResult, Receipts};

schema! {
    fn list_schema() = z::object([("conversationId", id_schema())]).strict();
    fn detail_schema() = z::object([("conversationId", id_schema()), ("taskId", id_schema())]).strict();
    fn recover_schema() = engine_session_recovery_schema().omit(&["botId"]).extend([("conversationId", id_schema()), ("userId", id_schema())]).strict();
    fn stop_schema() = engine_task_stop_schema().omit(&["botId"]).extend([("conversationId", id_schema()), ("userId", id_schema())]).strict();
    fn stored_recovery_schema() =
        z::object([("conversationId", id_schema()), ("token", id_schema()), ("result", engine_task_control_result_schema())]).strict();
    fn stored_stop_schema() =
        z::object([("conversationId", id_schema()), ("taskId", id_schema()), ("result", engine_task_control_result_schema())]).strict();
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.str_prop(key).unwrap_or_default()
}

fn rejected(reason: &str) -> Value {
    json!({ "outcome": "rejected", "reason": reason })
}

/// Whether the conversation still has the session it had, asked again at
/// every step.
pub(crate) fn current_session(channel: &GatewayChannel, conversation_id: &str) -> IsCurrentSession {
    let (channel, conversation_id) = (channel.clone(), conversation_id.to_owned());
    Rc::new(move || {
        let (channel, conversation_id) = (channel.clone(), conversation_id.clone());
        Box::pin(async move { channel.can_steer_conversation(&conversation_id).await })
    })
}

/// Task controls bypass the foreground queue without obtaining its permissions
/// or cancelling its controller. A task handle never creates or resumes a
/// session.
#[derive(Clone)]
pub struct GatewayEngineTasks {
    bridge: Bridge,
    channel: GatewayChannel,
    state_dir: String,
    receipts: Receipts,
}

impl GatewayEngineTasks {
    pub fn new(bridge: Bridge, channel: GatewayChannel, state_dir: &str) -> Self {
        Self { bridge, channel, state_dir: state_dir.to_owned(), receipts: Receipts::new(state_dir) }
    }

    pub async fn call(&self, method: &str, raw: Value) -> Res<Value> {
        match method {
            "tasks.list" => self.list(text(&list_schema().parse(&raw)?, "conversationId")).await,
            "tasks.detail" => {
                let request = detail_schema().parse(&raw)?;
                self.detail(text(&request, "conversationId"), text(&request, "taskId")).await
            }
            "tasks.recover" => self.recover(recover_schema().parse(&raw)?).await,
            "tasks.stop" => self.stop(stop_schema().parse(&raw)?).await,
            _ => bail!("unsupported_task_operation"),
        }
    }

    async fn list(&self, conversation_id: &str) -> Res<Value> {
        let nothing = || json!({ "supported": true, "tasks": [] });
        if !self.channel.can_steer_conversation(conversation_id).await? {
            return Ok(nothing());
        }
        let key = build_core_conversation_key(conversation_id, None);
        let tasks = self.bridge.list_tasks(stable_core_numeric_id(&key), &key).await?;
        let snapshot = engine_task_snapshot_schema().parse(&json!(tasks))?;
        if !self.channel.can_steer_conversation(conversation_id).await? {
            return Ok(nothing());
        }
        let transport = self.channel.transport();
        if !transport.supports(SWARM_TASKS_CAPABILITY) {
            return engine_task_snapshot_schema().parse(&json!(strip_swarm_task_fields(&tasks)));
        }
        if !transport.supports(ENGINE_TASK_DETAILS_CAPABILITY) {
            return engine_task_snapshot_schema().parse(&json!(strip_task_detail_fields(&tasks)));
        }
        Ok(snapshot)
    }

    async fn detail(&self, conversation_id: &str, task_id: &str) -> Res<Value> {
        let reply = |detail: Option<Value>| engine_task_detail_response_schema().parse(&obj! { "supported": true, "detail": detail });
        if !self.channel.can_steer_conversation(conversation_id).await? {
            return reply(None);
        }
        let key = build_core_conversation_key(conversation_id, None);
        let detail = self.bridge.get_task_detail(stable_core_numeric_id(&key), &key, task_id).await?;
        if !self.channel.can_steer_conversation(conversation_id).await? {
            return reply(None);
        }
        reply(detail)
    }

    fn scope(&self, conversation_id: &str) -> ControlScope {
        let key = build_core_conversation_key(conversation_id, None);
        ControlScope { chat_id: stable_core_numeric_id(&key), conversation_key: key, is_current_session: Some(current_session(&self.channel, conversation_id)) }
    }

    async fn recover(&self, request: Value) -> Res<Value> {
        let key = format!("tasks.recover:{}:{}", text(&request, "userId"), text(&request, "requestId"));
        let (tasks, wanted) = (self.clone(), request.clone());
        let recover = async move {
            let (conversation_id, token) = (text(&wanted, "conversationId"), text(&wanted, "token"));
            let result = if tasks.channel.can_steer_conversation(conversation_id).await? {
                json!(tasks.bridge.recover_session(tasks.scope(conversation_id), token).await?)
            } else {
                rejected("stale")
            };
            Ok(obj! { "conversationId": conversation_id, "token": token, "result": engine_task_control_result_schema().parse(&result)? })
        };
        self.stored(&key, recover, &request, "token", stored_recovery_schema()).await
    }

    async fn stop(&self, request: Value) -> Res<Value> {
        let key = format!("tasks.stop:{}:{}", text(&request, "userId"), text(&request, "requestId"));
        let (tasks, wanted) = (self.clone(), request.clone());
        let stop = async move {
            let (conversation_id, task_id) = (text(&wanted, "conversationId"), text(&wanted, "taskId"));
            let result = if !tasks.channel.can_steer_conversation(conversation_id).await? {
                rejected("stale")
            } else if task_id == "swarm" {
                tasks.stop_swarm(conversation_id).await?
            } else {
                json!(tasks.bridge.stop_task(tasks.scope(conversation_id), task_id, None).await?)
            };
            Ok(obj! { "conversationId": conversation_id, "taskId": task_id, "result": engine_task_control_result_schema().parse(&result)? })
        };
        self.stored(&key, stop, &request, "taskId", stored_stop_schema()).await
    }

    async fn stop_swarm(&self, conversation_id: &str) -> Res<Value> {
        let locale = if is_chinese_locale(resolve_core_locale(&self.state_dir).await) { Locale::Zh } else { Locale::En };
        let key = build_core_conversation_key(conversation_id, None);
        let options = StopBackground { locale: Some(locale), scope: Some("swarm") };
        let stopped = self.bridge.stop_background_work(stable_core_numeric_id(&key), &key, options).await?;
        if !stopped.stopped {
            return Ok(rejected("stale"));
        }
        if let Some(summary) = stopped.summary.filter(|summary| !summary.is_empty()) {
            let told = self.channel.send(conversation_id, SendInput::Text(summary), SendOptions::default());
            let _ = self.channel.in_conversation(conversation_id, told).await;
        }
        Ok(json!({ "outcome": "accepted" }))
    }

    /// Runs the operation at most once. A changed payload under the same
    /// request id must neither return a misleading success from another task
    /// nor start a second side effect.
    async fn stored(&self, key: &str, operation: impl Future<Output = Res<Value>> + 'static, request: &Value, target: &str, schema: z::Schema) -> Res<Value> {
        let ReceiptResult::Done(result) = self.receipts.run(key, operation).await? else {
            return Ok(json!({ "outcome": "unknown", "reason": "uncertain" }));
        };
        let stored = schema.parse(&result.unwrap_or_default())?;
        let same = |key: &str| stored.str_prop(key) == request.str_prop(key);
        Ok(if same("conversationId") && same(target) { stored["result"].clone() } else { rejected("stale") })
    }
}
