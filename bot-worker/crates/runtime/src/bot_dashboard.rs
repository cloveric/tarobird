//! `src/runtime/bot-dashboard.ts`: the overview of a Bot for its owner. Fixed
//! paths, no repair or quarantine writes.
use std::cmp::Ordering;
use std::collections::HashSet;

use tb_board::crew_run_schema::crew_run_record_schema;
use tb_js::json::{self, Map, Value, ValueExt};
use tb_js::string::{compare_code_units, locale_compare};
use tb_js::z::{Issue, Schema, zod_error};
use tb_js::{Res, bail, blocking, fs, obj, path, re, time};
use tb_media::cron_snapshot::CronSnapshotter;
use tb_protocol::config_file_schema::config_file_schema;
use tb_protocol::dashboard::{bot_dashboard_schema, dashboard_usage_bucket_schema};
use tb_protocol::permission_options::{current_permission, permission_options, permission_runtime};
use tb_state::cron_store::parse_cron_store_state;
use tb_state::cron_store_schema::{CronJobRecord, CronRunHistoryEntry};
use tb_state::cron_timezone::{normalize_cron_timezone, resolve_default_cron_timezone};
use tb_state::schema_version::CURRENT_SCHEMA_VERSION;
use tb_state::secret_redaction::redact_secrets;
use tb_state::session_state_schema::session_state_schema;
use tb_state::usage_state_schema::usage_record_schema;

use crate::bounded_read::read_bounded;

const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

fn clean(value: &str, limit: usize) -> String {
    let is_control = |char| matches!(char, '\0'..='\x1f' | '\x7f'..='\u{9f}');
    redact_secrets(value).replace(is_control, " ").chars().take(limit).collect()
}

/// The usual limit of [`clean`].
const TEXT: usize = 2000;

/// Bounded, read-only state reader. Callers supply only fixed Bot-owned paths.
struct Reader<'a> {
    state_dir: &'a str,
    warnings: Vec<String>,
}

impl<'a> Reader<'a> {
    fn new(state_dir: &'a str) -> Self {
        Self { state_dir, warnings: Vec::new() }
    }

    fn warn(&mut self, relative: &str, what: &str) {
        let name = if relative.starts_with("crew-runs/") { "crew-runs" } else { relative };
        self.warnings.push(format!("{name}: {what}"));
    }

    fn raw(&mut self, relative: &str) -> Option<Value> {
        let read = read_bounded(&path::join(&[self.state_dir, relative]), MAX_FILE_BYTES).and_then(|text| {
            let value = json::parse(&text)?;
            if !value.is_object() {
                bail!("invalid state");
            }
            if value.f64_prop("schemaVersion").is_some_and(|version| version > CURRENT_SCHEMA_VERSION as f64) {
                bail!("unsupported schema");
            }
            Ok(value)
        });
        match read {
            Ok(value) => Some(value),
            Err(error) => {
                if !fs::is_missing(&error) {
                    self.warn(relative, "unreadable");
                }
                None
            }
        }
    }

    fn validated(&mut self, relative: &str, schema: Schema) -> Option<Value> {
        let value = self.raw(relative)?;
        let valid = schema.ok(&value);
        if valid.is_none() {
            self.warn(relative, "invalid");
        }
        valid
    }

    /// `null` when nothing usable is stored.
    fn usage(&mut self) -> Value {
        let current = self.validated("usage.json", usage_record_schema());
        let source = if current.is_some() { "current" } else { "last-good" };
        let Some(usage) = current.or_else(|| self.validated("usage.last-good.json", usage_record_schema())) else { return Value::Null };
        if source == "last-good" {
            self.warnings.push("usage.last-good.json: fallback".to_owned());
        }
        obj! {
            "source": source,
            "total": usage_bucket(&usage),
            "daily": self.periods(usage.obj_prop("daily"), false),
            "monthly": self.periods(usage.obj_prop("monthly"), true),
        }
    }

    fn periods(&mut self, value: Option<&Map<String, Value>>, monthly: bool) -> Value {
        let mut result = Map::new();
        for (key, item) in value.into_iter().flatten() {
            let shape = if monthly { re!(r"^\d{4}-\d{2}$") } else { re!(r"^\d{4}-\d{2}-\d{2}$") };
            let day = if monthly { format!("{key}-01") } else { key.clone() };
            let start = time::parse(&format!("{day}T00:00:00.000Z"));
            if !shape.test(key) || start.is_none_or(|start| !time::iso(start).starts_with(&format!("{day}T"))) {
                self.warnings.push("usage.json: invalid period".to_owned());
                continue;
            }
            result.insert(key.clone(), usage_bucket(item));
        }
        result.into()
    }

