//! `timeline.log.jsonl`: what happened to each turn.
use serde::{Deserialize, Serialize};
use tb_js::{Map, Res, Value, names};

use crate::audit_log::{LineLog, keep_tail, scrub};
use crate::files::join;
use crate::timeline_log_schema::{format_timeline_schema_error, timeline_event_schema};

names! {
    TimelineEventType {
        InputReceived = "input.received",
        CommandHandled = "command.handled",
        TurnStarted = "turn.started",
        TurnCompleted = "turn.completed",
        TurnRetried = "turn.retried",
        CrewRunStarted = "crew.run.started",
        CrewStageStarted = "crew.stage.started",
        CrewStageCompleted = "crew.stage.completed",
        CrewRunCompleted = "crew.run.completed",
        CrewRunFailed = "crew.run.failed",
        CrewRunCancelled = "crew.run.cancelled",
        WorkflowPrepared = "workflow.prepared",
        WorkflowFailed = "workflow.failed",
        WorkflowCompleted = "workflow.completed",
        EngineEvent = "engine.event",
        EngineEventDeliveryFailed = "engine.event.delivery_failed",
        EngineEventCardFinish = "engine.event.card_finish",
        EngineLockWaiting = "engine.lock.waiting",
        ToolExecuted = "tool.executed",
        ServiceError = "service.error",
        ServiceHealth = "service.health",
        DeliveryLedgerMismatch = "delivery.ledger_mismatch",
        DeliveryRecovered = "delivery.recovered",
        FileAccepted = "file.accepted",
        FileRejected = "file.rejected",
        BudgetBlocked = "budget.blocked",
        BudgetThresholdReached = "budget.threshold_reached",
        CronTriggered = "cron.triggered",
        CronCompleted = "cron.completed",
        CronSkipped = "cron.skipped",
        CronDisabledAfterFailures = "cron.disabled_after_failures",
        CronFailureNotificationFailed = "cron.failure_notification_failed",
    }
    TimelineChannel { Gateway = "gateway", Telegram = "telegram", Bus = "bus", Lark = "lark" }
}

/// Fields are in schema order, which is their order on disk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(rename = "type")]
    pub kind: TimelineEventType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<TimelineChannel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_thread_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
}

impl TimelineEvent {
    pub fn new(kind: TimelineEventType) -> Self {
        Self {
            timestamp: None,
            kind,
            instance_name: None,
            channel: None,
            chat_id: None,
            message_thread_id: None,
            conversation_key: None,
            user_id: None,
            update_id: None,
            outcome: None,
            detail: None,
            metadata: None,
        }
    }

