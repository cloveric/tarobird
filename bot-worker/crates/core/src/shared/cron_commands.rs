//! `src/core/shared/cron-commands.ts`: `/cron` and its subcommands.
use std::rc::Rc;

use tb_core_api::runtime::Scheduler;
use tb_engine_api::Locale;
use tb_js::string::{is_space, len16, trim};
use tb_js::time::{now_ms, parse};
use tb_js::{Res, number, re, spawn};
use tb_locale::host_t;
use tb_media::message_normalizer::BridgeChatType;
use tb_runtime::cron_scheduler::validate_cron_expression;
use tb_state::cron_store::{CronChannel, CronJobInput, CronJobRecord, CronJobUpdate, CronSessionMode, CronStore};
use tb_state::cron_timezone::format_in_cron_timezone;

use super::Reply;

const CRON_LIST_MESSAGE_MAX_CHARS: usize = 3800;

#[derive(Clone)]
pub struct CronCommandContext {
    pub reply: Reply,
    pub store: CronStore,
    pub scheduler: Rc<dyn Scheduler>,
    pub chat_id: i64,
    pub user_id: i64,
    pub chat_type: BridgeChatType,
    pub conversation_key: String,
    pub lark_chat_id: String,
    pub lark_thread_id: Option<String>,
    pub lark_message_id: String,
    pub locale: Locale,
}

pub fn is_cron_command(text: &str) -> bool {
    re!(r"^\/cron(?:@\w+)?(?:\s|$)", "i").test(trim(text))
}

/// The subcommand and what follows it.
fn parse_cron_command(text: &str) -> (String, String) {
    let stripped = re!(r"^\/cron(?:@\w+)?", "i").replace(trim(text), "");
    let stripped = trim(&stripped);
    if stripped.is_empty() {
        return ("list".to_owned(), String::new());
    }
    match stripped.split_once(is_space) {
        None => (stripped.to_lowercase(), String::new()),
        Some((sub, rest)) => (sub.to_lowercase(), trim(rest).to_owned()),
    }
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// `String(Number(digits)).padStart(2, "0")`
fn two_digits(digits: &str) -> String {
    format!("{:0>2}", tb_js::json::number_text(digits.parse().unwrap_or(0.0)))
}

/// The plain sentence for the usual schedules.
fn humanize_cron_expr(expression: &str, locale: Locale) -> Option<String> {
    let parts = re!(r"\s+").split(trim(expression));
    let [minute, hour, day, month, weekday] = parts.as_slice() else { return None };
    if [minute, hour, day, month, weekday].iter().all(|part| **part == "*") {
        return Some(host_t!(locale, "每分钟"));
    }
    if *month != "*" {
        return None;
    }
    if *minute == "0" && *hour == "*" && *day == "*" && *weekday == "*" {
        return Some(host_t!(locale, "每小时整点"));
    }
    if !is_digits(minute) || !is_digits(hour) {
        return None;
    }
    let (hour, minute) = (two_digits(hour), two_digits(minute));
    let names = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];
    match (*day, *weekday) {
        ("*", "*") => Some(host_t!(locale, "每天 {0}:{1}", hour, minute)),
        ("*", weekday) if weekday.len() == 1 => {
            let name = names.get(usize::from(weekday.as_bytes()[0].checked_sub(b'0')?))?;
            Some(host_t!(locale, "每{0} {1}:{2}", host_t!(locale, name), hour, minute))
        }
        (day, "*") if is_digits(day) => Some(host_t!(locale, "每月 {0} 日 {1}:{2}", day, hour, minute)),
        _ => None,
    }
}

fn humanize_relative(iso: &str, locale: Locale) -> String {
    let Some(then) = parse(iso) else { return iso.to_owned() };
    let difference = now_ms() - then;
    let seconds = number::round(difference.abs() as f64 / 1000.0);
    let minutes = number::round(seconds / 60.0);
    let hours = number::round(minutes / 60.0);
    let days = number::round(hours / 24.0);
    let (count, one, many) = if seconds < 60.0 {
        (seconds, "1 秒", "{0} 秒")
    } else if minutes < 60.0 {
        (minutes, "1 分钟", "{0} 分钟")
    } else if hours < 24.0 {
        (hours, "1 小时", "{0} 小时")
    } else {
        (days, "1 天", "{0} 天")
    };
    let value = if count == 1.0 { host_t!(locale, one) } else { host_t!(locale, many, count) };
    host_t!(locale, if difference < 0 { "{0}后" } else { "{0}前" }, value)
}

fn filled(text: Option<&String>) -> Option<&str> {
    text.map(String::as_str).filter(|text| !text.is_empty())
}

