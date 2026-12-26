//! `cron-scheduler.test.ts`, `cron-concurrency.test.ts`,
//! `cron-run-once-claim.test.ts` and the scheduler part of
//! `cron-delivery-mode.test.ts`; the timers against recorded runs of croner.
use std::collections::VecDeque;

use tb_js::json;
use tb_js::promise::LocalFuture;
use tb_js::time::{iso, now_ms, sleep};
use tb_state::cron_errors::cron_access_denied_error;
use tb_state::cron_store::{CronJobInput, RunOnceStatus, resolve_cron_store_path};
use tb_state::timeline_log::{parse_timeline_events, resolve_timeline_log_path};

use super::*;
use crate::testing::{Temp, local};

/// What happens to one call of a store method instead of the usual.
struct Fault<T> {
    /// Do the real work before `entered` and waiting.
    work_first: bool,
    entered: Deferred<()>,
    release: Promise<()>,
    result: Option<Res<T>>,
}

impl<T> Fault<T> {
    fn fail(message: &str) -> Self {
        Self::hold(&Deferred::new(), &Promise::resolved(()), Some(Err(message.into())))
    }
    fn hold(entered: &Deferred<()>, release: &Promise<()>, result: Option<Res<T>>) -> Self {
        Self { work_first: false, entered: entered.clone(), release: release.clone(), result }
    }

    async fn run(self, work: impl Future<Output = Res<T>>) -> Res<T> {
        if self.work_first {
            let result = work.await;
            self.entered.resolve(());
            self.release.await?;
            return result;
        }
        self.entered.resolve(());
        self.release.await?;
        match self.result {
            Some(result) => result,
            None => work.await,
        }
    }
}

type Faults<T> = RefCell<VecDeque<Fault<T>>>;

/// The store of a scheduler under test.
struct TestStore {
    store: CronStore,
    list: Faults<Vec<CronJobRecord>>,
    update: Faults<Option<CronJobRecord>>,
    record: Faults<Option<CronJobRecord>>,
    claim: Faults<CronJobRecord>,
    claims: Cell<usize>,
    /// Every claim or record fails while this is set.
    broken: Cell<Option<&'static str>>,
    broken_records: Cell<Option<&'static str>>,
    read: RefCell<Option<Deferred<()>>>,
}

async fn with_fault<T>(faults: &Faults<T>, work: impl Future<Output = Res<T>>) -> Res<T> {
    let fault = faults.borrow_mut().pop_front();
    match fault {
        Some(fault) => fault.run(work).await,
        None => work.await,
    }
}

#[async_trait(?Send)]
impl CronJobs for TestStore {
    async fn list(&self) -> Res<Vec<CronJobRecord>> {
        with_fault(&self.list, self.store.list()).await
    }
    async fn get(&self, id: &str) -> Res<Option<CronJobRecord>> {
        let job = self.store.get(id).await;
        if let Some(read) = self.read.borrow_mut().take() {
            read.resolve(());
        }
        job
    }
    async fn update(&self, id: &str, patch: CronJobUpdate, expected: &str) -> Res<Option<CronJobRecord>> {
        with_fault(&self.update, self.store.update(id, patch, Some(expected))).await
    }
    async fn record_run(&self, id: &str, result: CronRunResult, expected: &str) -> Res<Option<CronJobRecord>> {
        if let Some(message) = self.broken_records.get() {
            bail!("{message}");
        }
        with_fault(&self.record, self.store.record_run(id, result, Some(expected))).await
    }
    async fn claim_run_once(&self, id: &str, expected: &str, trigger: RunOnceTrigger, signal: AbortSignal) -> Res<CronJobRecord> {
        self.claims.set(self.claims.get() + 1);
        if let Some(message) = self.broken.get() {
            bail!("{message}");
        }
        with_fault(&self.claim, self.store.claim_run_once(id, expected, trigger, Some(signal))).await
    }
    async fn release_unstarted_run_once(&self, id: &str, claim_id: &str, expected: &str) -> Res {
        self.store.release_unstarted_run_once(id, claim_id, expected).await
    }
    async fn mark_run_once_unconfirmed(&self, id: &str, claim_id: &str) -> Res<Option<CronJobRecord>> {
        self.store.mark_run_once_unconfirmed(id, claim_id).await
    }
    async fn recover_run_once_executions(&self) -> Res<Vec<CronJobRecord>> {
        self.store.recover_run_once_executions().await
    }
}

type Outcome = Res<Option<CronExecutionOutcome>>;
type Step = Box<dyn FnOnce(CronJobRecord, AbortSignal, CronExecutionLifecycle) -> LocalFuture<'static, Outcome>>;

struct Fixture {
    root: Temp,
    store: CronStore,
    jobs: Rc<TestStore>,
    /// What the executor does next; without a step it succeeds at once.
    steps: Rc<RefCell<VecDeque<Step>>>,
    ran: Rc<RefCell<Vec<CronJobRecord>>>,
    failures: Rc<RefCell<Vec<(String, String)>>>,
    lines: Rc<RefCell<Vec<String>>>,
    manages_admission: Cell<bool>,
}

impl Fixture {
    fn new() -> Self {
        let root = Temp::new();
        let store = CronStore::new(root.path(), None);
        let jobs = Rc::new(TestStore {
            store: store.clone(),
            list: Faults::default(),
            update: Faults::default(),
            record: Faults::default(),
            claim: Faults::default(),
            claims: Cell::new(0),
            broken: Cell::new(None),
            broken_records: Cell::new(None),
            read: RefCell::new(None),
        });
        let (steps, ran, failures, lines) = Default::default();
        Self { root, store, jobs, steps, ran, failures, lines, manages_admission: Cell::new(false) }
    }

    fn options(&self) -> CronSchedulerOptions {
        let (steps, ran, failures, lines) = (self.steps.clone(), self.ran.clone(), self.failures.clone(), self.lines.clone());
        CronSchedulerOptions {
            store: self.jobs.clone(),
            executor: Rc::new(move |job, signal, lifecycle| {
                ran.borrow_mut().push(job.clone());
                let step = steps.borrow_mut().pop_front();
                let (signal, lifecycle) = (signal.unwrap(), lifecycle.unwrap());
                match step {
                    Some(step) => step(job, signal, lifecycle),
                    None => Box::pin(async { Ok(None) }),
                }
            }),
            executor_manages_admission: self.manages_admission.get(),
            state_dir: self.root.path().to_owned(),
            instance_name: Some("test".to_owned()),
            log: Some(Rc::new(move |line| lines.borrow_mut().push(line.to_owned()))),
            timeout_ms_per_minute: Some(10),
            on_job_failure: Some(Rc::new(move |job, message| {
                failures.borrow_mut().push((job.id, message));
                Box::pin(async { Ok(()) })
            })),
        }
    }
    fn scheduler(&self) -> CronScheduler {
        CronScheduler::new(self.options())
    }

    fn step<F: Future<Output = Outcome> + 'static>(&self, step: impl FnOnce(CronJobRecord, AbortSignal, CronExecutionLifecycle) -> F + 'static) {
        self.steps.borrow_mut().push_back(Box::new(move |job, signal, lifecycle| Box::pin(step(job, signal, lifecycle))));
    }
    /// The next run signals its start and waits for the end.
    fn step_until(&self, end: impl Into<Outcome>) -> (Deferred<()>, Deferred<()>) {
        let (started, finish) = (Deferred::new(), Deferred::new());
        let (signal, wait, end) = (started.clone(), finish.promise(), end.into());
        self.step(move |_, _, _| async move {
            signal.resolve(());
            wait.await?;
            end
        });
        (started, finish)
    }

    async fn add(&self, input: CronJobInput) -> CronJobRecord {
        self.store.add(input).await.unwrap()
    }
    async fn job(&self, id: &str) -> CronJobRecord {
        self.store.get(id).await.unwrap().unwrap()
    }
    async fn change(&self, id: &str, patch: CronJobUpdate) {
        self.store.update(id, patch, None).await.unwrap().unwrap();
    }
    fn runs(&self) -> usize {
        self.ran.borrow().len()
    }
    fn timeline(&self) -> String {
        std::fs::read_to_string(resolve_timeline_log_path(self.root.path())).unwrap_or_default()
    }
    fn logged(&self, text: &str) -> bool {
        self.lines.borrow().iter().any(|line| line.contains(text))
    }
}

