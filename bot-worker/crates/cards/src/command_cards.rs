//! `src/core/command-cards.ts`: cards for the results of commands.
use tb_engine_api::{Engine, Locale};
use tb_js::string::group_digits;
use tb_js::{Value, time};
use tb_locale::host_t;
use tb_media::message_normalizer::BridgeChatType;
use tb_media::message_renderer::{reported_usage_amount, usage_price_notes};
use tb_media::session_scanner::ScannedSession;
use tb_state::usage_store::UsageTotals;

use crate::elements::{PADDING, callback, hr, markdown, node, note, plain_text, vertical_body};

/// Native command results use the same bounded card protocol as Bot replies.
pub fn render_command_result_card(command: &str, content: &str) -> Value {
    command_card(command, vec![markdown(content)])
}

/// `usage` is `UsageRecord::totals`; days and months are not shown.
pub fn render_command_usage_card(usage: &UsageTotals, locale: Locale, usage_note: &str) -> Value {
    let unmetered = usage.unmetered_request_count.unwrap_or(0.0);
    let metric = |label: &str, value: String| {
        node! {
            "tag": "column", "width": "weighted", "weight": 1, "background_style": "grey", "padding": "10px", "corner_radius": "6px",
            "elements": vec![markdown(format!("{}\n**{value}**", host_t!(locale, label)))],
        }
    };
    let row = |left: Value, right: Value| node! { "tag": "column_set", "flex_mode": "flow", "columns": vec![left, right] };
    let grey = |content: String| node! { "tag": "markdown", "content": content, "text_size": "notation", "text_color": "grey" };
    let mut elements = vec![grey(host_t!(locale, "当前 Bot · 所有对话累计"))];
    if usage.request_count == 0.0 && unmetered == 0.0 {
        elements.push(markdown(host_t!(locale, "暂无用量数据——处理完一轮请求后再查。")));
    } else {
        elements.push(row(metric("可计量请求", group_digits(usage.request_count)), metric("未返回 token 明细", group_digits(unmetered))));
        if usage.request_count > 0.0 {
            elements.push(row(metric("输入 tokens", group_digits(usage.total_input_tokens)), metric("输出 tokens", group_digits(usage.total_output_tokens))));
            elements.push(row(metric("缓存 tokens", group_digits(usage.total_cached_tokens)), metric("已记录费用（美元）", reported_usage_amount(usage))));
        }
        elements.extend(usage_price_notes(usage, locale).into_iter().map(markdown));
        if unmetered > 0.0 {
            elements.push(markdown(host_t!(locale, "部分已完成请求没有返回 token 明细，其 token 和费用未知，不能按 0 计算。")));
        }
        if !usage.last_updated_at.is_empty() {
            let updated = time::parse(&usage.last_updated_at).map_or_else(
                || usage.last_updated_at.clone(),
                |at| format!("{} UTC", time::iso(at).chars().take(19).collect::<String>().replacen('T', " ", 1)),
            );
            let content = host_t!(locale, "最近更新：{0}", updated);
            elements.push(node! { "tag": "markdown", "text_size": "notation", "text_color": "grey", "content": content });
        }
    }
    if !usage_note.is_empty() {
        elements.push(hr());
        elements.push(grey(usage_note.to_owned()));
    }
    command_card(&host_t!(locale, "/usage · 累计用量"), elements)
}

fn command_card(title: &str, elements: Vec<Value>) -> Value {
    node! {
        "schema": "2.0",
        "config": node! { "summary": node! { "content": title } },
        "header": node! { "title": plain_text(title) },
        "body": node! { "direction": "vertical", "elements": elements },
    }
}

/// A card with a blue title that can be updated in place.
fn titled_card(title: &str, elements: Vec<Value>) -> Value {
    node! {
        "schema": "2.0",
        "config": node! { "update_multi": true, "summary": node! { "content": title } },
        "header": node! { "title": plain_text(title), "template": "blue" },
        "body": vertical_body(PADDING, elements),
    }
}

pub struct StatusCardInput<'a> {
    pub markdown: &'a str,
    pub locale: Locale,
    pub conversation_key: &'a str,
    pub bridge_chat_type: BridgeChatType,
    pub lark_chat_id: &'a str,
    pub bridge_chat_id: i64,
    pub reply_in_thread: bool,
}

pub fn render_core_status_card(input: &StatusCardInput) -> Value {
    let locale = input.locale;
    let in_thread = input.reply_in_thread.then_some(true);
    let config = node! {
        "cctb_lark": "config",
        "action": "refresh",
        "value": "now",
        "conversationKey": input.conversation_key,
        "bridgeChatType": input.bridge_chat_type.as_str(),
        "larkChatId": input.lark_chat_id,
        "bridgeChatId": input.bridge_chat_id,
        "replyInThread" ?: in_thread,
    };
    let resume = node! {
        "cctb_lark": "resume_scan",
        "conversationKey": input.conversation_key,
        "bridgeChatType": input.bridge_chat_type.as_str(),
        "larkChatId": input.lark_chat_id,
        "bridgeChatId": input.bridge_chat_id,
        "replyInThread" ?: in_thread,
    };
    let column = |label: &str, value: Value, kind: &str| {
        let button = node! { "tag": "button", "text": plain_text(host_t!(locale, label)), "type": kind, "width": "fill", "behaviors": callback(value) };
        node! { "tag": "column", "width": "weighted", "weight": 1, "elements": vec![button] }
    };
    let columns = vec![column("打开配置", config, "primary"), column("恢复会话", resume, "default")];
    let elements = vec![markdown(input.markdown), hr(), node! { "tag": "column_set", "flex_mode": "flow", "columns": columns }];
    titled_card(&host_t!(locale, "/status · 会话状态"), elements)
}

