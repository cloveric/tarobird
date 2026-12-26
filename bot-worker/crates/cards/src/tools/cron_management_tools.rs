//! `src/tools/cron-management-tools.ts`
use std::borrow::Cow;

use tb_engine_api::Locale;
use tb_js::json::ValueExt;
use tb_js::promise::spawn_quiet;
use tb_js::string::{is_space, len16, trim};
use tb_js::{JsError, Res, Value, bail, obj, re};
use tb_locale::host_t;
use tb_state::cron_store_schema::CronJobRecord;

use super::tool_types::CronRuntime;
use super::{CoreToolContext, CoreToolResult};

enum CronJobSelector {
    Id(String),
    Query(String),
}

fn parse_selector(payload: &Value) -> Res<CronJobSelector> {
    let body = match payload {
        Value::String(text) if !text.is_empty() => Cow::Owned(tb_js::json::parse(text)?),
        other => Cow::Borrowed(other),
    };
    let empty = payload.is_null() || payload.as_str() == Some("");
    if !empty && !body.is_object() {
        bail!("payload must be a JSON object");
    }
    let filled = |key: &str| body.str_prop(key).map(trim).filter(|text| !text.is_empty());
    match (filled("id"), filled("query")) {
        (Some(id), None) if re!("^[a-f0-9]{8}$").test(id) => Ok(CronJobSelector::Id(id.to_owned())),
        (Some(_), None) => bail!("id must be an 8-character lowercase hex string"),
        (None, Some(query)) if len16(query) > 200 => bail!("query must be at most 200 characters"),
        (None, Some(query)) => Ok(CronJobSelector::Query(query.to_owned())),
        _ => bail!("use exactly one of id or query"),
    }
}

fn render_schedule(job: &CronJobRecord) -> Cow<'_, str> {
    let filled = |text: &'_ Option<String>| text.as_ref().is_some_and(|text| !text.is_empty());
    match (&job.target_at, &job.timezone) {
        (Some(at), _) if job.run_once && filled(&job.target_at) => Cow::Borrowed(at),
        (_, Some(timezone)) if filled(&job.timezone) => Cow::Owned(format!("{}  TZ {timezone}", job.cron_expr)),
        _ => Cow::Borrowed(&job.cron_expr),
    }
}

fn render_job(job: &CronJobRecord, index: usize, locale: Locale) -> String {
    let filled = |text: &'_ Option<String>| text.clone().filter(|text| !text.is_empty());
    let status = host_t!(locale, if job.enabled { "已启用" } else { "已停用" });
    let last = match (filled(&job.last_run_at), filled(&job.last_error)) {
        (Some(at), Some(error)) if error == "budget_exhausted" => {
            format!("\n   {} {at} {}", host_t!(locale, "上次"), host_t!(locale, "这个 Bot 的预算已用完，请在电脑上调整后再试。"))
        }
        (Some(at), Some(error)) => host_t!(locale, "\n   上次：{0} 失败：{1}", at, error),
        (Some(at), None) => host_t!(locale, "\n   上次：{0} 成功", at),
        _ => String::new(),
    };
    let failures = if job.failure_count > 0 { host_t!(locale, "\n   失败次数：{0}/{1}", job.failure_count, job.max_failures) } else { String::new() };
    let recent = match job.run_history.last() {
        Some(latest) if latest.error.as_deref() == Some("budget_exhausted") && job.last_error == latest.error => String::new(),
        Some(latest) if latest.success => host_t!(locale, "\n   最近：{0} 成功", latest.ran_at.as_str()),
        Some(latest) => {
            host_t!(locale, "\n   最近：{0} 失败：{1}", latest.ran_at.as_str(), latest.error.as_deref().unwrap_or("unknown error"))
        }
        None => String::new(),
    };
    format!("{index}. ID  {}  {status}\n   ⏰ {}\n   📝 {}{last}{failures}{recent}", job.id, render_schedule(job), job.prompt)
}

fn render_jobs<'a>(jobs: impl IntoIterator<Item = &'a CronJobRecord>, locale: Locale) -> String {
    jobs.into_iter().enumerate().map(|(index, job)| render_job(job, index + 1, locale)).collect::<Vec<_>>().join("\n\n")
}

async fn current_chat_job(id: &str, runtime: &CronRuntime, context: &CoreToolContext) -> Res<CronJobRecord> {
    match runtime.store.get(id).await? {
        Some(job) if job.chat_id == context.chat_id && job.message_thread_id == context.message_thread_id => Ok(job),
        _ => Err(JsError::new(host_t!(context.locale, "未找到任务：{0}", id))),
    }
}

fn compact_search_text(value: &str) -> String {
    value.to_lowercase().chars().filter(|char| !is_space(*char) && !"\"'“”‘’`.,，。:：;；!?！？()[]{}<>《》【】".contains(*char)).collect()
}

fn strip_query_action_words(value: &str) -> String {
    let value = re!(r"^(请)?(帮我)?(把)?(停掉|停止|取消|删除|关掉|关闭|禁用|暂停|remove|delete|cancel|stop|disable)\s*", "i").replace(trim(value), "");
    let value = re!(r"\s*(的)?(定时任务|提醒任务|提醒|任务|cron\s*job|job)$", "i").replace(&value, "");
    trim(&value).to_owned()
}

