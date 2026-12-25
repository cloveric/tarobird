//! Cards of their own: notifications of background work, reminders, approvals
//! and messages that wait in the queue.
use tb_engine_api::{ApprovalScopes, Locale, Origin};
use tb_js::json::stringify_pretty;
use tb_js::string::trim;
use tb_js::time::now_ms;
use tb_js::{Value, re};
use tb_locale::host_t;
use tb_media::message_normalizer::BridgeChatType;

use super::CORE_CARD_ANSWER_MAX;
use super::text::{clean_card_text, has_core_file_block_directive, truncate};
use crate::approval_scopes::{ApprovalChoice, approval_scope, approval_scope_label};
use crate::elements::{PADDING, callback, markdown, markdown_with_id, node, plain_text, vertical_body};

/// What a notification says about the background task it comes from.
#[derive(Clone, Debug, PartialEq)]
pub struct BackgroundNotice {
    pub origin: Origin,
    pub context: String,
    pub status: Option<String>,
    /// `contentKind: "command_output"`
    pub command_output: bool,
    pub conversation_work: bool,
}

/// A standalone notification card for an out-of-band background-task
/// completion — a `task_notification` that arrives AFTER its originating turn's
/// run card has already finalized, so there is no live card to render into.
/// Header + cleaned markdown body in one card, matching the bot's card-based UX
/// instead of a bare plain-text message. `None` when the body is empty or holds
/// a file to deliver, so the caller keeps the plain-text path.
pub fn render_core_notification_card(header: &str, body: &str, locale: Locale, background: Option<&BackgroundNotice>) -> Option<Value> {
    if has_core_file_block_directive(body) {
        return None;
    }
    let cleaned = clean_card_text(body, locale);
    if cleaned.is_empty() {
        return None;
    }
    let task = background.map(|background| {
        let status = background.status.as_deref().map(|status| trim(status).to_lowercase());
        let status = match status.as_deref() {
            Some("done" | "completed" | "success" | "succeeded") => "done",
            Some("failed" | "error") => "error",
            Some("interrupted" | "stopped" | "cancelled" | "canceled" | "aborted" | "killed") => "stopped",
            Some("running" | "in_progress") => "running",
            _ => "unknown",
        };
        node! {
            "version": 1,
            "origin": match background.origin { Origin::Bound => "bound", Origin::Unattributed => "unattributed" },
            "status": status,
            "contentKind" ?: background.command_output.then_some("command_output"),
            "conversationWork" ?: background.conversation_work.then_some(true),
        }
    });
    let mut elements = vec![markdown(format!("**{header}**"))];
    elements.extend(background.map(|background| markdown_with_id(background.context.as_str(), Some("background_context".to_owned()))));
    elements.push(markdown(cleaned));
    Some(node! {
        "schema": "2.0",
        "appBackgroundTask" ?: task,
        "config": node! { "update_multi": true, "summary": node! { "content": header } },
        "body": vertical_body(PADDING, elements),
    })
}

/// A standalone card for a fired `notify` cron reminder. Deliberately simple
/// (heading + body) — a reminder is a one-shot push, not a run. The card's
/// `summary` carries the reminder text so the phone notification preview stays
/// meaningful. Each fire sends its own card (separate, never batched), so
/// notifications are preserved exactly as with the plain-text path.
pub fn render_core_reminder_card(body: &str, locale: Locale) -> Value {
    let text = match trim(body) {
        "" => host_t!(locale, "（提醒）"),
        text => text.to_owned(),
    };
    let elements = vec![markdown(format!("**{}**", host_t!(locale, "⏰ 提醒"))), markdown(truncate(&text, CORE_CARD_ANSWER_MAX))];
    node! {
        "schema": "2.0",
        "config": node! {
            "streaming_mode": false,
            "update_multi": true,
            "summary": node! { "content": truncate(&format!("⏰ {text}"), 100) },
        },
        "body": vertical_body(PADDING, elements),
    }
}

/// `CoreApprovalCardInput`
#[derive(Clone, Copy, Debug)]
pub struct ApprovalCardInput<'a> {
    pub request_id: &'a str,
    pub tool_name: &'a str,
    pub tool_input: Option<&'a Value>,
    pub worker_name: Option<&'a str>,
    pub approval_scopes: Option<&'a ApprovalScopes>,
    pub reply_in_thread: bool,
    pub locale: Locale,
    /// When set, the card is rendered resolved (this status line replaces the
    /// buttons) — used to update the card in place after the operator decides.
    pub decided_status: Option<&'a str>,
}