fn daily() -> CronJobInput {
    CronJobInput { chat_id: 1, user_id: 1, cron_expr: "0 9 * * *".into(), prompt: "a".into(), ..CronJobInput::default() }
}
fn once(target_ms: i64) -> CronJobInput {
    CronJobInput { run_once: Some(true), target_at: Some(iso(target_ms)), prompt: "once".into(), timeout_mins: Some(0), ..daily() }
}
fn far() -> CronJobInput {
    CronJobInput { target_at: Some("2099-01-01T00:00:00.000Z".into()), ..once(0) }
}
fn overdue() -> CronJobInput {
    once(now_ms() - 1000)
}
fn prompt(text: &str) -> CronJobUpdate {
    CronJobUpdate { prompt: Some(text.into()), ..CronJobUpdate::default() }
}
fn at(target_ms: i64, text: &str) -> CronJobUpdate {
    CronJobUpdate { run_once: Some(true), target_at: Some(Some(iso(target_ms))), ..prompt(text) }
}

#[track_caller]
fn until(condition: impl Fn() -> bool) -> impl Future<Output = ()> {
    let place = std::panic::Location::caller();
    async move {
        for _ in 0..1000 {
            if condition() {
                return;
            }
            sleep(5).await;
        }
        panic!("nothing happened, waited at {place}");
    }
}

#[test]
fn validates_expressions() {
    assert!(validate_cron_expression("0 9 * * *", None).is_some_and(|next| next > now_ms()));
    for invalid in ["invalid", "99 99 * * *", "0 0 9 * * *", "", "* * * * 1:2", "2026-01-01T00:00:00"] {
        assert_eq!(validate_cron_expression(invalid, None), None, "{invalid}");
    }
    assert_eq!(validate_cron_expression("0 9 * * *", Some("Nowhere/City")), None);
    assert!(validate_cron_expression("  0 9\t* *  * ", Some("Asia/Shanghai")).is_some());
}

#[test]
fn computes_recurring_runs_in_the_persisted_timezone() {
    local(async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { timezone: Some("America/New_York".into()), ..daily() }).await;
        let now = time::parse("2026-04-29T12:59:59.000Z").unwrap();
        let (_, next) = runnable_pattern(&job.cron_expr, job.timezone.as_deref(), now).unwrap();
        assert_eq!(iso(next), "2026-04-29T13:00:00.000Z");
    });
}

#[test]
fn pauses_new_work_while_an_active_job_completes_without_abort_or_replay() {
    local(async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { timeout_mins: Some(0), ..daily() }).await;
        let scheduler = test.scheduler();
        let (started, release) = (Deferred::new(), Deferred::<()>::new());
        let seen: Rc<RefCell<Option<AbortSignal>>> = Rc::default();
        test.step({
            let (started, wait, seen) = (started.clone(), release.promise(), seen.clone());
            move |_, signal, _| async move {
                *seen.borrow_mut() = Some(signal);
                started.resolve(());
                wait.await?;
                Ok(None)
            }
        });
        scheduler.start().await.unwrap();
        let active = scheduler.run_job_now(&job.id);
        started.promise().await.unwrap();
        scheduler.pause_admission();
        assert_eq!((scheduler.count_scheduled(), scheduler.active_count()), (0, 1));
        assert!(!scheduler.run_job_now(&job.id).await.unwrap());
        scheduler.refresh().await.unwrap();
        assert_eq!((test.runs(), scheduler.count_scheduled()), (1, 0));
        release.resolve(());
        assert!(active.await.unwrap());
        assert_eq!(scheduler.active_count(), 0);
        assert!(!seen.borrow().as_ref().unwrap().is_aborted());
        let saved = test.job(&job.id).await;
        assert!(saved.enabled && saved.failure_count == 0 && saved.last_success_at.is_some());
        scheduler.resume_admission().await.unwrap();
        assert_eq!((scheduler.count_scheduled(), test.runs()), (1, 1));
        assert!(scheduler.run_job_now(&job.id).await.unwrap());
        assert_eq!(test.runs(), 2);
        scheduler.stop().await.unwrap();
    });
}

#[test]
fn holds_overdue_one_shot_jobs_during_a_pre_boot_pause_and_runs_them_once_after_resume() {
    local(async {
        let test = Fixture::new();
        let job = test.add(overdue()).await;
        let scheduler = test.scheduler();
        scheduler.pause_admission();
        scheduler.start().await.unwrap();
        scheduler.run_job_now(&job.id).await.unwrap();
        assert_eq!((test.runs(), scheduler.count_scheduled()), (0, 0));
        assert!(test.job(&job.id).await.enabled);
        scheduler.resume_admission().await.unwrap();
        until(|| test.runs() == 1 && scheduler.active_count() == 0).await;
        let saved = test.job(&job.id).await;
        assert!(!saved.enabled && saved.last_success_at.is_some());
        scheduler.resume_admission().await.unwrap();
        sleep(30).await;
        assert_eq!(test.runs(), 1);
        scheduler.stop().await.unwrap();
    });
}

#[test]
fn rechecks_admission_after_the_asynchronous_timeline_write() {
    local(async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { timeout_mins: Some(0), ..daily() }).await;
        let scheduler = test.scheduler();
        // Wakes this test only after the run has gone on to wait for the disk.
        let read = Deferred::new();
        *test.jobs.read.borrow_mut() = Some(read.clone());
        let pending = scheduler.run_job_now(&job.id);
        read.promise().await.unwrap();
        assert_eq!(scheduler.active_count(), 1);
        assert!(!test.timeline().contains("cron.triggered"));
        scheduler.pause_admission();
        assert!(!pending.await.unwrap());
        assert!(test.timeline().contains("cron.triggered"));
        assert_eq!((test.runs(), scheduler.active_count()), (0, 0));
        assert_eq!(test.job(&job.id).await.last_run_at, None);
        scheduler.resume_admission().await.unwrap();
        scheduler.run_job_now(&job.id).await.unwrap();
        assert_eq!(test.runs(), 1);
        scheduler.stop().await.unwrap();
    });
}

#[test]
fn schedules_enabled_jobs_and_follows_changes() {
    local(async {
        let test = Fixture::new();
        let a = test.add(daily()).await;
        let b = test.add(CronJobInput { cron_expr: "0 10 * * *".into(), ..daily() }).await;
        test.store.toggle_enabled(&a.id).await.unwrap();
        let scheduler = test.scheduler();
        scheduler.start().await.unwrap();
        assert_eq!(scheduler.count_scheduled(), 1);
        test.store.toggle_enabled(&a.id).await.unwrap();
        scheduler.refresh().await.unwrap();
        assert_eq!(scheduler.count_scheduled(), 2);
        test.store.toggle_enabled(&a.id).await.unwrap();
        test.store.remove(&b.id, None).await.unwrap();
        scheduler.refresh().await.unwrap();
        assert_eq!(scheduler.count_scheduled(), 0);

        scheduler.schedule_job(CronJobRecord { cron_expr: "* * * * *".into(), ..a.clone() });
        assert_eq!(scheduler.count_scheduled(), 1);
        scheduler.unschedule_job(&a.id);
        assert_eq!(scheduler.count_scheduled(), 0);

        scheduler.stop().await.unwrap();
        scheduler.schedule_job(a);
        assert_eq!(scheduler.count_scheduled(), 0);
        let error = scheduler.start().await.unwrap_err();
        assert_eq!(error.message(), "CronScheduler has already been stopped");
    });
}