fn job_matches_query(job: &CronJobRecord, query: &str) -> bool {
    let haystack = [&job.id, &job.prompt, job.description.as_deref().unwrap_or(""), &render_schedule(job)].join("\n").to_lowercase();
    let compact = compact_search_text(&haystack);
    let found = |text: &str| haystack.contains(text) || compact.contains(&compact_search_text(text));
    [query, &strip_query_action_words(query)].into_iter().map(trim).filter(|candidate| !candidate.is_empty()).any(|candidate| {
        let lower = candidate.to_lowercase();
        let tokens: Vec<&str> = lower.split(is_space).filter(|token| !token.is_empty()).collect();
        found(&lower) || tokens.len() > 1 && tokens.into_iter().all(found)
    })
}

async fn select_job(payload: &Value, runtime: &CronRuntime, context: &CoreToolContext) -> Res<CronJobRecord> {
    let query = match parse_selector(payload)? {
        CronJobSelector::Id(id) => return current_chat_job(&id, runtime, context).await,
        CronJobSelector::Query(query) => query,
    };
    let jobs = runtime.store.list_by_conversation(context.chat_id, context.message_thread_id).await?;
    let mut matches: Vec<_> = jobs.into_iter().filter(|job| job_matches_query(job, &query)).collect();
    if matches.len() > 1 {
        let list = render_jobs(&matches, context.locale);
        return Err(JsError::new(host_t!(context.locale, "匹配到多个任务，请使用 ID：\n\n{0}", list)));
    }
    matches.pop().ok_or_else(|| JsError::new(host_t!(context.locale, "未找到匹配任务：{0}", query)))
}

fn answer(result: Res<CoreToolResult>, context: &CoreToolContext) -> CoreToolResult {
    result.unwrap_or_else(|error| render_rejected(error.message(), context))
}

fn render_rejected(detail: &str, context: &CoreToolContext) -> CoreToolResult {
    CoreToolResult::rejected(host_t!(context.locale, "✗ 定时任务操作失败：{0}", detail), detail)
}

pub async fn execute_cron_list_tool(context: &CoreToolContext) -> CoreToolResult {
    let locale = context.locale;
    let listed = async {
        let jobs = context.cron_runtime().await?.store.list_by_conversation(context.chat_id, context.message_thread_id).await?;
        let header = match jobs.len() {
            0 => return Ok(CoreToolResult::accepted(host_t!(locale, "暂无定时任务。"), None)),
            1 => host_t!(locale, "📅 已安排 1 个任务："),
            count => host_t!(locale, "📅 已安排 {0} 个任务：", count),
        };
        Ok(CoreToolResult::accepted(format!("{header}\n\n{}", render_jobs(&jobs, locale)), Some(obj! { "count": jobs.len() })))
    };
    answer(listed.await, context)
}

pub async fn execute_cron_remove_tool(payload: &Value, context: &CoreToolContext) -> CoreToolResult {
    let removed = async {
        let runtime = context.cron_runtime().await?;
        let job = select_job(payload, &runtime, context).await?;
        runtime.store.remove(&job.id, None).await?;
        runtime.scheduler.refresh().await?;
        let message = host_t!(context.locale, "✓ 已删除任务  ID  {0}", job.id.as_str());
        Ok(CoreToolResult::accepted(message, Some(obj! { "cronJobId": job.id })))
    };
    answer(removed.await, context)
}

pub async fn execute_cron_toggle_tool(payload: &Value, context: &CoreToolContext) -> CoreToolResult {
    let toggled = async {
        let runtime = context.cron_runtime().await?;
        let job = select_job(payload, &runtime, context).await?;
        let Some(updated) = runtime.store.toggle_enabled(&job.id).await? else {
            return Err(JsError::new(host_t!(context.locale, "未找到任务：{0}", job.id.as_str())));
        };
        runtime.scheduler.refresh().await?;
        let state = host_t!(context.locale, if updated.enabled { "已启用" } else { "已停用" });
        let message = host_t!(context.locale, "✓ 任务 {0} {1}", job.id.as_str(), state);
        Ok(CoreToolResult::accepted(message, Some(obj! { "cronJobId": job.id, "enabled": updated.enabled })))
    };
    answer(toggled.await, context)
}

pub async fn execute_cron_run_tool(payload: &Value, context: &CoreToolContext) -> CoreToolResult {
    let started = async {
        let runtime = context.cron_runtime().await?;
        let CronJobSelector::Id(id) = parse_selector(payload)? else { bail!("id must be an 8-character lowercase hex string") };
        let job = current_chat_job(&id, &runtime, context).await?;
        // A disabled job must not silently "run". The /cron run command path already
        // guards this; the tool path used to fire-and-forget and report success even
        // though runJobNow no-ops a disabled job — so the model believed it ran. Mirror
        // the command guard and surface the disabled state instead.
        if !job.enabled {
            return Ok(render_rejected(&host_t!(context.locale, "任务 {0} 已停用；请先启用后再运行。", id.as_str()), context));
        }
        let (scheduler, job_id) = (runtime.scheduler, id.clone());
        spawn_quiet(async move { scheduler.run_job_now(&job_id).await });
        Ok(CoreToolResult::accepted(host_t!(context.locale, "✓ 任务 {0} 已触发", id.as_str()), Some(obj! { "cronJobId": id })))
    };
    answer(started.await, context)
}
