//! `src/gateway/context-usage.ts`
use tb_core_api::{Bridge, ConversationScope, CoreChannel};
use tb_engine_api::ContextUsage;
use tb_js::json::ValueExt;
use tb_js::{Res, Value, json, obj, schema, z};
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};
use tb_protocol::context_usage::context_usage_schema;
use tb_protocol::index::id_schema;

use crate::channel::GatewayChannel;

schema! {
    fn request_schema() = z::object([("conversationId", id_schema())]).strict();
}

/// The engine's own context accounting for one conversation, as a passive
/// reading: it never creates or resumes a session, never starts an engine
/// process and never asks the model anything.
pub struct GatewayContextUsage {
    pub bridge: Bridge,
    pub channel: GatewayChannel,
}

impl GatewayContextUsage {
    pub async fn call(&self, raw: Value) -> Res<Value> {
        let request = request_schema().parse(&raw)?;
        let conversation_id = request.str_prop("conversationId").unwrap_or_default();
        // A conversation whose native session binding is not applied here has
        // no session of its own to report.
        if !self.channel.can_steer_conversation(conversation_id).await? {
            return Ok(json!({ "supported": true }));
        }
        let key = build_core_conversation_key(conversation_id, None);
        let scope = ConversationScope::new(stable_core_numeric_id(&key), key);
        // Without a source or an answer of the engine there is no reading.
        let Ok(usage) = self.bridge.get_context_usage(scope, None, true).await else { return Ok(json!({ "supported": false })) };
        let ContextUsage { pressure_tokens, projected_tokens, context_window, auto_compact_tokens } = usage.unwrap_or_default();
        let window = context_window.filter(|window| *window > 0);
        // The binding may have moved to another session while the engine was
        // answering.
        let (Some(used), Some(window), true) = (projected_tokens.or(pressure_tokens), window, self.channel.can_steer_conversation(conversation_id).await?)
        else {
            return Ok(json!({ "supported": true }));
        };
        let compact = auto_compact_tokens.filter(|compact| *compact > 0 && *compact < window);
        context_usage_schema().parse(&obj! { "supported": true, "usedTokens": used, "windowTokens": window, "autoCompactTokens" ?: compact })
    }
}
