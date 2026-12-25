//! `src/gateway/app-widget.ts`: the `app_show_widget` tool.
use std::rc::Rc;

use tb_engine_api::{ToolCall, ToolCallResult, ToolDefinition};
use tb_js::hash::sha256_hex;
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortSignal, Map, Res, Value, obj};

use crate::app_tool_definitions::definition;
use crate::app_tools::{Turn, refusal, reply};
use crate::channel::WidgetPublication;
use crate::receipts::ReceiptResult;
use crate::widget::validate_widget;
use crate::widget_policy::widgets_enabled;

/// The versions of the definition. All are frozen: sessions keep the exact
/// digest of the tools they were started with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetContract {
    /// v4
    First,
    /// v5–v7
    Report,
    /// v8–v13 and new sessions. Keeps the report input for explicit requests
    /// and old-message interoperability.
    Html,
    /// v14, which stated network access.
    Network,
}

pub fn widget_definition(contract: WidgetContract) -> ToolDefinition {
    let property = |kind: &str, description: &str| obj! { "type": kind, "description": description };
    let html = "Publish an interactive visual inline in this chat. Use HTML by default for charts, tables, timelines and custom controls; use report only when the user explicitly requests that format. Use proactively when helpful; text when clearer. No network or host APIs. Read app_capability topic=widgets for design and authoring guidance. Returns a durable messageId; do not duplicate delivery.";
    let network = html.replace("No network or host APIs.", "https/wss network; no host APIs.");
    let (description, report) = match contract {
        WidgetContract::First => (
            "Publish an interactive visual inline in the current chat. Use proactively when a chart, timeline, comparison or local controls help understanding; use text when clearer. Read app_capability topic=widgets for design and authoring guidance. Self-contained HTML/CSS/JavaScript only, no network or host APIs. Returns a durable messageId; do not also send an attachment or delivery directive.",
            None,
        ),
        WidgetContract::Report => (
            "Publish an inline visual report or interactive widget in this chat. Prefer bounded report data for charts, tables and timelines: the App renders it without generated scripts. Read app_capability topic=widgets for the schema and guidance. Returns a durable messageId; do not duplicate delivery.",
            Some(
                "Version 1 report data: columns, rows, optional chart/timeline, metrics, source and note. Read app_capability topic=widgets. Use either report or html.",
            ),
        ),
        WidgetContract::Html | WidgetContract::Network => (
            if contract == WidgetContract::Html { html } else { &network },
            Some(
                "Only on explicit user request: version 1 structured report data. Read app_capability topic=widgets for its schema. Otherwise use html. Never supply both.",
            ),
        ),
    };
    let properties = obj! {
        "title": property("string", "Short title, up to 160 characters."),
        "summary": property("string", "Readable conclusion, key values and sources for fallback/search/quotes, up to 4000 characters."),
        "html": property("string", "HTML fragment with optional inline style and classic script, max 128 KiB UTF-8. Responsive from 280px. Use host theme variables, native SVG/CSS and local interactions."),
        "report" ?: report.map(|description| property("object", description))
    };
    let required: &[&str] = if report.is_some() { &["title", "summary"] } else { &["title", "summary", "html"] };
    let one_of = report.map(|_| [obj! { "required": ["html"] }, obj! { "required": ["report"] }]);
    definition(
        "app_show_widget",
        description,
        obj! { "type": "object", "properties": properties, "required": required, "additionalProperties": false, "oneOf" ?: one_of },
    )
}

pub(crate) async fn deliver_app_widget(turn: Rc<Turn>, call: ToolCall, signal: AbortSignal) -> Res<ToolCallResult> {
    let widget = match validate_widget(&call.arguments) {
        Ok(widget) => widget,
        Err(error) => return refusal(obj! { "error": "invalid_widget", "detail": error.message(), "published": false }),
    };
    let fingerprint = sha256_hex(stringify(&widget));
    let key = format!("app-widget:{}:{}:{}", turn.input.conversation_id, call.session_id, call.call_id);
    let message_id = format!("msg_{}", &sha256_hex(&key)[..32]);
    let operation = publish_widget(turn.clone(), widget, message_id, fingerprint.clone(), call, signal.clone());
    let ReceiptResult::Done(saved) = turn.input.receipts.run(&key, Box::pin(operation)).await? else {
        let error = if signal.is_aborted() { "turn_ended" } else { "delivery_uncertain" };
        return refusal(obj! { "error": error, "hint": "Check history before retrying; this call will not publish twice." });
    };
    let mut visible = match saved {
        Some(Value::Object(saved)) => saved,
        _ => Map::new(),
    };
    if visible.shift_remove("fingerprint").as_ref().and_then(Value::as_str) != Some(fingerprint.as_str()) {
        return refusal(obj! { "error": "tool_call_id_reused_with_different_arguments" });
    }
    let failed = visible.get("error").is_some_and(ValueExt::truthy);
    if failed { refusal(visible.into()) } else { reply(visible.into()) }
}

async fn publish_widget(turn: Rc<Turn>, widget: Value, message_id: String, fingerprint: String, call: ToolCall, signal: AbortSignal) -> Res<Value> {
    signal.throw_if_aborted()?;
    let refused = |error: &str| Ok(obj! { "fingerprint": fingerprint.as_str(), "error": error, "published": false });
    // Check only inside the operation: a durable successful replay must retain
    // its receipt even if the user subsequently disabled new publications.
    if !turn.widgets_enabled || !widgets_enabled() {
        return refused("widgets_disabled");
    }
    let Some(channel) = turn.input.channel.live() else { return refused("widget_delivery_unavailable") };
    let title = widget["title"].clone();
    let (conversation_id, reply_to) = (turn.input.conversation_id.clone(), turn.input.reply_to.clone());
    match channel.send_widget(WidgetPublication { conversation_id, message_id, reply_to, widget, signal }).await {
        Ok((message_id, source)) => {
            if let Some(on_activity) = &call.on_activity {
                on_activity();
            }
            Ok(obj! { "fingerprint": fingerprint.as_str(), "delivered": true, "messageId": message_id, "title": title, "source" ?: source })
        }
        // The authoritative Hub may disable publication after our local check.
        // Its explicit denial is definite; network failures remain uncertain.
        Err(error) if matches!(error.message(), "widgets_disabled" | "widget_settings_unavailable") => refused(error.message()),
        Err(error) => Err(error),
    }
}