#[test]
fn disables_and_does_not_silently_skip_jobs_with_invalid_expressions() {
    local(async {
        let test = Fixture::new();
        let job = test.add(daily()).await;
        let scheduler = test.scheduler();
        // An invalid expression (a 7-field cron the engine generated) on an enabled job.
        scheduler.schedule_job(CronJobRecord { cron_expr: "0 */15 14 1 6 * 2026".into(), ..job.clone() });
        assert_eq!(scheduler.count_scheduled(), 0);
        assert_eq!(*test.lines.borrow(), [format!("cron: disabling job {} with invalid expression \"0 */15 14 1 6 * 2026\"", job.id)]);
        for _ in 0..100 {
            if !test.job(&job.id).await.enabled {
                return;
            }
            sleep(10).await;
        }
        panic!("still enabled");
    });
}

#[test]
fn records_success_and_failure() {
    local(async {
        let test = Fixture::new();
        let job = test.add(daily()).await;
        let scheduler = test.scheduler();
        scheduler.run_job_now(&job.id).await.unwrap();
        let saved = test.job(&job.id).await;
        assert!(saved.last_success_at.is_some() && saved.last_error.is_none());

        let other = test.add(CronJobInput { user_id: 2, ..daily() }).await;
        test.step(|_, _, _| async { bail!("boom") });
        scheduler.run_job_now(&other.id).await.unwrap();
        let saved = test.job(&other.id).await;
        assert!(saved.last_success_at.is_none() && saved.last_error.as_deref() == Some("boom"));
        assert_eq!(*test.failures.borrow(), [(other.id.clone(), "boom".to_owned())]);
        assert!(test.logged(&format!("cron: job {} failed: boom", other.id)));

        let events: Vec<_> = parse_timeline_events(&test.timeline()).into_iter().map(|event| (event.kind, event.outcome)).collect();
        assert_eq!(
            events,
            [
                (TimelineEventType::CronTriggered, None),
                (TimelineEventType::CronCompleted, Some("success".to_owned())),
                (TimelineEventType::CronTriggered, None),
                (TimelineEventType::CronCompleted, Some("error".to_owned())),
            ]
        );
        // Disabled and unknown jobs do not run.
        test.change(&job.id, disabled()).await;
        assert!(!scheduler.run_job_now(&job.id).await.unwrap());
        assert!(!scheduler.run_job_now("00000000").await.unwrap());
        assert_eq!(test.runs(), 2);
        scheduler.stop().await.unwrap();
    });
}

#[test]
fn does_not_convert_a_successful_execution_into_a_failure_when_bookkeeping_fails() {
    local(async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { max_failures: Some(1), ..daily() }).await;
        test.jobs.record.borrow_mut().push_back(Fault::fail("disk full"));
        let scheduler = test.scheduler();
        scheduler.run_job_now(&job.id).await.unwrap();
        assert_eq!(test.runs(), 1);
        assert!(test.failures.borrow().is_empty());
        let saved = test.job(&job.id).await;
        assert!(saved.enabled && saved.failure_count == 0);
        assert!(test.logged("failed to record run for job"));
        let audit = test.root.read("audit.log.jsonl");
        assert!(audit.contains(r#""type":"cron.bookkeeping_failed""#) && audit.contains(r#""operation":"record_run","executionSucceeded":true"#), "{audit}");
    });
}

#[test]
fn runs_overdue_one_shot_jobs_immediately_and_disables_them() {
    local(async {
        let test = Fixture::new();
        let job = test.add(overdue()).await;
        let scheduler = test.scheduler();
        scheduler.start().await.unwrap();
        until(|| test.runs() == 1 && scheduler.active_count() == 0).await;
        let saved = test.job(&job.id).await;
        assert!(!saved.enabled && saved.last_run_at.is_some());
        assert_eq!(scheduler.count_scheduled(), 0);
        scheduler.stop().await.unwrap();
    });
}

#[test]
fn marks_stale_one_shot_jobs_missed_instead_of_firing_a_boot_storm() {
    local(async {
        let test = Fixture::new();
        let job = test.add(once(now_ms() - 2 * 60 * 60_000)).await;
        let scheduler = test.scheduler();
        scheduler.start().await.unwrap();
        until(|| !test.failures.borrow().is_empty()).await;
        let message = "missed scheduled run after downtime (120 minutes late)";
        assert_eq!(*test.failures.borrow(), [(job.id.clone(), message.to_owned())]);
        let saved = test.job(&job.id).await;
        assert!(!saved.enabled && saved.last_error.as_deref() == Some(message));
        assert_eq!(test.runs(), 0);
        let timeline = test.timeline();
        assert!(timeline.contains(r#""type":"cron.skipped""#) && timeline.contains(r#""reason":"missed_run_once""#), "{timeline}");
        scheduler.stop().await.unwrap();
    });
}

#[test]
fn disables_recurring_jobs_after_max_failures() {
    local(async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { max_failures: Some(2), ..daily() }).await;
        let scheduler = test.scheduler();
        for enabled in [true, false] {
            test.step(|_, _, _| async { bail!("boom") });
            scheduler.run_job_now(&job.id).await.unwrap();
            assert_eq!(test.job(&job.id).await.enabled, enabled);
        }
        assert_eq!(test.job(&job.id).await.failure_count, 2);
        let events = parse_timeline_events(&test.timeline());
        let last = events.last().unwrap();
        assert_eq!((last.kind, last.outcome.as_deref()), (TimelineEventType::CronDisabledAfterFailures, Some("disabled")));
        assert_eq!(last.detail.as_deref(), Some("cron job disabled after 2 consecutive failure(s)"));
        assert_eq!(
            json::stringify(last.metadata.as_ref().unwrap()),
            format!(r#"{{"cronJobId":"{}","failureCount":2,"maxFailures":2,"reason":"max_failures"}}"#, job.id)
        );
    });
}

#[test]
fn disables_unauthorized_jobs_immediately_without_notifying_the_chat() {
    local(async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { max_failures: Some(3), ..daily() }).await;
        test.step(|_, _, _| async { Err(cron_access_denied_error(Some("cron access denied: unauthorized"))) });
        test.scheduler().run_job_now(&job.id).await.unwrap();
        let saved = test.job(&job.id).await;
        assert!(!saved.enabled && saved.failure_count == 1);
        assert_eq!(saved.last_error.as_deref(), Some("cron access denied: unauthorized"));
        assert!(test.failures.borrow().is_empty());
        assert!(test.timeline().contains(r#""reason":"access_denied""#));
    });
}

#[test]
fn still_notifies_when_disabling_after_max_failures_cannot_be_persisted() {
    local(async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { max_failures: Some(1), ..daily() }).await;
        test.step(|_, _, _| async { bail!("boom") });
        test.jobs.update.borrow_mut().push_back(Fault::fail("disk full"));
        test.scheduler().run_job_now(&job.id).await.unwrap();
        assert_eq!(*test.failures.borrow(), [(job.id.clone(), "boom".to_owned())]);
        assert!(test.logged("failed to disable job"));
        assert!(test.timeline().contains("failed to disable cron job after max failures: disk full"));
    });
}

