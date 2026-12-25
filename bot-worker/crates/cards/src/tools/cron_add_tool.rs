//! `src/tools/cron-add-tool.ts`
use tb_config::instance_config::load_instance_config;
use tb_engine_api::Locale;
use tb_js::string::{len16, trim};
use tb_js::time::{self, Parts, iso, now_ms, parts_local};
use tb_js::{Map, Res, Value, bail, obj, re};
use tb_locale::host_t;
use tb_runtime::cron_scheduler::validate_cron_expression;
use tb_runtime::timeline_events::{TIMELINE_EVENT, append_timeline_event_best_effort};
use tb_state::cron_store::CronJobInput;
use tb_state::cron_store_schema::{CronChannel, CronDeliveryMode, CronJobRecord, CronSessionMode};
use tb_state::cron_timezone::{format_in_cron_timezone, normalize_cron_timezone, resolve_cron_zone};
use tb_state::timeline_log::TimelineEventType;

use super::{CoreToolContext, CoreToolResult};

/// `Date.UTC(…)`
fn utc_ms(year: i64, month: i64, day: i64, [hour, minute, second, ms]: [i64; 4]) -> i64 {
    (((time::days(year, month, day) * 24 + hour) * 60 + minute) * 60 + second) * 1000 + ms
}

/// How far the wall clock of a zone is ahead of UTC.
fn offset_of(ms: i64, parts: Parts) -> i64 {
    let time = [parts.hour, parts.minute, parts.second, 0].map(i64::from);
    utc_ms(parts.year.into(), parts.month.into(), parts.day.into(), time) - ms.div_euclid(1000) * 1000
}

/// `Date.UTC(…)` of a wall clock, `None` when a part does not exist (month 13,
/// 30 February, 24:00).
fn existing_utc_ms(year: i64, month: i64, day: i64, time: [i64; 4]) -> Option<i64> {
    let length = time::days(year, month + 1, 1) - time::days(year, month, 1);
    // `Date.UTC` takes the years 0 to 99 for 1900 to 1999.
    let exists = year >= 100 && (1..=12).contains(&month) && (1..=length).contains(&day) && time[0] < 24 && time[1] < 60 && time[2] < 60;
    exists.then(|| utc_ms(year, month, day, time))
}

/// Resolves an offset-less wall-clock time to the instant it names in
/// `timezone`. `None` for impossible component values (e.g. month 13).
fn wall_clock_in_timezone_to_instant(parts: &[i64; 7], timezone: &str) -> Option<i64> {
    let [year, month, day, time @ ..] = *parts;
    let wall_clock = existing_utc_ms(year, month, day, time)?;
    let zone = resolve_cron_zone(timezone)?;
    // Two passes converge across DST transitions: the first guess uses the zone
    // offset at the UTC-interpreted wall clock, the second corrects it.
    let mut instant = wall_clock;
    for _ in 0..2 {
        instant = wall_clock - offset_of(instant, zone.parts(instant)?);
    }
    Some(instant)
}

async fn resolve_at_instant(raw_at: &str, job_timezone: Option<&str>, state_dir: &str) -> Option<i64> {
    // Wall-clock ISO date-time WITHOUT an explicit offset/Z (optionally date-only).
    // `new Date()` would interpret these in the HOST process timezone, so reminders
    // fire hours off when the host TZ differs from the operator's cron timezone;
    // these are resolved in the job/instance timezone instead.
    // Month/day/hour/minute/second accept 1-2 digits so non-zero-padded inputs like
    // "2026-6-13 9:00" are still resolved in the cron timezone rather than silently
    // falling through to host-TZ `new Date()` parsing. Out-of-range components are
    // rejected by `existing_utc_ms`.
    let offsetless = re!(r"^(\d{4})-(\d{1,2})-(\d{1,2})(?:[T ](\d{1,2}):(\d{1,2})(?::(\d{1,2})(?:\.(\d{1,3}))?)?)?$");
    let Some(found) = offsetless.exec(trim(raw_at)) else {
        // Offset-carrying (or non-ISO) strings keep the existing Date parsing.
        return time::parse(raw_at);
    };
    let mut parts = [0; 7];
    for (index, part) in parts.iter_mut().enumerate() {
        let digits = found.get(index + 1).unwrap_or("0");
        *part = if index == 6 { format!("{digits:0<3}") } else { digits.to_owned() }.parse().unwrap_or(0);
    }
    // The job's own timezone wins; otherwise the instance cron timezone — the same
    // default CronStore assigns to the stored record.
    match job_timezone {
        Some(timezone) => wall_clock_in_timezone_to_instant(&parts, timezone),
        None => wall_clock_in_timezone_to_instant(&parts, &load_instance_config(state_dir).await.timezone),
    }
}

/// Minute, hour, day and month in the time zone of this computer.
fn cron_expr_from_run_at(at: i64) -> String {
    parts_local(at).map_or_else(|| "NaN NaN NaN NaN *".to_owned(), |at| format!("{} {} {} {} *", at.minute, at.hour, at.day, at.month))
}