    /// `null` when the file cannot be used.
    fn cron(&mut self, timezone: Option<&str>) -> Value {
        let Some(stored) = self.raw("cron-jobs.json") else {
            let unreadable = self.warnings.iter().any(|warning| warning.starts_with("cron-jobs.json:"));
            return if unreadable { Value::Null } else { Value::Array(Vec::new()) };
        };
        // The native validation and defaults, including one-shot jobs from before
        // notifications.
        let timezone = normalize_cron_timezone(timezone).unwrap_or_else(resolve_default_cron_timezone);
        match parse_cron_store_state(&stored, &timezone) {
            Ok(state) => cron_rows(&state.jobs),
            Err(_) => {
                self.warn("cron-jobs.json", "invalid");
                Value::Null
            }
        }
    }

    /// The crew run that changed last.
    fn crew(&mut self) -> Option<Value> {
        let root = path::join(&[self.state_dir, "crew-runs"]);
        let files = match crew_run_files(&root) {
            Ok(files) => files,
            Err(error) => {
                if !fs::is_missing(&error) {
                    self.warnings.push("crew-runs: unreadable".to_owned());
                }
                return None;
            }
        };
        let mut latest: Option<Value> = None;
        for name in files {
            let Some(record) = self.validated(&format!("crew-runs/{name}"), crew_run_record_schema()) else { continue };
            let newer = |latest: &Value| {
                let order = |key: &str| compare_code_units(record.str_prop(key).unwrap_or(""), latest.str_prop(key).unwrap_or(""));
                order("updatedAt").then_with(|| order("runId")) == Ordering::Greater
            };
            if latest.as_ref().is_none_or(newer) {
                latest = Some(record);
            }
        }
        latest
    }
}

/// The fields a client knows of a bucket that the state schema accepted.
fn usage_bucket(value: &Value) -> Value {
    let mut bucket = value.clone();
    if let Some(bucket) = bucket.as_object_mut() {
        bucket.entry("unmeteredRequestCount").or_insert(0.into());
    }
    dashboard_usage_bucket_schema().ok(&bucket).unwrap_or_default()
}

fn crew_run_files(root: &str) -> Res<Vec<String>> {
    let failed = |error: std::io::Error| fs::io_error(&error, "scandir", Some(root.as_ref()));
    if !std::fs::symlink_metadata(root).map_err(failed)?.is_dir() {
        bail!("invalid directory");
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(root).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".json") && entry.file_type().map_err(failed)?.is_file() {
            files.push(name);
        }
    }
    Ok(files)
}

fn cron_rows(jobs: &[CronJobRecord]) -> Value {
    let snapshotter = CronSnapshotter::default();
    let mut rows: Vec<(&CronJobRecord, Value)> = jobs.iter().map(|job| (job, snapshotter.snapshot(job))).collect();
    let next_run = |snapshot: &Value| snapshot.str_prop("nextRunAt").unwrap_or("~").to_owned();
    rows.sort_by(|(a, first), (b, second)| {
        let next = || locale_compare(&next_run(first), &next_run(second));
        b.enabled.cmp(&a.enabled).then_with(next).then_with(|| locale_compare(&a.id, &b.id))
    });
    rows.into_iter().map(|(job, snapshot)| cron_row(job, &snapshot)).collect()
}

fn cron_row(job: &CronJobRecord, snapshot: &Value) -> Value {
    let field = |key: &str| snapshot.prop(key).cloned().unwrap_or_default();
    let is_app =
        job.conversation_key.as_deref().is_some_and(|key| key.starts_with("lark:gw_")) || job.lark_chat_id.as_deref().is_some_and(|id| id.starts_with("gw_"));
    let conversation = job.conversation_key.clone().or_else(|| job.lark_chat_id.clone()).unwrap_or_else(|| job.chat_id.to_string());
    let title = job.description.as_deref().filter(|description| !description.is_empty()).unwrap_or(&job.prompt);
    let run = |row: &CronRunHistoryEntry| obj! { "ranAt": row.ran_at.as_str(), "success": row.success, "error": row.error.as_deref().map(|error| clean(error, TEXT)) };
    obj! {
        "id": job.id.as_str(),
        "title": clean(title, 200),
        "channel": if is_app { "gateway" } else { job.channel.as_str() },
        "conversation": clean(&conversation, 300),
        "kind": field("kind"),
        "enabled": job.enabled,
        "schedule": clean(snapshot.str_prop("schedule").unwrap_or(""), TEXT),
        "timezone": field("timezone"),
        "nextRunAt": field("nextRunAt"),
        "lastRunAt": field("lastRunAt"),
        "lastSuccessAt": field("lastSuccessAt"),
        "lastError": job.last_error.as_deref().map(|error| clean(error, TEXT)),
        "failureCount": job.failure_count,
        "maxFailures": job.max_failures,
        "prompt": clean(&job.prompt, 4000),
        "sessionMode": job.session_mode.as_str(),
        "deliveryMode": job.delivery_mode.as_str(),
        "mute": job.mute,
        "silent": job.silent,
        "timeoutMins": job.timeout_mins,
        "history": job.run_history.iter().map(run).collect::<Vec<_>>(),
    }
}

