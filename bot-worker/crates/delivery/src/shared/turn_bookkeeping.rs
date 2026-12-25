//! `src/core/shared/turn-bookkeeping.ts`: what a shared text command records.
use std::rc::Rc;

use tb_engine_api::{AdapterUsage, Locale};
use tb_engine_kit::error_classification::classify_failure;
use tb_js::promise::LocalFuture;
use tb_js::string::{len16, to_fixed};
use tb_js::time::now_ms;
use tb_js::{Map, Res, Value, obj};
use tb_media::markdown_chunks::chunk_markdown;
use tb_runtime::bridge_turn::{check_budget_availability, record_bridge_turn_usage};
use tb_runtime::timeline_events::{TIMELINE_EVENT, append_timeline_event_best_effort};
use tb_state::audit_events::append_audit_event_best_effort;
use tb_state::audit_log::AuditEvent;
use tb_state::conversation_key::get_conversation_log_scope;
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};

/// `CoreCommandMessage`: transport-neutral input to shared text commands. The
/// numbers are the existing identities of the engines and logs. A message with
/// attachments is never a command here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandMessage {
    pub chat_id: i64,
    pub user_id: i64,
    pub chat_type: String,
    pub message_thread_id: Option<i64>,
    pub conversation_key: String,
    pub text: String,
}

/// `context.api.sendMessage(normalized.chatId, text)`: answers the command.
pub type SendMessage = Rc<dyn Fn(String) -> LocalFuture<'static, Res>>;
/// Observes the same handled outcome written to audit; never changes it.
pub type OnHandleOutcome = Rc<dyn Fn(&'static str, Option<&str>)>;

/// `CoreTurnContext`. Its channel is always the App.
#[derive(Clone)]
pub struct TurnContext {
    pub send_message: SendMessage,
    pub instance_name: Option<String>,
    pub update_id: Option<i64>,
    pub on_handle_outcome: Option<OnHandleOutcome>,
}

/// `detail` and `metadata` of an audit entry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AuditDetail {
    pub detail: Option<String>,
    pub metadata: Option<Map<String, Value>>,
}

fn audit_event(context: &TurnContext, normalized: &CommandMessage, kind: &str, outcome: &str, about: AuditDetail) -> AuditEvent {
    let scope = get_conversation_log_scope(normalized.chat_id, normalized.message_thread_id, Some(&normalized.conversation_key));
    AuditEvent {
        timestamp: None,
        kind: kind.to_owned(),
        instance_name: context.instance_name.clone(),
        chat_id: Some(normalized.chat_id),
        message_thread_id: scope.message_thread_id,
        conversation_key: Some(scope.conversation_key),
        user_id: Some(normalized.user_id),
        update_id: context.update_id,
        outcome: Some(outcome.to_owned()),
        detail: about.detail,
        metadata: about.metadata,
    }
}

/// An event of the command, to be completed.
pub fn timeline_event(context: &TurnContext, normalized: &CommandMessage, kind: TimelineEventType) -> TimelineEvent {
    let scope = get_conversation_log_scope(normalized.chat_id, normalized.message_thread_id, Some(&normalized.conversation_key));
    TimelineEvent {
        instance_name: context.instance_name.clone(),
        channel: Some(TimelineChannel::Gateway),
        chat_id: Some(normalized.chat_id),
        message_thread_id: scope.message_thread_id,
        conversation_key: Some(scope.conversation_key),
        user_id: Some(normalized.user_id),
        update_id: context.update_id,
        ..TimelineEvent::new(kind)
    }
}

pub async fn append_update_handle_audit_event_best_effort(
    state_dir: &str,
    context: &TurnContext,
    normalized: &CommandMessage,
    outcome: &'static str,
    mut about: AuditDetail,
) {
    if let Some(observe) = &context.on_handle_outcome {
        observe(outcome, about.detail.as_deref());
    }
    let is_command = about.metadata.as_ref().and_then(|metadata| metadata.get("command")).is_some_and(Value::is_string);
    if outcome == "error" && about.metadata.as_ref().is_none_or(|metadata| !metadata.contains_key("failureCategory")) {
        let category = classify_failure(about.detail.as_deref().unwrap_or("update.handle"));
        about.metadata.get_or_insert_default().insert("failureCategory".to_owned(), category.as_str().into());
    }
    let audit = audit_event(context, normalized, "update.handle", outcome, about.clone());
    append_audit_event_best_effort(state_dir, audit, "audit event").await;
    let kind = if is_command { TimelineEventType::CommandHandled } else { TimelineEventType::TurnCompleted };
    let AuditDetail { detail, metadata } = about;
    let event = TimelineEvent { outcome: Some(outcome.to_owned()), detail, metadata, ..timeline_event(context, normalized, kind) };
    append_timeline_event_best_effort(state_dir, event, TIMELINE_EVENT).await;
}