#[test]
fn a_failed_notification_is_logged() {
    local(async {
        let test = Fixture::new();
        let job = test.add(daily()).await;
        test.step(|_, _, _| async { bail!("boom") });
        let options = CronSchedulerOptions { on_job_failure: Some(Rc::new(|_, _| Box::pin(async { bail!("offline") }))), ..test.options() };
        CronScheduler::new(options).run_job_now(&job.id).await.unwrap();
        assert!(test.logged(&format!("cron: failed to notify job {} failure: offline", job.id)));
        assert!(test.timeline().contains(r#""type":"cron.failure_notification_failed""#));
    });
}

#[test]
fn a_timeout_of_zero_is_unlimited() {
    local(async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { timeout_mins: Some(0), ..daily() }).await;
        test.step(|_, _, _| async {
            sleep(50).await;
            Ok(None)
        });
        test.scheduler().run_job_now(&job.id).await.unwrap();
        assert!(test.job(&job.id).await.last_success_at.is_some());
    });
}

#[test]
fn aborts_the_executor_when_a_job_exceeds_its_time() {
    local(async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { timeout_mins: Some(1), ..daily() }).await;
        let reason: Rc<RefCell<Option<JsError>>> = Rc::default();
        test.step({
            let reason = reason.clone();
            move |_, signal, _| async move {
                *reason.borrow_mut() = Some(signal.cancelled().await);
                bail!("aborted by test")
            }
        });
        let scheduler = test.scheduler();
        scheduler.run_job_now(&job.id).await.unwrap();
        assert_eq!(test.job(&job.id).await.last_error.as_deref(), Some("cron job timed out after 1 minute(s)"));
        until(|| scheduler.active_count() == 0).await;
        assert_eq!(reason.borrow().as_ref().unwrap().message(), "cron job timed out after 1 minute(s)");
    });
}

#[test]
fn a_job_that_ignores_its_timeout_keeps_its_slot_until_it_returns() {
    local(async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { timeout_mins: Some(1), ..daily() }).await;
        let (_, finish) = test.step_until(Ok(None));
        let scheduler = test.scheduler();
        scheduler.run_job_now(&job.id).await.unwrap();
        assert!(test.job(&job.id).await.last_error.unwrap().contains("timed out"));
        assert_eq!(scheduler.active_count(), 1);
        assert!(!scheduler.run_job_now(&job.id).await.unwrap());
        assert_eq!(test.runs(), 1);
        finish.resolve(());
        until(|| scheduler.active_count() == 0).await;
    });
}

#[test]
fn skips_a_fire_while_the_same_job_is_in_flight() {
    local(async {
        let test = Fixture::new();
        let job = test.add(daily()).await;
        let (started, finish) = test.step_until(Ok(None));
        let scheduler = test.scheduler();
        let first = scheduler.run_job_now(&job.id);
        started.promise().await.unwrap();
        assert!(!scheduler.run_job_now(&job.id).await.unwrap());
        finish.resolve(());
        first.await.unwrap();
        assert_eq!(test.runs(), 1);
        let timeline = test.timeline();
        assert!(timeline.contains(r#""type":"cron.skipped""#) && timeline.contains(r#""reason":"already_running""#));
    });
}

#[test]
fn starts_the_timeout_after_queue_admission() {
    local(async {
        let test = Fixture::new();
        test.manages_admission.set(true);
        let job = test.add(CronJobInput { timeout_mins: Some(1), max_failures: Some(1), ..daily() }).await;
        let (queued, admit) = (Deferred::new(), Deferred::<()>::new());
        test.step({
            let (queued, wait) = (queued.clone(), admit.promise());
            move |_, signal, lifecycle| async move {
                let start = (lifecycle.defer_timeout_until_started)();
                queued.resolve(());
                wait.await?;
                signal.throw_if_aborted()?;
                start().await?;
                assert!(start().same(&start()));
                Ok(None)
            }
        });
        let run = test.scheduler().run_job_now(&job.id);
        queued.promise().await.unwrap();
        sleep(50).await;
        let saved = test.job(&job.id).await;
        assert!(saved.enabled && saved.failure_count == 0);
        admit.resolve(());
        run.await.unwrap();
        let saved = test.job(&job.id).await;
        assert!(saved.enabled && saved.failure_count == 0 && saved.last_success_at.is_some());
    });
}

#[test]
fn does_not_count_a_shutdown_as_a_task_failure() {
    local(async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { timeout_mins: Some(0), max_failures: Some(1), ..daily() }).await;
        let started = Deferred::new();
        test.step({
            let started = started.clone();
            move |_, signal, _| async move {
                started.resolve(());
                Err(signal.cancelled().await)
            }
        });
        let scheduler = test.scheduler();
        let run = scheduler.run_job_now(&job.id);
        started.promise().await.unwrap();
        scheduler.stop().await.unwrap();
        run.await.unwrap();
        let saved = test.job(&job.id).await;
        assert!(saved.enabled && saved.failure_count == 0 && saved.last_run_at.is_none());
        assert!(test.timeline().contains(r#""reason":"scheduler_stopped","started":true"#));
        assert!(test.failures.borrow().is_empty());
    });
}

#[test]
fn stopping_waits_for_running_jobs_but_not_forever() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { timeout_mins: Some(0), ..daily() }).await;
        let (started, _finish) = test.step_until(Ok(None));
        let scheduler = test.scheduler();
        scheduler.run_job_now(&job.id);
        started.promise().await.unwrap();
        let begin = Instant::now();
        scheduler.stop().await.unwrap();
        assert_eq!(begin.elapsed(), SHUTDOWN_DRAIN_TIMEOUT);
    });
}

#[test]
fn a_delayed_refresh_cannot_restore_an_older_schedule() {
    for start in [true, false] {
        local(async {
            let test = Fixture::new();
            let job = test.add(daily()).await;
            let release = Deferred::new();
            test.jobs.list.borrow_mut().push_back(Fault::hold(&Deferred::new(), &release.promise(), Some(Ok(vec![job.clone()]))));
            let scheduler = test.scheduler();
            let first = if start { scheduler.start() } else { scheduler.refresh() };
            // The start looks for interrupted runs before it lists the jobs.
            until(|| test.jobs.list.borrow().is_empty()).await;
            test.change(&job.id, disabled()).await;
            scheduler.refresh().await.unwrap();
            release.resolve(());
            first.await.unwrap();
            assert_eq!(scheduler.count_scheduled(), 0);
            assert!(!test.job(&job.id).await.enabled);
        });
    }
}

#[test]
fn an_old_one_shot_result_cannot_disable_a_rescheduled_task() {
    for failed in [false, true] {
        local(async {
            let test = Fixture::new();
            let job = test.add(once(now_ms() + 60_000)).await;
            let (started, finish) = test.step_until(if failed { Err("old failure".into()) } else { Ok(None) });
            let scheduler = test.scheduler();
            let execution = scheduler.run_job_now(&job.id);
            started.promise().await.unwrap();
            let next = now_ms() + 120_000;
            test.change(&job.id, at(next, "new")).await;
            scheduler.refresh().await.unwrap();
            finish.resolve(());
            execution.await.unwrap();
            let saved = test.job(&job.id).await;
            assert!(saved.enabled && saved.target_at == Some(iso(next)) && saved.prompt == "new" && saved.failure_count == 0);
            assert_eq!(saved.run_history.len(), 1);
            assert_eq!(scheduler.count_scheduled(), 1);
            scheduler.stop().await.unwrap();
        });
    }
}

