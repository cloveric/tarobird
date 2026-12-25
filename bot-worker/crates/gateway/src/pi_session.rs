//! `src/gateway/pi-session.ts`
use std::cell::Cell;
use std::rc::Rc;

use tb_core_api::{Bridge, ControlScope, CoreChannel};
use tb_js::json::{ValueExt, stringify};
use tb_js::{JsError, Res, Value, bail, json, obj, schema, z};
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};
use tb_protocol::index::id_schema;
use tb_protocol::pi_session::{PI_SESSION_CAPABILITY, pi_session_change_schema, pi_session_result_schema, pi_session_snapshot_schema};

use crate::channel::GatewayChannel;
use crate::receipts::{Authorize, ReceiptResult, Receipts};

schema! {
    fn read_schema() = z::object([("conversationId", id_schema()), ("userId", id_schema()), ("botId", id_schema())]).strict();
    fn write_schema() = pi_session_change_schema().extend([("conversationId", id_schema()), ("userId", id_schema())]).strict();
    fn permission_schema() = z::object([("allowed", z::boolean())]).strict();
    fn identity_schema() = z::object([("identity", z::string())]).strict();
}

const STALE: &str = "pi_session_stale";

fn stale() -> Value {
    json!({ "outcome": "rejected", "reason": "stale" })
}

fn unknown() -> Value {
    json!({ "outcome": "unknown", "reason": "uncertain" })
}

struct Inner {
    bridge: Bridge,
    channel: GatewayChannel,
    bot_id: String,
    receipts: Receipts,
}

/// Model controls do not enter the prompt queue, acquire its approvals or
/// resume a session.
#[derive(Clone)]
pub struct GatewayPiSession(Rc<Inner>);

impl GatewayPiSession {
    pub fn new(bridge: Bridge, channel: GatewayChannel, state_dir: &str, bot_id: &str) -> Self {
        Self(Rc::new(Inner { bridge, channel, bot_id: bot_id.to_owned(), receipts: Receipts::new(state_dir) }))
    }

    async fn is_current_session(&self, request: &Value) -> bool {
        let Inner { channel, bot_id, .. } = &*self.0;
        if request.str_prop("botId") != Some(bot_id) || !channel.transport().supports(PI_SESSION_CAPABILITY) {
            return false;
        }
        let (conversation_id, user_id) = (request.str_prop("conversationId").unwrap_or_default(), request.str_prop("userId"));
        let checked = async {
            let params = obj! { "conversationId": conversation_id, "userId": user_id };
            let permission = permission_schema().parse(&*channel.transport().request_live("pi.session.authorize", params, None).await?)?;
            Ok::<_, JsError>(permission.bool_prop("allowed") == Some(true) && channel.can_steer_conversation(conversation_id).await?)
        };
        checked.await.unwrap_or(false)
    }

    pub async fn call(&self, method: &str, raw: Value) -> Res<Value> {
        let reading = match method {
            "pi.session.get" => true,
            "pi.session.set" => false,
            _ => bail!("unsupported_pi_session_operation"),
        };
        let request = Rc::new(if reading { read_schema() } else { write_schema() }.parse(&raw)?);
        if !self.0.channel.transport().supports(PI_SESSION_CAPABILITY) {
            return Ok(if reading { json!({ "supported": false }) } else { json!({ "outcome": "rejected", "reason": "unsupported" }) });
        }
        if !self.is_current_session(&request).await {
            return Ok(if reading { json!({ "supported": true }) } else { stale() });
        }
        let key = build_core_conversation_key(request.str_prop("conversationId").unwrap_or_default(), None);
        let (session, asked) = (self.clone(), request.clone());
        let scope = ControlScope {
            chat_id: stable_core_numeric_id(&key),
            conversation_key: key,
            is_current_session: Some(Rc::new(move || {
                let (session, asked) = (session.clone(), asked.clone());
                Box::pin(async move { Ok(session.is_current_session(&asked).await) })
            })),
        };
        if reading {
            let snapshot = pi_session_snapshot_schema().parse(&self.0.bridge.get_pi_session(scope).await?)?;
            return Ok(if self.is_current_session(&request).await { snapshot } else { json!({ "supported": true }) });
        }
        self.change(request, scope).await
    }

    async fn change(&self, command: Rc<Value>, scope: ControlScope) -> Res<Value> {
        // Reserve the full payload before the side-effect receipt. Even an
        // interrupted change must not let the same request id acquire other
        // parameters.
        let fields = ["botId", "userId", "conversationId", "expectedSession", "action", "value"].map(|key| command.prop(key));
        let identity = stringify(&fields);
        let key = format!("pi.session:{}:{}", command.str_prop("userId").unwrap_or_default(), command.str_prop("requestId").unwrap_or_default());
        let authorize: Authorize = {
            let (session, command) = (self.clone(), command.clone());
            Rc::new(move || {
                let (session, command) = (session.clone(), command.clone());
                Box::pin(async move { if session.is_current_session(&command).await { Ok(()) } else { Err(JsError::new(STALE)) } })
            })
        };
        let admitted = Rc::new(Cell::new(false));
        let changed = async {
            let receipts = &self.0.receipts;
            let reserved = obj! { "identity": identity.as_str() };
            let reservation = receipts.run_with(&format!("{key}:identity"), async move { Ok(reserved) }, 0, Some(authorize.clone())).await?;
            let ReceiptResult::Done(stored) = reservation else { return Ok(unknown()) };
            let stored = identity_schema().ok(&stored.unwrap_or_default());
            if stored.as_ref().and_then(|stored| stored.str_prop("identity")) != Some(&identity) {
                return Ok(stale());
            }
            let (bridge, admitted, command_) = (self.0.bridge.clone(), admitted.clone(), command.clone());
            let change = async move {
                admitted.set(true);
                let change =
                    obj! { "expectedSession" ?: command_.prop("expectedSession"), "action" ?: command_.prop("action"), "value" ?: command_.prop("value") };
                let result = bridge.change_pi_session(scope, change).await;
                Ok(result.and_then(|result| pi_session_result_schema().parse(&result)).unwrap_or_else(|_| unknown()))
            };
            let receipt = receipts.run_with(&format!("{key}:change"), change, 0, Some(authorize)).await?;
            // The model may already have changed when access disappears; never
            // label it a safe rejection.
            if !self.is_current_session(&command).await {
                return Ok(unknown());
            }
            match receipt {
                ReceiptResult::Done(result) => pi_session_result_schema().parse(&result.unwrap_or_default()),
                _ => Ok(unknown()),
            }
        };
        Ok(changed.await.unwrap_or_else(|error: JsError| if !admitted.get() && error.message() == STALE { stale() } else { unknown() }))
    }
}
