//! `cron-jobs.json`: scheduled jobs of one Bot.
use std::cell::RefCell;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use tb_js::abort::unless_aborted;
use tb_js::hash::{random_hex, uuid};
use tb_js::json::ValueExt;
use tb_js::time::now_iso;
use tb_js::{AbortSignal, JsError, Promise, Res, Value, bail, z};

pub use crate::cron_store_schema::{
    CronChannel, CronDeliveryMode, CronJobRecord, CronRunHistoryEntry, CronSessionMode, RunOnceExecution, RunOnceStatus, RunOnceTrigger,
};

use crate::cron_store_schema::cron_store_state_schema;
use crate::cron_timezone::{normalize_cron_timezone, resolve_default_cron_timezone};
use crate::dates::next_revision;
use crate::file_mutex::{FileMutexOptions, with_file_mutex};
use crate::files::join;
use crate::json_store::{JsonStore, typed};
use crate::os;
use crate::process_epoch::{ProcessEpoch, read_process_epoch};

pub const MAX_ENABLED_CRON_JOBS_PER_CHAT: usize = 50;

/// `None` takes the default of the field.
#[derive(Clone, Debug, Default)]
pub struct CronJobInput {
    pub channel: Option<CronChannel>,
    pub chat_id: i64,
    pub message_thread_id: Option<i64>,
    pub user_id: i64,
    pub chat_type: Option<String>,
    pub conversation_key: Option<String>,
    pub lark_chat_id: Option<String>,
    pub lark_thread_id: Option<String>,
    pub lark_message_id: Option<String>,
    pub locale: Option<String>,
    pub cron_expr: String,
    pub timezone: Option<String>,
    pub prompt: String,
    pub description: Option<String>,
    pub enabled: Option<bool>,
    pub run_once: Option<bool>,
    pub target_at: Option<String>,
    pub session_mode: Option<CronSessionMode>,
    pub delivery_mode: Option<CronDeliveryMode>,
    pub mute: Option<bool>,
    pub silent: Option<bool>,
    pub timeout_mins: Option<i64>,
    pub max_failures: Option<i64>,
}

