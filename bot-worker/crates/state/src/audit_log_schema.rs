use tb_js::schema;
use tb_js::z::{self, Issue};

use crate::dates::iso_timestamp;

schema! {
    pub fn audit_event_schema() = z::object([
        ("timestamp", iso_timestamp().optional()),
        ("type", z::string()),
        ("instanceName", z::string().optional()),
        ("chatId", z::number().int().optional()),
        ("messageThreadId", z::number().int().optional()),
        ("conversationKey", z::string().optional()),
        ("userId", z::number().int().optional()),
        ("updateId", z::number().int().optional()),
        ("outcome", z::string().optional()),
        ("detail", z::string().optional()),
        ("metadata", z::record(z::string(), z::unknown()).optional()),
    ]).passthrough();
}

pub(crate) fn format_first_issue(issues: &[Issue], empty: &str) -> String {
    match issues.first() {
        Some(issue) if issue.path.is_empty() => format!("root: {}", issue.message),
        Some(issue) => format!("{}: {}", issue.path_text(), issue.message),
        None => empty.to_owned(),
    }
}

pub fn format_audit_schema_error(issues: &[Issue]) -> String {
    format_first_issue(issues, "invalid audit event")
}
