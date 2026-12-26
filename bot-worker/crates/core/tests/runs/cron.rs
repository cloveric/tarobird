//! `core-cron`, `cron-conversation-context`, `cron-delivery-mode`, the executor
//! cases of `cron-run-once-claim`, and the scheduled runs of
//! `core-service-compat`, `run-presentation`, `codex-web-citations`,
//! `core-goal-flow-fixes`, `failed-turn-usage`, `saved-workspaces` and
//! `gateway-workflows`: real job files, scheduler, queue and delivery; only the
//! engine and the App are scripted.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use tb_core::cron::{CronExecutorInput, build_core_cron_executor, send_core_cron_failure_notification};
use tb_core_api::{ActiveRun, CoreBridge, RunController, SendInput, SendOptions, ServiceRuntime, TurnInput, TurnResponse};
use tb_engine_api::errors::with_failed_turn_usage;
use tb_engine_api::{AdapterResponse, AdapterUsage, ApprovalDecision, ApprovalRequest, Engine};
use tb_js::json::{ValueExt, json};
use tb_js::promise::LocalFuture;
use tb_js::string::len16;
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value, bail, re, time};
use tb_runtime::cron_scheduler::{CronExecutionLifecycle, CronExecutionOutcome, CronExecutor, CronJobs, CronScheduler, CronSchedulerOptions};
use tb_state::cron_store::{
    CronChannel, CronDeliveryMode, CronJobInput, CronJobRecord, CronJobUpdate, CronRunResult, CronSessionMode, CronStore, RunOnceStatus, RunOnceTrigger,
};
use tb_state::usage_store::UsageStore;

use crate::common::*;

type Script = Rc<dyn Fn(TurnInput) -> LocalFuture<'static, Res<String>>>;

/// An engine that answers from a script.
struct Scripted {
    turns: RefCell<Vec<TurnInput>>,
    script: Script,
}

impl Scripted {
    fn new(script: impl Fn(TurnInput) -> LocalFuture<'static, Res<String>> + 'static) -> Rc<Self> {
        Rc::new(Self { turns: RefCell::default(), script: Rc::new(script) })
    }
    fn says(text: &str) -> Rc<Self> {
        let text = text.to_owned();
        Self::new(move |_| {
            let text = text.clone();
            Box::pin(async move { Ok(text) })
        })
    }
    fn turns(&self) -> usize {
        self.turns.borrow().len()
    }
    fn last(&self) -> TurnInput {
        self.turns.borrow().last().expect("a turn").clone()
    }
}

#[async_trait(?Send)]
impl CoreBridge for Scripted {
    async fn handle_authorized_message(&self, input: TurnInput) -> Res<TurnResponse> {
        self.turns.borrow_mut().push(input.clone());
        let text = (self.script)(input).await?;
        Ok(AdapterResponse { text, ..AdapterResponse::default() }.into())
    }
}

struct Bot {
    folder: Folder,
    store: Rc<CronStore>,
    channel: Rc<Fake>,
    engine: Rc<Scripted>,
    runtime: ServiceRuntime,
    failures: Rc<RefCell<Vec<String>>>,
}

const KEY: &str = "lark:gw_test";

impl Bot {
    fn new(engine: Rc<Scripted>) -> Self {
        let folder = Folder::new();
        folder.write("config.json", &json!({ "engine": "codex", "locale": "en" }));
        Self {
            store: Rc::new(CronStore::new(&folder, None)),
            channel: Fake::new(),
            runtime: ServiceRuntime::new(None),
            failures: Rc::default(),
            engine,
            folder,
        }
    }
    /// As the App service sets it up.
    fn input(&self) -> CronExecutorInput {
        CronExecutorInput::new(self.channel.clone(), self.engine.clone(), self.runtime.clone(), &*self.folder)
    }
    /// Without delivery and card: the answer is sent as text.
    fn plain(&self) -> CronExecutorInput {
        CronExecutorInput { deliver_response: None, create_run_card: None, request_approval: None, ..self.input() }
    }
    fn scheduler(&self, store: Rc<dyn CronJobs>, executor: CronExecutor, executor_manages_admission: bool) -> CronScheduler {
        let failures = self.failures.clone();
        CronScheduler::new(CronSchedulerOptions {
            store,
            executor,
            executor_manages_admission,
            state_dir: self.folder.to_string(),
            instance_name: Some("bot1".to_owned()),
            log: Some(Rc::new(|_| {})),
            timeout_ms_per_minute: None,
            on_job_failure: Some(Rc::new(move |_, message| {
                failures.borrow_mut().push(message);
                Box::pin(async { Ok(()) })
            })),
        })
    }
    async fn add(&self, input: CronJobInput) -> CronJobRecord {
        self.store.add(input).await.expect("a job")
    }
    async fn get(&self, job: &CronJobRecord) -> CronJobRecord {
        self.store.get(&job.id).await.unwrap().expect("the job")
    }
    /// Runs the job once through a scheduler of its own.
    async fn fire(&self, executor: CronExecutor, job: &CronJobRecord) {
        let scheduler = self.scheduler(self.store.clone(), executor, false);
        scheduler.run_job_now(&job.id).await.unwrap();
        scheduler.stop().await.unwrap();
    }
    fn completed(&self, job: &CronJobRecord) -> Value {
        self.event("cron.completed", job)
    }
    fn event(&self, kind: &str, job: &CronJobRecord) -> Value {
        let found =
            self.folder.timeline().into_iter().find(|event| event.str_prop("type") == Some(kind) && event["metadata"].str_prop("cronJobId") == Some(&job.id));
        found.unwrap_or_else(|| panic!("no {kind}"))
    }
    fn sends(&self) -> Vec<(String, SendInput, SendOptions)> {
        let calls = self.channel.calls.borrow();
        calls
            .iter()
            .filter_map(|call| if let Call::Send { to, input, options, .. } = call { Some((to.clone(), input.clone(), options.clone())) } else { None })
            .collect()
    }
    /// The only thing sent, a text.
    fn sent_text(&self) -> (String, SendOptions) {
        let mut sends = self.sends();
        assert_eq!(sends.len(), 1);
        match sends.pop() {
            Some((_, SendInput::Text(text) | SendInput::Markdown(text), options)) => (text, options),
            _ => panic!("no text"),
        }
    }
}

