//! `src/runtime/timeline-events.ts`: which engine events the timeline log
//! keeps, and what it stores of them.
use tb_engine_api::{EngineStreamEvent, Origin, ScopedEvent, TextEvent, ToolUse};
use tb_js::json::{Map, Value};
use tb_js::string::len16;
use tb_js::warn;
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, append_timeline_event};

/// Persist semantic milestones, not token-level rendering noise. Live cards and
/// delivery handlers still receive every event; only the diagnostic timeline is
/// compacted so a single verbose turn cannot rotate away useful history.
pub fn should_persist_engine_timeline_event(event: &EngineStreamEvent) -> bool {
    match event {
        EngineStreamEvent::Thinking(_) | EngineStreamEvent::ToolProgress(_) => false,
        EngineStreamEvent::AssistantText(text) => !text.delta,
        EngineStreamEvent::Scoped(scoped) => match &scoped.event {
            ScopedEvent::Thinking(_) | ScopedEvent::ToolProgress(_) => false,
            ScopedEvent::AssistantText(text) => !text.delta,
            _ => true,
        },
        _ => true,
    }
}

/// The fields every kind of event is asked for.
#[derive(Default)]
struct Common<'a> {
    tool_name: Option<&'a str>,
    text: Option<&'a str>,
    status: Option<&'a str>,
    task_id: Option<&'a str>,
    request_id: Option<&'a str>,
    session_id: Option<&'a str>,
    suppressed: Option<bool>,
}

impl<'a> Common<'a> {
    fn text(event: &'a TextEvent) -> Self {
        Self { text: Some(&event.text), session_id: event.session_id.as_deref(), ..Self::default() }
    }
    fn tool(event: &'a ToolUse) -> Self {
        Self { tool_name: Some(&event.tool_name), session_id: event.session_id.as_deref(), ..Self::default() }
    }
    fn state(status: &'a str, session_id: &'a Option<String>) -> Self {
        Self { status: Some(status), session_id: session_id.as_deref(), ..Self::default() }
    }

    fn write(self, out: &mut Map<String, Value>) {
        let mut add = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                out.insert(key.to_owned(), value);
            }
        };
        add("toolName", self.tool_name.map(Value::from));
        add("textChars", self.text.map(|text| len16(text).into()));
        add("status", self.status.map(Value::from));
        add("taskId", self.task_id.map(Value::from));
        add("requestId", self.request_id.map(Value::from));
        add("sessionId", self.session_id.map(Value::from));
        add("userDeliverySuppressed", self.suppressed.map(Value::from));
    }
}

fn origin_name(origin: Origin) -> &'static str {
    match origin {
        Origin::Bound => "bound",
        Origin::Unattributed => "unattributed",
    }
}

