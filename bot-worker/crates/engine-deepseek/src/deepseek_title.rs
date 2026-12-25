//! `src/codex/deepseek-title.ts`, the worker's side: what it asks the App
//! plugin inside the harness, and what it may hear back.
//!
//! A conversation title is one model call made by the harness that is already
//! running, through its own `llm` service. That call (`writeDeepSeekTitle`)
//! runs inside the harness and stays JavaScript: it names no session, lists no
//! tools and appends nothing.
use tb_engine_api::AdapterUsage;
use tb_js::json::ValueExt;
use tb_js::{JsError, Res, Value, obj, z};

const MAX_ANSWER_CHARS: u32 = 16_384;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeepSeekTitleRoute {
    pub provider: String,
    pub model: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeepSeekTitleRequest {
    pub session_id: String,
    pub text: String,
    /// Used when the harness does not have the conversation loaded.
    pub route: Option<DeepSeekTitleRoute>,
}

impl DeepSeekTitleRequest {
    pub fn to_value(&self) -> Value {
        let route = self.route.as_ref().map(|route| obj! { "provider": route.provider.clone(), "model": route.model.clone() });
        obj! { "sessionId": self.session_id.clone(), "text": self.text.clone(), "route" ?: route }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DeepSeekTitleReply {
    Written {
        text: String,
        usage: Option<AdapterUsage>,
    },
    /// This harness has no such call, so asking again will not help.
    Unsupported,
    Failed {
        usage: Option<AdapterUsage>,
    },
}

impl DeepSeekTitleReply {
    pub(crate) fn of(reply: Option<&Value>) -> Res<Self> {
        let reply = title_reply_schema().parse_opt(reply)?.unwrap_or_default();
        let usage = reply.prop("usage").map(|usage| {
            let count = |key: &str| usage.i64_prop(key).and_then(|count| u64::try_from(count).ok()).unwrap_or(0);
            let cached_tokens = Some(count("cachedTokens"));
            AdapterUsage { input_tokens: count("inputTokens"), output_tokens: count("outputTokens"), cached_tokens, ..AdapterUsage::default() }
        });
        match (reply.str_prop("outcome"), reply.str_prop("text")) {
            (Some("written"), Some(text)) => Ok(Self::Written { text: text.to_owned(), usage }),
            (Some("unsupported"), _) => Ok(Self::Unsupported),
            (Some("failed"), _) => Ok(Self::Failed { usage }),
            _ => Err(JsError::new("Invalid outcome")),
        }
    }
}

tb_js::schema! {
    fn title_usage_schema() = z::strict([
        ("inputTokens", z::number().int().nonnegative()), ("outputTokens", z::number().int().nonnegative()),
        ("cachedTokens", z::number().int().nonnegative()),
    ]);

    fn title_reply_schema() = z::tagged("outcome", [
        z::strict([("outcome", z::literal("written")), ("text", z::string().max(MAX_ANSWER_CHARS)), ("usage", title_usage_schema().optional())]),
        z::strict([("outcome", z::literal("unsupported"))]),
        z::strict([("outcome", z::literal("failed")), ("usage", title_usage_schema().optional())]),
    ]);
}

#[cfg(test)]
mod tests;