fn task(prompt: &str) -> CronJobInput {
    CronJobInput {
        channel: Some(CronChannel::Lark),
        chat_id: 1,
        user_id: 2,
        chat_type: Some("private".to_owned()),
        cron_expr: "0 9 * * *".to_owned(),
        prompt: prompt.to_owned(),
        lark_chat_id: Some("gw_test".to_owned()),
        conversation_key: Some(KEY.to_owned()),
        delivery_mode: Some(CronDeliveryMode::Agent),
        locale: Some("en".to_owned()),
        ..CronJobInput::default()
    }
}

/// A one-time job that is due far in the future.
fn once(prompt: &str) -> CronJobInput {
    CronJobInput { run_once: Some(true), target_at: Some("2099-01-01T00:00:00.000Z".to_owned()), timeout_mins: Some(0), ..task(prompt) }
}

fn in_thread(input: CronJobInput) -> CronJobInput {
    CronJobInput {
        chat_type: Some("group".to_owned()),
        conversation_key: Some("lark:gw_test:thread".to_owned()),
        lark_thread_id: Some("thread".to_owned()),
        lark_message_id: Some("origin".to_owned()),
        ..input
    }
}

fn thread_reply() -> SendOptions {
    SendOptions { reply_to: Some("origin".to_owned()), reply_in_thread: true }
}

/// Occupies the conversation until the result is resolved.
fn occupy(runtime: &ServiceRuntime) -> (Deferred<()>, Promise<Option<()>>) {
    let release = Deferred::new();
    let waiting = release.promise();
    (release, runtime.chat_queue.enqueue(KEY, move || waiting, Default::default()))
}

