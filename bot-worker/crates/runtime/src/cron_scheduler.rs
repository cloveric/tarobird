//! `src/runtime/cron-scheduler.ts`: runs the scheduled jobs of one Bot.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use async_trait::async_trait;
use tb_core_api::runtime::Scheduler;
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Snapshot, Value, bail, obj, re, spawn, time};
use tb_media::croner::CronPattern;
use tb_state::audit_log::{AuditEvent, append_audit_event};
use tb_state::cron_errors::is_cron_access_denied_error;
use tb_state::cron_store::{CronChannel, CronDeliveryMode, CronJobRecord, CronJobUpdate, CronRunResult, CronStore, RunOnceTrigger};
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::timeline_events::{TIMELINE_EVENT, append_timeline_event_best_effort};

/// How a run ended; `None` from an executor takes the usual outcome of the
/// job's delivery mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CronExecutionOutcome {
    Completed,
    ReminderSent,
    ReminderMuted,
    BudgetExhausted,
}

/// Admits the run. Memoized: every call returns the same promise.
pub type StartCronRun = Rc<dyn Fn() -> Promise<()>>;

#[derive(Clone)]
pub struct CronExecutionLifecycle {
    /// Await the returned function on queue admission, before any side effects.
    pub defer_timeout_until_started: Rc<dyn Fn() -> StartCronRun>,
}

pub type CronExecutor =
    Rc<dyn Fn(CronJobRecord, Option<AbortSignal>, Option<CronExecutionLifecycle>) -> LocalFuture<'static, Res<Option<CronExecutionOutcome>>>>;
pub type CronFailureHandler = Rc<dyn Fn(CronJobRecord, String) -> LocalFuture<'static, Res>>;

const CRON_SCHEDULER_STOPPED: &str = "CronSchedulerStoppedError";
/// The message of the store when a job changed since it was read.
const SCHEDULE_CONFLICT: &str = "schedule_conflict";
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(30_000);
const MAX_TIMEOUT_DELAY_MS: i64 = 2_147_483_647;
const RUN_ONCE_MISSED_GRACE_MS: i64 = 60 * 60_000;
/// The longest wait of croner, and of a reminder here: a timer does not count
/// the time a sleeping Mac loses, so the clock is looked at again after this.
const LONGEST_WAIT_MS: i64 = 30_000;

/// What the scheduler uses of `CronStore`.
#[async_trait(?Send)]
pub trait CronJobs {
    async fn list(&self) -> Res<Vec<CronJobRecord>>;
    async fn get(&self, id: &str) -> Res<Option<CronJobRecord>>;
    async fn update(&self, id: &str, patch: CronJobUpdate, expected_updated_at: &str) -> Res<Option<CronJobRecord>>;
    async fn record_run(&self, id: &str, result: CronRunResult, expected_updated_at: &str) -> Res<Option<CronJobRecord>>;
    async fn claim_run_once(&self, id: &str, expected_updated_at: &str, trigger: RunOnceTrigger, signal: AbortSignal) -> Res<CronJobRecord>;
    async fn release_unstarted_run_once(&self, id: &str, claim_id: &str, expected_updated_at: &str) -> Res;
    async fn mark_run_once_unconfirmed(&self, id: &str, claim_id: &str) -> Res<Option<CronJobRecord>>;
    async fn recover_run_once_executions(&self) -> Res<Vec<CronJobRecord>>;
}

#[async_trait(?Send)]
impl CronJobs for CronStore {
    async fn list(&self) -> Res<Vec<CronJobRecord>> {
        CronStore::list(self).await
    }
    async fn get(&self, id: &str) -> Res<Option<CronJobRecord>> {
        CronStore::get(self, id).await
    }
    async fn update(&self, id: &str, patch: CronJobUpdate, expected_updated_at: &str) -> Res<Option<CronJobRecord>> {
        CronStore::update(self, id, patch, Some(expected_updated_at)).await
    }
    async fn record_run(&self, id: &str, result: CronRunResult, expected_updated_at: &str) -> Res<Option<CronJobRecord>> {
        CronStore::record_run(self, id, result, Some(expected_updated_at)).await
    }
    async fn claim_run_once(&self, id: &str, expected_updated_at: &str, trigger: RunOnceTrigger, signal: AbortSignal) -> Res<CronJobRecord> {
        CronStore::claim_run_once(self, id, expected_updated_at, trigger, Some(signal)).await
    }
    async fn release_unstarted_run_once(&self, id: &str, claim_id: &str, expected_updated_at: &str) -> Res {
        CronStore::release_unstarted_run_once(self, id, claim_id, expected_updated_at).await
    }
    async fn mark_run_once_unconfirmed(&self, id: &str, claim_id: &str) -> Res<Option<CronJobRecord>> {
        CronStore::mark_run_once_unconfirmed(self, id, claim_id).await
    }
    async fn recover_run_once_executions(&self) -> Res<Vec<CronJobRecord>> {
        CronStore::recover_run_once_executions(self).await
    }
}