fn render_job(job: &CronJobRecord, index: usize, locale: Locale) -> String {
    let timezone = filled(job.timezone.as_ref());
    let enabled = host_t!(locale, if job.enabled { "✓ 已启用" } else { "✗ 已停用" });
    let when = match filled(job.target_at.as_ref()).filter(|_| job.run_once) {
        Some(target) => host_t!(locale, "仅一次 {0} ({1})", format_in_cron_timezone(target, job.timezone.as_deref()), humanize_relative(target, locale)),
        None => with_sentence(&job.cron_expr, locale),
    };
    let zone = timezone.filter(|_| !job.run_once).map(|zone| format!("  TZ {zone}")).unwrap_or_default();
    let mut lines = vec![
        format!("{index}. ID  {}  {enabled}", job.id),
        format!("   ⏰ {when}{zone}"),
        format!("   🧵 session={}", job.session_mode.as_str()),
        format!("   📝 {}", job.prompt),
    ];
    if let Some(last_run) = filled(job.last_run_at.as_ref()) {
        let status = match filled(job.last_error.as_ref()) {
            Some(error) if error == "budget_exhausted" => host_t!(locale, "这个 Bot 的预算已用完，请在电脑上调整后再试。"),
            Some(error) => host_t!(locale, "失败：{0}", error),
            None => host_t!(locale, "成功"),
        };
        let at = format_in_cron_timezone(last_run, job.timezone.as_deref());
        lines.push(format!("   ⏱ {}: {} ({at}) {status}", host_t!(locale, "上次"), humanize_relative(last_run, locale)));
    }
    lines.join("\n")
}

fn with_sentence(expression: &str, locale: Locale) -> String {
    match humanize_cron_expr(expression, locale) {
        Some(sentence) => format!("{expression}  ({sentence})"),
        None => expression.to_owned(),
    }
}

fn render_help(locale: Locale) -> String {
    host_t!(
        locale,
        "📅 /cron 命令用法：\n\n/cron              查看所有任务\n/cron list         同上\n/cron add <cron 表达式> <提示词>\n                   例：/cron add 0 9 * * * 早安总结\n/cron rm <id>      删除任务（别名 delete / del）\n/cron toggle <id>  启用/停用任务\n/cron mode <id> new_per_run|reuse  修改上下文模式\n/cron run <id>     立即运行一次\n/cron help         显示本帮助"
    )
}