fn config_row(config: &Map<String, Value>) -> Value {
    let field = |key: &str| config.get(key).cloned().unwrap_or_default();
    let engine = config.get("engine").and_then(Value::as_str).unwrap_or("codex");
    let permission = current_permission(engine, config);
    let options = permission_options(engine, permission_runtime(engine, config));
    obj! {
        "engine": field("engine"),
        "model": config.get("model").and_then(Value::as_str).map(|model| clean(model, 200)),
        "effort": field("effort"),
        "approvalMode": field("approvalMode"),
        "permissionLabel" ?: options.iter().find(|option| option.id == permission).map(|option| option.label),
        "budgetUsd": field("budgetUsd"),
    }
}

fn crew_row(run: &Value) -> Value {
    let text = |key: &str| run.str_prop(key).unwrap_or("");
    let stages = ["decomposition", "research", "analysis", "writing", "review"].into_iter().filter_map(|stage| {
        let record = run.prop("stages")?.prop(stage).filter(|record| record.is_object())?;
        let field = |key: &str| record.prop(key).cloned().unwrap_or_default();
        Some(obj! {
            "stage": stage,
            "status": field("status"),
            "updatedAt": field("updatedAt"),
            "detail": record.str_prop("detail").map(|detail| clean(detail, TEXT)),
            "verdict": field("verdict"),
            "revisionCount": field("revisionCount"),
        })
    });
    obj! {
        "runId": clean(text("runId"), 200),
        "workflow": text("workflow"),
        "status": text("status"),
        "currentStage": text("currentStage"),
        "coordinator": clean(text("coordinator"), 200),
        "chatId": json::number_text(run.f64_prop("chatId").unwrap_or(f64::NAN)),
        "prompt": clean(text("originalPrompt"), TEXT),
        "updatedAt": text("updatedAt"),
        "lastError": run.str_prop("lastError").map(|error| clean(error, TEXT)),
        "stages": stages.collect::<Vec<_>>(),
    }
}

fn read_dashboard(state_dir: &str, live: Value) -> Result<Option<Value>, Vec<Issue>> {
    let mut reader = Reader::new(state_dir);
    let config = reader.validated("config.json", config_file_schema());
    let sessions = reader.validated("session.json", session_state_schema());
    let usage = reader.usage();
    let cron = reader.cron(config.as_ref().and_then(|config| config.str_prop("timezone")));
    let crew = reader.crew();
    let sessions = sessions.map(|sessions| {
        let ids = sessions.arr_prop("chats").into_iter().flatten().filter_map(|chat| chat.str_prop("codexSessionId"));
        ids.collect::<HashSet<_>>().len()
    });
    let config = config.as_ref().and_then(Value::as_object).map(config_row);
    let mut warnings = reader.warnings;
    warnings.sort_by(|a, b| compare_code_units(a, b));
    warnings.dedup();
    let page = obj! {
        "generatedAt": time::now_iso(),
        "live": live,
        "config": config,
        "sessions": sessions,
        "usage": usage,
        "cron": cron,
        "crew": crew.as_ref().map(crew_row),
        "warnings": warnings,
    };
    bot_dashboard_schema().safe_parse(Some(&page))
}

/// `BotDashboard["usage"]`
pub async fn read_dashboard_usage(state_dir: &str) -> Res<Value> {
    let state_dir = state_dir.to_owned();
    blocking(move || Reader::new(&state_dir).usage()).await
}

/// `BotDashboard`. `live` is a `DashboardLive`, or `null` when the Bot does not
/// run.
pub async fn read_bot_dashboard(state_dir: &str, live: Value) -> Res<Value> {
    let state_dir = state_dir.to_owned();
    match blocking(move || read_dashboard(&state_dir, live)).await? {
        Ok(page) => Ok(page.unwrap_or_default()),
        Err(issues) => Err(zod_error(&issues)),
    }
}

#[cfg(test)]
#[path = "bot_dashboard_tests.rs"]
mod tests;
