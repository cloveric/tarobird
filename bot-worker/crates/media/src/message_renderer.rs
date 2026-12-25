//! Short replies shared by the engines and the command handlers.
use tb_engine_api::Locale;
use tb_js::Res;
use tb_js::string::{group_digits, to_fixed};

use crate::markdown_chunks::chunk_markdown;
use tb_locale::host_t;

/// Bounded reply chunks preserve the existing shared command contract.
pub fn chunk_reply_message(text: &str) -> Res<Vec<String>> {
    chunk_markdown(text, 4000)
}

pub fn render_session_reset_message(repaired: bool, locale: Locale) -> String {
    let key =
        if repaired { "会话状态不可读，运维需要先修复实例会话状态才能重置此聊天。" } else { "当前聊天的会话已重置。" };
    host_t(locale, key, &[])
}

/// Totals of the usage store. Numbers, because the original adds up whatever
/// numbers the engines report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageTotals {
    pub total_input_tokens: f64,
    pub total_output_tokens: f64,
    pub total_cached_tokens: f64,
    pub total_cost_usd: f64,
    pub request_count: f64,
    pub unmetered_request_count: Option<f64>,
    pub last_updated_at: String,
}

pub fn render_usage_message(usage: &UsageTotals, locale: Locale) -> String {
    let unmetered = usage.unmetered_request_count.unwrap_or(0.0);
    if usage.request_count == 0.0 && unmetered == 0.0 {
        return host_t(locale, "暂无用量数据——处理完一轮请求后再查。", &[]);
    }
    let last_seen = if usage.last_updated_at.is_empty() { "never" } else { usage.last_updated_at.as_str() };
    if usage.request_count == 0.0 && unmetered > 0.0 {
        return host_t(
            locale,
            "累计用量（本实例）：\n• 可计量请求数：0\n• 未返回 token 明细的请求：{0}\n• 说明：当前引擎完成了请求，但没有返回 token 明细；不会假算为 0。\n• 最近更新：{1}",
            &[group_digits(unmetered).into(), last_seen.into()],
        );
    }
    let mut lines = vec![host_t(locale, "累计用量（本实例）：\n• 请求数：{0}", &[group_digits(usage.request_count).into()])];
    if unmetered > 0.0 {
        lines.push(host_t(locale, "• 未返回 token 明细的请求：{0}", &[group_digits(unmetered).into()]));
    }
    lines.push(host_t(
        locale,
        "• 输入 tokens：{0}\n• 输出 tokens：{1}\n• 缓存 tokens：{2}\n• 花销：${3}\n• 最近更新：{4}",
        &[
            group_digits(usage.total_input_tokens).into(),
            group_digits(usage.total_output_tokens).into(),
            group_digits(usage.total_cached_tokens).into(),
            to_fixed(usage.total_cost_usd, 4).into(),
            last_seen.into(),
        ],
    ));
    lines.join("\n")
}

pub fn render_unauthorized_message(locale: Locale) -> String {
    host_t(locale, "此聊天未被授权使用该实例。", &[])
}

pub fn render_single_chat_locked_message(locale: Locale) -> String {
    host_t(locale, "此实例已锁定到另一个聊天。若要允许多个聊天，请先显式开启 multi-chat。", &[])
}

pub fn render_pairing_message(code: &str, locale: Locale) -> String {
    host_t(locale, "使用配对码 {0} 配对此私聊", &[code.into()])
}