fn parse_relative_delay(value: &Value) -> Option<i64> {
    let found = re!(r"^(\d{1,6})(s|m|h|d)$", "i").exec(trim(value.as_str()?))?;
    let amount: i64 = found.at(1).parse().ok().filter(|amount| *amount > 0)?;
    let unit = match found.at(2) {
        "s" | "S" => 1000,
        "m" | "M" => 60_000,
        "h" | "H" => 60 * 60_000,
        _ => 24 * 60 * 60_000,
    };
    Some(amount * unit).filter(|delay| *delay <= 366 * 24 * 60 * 60_000)
}

fn as_prompt(value: Option<&Value>) -> Res<String> {
    let Some(prompt) = value.and_then(Value::as_str).map(trim) else { bail!("prompt must be a string") };
    if prompt.is_empty() {
        bail!("prompt is required");
    }
    if len16(prompt) > 4000 {
        bail!("prompt exceeds max length 4000");
    }
    Ok(prompt.to_owned())
}

/// Not `undefined`, `null` or `""`.
fn given<'a>(body: &'a Map<String, Value>, field: &str) -> Option<&'a Value> {
    body.get(field).filter(|value| !value.is_null() && value.as_str() != Some(""))
}

fn as_optional_string(body: &Map<String, Value>, field: &str, max: usize) -> Res<Option<String>> {
    let Some(value) = given(body, field) else { return Ok(None) };
    let Some(text) = value.as_str().map(trim) else { bail!("{field} must be a string") };
    if len16(text) > max {
        bail!("{field} exceeds max length {max}");
    }
    Ok(Some(text.to_owned()).filter(|text| !text.is_empty()))
}

fn as_optional_integer(body: &Map<String, Value>, field: &str, min: i64, max: i64) -> Res<Option<i64>> {
    let Some(value) = given(body, field) else { return Ok(None) };
    let Some(number) = value.as_f64().filter(|number| number.fract() == 0.0) else { bail!("{field} must be an integer") };
    if number < min as f64 || number > max as f64 {
        bail!("{field} must be between {min} and {max}");
    }
    Ok(Some(number as i64))
}

fn session_mode(body: &Map<String, Value>) -> Res<CronSessionMode> {
    match given(body, "sessionMode").map(Value::as_str) {
        None | Some(Some("new_per_run")) => Ok(CronSessionMode::NewPerRun),
        Some(Some("reuse")) => Ok(CronSessionMode::Reuse),
        _ => bail!("sessionMode must be 'reuse' or 'new_per_run'"),
    }
}

fn delivery_mode(body: &Map<String, Value>) -> Res<Option<CronDeliveryMode>> {
    match given(body, "deliveryMode").map(Value::as_str) {
        None => Ok(None),
        Some(Some("agent")) => Ok(Some(CronDeliveryMode::Agent)),
        Some(Some("notify")) => Ok(Some(CronDeliveryMode::Notify)),
        _ => bail!("deliveryMode must be 'agent' or 'notify'"),
    }
}

/// What the original answers to an `at` or `cron` of spaces only.
const BLANK: &str = "Cannot read properties of undefined (reading 'trim')";

/// Checks what a reminder should do and when, for the engine tool and for the
/// App's own schedule page. Of `context`, only the conversation is used.
pub async fn build_cron_input(payload: &Value, context: &CoreToolContext) -> Res<CronJobInput> {
    let parsed;
    let payload = match payload {
        Value::String(text) => {
            parsed = tb_js::json::parse(text)?;
            &parsed
        }
        payload => payload,
    };
    let Some(body) = payload.as_object() else { bail!("cron-add payload must be a JSON object") };
    let prompt = as_prompt(body.get("prompt"))?;
    let timezone = normalize_cron_timezone(body.get("timezone").and_then(Value::as_str));
    let session_mode = session_mode(body)?;
    let delivery_mode = delivery_mode(body)?;
    if body.contains_key("timezone") && timezone.is_none() {
        bail!("timezone must be a valid IANA timezone like Asia/Shanghai");
    }
    let modes = [given(body, "in"), given(body, "at"), given(body, "cron")];
    if modes.iter().flatten().count() != 1 {
        bail!("use exactly one of in, at, or cron");
    }
    let (cron_expr, target_at, default_mode) = match modes {
        [.., Some(_)] => {
            let Some(cron_expr) = as_optional_string(body, "cron", 120)? else { bail!("{BLANK}") };
            if validate_cron_expression(&cron_expr, timezone.as_deref()).is_none() {
                bail!("invalid cron expression: \"{cron_expr}\"");
            }
            (cron_expr, None, CronDeliveryMode::Agent)
        }
        [_, Some(_), _] => {
            let Some(raw_at) = as_optional_string(body, "at", 120)? else { bail!("{BLANK}") };
            let Some(at) = resolve_at_instant(&raw_at, timezone.as_deref(), &context.state_dir).await else { bail!("invalid at timestamp: \"{raw_at}\"") };
            if at <= now_ms() {
                bail!("at must be in the future");
            }
            (cron_expr_from_run_at(at), Some(iso(at)), CronDeliveryMode::Notify)
        }
        [delay, ..] => {
            let Some(delay) = delay.and_then(parse_relative_delay) else { bail!("in must be a duration like 10m, 2h, or 1d") };
            let at = now_ms() + delay;
            (cron_expr_from_run_at(at), Some(iso(at)), CronDeliveryMode::Notify)
        }
    };
    Ok(CronJobInput {
        // The stored name of the App, kept from the time it shared the code of
        // the Lark connection.
        channel: Some(CronChannel::Lark),
        chat_id: context.chat_id,
        message_thread_id: context.message_thread_id,
        user_id: context.user_id,
        chat_type: Some(context.chat_type.clone().unwrap_or_else(|| "private".to_owned())),
        conversation_key: context.conversation_key.clone(),
        lark_chat_id: context.lark_chat_id.clone(),
        lark_thread_id: context.lark_thread_id.clone(),
        lark_message_id: context.lark_message_id.clone(),
        locale: Some(context.locale.as_str().to_owned()),
        cron_expr,
        timezone,
        prompt,
        description: as_optional_string(body, "description", 200)?,
        run_once: target_at.is_some().then_some(true),
        target_at,
        session_mode: Some(session_mode),
        delivery_mode: Some(delivery_mode.unwrap_or(default_mode)),
        max_failures: as_optional_integer(body, "maxFailures", 1, 100)?,
        ..CronJobInput::default()
    })
}