#[test]
fn nested_changes_of_jobs_are_ignored_and_no_failure_of_the_job() {
    real(async {
        let bot = Bot::new(Scripted::says(r#"[tool:{"name":"cron.add","payload":{"in":"5m","prompt":"nested"}}]"#));
        let job = bot.add(CronJobInput { max_failures: Some(3), locale: None, ..task("daily task") }).await;
        // The job without a language takes the one of the Bot.
        bot.folder.write("config.json", &json!({ "engine": "codex", "locale": "zh" }));
        let executor = build_core_cron_executor(CronExecutorInput { create_run_card: None, ..bot.input() });
        let scheduler = Rc::new(bot.scheduler(bot.store.clone(), executor, false));
        *bot.runtime.scheduler.borrow_mut() = Some(scheduler.clone());
        for _ in 0..3 {
            scheduler.run_job_now(&job.id).await.unwrap();
        }
        scheduler.stop().await.unwrap();
        let after = bot.get(&job).await;
        assert_eq!((after.enabled, after.failure_count, bot.store.list().await.unwrap().len()), (true, 0, 1));
        assert!(bot.channel.texts().iter().any(|text| text.contains("本次请求已忽略")), "{:?}", bot.channel.texts());
    });
}

#[test]
fn an_exhausted_budget_blocks_the_run_without_failing_the_job() {
    real(async {
        let bot = Bot::new(Scripted::says("should not run"));
        bot.folder.write("config.json", &json!({ "budgetUsd": 1.0 }));
        bot.folder.write(
            "usage.json",
            &json!({
                "totalInputTokens": 10, "totalOutputTokens": 10, "totalCachedTokens": 0, "totalCostUsd": 1.25, "requestCount": 2,
                "lastUpdatedAt": "2026-11-24T00:00:00.000Z",
            }),
        );
        let job = bot.add(CronJobInput { max_failures: Some(1), ..task("daily brief") }).await;
        let executor = build_core_cron_executor(CronExecutorInput { instance_name: Some("bot1".to_owned()), ..bot.input() });
        bot.fire(executor, &job).await;

        let (text, options) = bot.sent_text();
        assert!(text.contains("Budget exhausted") && options == SendOptions::default(), "{text}");
        assert_eq!((bot.engine.turns(), bot.failures.borrow().len()), (0, 0));
        let after = bot.get(&job).await;
        assert!(
            after.enabled && after.failure_count == 0 && after.last_error.as_deref() == Some("budget_exhausted") && after.last_success_at.is_none(),
            "{after:?}"
        );
        assert_eq!(after.run_history.len(), 1);
        assert!(!after.run_history[0].success && after.run_history[0].error.as_deref() == Some("budget_exhausted"));
        let blocked = bot.event("budget.blocked", &job);
        assert_eq!(blocked.str_prop("detail"), Some("budget exhausted"));
        assert_eq!((blocked["metadata"].f64_prop("budgetUsd"), blocked["metadata"].f64_prop("totalCostUsd")), (Some(1.0), Some(1.25)));
        let completed = bot.completed(&job);
        assert_eq!((completed.str_prop("outcome"), completed.str_prop("detail")), (Some("blocked"), Some("budget exhausted (Bot did not run)")));
        assert_eq!((completed["metadata"].str_prop("deliveryMode"), completed["metadata"].str_prop("reason")), (Some("agent"), Some("budget_exhausted")));
    });
}

#[test]
fn an_ai_task_is_the_active_run_and_asks_for_approval() {
    real(async {
        let engine = Scripted::new(|input| {
            Box::pin(async move {
                let request = ApprovalRequest {
                    engine: Engine::Codex,
                    tool_name: "Bash".to_owned(),
                    tool_input: json!({ "command": "date" }),
                    worker_name: None,
                    cwd: None,
                    session_id: None,
                    abort_signal: None,
                    permission_suggestions: None,
                    approval_scopes: None,
                    supports_answer_progress: false,
                };
                input.on_approval_request.expect("approvals")(request).await?;
                input.abort_signal.expect("a signal").cancelled().await;
                bail!("cron stopped")
            })
        });
        let bot = Bot::new(engine);
        let asked = Rc::new(Cell::new(0));
        let count = asked.clone();
        let input = CronExecutorInput {
            request_approval: Some(Rc::new(move |input| {
                assert_eq!((input.request.tool_name.as_str(), input.conversation_key.as_deref()), ("Bash", Some(KEY)));
                count.set(count.get() + 1);
                Box::pin(async { Ok(ApprovalDecision::Allow { session: false, updated_input: None, on_answer_progress: None }) })
            })),
            ..bot.plain()
        };
        let job = bot.add(task("run tools")).await;
        let running = Promise::start(build_core_cron_executor(input)(job, None, None));
        until("the approval", || asked.get() == 1).await;
        settle().await;
        bot.runtime.active_runs.get(KEY).expect("the active run").abort_controller.abort();
        assert_eq!(running.await.unwrap_err().message(), "cron stopped");
        assert!(bot.runtime.active_runs.get(KEY).is_none());
    });
}

#[test]
fn a_run_starts_when_the_conversation_is_free() {
    real(async {
        let bot = Bot::new(Scripted::says("done"));
        let (release, blocking) = occupy(&bot.runtime);
        let job = bot.add(task("Test")).await;
        let (deferred, started) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (defer, start) = (deferred.clone(), started.clone());
        let lifecycle = CronExecutionLifecycle {
            defer_timeout_until_started: Rc::new(move || {
                defer.set(defer.get() + 1);
                let start = start.clone();
                Rc::new(move || {
                    start.set(start.get() + 1);
                    Promise::resolved(())
                })
            }),
        };
        let pending = Promise::start(build_core_cron_executor(bot.plain())(job, None, Some(lifecycle)));
        until("the queued run", || bot.runtime.chat_queue.pending_count(KEY) == 1).await;
        assert_eq!((deferred.get(), started.get(), bot.engine.turns()), (1, 0, 0));
        release.resolve(());
        blocking.await.unwrap();
        assert!(matches!(pending.await.unwrap(), Some(CronExecutionOutcome::Completed)));
        assert_eq!((started.get(), bot.engine.turns()), (1, 1));
    });
}

#[test]
fn a_waiting_job_is_checked_again_before_it_runs() {
    real(async {
        for change in ["unchanged", "disabled", "deleted", "edited"] {
            let bot = Bot::new(Scripted::says("done"));
            let scheduler = bot.scheduler(bot.store.clone(), build_core_cron_executor(bot.plain()), true);
            let (release, blocking) = occupy(&bot.runtime);
            let job = bot.add(task("Original scheduled task")).await;
            let pending = scheduler.run_job_now(&job.id);
            until("the queued run", || bot.runtime.chat_queue.pending_count(KEY) == 1).await;
            match change {
                "disabled" => drop(bot.store.update(&job.id, CronJobUpdate { enabled: Some(false), ..CronJobUpdate::default() }, None).await.unwrap()),
                "deleted" => assert!(bot.store.remove(&job.id, None).await.unwrap()),
                "edited" => drop(
                    bot.store.update(&job.id, CronJobUpdate { prompt: Some("New scheduled task".to_owned()), ..CronJobUpdate::default() }, None).await.unwrap(),
                ),
                _ => {}
            }
            release.resolve(());
            blocking.await.unwrap();
            let _ = pending.await;
            if change == "unchanged" {
                assert_eq!((bot.engine.turns(), &*bot.engine.last().text), (1, "Original scheduled task"));
            } else {
                assert_eq!((bot.engine.turns(), bot.sends().len()), (0, 0), "{change}");
                let current = bot.store.get(&job.id).await.unwrap();
                assert_eq!(current.is_none(), change == "deleted");
                if let Some(current) = current {
                    assert_eq!((current.enabled, current.failure_count, current.last_run_at), (change == "edited", 0, None));
                }
                let skipped = bot.event("cron.skipped", &job);
                assert_eq!(skipped["metadata"].str_prop("reason"), Some("schedule_conflict"), "{change}");
                if change == "edited" {
                    scheduler.run_job_now(&job.id).await.unwrap();
                    assert_eq!((bot.engine.turns(), &*bot.engine.last().text), (1, "New scheduled task"));
                }
            }
            assert!(bot.failures.borrow().is_empty());
            scheduler.stop().await.unwrap();
        }
    });
}

#[test]
fn a_waiting_one_time_job_is_claimed_only_when_it_runs() {
    real(async {
        for cancel in [false, true] {
            let folder: Rc<RefCell<Option<(Rc<CronStore>, String)>>> = Rc::default();
            let seen = folder.clone();
            let engine = Scripted::new(move |_| {
                let (store, id) = seen.borrow().clone().expect("the job");
                Box::pin(async move {
                    let job = store.get(&id).await?.expect("the job");
                    assert!(!job.enabled && job.run_once_execution.is_some_and(|run| run.status == RunOnceStatus::Started));
                    Ok("done".to_owned())
                })
            });
            let bot = Bot::new(engine);
            let (release, blocking) = occupy(&bot.runtime);
            let job = bot.add(once("once")).await;
            *folder.borrow_mut() = Some((bot.store.clone(), job.id.clone()));
            let scheduler = bot.scheduler(bot.store.clone(), build_core_cron_executor(bot.plain()), true);
            let running = scheduler.run_job_now(&job.id);
            until("the queued run", || bot.runtime.chat_queue.pending_count(KEY) == 1).await;
            let waiting = bot.get(&job).await;
            assert!(waiting.enabled && waiting.failure_count == 0 && waiting.run_once_execution.is_none());
            let stopping = if cancel { scheduler.stop() } else { Promise::resolved(()) };
            release.resolve(());
            blocking.await.unwrap();
            let _ = running.await;
            stopping.await.unwrap();
            assert_eq!(bot.engine.turns(), usize::from(!cancel));
            let after = bot.get(&job).await;
            assert!(after.enabled == cancel && after.run_once_execution.is_none());
            scheduler.stop().await.unwrap();
        }
    });
}

/// A job file whose claims, and perhaps results, cannot be written.
struct Unwritable {
    store: Rc<CronStore>,
    claims: Cell<usize>,
    broken: Cell<bool>,
    results_too: bool,
}

#[async_trait(?Send)]
impl CronJobs for Unwritable {
    async fn list(&self) -> Res<Vec<CronJobRecord>> {
        CronJobs::list(&*self.store).await
    }
    async fn get(&self, id: &str) -> Res<Option<CronJobRecord>> {
        CronJobs::get(&*self.store, id).await
    }
    async fn update(&self, id: &str, patch: CronJobUpdate, expected_updated_at: &str) -> Res<Option<CronJobRecord>> {
        CronJobs::update(&*self.store, id, patch, expected_updated_at).await
    }
    async fn record_run(&self, id: &str, result: CronRunResult, expected_updated_at: &str) -> Res<Option<CronJobRecord>> {
        if self.broken.get() && self.results_too {
            bail!("still unavailable");
        }
        CronJobs::record_run(&*self.store, id, result, expected_updated_at).await
    }
    async fn claim_run_once(&self, id: &str, expected_updated_at: &str, trigger: RunOnceTrigger, signal: AbortSignal) -> Res<CronJobRecord> {
        if self.broken.get() {
            self.claims.set(self.claims.get() + 1);
            bail!("disk unavailable");
        }
        CronJobs::claim_run_once(&*self.store, id, expected_updated_at, trigger, signal).await
    }
    async fn release_unstarted_run_once(&self, id: &str, claim_id: &str, expected_updated_at: &str) -> Res {
        CronJobs::release_unstarted_run_once(&*self.store, id, claim_id, expected_updated_at).await
    }
    async fn mark_run_once_unconfirmed(&self, id: &str, claim_id: &str) -> Res<Option<CronJobRecord>> {
        CronJobs::mark_run_once_unconfirmed(&*self.store, id, claim_id).await
    }
    async fn recover_run_once_executions(&self) -> Res<Vec<CronJobRecord>> {
        CronJobs::recover_run_once_executions(&*self.store).await
    }
}

#[test]
fn a_failed_claim_waits_for_an_explicit_retry() {
    real(async {
        for results_too in [false, true] {
            let bot = Bot::new(Scripted::says("done"));
            let job = bot.add(CronJobInput { target_at: Some(time::iso(time::now_ms() - 1_000)), ..once("once") }).await;
            let store = Rc::new(Unwritable { store: bot.store.clone(), claims: Cell::new(0), broken: Cell::new(true), results_too });
            let scheduler = bot.scheduler(store.clone(), build_core_cron_executor(bot.plain()), true);
            scheduler.start().await.unwrap();
            until("the failure", || bot.failures.borrow().len() == 1 && scheduler.active_count() == 0).await;
            let waiting = bot.get(&job).await;
            assert!(waiting.enabled && waiting.run_once_execution.is_none());
            assert_eq!(waiting.failure_count, i64::from(!results_too));
            assert!(bot.failures.borrow()[0].contains("未执行，等待重试"), "{:?}", bot.failures.borrow());
            for _ in 0..3 {
                scheduler.refresh().await.unwrap();
                scheduler.pause_admission();
                scheduler.resume_admission().await.unwrap();
                assert_eq!(scheduler.count_scheduled(), 0);
                sleep(20).await;
            }
            assert_eq!((store.claims.get(), bot.engine.turns(), bot.failures.borrow().len()), (1, 0, 1));
            store.broken.set(false);
            scheduler.run_job_now(&job.id).await.unwrap();
            assert_eq!(bot.engine.turns(), 1);
            let after = bot.get(&job).await;
            assert!(!after.enabled && after.failure_count == 0 && after.last_success_at.is_some());
            scheduler.stop().await.unwrap();
        }
    });
}

#[test]
fn a_scheduled_turn_works_in_the_folder_of_its_conversation() {
    real(async {
        for mode in [CronSessionMode::Reuse, CronSessionMode::NewPerRun] {
            let engine = Scripted::new(|input| {
                Box::pin(async move { Ok(format!("[send-file:{}]", tb_js::path::join(&[&input.workspace_override.expect("a workspace"), "report.txt"]))) })
            });
            let bot = Bot::new(engine);
            let workspace = bot.folder.path("resumed");
            std::fs::create_dir(&workspace).unwrap();
            std::fs::write(tb_js::path::join(&[&workspace, "report.txt"]), "report").unwrap();
            bot.folder.write(
                "session.json",
                &json!({ "chats": [{
                "telegramChatId": 1, "conversationKey": KEY, "codexSessionId": "native", "status": "idle", "updatedAt": "2026-11-20T00:00:00.000Z",
                "resume": { "sessionId": "native", "dirName": "resumed", "workspacePath": workspace },
            }] }),
            );
            // The folder chosen in the App counts only without a resumed one.
            *bot.channel.workspace.borrow_mut() = Some(bot.folder.path("chosen"));
            let job = bot.add(CronJobInput { session_mode: Some(mode), ..task("Send the project report") }).await;
            let execute = build_core_cron_executor(CronExecutorInput { create_run_card: None, ..bot.input() });
            execute(job.clone(), None, None).await.unwrap();
            let turn = bot.engine.last();
            assert_eq!(turn.workspace_override.as_deref(), Some(&*workspace));
            let session = turn.session_id_override;
            match mode {
                CronSessionMode::Reuse => assert_eq!(session, None),
                CronSessionMode::NewPerRun => assert!(re!(r"^tarobot-cron-[a-f0-9]{8}-").test(&session.unwrap())),
            }
            let sends = bot.sends();
            assert!(
                sends.iter().any(|(to, input, _)| to == "gw_test" && matches!(input, SendInput::Media { source, .. } if source[..] == *b"report")),
                "{sends:?}"
            );
        }
        let bot = Bot::new(Scripted::says("done"));
        let chosen = bot.folder.path("chosen");
        std::fs::create_dir(&chosen).unwrap();
        *bot.channel.workspace.borrow_mut() = Some(chosen.clone());
        let job = bot.add(task("Look")).await;
        build_core_cron_executor(bot.plain())(job, None, None).await.unwrap();
        assert_eq!(bot.engine.last().workspace_override, Some(chosen));
    });
}

#[test]
fn a_muted_reminder_says_so_in_the_timeline_only() {
    real(async {
        let bot = Bot::new(Scripted::says("should not run"));
        let job = bot.add(CronJobInput { delivery_mode: Some(CronDeliveryMode::Notify), mute: Some(true), ..once("Muted reminder") }).await;
        bot.fire(build_core_cron_executor(bot.plain()), &job).await;
        assert_eq!((bot.sends().len(), bot.engine.turns()), (0, 0));
        let completed = bot.completed(&job);
        assert_eq!((completed.str_prop("outcome"), completed.str_prop("detail")), (Some("success"), Some("reminder muted (Bot did not run)")));
        assert_eq!((completed["metadata"].str_prop("deliveryMode"), completed["metadata"].bool_prop("mute")), (Some("notify"), Some(true)));
    });
}

#[test]
fn a_muted_task_runs_without_card_events_or_messages() {
    real(async {
        let bot = Bot::new(Scripted::says("Scheduled result"));
        let job = bot.add(CronJobInput { mute: Some(true), ..task("Prepare a file silently") }).await;
        bot.fire(build_core_cron_executor(bot.input()), &job).await;
        let turn = bot.engine.last();
        assert!(turn.suppress_app_delivery && turn.on_engine_event.is_none());
        let output =
            ["workspace", ".tarobot-out", &format!("cron-{}", job.id)].into_iter().fold(bot.folder.to_string(), |path, part| tb_js::path::join(&[&path, part]));
        assert_eq!(turn.request_output_dir, Some(output));
        assert!(bot.channel.calls.borrow().is_empty());
        assert_eq!(bot.completed(&job).str_prop("detail"), Some("Bot turn completed"));
    });
}

#[test]
fn a_reminder_is_a_card_of_its_own_in_the_conversation_or_thread_it_came_from() {
    real(async {
        let bot = Bot::new(Scripted::says("should not run"));
        let reminder = |input: CronJobInput| CronJobInput { delivery_mode: Some(CronDeliveryMode::Notify), locale: None, ..input };
        let execute = build_core_cron_executor(bot.plain());
        for (job, options) in [
            (bot.add(reminder(once("提醒我：明天早定课"))).await, SendOptions::default()),
            (bot.add(reminder(in_thread(once("提醒我：明天早定课")))).await, thread_reply()),
        ] {
            bot.channel.calls.borrow_mut().clear();
            assert!(matches!(execute(job, None, None).await.unwrap(), Some(CronExecutionOutcome::ReminderSent)));
            let sends = bot.sends();
            let [(to, SendInput::Card(card), sent)] = &sends[..] else { panic!("{sends:?}") };
            assert_eq!((to.as_str(), sent), ("gw_test", &options));
            assert!(body(card).contains("提醒") && body(card).contains("早定课") && !body(card).contains("明天早定课"), "{}", body(card));
        }
        assert_eq!(bot.engine.turns(), 0);
        // The text of the card is bounded.
        let job = bot.add(reminder(once(&format!("提醒我：{}", "很长".repeat(1900))))).await;
        execute(CronJobRecord { prompt: "很长".repeat(3000), ..job }, None, None).await.unwrap();
        fn longest(value: &Value) -> usize {
            let own = value.str_prop("content").filter(|_| value.str_prop("tag") == Some("markdown")).map_or(0, len16);
            let inner = match value {
                Value::Array(items) => items.iter().map(longest).max(),
                Value::Object(map) => map.values().map(longest).max(),
                _ => None,
            };
            own.max(inner.unwrap_or(0))
        }
        let longest = longest(&bot.channel.sent_cards().pop().unwrap().body);
        assert!((1_000..=5_001).contains(&longest), "{longest}");
    });
}

#[test]
fn a_reminder_whose_card_fails_is_sent_as_text() {
    real(async {
        let mut bot = Bot::new(Scripted::says("should not run"));
        bot.channel = Fake::failing(|call| call.card().is_some());
        let job = bot.add(CronJobInput { delivery_mode: Some(CronDeliveryMode::Notify), ..once("remind me to drink water") }).await;
        build_core_cron_executor(bot.plain())(job, None, None).await.unwrap();
        let texts = bot.channel.texts();
        assert!(texts.len() == 1 && texts[0].starts_with("⏰ Reminder\ndrink water\n"), "{texts:?}");
    });
}

#[test]
fn a_task_answers_in_its_language_and_session() {
    real(async {
        let bot = Bot::new(Scripted::says("agent result"));
        let job = bot.add(task("daily summary")).await;
        let execute = build_core_cron_executor(bot.plain());
        bot.fire(execute.clone(), &job).await;
        let turn = bot.engine.last();
        assert_eq!((turn.locale, turn.conversation_key.as_deref(), &*turn.text), (Some(tb_engine_api::Locale::En), Some(KEY), "daily summary"));
        assert!(turn.session_id_override.unwrap().starts_with(&format!("tarobot-cron-{}-", job.id)));
        assert_eq!(bot.sent_text(), ("agent result".to_owned(), SendOptions::default()));
        let completed = bot.completed(&job);
        assert_eq!((completed.str_prop("outcome"), completed.str_prop("detail")), (Some("success"), Some("Bot turn completed")));
        assert_eq!(completed["metadata"].str_prop("deliveryMode"), Some("agent"));

        execute(CronJobRecord { session_mode: CronSessionMode::Reuse, ..job }, None, None).await.unwrap();
        assert_eq!(bot.engine.last().session_id_override, None);

        let bot = Bot::new(Scripted::says(""));
        let job = bot.add(task("daily summary")).await;
        build_core_cron_executor(bot.plain())(job, None, None).await.unwrap();
        assert_eq!(bot.sent_text().0, "(empty reply)");
    });
}

/// Writes a report into the folder for results and names it in the answer.
fn reports(name: &'static str) -> Rc<Scripted> {
    Scripted::new(move |input| {
        Box::pin(async move {
            let path = tb_js::path::join(&[&input.request_output_dir.expect("a folder for results"), name]);
            std::fs::write(&path, "data").unwrap();
            Ok(format!("Here is the summary [send-file:{path}]"))
        })
    })
}

#[test]
fn a_task_shows_its_answer_in_a_run_card_and_delivers_files() {
    real(async {
        let bot = Bot::new(reports("out.txt"));
        bot.folder.write("config.json", &json!({ "engine": "kimi" }));
        let job = bot.add(CronJobInput { locale: None, ..task("daily summary") }).await;
        bot.fire(build_core_cron_executor(bot.input()), &job).await;
        let cards: Vec<_> = bot.channel.updates().iter().map(|(_, card)| (phase(card), body(card))).collect();
        assert!(cards.iter().any(|(_, body)| body.contains("Here is the summary")));
        assert!(!cards.iter().any(|(_, body)| body.contains("send-file:")));
        let delivering = cards.iter().position(|(_, body)| body.contains("正在交付结果")).expect("delivering");
        let done = cards.iter().position(|(_, body)| body.contains("已完成")).expect("done");
        assert!(done > delivering && cards[delivering].0 == "delivering" && cards[done].0 == "done");
        let events = bot.folder.timeline();
        let file = events.iter().find(|event| event.str_prop("type") == Some("file.accepted")).expect("the file");
        assert_eq!((file["metadata"].str_prop("fileName"), file["metadata"].str_prop("larkChatId")), (Some("out.txt"), Some("gw_test")));
        assert!(bot.channel.texts().is_empty(), "{:?}", bot.channel.texts());
    });
}

#[test]
fn a_file_is_recorded_with_the_conversation_and_thread_of_the_job() {
    real(async {
        let bot = Bot::new(reports("cron-report.txt"));
        let job = bot.add(in_thread(task("生成报告"))).await;
        build_core_cron_executor(CronExecutorInput { create_run_card: None, ..bot.input() })(job, None, None).await.unwrap();
        let events = bot.folder.timeline();
        let file = events.iter().find(|event| event.str_prop("type") == Some("file.accepted")).expect("the file");
        assert_eq!((file.i64_prop("chatId"), file.i64_prop("userId"), file.str_prop("conversationKey")), (Some(1), Some(2), Some("lark:gw_test:thread")));
        let about = &file["metadata"];
        assert_eq!(
            (about.str_prop("fileName"), about.str_prop("larkMessageId"), about.str_prop("bridgeChatType")),
            (Some("cron-report.txt"), Some("origin"), Some("group"))
        );
        assert!(bot.sends().iter().all(|(_, _, options)| *options == thread_reply()));
    });
}

#[test]
fn a_task_shows_its_steps_and_sources() {
    real(async {
        let source = json!({ "title": "Fixture report", "url": "https://example.com/report", "refId": "turn0search0" });
        let raw = "Recovered evidence \u{e200}cite\u{e202}turn0search0\u{e201}";
        let engine = Scripted::new(move |input| {
            let source = source.clone();
            Box::pin(async move {
                let sink = input.on_engine_event.expect("events");
                for value in [
                    json!({ "type": "tool_use", "toolName": "Read", "toolUseId": "scheduled", "toolInput": { "path": "/report.txt" } }),
                    json!({ "type": "tool_result", "toolUseId": "scheduled", "output": "scheduled evidence" }),
                    json!({ "type": "tool_use", "toolName": "WebSearch", "toolUseId": "search-fixture" }),
                    json!({ "type": "tool_result", "toolName": "WebSearch", "toolUseId": "search-fixture", "sources": [source] }),
                    json!({ "type": "engine_retry", "status": "retrying", "attempt": 1, "reason": "connection", "delayMs": 0 }),
                    json!({ "type": "assistant_text", "text": raw, "delta": true }),
                ] {
                    sink(event(&value)).await?;
                }
                Ok(raw.to_owned())
            })
        });
        let bot = Bot::new(engine);
        let job = bot.add(task("Review report")).await;
        bot.fire(build_core_cron_executor(bot.input()), &job).await;
        let card = bot.channel.last();
        assert_eq!(phase(&card), "done");
        let entries = json!(card.run.as_ref().unwrap().entries);
        let step = entries.as_array().unwrap().iter().find(|entry| entry.str_prop("callId") == Some("scheduled")).expect("the step");
        assert_eq!((step.str_prop("output"), step.str_prop("status")), (Some("scheduled evidence"), Some("done")));
        let body = body(&card);
        assert!(body.contains("https://example.com/report"), "{body}");
        assert!(!body.contains("Source link unavailable") && !body.contains('\u{e200}'), "{body}");
        assert_eq!(elements(&card).matches("Recovered evidence").count(), 1);
    });
}

#[test]
fn work_that_outlives_the_turn_keeps_a_report_of_its_own() {
    real(async {
        let bot = Bot::new(Scripted::says("Scheduled task started"));
        let job = bot.add(task("Check report")).await;
        bot.fire(build_core_cron_executor(bot.input()), &job).await;
        let before = bot.channel.visible().len();
        let sink = bot.engine.last().on_engine_event.unwrap();
        let scope = json!({ "id": "scheduled_review", "kind": "background" });
        for value in [
            json!({ "type": "scoped", "scope": scope, "origin": "bound", "event": { "type": "tool_use", "toolName": "Read", "toolUseId": "cron_read" } }),
            json!({ "type": "scoped", "scope": scope, "origin": "bound", "event": { "type": "scope_status", "status": "done" } }),
            json!({ "type": "task_notification", "scopeId": "scheduled_review", "origin": "bound", "status": "completed", "text": "Scheduled final report" }),
        ] {
            sink(event(&value)).await.unwrap();
        }
        let cards = bot.channel.visible();
        assert_eq!(cards.len(), before + 1, "{:?}", bot.channel.texts());
        assert!(body(&cards[before]).contains("Scheduled final report"), "{}", body(&cards[before]));
    });
}

#[test]
fn a_task_leaves_the_pursuit_of_a_goal_alone() {
    real(async {
        let bot = Bot::new(Scripted::says("cron done"));
        let goal = RunController::goal();
        let run = ActiveRun {
            abort_controller: goal.clone(),
            has_run_card: true.into(),
            goal_watch: true.into(),
            started_at: Some(time::now_ms()).into(),
            ..Default::default()
        };
        bot.runtime.active_runs.set(KEY, Rc::new(run));
        let job = bot.add(task("daily brief")).await;
        build_core_cron_executor(bot.plain())(job, None, None).await.unwrap();
        assert_eq!(bot.engine.turns(), 1);
        assert!(!goal.signal().is_aborted() && goal.live_concurrent_turn().is_none());
        assert!(bot.runtime.active_runs.get(KEY).expect("the pursuit").abort_controller.same(&goal));
    });
}

#[test]
fn the_usage_of_a_turn_that_failed_midway_is_recorded() {
    real(async {
        let bot = Bot::new(Scripted::new(|_| {
            Box::pin(async {
                let billed =
                    AdapterUsage { input_tokens: 4, output_tokens: 102, cached_tokens: Some(40335), cost_usd: Some(0.00829), ..AdapterUsage::default() };
                Err(with_failed_turn_usage(JsError::new("the engine exited before the turn finished"), Some(&billed)))
            })
        }));
        let job = bot.add(task("usage fixture")).await;
        let failed = build_core_cron_executor(bot.input())(job, None, None).await;
        assert!(failed.is_err());
        let usage = UsageStore::new(&bot.folder).load().await.unwrap().totals;
        assert_eq!((usage.total_input_tokens, usage.total_output_tokens, usage.total_cached_tokens, usage.request_count), (4.0, 102.0, 40335.0, 1.0));
        assert!((usage.total_cost_usd - 0.00829).abs() < 1e-8);
        let card = bot.channel.last();
        assert_eq!(phase(&card), "error");
        assert!(!body(&card).contains("the engine exited"), "{}", body(&card));
        assert!(bot.runtime.active_runs.get(KEY).is_none());
    });
}

#[test]
fn a_failure_is_reported_where_the_job_came_from() {
    real(async {
        let bot = Bot::new(Scripted::says(""));
        let channel: tb_core_api::Channel = bot.channel.clone();
        let job = bot.add(CronJobInput { locale: None, ..in_thread(once("检查日报")) }).await;
        send_core_cron_failure_notification(&channel, &job, "boom").await.unwrap();
        let (text, options) = bot.sent_text();
        assert!(text.contains("定时任务执行失败") && text.contains("boom") && options == thread_reply(), "{text}");

        bot.channel.calls.borrow_mut().clear();
        send_core_cron_failure_notification(&channel, &job, &format!("stack\n{}", "x".repeat(9000))).await.unwrap();
        let (text, _) = bot.sent_text();
        assert!(len16(&text) <= 3500 && text.contains("已截断"), "{text}");

        bot.channel.calls.borrow_mut().clear();
        send_core_cron_failure_notification(&channel, &CronJobRecord { mute: true, ..job }, "boom").await.unwrap();
        assert!(bot.sends().is_empty());
    });
}
