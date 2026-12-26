//! `tests/shared-tool-executor.test.ts` and the receipts of
//! `tests/cron-delivery-mode.test.ts`: the reminder tools an engine calls.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use tb_cards::tools::cron_add_tool::execute_cron_add_tool;
use tb_cards::tools::tool_executor::execute_core_tool;
use tb_cards::tools::{CoreToolContext, CoreToolResult};
use tb_core_api::Scheduler;
use tb_engine_api::Locale;
use tb_js::json::{ValueExt, json};
use tb_js::{Res, Value, time};
use tb_state::cron_store::{CronDeliveryMode, CronJobInput, CronJobRecord, CronRunResult, CronSessionMode, CronStore};

use crate::common::*;

#[derive(Default)]
struct Reminders {
    refreshed: Cell<usize>,
    run: RefCell<Vec<String>>,
    never_ends: Cell<bool>,
}

#[async_trait(?Send)]
impl Scheduler for Reminders {
    async fn refresh(&self) -> Res {
        self.refreshed.set(self.refreshed.get() + 1);
        Ok(())
    }
    async fn run_job_now(&self, job_id: &str) -> Res<bool> {
        self.run.borrow_mut().push(job_id.to_owned());
        if self.never_ends.get() {
            std::future::pending::<()>().await;
        }
        Ok(true)
    }
}

struct Bot {
    folder: Folder,
    store: CronStore,
    scheduler: Rc<Reminders>,
}

impl Bot {
    fn new() -> Self {
        let folder = Folder::new();
        Self { store: CronStore::new(&folder, None), scheduler: Rc::default(), folder }
    }
    fn context(&self, locale: Locale) -> CoreToolContext {
        CoreToolContext {
            scheduler: Some(self.scheduler.clone()),
            state_dir: self.folder.to_string(),
            chat_id: 123,
            user_id: 456,
            chat_type: Some("private".to_owned()),
            message_thread_id: None,
            conversation_key: None,
            lark_chat_id: None,
            lark_thread_id: None,
            lark_message_id: None,
            locale,
            instance_name: None,
            update_id: None,
        }
    }
    async fn add(&self, payload: Value) -> CoreToolResult {
        execute_cron_add_tool(&payload, &self.context(Locale::En)).await
    }
    async fn call(&self, name: &str, payload: Value) -> CoreToolResult {
        execute_core_tool(name, &payload, &self.context(Locale::En)).await
    }
    async fn job(&self, chat_id: i64, prompt: &str) -> CronJobRecord {
        let input = CronJobInput { chat_id, user_id: 456, cron_expr: "0 9 * * *".to_owned(), prompt: prompt.to_owned(), ..CronJobInput::default() };
        self.store.add(input).await.expect("a job")
    }
    async fn jobs(&self) -> Vec<CronJobRecord> {
        self.store.list().await.expect("the jobs")
    }
    async fn get(&self, job: &CronJobRecord) -> Option<CronJobRecord> {
        self.store.get(&job.id).await.expect("the job")
    }
}

#[test]
fn adds_a_reminder_to_the_current_conversation_only() {
    real(async {
        let bot = Bot::new();
        let before = time::now_ms();
        let result = bot.add(json!({ "in": "10m", "prompt": "check email", "chatId": 999 })).await;
        assert!(result.ok && result.message.contains("Scheduled task added"), "{result:?}");
        let jobs = bot.jobs().await;
        let [job] = &jobs[..] else { panic!("{jobs:?}") };
        assert_eq!((job.chat_id, job.user_id, job.locale.as_deref(), &*job.prompt), (123, 456, Some("en"), "check email"));
        assert_eq!((job.session_mode, job.delivery_mode, job.run_once), (CronSessionMode::NewPerRun, CronDeliveryMode::Notify, true));
        let at = time::parse(job.target_at.as_deref().unwrap()).unwrap();
        assert!((before + 600_000..=time::now_ms() + 600_000).contains(&at));
        assert_eq!(bot.scheduler.refreshed.get(), 1);
        let events = bot.folder.timeline();
        assert_eq!(events[0].str_prop("detail"), Some("cron.add tool accepted"));
    });
}

