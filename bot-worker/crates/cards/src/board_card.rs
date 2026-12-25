//! `src/core/board-card.ts`
use tb_board::board_store_schema::{BoardTaskRecord, BoardTaskStatus};
use tb_engine_api::Locale;
use tb_js::Value;
use tb_locale::host_t;
use tb_media::message_normalizer::BridgeChatType;

use crate::elements::{PADDING, callback, hr, markdown, node, plain_text, vertical_body};

pub struct BoardTaskCardInput<'a> {
    pub task: &'a BoardTaskRecord,
    pub markdown: &'a str,
    pub locale: Locale,
    pub conversation_key: &'a str,
    pub bridge_chat_type: BridgeChatType,
    pub bridge_chat_id: i64,
    pub reply_in_thread: bool,
}

/// A task of the board with buttons for what can happen to it next.
pub fn render_core_board_task_card(input: &BoardTaskCardInput) -> Value {
    let (locale, id) = (input.locale, &input.task.id);
    let actions: Vec<(&str, String, &str)> = match input.task.status {
        BoardTaskStatus::Todo => vec![("标记 Ready", format!("/board ready {id}"), "primary")],
        BoardTaskStatus::Ready => vec![("运行", format!("/board run {id}"), "primary")],
        BoardTaskStatus::Running => vec![
            ("心跳", format!("/board heartbeat {id} card ping"), "default"),
            ("完成", format!("/board done {id}"), "primary"),
            ("阻塞", format!("/board block {id} blocked from card"), "danger"),
        ],
        BoardTaskStatus::Blocked => vec![("解除阻塞", format!("/board unblock {id}"), "primary")],
        BoardTaskStatus::Review => {
            vec![("通过", format!("/board approve {id}"), "primary"), ("退回", format!("/board reject {id} rejected from card"), "danger")]
        }
        _ => Vec::new(),
    };
    let columns: Vec<Value> = (actions.into_iter())
        .map(|(label, command, kind)| {
            let value = node! {
                "cctb_lark": "board",
                "command": command,
                "conversationKey": input.conversation_key,
                "bridgeChatType": input.bridge_chat_type.as_str(),
                "bridgeChatId": input.bridge_chat_id,
                "replyInThread" ?: input.reply_in_thread.then_some(true),
            };
            let button = node! { "tag": "button", "text": plain_text(host_t!(locale, label)), "type": kind, "width": "fill", "behaviors": callback(value) };
            node! { "tag": "column", "width": "weighted", "weight": 1, "elements": vec![button] }
        })
        .collect();
    let mut elements = vec![markdown(input.markdown)];
    if !columns.is_empty() {
        elements.push(hr());
        elements.push(node! { "tag": "column_set", "flex_mode": "flow", "columns": columns });
    }
    let title = format!("{} {id}", host_t!(locale, "Board 任务"));
    let template = match input.task.status {
        BoardTaskStatus::Blocked => "red",
        BoardTaskStatus::Done => "green",
        _ => "blue",
    };
    node! {
        "schema": "2.0",
        "config": node! { "update_multi": true, "summary": node! { "content": title.as_str() } },
        "header": node! { "title": plain_text(title), "template": template },
        "body": vertical_body(PADDING, elements),
    }
}