pub async fn append_update_reply_audit_event_best_effort(state_dir: &str, context: &TurnContext, normalized: &CommandMessage, about: AuditDetail) {
    append_audit_event_best_effort(state_dir, audit_event(context, normalized, "update.reply", "reply", about), "audit event").await;
}

/// Input of `appendCommandSuccessAuditEventBestEffort`.
#[derive(Clone, Debug, Default)]
pub struct CommandSuccess<'a> {
    /// Epoch milliseconds.
    pub started_at: i64,
    pub command: &'a str,
    pub response_text: Option<&'a str>,
    /// An object.
    pub metadata: Value,
}

pub async fn append_command_success_audit_event_best_effort(state_dir: &str, context: &TurnContext, normalized: &CommandMessage, input: CommandSuccess<'_>) {
    // Engine/session command callers retain their existing chunk contract; Bus
    // commands record the actual count at their own send boundary.
    let chunks = input.response_text.filter(|text| !text.is_empty()).and_then(|text| chunk_markdown(text, 4000).ok());
    let own = input.metadata.as_object().cloned().unwrap_or_default();
    let metadata = obj! {
        "durationMs": now_ms() - input.started_at,
        "command": input.command,
        "attachments": 0,
        "responseChars" ?: input.response_text.map(len16),
        "chunkCount" ?: chunks.map(|chunks| chunks.len()),
        ..own,
    };
    let about = AuditDetail { detail: None, metadata: metadata.as_object().cloned() };
    append_update_handle_audit_event_best_effort(state_dir, context, normalized, "success", about).await;
}

/// `true`: the budget is used up and the user was told.
pub async fn maybe_reply_with_budget_exhausted(
    state_dir: &str,
    budget_usd: Option<f64>,
    locale: Locale,
    context: &TurnContext,
    normalized: &CommandMessage,
) -> Res<bool> {
    let Some(exhausted) = check_budget_availability(state_dir, budget_usd, locale).await? else { return Ok(false) };
    (context.send_message)(exhausted.message).await?;
    let detail = Some("budget exhausted".to_owned());
    append_update_reply_audit_event_best_effort(state_dir, context, normalized, AuditDetail { detail: detail.clone(), metadata: None }).await;
    let metadata = obj! {
        "budgetUsd": exhausted.budget_usd,
        "totalCostUsd": exhausted.usage.totals.total_cost_usd,
    };
    let event = TimelineEvent { detail, metadata: metadata.as_object().cloned(), ..timeline_event(context, normalized, TimelineEventType::BudgetBlocked) };
    append_timeline_event_best_effort(state_dir, event, TIMELINE_EVENT).await;
    Ok(true)
}

pub async fn record_turn_usage_and_budget_audit(
    state_dir: &str,
    budget_usd: Option<f64>,
    context: &TurnContext,
    normalized: &CommandMessage,
    usage: Option<&AdapterUsage>,
) -> Res {
    let recorded = record_bridge_turn_usage(state_dir, usage, budget_usd).await?;
    let Some(budget_usd) = budget_usd.filter(|_| recorded.reached_budget) else { return Ok(()) };
    let totals = &recorded.usage.totals;
    let detail = Some(format!("budget threshold reached: ${} / ${}", to_fixed(totals.total_cost_usd, 4), to_fixed(budget_usd, 2)));
    append_update_reply_audit_event_best_effort(state_dir, context, normalized, AuditDetail { detail: detail.clone(), metadata: None }).await;
    let metadata = obj! {
        "budgetUsd": budget_usd,
        "totalCostUsd": totals.total_cost_usd,
        "requestCount": totals.request_count,
    };
    let event =
        TimelineEvent { detail, metadata: metadata.as_object().cloned(), ..timeline_event(context, normalized, TimelineEventType::BudgetThresholdReached) };
    append_timeline_event_best_effort(state_dir, event, TIMELINE_EVENT).await;
    Ok(())
}
