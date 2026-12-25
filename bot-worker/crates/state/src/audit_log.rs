//! `audit.log.jsonl`: one line per access decision and handled update.
use serde::{Deserialize, Serialize};
use tb_js::fs::Flag;
use tb_js::string::trim;
use tb_js::z::{Issue, Schema};
use tb_js::{JsError, Map, Res, Value, re, warn};

use crate::audit_log_schema::{audit_event_schema, format_audit_schema_error};
use crate::files::{self, join};
use crate::log_redaction::redact_log_metadata;
use crate::log_rotation::{APPEND_ROTATION_PROBE_INTERVAL, DEFAULT_ROTATE_OPTIONS, rotate_on_append_if_needed};
use crate::secret_redaction::redact_secrets;
pub use tb_engine_kit::error_classification::FailureCategory;
use tb_engine_kit::error_classification::classify_failure;

/// Fields are in schema order, which is their order on disk.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_name: Option<String>,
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

#[derive(Clone, Debug, Default)]
pub struct AuditEventFilter {
    pub tail: Option<usize>,
    pub kind: Option<String>,
    pub chat_id: Option<i64>,
    pub outcome: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AuditSummary {
    pub total_events: usize,
    pub last_success_at: Option<String>,
    pub last_error_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LatestFailureSummary {
    pub timestamp: Option<String>,
    pub category: FailureCategory,
    pub detail: Option<String>,
}

pub fn resolve_audit_log_path(state_dir: &str) -> String {
    join(state_dir, "audit.log.jsonl")
}

/// What differs between the audit and the timeline log.
pub(crate) struct LineLog {
    pub name: &'static str,
    pub schema: fn() -> Schema,
    pub format: fn(&[Issue]) -> String,
}

impl LineLog {
    pub async fn append(&self, file_path: &str, event: &impl Serialize) -> Res {
        let materialized = serde_json::to_value(event).map_err(|error| JsError::new(error.to_string()))?;
        let line = match (self.schema)().safe_parse(Some(&materialized)) {
            Ok(data) => format!("{}\n", tb_js::json::stringify(&data)),
            Err(issues) => return Err(JsError::new(format!("invalid {} event: {}", self.name, (self.format)(&issues)))),
        };
        files::mkdirp(&tb_js::path::dirname(file_path), 0o700).await?;
        // Best-effort runtime rotation; a rotation failure must never drop the event.
        if let Err(error) = rotate_on_append_if_needed(file_path, DEFAULT_ROTATE_OPTIONS, APPEND_ROTATION_PROBE_INTERVAL).await {
            warn!("Failed to rotate {} log: {}", self.name, error.message());
        }
        files::write(file_path, line, 0o600, Flag::Append).await
    }

    /// Lines that do not hold a valid event are counted and dropped.
    pub fn parse<T: for<'de> Deserialize<'de>>(&self, raw: &str) -> Vec<T> {
        let mut dropped = 0;
        let lines = re!(r"\r?\n").split(raw).into_iter().map(trim).filter(|line| !line.is_empty());
        let events = lines
            .filter_map(|line| {
                let event = tb_js::json::parse(line).ok().and_then(|value| (self.schema)().ok(&value)).and_then(|value| serde_json::from_value(value).ok());
                dropped += u32::from(event.is_none());
                event
            })
            .collect();
        if dropped > 0 {
            warn!("Dropped {dropped} invalid {0} log line{1} while parsing {0} history.", self.name, if dropped == 1 { "" } else { "s" });
        }
        events
    }
}

const AUDIT: LineLog = LineLog { name: "audit", schema: audit_event_schema, format: format_audit_schema_error };

/// Defense-in-depth: detail is frequently a raw error message that may carry a
/// bearer token or `*_secret=...` assignment. Scrub before it lands on disk.
pub(crate) fn scrub(detail: &mut Option<String>, metadata: &mut Option<Map<String, Value>>, timestamp: &mut Option<String>) {
    *detail = detail.as_deref().map(redact_secrets);
    *metadata = metadata.as_ref().map(redact_log_metadata);
    timestamp.get_or_insert_with(tb_js::time::now_iso);
}

pub async fn append_audit_event(state_dir: &str, mut event: AuditEvent) -> Res {
    scrub(&mut event.detail, &mut event.metadata, &mut event.timestamp);
    AUDIT.append(&resolve_audit_log_path(state_dir), &event).await
}

pub fn parse_audit_events(raw: &str) -> Vec<AuditEvent> {
    AUDIT.parse(raw)
}

pub(crate) fn keep_tail<T>(mut events: Vec<T>, tail: Option<usize>) -> Vec<T> {
    // `slice(-0)` keeps everything.
    if let Some(tail) = tail.filter(|tail| *tail > 0 && *tail < events.len()) {
        events.drain(..events.len() - tail);
    }
    events
}

pub fn filter_audit_events(events: Vec<AuditEvent>, filter: &AuditEventFilter) -> Vec<AuditEvent> {
    let wanted = |filter: &Option<String>| filter.clone().filter(|text| !text.is_empty());
    let (kind, outcome) = (wanted(&filter.kind), wanted(&filter.outcome));
    let kept = events
        .into_iter()
        .filter(|event| kind.as_ref().is_none_or(|kind| event.kind == *kind))
        .filter(|event| filter.chat_id.is_none() || event.chat_id == filter.chat_id)
        .filter(|event| outcome.is_none() || event.outcome == outcome)
        .collect();
    keep_tail(kept, filter.tail)
}

pub fn summarize_audit_events(events: &[AuditEvent]) -> AuditSummary {
    let mut summary = AuditSummary { total_events: events.len(), ..AuditSummary::default() };
    for event in events {
        let Some(timestamp) = &event.timestamp else { continue };
        match event.outcome.as_deref() {
            Some("success") => summary.last_success_at = Some(timestamp.clone()),
            Some("error") => summary.last_error_at = Some(timestamp.clone()),
            _ => {}
        }
    }
    summary
}

pub fn get_latest_failure(events: &[AuditEvent]) -> Option<LatestFailureSummary> {
    let event = events.iter().rev().find(|event| event.outcome.as_deref() == Some("error"))?;
    let stored = event.metadata.as_ref().and_then(|metadata| metadata.get("failureCategory")).and_then(Value::as_str).and_then(FailureCategory::from_name);
    let category = stored.unwrap_or_else(|| classify_failure(event.detail.as_deref().unwrap_or(&event.kind)));
    Some(LatestFailureSummary { timestamp: event.timestamp.clone(), category, detail: event.detail.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{local, temp};
    use tb_js::json;

    fn event(value: Value) -> AuditEvent {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn rotates_an_over_cap_audit_log_from_the_append_path_during_runtime() {
        local(async {
            let root = temp("audit-rotate");
            let path = resolve_audit_log_path(root.path());
            std::fs::write(&path, "x".repeat(10 * 1024 * 1024 + 1)).unwrap();
            append_audit_event(root.path(), event(json!({ "type": "access.allow", "chatId": 123 }))).await.unwrap();
            assert_eq!(std::fs::metadata(format!("{path}.1")).unwrap().len(), 10 * 1024 * 1024 + 1);
            assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
        });
    }

    #[test]
    fn appends_redacted_lines_in_schema_order() {
        local(async {
            let root = temp("audit");
            let mut first = event(
                json!({ "metadata": { "token": "top-secret-token", "nested": { "Authorization": "Bearer nested-token", "error": "request failed: client_secret=nested-secret" }, "list": ["api_key=list-secret"] },
                "type": "update.handle", "outcome": "error", "detail": "request failed: app_secret=super-secret Authorization: Bearer abc.def.ghi" }),
            );
            first.timestamp = Some("2026-04-10T00:00:00.000Z".into());
            append_audit_event(root.path(), first).await.unwrap();
            append_audit_event(root.path(), event(json!({ "type": "access.allow", "instanceName": "default", "chatId": 123, "outcome": "success" })))
                .await
                .unwrap();
            let raw = std::fs::read_to_string(resolve_audit_log_path(root.path())).unwrap();
            let lines: Vec<&str> = raw.lines().collect();
            assert_eq!(
                lines[0],
                r#"{"timestamp":"2026-04-10T00:00:00.000Z","type":"update.handle","outcome":"error","detail":"request failed: app_secret=[redacted] Authorization: Bearer [redacted]","metadata":{"token":"[redacted]","nested":{"Authorization":"[redacted]","error":"request failed: client_secret=[redacted]"},"list":["api_key=[redacted]"]}}"#
            );
            assert!(
                lines[1].starts_with(r#"{"timestamp":"20"#)
                    && lines[1].ends_with(r#"Z","type":"access.allow","instanceName":"default","chatId":123,"outcome":"success"}"#)
            );
            assert_eq!(parse_audit_events(&raw).len(), 2);
            let error = append_audit_event(root.path(), AuditEvent { kind: "x".into(), chat_id: Some(1 << 60), ..Default::default() }).await.unwrap_err();
            assert!(error.message().starts_with("invalid audit event: chatId: "), "{error:?}");
        });
    }

    #[test]
    fn drops_invalid_lines_and_filters_and_summarizes_the_rest() {
        let raw = [
            r#"{bad json"#,
            r#"{"timestamp":"2026-04-10T00:00:00.000Z","type":"update.handle","chatId":"123","outcome":"success"}"#,
            r#"{"timestamp":"2026-04-10T00:01:00.000Z","type":"update.handle","chatId":123,"outcome":"success","extra":1}"#,
            "",
            r#"{"type":"access.allow","chatId":5,"outcome":"error"}"#,
            r#"{"timestamp":"2026-04-10T00:02:00.000Z","type":"access.allow","chatId":5,"outcome":"error"}"#,
        ]
        .join("\r\n");
        let events = parse_audit_events(&raw);
        assert_eq!(events.len(), 3);
        assert_eq!(
            summarize_audit_events(&events),
            AuditSummary { total_events: 3, last_success_at: Some("2026-04-10T00:01:00.000Z".into()), last_error_at: Some("2026-04-10T00:02:00.000Z".into()) }
        );
        let count = |filter: AuditEventFilter| filter_audit_events(events.clone(), &filter).len();
        assert_eq!(count(AuditEventFilter::default()), 3);
        assert_eq!(count(AuditEventFilter { kind: Some("access.allow".into()), tail: Some(1), ..Default::default() }), 1);
        assert_eq!(count(AuditEventFilter { chat_id: Some(123), ..Default::default() }), 1);
        assert_eq!(count(AuditEventFilter { outcome: Some("error".into()), tail: Some(0), ..Default::default() }), 2);
    }

    #[test]
    fn returns_the_latest_categorized_failure() {
        // (events, category, timestamp)
        let cases = [
            (
                vec![
                    json!({ "timestamp": "2026-04-10T00:00:00.000Z", "type": "t", "outcome": "error", "detail": "x", "metadata": { "failureCategory": "auth" } }),
                    json!({ "timestamp": "2026-04-10T00:01:00.000Z", "type": "t", "outcome": "error", "detail": "Error: write access denied", "metadata": { "failureCategory": "workflow-state" } }),
                    json!({ "type": "t", "outcome": "success" }),
                ],
                "workflow-state",
                Some("2026-04-10T00:01:00.000Z"),
            ),
            (
                vec![
                    json!({ "type": "t", "outcome": "error", "detail": "Error: session store unavailable", "metadata": { "failureCategory": "not-a-category" } }),
                ],
                "session-state",
                None,
            ),
            (vec![json!({ "type": "t", "outcome": "error", "detail": "Error: permission denied" })], "write-permission", None),
            (
                vec![
                    json!({ "type": "t", "outcome": "error", "detail": "本轮被模型的内容策略拒绝。", "metadata": { "failureCategory": "engine-content-policy" } }),
                ],
                "engine-content-policy",
                None,
            ),
            (vec![json!({ "type": "boom", "outcome": "error" })], "unknown", None),
        ];
        for (events, category, timestamp) in cases {
            let events: Vec<AuditEvent> = events.into_iter().map(event).collect();
            let failure = get_latest_failure(&events).unwrap();
            assert_eq!((failure.category.as_str(), failure.timestamp.as_deref()), (category, timestamp));
        }
        assert_eq!(get_latest_failure(&[]), None);
    }
}