fn split_cron_list_messages(header: String, entries: &[String]) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = header;
    for section in entries.iter().flat_map(|entry| split_text_by_code_points(entry, CRON_LIST_MESSAGE_MAX_CHARS)) {
        if len16(&current) + 2 + len16(section) <= CRON_LIST_MESSAGE_MAX_CHARS {
            current.push_str("\n\n");
            current.push_str(section);
        } else {
            chunks.push(std::mem::replace(&mut current, section.to_owned()));
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn split_text_by_code_points(text: &str, max: usize) -> Vec<&str> {
    let mut starts: Vec<usize> = text.char_indices().step_by(max).map(|(start, _)| start).collect();
    if starts.is_empty() {
        return vec![""];
    }
    starts.push(text.len());
    starts.windows(2).map(|range| &text[range[0]..range[1]]).collect()
}

fn words(text: &str) -> Vec<&str> {
    text.split(is_space).filter(|word| !word.is_empty()).collect()
}

/// Whether the text was a `/cron` command.
pub async fn handle_cron_command(text: &str, context: &CronCommandContext) -> Res<bool> {
    if !is_cron_command(text) {
        return Ok(false);
    }
    let (sub, rest) = parse_cron_command(text);
    match sub.as_str() {
        "list" => context.list().await?,
        "add" => context.add(&rest).await?,
        "rm" | "delete" | "del" => context.remove(&rest).await?,
        "toggle" => context.toggle(&rest).await?,
        "mode" | "session" | "session-mode" => context.mode(&rest).await?,
        "run" => context.run(&rest).await?,
        "help" => context.send(render_help(context.locale)).await?,
        _ => context.send(host_t!(context.locale, "未知子命令：{0}\n\n{1}", sub, render_help(context.locale))).await?,
    }
    Ok(true)
}

impl CronCommandContext {
    async fn send(&self, text: String) -> Res {
        (self.reply)(text).await
    }

    async fn list(&self) -> Res {
        let locale = self.locale;
        let jobs = self.store.list_by_conversation(self.chat_id, None).await?;
        let header = match jobs.len() {
            0 => return self.send(host_t!(locale, "暂无定时任务。用 `/cron add 0 9 * * * 早安总结` 添加一个。")).await,
            1 => host_t!(locale, "📅 已安排 1 个任务："),
            count => host_t!(locale, "📅 已安排 {0} 个任务：", count),
        };
        let entries: Vec<String> = (1..).zip(&jobs).map(|(index, job)| render_job(job, index, locale)).collect();
        for chunk in split_cron_list_messages(header, &entries) {
            self.send(chunk).await?;
        }
        Ok(())
    }

    async fn add(&self, rest: &str) -> Res {
        let locale = self.locale;
        let tokens = words(rest);
        if tokens.len() < 6 {
            return self.send(host_t!(locale, "用法：/cron add <分 时 日 月 周> <提示词>\n例：/cron add 0 9 * * * 早安总结")).await;
        }
        let (cron_expr, prompt) = (tokens[..5].join(" "), tokens[5..].join(" "));
        if validate_cron_expression(&cron_expr, None).is_none() {
            return self.send(host_t!(locale, "无效的 cron 表达式：`{0}`", cron_expr)).await;
        }
        if len16(&prompt) > 4000 {
            return self.send(host_t!(locale, "提示词过长（最多 4000 字符）。")).await;
        }
        let job = CronJobInput {
            channel: Some(CronChannel::Lark),
            chat_id: self.chat_id,
            user_id: self.user_id,
            chat_type: Some(self.chat_type.as_str().to_owned()),
            conversation_key: Some(self.conversation_key.clone()),
            lark_chat_id: Some(self.lark_chat_id.clone()),
            lark_thread_id: self.lark_thread_id.clone(),
            lark_message_id: Some(self.lark_message_id.clone()),
            locale: Some(locale.as_str().to_owned()),
            cron_expr: cron_expr.clone(),
            prompt: prompt.clone(),
            ..CronJobInput::default()
        };
        let record = match self.store.add(job).await {
            Ok(record) => record,
            Err(error) => return self.send(host_t!(locale, "添加任务失败：{0}", error.message())).await,
        };
        self.scheduler.refresh().await?;
        let zone = filled(record.timezone.as_ref()).map(|zone| format!("  TZ {zone}")).unwrap_or_default();
        self.send(host_t!(locale, "✓ 已添加任务  ID  {0}\n⏰ {1}{2}\n📝 {3}", record.id, with_sentence(&cron_expr, locale), zone, prompt)).await
    }

    /// The job of this conversation, or `None` after an answer that says why not.
    async fn own_job(&self, id: &str) -> Res<Option<CronJobRecord>> {
        if !re!("^[a-f0-9]{8}$").test(id) {
            self.send(host_t!(self.locale, "无效的 ID：{0}（应为 8 位十六进制）", id)).await?;
            return Ok(None);
        }
        let job = self.store.get(id).await?.filter(|job| job.chat_id == self.chat_id && job.message_thread_id.is_none());
        if job.is_none() {
            self.not_found(id).await?;
        }
        Ok(job)
    }

    async fn not_found(&self, id: &str) -> Res {
        self.send(host_t!(self.locale, "未找到任务：{0}", id)).await
    }

    async fn remove(&self, rest: &str) -> Res {
        let id = first_word(rest);
        if id.is_empty() {
            return self.send(host_t!(self.locale, "用法：/cron rm <id>")).await;
        }
        if self.own_job(id).await?.is_none() {
            return Ok(());
        }
        if !self.store.remove(id, None).await? {
            return self.not_found(id).await;
        }
        self.scheduler.refresh().await?;
        self.send(host_t!(self.locale, "✓ 已删除任务  ID  {0}", id)).await
    }

    async fn toggle(&self, rest: &str) -> Res {
        let id = first_word(rest);
        if id.is_empty() {
            return self.send(host_t!(self.locale, "用法：/cron toggle <id>")).await;
        }
        if self.own_job(id).await?.is_none() {
            return Ok(());
        }
        let Some(updated) = self.store.toggle_enabled(id).await? else { return self.not_found(id).await };
        self.scheduler.refresh().await?;
        let state = host_t!(self.locale, if updated.enabled { "已启用" } else { "已停用" });
        self.send(host_t!(self.locale, "✓ 任务 {0} {1}", id, state)).await
    }

    async fn mode(&self, rest: &str) -> Res {
        let tokens = words(rest);
        let mode = match tokens.get(1) {
            Some(&"new_per_run") => Some(CronSessionMode::NewPerRun),
            Some(&"reuse") => Some(CronSessionMode::Reuse),
            _ => None,
        };
        let (Some(id), Some(mode)) = (tokens.first(), mode) else {
            return self.send(host_t!(self.locale, "用法：/cron mode <id> new_per_run|reuse")).await;
        };
        if self.own_job(id).await?.is_none() {
            return Ok(());
        }
        let patch = CronJobUpdate { session_mode: Some(mode), ..CronJobUpdate::default() };
        let Some(updated) = self.store.update(id, patch, None).await? else { return self.not_found(id).await };
        self.scheduler.refresh().await?;
        self.send(host_t!(self.locale, "✓ 任务 {0} 上下文模式已改为 {1}", *id, updated.session_mode.as_str())).await
    }

    async fn run(&self, rest: &str) -> Res {
        let id = first_word(rest);
        if id.is_empty() {
            return self.send(host_t!(self.locale, "用法：/cron run <id>")).await;
        }
        let Some(job) = self.own_job(id).await? else { return Ok(()) };
        if !job.enabled {
            return self.send(host_t!(self.locale, "任务 {0} 已停用；请先 /cron toggle {0} 启用后再运行。", id)).await;
        }
        self.send(host_t!(self.locale, "▶ 正在运行任务 {0}…", id)).await?;
        let (context, job_id) = (self.clone(), id.to_owned());
        spawn(async move {
            if let Err(error) = context.scheduler.run_job_now(&job_id).await {
                let _ = context.send(host_t!(context.locale, "任务 {0} 运行失败：{1}", job_id, error.message())).await;
            }
        });
        self.send(host_t!(self.locale, "✓ 任务 {0} 已触发", id)).await
    }
}

fn first_word(text: &str) -> &str {
    text.split(is_space).next().unwrap_or("")
}
