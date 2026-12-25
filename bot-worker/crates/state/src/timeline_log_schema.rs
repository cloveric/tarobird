use tb_js::schema;
use tb_js::z::{self, Issue};

use crate::audit_log_schema::{audit_event_schema, format_first_issue};
use crate::dates::iso_timestamp;
use crate::timeline_log::{TimelineChannel, TimelineEventType};

schema! {
    pub fn timeline_event_schema() = z::object([
        ("timestamp", iso_timestamp().optional()),
        ("type", z::choice(TimelineEventType::ALL.iter().map(|kind| kind.as_str()))),
        ("instanceName", z::string().optional()),
        ("channel", z::choice(TimelineChannel::ALL.iter().map(|channel| channel.as_str())).optional()),
    ]).merge(&audit_event_schema().omit(&["timestamp", "type", "instanceName"]));
}

pub fn format_timeline_schema_error(issues: &[Issue]) -> String {
    format_first_issue(issues, "invalid timeline event")
}