#[test]
fn a_time_without_an_offset_is_meant_in_the_timezone_of_the_job_or_the_bot() {
    real(async {
        let bot = Bot::new();
        // 09:00 in Shanghai is 01:00 UTC, whatever the timezone of this computer.
        assert!(bot.add(json!({ "at": "2030-01-15T09:00:00", "timezone": "Asia/Shanghai", "prompt": "morning brief" })).await.ok);
        assert!(bot.add(json!({ "at": "2030-01-15T09:00:00+08:00", "timezone": "America/New_York", "prompt": "offset wins" })).await.ok);
        bot.folder.write("config.json", &json!({ "timezone": "Asia/Shanghai" }));
        assert!(bot.add(json!({ "at": "2030-06-15T09:00:00", "prompt": "instance tz" })).await.ok);
        let jobs = bot.jobs().await;
        let times: Vec<_> = jobs.iter().map(|job| job.target_at.as_deref().unwrap()).collect();
        assert_eq!(times, ["2030-01-15T01:00:00.000Z", "2030-01-15T01:00:00.000Z", "2030-06-15T01:00:00.000Z"]);
        assert_eq!(jobs[0].timezone.as_deref(), Some("Asia/Shanghai"));
    });
}

#[test]
fn explains_an_impossible_time() {
    real(async {
        let bot = Bot::new();
        for at in ["2030-13-01T09:00:00", "2030-02-30T09:00:00", "2030-1-1 24:00", "2030-1-1 9:75"] {
            let result = bot.add(json!({ "at": at, "timezone": "Asia/Shanghai", "prompt": "no such time" })).await;
            assert!(!result.ok && result.error.unwrap().contains("invalid at timestamp"), "{at}");
        }
        let result = bot.add(json!({ "at": "afternoon", "prompt": "check market" })).await;
        assert!(!result.ok);
        assert!(result.message.contains("Invalid reminder time") && result.message.contains("at must be an ISO date-time"), "{}", result.message);
        assert!(!result.message.contains("invalid at timestamp"));
        assert!(bot.jobs().await.is_empty());
    });
}

#[test]
fn says_whether_the_bot_will_run_or_only_remind() {
    real(async {
        let bot = Bot::new();
        let zh = bot.context(Locale::Zh);
        let reminder = execute_cron_add_tool(&json!({ "in": "10m", "prompt": "喝水" }), &zh).await;
        assert!(reminder.message.contains("仅发送提醒") && reminder.message.contains("不会运行 Bot"), "{}", reminder.message);
        let task = execute_cron_add_tool(&json!({ "in": "10m", "prompt": "检查额度并通知另一个 Bot", "deliveryMode": "agent" }), &zh).await;
        assert!(task.message.contains("自动运行 Bot"), "{}", task.message);
        let reminder = bot.add(json!({ "in": "10m", "prompt": "Drink water" })).await.message.to_lowercase();
        assert!(reminder.contains("only reminds you") || reminder.contains("reminder only"), "{reminder}");
        assert!(reminder.contains("bot will not run"), "{reminder}");
        let task = bot.add(json!({ "cron": "0 9 * * *", "prompt": "Send morning digest" })).await.message.to_lowercase();
        assert!(task.contains("bot will run"), "{task}");
    });
}

#[test]
fn refuses_an_unknown_tool() {
    real(async {
        let bot = Bot::new();
        let context = CoreToolContext { scheduler: None, ..bot.context(Locale::En) };
        let result = execute_core_tool("missing.tool", &json!({}), &context).await;
        assert_eq!((result.ok, result.status(), &*result.message), (false, "rejected", "✗ Tool failed: unknown tool missing.tool"));
        assert_eq!(result.error.as_deref(), Some("unknown tool missing.tool"));
        assert_eq!(bot.folder.timeline()[0].str_prop("type"), Some("tool.executed"));
    });
}

