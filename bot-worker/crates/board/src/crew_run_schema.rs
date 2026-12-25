//! `src/state/crew-run-schema.ts`
use serde::Serialize;
use tb_js::json::{Map, Value, assign};
use tb_js::z;
use tb_locale::locale::locale_schema;
use tb_state::dates::iso_timestamp;

tb_js::schema! {
    pub fn crew_run_stage_schema() = z::object([
        ("status", z::choice(["running", "completed", "failed", "cancelled"])),
        ("updatedAt", iso_timestamp()),
        ("output", z::string().optional()),
        ("subQuestions", z::array(z::string()).optional()),
        ("findings", z::array(z::string()).optional()),
        ("researchPacket", z::string().optional()),
        ("draft", z::string().optional()),
        ("revisionCount", z::number().int().nonnegative().optional()),
        ("verdict", z::choice(["pass", "revise"]).optional()),
        ("issues", z::string().optional()),
        ("detail", z::string().optional()),
    ]).passthrough();

    pub fn crew_run_record_schema() = z::object([
        ("schemaVersion", z::number().int().positive().optional()),
        ("runId", z::string().min(1)),
        ("workflow", z::literal("research-report")),
        ("status", z::choice(["running", "completed", "failed", "cancelled"])),
        ("currentStage", z::choice(["decomposition", "research", "analysis", "writing", "review", "completed"])),
        ("coordinator", z::string().min(1)),
        ("chatId", z::number().int()),
        ("userId", z::number().int()),
        ("locale", locale_schema()),
        ("originalPrompt", z::string()),
        ("createdAt", iso_timestamp()),
        ("updatedAt", iso_timestamp()),
        ("finalOutput", z::string().optional()),
        ("lastError", z::string().optional()),
        ("stages", z::object([
            ("decomposition", crew_run_stage_schema().optional()),
            ("research", crew_run_stage_schema().optional()),
            ("analysis", crew_run_stage_schema().optional()),
            ("writing", crew_run_stage_schema().optional()),
            ("review", crew_run_stage_schema().optional()),
        ]).passthrough()),
    ]).passthrough();
}

/// A crew run as stored. It stays a JSON object, because the workflow builds
/// and changes it with spreads and the file keeps the order that gives.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CrewRunRecord(pub Map<String, Value>);

impl CrewRunRecord {
    pub fn text(&self, key: &str) -> &str {
        self.0.get(key).and_then(Value::as_str).unwrap_or("")
    }
    pub fn run_id(&self) -> &str {
        self.text("runId")
    }
    /// `running`, `completed`, `failed` or `cancelled`.
    pub fn status(&self) -> &str {
        self.text("status")
    }
    pub fn updated_at(&self) -> &str {
        self.text("updatedAt")
    }

    /// `record.key = value`
    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        self.0.insert(key.to_owned(), value.into());
    }
    /// `delete record.key`
    pub fn remove(&mut self, key: &str) {
        self.0.shift_remove(key);
    }

    pub fn stage(&self, name: &str) -> Option<&Map<String, Value>> {
        self.0.get("stages")?.get(name)?.as_object()
    }
    /// `record.stages.name = value`
    pub fn set_stage(&mut self, name: &str, value: Value) {
        if let Some(stages) = self.0.get_mut("stages").and_then(Value::as_object_mut) {
            stages.insert(name.to_owned(), value);
        }
    }
    /// `record.stages.name = { ...(record.stages.name ?? {}), ...fields }`
    pub fn merge_stage(&mut self, name: &str, fields: &Map<String, Value>) {
        let mut stage = self.stage(name).cloned().unwrap_or_default();
        assign(&mut stage, fields);
        self.set_stage(name, stage.into());
    }
}