/// Metadata without message text or tool input. The keys keep the order of the
/// original, which is their order in the log.
pub fn engine_event_timeline_metadata(event: &EngineStreamEvent) -> Map<String, Value> {
    use EngineStreamEvent as Event;
    let mut out = Map::new();
    let mut add = |key: &str, value: Value| {
        out.insert(key.to_owned(), value);
    };
    let common = match event {
        Event::EngineRetry { status, attempt, reason, delay_ms, session_id } => {
            add("retryReason", reason.as_str().into());
            add("retryAttempt", (*attempt).into());
            add("retryDelayMs", (*delay_ms).into());
            Common::state(status, session_id)
        }
        Event::SubagentActivity { id, kind, agent_id, label, model, effort, session_id, .. } => {
            add("activityId", id.as_str().into());
            add("agentId", agent_id.as_str().into());
            add("agentLabel", label.as_str().into());
            for (key, value) in [("model", model), ("effort", effort)] {
                if let Some(value) = value {
                    add(key, value.as_str().into());
                }
            }
            Common::state(kind, session_id)
        }
        Event::BackgroundReviewWait { status, session_id, .. }
        | Event::NativeInputWait { status, session_id, .. }
        | Event::ContextCompaction { status, session_id, .. } => Common::state(status, session_id),
        Event::PlanUpdate { session_id, .. } | Event::Session { session_id } => Common { session_id: session_id.as_deref(), ..Common::default() },
        Event::HistoryAnchor { .. } => Common::default(),
        Event::AssistantText(event) | Event::Thinking(event) => Common::text(event),
        Event::ToolUse(event) | Event::PermissionRequest(event) => Common::tool(event),
        Event::ToolResult(event) => Common { tool_name: event.tool_name.as_deref(), session_id: event.session_id.as_deref(), ..Common::default() },
        Event::ToolProgress(event) => Common { text: Some(&event.text), session_id: event.session_id.as_deref(), ..Common::default() },
        Event::UserInputRequest { tool_name, request_id, session_id, .. } => {
            Common { tool_name: Some(tool_name), request_id: request_id.as_deref(), session_id: session_id.as_deref(), ..Common::default() }
        }
        Event::Result(event) => Common { text: Some(&event.text), session_id: event.session_id.as_deref(), ..Common::default() },
        Event::BackgroundTaskStarted { origin, task_id, session_id, .. } => {
            if let Some(origin) = origin {
                add("taskOrigin", origin_name(*origin).into());
            }
            Common { task_id: Some(task_id), session_id: session_id.as_deref(), ..Common::default() }
        }
        Event::BackgroundTaskFinished { origin, task_id, session_id, status, .. } => {
            if let Some(origin) = origin {
                add("taskOrigin", origin_name(*origin).into());
            }
            Common { task_id: Some(task_id), status: status.as_deref(), session_id: session_id.as_deref(), ..Common::default() }
        }
        Event::TaskNotification(event) => {
            if let Some(origin) = event.origin {
                add("taskOrigin", origin_name(origin).into());
            }
            if let Some(reason) = event.reason.as_deref().filter(|reason| !reason.is_empty()) {
                add("notificationReason", reason.into());
            }
            Common {
                text: Some(&event.text),
                status: event.status.as_deref(),
                task_id: event.task_id.as_deref(),
                session_id: event.session_id.as_deref(),
                suppressed: event.suppress_user_delivery,
                ..Common::default()
            }
        }
        Event::Scoped(scoped) => {
            scoped_common(&scoped.event).write(&mut out);
            out.insert("scopeId".to_owned(), scoped.scope.id.as_str().into());
            out.insert("scopeKind".to_owned(), tb_js::json!(scoped.scope.kind));
            if let Some(parent) = &scoped.scope.parent_id {
                out.insert("parentScopeId".to_owned(), parent.as_str().into());
            }
            out.insert("taskOrigin".to_owned(), origin_name(scoped.origin).into());
            return out;
        }
    };
    common.write(&mut out);
    out
}

fn scoped_common(event: &ScopedEvent) -> Common<'_> {
    match event {
        ScopedEvent::Thinking(event) | ScopedEvent::AssistantText(event) => Common::text(event),
        ScopedEvent::ToolUse(event) | ScopedEvent::PermissionRequest(event) => Common::tool(event),
        ScopedEvent::ToolResult(event) => Common { tool_name: event.tool_name.as_deref(), session_id: event.session_id.as_deref(), ..Common::default() },
        ScopedEvent::ToolProgress(event) => Common { text: Some(&event.text), session_id: event.session_id.as_deref(), ..Common::default() },
        ScopedEvent::Result(event) => Common { text: Some(&event.text), session_id: event.session_id.as_deref(), ..Common::default() },
        // Counted as a result without text.
        ScopedEvent::ScopeStatus { status, .. } => Common { text: Some(""), status: Some(status), ..Common::default() },
    }
}

/// The usual `label`, which names the event in the log line of a failed write.
pub const TIMELINE_EVENT: &str = "timeline event";

pub async fn append_timeline_event_best_effort(state_dir: &str, mut event: TimelineEvent, label: &str) {
    // The App is the only channel here; stored jobs may still name the old one.
    if event.channel == Some(TimelineChannel::Lark) {
        event.channel = Some(TimelineChannel::Gateway);
    }
    if let Err(error) = append_timeline_event(state_dir, event).await {
        warn!("Failed to persist {label}: {}", error.message());
    }
}

#[cfg(test)]
#[path = "timeline_events_tests.rs"]
mod tests;
