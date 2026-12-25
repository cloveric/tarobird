//! `src/core/delivery-recovery.ts`: boot-time redelivery of the obligations
//! recorded by the ledger (`tb_state::delivery_obligation_store`). Runs once per
//! service boot, after the channel connects. Best-effort: a redelivery failure
//! marks the row failed (a later boot retries up to the attempts cap) and never
//! blocks startup.
use std::cell::Cell;
use std::rc::Rc;

use tb_core_api::{Channel, SendInput, SendOptions, ServiceRuntime};
use tb_engine_api::Locale;
use tb_js::json::number_text;
use tb_js::path::join;
use tb_js::promise::LocalFuture;
use tb_js::string::{len16, trim};
use tb_js::{JsError, Map, Res, Value, bail, obj};
use tb_locale::host_t;
use tb_media::delivery_preflight::{CoreDeliveryPreflightInput, extract_whole_response_file_block};
use tb_media::message_normalizer::stable_core_numeric_id;
use tb_runtime::conversation_resume::resolve_conversation_resume;
use tb_runtime::timeline_events::append_timeline_event_best_effort;
use tb_state::delivery_obligation_store::{
    DeliveryChannel, RecoverableDelivery, SweepOptions, mark_delivery_abandoned, mark_delivery_attempting, mark_delivery_delivered, mark_delivery_failed,
    read_delivery_obligation_content, sweep_recoverable_deliveries,
};
use tb_state::session_store::SessionStore;
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};

use crate::delivery::{DeliverResponse, build_core_recovery_response, deliver_core_response};
use crate::delivery_followup::preflight_core_response_delivery_directives;
use crate::redaction::redact_core_error_detail;

const RECOVERY_EVENT: &str = "Lark delivery recovery timeline event";