#[test]
fn an_old_recurring_failure_cannot_disable_a_corrected_task() {
    local(async {
        let test = Fixture::new();
        let job = test.add(CronJobInput { max_failures: Some(1), ..daily() }).await;
        let (started, finish) = test.step_until(Err("old failure".into()));
        let scheduler = test.scheduler();
        let execution = scheduler.run_job_now(&job.id);
        started.promise().await.unwrap();
        test.change(&job.id, CronJobUpdate { cron_expr: Some("0 10 * * *".into()), ..prompt("corrected") }).await;
        scheduler.refresh().await.unwrap();
        finish.resolve(());
        execution.await.unwrap();
        let saved = test.job(&job.id).await;
        assert!(saved.enabled && saved.prompt == "corrected" && saved.failure_count == 0);
        assert_eq!(scheduler.count_scheduled(), 1);
        scheduler.stop().await.unwrap();
    });
}

#[test]
fn a_task_remains_active_until_its_result_has_been_persisted() {
    local(async {
        let test = Fixture::new();
        let job = test.add(daily()).await;
        let (saving, saved) = (Deferred::new(), Deferred::new());
        test.jobs.record.borrow_mut().push_back(Fault::hold(&saving, &saved.promise(), None));
        let scheduler = test.scheduler();
        let first = scheduler.run_job_now(&job.id);
        saving.promise().await.unwrap();
        assert!(!scheduler.run_job_now(&job.id).await.unwrap());
        assert_eq!(test.runs(), 1);
        saved.resolve(());
        first.await.unwrap();
        assert!(scheduler.run_job_now(&job.id).await.unwrap());
        assert_eq!(test.runs(), 2);
    });
}

#[test]
fn a_revised_one_shot_due_during_the_previous_run_runs_after_release() {
    for converted in [false, true] {
        local(async {
            let test = Fixture::new();
            let job = test.add(if converted { daily() } else { once(now_ms() + 60_000) }).await;
            let (started, finish) = test.step_until(Ok(None));
            let scheduler = test.scheduler();
            let first = scheduler.run_job_now(&job.id);
            started.promise().await.unwrap();
            test.change(&job.id, at(now_ms() + 50, "revised")).await;
            scheduler.refresh().await.unwrap();
            sleep(150).await;
            assert_eq!(test.runs(), 1);
            finish.resolve(());
            first.await.unwrap();
            until(|| test.runs() == 2 && scheduler.active_count() == 0).await;
            assert_eq!(test.ran.borrow()[1].prompt, "revised");
            scheduler.refresh().await.unwrap();
            assert_eq!(test.runs(), 2);
            scheduler.stop().await.unwrap();
        });
    }
}

#[test]
fn a_deferred_one_shot_respects_a_later_change() {
    for change in ["pause", "disable", "remove"] {
        local(async {
            let test = Fixture::new();
            let job = test.add(daily()).await;
            let (started, finish) = test.step_until(Ok(None));
            let scheduler = test.scheduler();
            let first = scheduler.run_job_now(&job.id);
            started.promise().await.unwrap();
            test.change(&job.id, at(now_ms() + 30, "revised")).await;
            scheduler.refresh().await.unwrap();
            sleep(100).await;
            match change {
                "pause" => scheduler.pause_admission(),
                "remove" => assert!(test.store.remove(&job.id, None).await.unwrap()),
                _ => test.change(&job.id, disabled()).await,
            }
            finish.resolve(());
            first.await.unwrap();
            sleep(100).await;
            assert_eq!(test.runs(), 1, "{change}");
            if change == "pause" {
                scheduler.resume_admission().await.unwrap();
                until(|| test.runs() == 2).await;
            }
            scheduler.stop().await.unwrap();
        });
    }
}

#[test]
fn persists_and_disables_a_manual_one_shot_before_the_executor_can_have_an_effect() {
    local(async {
        let test = Fixture::new();
        let job = test.add(far()).await;
        let admitted: Rc<RefCell<Option<CronJobRecord>>> = Rc::default();
        test.step({
            let (admitted, fresh) = (admitted.clone(), CronStore::new(test.root.path(), None));
            move |job, _, _| async move {
                *admitted.borrow_mut() = fresh.get(&job.id).await?;
                Ok(None)
            }
        });
        let scheduler = test.scheduler();
        scheduler.run_job_now(&job.id).await.unwrap();
        let admitted = admitted.borrow_mut().take().unwrap();
        let claim = admitted.run_once_execution.unwrap();
        assert!(!admitted.enabled);
        assert_eq!((claim.status, claim.trigger, claim.pid), (RunOnceStatus::Started, RunOnceTrigger::Manual, i64::from(std::process::id())));
        let saved = test.job(&job.id).await;
        assert!(!saved.enabled && saved.failure_count == 0 && saved.run_once_execution.is_none());
        // The time of the claim is the time of the run.
        assert_eq!((saved.last_success_at, saved.last_run_at), (Some(claim.started_at.clone()), Some(claim.started_at)));
        assert!(!scheduler.run_job_now(&job.id).await.unwrap());
        assert_eq!(test.runs(), 1);
    });
}

#[test]
fn only_one_scheduler_admits_a_job_and_none_recovers_the_claim_of_a_live_owner() {
    local(async {
        let test = Fixture::new();
        let job = test.add(far()).await;
        let (started, finish) = test.step_until(Ok(None));
        let first = test.scheduler();
        let second = CronScheduler::new(CronSchedulerOptions { store: Rc::new(CronStore::new(test.root.path(), None)), ..test.options() });
        let running = [first.run_job_now(&job.id), second.run_job_now(&job.id)];
        started.promise().await.unwrap();
        until(|| test.timeline().contains("schedule_conflict")).await;
        second.start().await.unwrap();
        let saved = test.job(&job.id).await;
        assert!(!saved.enabled && saved.failure_count == 0);
        assert_eq!(saved.run_once_execution.unwrap().status, RunOnceStatus::Started);
        assert_eq!(second.count_scheduled(), 0);
        finish.resolve(());
        for run in running {
            run.await.unwrap();
        }
        assert_eq!(test.runs(), 1);
        first.stop().await.unwrap();
        second.stop().await.unwrap();
    });
}