fn render_accepted(record: &CronJobRecord, locale: Locale) -> String {
    let target_at = record.target_at.as_deref().filter(|at| record.run_once && !at.is_empty());
    let when = target_at.map_or_else(|| record.cron_expr.clone(), |at| format_in_cron_timezone(at, record.timezone.as_deref()));
    let timezone = record.timezone.as_deref().filter(|zone| !record.run_once && !zone.is_empty()).map(|zone| format!(" ({zone})")).unwrap_or_default();
    let notify = record.delivery_mode == CronDeliveryMode::Notify;
    let mode = host_t!(locale, if notify { "🔔 模式：仅发送提醒卡片，不会运行 Bot" } else { "🤖 模式：到点自动运行 Bot 执行此任务" });
    host_t!(locale, "✓ 已添加定时任务  ID  {0}\n⏰ {1}{2}\n{3}\n📝 {4}", record.id.as_str(), when, timezone, mode, record.prompt.as_str())
}

/// A plain explanation for the two mistakes engines make most.
pub fn render_cron_add_invalid_payload_message(detail: &str, locale: Locale) -> Option<String> {
    if detail == "at must be a valid date-time" || detail.starts_with("invalid at timestamp:") {
        return Some(host_t!(
            locale,
            "✗ 提醒时间格式无效：at 必须使用 ISO 日期时间，例如 2026-05-27T13:30:00+08:00。如果只是相对时间，请改用 in，例如 {\"in\":\"10m\",\"prompt\":\"...\"}。"
        ));
    }
    if detail.starts_with("in must match pattern") || detail == "in must be a duration like 10m, 2h, or 1d" {
        return Some(host_t!(locale, "✗ 提醒延迟格式无效：in 必须是 10m、2h、1d 这样的相对时长。需要具体日期时间时，请使用 ISO 格式的 at。"));
    }
    None
}

pub async fn execute_cron_add_tool(payload: &Value, context: &CoreToolContext) -> CoreToolResult {
    let added: Res<CronJobRecord> = async {
        let runtime = context.cron_runtime().await?;
        let record = runtime.store.add(build_cron_input(payload, context).await?).await?;
        runtime.scheduler.refresh().await?;
        Ok(record)
    }
    .await;
    let (result, event) = match added {
        Ok(record) => {
            let delivery_mode = record.delivery_mode.as_str();
            let metadata = obj! {
                "cronJobId": record.id.as_str(), "deliveryMode": delivery_mode, "targetAt" ?: record.target_at.as_deref(),
                "cronExpr": record.cron_expr.as_str(), "timezone" ?: record.timezone.as_deref(),
            };
            let shown = obj! { "cronJobId": record.id.as_str(), "deliveryMode": delivery_mode };
            let event = context.timeline_event(TimelineEventType::CommandHandled, "success", Some("cron.add tool accepted"), metadata);
            (CoreToolResult::accepted(render_accepted(&record, context.locale), Some(shown)), event)
        }
        Err(error) => {
            let detail = error.message();
            let message =
                render_cron_add_invalid_payload_message(detail, context.locale).unwrap_or_else(|| host_t!(context.locale, "✗ 定时任务添加失败：{0}", detail));
            let event = context.timeline_event(TimelineEventType::CommandHandled, "error", Some("cron.add tool rejected"), obj! { "error": detail });
            (CoreToolResult::rejected(message, detail), event)
        }
    };
    append_timeline_event_best_effort(&context.state_dir, event, TIMELINE_EVENT).await;
    result
}