/// `channel.inConversation`: runs the work as part of the conversation with
/// this id, so that its messages belong there.
pub type InConversation = Rc<dyn Fn(String, LocalFuture<'static, ()>) -> LocalFuture<'static, ()>>;

/// Input of `redeliverRecoveredCoreObligations`.
#[derive(Clone)]
pub struct Redelivery {
    pub channel: Channel,
    pub in_conversation: InConversation,
    pub state_dir: String,
    pub workspace_override: Option<String>,
    pub instance_name: Option<String>,
    pub locale: Locale,
    pub runtime: ServiceRuntime,
    pub log: Option<Rc<dyn Fn(&str)>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RedeliveryCounts {
    pub recovered: usize,
    pub failed: usize,
    pub abandoned: usize,
}

/// Visible prefix for redeliveries that might duplicate an already-received
/// message (crash mid-send / post-rejection retry). Honest at-least-once.
pub fn recovered_reply_marker(locale: Locale) -> String {
    host_t!(locale, "♻️ 服务重启前有一条回复未确认送达，现补发（可能与之前收到的重复）：")
}

pub async fn redeliver_recovered_core_obligations(input: Redelivery) -> RedeliveryCounts {
    let input = Rc::new(input);
    let counts = Rc::new(Cell::new(RedeliveryCounts::default()));
    let claimed = sweep_recoverable_deliveries(
        &input.state_dir,
        SweepOptions { channel: Some(DeliveryChannel::Lark), matches: Some(Rc::new(|row| row.chat_id().starts_with("gw_"))), ..SweepOptions::default() },
    )
    .await;
    for delivery in claimed {
        let chat_id = delivery.row.chat_id().to_owned();
        let recover = recover(input.clone(), delivery, counts.clone());
        (input.in_conversation)(chat_id, Box::pin(recover)).await;
    }
    counts.get()
}

enum Outcome {
    Recovered { content_chars: usize },
    Abandoned,
}

async fn recover(input: Rc<Redelivery>, delivery: RecoverableDelivery, counts: Rc<Cell<RedeliveryCounts>>) {
    let row = &delivery.row;
    let conversation_key = row.conversation_key().map_or_else(|| format!("lark:{}", row.chat_id()), str::to_owned);
    let mut total = counts.get();
    match redeliver(&input, &delivery, &conversation_key).await {
        Ok(Outcome::Abandoned) => total.abandoned += 1,
        Ok(Outcome::Recovered { content_chars }) => {
            total.recovered += 1;
            let detail = format!("redelivered obligation {} (attempt {})", row.id(), number_text(row.attempts()));
            let more = obj! { "withMarker": delivery.needs_marker, "contentChars": content_chars };
            append_event(&input, &delivery, &conversation_key, "success", detail, more, RECOVERY_EVENT).await;
        }
        Err(error) => {
            total.failed += 1;
            let detail = redact_core_error_detail(&error);
            mark_delivery_failed(&input.state_dir, row.id(), Some(&detail)).await;
            append_event(&input, &delivery, &conversation_key, "error", detail.clone(), obj! {}, RECOVERY_EVENT).await;
            log(&input, &format!("delivery recovery failed for obligation {}: {detail}", row.id()));
        }
    }
    counts.set(total);
}

fn log(input: &Redelivery, message: &str) {
    if let Some(log) = &input.log {
        log(message);
    }
}

async fn append_event(input: &Redelivery, delivery: &RecoverableDelivery, conversation_key: &str, outcome: &str, detail: String, more: Value, label: &str) {
    let mut metadata = Map::new();
    metadata.insert("obligationId".to_owned(), delivery.row.id().into());
    metadata.insert("attempts".to_owned(), delivery.row.attempts().into());
    if let Value::Object(more) = more {
        metadata.extend(more);
    }
    let event = TimelineEvent {
        instance_name: input.instance_name.clone().filter(|name| !name.is_empty()),
        channel: Some(TimelineChannel::Gateway),
        chat_id: Some(stable_core_numeric_id(conversation_key)),
        conversation_key: Some(conversation_key.to_owned()),
        outcome: Some(outcome.to_owned()),
        detail: Some(detail),
        metadata: Some(metadata),
        ..TimelineEvent::new(TimelineEventType::DeliveryRecovered)
    };
    append_timeline_event_best_effort(&input.state_dir, event, label).await;
}

/// The folder of a resumed local session, which wins over the chosen one.
async fn resumed_workspace(state_dir: &str, conversation_key: &str) -> Option<String> {
    let session = SessionStore::new(&join(&[state_dir, "session.json"])).find_by_conversation_key_safe(conversation_key).await.ok()?;
    if session.warning.is_some() {
        return None;
    }
    resolve_conversation_resume(session.record.as_ref(), None).map(|resume| resume.workspace_path)
}

async fn redeliver(input: &Rc<Redelivery>, delivery: &RecoverableDelivery, conversation_key: &str) -> Res<Outcome> {
    let (row, state_dir) = (&delivery.row, input.state_dir.as_str());
    let content = read_delivery_obligation_content(state_dir, row).await?;
    let workspace_override = match resumed_workspace(state_dir, conversation_key).await {
        Some(folder) => Some(folder),
        None => input.channel.conversation_workspace(row.chat_id()).await?.or_else(|| input.workspace_override.clone()),
    };
    let rebuilt = build_core_recovery_response(&content);
    let safe_replay = match trim(&rebuilt) {
        "" => host_t!(input.locale, "恢复的回复只包含不适合自动重跑的操作，因此已跳过这些操作。"),
        text => text.to_owned(),
    };
    // A failed row was already attempted and its deterministic path errors
    // were surfaced to the user. Replaying valid siblings cannot fix a
    // missing/refused path; it only duplicates artifacts on every restart.
    let context = CoreDeliveryPreflightInput { state_dir: Some(input.state_dir.clone()), workspace_override: workspace_override.clone(), ..Default::default() };
    let issues = preflight_core_response_delivery_directives(&safe_replay, &context).await.issues;
    if row.state() == "failed" && !issues.is_empty() {
        let mut reasons: Vec<&str> = Vec::new();
        for issue in &issues {
            if !reasons.contains(&issue.reason.as_str()) {
                reasons.push(issue.reason.as_str());
            }
        }
        let detail = format!("unrecoverable delivery directives: {}", reasons.join(", "));
        mark_delivery_abandoned(state_dir, row.id(), Some(&detail)).await;
        let more = obj! { "rejectedPaths": issues.len(), "reasons": reasons };
        let event = format!("abandoned obligation {}: {detail}", row.id());
        append_event(input, delivery, conversation_key, "abandoned", event, more, "Lark delivery recovery abandonment timeline event").await;
        log(input, &format!("delivery recovery abandoned obligation {}: {detail}", row.id()));
        return Ok(Outcome::Abandoned);
    }
    let whole_file = extract_whole_response_file_block(&safe_replay).is_some();
    let reply_to = row.reply_to().filter(|id| !id.is_empty()).map(str::to_owned);
    let reply_in_thread = row.reply_in_thread() == Some(true);
    // A crash during this recovery is also an ambiguous send. A subsequent
    // boot must mark it visibly even if the original row was still pending.
    mark_delivery_attempting(state_dir, row.id()).await;
    let marker = recovered_reply_marker(input.locale);
    let text = if !delivery.needs_marker {
        safe_replay
    } else if whole_file {
        let options = SendOptions { reply_to: reply_to.clone(), reply_in_thread };
        input.channel.send(row.chat_id(), SendInput::Markdown(marker), options).await?;
        safe_replay
    } else {
        format!("{marker}\n\n{safe_replay}")
    };
    let sent = deliver_core_response(DeliverResponse {
        reply_to,
        reply_in_thread,
        workspace_override,
        conversation_key: Some(conversation_key.to_owned()),
        bridge_chat_id: Some(stable_core_numeric_id(conversation_key)),
        instance_name: input.instance_name.clone().filter(|name| !name.is_empty()),
        ..DeliverResponse::new(input.channel.clone(), input.runtime.clone(), row.chat_id(), text, state_dir)
    })
    .await?;
    if !sent.ok {
        bail!("recovered delivery remained unconfirmed");
    }
    mark_delivery_delivered(state_dir, row.id()).await;
    Ok::<_, JsError>(Outcome::Recovered { content_chars: len16(&content) })
}