pub struct ResumeScanCardInput<'a> {
    /// The engine whose sessions these are.
    pub kind: Engine,
    pub sessions: &'a [ScannedSession],
    pub locale: Locale,
    pub conversation_key: &'a str,
    pub bridge_chat_type: BridgeChatType,
    pub reply_in_thread: bool,
}

/// The sessions a conversation can continue, each with a button.
pub fn render_core_resume_scan_card(input: &ResumeScanCardInput) -> Value {
    let locale = input.locale;
    let (title, empty) = resume_labels(input.kind);
    let title = host_t!(locale, title);
    let hint = host_t!(locale, if input.sessions.is_empty() { empty } else { "选择一个历史会话，当前会话会绑定到这段上下文。" });
    let mut elements = vec![markdown(format!("**{title}**\n{hint}"))];
    let now = time::now_ms();
    for (index, session) in input.sessions.iter().enumerate() {
        let workspace = session.workspace_path.as_deref();
        let workspace_text = match workspace.filter(|path| !path.is_empty()) {
            Some(path) => format!("workspace: `{}`", escape_code(path)),
            None => format!("workspace: {}", host_t!(locale, "未知")),
        };
        let value = node! {
            "cctb_lark": "resume",
            "engine": input.kind.as_str(),
            "conversationKey": input.conversation_key,
            "bridgeChatType": input.bridge_chat_type.as_str(),
            "replyInThread" ?: input.reply_in_thread.then_some(true),
            "sessionId": session.session_id.as_str(),
            "dirName": session.dir_name.as_str(),
            "displayName": session.display_name.as_str(),
            "workspacePath" ?: workspace,
        };
        let heading = format!("**{}. {}** · {}", option_marker(index), session.display_name, format_time_ago(now - session.modified_at, locale));
        elements.push(hr());
        elements.push(node! {
            "tag": "collapsible_panel",
            "expanded": index == 0,
            "header": node! {
                "title": markdown(heading),
                "vertical_align": "center",
                "icon": node! { "tag": "standard_icon", "token": "down-small-ccm_outlined", "size": "16px 16px" },
                "icon_position": "follow_text",
                "icon_expanded_angle": -180,
            },
            "border": node! { "color": if index == 0 { "blue" } else { "grey" }, "corner_radius": "5px" },
            "vertical_spacing": "8px",
            "padding": "8px 8px 8px 8px",
            "elements": vec![
                note(format!("session: `{}`\n{workspace_text}", escape_code(&session.session_id))),
                node! {
                    "tag": "button",
                    "text": plain_text(host_t!(locale, if input.kind == Engine::Antigravity { "绑定此 conversation" } else { "恢复此会话" })),
                    "type": "primary",
                    "width": "fill",
                    "behaviors": callback(value),
                },
            ],
        });
    }
    titled_card(&title, elements)
}

/// The title, and the text without any session.
fn resume_labels(kind: Engine) -> (&'static str, &'static str) {
    match kind {
        Engine::Omp => ("恢复 oh-my-pi 会话", "没有找到 oh-my-pi 会话。"),
        Engine::Pi => ("恢复 Pi 会话", "没有找到 Pi 会话。"),
        Engine::Opencode => ("恢复 OpenCode 会话", "没有找到 OpenCode 会话。"),
        Engine::Antigravity => ("最近的 Antigravity conversation", "最近 24 小时内没有找到 Antigravity conversation。"),
        Engine::Deepseek => ("恢复 DeepSeek Harness session", "没有找到 DeepSeek Harness session。"),
        Engine::Kimi => ("恢复 Kimi session", "没有找到 Kimi session。"),
        _ => ("恢复历史会话", "最近 1 小时内没有找到本地 session。"),
    }
}

/// `A` to `Z`, then numbers.
pub fn option_marker(index: usize) -> String {
    match u8::try_from(index) {
        Ok(letter) if letter < 26 => char::from(b'A' + letter).to_string(),
        _ => (index + 1).to_string(),
    }
}

fn format_time_ago(ms: i64, locale: Locale) -> String {
    let minutes = ms.div_euclid(60_000).max(0);
    match minutes {
        0 => host_t!(locale, "刚刚"),
        1..60 => host_t!(locale, "{0} 分钟前", minutes),
        _ => host_t!(locale, "{0} 小时 {1} 分钟前", minutes / 60, minutes % 60),
    }
}

fn escape_code(value: &str) -> String {
    value.replace('`', "'")
}
