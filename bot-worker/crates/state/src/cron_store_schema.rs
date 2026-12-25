use serde::{Deserialize, Serialize};
use tb_js::schema;
use tb_js::z::{self, Schema};
use tb_js::{Res, Value, names};

use crate::cron_timezone::normalize_cron_timezone;
use crate::dates::iso_timestamp;
use crate::json_store::typed;
use tb_locale::locale::locale_schema;

// The first name of each is the default of the stored field.
names! {
    #[derive(Default)]
    CronSessionMode { #[default] NewPerRun = "new_per_run", Reuse = "reuse" }
    #[derive(Default)]
    CronDeliveryMode { #[default] Agent = "agent", Notify = "notify" }
    #[derive(Default)]
    CronChannel { #[default] Telegram = "telegram", Lark = "lark" }
    #[derive(Default)]
    RunOnceTrigger { #[default] Scheduled = "scheduled", Manual = "manual" }
    #[derive(Default)]
    RunOnceStatus { #[default] Started = "started", Unknown = "unknown" }
}

fn timezone() -> Schema {
    z::string().refine_with(&[], "must be a valid IANA timezone", |value| normalize_cron_timezone(value.as_str()).is_some())
}

schema! {
    pub fn cron_job_id_schema() = z::string().refine_with(&[], "cron id must be 8-char lowercase hex", |value| {
        value.as_str().is_some_and(|id| tb_js::re!("^[a-f0-9]{8}$").test(id))
    });
    pub fn cron_session_mode_schema() = z::choice(["reuse", "new_per_run"]);
    pub fn cron_delivery_mode_schema() = z::choice(["agent", "notify"]);
    pub fn cron_locale_schema() = locale_schema();
    pub fn cron_channel_schema() = z::choice(["telegram", "lark"]);
    pub fn cron_run_history_entry_schema() = z::object([
        ("ranAt", iso_timestamp()),
        ("success", z::boolean()),
        ("error", z::string().max(2000).optional()),
    ]);
    pub fn cron_job_record_schema() = z::object([
        ("id", cron_job_id_schema()),
        ("channel", cron_channel_schema().default("telegram")),
        ("chatId", z::number().int()),
        ("messageThreadId", z::number().int().optional()),
        ("userId", z::number().int()),
        ("chatType", z::string().min(1).default("private")),
        ("conversationKey", z::string().min(1).max(300).optional()),
        ("larkChatId", z::string().min(1).max(200).optional()),
        ("larkThreadId", z::string().min(1).max(200).optional()),
        ("larkMessageId", z::string().min(1).max(200).optional()),
        ("locale", cron_locale_schema().optional()),
        ("cronExpr", z::string().min(1).max(120)),
        ("timezone", timezone().optional()),
        ("prompt", z::string().min(1).max(4000)),
        ("description", z::string().max(200).optional()),
        ("enabled", z::boolean().default(true)),
        ("runOnce", z::boolean().default(false)),
        ("targetAt", iso_timestamp().optional()),
        ("sessionMode", cron_session_mode_schema().default("new_per_run")),
        ("deliveryMode", cron_delivery_mode_schema().default("agent")),
        ("mute", z::boolean().default(false)),
        ("silent", z::boolean().default(false)),
        ("timeoutMins", z::number().int().min(0).max(24 * 60).default(30)),
        ("maxFailures", z::number().int().min(1).max(100).default(3)),
        ("createdAt", iso_timestamp()),
        ("updatedAt", iso_timestamp()),
        ("lastRunAt", iso_timestamp().optional()),
        ("lastSuccessAt", iso_timestamp().optional()),
        ("lastError", z::string().max(2000).optional()),
        ("failureCount", z::number().int().min(0).default(0)),
        ("runHistory", z::array(cron_run_history_entry_schema()).max(10).default(Vec::<Value>::new())),
        ("runOnceExecution", z::object([
            ("id", z::uuid()),
            ("startedAt", iso_timestamp()),
            ("trigger", z::choice(["scheduled", "manual"])),
            ("status", z::choice(["started", "unknown"])),
            ("pid", z::number().int().positive()),
            ("bootId", z::string().optional()),
            ("processBirth", z::string().optional()),
            ("machineId", z::string().optional()),
        ]).optional()),
    ]);
    pub fn cron_store_state_schema() = z::object([
        ("schemaVersion", z::number().int().optional()),
        ("jobs", z::array(cron_job_record_schema()).default(Vec::<Value>::new())),
    ]);
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronRunHistoryEntry {
    pub ran_at: String,
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Who started a one-shot job, written before the job has any effect.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunOnceExecution {
    pub id: String,
    pub started_at: String,
    pub trigger: RunOnceTrigger,
    pub status: RunOnceStatus,
    pub pid: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_birth: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
}

/// Fields are in schema order, which is their order on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronJobRecord {
    pub id: String,
    pub channel: CronChannel,
    pub chat_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_thread_id: Option<i64>,
    pub user_id: i64,
    pub chat_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lark_chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lark_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lark_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    pub cron_expr: String,
    /// Always present on jobs that come from a `CronStore`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub enabled: bool,
    pub run_once: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_at: Option<String>,
    pub session_mode: CronSessionMode,
    pub delivery_mode: CronDeliveryMode,
    pub mute: bool,
    pub silent: bool,
    pub timeout_mins: i64,
    pub max_failures: i64,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub failure_count: i64,
    pub run_history: Vec<CronRunHistoryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_once_execution: Option<RunOnceExecution>,
}

impl CronJobRecord {
    /// `CronJobRecordSchema.parse(record)`, which also applies the defaults.
    pub fn parse(value: &Value) -> Res<Self> {
        let value = cron_job_record_schema().parse(value)?;
        typed(value).ok_or_else(|| tb_js::JsError::new("invalid cron job"))
    }

    pub fn validate(&self) -> Res<Self> {
        Self::parse(&serde_json::to_value(self)?)
    }
}