    fn waits_for_turn_pool(&self) -> bool {
        self.kind == TimelineEventType::EngineLockWaiting
            && self.metadata.as_ref().and_then(|metadata| metadata.get("reason")).and_then(Value::as_str) == Some("turn_pool")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineSummary {
    pub total_events: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_turn_completion_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_retry_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_budget_blocked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_crew_run_at: Option<String>,
    pub retry_count: usize,
    pub budget_blocked_count: usize,
    pub service_error_count: usize,
    pub service_health_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_service_health_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_service_health_outcome: Option<String>,
    pub file_rejected_count: usize,
    pub workflow_failed_count: usize,
    pub turn_pool_wait_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_turn_pool_wait_at: Option<String>,
    pub crew_runs_started_count: usize,
    pub crew_runs_completed_count: usize,
    pub crew_runs_failed_count: usize,
}

#[derive(Clone, Debug, Default)]
pub struct TimelineEventFilter {
    pub tail: Option<usize>,
    pub kind: Option<TimelineEventType>,
    pub chat_id: Option<i64>,
    pub outcome: Option<String>,
    pub channel: Option<TimelineChannel>,
}

const TIMELINE: LineLog = LineLog { name: "timeline", schema: timeline_event_schema, format: format_timeline_schema_error };

pub fn resolve_timeline_log_path(state_dir: &str) -> String {
    join(state_dir, "timeline.log.jsonl")
}

pub async fn append_timeline_event(state_dir: &str, mut event: TimelineEvent) -> Res {
    scrub(&mut event.detail, &mut event.metadata, &mut event.timestamp);
    TIMELINE.append(&resolve_timeline_log_path(state_dir), &event).await
}

pub fn parse_timeline_events(raw: &str) -> Vec<TimelineEvent> {
    TIMELINE.parse(raw)
}

pub fn summarize_timeline_events(events: &[TimelineEvent]) -> TimelineSummary {
    use TimelineEventType::*;
    let mut summary = TimelineSummary { total_events: events.len(), ..TimelineSummary::default() };
    for event in events {
        let counter = match event.kind {
            TurnRetried => Some(&mut summary.retry_count),
            BudgetBlocked => Some(&mut summary.budget_blocked_count),
            ServiceError => Some(&mut summary.service_error_count),
            ServiceHealth => Some(&mut summary.service_health_count),
            FileRejected => Some(&mut summary.file_rejected_count),
            WorkflowFailed => Some(&mut summary.workflow_failed_count),
            CrewRunStarted => Some(&mut summary.crew_runs_started_count),
            CrewRunCompleted => Some(&mut summary.crew_runs_completed_count),
            CrewRunFailed => Some(&mut summary.crew_runs_failed_count),
            _ if event.waits_for_turn_pool() => Some(&mut summary.turn_pool_wait_count),
            _ => None,
        };
        if let Some(counter) = counter {
            *counter += 1;
        }
        let Some(timestamp) = event.timestamp.clone().filter(|timestamp| !timestamp.is_empty()) else { continue };
        match event.kind {
            TurnCompleted => summary.last_turn_completion_at = Some(timestamp),
            TurnRetried => summary.last_retry_at = Some(timestamp),
            BudgetBlocked => summary.last_budget_blocked_at = Some(timestamp),
            CrewRunStarted | CrewRunCompleted | CrewRunFailed | CrewRunCancelled => summary.last_crew_run_at = Some(timestamp),
            ServiceHealth => {
                summary.last_service_health_at = Some(timestamp);
                summary.last_service_health_outcome = event.outcome.clone();
            }
            _ if event.waits_for_turn_pool() => summary.last_turn_pool_wait_at = Some(timestamp),
            _ => {}
        }
    }
    summary
}

pub fn filter_timeline_events(events: Vec<TimelineEvent>, filter: &TimelineEventFilter) -> Vec<TimelineEvent> {
    let outcome = filter.outcome.clone().filter(|outcome| !outcome.is_empty());
    let kept = events
        .into_iter()
        .filter(|event| filter.kind.is_none_or(|kind| event.kind == kind))
        .filter(|event| filter.chat_id.is_none() || event.chat_id == filter.chat_id)
        .filter(|event| outcome.is_none() || event.outcome == outcome)
        .filter(|event| filter.channel.is_none() || event.channel == filter.channel)
        .collect();
    keep_tail(kept, filter.tail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{local, temp};

    #[test]
    fn appends_redacted_events_and_rotates_an_over_cap_log() {
        local(async {
            let root = temp("timeline");
            let path = resolve_timeline_log_path(root.path());
            std::fs::write(&path, "x".repeat(10 * 1024 * 1024 + 1)).unwrap();
            let mut event: TimelineEvent = serde_json::from_str(r#"{"metadata":{"tenant_access_token":"t","nested":{"stack":"request failed: api_key=deep"}},"detail":"token=abc","channel":"lark","type":"service.error"}"#).unwrap();
            event.timestamp = Some("2026-04-10T00:00:00.000Z".into());
            append_timeline_event(root.path(), event).await.unwrap();
            assert_eq!(std::fs::metadata(format!("{path}.1")).unwrap().len(), 10 * 1024 * 1024 + 1);
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                concat!(
                    r#"{"timestamp":"2026-04-10T00:00:00.000Z","type":"service.error","channel":"lark","detail":"token=[redacted]","metadata":{"tenant_access_token":"[redacted]","nested":{"stack":"request failed: api_key=[redacted]"}}}"#,
                    "\n"
                )
            );
            let bad = TimelineEvent { timestamp: Some("2026-04-10".into()), ..TimelineEvent::new(TimelineEventType::TurnStarted) };
            assert_eq!(
                append_timeline_event(root.path(), bad).await.unwrap_err().message(),
                "invalid timeline event: timestamp: must be a canonical ISO-8601 timestamp"
            );
        });
    }

    #[test]
    fn parses_filters_and_summarizes() {
        let raw = [
            "{bad json",
            r#"{"type":"no.such.type"}"#,
            r#"{"timestamp":"2026-05-29T00:00:00.000Z","type":"service.health","channel":"lark","outcome":"down"}"#,
            r#"{"timestamp":"2026-05-29T00:00:01.000Z","type":"engine.lock.waiting","channel":"telegram","metadata":{"reason":"turn_pool"}}"#,
            r#"{"timestamp":"2026-05-29T00:00:02.000Z","type":"engine.lock.waiting","metadata":{"reason":"turn"}}"#,
            r#"{"type":"turn.retried"}"#,
            r#"{"timestamp":"2026-05-29T00:00:03.000Z","type":"crew.run.cancelled","chatId":4}"#,
        ]
        .join("\n");
        let events = parse_timeline_events(&raw);
        let summary = summarize_timeline_events(&events);
        assert_eq!(
            summary,
            TimelineSummary {
                total_events: 5,
                retry_count: 1,
                service_health_count: 1,
                last_service_health_at: Some("2026-05-29T00:00:00.000Z".into()),
                last_service_health_outcome: Some("down".into()),
                turn_pool_wait_count: 1,
                last_turn_pool_wait_at: Some("2026-05-29T00:00:01.000Z".into()),
                last_crew_run_at: Some("2026-05-29T00:00:03.000Z".into()),
                ..TimelineSummary::default()
            }
        );
        let count = |filter: TimelineEventFilter| filter_timeline_events(events.clone(), &filter).len();
        assert_eq!(count(TimelineEventFilter { kind: Some(TimelineEventType::EngineLockWaiting), ..Default::default() }), 2);
        assert_eq!(count(TimelineEventFilter { channel: Some(TimelineChannel::Lark), chat_id: None, ..Default::default() }), 1);
        assert_eq!(count(TimelineEventFilter { chat_id: Some(4), tail: Some(9), ..Default::default() }), 1);
    }
}