pub struct CronSchedulerOptions {
    pub store: Rc<dyn CronJobs>,
    pub executor: CronExecutor,
    /// Queued executors must await the lifecycle admission callback themselves.
    pub executor_manages_admission: bool,
    pub state_dir: String,
    pub instance_name: Option<String>,
    /// Where problems are reported; the process log when left out.
    pub log: Option<Rc<dyn Fn(&str)>>,
    /// 60 000 when left out.
    pub timeout_ms_per_minute: Option<u64>,
    pub on_job_failure: Option<CronFailureHandler>,
}

/// Validates a cron expression. Returns the time of the next run, or `None` if
/// the expression or time zone is invalid or never fires.
pub fn validate_cron_expression(expression: &str, timezone: Option<&str>) -> Option<i64> {
    runnable_pattern(expression, timezone, time::now_ms()).map(|(_, next)| next)
}

fn runnable_pattern(expression: &str, timezone: Option<&str>, now: i64) -> Option<(CronPattern, i64)> {
    if re!(r"\s+").split(trim(expression)).len() != 5 {
        return None;
    }
    let pattern = CronPattern::new(expression).ok()?;
    let next = pattern.next_after(now, timezone).ok()??;
    Some((pattern, next))
}

/// The timer of a scheduled job; dropping it stops the timer but no run.
struct RunningJob(JoinHandle<()>);

impl RunningJob {
    fn start(wait: impl Future<Output = ()> + 'static) -> Self {
        Self(tokio::task::spawn_local(Snapshot::current().bind(wait)))
    }
}