#[test]
fn recovers_the_claim_of_a_dead_owner_as_unconfirmed_without_a_retry() {
    local(async {
        let test = Fixture::new();
        let job = test.add(overdue()).await;
        test.store.claim_run_once(&job.id, &job.updated_at, RunOnceTrigger::Scheduled, None).await.unwrap();
        // A crash: no terminal bookkeeping and an owner that does not exist.
        let file = resolve_cron_store_path(test.root.path());
        let mut saved = json::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        saved["jobs"][0]["runOnceExecution"]["pid"] = 2_147_483_647_i64.into();
        std::fs::write(&file, json::stringify(&saved)).unwrap();
        let scheduler = test.scheduler();
        scheduler.start().await.unwrap();
        scheduler.refresh().await.unwrap();
        scheduler.run_job_now(&job.id).await.unwrap();
        assert_eq!(test.runs(), 0);
        let recovered = test.job(&job.id).await;
        let claim = recovered.run_once_execution.unwrap();
        assert!(!recovered.enabled && recovered.failure_count == 0 && recovered.last_error.unwrap().contains("结果未确认"));
        assert_eq!((claim.status, claim.trigger), (RunOnceStatus::Unknown, RunOnceTrigger::Scheduled));
        assert_eq!(recovered.run_history.len(), 1);
        let events = parse_timeline_events(&test.timeline());
        assert_eq!(
            json::stringify(events[0].metadata.as_ref().unwrap()),
            format!(r#"{{"cronJobId":"{}","reason":"execution_unconfirmed","claimId":"{}"}}"#, job.id, claim.id)
        );
        // Explicit re-enable is the existing user's consent to retry. An ordinary
        // refresh/run does not silently rearm a disabled one-shot.
        test.change(&job.id, CronJobUpdate { enabled: Some(true), ..CronJobUpdate::default() }).await;
        scheduler.run_job_now(&job.id).await.unwrap();
        assert_eq!(test.runs(), 1);
        assert!(test.job(&job.id).await.run_once_execution.is_none());
    });
}

/// The queue of `buildCoreCronExecutor` is an own test of its area; here the
/// executor waits for its turn itself.
#[test]
fn keeps_queued_one_shots_unclaimed_until_admission() {
    for cancel in [false, true] {
        local(async {
            let test = Fixture::new();
            test.manages_admission.set(true);
            let job = test.add(far()).await;
            let (queued, unblock) = (Deferred::new(), Deferred::<()>::new());
            let effect = Rc::new(Cell::new(false));
            test.step({
                let (queued, wait, store, effect) = (queued.clone(), unblock.promise(), test.store.clone(), effect.clone());
                move |job, signal, lifecycle| async move {
                    let start = (lifecycle.defer_timeout_until_started)();
                    queued.resolve(());
                    wait.await?;
                    signal.throw_if_aborted()?;
                    start().await?;
                    let saved = store.get(&job.id).await?.unwrap();
                    assert!(!saved.enabled && saved.run_once_execution.is_some());
                    effect.set(true);
                    Ok(None)
                }
            });
            let scheduler = test.scheduler();
            let running = scheduler.run_job_now(&job.id);
            queued.promise().await.unwrap();
            let saved = test.job(&job.id).await;
            assert!(saved.enabled && saved.failure_count == 0 && saved.run_once_execution.is_none());
            let stopping = cancel.then(|| scheduler.stop());
            unblock.resolve(());
            running.await.unwrap();
            if let Some(stopping) = stopping {
                stopping.await.unwrap();
            }
            assert_eq!(effect.get(), !cancel);
            let saved = test.job(&job.id).await;
            assert_eq!((saved.enabled, saved.run_once_execution), (cancel, None));
        });
    }
}

#[test]
fn releases_a_claim_when_cancelled_during_its_durable_write() {
    local(async {
        let test = Fixture::new();
        let job = test.add(far()).await;
        let (written, release) = (Deferred::new(), Deferred::new());
        test.jobs.claim.borrow_mut().push_back(Fault { work_first: true, ..Fault::hold(&written, &release.promise(), None) });
        let scheduler = test.scheduler();
        let running = scheduler.run_job_now(&job.id);
        written.promise().await.unwrap();
        assert!(!test.job(&job.id).await.enabled);
        let stopped = scheduler.stop();
        release.resolve(());
        running.await.unwrap();
        stopped.await.unwrap();
        assert_eq!(test.runs(), 0);
        let saved = test.job(&job.id).await;
        assert!(saved.enabled && saved.failure_count == 0 && saved.run_once_execution.is_none());
    });
}

#[test]
fn does_not_execute_or_consume_a_one_shot_whose_claim_cannot_be_written() {
    local(async {
        let test = Fixture::new();
        let job = test.add(far()).await;
        test.jobs.claim.borrow_mut().push_back(Fault::fail("disk unavailable"));
        test.scheduler().run_job_now(&job.id).await.unwrap();
        assert_eq!(test.runs(), 0);
        assert!(test.job(&job.id).await.enabled);
    });
}

#[test]
fn waits_for_an_explicit_retry_after_a_failed_claim() {
    for record_failure in [false, true] {
        local(async {
            let test = Fixture::new();
            test.manages_admission.set(true);
            let job = test.add(overdue()).await;
            test.jobs.broken.set(Some("disk unavailable"));
            test.jobs.broken_records.set(record_failure.then_some("still unavailable"));
            let effects = Rc::new(Cell::new(0));
            let admitted = |effects: &Rc<Cell<usize>>| {
                let effects = effects.clone();
                move |_: CronJobRecord, _: AbortSignal, lifecycle: CronExecutionLifecycle| async move {
                    (lifecycle.defer_timeout_until_started)()().await?;
                    effects.set(effects.get() + 1);
                    Ok(None)
                }
            };
            test.step(admitted(&effects));
            let scheduler = test.scheduler();
            scheduler.start().await.unwrap();
            until(|| test.failures.borrow().len() == 1 && scheduler.active_count() == 0).await;
            let saved = test.job(&job.id).await;
            assert!(saved.enabled && saved.run_once_execution.is_none());
            assert_eq!(saved.failure_count, i64::from(!record_failure));
            assert_eq!(test.failures.borrow()[0].1, "未执行，等待重试：disk unavailable");
            for _ in 0..3 {
                scheduler.refresh().await.unwrap();
                scheduler.pause_admission();
                scheduler.resume_admission().await.unwrap();
                assert_eq!(scheduler.count_scheduled(), 0);
                sleep(20).await;
            }
            assert_eq!((test.jobs.claims.get(), effects.get(), test.failures.borrow().len()), (1, 0, 1));
            test.jobs.broken.set(None);
            test.jobs.broken_records.set(None);
            test.step(admitted(&effects));
            scheduler.run_job_now(&job.id).await.unwrap();
            assert_eq!(effects.get(), 1);
            let saved = test.job(&job.id).await;
            assert!(!saved.enabled && saved.failure_count == 0 && saved.last_success_at.is_some());
        });
    }
}

#[test]
fn a_failed_claim_retries_after_an_explicit_change() {
    for retry in ["edit", "enable", "restart"] {
        local(async {
            let test = Fixture::new();
            let job = test.add(overdue()).await;
            test.jobs.claim.borrow_mut().push_back(Fault::fail("disk unavailable"));
            let mut scheduler = test.scheduler();
            scheduler.start().await.unwrap();
            until(|| test.failures.borrow().len() == 1 && scheduler.active_count() == 0).await;
            scheduler.refresh().await.unwrap();
            assert_eq!(scheduler.count_scheduled(), 0);
            if retry == "restart" {
                scheduler.stop().await.unwrap();
                scheduler = test.scheduler();
                scheduler.start().await.unwrap();
            } else {
                let enable = CronJobUpdate { enabled: Some(true), ..CronJobUpdate::default() };
                test.change(&job.id, if retry == "enable" { enable } else { prompt("explicitly revised task") }).await;
                scheduler.refresh().await.unwrap();
            }
            until(|| test.runs() == 1 && scheduler.active_count() == 0).await;
            assert_eq!((test.jobs.claims.get(), test.failures.borrow().len()), (2, 1), "{retry}");
            let saved = test.job(&job.id).await;
            assert!(!saved.enabled && saved.failure_count == 0 && saved.last_success_at.is_some());
            scheduler.stop().await.unwrap();
        });
    }
}

#[test]
fn keeps_the_retry_fence_when_an_older_snapshot_finishes_late() {
    for missing in [false, true] {
        local(async {
            let test = Fixture::new();
            let job = test.add(overdue()).await;
            let (entered, release) = (Deferred::new(), Deferred::new());
            let snapshot = if missing { Vec::new() } else { vec![job.clone()] };
            test.jobs.list.borrow_mut().push_back(Fault::hold(&entered, &release.promise(), Some(Ok(snapshot))));
            test.jobs.broken.set(Some("disk unavailable"));
            let scheduler = test.scheduler();
            let refresh = scheduler.refresh();
            entered.promise().await.unwrap();
            scheduler.run_job_now(&job.id).await.unwrap();
            release.resolve(());
            refresh.await.unwrap();
            scheduler.refresh().await.unwrap();
            assert_eq!(scheduler.count_scheduled(), 0);
            sleep(20).await;
            assert_eq!((test.jobs.claims.get(), test.runs(), test.failures.borrow().len()), (1, 0, 1));
        });
    }
}

#[test]
fn does_not_fence_a_concurrent_revision_when_the_old_claim_fails() {
    local(async {
        let test = Fixture::new();
        let job = test.add(far()).await;
        let (entered, release) = (Deferred::new(), Deferred::new());
        test.jobs.claim.borrow_mut().push_back(Fault::hold(&entered, &release.promise(), Some(Err("old claim failed".into()))));
        let scheduler = test.scheduler();
        let running = scheduler.run_job_now(&job.id);
        entered.promise().await.unwrap();
        test.change(&job.id, at(now_ms() - 1000, "new plan")).await;
        release.resolve(());
        running.await.unwrap();
        let saved = test.job(&job.id).await;
        assert!(saved.enabled && saved.failure_count == 0 && saved.prompt == "new plan");
        scheduler.refresh().await.unwrap();
        until(|| test.runs() == 1 && scheduler.active_count() == 0).await;
        assert_eq!((test.jobs.claims.get(), test.failures.borrow().len()), (2, 1));
    });
}

#[test]
fn settles_a_preparation_failure_once_instead_of_retrying() {
    local(async {
        let test = Fixture::new();
        test.manages_admission.set(true);
        let job = test.add(overdue()).await;
        let message = "Gateway channel is unavailable for this scheduled job";
        test.step(move |_, _, _| async move { bail!("{message}") });
        let mut scheduler = test.scheduler();
        scheduler.start().await.unwrap();
        until(|| test.failures.borrow().len() == 1).await;
        let saved = test.job(&job.id).await;
        assert!(!saved.enabled && saved.failure_count == 1 && saved.run_once_execution.is_none());
        assert_eq!(saved.last_error.as_deref(), Some(message));
        for _ in 0..3 {
            scheduler.refresh().await.unwrap();
            scheduler.run_job_now(&job.id).await.unwrap();
        }
        scheduler.stop().await.unwrap();
        scheduler = CronScheduler::new(CronSchedulerOptions { store: Rc::new(CronStore::new(test.root.path(), None)), ..test.options() });
        scheduler.start().await.unwrap();
        scheduler.run_job_now(&job.id).await.unwrap();
        assert_eq!((test.runs(), test.failures.borrow().len()), (1, 1));
        assert_eq!(test.job(&job.id).await.run_history.len(), 1);
        test.change(&job.id, CronJobUpdate { enabled: Some(true), target_at: Some(far().target_at), ..CronJobUpdate::default() }).await;
        test.step(|_, _, lifecycle| async move {
            (lifecycle.defer_timeout_until_started)()().await?;
            Ok(None)
        });
        scheduler.run_job_now(&job.id).await.unwrap();
        assert_eq!(test.runs(), 2);
        let saved = test.job(&job.id).await;
        assert!(!saved.enabled && saved.failure_count == 0 && saved.last_success_at.is_some());
    });
}

#[test]
fn does_not_disable_a_rescheduled_one_shot_when_its_old_preparation_fails() {
    local(async {
        let test = Fixture::new();
        test.manages_admission.set(true);
        let job = test.add(far()).await;
        let (entered, finish) = test.step_until(Err("preparation failed".into()));
        let run = test.scheduler().run_job_now(&job.id);
        entered.promise().await.unwrap();
        let next = time::parse("2099-02-01T00:00:00.000Z").unwrap();
        test.change(&job.id, at(next, "explicitly rescheduled")).await;
        finish.resolve(());
        run.await.unwrap();
        let saved = test.job(&job.id).await;
        assert!(saved.enabled && saved.failure_count == 0 && saved.prompt == "explicitly rescheduled" && saved.target_at == Some(iso(next)));
    });
}

#[test]
fn an_executor_that_returns_without_admission_never_counts_as_success() {
    local(async {
        let test = Fixture::new();
        test.manages_admission.set(true);
        let job = test.add(far()).await;
        let scheduler = test.scheduler();
        scheduler.run_job_now(&job.id).await.unwrap();
        let saved = test.job(&job.id).await;
        assert!(!saved.enabled && saved.failure_count == 1 && saved.last_success_at.is_none() && saved.run_once_execution.is_none());
        assert_eq!(saved.last_error.as_deref(), Some("cron job was not executed: executor returned without queue admission"));
        scheduler.refresh().await.unwrap();
        scheduler.run_job_now(&job.id).await.unwrap();
        assert_eq!((test.runs(), test.failures.borrow().len()), (1, 1));
    });
}

#[test]
fn records_an_interrupted_admitted_one_shot_as_unconfirmed() {
    local(async {
        let test = Fixture::new();
        let job = test.add(far()).await;
        let started = Deferred::new();
        test.step({
            let started = started.clone();
            move |_, signal, _| async move {
                started.resolve(());
                Err(signal.cancelled().await)
            }
        });
        let scheduler = test.scheduler();
        let running = scheduler.run_job_now(&job.id);
        started.promise().await.unwrap();
        scheduler.stop().await.unwrap();
        running.await.unwrap();
        let saved = test.job(&job.id).await;
        assert!(!saved.enabled && saved.failure_count == 0 && saved.last_error.unwrap().contains("结果未确认"));
        assert_eq!(saved.run_once_execution.unwrap().status, RunOnceStatus::Unknown);
    });
}

#[test]
fn completed_events_say_whether_the_bot_ran() {
    use CronExecutionOutcome::*;
    let notify = || CronJobInput { delivery_mode: Some(CronDeliveryMode::Notify), channel: Some(CronChannel::Lark), ..once(now_ms() + 60_000) };
    let agent = || CronJobInput { delivery_mode: Some(CronDeliveryMode::Agent), channel: Some(CronChannel::Lark), ..daily() };
    let cases = [
        (notify(), None, "success", "reminder sent (Bot did not run)", r#""deliveryMode":"notify""#),
        (CronJobInput { mute: Some(true), ..notify() }, None, "success", "reminder muted (Bot did not run)", r#""deliveryMode":"notify","mute":true"#),
        (agent(), None, "success", "Bot turn completed", r#""deliveryMode":"agent""#),
        (agent(), Some(BudgetExhausted), "blocked", "budget exhausted (Bot did not run)", r#""deliveryMode":"agent","reason":"budget_exhausted""#),
        (agent(), Some(ReminderSent), "success", "reminder sent (Bot did not run)", r#""deliveryMode":"agent""#),
        (notify(), Some(Completed), "success", "Bot turn completed", r#""deliveryMode":"notify""#),
    ];
    for (input, outcome, result, detail, fields) in cases {
        local(async {
            let test = Fixture::new();
            let job = test.add(input).await;
            test.step(move |_, _, _| async move { Ok(outcome) });
            test.scheduler().run_job_now(&job.id).await.unwrap();
            let events = parse_timeline_events(&test.timeline());
            let completed = events.last().unwrap();
            assert_eq!(
                (completed.kind, completed.outcome.as_deref(), completed.detail.as_deref()),
                (TimelineEventType::CronCompleted, Some(result), Some(detail))
            );
            assert_eq!(completed.channel, Some(TimelineChannel::Gateway));
            assert_eq!(json::stringify(completed.metadata.as_ref().unwrap()), format!(r#"{{"cronJobId":"{}",{fields}}}"#, job.id));
            let saved = test.job(&job.id).await;
            assert_eq!(saved.failure_count, 0);
            assert_eq!(saved.run_history.len(), 1);
            assert_eq!(saved.run_history[0].success, result == "success");
            assert_eq!(saved.last_success_at.is_some(), result == "success");
            assert_eq!(saved.run_history[0].error.as_deref(), (result == "blocked").then_some("budget_exhausted"));
        });
    }
}

thread_local!(static CLOCK: RefCell<Option<(i64, Instant)>> = const { RefCell::new(None) });

/// A clock that goes with the paused timers and can be set.
fn test_clock() -> i64 {
    CLOCK.with_borrow(|clock| clock.map_or_else(now_ms, |(base, start)| base + start.elapsed().as_millis() as i64))
}
fn set_clock(now: i64) {
    CLOCK.set(Some((now, Instant::now())));
}
fn paused<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

#[test]
fn recurring_jobs_fire_like_croner() {
    let vectors = json::parse(include_str!("../../../vectors/rtparts-cron.json")).unwrap();
    let cases = vectors["timers"].as_array().unwrap();
    assert!(cases.len() >= 200);
    for case in cases {
        paused(async {
            set_clock(case["start"].as_i64().unwrap());
            let fired: Rc<RefCell<Vec<i64>>> = Rc::default();
            let timezone = case["timezone"].as_str().map(str::to_owned);
            let (pattern, _) = runnable_pattern(case["expr"].as_str().unwrap(), timezone.as_deref(), test_clock()).unwrap();
            let record = {
                let fired = fired.clone();
                move || fired.borrow_mut().push(test_clock())
            };
            let _job = RunningJob::start(fire_on_schedule(pattern, timezone, test_clock, test_clock(), Instant::now(), record));
            for step in case["steps"].as_array().unwrap() {
                let ms = step[1].as_i64().unwrap();
                tb_js::next_turn().await;
                match step[0].as_str().unwrap() {
                    "tick" => sleep(ms as u64).await,
                    // The computer sleeps: every timer that became due fires at the end.
                    "jump" => tokio::time::advance(Duration::from_millis(ms as u64)).await,
                    _ => set_clock(test_clock() + ms),
                }
                for _ in 0..5 {
                    tb_js::next_turn().await;
                }
            }
            let expected: Vec<i64> = case["fired"].as_array().unwrap().iter().map(|at| at.as_i64().unwrap()).collect();
            assert_eq!(*fired.borrow(), expected, "{}", json::stringify(case));
        });
    }
}

#[test]
fn a_reminder_that_the_computer_slept_through_comes_after_at_most_half_a_minute() {
    paused(async {
        let test = Fixture::new();
        let now = now_ms();
        set_clock(now);
        test.add(once(now + 8 * 60 * 60_000)).await;
        let scheduler = CronScheduler::with_clock(test.options(), test_clock);
        scheduler.start().await.unwrap();
        sleep(60_000).await;
        // Timers stand still while the clock goes on.
        set_clock(now + 8 * 60 * 60_000 + 5_000);
        sleep(30_000).await;
        until(|| test.runs() == 1).await;
        scheduler.stop().await.unwrap();
    });
}

#[test]
fn a_reminder_beyond_the_longest_timer_comes_in_time() {
    paused(async {
        let test = Fixture::new();
        let now = now_ms();
        set_clock(now);
        let target = now + 40 * 24 * 60 * 60_000;
        test.add(once(target)).await;
        let scheduler = CronScheduler::with_clock(test.options(), test_clock);
        scheduler.start().await.unwrap();
        // The longest timer ends and the job is scheduled anew.
        for day in [25, 39] {
            set_clock(now + day * 24 * 60 * 60_000);
            sleep(60_000).await;
            assert_eq!((test.runs(), scheduler.count_scheduled()), (0, 1));
        }
        set_clock(target - 45_000);
        sleep(44_000).await;
        assert_eq!(test.runs(), 0);
        sleep(1_000).await;
        until(|| test.runs() == 1).await;
        scheduler.stop().await.unwrap();
    });
}

#[test]
fn a_recurring_job_fires_through_the_scheduler() {
    paused(async {
        let test = Fixture::new();
        set_clock(time::parse("2026-12-24T23:58:30.000Z").unwrap());
        let job = test.add(CronJobInput { cron_expr: "* * * * *".into(), timezone: Some("UTC".into()), ..daily() }).await;
        let scheduler = CronScheduler::with_clock(test.options(), test_clock);
        scheduler.start().await.unwrap();
        for runs in 1..=3 {
            sleep(60_000).await;
            until(|| test.runs() == runs && scheduler.active_count() == 0).await;
        }
        scheduler.unschedule_job(&job.id);
        sleep(300_000).await;
        assert_eq!(test.runs(), 3);
        scheduler.stop().await.unwrap();
    });
}

#[test]
fn old_fire_during_refresh_does_not_claim_a_rescheduled_one_shot() {
    local(async {
        let test = Fixture::new();
        let job = test.add(once(now_ms() + 1200)).await;
        let scheduler = test.scheduler();
        scheduler.start().await.unwrap();
        test.change(&job.id, at(now_ms() + 3000, "after")).await;
        let (entered, release, read) = (Deferred::new(), Deferred::new(), Deferred::new());
        test.jobs.list.borrow_mut().push_back(Fault::hold(&entered, &release.promise(), None));
        test.jobs.read.replace(Some(read.clone()));
        let refresh = scheduler.refresh();
        entered.promise().await.unwrap();
        read.promise().await.unwrap();
        until(|| scheduler.active_count() == 0).await;
        assert_eq!((test.runs(), test.jobs.claims.get()), (0, 0));
        let saved = test.job(&job.id).await;
        assert!(saved.enabled && saved.run_history.is_empty());
        release.resolve(());
        refresh.await.unwrap();
        until(|| test.runs() == 1 && scheduler.active_count() == 0).await;
        assert_eq!(test.ran.borrow()[0].prompt, "after");
        let saved = test.job(&job.id).await;
        assert!(!saved.enabled && saved.run_history.len() == 1 && saved.run_history[0].success);
        scheduler.stop().await.unwrap();
        let restarted = test.scheduler();
        restarted.start().await.unwrap();
        assert_eq!((restarted.count_scheduled(), test.runs()), (0, 1));
        restarted.stop().await.unwrap();
    });
}

#[test]
fn a_saved_recurring_edit_and_disable_win_against_the_old_timer() {
    paused(async {
        let test = Fixture::new();
        set_clock(time::parse("2026-04-29T12:59:59.000Z").unwrap());
        let job = test.add(CronJobInput { cron_expr: "* * * * *".into(), timezone: Some("UTC".into()), ..daily() }).await;
        let scheduler = CronScheduler::with_clock(test.options(), test_clock);
        scheduler.start().await.unwrap();
        test.change(&job.id, CronJobUpdate { cron_expr: Some("1,2,3 * * * *".into()), ..prompt("after") }).await;
        let read = Deferred::new();
        test.jobs.read.replace(Some(read.clone()));
        sleep(1000).await;
        read.promise().await.unwrap();
        until(|| scheduler.active_count() == 0).await;
        assert_eq!(test.runs(), 0);
        assert!(test.job(&job.id).await.run_history.is_empty());
        scheduler.refresh().await.unwrap();
        for runs in 1..=2 {
            sleep(60_000).await;
            until(|| test.runs() == runs && scheduler.active_count() == 0).await;
            assert_eq!(test.ran.borrow()[runs - 1].prompt, "after");
        }
        test.change(&job.id, disabled()).await;
        let read = Deferred::new();
        test.jobs.read.replace(Some(read.clone()));
        sleep(60_000).await;
        read.promise().await.unwrap();
        until(|| scheduler.active_count() == 0).await;
        assert_eq!(test.runs(), 2);
        scheduler.stop().await.unwrap();
    });
}