#[test]
fn lists_the_jobs_of_the_current_conversation_with_their_failures() {
    real(async {
        let bot = Bot::new();
        let mine = bot.job(123, "mine").await;
        bot.job(999, "theirs").await;
        let failed = CronRunResult {
            success: false,
            budget_blocked: false,
            error: Some("boom".to_owned()),
            ran_at: "2026-04-29T05:00:00.000Z".to_owned(),
            claim_id: None,
            failed_before_admission: false,
        };
        bot.store.record_run(&mine.id, failed, None).await.unwrap();
        let result = bot.call("cron.list", json!({})).await;
        assert!(result.ok && result.message.contains("mine") && !result.message.contains("theirs"), "{}", result.message);
        assert!(result.message.contains("failures: 1/3"), "{}", result.message);
        assert!(result.message.contains("recent: 2026-04-29T05:00:00.000Z failed: boom"), "{}", result.message);
        let blocked = CronRunResult { budget_blocked: true, ran_at: "2026-04-29T06:00:00.000Z".to_owned(), ..CronRunResult::default() };
        bot.store.record_run(&mine.id, blocked, None).await.unwrap();
        let result = bot.call("cron.list", json!({})).await;
        assert!(result.ok && result.message.contains("budget is used up"), "{}", result.message);
        assert!(result.message.contains("failures: 1/3") && !result.message.contains("budget_exhausted"), "{}", result.message);
    });
}

#[test]
fn removes_a_job_by_id_or_by_a_query_with_one_match() {
    real(async {
        let bot = Bot::new();
        let (first, second, theirs) = (bot.job(123, "看示例科技价格").await, bot.job(123, "看示例科技新闻").await, bot.job(999, "看示例科技价格").await);
        let zh = bot.context(Locale::Zh);
        let ambiguous = execute_core_tool("cron.remove", &json!({ "query": "示例科技" }), &zh).await;
        assert!(!ambiguous.ok && ambiguous.message.contains("匹配到多个任务"), "{}", ambiguous.message);
        assert!(ambiguous.message.contains(&first.id) && ambiguous.message.contains(&second.id));
        assert_eq!((bot.jobs().await.len(), bot.scheduler.refreshed.get()), (3, 0));

        let refused = bot.call("cron.remove", json!({ "id": theirs.id })).await;
        assert!(!refused.ok && refused.message.contains("Task not found"), "{}", refused.message);

        assert!(bot.call("cron.remove", json!({ "id": first.id })).await.ok);
        let removed = execute_core_tool("cron.remove", &json!({ "query": "取消示例科技的提醒" }), &zh).await;
        assert!(removed.ok && removed.message.contains(&second.id), "{}", removed.message);
        assert_eq!(bot.scheduler.refreshed.get(), 2);
        assert_eq!(bot.jobs().await.into_iter().map(|job| job.id).collect::<Vec<_>>(), [theirs.id]);
    });
}

#[test]
fn toggles_a_job_by_id_or_query() {
    real(async {
        let bot = Bot::new();
        let mine = bot.job(123, "morning summary").await;
        let result = bot.call("cron.toggle", json!({ "id": mine.id })).await;
        assert!(result.ok && result.message.contains("disabled"), "{}", result.message);
        assert!(!bot.get(&mine).await.unwrap().enabled);
        let result = bot.call("cron.toggle", json!({ "query": "Morning" })).await;
        assert!(result.ok && result.message.contains(&mine.id), "{}", result.message);
        assert!(bot.get(&mine).await.unwrap().enabled);
    });
}

#[test]
fn runs_an_enabled_job_without_waiting_for_it() {
    real(async {
        let bot = Bot::new();
        let mine = bot.job(123, "mine").await;
        bot.store.toggle_enabled(&mine.id).await.unwrap();
        // The scheduler ignores a disabled job: success would be a lie.
        let refused = bot.call("cron.run", json!({ "id": mine.id })).await;
        assert!(!refused.ok && refused.message.to_lowercase().contains("disabled"), "{}", refused.message);
        settle().await;
        assert!(bot.scheduler.run.borrow().is_empty());

        bot.store.toggle_enabled(&mine.id).await.unwrap();
        bot.scheduler.never_ends.set(true);
        let result = bot.call("cron.run", json!({ "id": mine.id })).await;
        assert!(result.ok && result.message.contains("triggered"), "{}", result.message);
        settle().await;
        assert_eq!(*bot.scheduler.run.borrow(), [mine.id]);
    });
}