/// `None` leaves a field as it is, `Some(None)` removes it.
#[derive(Clone, Debug, Default)]
pub struct CronJobUpdate {
    pub channel: Option<CronChannel>,
    pub cron_expr: Option<String>,
    pub timezone: Option<String>,
    pub prompt: Option<String>,
    pub description: Option<Option<String>>,
    pub conversation_key: Option<Option<String>>,
    pub lark_chat_id: Option<Option<String>>,
    pub lark_thread_id: Option<Option<String>>,
    pub lark_message_id: Option<Option<String>>,
    pub enabled: Option<bool>,
    pub run_once: Option<bool>,
    pub target_at: Option<Option<String>>,
    pub session_mode: Option<CronSessionMode>,
    pub delivery_mode: Option<CronDeliveryMode>,
    pub mute: Option<bool>,
    pub silent: Option<bool>,
    pub timeout_mins: Option<i64>,
    pub max_failures: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct CronRunResult {
    pub success: bool,
    /// Stable reason in history, without changing the failure streak.
    pub budget_blocked: bool,
    pub error: Option<String>,
    pub ran_at: String,
    pub claim_id: Option<String>,
    /// Terminal preparation failure before the executor requested admission.
    pub failed_before_admission: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CronStoreState {
    pub jobs: Vec<CronJobRecord>,
}

pub fn resolve_cron_store_path(state_dir: &str) -> String {
    join(state_dir, "cron-jobs.json")
}

pub fn generate_cron_job_id() -> String {
    random_hex(4)
}

pub fn parse_cron_store_state(value: &Value, default_timezone: &str) -> Res<CronStoreState> {
    let invalid = |message: &str| JsError::new(format!("invalid cron store state: {message}"));
    let data = cron_store_state_schema().safe_parse(Some(value)).map_err(|issues| invalid(z::zod_error(&issues).message()))?;
    let mut state: CronStoreState = data.and_then(typed).ok_or_else(|| invalid("unsupported number"))?;
    for (index, job) in state.jobs.iter_mut().enumerate() {
        job.timezone.get_or_insert_with(|| default_timezone.to_owned());
        // Older one-shot jobs were plain reminders.
        let stored = value.arr_prop("jobs").and_then(|jobs| jobs.get(index)).and_then(|job| job.prop("deliveryMode")).is_some();
        if !stored && job.run_once {
            job.delivery_mode = CronDeliveryMode::Notify;
        }
    }
    Ok(state)
}

fn assert_enabled_job_limit(jobs: &[CronJobRecord], chat: (i64, Option<i64>), exclude_id: Option<&str>) -> Res {
    let enabled = jobs.iter().filter(|job| (job.chat_id, job.message_thread_id) == chat && job.enabled && Some(job.id.as_str()) != exclude_id).count();
    if enabled >= MAX_ENABLED_CRON_JOBS_PER_CHAT {
        bail!("maximum enabled cron jobs per chat reached ({MAX_ENABLED_CRON_JOBS_PER_CHAT})");
    }
    Ok(())
}

fn conflict() -> JsError {
    JsError::new("schedule_conflict")
}

/// `[...history, entry].slice(-10)`
fn with_run(mut history: Vec<CronRunHistoryEntry>, entry: CronRunHistoryEntry) -> Vec<CronRunHistoryEntry> {
    history.push(entry);
    history.drain(..history.len().saturating_sub(10));
    history
}

/// Cheap to clone; clones share one write queue.
#[derive(Clone)]
pub struct CronStore {
    store: JsonStore<CronStoreState>,
    default_timezone: Rc<str>,
    pending_write: Rc<RefCell<Promise<()>>>,
}

impl CronStore {
    pub fn new(state_dir: &str, default_timezone: Option<&str>) -> Self {
        let default_timezone: Rc<str> = normalize_cron_timezone(default_timezone).unwrap_or_else(resolve_default_cron_timezone).into();
        let timezone = default_timezone.clone();
        Self {
            store: JsonStore::new(resolve_cron_store_path(state_dir), move |value| parse_cron_store_state(&value, &timezone)),
            default_timezone,
            pending_write: Rc::new(RefCell::new(Promise::resolved(()))),
        }
    }

    pub async fn list(&self) -> Res<Vec<CronJobRecord>> {
        Ok(self.store.read(CronStoreState::default()).await?.jobs)
    }

    pub async fn list_by_chat(&self, chat_id: i64) -> Res<Vec<CronJobRecord>> {
        let mut jobs = self.list().await?;
        jobs.retain(|job| job.chat_id == chat_id);
        Ok(jobs)
    }

    pub async fn list_by_conversation(&self, chat_id: i64, message_thread_id: Option<i64>) -> Res<Vec<CronJobRecord>> {
        let mut jobs = self.list().await?;
        jobs.retain(|job| job.chat_id == chat_id && job.message_thread_id == message_thread_id);
        Ok(jobs)
    }

    pub async fn get(&self, id: &str) -> Res<Option<CronJobRecord>> {
        Ok(self.list().await?.into_iter().find(|job| job.id == id))
    }

    pub fn add(&self, input: CronJobInput) -> Promise<CronJobRecord> {
        self.enqueue_write(None, move |store| async move {
            let mut state = store.store.read(CronStoreState::default()).await?;
            let enabled = input.enabled.unwrap_or(true);
            if enabled {
                assert_enabled_job_limit(&state.jobs, (input.chat_id, input.message_thread_id), None)?;
            }
            let run_once = input.run_once.unwrap_or(false);
            let timestamp = now_iso();
            let record = CronJobRecord {
                id: generate_cron_job_id(),
                channel: input.channel.unwrap_or_default(),
                chat_id: input.chat_id,
                message_thread_id: input.message_thread_id,
                user_id: input.user_id,
                chat_type: input.chat_type.unwrap_or_else(|| "private".to_owned()),
                conversation_key: input.conversation_key,
                lark_chat_id: input.lark_chat_id,
                lark_thread_id: input.lark_thread_id,
                lark_message_id: input.lark_message_id,
                locale: input.locale,
                cron_expr: input.cron_expr,
                timezone: Some(store.timezone(input.timezone.as_deref())),
                prompt: input.prompt,
                description: input.description,
                enabled,
                run_once,
                target_at: input.target_at,
                session_mode: input.session_mode.unwrap_or_default(),
                delivery_mode: input.delivery_mode.unwrap_or(if run_once { CronDeliveryMode::Notify } else { CronDeliveryMode::Agent }),
                mute: input.mute.unwrap_or(false),
                silent: input.silent.unwrap_or(false),
                timeout_mins: input.timeout_mins.unwrap_or(30),
                max_failures: input.max_failures.unwrap_or(3),
                created_at: timestamp.clone(),
                updated_at: timestamp,
                last_run_at: None,
                last_success_at: None,
                last_error: None,
                failure_count: 0,
                run_history: Vec::new(),
                run_once_execution: None,
            };
            let record = record.validate()?;
            state.jobs.push(record.clone());
            store.store.write(&state).await?;
            Ok(record)
        })
    }

    pub fn remove(&self, id: &str, expected_updated_at: Option<&str>) -> Promise<bool> {
        let (id, expected) = (id.to_owned(), expected_updated_at.map(str::to_owned));
        self.enqueue_write(None, move |store| async move {
            let mut state = store.store.read(CronStoreState::default()).await?;
            let index = state.jobs.iter().position(|job| job.id == id);
            if expected.is_some() && index.map(|index| &state.jobs[index].updated_at) != expected.as_ref() {
                return Err(conflict());
            }
            if index.is_none() {
                return Ok(false);
            }
            state.jobs.retain(|job| job.id != id);
            store.store.write(&state).await?;
            Ok(true)
        })
    }

    /// Replaces the job with `id` by what `change` makes of it, validated and
    /// under a newer revision. `None` from `change` leaves the file alone.
    async fn replace(
        &self,
        id: &str,
        change: impl FnOnce(&[CronJobRecord], Option<&CronJobRecord>) -> Res<Option<CronJobRecord>>,
    ) -> Res<Option<CronJobRecord>> {
        let mut state = self.store.read(CronStoreState::default()).await?;
        let index = state.jobs.iter().position(|job| job.id == id);
        let (Some(mut next), Some(index)) = (change(&state.jobs, index.map(|index| &state.jobs[index]))?, index) else { return Ok(None) };
        next.updated_at = next_revision(&state.jobs[index].updated_at);
        let next = next.validate()?;
        state.jobs[index] = next.clone();
        self.store.write(&state).await?;
        Ok(Some(next))
    }

    /// `None` when there is no such job and no revision was expected.
    pub fn update(&self, id: &str, patch: CronJobUpdate, expected_updated_at: Option<&str>) -> Promise<Option<CronJobRecord>> {
        let (id, expected) = (id.to_owned(), expected_updated_at.map(str::to_owned));
        self.enqueue_write(None, move |store| async move {
            let change = |jobs: &[CronJobRecord], existing: Option<&CronJobRecord>| {
                if expected.is_some() && existing.map(|job| &job.updated_at) != expected.as_ref() {
                    return Err(conflict());
                }
                let Some(existing) = existing else { return Ok(None) };
                let mut next = existing.clone();
                let moved =
                    existing.run_once_execution.is_some() && patch.target_at.as_ref().is_some_and(|target| target.is_some() && *target != existing.target_at);
                let rearmed = patch.enabled == Some(true) || moved;
                next.enabled = patch.enabled.unwrap_or(rearmed || existing.enabled);
                if !existing.enabled && next.enabled {
                    assert_enabled_job_limit(jobs, (existing.chat_id, existing.message_thread_id), Some(&existing.id))?;
                }
                if rearmed {
                    next.run_once_execution = None;
                }
                if patch.timezone.is_some() {
                    next.timezone = Some(store.timezone(patch.timezone.as_deref()));
                }
                fn set<T>(field: &mut T, value: Option<T>) {
                    if let Some(value) = value {
                        *field = value;
                    }
                }
                set(&mut next.channel, patch.channel);
                set(&mut next.cron_expr, patch.cron_expr);
                set(&mut next.prompt, patch.prompt);
                set(&mut next.description, patch.description);
                set(&mut next.conversation_key, patch.conversation_key);
                set(&mut next.lark_chat_id, patch.lark_chat_id);
                set(&mut next.lark_thread_id, patch.lark_thread_id);
                set(&mut next.lark_message_id, patch.lark_message_id);
                set(&mut next.run_once, patch.run_once);
                set(&mut next.target_at, patch.target_at);
                set(&mut next.session_mode, patch.session_mode);
                set(&mut next.delivery_mode, patch.delivery_mode);
                set(&mut next.mute, patch.mute);
                set(&mut next.silent, patch.silent);
                set(&mut next.timeout_mins, patch.timeout_mins);
                set(&mut next.max_failures, patch.max_failures);
                Ok(Some(next))
            };
            store.replace(&id, change).await
        })
    }

    pub fn toggle_enabled(&self, id: &str) -> Promise<Option<CronJobRecord>> {
        let id = id.to_owned();
        self.enqueue_write(None, move |store| async move {
            let change = |jobs: &[CronJobRecord], existing: Option<&CronJobRecord>| {
                let Some(existing) = existing else { return Ok(None) };
                let mut next = CronJobRecord { enabled: !existing.enabled, ..existing.clone() };
                if next.enabled {
                    assert_enabled_job_limit(jobs, (existing.chat_id, existing.message_thread_id), Some(&existing.id))?;
                    next.run_once_execution = None;
                }
                Ok(Some(next))
            };
            store.replace(&id, change).await
        })
    }

    /// Keep execution history after edits, but only return a revision eligible
    /// for automatic control changes when this run still belongs to the same
    /// config.
    pub fn record_run(&self, id: &str, result: CronRunResult, expected_updated_at: Option<&str>) -> Promise<Option<CronJobRecord>> {
        let (id, expected) = (id.to_owned(), expected_updated_at.map(str::to_owned));
        self.enqueue_write(None, move |store| async move {
            let mut current_run = false;
            let current = &mut current_run;
            let change = |_: &[CronJobRecord], existing: Option<&CronJobRecord>| {
                let Some(existing) = existing else { return Ok(None) };
                *current = expected.is_none_or(|expected| existing.updated_at == expected);
                let error = if result.budget_blocked {
                    Some("budget_exhausted".to_owned())
                } else {
                    (!result.success).then(|| result.error.unwrap_or_else(|| "unknown error".to_owned()))
                };
                let mut next = existing.clone();
                // Persist failure and disable atomically, so a refresh or restart
                // cannot turn an expired one-shot preparation failure into an
                // automatic retry. Concurrent edits retain their new schedule;
                // explicit re-enable retries.
                if *current && existing.run_once && !result.success && result.failed_before_admission {
                    next.enabled = false;
                }
                if result.claim_id.is_some_and(|claim| !claim.is_empty() && existing.run_once_execution.as_ref().is_some_and(|execution| execution.id == claim))
                {
                    next.run_once_execution = None;
                }
                next.last_run_at = Some(result.ran_at.clone());
                if result.success {
                    next.last_success_at = Some(result.ran_at.clone());
                }
                next.last_error = error.clone();
                if *current && !result.budget_blocked {
                    next.failure_count = if result.success { 0 } else { existing.failure_count + 1 };
                }
                next.run_history = with_run(next.run_history, CronRunHistoryEntry { ran_at: result.ran_at, success: result.success, error });
                Ok(Some(next))
            };
            let record = store.replace(&id, change).await?;
            Ok(record.filter(|_| current_run))
        })
    }

    /// Durable admission before any side effect; the revision check also fences
    /// another scheduler. Cancellation only ends the waits before the write.
    pub async fn claim_run_once(&self, id: &str, expected_updated_at: &str, trigger: RunOnceTrigger, signal: Option<AbortSignal>) -> Res<CronJobRecord> {
        tb_js::abort::check(signal.as_ref())?;
        // The signal cancels only preparatory waits. Once the durable write starts
        // it must finish, so the scheduler can release a claim written just as
        // cancellation arrived.
        let epoch = unless_aborted(signal.as_ref(), async { Ok(read_process_epoch(os::pid()).await) }).await?;
        let (id, expected, waiting) = (id.to_owned(), expected_updated_at.to_owned(), signal.clone());
        self.enqueue_write(waiting, move |store| async move {
            tb_js::abort::check(signal.as_ref())?;
            let change = |_: &[CronJobRecord], job: Option<&CronJobRecord>| {
                let job =
                    job.filter(|job| job.run_once && job.enabled && job.run_once_execution.is_none() && job.updated_at == expected).ok_or_else(conflict)?;
                tb_js::abort::check(signal.as_ref())?;
                let ProcessEpoch { boot_id, process_birth, machine_id } = epoch;
                let execution = RunOnceExecution {
                    id: uuid(),
                    started_at: now_iso(),
                    trigger,
                    status: RunOnceStatus::Started,
                    pid: os::pid(),
                    boot_id,
                    process_birth,
                    machine_id,
                };
                Ok(Some(CronJobRecord { enabled: false, run_once_execution: Some(execution), ..job.clone() }))
            };
            store.replace(&id, change).await?.ok_or_else(conflict)
        })
        .await
    }

    /// Cancellation while persisting admission has not executed the task yet.
    pub fn release_unstarted_run_once(&self, id: &str, claim_id: &str, expected_updated_at: &str) -> Promise<()> {
        let (id, claim, expected) = (id.to_owned(), claim_id.to_owned(), expected_updated_at.to_owned());
        self.enqueue_write(None, move |store| async move {
            let change = |_: &[CronJobRecord], job: Option<&CronJobRecord>| {
                let claimed =
                    |job: &&CronJobRecord| job.updated_at == expected && job.run_once_execution.as_ref().is_some_and(|execution| execution.id == claim);
                Ok(job.filter(claimed).map(|job| CronJobRecord { enabled: true, run_once_execution: None, ..job.clone() }))
            };
            store.replace(&id, change).await.map(|_| ())
        })
    }

    pub fn mark_run_once_unconfirmed(&self, id: &str, claim_id: &str) -> Promise<Option<CronJobRecord>> {
        const ERROR: &str = "执行结果未确认；为避免重复操作，未自动重试。请确认结果后再手动启用。 (Execution result unconfirmed; automatic retry disabled.)";
        let (id, claim_id) = (id.to_owned(), claim_id.to_owned());
        self.enqueue_write(None, move |store| async move {
            let change = |_: &[CronJobRecord], job: Option<&CronJobRecord>| {
                let Some(job) = job else { return Ok(None) };
                let started = |claim: &&RunOnceExecution| claim.id == claim_id && claim.status == RunOnceStatus::Started;
                let Some(claim) = job.run_once_execution.as_ref().filter(started) else { return Ok(None) };
                let started_at = claim.started_at.clone();
                let mut next = job.clone();
                next.enabled = false;
                next.run_once_execution = Some(RunOnceExecution { status: RunOnceStatus::Unknown, ..claim.clone() });
                next.last_run_at = Some(started_at.clone());
                next.last_error = Some(ERROR.to_owned());
                next.run_history = with_run(next.run_history, CronRunHistoryEntry { ran_at: started_at, success: false, error: Some(ERROR.to_owned()) });
                Ok(Some(next))
            };
            store.replace(&id, change).await
        })
    }

    /// Recover only proven dead owners. Unknown or live owners remain fenced.
    pub async fn recover_run_once_executions(&self) -> Res<Vec<CronJobRecord>> {
        fn differ(claimed: Option<&String>, current: Option<&String>) -> bool {
            matches!((claimed, current), (Some(claimed), Some(current)) if !claimed.is_empty() && !current.is_empty() && claimed != current)
        }
        let mut recovered = Vec::new();
        for job in self.list().await? {
            let Some(claim) = job.run_once_execution.filter(|claim| claim.status == RunOnceStatus::Started) else { continue };
            let epoch = read_process_epoch(claim.pid).await;
            if differ(claim.machine_id.as_ref(), epoch.machine_id.as_ref()) {
                continue;
            }
            let dead = differ(claim.boot_id.as_ref(), epoch.boot_id.as_ref())
                || differ(claim.process_birth.as_ref(), epoch.process_birth.as_ref())
                || os::probe(claim.pid).is_err_and(|error| error.has_code("ESRCH"));
            if dead && let Some(record) = self.mark_run_once_unconfirmed(&job.id, &claim.id).await? {
                recovered.push(record);
            }
        }
        Ok(recovered)
    }

    fn timezone(&self, requested: Option<&str>) -> String {
        normalize_cron_timezone(requested).unwrap_or_else(|| self.default_timezone.to_string())
    }

    fn enqueue_write<T: Clone + 'static, Fut: Future<Output = Res<T>> + 'static>(
        &self,
        signal: Option<AbortSignal>,
        task: impl FnOnce(Self) -> Fut + 'static,
    ) -> Promise<T> {
        let previous = self.pending_write.borrow().clone();
        let (store, waited) = (self.clone(), previous.clone());
        let run = Promise::start(async move {
            unless_aborted(signal.as_ref(), waited).await?;
            let path = store.store.file_path().to_owned();
            with_file_mutex(&path, move || task(store), FileMutexOptions::signal(signal)).await
        });
        // An aborted waiter settles promptly but cannot let later writes jump past
        // the still-running predecessor; keep that predecessor in the queue tail.
        let tail = run.clone();
        let tail = Promise::start(async move {
            let _ = previous.await;
            let _ = tail.await;
            Ok(())
        });
        *self.pending_write.borrow_mut() = tail;
        run
    }
}

#[cfg(test)]
#[path = "cron_store_tests.rs"]
mod tests;
