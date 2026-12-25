//! `src/core/stale-response-guard.ts`
use tb_js::re;
use tb_js::string::{head16, len16, nfkc, trim};
use tb_js::time::now_ms;
use tb_media::shared::delivery_tags::extract_delivery_tag_matches;
use tb_media::shared::tool_tags::extract_core_tool_tag_matches;
use tb_state::delivery_obligation_store::{delivery_ledger_enabled, read_delivery_obligations};

const STALE_RESPONSE_MIN_CHARS: usize = 10;
const STALE_RESPONSE_MAX_CHARS: usize = 160;
const RECENT_DELIVERY_WINDOW_MS: i64 = 7 * 24 * 60 * 60_000;
const REPLAY_SAFE_TOOL_NAMES: [&str; 7] = ["glob", "grep", "read", "webfetch", "websearch", "web.search", "app_capability"];

pub fn is_replay_safe_core_tool_name(tool_name: &str) -> bool {
    REPLAY_SAFE_TOOL_NAMES.contains(&trim(tool_name).to_lowercase().as_str())
}

fn normalize_comparable_response(text: &str) -> String {
    let text = nfkc(text);
    let text = re!(r"[\u200B-\u200D\uFEFF]", "u").replace_all(&text, "");
    let text = re!(r"\s+", "u").replace_all(&text, " ");
    re!(r"[，,。.!！?？:：;；、…]+$", "u").replace_all(trim(&text), "").to_lowercase()
}

fn has_delivery_directive(text: &str) -> bool {
    !extract_delivery_tag_matches(text).is_empty() || !extract_core_tool_tag_matches(text).is_empty() || re!(r"```file:[^\n`]+\n[\s\S]*?```", "u").test(text)
}

pub fn is_truncated_previous_core_response(current_text: &str, previous_text: &str) -> bool {
    let current = normalize_comparable_response(current_text);
    is_truncated(&current, previous_text)
}

fn is_truncated(current: &str, previous_text: &str) -> bool {
    let length = len16(current);
    if !(STALE_RESPONSE_MIN_CHARS..=STALE_RESPONSE_MAX_CHARS).contains(&length) {
        return false;
    }
    let previous = normalize_comparable_response(previous_text);
    let Some(rest) = previous.strip_prefix(current) else { return false };
    if len16(rest) < length.div_ceil(2).max(24) {
        return false;
    }
    // A real truncation ends at a sentence boundary in the old answer. Requiring
    // that boundary avoids treating an ordinary shared phrase as a stale reply.
    re!(r"^[\s，,。.!！?？:：;；、…\-–—]", "u").test(head16(rest, 1))
}

pub struct SuspectedStaleResponse<'a> {
    pub state_dir: &'a str,
    pub conversation_key: &'a str,
    pub reply_to: &'a str,
    pub response_text: &'a str,
    pub saw_tool_activity: bool,
    pub saw_unsafe_tool_activity: bool,
}

/// Heuristic diagnostic only. Similar prose is never proof that a new turn
/// belongs to an old session and must not trigger automatic detach/replay.
pub async fn is_suspected_stale_core_response(input: SuspectedStaleResponse<'_>) -> bool {
    if !delivery_ledger_enabled() || !input.saw_tool_activity || input.saw_unsafe_tool_activity || has_delivery_directive(input.response_text) {
        return false;
    }
    let since = (now_ms() - RECENT_DELIVERY_WINDOW_MS) as f64;
    let mut rows = read_delivery_obligations(input.state_dir).await;
    rows.retain(|row| {
        row.channel() == "lark"
            && row.state() == "delivered"
            && row.conversation_key() == Some(input.conversation_key)
            && row.reply_to() != Some(input.reply_to)
            && row.updated_at() >= since
    });
    rows.sort_by(|a, b| b.updated_at().total_cmp(&a.updated_at()));
    let current = normalize_comparable_response(input.response_text);
    rows.iter().take(20).any(|row| is_truncated(&current, row.content()))
}