impl Drop for RunningJob {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct State {
    running: RefCell<HashMap<String, RunningJob>>,
    in_flight: RefCell<HashMap<u64, Promise<()>>>,
    next_run: Cell<u64>,
    active_job_ids: RefCell<HashSet<String>>,
    deferred_one_shots: RefCell<HashSet<String>>,
    in_flight_by_job_id: RefCell<HashMap<String, AbortController>>,
    /// Admission storage failures must not turn unrelated refreshes into
    /// retries. Keep the one-shot unconsumed; a manual run, explicit revision,
    /// or a new scheduler may retry. This also works when the failure cannot be
    /// persisted.
    waiting_for_retry: RefCell<HashMap<String, String>>,
    options: CronSchedulerOptions,
    now: fn() -> i64,
    stopped: Cell<bool>,
    admission_paused: Cell<bool>,
    refresh_revision: Cell<u64>,
}

/// Cheap to clone; clones are the same scheduler. The work of its methods goes
/// on when the caller stops waiting.
#[derive(Clone)]
pub struct CronScheduler(Rc<State>);

/// One run of a job, from the moment it is offered to the executor.
struct TrackedRun {
    /// The first of: the executor's result, a timeout, a shutdown.
    reported: Promise<Option<CronExecutionOutcome>>,
    /// The executor has really returned.
    finished: Promise<Option<CronExecutionOutcome>>,
    run: Rc<Run>,
}

struct Run {
    started: Cell<bool>,
    /// The record as claimed; until then as read.
    job: RefCell<CronJobRecord>,
    starting: RefCell<Option<Promise<()>>>,
    timer: RefCell<Option<Timer>>,
}

fn message_is(error: &JsError, message: &str) -> bool {
    error.message() == message
}

/// `Date.parse(time) <= Date.parse(limit)`
fn not_after(time: &str, limit: &str) -> bool {
    matches!((time::parse(time), time::parse(limit)), (Some(time), Some(limit)) if time <= limit)
}

fn metadata(value: Value) -> Option<tb_js::Map<String, Value>> {
    match value {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn disabled() -> CronJobUpdate {
    CronJobUpdate { enabled: Some(false), ..CronJobUpdate::default() }
}

impl CronScheduler {
    pub fn new(options: CronSchedulerOptions) -> Self {
        Self::with_clock(options, time::now_ms)
    }

    fn with_clock(options: CronSchedulerOptions, now: fn() -> i64) -> Self {
        Self(Rc::new(State {
            running: RefCell::default(),
            in_flight: RefCell::default(),
            next_run: Cell::new(0),
            active_job_ids: RefCell::default(),
            deferred_one_shots: RefCell::default(),
            in_flight_by_job_id: RefCell::default(),
            waiting_for_retry: RefCell::default(),
            options,
            now,
            stopped: Cell::new(false),
            admission_paused: Cell::new(false),
            refresh_revision: Cell::new(0),
        }))
    }

    fn closed(&self) -> bool {
        self.0.stopped.get() || self.0.admission_paused.get()
    }

    fn store(&self) -> &Rc<dyn CronJobs> {
        &self.0.options.store
    }

    fn log(&self, line: &str) {
        match &self.0.options.log {
            Some(log) => log(line),
            None => tb_js::warn!("{line}"),
        }
    }

    /// An event about `job`, or about a job that no longer exists.
    fn event(&self, kind: TimelineEventType, job: Option<&CronJobRecord>, fields: Value) -> TimelineEvent {
        TimelineEvent {
            instance_name: self.0.options.instance_name.clone(),
            channel: Some(match job.map(|job| job.channel) {
                Some(CronChannel::Lark) => TimelineChannel::Lark,
                _ => TimelineChannel::Telegram,
            }),
            chat_id: job.map(|job| job.chat_id),
            user_id: job.map(|job| job.user_id),
            metadata: metadata(fields),
            ..TimelineEvent::new(kind)
        }
    }

    async fn append(&self, mut event: TimelineEvent, outcome: Option<&str>, detail: Option<String>) {
        event.outcome = outcome.map(str::to_owned);
        event.detail = detail;
        append_timeline_event_best_effort(&self.0.options.state_dir, event, TIMELINE_EVENT).await;
    }

    /// Best-effort audit. Cron must keep running even if disk is full.
    async fn audit(&self, kind: &str, job: Option<&CronJobRecord>, detail: String, fields: Value) {
        let event = AuditEvent {
            kind: kind.to_owned(),
            instance_name: self.0.options.instance_name.clone(),
            chat_id: job.map(|job| job.chat_id),
            user_id: job.map(|job| job.user_id),
            outcome: Some("error".to_owned()),
            detail: Some(detail),
            metadata: metadata(fields),
            ..AuditEvent::default()
        };
        let _ = append_audit_event(&self.0.options.state_dir, event).await;
    }

    /// Load all jobs from the store and schedule the enabled ones.
    pub fn start(&self) -> Promise<()> {
        let this = self.clone();
        Promise::start(async move {
            if this.0.stopped.get() {
                bail!("CronScheduler has already been stopped");
            }
            for job in this.store().recover_run_once_executions().await? {
                let claim = job.run_once_execution.as_ref().map(|claim| claim.id.as_str());
                let fields = obj! { "cronJobId": job.id, "reason": "execution_unconfirmed", "claimId" ?: claim };
                this.append(this.event(TimelineEventType::CronSkipped, Some(&job), fields), Some("skipped"), job.last_error.clone()).await;
            }
            this.refresh().await
        })
    }

    /// Re-read the store and reconcile in-memory schedules with persisted
    /// state. Use this after the jobs were changed by tools or commands.
    pub fn refresh(&self) -> Promise<()> {
        let this = self.clone();
        Promise::start(async move { this.reconcile().await })
    }

    async fn reconcile(&self) -> Res {
        if self.closed() {
            return Ok(());
        }
        let state = &self.0;
        let revision = state.refresh_revision.get() + 1;
        state.refresh_revision.set(revision);
        let retry_revisions = state.waiting_for_retry.borrow().clone();
        let jobs = self.store().list().await?;
        if self.closed() || revision != state.refresh_revision.get() {
            return Ok(());
        }
        let mut seen = HashSet::new();
        for job in jobs {
            seen.insert(job.id.clone());
            if job.enabled {
                self.schedule_job(job);
            } else {
                self.is_waiting_for_retry(&job);
                self.unschedule_job(&job.id);
            }
        }
        state.waiting_for_retry.borrow_mut().retain(|id, revision| seen.contains(id) || retry_revisions.get(id) != Some(revision));
        let gone: Vec<RunningJob> = {
            let mut running = state.running.borrow_mut();
            let ids: Vec<String> = running.keys().filter(|id| !seen.contains(*id)).cloned().collect();
            ids.iter().filter_map(|id| running.remove(id)).collect()
        };
        drop(gone);
        Ok(())
    }

    pub fn schedule_job(&self, job: CronJobRecord) {
        if self.closed() {
            return;
        }
        self.unschedule_job(&job.id);
        if self.is_waiting_for_retry(&job) {
            return;
        }
        if job.run_once {
            self.schedule_run_once_job(job);
            return;
        }
        let now = (self.0.now)();
        let Some((pattern, _)) = runnable_pattern(&job.cron_expr, job.timezone.as_deref(), now) else {
            // Disable rather than silently skip: an invalid expression never fires, so leaving
            // the job "enabled" hides a dead reminder (the user thinks it's set). Disabling
            // surfaces it as ✗ in /cron list so it's visible and removable.
            self.log(&format!("cron: disabling job {} with invalid expression \"{}\"", job.id, job.cron_expr));
            if job.enabled {
                let store = self.store().clone();
                spawn(async move {
                    let _ = store.update(&job.id, disabled(), &job.updated_at).await;
                });
            }
            return;
        };
        let (this, id, scheduled) = (self.clone(), job.id.clone(), Rc::new(job));
        let wait = fire_on_schedule(pattern, scheduled.timezone.clone(), self.0.now, now, Instant::now(), move || this.run_in_background(scheduled.clone()));
        self.0.running.borrow_mut().insert(id, RunningJob::start(wait));
    }

    pub fn unschedule_job(&self, id: &str) {
        let entry = self.0.running.borrow_mut().remove(id);
        drop(entry);
    }

    fn unschedule_all(&self) {
        let running = std::mem::take(&mut *self.0.running.borrow_mut());
        drop(running);
    }

    /// Stop all timers and wait up to [`SHUTDOWN_DRAIN_TIMEOUT`] for
    /// currently-running jobs to finish. Pending fires are dropped.
    pub fn stop(&self) -> Promise<()> {
        let this = self.clone();
        Promise::start(async move {
            this.0.stopped.set(true);
            this.unschedule_all();
            let controllers: Vec<AbortController> = this.0.in_flight_by_job_id.borrow().values().cloned().collect();
            for controller in controllers {
                controller.abort_with(JsError::class(&[CRON_SCHEDULER_STOPPED], "cron scheduler stopped"));
            }
            let in_flight: Vec<Promise<()>> = this.0.in_flight.borrow().values().cloned().collect();
            let drained = async {
                for run in in_flight {
                    let _ = run.await;
                }
            };
            let _ = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, drained).await;
            Ok(())
        })
    }

    /// Manually trigger a job by id. Used by `/cron run`. `false`: nothing ran,
    /// because the job does not exist, is disabled or already runs, or because
    /// the scheduler takes no work.
    pub fn run_job_now(&self, id: &str) -> Promise<bool> {
        let (this, id) = (self.clone(), id.to_owned());
        Promise::start(async move { this.run_job(&id, RunOnceTrigger::Manual, None).await })
    }

    /// The number of jobs that wait for their time.
    pub fn count_scheduled(&self) -> usize {
        self.0.running.borrow().len()
    }

    /// Maintenance pauses future fires without aborting a running job.
    pub fn pause_admission(&self) {
        self.0.admission_paused.set(true);
        self.0.refresh_revision.set(self.0.refresh_revision.get() + 1);
        self.unschedule_all();
    }

    pub fn resume_admission(&self) -> Promise<()> {
        self.0.admission_paused.set(false);
        self.refresh()
    }

    pub fn active_count(&self) -> usize {
        self.0.active_job_ids.borrow().len()
    }

    /// `void this.runJob(id).catch(...)`
    fn run_in_background(&self, scheduled: Rc<CronJobRecord>) {
        let this = self.clone();
        spawn(async move {
            let id = &scheduled.id;
            if let Err(error) = this.run_job(id, RunOnceTrigger::Scheduled, Some(&scheduled)).await {
                this.report_scheduler_failure(id, &error).await;
            }
        });
    }

    async fn run_job(&self, id: &str, trigger: RunOnceTrigger, scheduled: Option<&CronJobRecord>) -> Res<bool> {
        if self.closed() {
            return Ok(false);
        }
        if !self.0.active_job_ids.borrow_mut().insert(id.to_owned()) {
            self.append_skipped_already_running(id).await?;
            return Ok(false);
        }
        let mut tracked = false;
        let result = self.admit_job(id, trigger, scheduled, &mut tracked).await;
        if let Err(error) = &result {
            self.report_scheduler_failure(id, error).await;
        }
        // Once it is tracked, the run itself gives the slot back.
        if !tracked {
            self.0.active_job_ids.borrow_mut().remove(id);
            self.release_deferred_one_shot(id);
        }
        Ok(result.unwrap_or(false))
    }

    async fn admit_job(&self, id: &str, trigger: RunOnceTrigger, scheduled: Option<&CronJobRecord>, tracked_started: &mut bool) -> Res<bool> {
        let state = &self.0;
        let Some(job) = self.store().get(id).await? else {
            state.waiting_for_retry.borrow_mut().remove(id);
            self.unschedule_job(id);
            return Ok(false);
        };
        if !job.enabled {
            state.waiting_for_retry.borrow_mut().remove(id);
            return Ok(false);
        }
        // A saved edit can beat refresh(). Compare the timer's schedule;
        // recurring bookkeeping also changes updated_at.
        if let Some(old) = scheduled
            && (job.created_at != old.created_at
                || job.run_once != old.run_once
                || if job.run_once { job.target_at != old.target_at } else { job.cron_expr != old.cron_expr || job.timezone != old.timezone })
        {
            return Ok(false);
        }
        if trigger == RunOnceTrigger::Manual {
            state.waiting_for_retry.borrow_mut().remove(id);
        } else if self.is_waiting_for_retry(&job) {
            return Ok(false);
        }
        if self.closed() {
            return Ok(false);
        }

        let ran_at = time::iso((state.now)());
        let fields = obj! {
            "cronJobId": job.id,
            "cronExpr": job.cron_expr,
            "timezone" ?: job.timezone.as_deref(),
            "sessionMode": job.session_mode.as_str(),
            "mute": job.mute,
        };
        self.append(self.event(TimelineEventType::CronTriggered, Some(&job), fields), None, None).await;

        // Logging is asynchronous. A maintenance pause may have arrived while
        // the timeline write was waiting on disk; do not admit work afterward.
        if self.closed() {
            return Ok(false);
        }

        let controller = AbortController::new();
        state.in_flight_by_job_id.borrow_mut().insert(id.to_owned(), controller.clone());
        let tracked = self.execute_with_tracking(&job, &controller, trigger);
        *tracked_started = true;
        // The slot is free when both the executor and the bookkeeping are done.
        let pending = Rc::new(Cell::new(2_u8));
        let release = {
            let (this, id, signal) = (self.clone(), id.to_owned(), controller.signal());
            move |pending: &Cell<u8>| {
                pending.set(pending.get() - 1);
                if pending.get() == 0 {
                    this.release_job(&id, &signal);
                }
            }
        };
        let bookkeeping = Deferred::new();
        let number = state.next_run.replace(state.next_run.get() + 1);
        let finished = Promise::start({
            let (this, release, pending) = (self.clone(), release.clone(), pending.clone());
            let (execution, bookkeeping) = (tracked.finished.clone(), bookkeeping.promise());
            async move {
                let _ = execution.await;
                release(&pending);
                let _ = bookkeeping.await;
                this.0.in_flight.borrow_mut().remove(&number);
                Ok(())
            }
        });
        state.in_flight.borrow_mut().insert(number, finished);
        let kept = self.keep_books(&job, &tracked, &controller.signal(), &ran_at).await;
        release(&pending);
        bookkeeping.resolve(());
        kept.map(|()| true)
    }

    fn release_job(&self, id: &str, signal: &AbortSignal) {
        let state = &self.0;
        state.active_job_ids.borrow_mut().remove(id);
        {
            let mut in_flight = state.in_flight_by_job_id.borrow_mut();
            if in_flight.get(id).is_some_and(|controller| controller.signal().same(signal)) {
                in_flight.remove(id);
            }
        }
        self.release_deferred_one_shot(id);
    }

    fn release_deferred_one_shot(&self, id: &str) {
        if self.0.deferred_one_shots.borrow_mut().remove(id) {
            let (this, id) = (self.clone(), id.to_owned());
            spawn(async move {
                if let Err(error) = this.rearm_deferred_one_shot(&id).await {
                    this.report_scheduler_failure(&id, &error).await;
                }
            });
        }
    }

    /// Records how the run ended, in the store and in both logs.
    async fn keep_books(&self, job: &CronJobRecord, tracked: &TrackedRun, signal: &AbortSignal, ran_at: &str) -> Res {
        let result = tracked.reported.clone().await;
        let started = tracked.run.started.get();
        if signal.reason().is_some_and(|reason| reason.is(CRON_SCHEDULER_STOPPED)) {
            // Shutdown is an interruption, not evidence that a scheduled task is
            // defective. Do not increment failures or auto-disable recurring jobs.
            let fields = obj! { "cronJobId": job.id, "reason": "scheduler_stopped", "started": started };
            self.append(self.event(TimelineEventType::CronSkipped, Some(job), fields), Some("skipped"), Some("scheduler stopped".to_owned())).await;
            let claim = tracked.run.job.borrow().run_once_execution.as_ref().map(|claim| claim.id.clone());
            if tracked.run.started.get()
                && let Some(claim) = claim
            {
                self.store().mark_run_once_unconfirmed(&job.id, &claim).await?;
            }
            return Ok(());
        }
        match result {
            Ok(outcome) => self.book_success(job, tracked, outcome, ran_at).await,
            Err(error) if !started && message_is(&error, SCHEDULE_CONFLICT) => {
                let fields = obj! { "cronJobId": job.id, "reason": SCHEDULE_CONFLICT };
                self.append(self.event(TimelineEventType::CronSkipped, Some(job), fields), Some("skipped"), None).await;
            }
            Err(error) => self.book_failure(job, tracked, &error, ran_at).await,
        }
        Ok(())
    }

    async fn book_success(&self, job: &CronJobRecord, tracked: &TrackedRun, outcome: Option<CronExecutionOutcome>, ran_at: &str) {
        let record = tracked.run.job.borrow().clone();
        let outcome = outcome.unwrap_or(match job.delivery_mode {
            CronDeliveryMode::Notify if job.mute => CronExecutionOutcome::ReminderMuted,
            CronDeliveryMode::Notify => CronExecutionOutcome::ReminderSent,
            CronDeliveryMode::Agent => CronExecutionOutcome::Completed,
        });
        let detail = match outcome {
            CronExecutionOutcome::BudgetExhausted => "budget exhausted (Bot did not run)",
            CronExecutionOutcome::ReminderMuted => "reminder muted (Bot did not run)",
            CronExecutionOutcome::ReminderSent => "reminder sent (Bot did not run)",
            CronExecutionOutcome::Completed => "Bot turn completed",
        };
        let exhausted = outcome == CronExecutionOutcome::BudgetExhausted;
        self.record_run_best_effort(
            &record,
            CronRunResult { success: !exhausted, budget_blocked: exhausted, ran_at: ran_at.to_owned(), ..CronRunResult::default() },
        )
        .await;
        let fields = obj! {
            "cronJobId": job.id,
            "deliveryMode": job.delivery_mode.as_str(),
            "reason" ?: exhausted.then_some("budget_exhausted"),
            "mute" ?: job.mute.then_some(true),
        };
        let event = self.event(TimelineEventType::CronCompleted, Some(job), fields);
        self.append(event, Some(if exhausted { "blocked" } else { "success" }), Some(detail.to_owned())).await;
    }

    async fn book_failure(&self, job: &CronJobRecord, tracked: &TrackedRun, error: &JsError, ran_at: &str) {
        let (state, id) = (&self.0, job.id.as_str());
        let admission_requested = tracked.run.admission_requested();
        let unstarted_one_shot = job.run_once && !tracked.run.started.get();
        let message =
            if unstarted_one_shot && admission_requested { format!("未执行，等待重试：{}", error.message()) } else { error.message().to_owned() };
        if unstarted_one_shot {
            state.waiting_for_retry.borrow_mut().insert(id.to_owned(), job.updated_at.clone());
            self.unschedule_job(id);
        }
        let access_denied = is_cron_access_denied_error(error);
        self.log(&format!("cron: job {id} failed: {message}"));
        let record = tracked.run.job.borrow().clone();
        let result = CronRunResult {
            error: Some(message.clone()),
            ran_at: ran_at.to_owned(),
            failed_before_admission: !admission_requested,
            ..CronRunResult::default()
        };
        let failed = self.record_run_best_effort(&record, result).await;
        if let Some(failed) = &failed {
            if unstarted_one_shot {
                let mut waiting = state.waiting_for_retry.borrow_mut();
                if failed.enabled {
                    waiting.insert(id.to_owned(), failed.updated_at.clone());
                } else {
                    waiting.remove(id);
                }
            }
            if failed.run_once && !failed.enabled {
                self.unschedule_job(id);
            }
        }
        let event = self.event(TimelineEventType::CronCompleted, Some(job), obj! { "cronJobId": job.id });
        self.append(event, Some("error"), Some(message.clone())).await;
        if let Some(failed) = failed {
            if access_denied {
                let detail = "cron job disabled because the target chat is no longer authorized".to_owned();
                self.disable_after_failures(&failed, detail, "access_denied").await;
            } else if !failed.run_once && failed.failure_count >= failed.max_failures {
                let detail = format!("cron job disabled after {} consecutive failure(s)", failed.failure_count);
                self.disable_after_failures(&failed, detail, "max_failures").await;
            }
        }
        self.audit("cron.failed", Some(job), message.clone(), obj! { "cronJobId": job.id }).await;
        if !access_denied {
            self.notify_job_failure(job, message).await;
        }
    }

    async fn rearm_deferred_one_shot(&self, id: &str) -> Res {
        let revision = self.0.refresh_revision.get();
        let job = self.store().get(id).await?;
        if self.closed() || revision != self.0.refresh_revision.get() || self.0.active_job_ids.borrow().contains(id) {
            return Ok(());
        }
        // A revised reminder can become due while the previous execution still owns
        // the slot. Re-read it after release; never replay a claimed or disabled run.
        if let Some(job) = job.filter(|job| job.enabled && job.run_once && job.run_once_execution.is_none()) {
            self.schedule_job(job);
        }
        Ok(())
    }

    fn is_waiting_for_retry(&self, job: &CronJobRecord) -> bool {
        let mut waiting = self.0.waiting_for_retry.borrow_mut();
        let Some(revision) = waiting.get(&job.id) else { return false };
        // A late refresh may contain a snapshot older than failure bookkeeping.
        // Only a newer persisted revision is evidence of an explicit user change.
        if not_after(&job.updated_at, revision) {
            return true;
        }
        waiting.remove(&job.id);
        false
    }

    async fn append_skipped_already_running(&self, id: &str) -> Res {
        let job = self.store().get(id).await?;
        let event = self.event(TimelineEventType::CronSkipped, job.as_ref(), obj! { "cronJobId": id, "reason": "already_running" });
        self.append(event, Some("skipped"), Some("cron job is already running".to_owned())).await;
        Ok(())
    }

    async fn record_run_best_effort(&self, job: &CronJobRecord, mut result: CronRunResult) -> Option<CronJobRecord> {
        if let Some(claim) = &job.run_once_execution {
            result.ran_at = claim.started_at.clone();
            result.claim_id = Some(claim.id.clone());
        }
        let success = result.success;
        match self.store().record_run(&job.id, result, &job.updated_at).await {
            Ok(record) => record,
            Err(error) => {
                let detail = error.message().to_owned();
                self.log(&format!("cron: failed to record run for job {}: {detail}", job.id));
                let fields = obj! { "cronJobId": job.id, "operation": "record_run", "executionSucceeded": success };
                self.audit("cron.bookkeeping_failed", Some(job), detail, fields).await;
                None
            }
        }
    }

    async fn report_scheduler_failure(&self, id: &str, error: &JsError) {
        let detail = error.message().to_owned();
        self.log(&format!("cron: scheduler failed for job {id}: {detail}"));
        self.audit("cron.scheduler_failed", None, detail, obj! { "cronJobId": id }).await;
    }

    async fn notify_job_failure(&self, job: &CronJobRecord, message: String) {
        let Some(notify) = &self.0.options.on_job_failure else { return };
        if let Err(error) = notify(job.clone(), message).await {
            let detail = error.message().to_owned();
            self.log(&format!("cron: failed to notify job {} failure: {detail}", job.id));
            let event = self.event(TimelineEventType::CronFailureNotificationFailed, Some(job), obj! { "cronJobId": job.id });
            self.append(event, Some("error"), Some(detail)).await;
        }
    }

    async fn disable_after_failures(&self, job: &CronJobRecord, detail: String, reason: &str) {
        let limits = obj! { "cronJobId": job.id, "failureCount": job.failure_count, "maxFailures": job.max_failures };
        let mut event = self.event(TimelineEventType::CronDisabledAfterFailures, Some(job), limits);
        let disable = async {
            self.store().update(&job.id, disabled(), &job.updated_at).await?;
            self.refresh().await
        };
        match disable.await {
            Ok(()) => {
                if let Some(fields) = &mut event.metadata {
                    fields.insert("reason".to_owned(), reason.into());
                }
                self.append(event, Some("disabled"), Some(detail)).await;
            }
            Err(error) if message_is(&error, SCHEDULE_CONFLICT) => {}
            Err(error) => {
                let detail = error.message();
                self.log(&format!("cron: failed to disable job {} after max failures: {detail}", job.id));
                self.append(event, Some("error"), Some(format!("failed to disable cron job after max failures: {detail}"))).await;
            }
        }
    }

    fn schedule_run_once_job(&self, job: CronJobRecord) {
        let Some(target_at) = job.target_at.as_deref().filter(|target| !target.is_empty()) else {
            self.log(&format!("cron: skipping one-shot job {} without targetAt", job.id));
            return;
        };
        let Some(target_ms) = time::parse(target_at) else {
            self.log(&format!("cron: skipping one-shot job {} with invalid targetAt \"{target_at}\"", job.id));
            return;
        };
        let now = (self.0.now)();
        let overdue_ms = now - target_ms;
        if overdue_ms > RUN_ONCE_MISSED_GRACE_MS {
            let this = self.clone();
            spawn(async move { this.mark_run_once_missed(job, overdue_ms).await });
            return;
        }
        let delay = (target_ms - now).max(0);
        let wait = wait_for(delay.min(MAX_TIMEOUT_DELAY_MS), self.0.now, now, Instant::now());
        let (this, id) = (self.clone(), job.id.clone());
        let timer = RunningJob::start(async move {
            wait.await;
            if delay > MAX_TIMEOUT_DELAY_MS {
                this.schedule_job(job);
                return;
            }
            if this.0.active_job_ids.borrow().contains(&job.id) {
                this.0.deferred_one_shots.borrow_mut().insert(job.id.clone());
            }
            this.run_in_background(Rc::new(job));
        });
        self.0.running.borrow_mut().insert(id, timer);
    }

    async fn mark_run_once_missed(&self, job: CronJobRecord, overdue_ms: i64) {
        // `Math.round`
        let minutes = (overdue_ms + 30_000).div_euclid(60_000);
        let message = format!("missed scheduled run after downtime ({minutes} minutes late)");
        let ran_at = time::iso((self.0.now)());
        let mark = async {
            let result = CronRunResult { error: Some(message.clone()), ran_at, ..CronRunResult::default() };
            let Some(failed) = self.store().record_run(&job.id, result, &job.updated_at).await? else { return Ok(false) };
            self.store().update(&job.id, disabled(), &failed.updated_at).await?;
            let fields = obj! { "cronJobId": job.id, "reason": "missed_run_once", "overdueMs": overdue_ms };
            self.append(self.event(TimelineEventType::CronSkipped, Some(&job), fields), Some("error"), Some(message.clone())).await;
            Ok(true)
        };
        let marked: Res<bool> = mark.await;
        match marked {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) if message_is(&error, SCHEDULE_CONFLICT) => return,
            Err(error) => self.log(&format!("cron: failed to mark one-shot job {} as missed: {}", job.id, error.message())),
        }
        // A reminder the user asked for silently vanishing is the worst outcome:
        // they think it is still armed. Tell them through the same channel a job
        // failure uses (which already honors job.mute / job.silent), AFTER the
        // store/timeline bookkeeping so a delivery failure cannot lose the record.
        self.notify_job_failure(&job, message).await;
    }

    fn execute_with_tracking(&self, job: &CronJobRecord, controller: &AbortController, trigger: RunOnceTrigger) -> TrackedRun {
        let run = Rc::new(Run { started: Cell::new(false), job: RefCell::new(job.clone()), starting: RefCell::new(None), timer: RefCell::new(None) });
        let reported = Deferred::new();
        let signal = controller.signal();
        let start: StartCronRun = {
            let (this, run, job, controller, reported) = (self.clone(), run.clone(), job.clone(), controller.clone(), reported.clone());
            Rc::new(move || {
                if let Some(starting) = run.starting.borrow().clone() {
                    return starting;
                }
                let (this, run, job, controller, reported) = (this.clone(), run.clone(), job.clone(), controller.clone(), reported.clone());
                let starting = Promise::start({
                    let run = run.clone();
                    async move { this.start_run(&run, &job, controller, reported, trigger).await }
                });
                *run.starting.borrow_mut() = Some(starting.clone());
                starting
            })
        };
        let listener = signal.on_abort({
            let reported = reported.clone();
            move |reason| {
                reported.reject(reason.clone());
            }
        });
        let execution = Promise::start({
            let (this, run, job, signal) = (self.clone(), run.clone(), job.clone(), signal.clone());
            async move {
                // `Promise.resolve().then(...)`: the caller finishes its own step first.
                tb_js::next_turn().await;
                signal.throw_if_aborted()?;
                let options = &this.0.options;
                if !options.executor_manages_admission {
                    start().await?;
                }
                let run_once = job.run_once;
                let lifecycle = CronExecutionLifecycle { defer_timeout_until_started: Rc::new(move || start.clone()) };
                let outcome = (options.executor)(job, Some(signal), Some(lifecycle)).await?;
                if run_once && !run.started.get() {
                    bail!("cron job was not executed: executor returned without queue admission");
                }
                Ok(outcome)
            }
        });
        spawn({
            let (run, execution, reported) = (run.clone(), execution.clone(), reported.clone());
            async move {
                let result = execution.await;
                let timer = run.timer.borrow_mut().take();
                drop((timer, listener));
                reported.settle(result);
            }
        });
        TrackedRun { reported: reported.promise(), finished: execution, run }
    }

    /// The admission of a run: a one-shot is claimed in the store here, before
    /// anything of it can have an effect.
    async fn start_run(
        &self,
        run: &Rc<Run>,
        job: &CronJobRecord,
        controller: AbortController,
        reported: Deferred<Option<CronExecutionOutcome>>,
        trigger: RunOnceTrigger,
    ) -> Res {
        let signal = controller.signal();
        signal.throw_if_aborted()?;
        if job.run_once {
            let claimed = self.store().claim_run_once(&job.id, &job.updated_at, trigger, signal.clone()).await?;
            *run.job.borrow_mut() = claimed.clone();
            if signal.is_aborted() {
                if let Some(claim) = &claimed.run_once_execution {
                    self.store().release_unstarted_run_once(&job.id, &claim.id, &claimed.updated_at).await?;
                }
                signal.throw_if_aborted()?;
            }
        } else {
            // A recurring job can wait in the conversation queue while its schedule is changed.
            let current = self.store().get(&job.id).await?;
            signal.throw_if_aborted()?;
            if !current.is_some_and(|current| current.enabled && current.updated_at == job.updated_at) {
                bail!("{SCHEDULE_CONFLICT}");
            }
        }
        run.started.set(true);
        if job.run_once {
            self.unschedule_job(&job.id);
        }
        let (minutes, per_minute) = (job.timeout_mins, self.0.options.timeout_ms_per_minute.unwrap_or(60_000));
        let timeout_ms = u64::try_from(minutes).unwrap_or(0).saturating_mul(per_minute);
        if timeout_ms > 0 {
            let timer = set_timeout(timeout_ms, move || {
                let error = JsError::new(format!("cron job timed out after {minutes} minute(s)"));
                controller.abort_with(error.clone());
                reported.reject(error);
            });
            *run.timer.borrow_mut() = Some(timer);
        }
        Ok(())
    }
}

impl Run {
    fn admission_requested(&self) -> bool {
        self.starting.borrow().is_some()
    }
}

#[async_trait(?Send)]
impl Scheduler for CronScheduler {
    async fn refresh(&self) -> Res {
        CronScheduler::refresh(self).await
    }
    async fn run_job_now(&self, job_id: &str) -> Res<bool> {
        CronScheduler::run_job_now(self, job_id).await
    }
}

/// The timer of croner. It waits at most [`LONGEST_WAIT_MS`] at a time and then
/// compares the clock with the run it waits for, so a run missed while the
/// computer slept fires once, as soon as that is noticed.
async fn fire_on_schedule(pattern: CronPattern, timezone: Option<String>, now: fn() -> i64, scheduled_at: i64, scheduled: Instant, fire: impl Fn()) {
    let next = |after: i64| pattern.next_after(after, timezone.as_deref()).ok().flatten();
    let (mut reference, mut begin, mut last_run) = (scheduled_at, scheduled, None);
    loop {
        // A last run in the future means that the clock was set back.
        let from = last_run.filter(|run| *run <= reference).unwrap_or(reference);
        let (Some(soon), Some(target)) = (next(reference), next(from)) else { return };
        let wait = (soon - reference).clamp(0, LONGEST_WAIT_MS);
        tokio::time::sleep_until(begin + Duration::from_millis(wait as u64)).await;
        reference = now();
        if reference >= target {
            last_run = Some(reference);
            fire();
            reference = now();
        }
        begin = Instant::now();
    }
}

/// Waits `delay` milliseconds from `scheduled` on, or less when the clock says
/// that they are over: timers do not count the time a sleeping Mac loses.
async fn wait_for(delay: i64, now: fn() -> i64, scheduled_at: i64, scheduled: Instant) {
    let deadline = scheduled + Duration::from_millis(delay as u64);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let by_clock = scheduled_at + delay - now();
        if left.is_zero() || by_clock <= 0 {
            return;
        }
        tokio::time::sleep(left.min(Duration::from_millis(by_clock.min(LONGEST_WAIT_MS) as u64))).await;
    }
}

#[cfg(test)]
#[path = "cron_scheduler_tests.rs"]
mod tests;
