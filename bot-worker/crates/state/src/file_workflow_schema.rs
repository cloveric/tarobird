use tb_js::schema;
use tb_js::z;

use crate::dates::iso_timestamp;

schema! {
    pub fn file_workflow_record_schema() = z::object([
        ("uploadId", z::string()),
        ("chatId", z::number().int()),
        ("userId", z::number().int()),
        ("kind", z::choice(["image", "document", "archive"])),
        ("status", z::choice(["preparing", "processing", "awaiting_continue", "completed", "failed"])),
        ("sourceFiles", z::array(z::string())),
        ("derivedFiles", z::array(z::string())),
        ("summary", z::string()),
        ("summaryMessageId", z::number().int().optional()),
        ("extractedPath", z::string().optional()),
        ("createdAt", iso_timestamp()),
        ("updatedAt", iso_timestamp()),
    ]);
    pub fn file_workflow_state_schema() = z::object([
        ("schemaVersion", z::number().int().optional()),
        ("records", z::array(file_workflow_record_schema())),
    ]);
}
