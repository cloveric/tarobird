//! Short replies shared by the engines and the command handlers.
use tb_engine_api::Locale;
use tb_js::string::{group_digits, to_fixed};

use tb_locale::host_t;
use tb_state::usage_store::UsageTotals;

pub fn render_session_reset_message(repaired: bool, locale: Locale) -> String {
    let key =
        if repaired { "会话状态不可读，运维需要先修复实例会话状态才能重置此聊天。" } else { "当前聊天的会话已重置。" };
    host_t(locale, key, &[])
}

pub fn reported_usage_amount(usage: &UsageTotals) -> String {
    if usage.total_cost_usd > 0.0 || usage.reported_cost_request_count.is_some_and(|count| count > 0.0) {
        return format!("${}", to_fixed(usage.total_cost_usd, 4));
    }
    "—".to_owned()
}

pub fn usage_price_notes(usage: &UsageTotals, locale: Locale) -> Vec<String> {
    let known = |amount: Option<f64>| amount.filter(|amount| *amount != 0.0);
    let mut notes = Vec::new();
    if let Some(estimate) = known(usage.estimated_cost_usd) {
        let date = usage.estimate_rates_date.as_deref().unwrap_or("—");
        notes.push(host_t(locale, "按 API 标价（核对于 {1}）另估 {0}，不计入预算。", &[format!("${}", to_fixed(estimate, 4)).into(), date.into()]));
    }
    if let Some(unpriced) = known(usage.unpriced_request_count) {
        notes.push(host_t(locale, "{0} 次请求缺少价格。", &[group_digits(unpriced).into()]));
    }
    let legacy = legacy_usage_requests(usage);
    if legacy != 0.0 {
        notes.push(host_t(locale, "{0} 次旧记录没有区分金额来源，不会重新估价。", &[group_digits(legacy).into()]));
    }
    notes
}

/// Requests from before the ledger noted where an amount came from. Whether
/// each of them had one is unknown. (`src/client-protocol/dashboard.ts`)
fn legacy_usage_requests(usage: &UsageTotals) -> f64 {
    let noted = [usage.reported_cost_request_count, usage.estimated_request_count, usage.unpriced_request_count];
    noted.into_iter().fold(usage.request_count, |rest, count| rest - count.unwrap_or(0.0)).max(0.0)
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
        "• 输入 tokens：{0}\n• 输出 tokens：{1}\n• 缓存 tokens：{2}\n• 已上报金额：{3}\n• 最近更新：{4}",
        &[
            group_digits(usage.total_input_tokens).into(),
            group_digits(usage.total_output_tokens).into(),
            group_digits(usage.total_cached_tokens).into(),
            reported_usage_amount(usage).into(),
            last_seen.into(),
        ],
    ));
    lines.extend(usage_price_notes(usage, locale));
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