pub fn render_core_approval_card(input: &ApprovalCardInput) -> Value {
    let locale = input.locale;
    let worker = input.worker_name.map(trim).filter(|name| !name.is_empty());
    let worker_tag = match worker {
        Some(name) if locale == Locale::Zh => format!("（来自 `@{name}`）"),
        Some(name) => format!(" (from `@{name}`)"),
        None => String::new(),
    };
    // Permission details are data, not Markdown instructions. A path containing
    // markup or backticks must remain visible exactly as supplied for review.
    let details = input.tool_input.map(|input| {
        let details = stringify_pretty(input);
        let longest = re!("`+").find_iter(&details).map(|run| run.end() - run.start()).max().unwrap_or(0);
        let fence = "`".repeat((longest + 1).max(3));
        format!("\n\n{fence}json\n{details}\n{fence}")
    });
    let mut elements = vec![markdown(format!("**{}**{worker_tag}\n{}{}", host_t!(locale, "请求审批"), input.tool_name, details.unwrap_or_default()))];
    if input.approval_scopes.is_some_and(|scopes| scopes.session == Some("always")) {
        elements.push(markdown(host_t!(locale, "“允许后续调用”采用引擎提供的持续授权选项，生效范围不限于当前轮次。")));
    }
    let decided = input.decided_status.filter(|status| !status.is_empty());
    if let Some(status) = decided {
        // Resolved in place after the operator decided: show the outcome, drop
        // the buttons.
        elements.push(markdown(status));
    } else {
        let choice = |choice, decision, kind| {
            approval_scope(input.approval_scopes, choice)?;
            Some(approval_button_column(input, decision, approval_scope_label(input.approval_scopes, choice, locale, false), kind))
        };
        let columns: Vec<Value> = [
            choice(ApprovalChoice::Once, "allow_once", "primary"),
            choice(ApprovalChoice::Session, "allow_session", "default"),
            Some(approval_button_column(input, "deny", host_t!(locale, "拒绝"), "danger")),
        ]
        .into_iter()
        .flatten()
        .collect();
        elements.push(node! { "tag": "column_set", "columns": columns });
    }
    let summary = match decided {
        Some(status) => format!("{status} — {}", input.tool_name),
        None => host_t!(locale, "请求审批：{0}", input.tool_name),
    };
    let summary = worker.map_or_else(|| summary.clone(), |name| format!("@{name} · {summary}"));
    node! {
        "schema": "2.0",
        "config": node! { "update_multi": true, "summary": node! { "content": summary } },
        "body": vertical_body(PADDING, elements),
    }
}

fn approval_button_column(input: &ApprovalCardInput, decision: &str, text: String, kind: &str) -> Value {
    let button = node! {
        "tag": "button",
        "text": plain_text(text),
        "type": kind,
        "behaviors": callback(node! {
            "cctb_lark": "approval",
            "requestId": input.request_id,
            "decision": decision,
            "replyInThread" ?: input.reply_in_thread.then_some(true),
        }),
    };
    node! { "tag": "column", "width": "weighted", "weight": 1, "elements": vec![button] }
}

const QUEUE_PADDING: &str = "8px 12px 8px 12px";

/// `CoreQueueWaitCardInput`
#[derive(Clone, Copy, Debug)]
pub struct QueueWaitCardInput<'a> {
    pub conversation_key: &'a str,
    pub bridge_chat_type: Option<BridgeChatType>,
    /// Id of this queued task, so the card's button cancels just this task.
    pub task_id: Option<&'a str>,
    pub reply_in_thread: bool,
    pub locale: Locale,
}

fn app_queue(state: &str, task_id: Option<&str>, conversation_key: &str) -> Option<Value> {
    let task_id = task_id.filter(|id| !id.is_empty())?;
    Some(node! { "version": 1, "state": state, "taskId": task_id, "conversationKey": conversation_key, "at": now_ms() })
}

/// A message already admitted to Core (for example behind an async answer)
/// cannot be edited in the Hub's pre-dispatch panel. Keep a compact notice with
/// the real task-scoped cancel action, not a second legacy queue UI.
pub fn render_core_queue_wait_card(input: &QueueWaitCardInput) -> Value {
    let title = host_t!(input.locale, "排队中");
    let mut elements = vec![markdown(format!("**{title}** · {}", host_t!(input.locale, "等待前面的任务结束后自动继续。")))];
    let task_id = input.task_id.filter(|id| !id.is_empty());
    elements.extend(task_id.map(|task_id| {
        node! {
            "tag": "button",
            "element_id": "queued_turn_cancel",
            "text": plain_text(host_t!(input.locale, "取消排队")),
            "type": "default",
            "behaviors": callback(node! {
                "cctb_lark": "stop",
                "conversationKey": input.conversation_key,
                "taskId": task_id,
                "bridgeChatType" ?: input.bridge_chat_type.map(|kind| kind.as_str()),
                "replyInThread" ?: input.reply_in_thread.then_some(true),
            }),
        }
    }));
    node! {
        "schema": "2.0",
        "config": node! { "update_multi": true, "summary": node! { "content": title } },
        "appQueue" ?: app_queue("queued", task_id, input.conversation_key),
        "body": vertical_body(QUEUE_PADDING, elements),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueLifecycle {
    Started,
    Skipped,
}

/// A queued message that began to run or was passed over.
pub fn render_core_queue_lifecycle_card(task_id: Option<&str>, conversation_key: &str, state: QueueLifecycle, text: &str) -> Value {
    let started = state == QueueLifecycle::Started;
    node! {
        "schema": "2.0",
        "config": node! { "update_multi": true, "streaming_mode": started, "summary": node! { "content": text } },
        "appQueue" ?: app_queue(if started { "started" } else { "skipped" }, task_id, conversation_key),
        "body": vertical_body(QUEUE_PADDING, vec![markdown(text)]),
    }
}

/// Read-only terminal card shown in place after a queued task is cancelled from
/// its card (no buttons). `task` is `(task id, conversation key)`.
pub fn render_core_queue_cancelled_card(locale: Locale, task: Option<(&str, &str)>) -> Value {
    let text = host_t!(locale, "已取消此排队任务。");
    node! {
        "schema": "2.0",
        "appQueue" ?: task.and_then(|(task_id, conversation_key)| app_queue("cancelled", Some(task_id), conversation_key)),
        "config": node! { "update_multi": true, "summary": node! { "content": text.as_str() } },
        "body": vertical_body(PADDING, vec![markdown(format!("✅ {text}"))]),
    }
}
