//! Scheduled jobs as the App and the CLI list them.
use std::cell::RefCell;
use std::collections::HashMap;

use tb_js::{Value, obj, time};

use crate::croner::next_run;
use tb_state::cron_store_schema::CronJobRecord;

/// Expression and time zone.
type Schedule = (String, Option<String>);

/// One reading of the job list has one reference time. Never keep the result
/// for a later refresh.
pub struct CronSnapshotter {
    reference: i64,
    next_runs: RefCell<HashMap<Schedule, Option<String>>>,
}

impl Default for CronSnapshotter {
    fn default() -> Self {
        Self::new(time::now_ms())
    }
}

impl CronSnapshotter {
    pub fn new(reference: i64) -> Self {
        Self { reference, next_runs: RefCell::default() }
    }

    fn next_run_at(&self, expression: &str, timezone: Option<&str>) -> Option<String> {
        let key = (expression.to_owned(), timezone.map(str::to_owned));
        if let Some(known) = self.next_runs.borrow().get(&key) {
            return known.clone();
        }
        let next = next_run(expression, timezone, self.reference).ok().flatten().map(time::iso);
        self.next_runs.borrow_mut().insert(key, next.clone());
        next
    }

    /// `CronJobSnapshot`, in which every absent value is `null`.
    pub fn snapshot(&self, job: &CronJobRecord) -> Value {
        let target = job.target_at.as_deref();
        let next = match (job.enabled, job.run_once) {
            (false, _) => None,
            (true, true) => target.map(str::to_owned),
            (true, false) => self.next_run_at(&job.cron_expr, job.timezone.as_deref()),
        };
        let schedule = match target.filter(|target| job.run_once && !target.is_empty()) {
            Some(target) => format!("once {target}"),
            None => job.cron_expr.clone(),
        };
        obj! {
            "id": job.id.as_str(),
            "channel": job.channel.as_str(),
            "kind": if job.run_once { "once" } else { "recurring" },
            "enabled": job.enabled,
            "schedule": schedule,
            "nextRunAt": next,
            "targetAt": target,
            "lastRunAt": job.last_run_at.as_deref(),
            "lastSuccessAt": job.last_success_at.as_deref(),
            "lastError": job.last_error.as_deref(),
            "failureCount": job.failure_count,
            "maxFailures": job.max_failures,
            "timezone": job.timezone.as_deref(),
            "prompt": job.prompt.as_str(),
            "chatId": job.chat_id,
            "userId": job.user_id,
            "larkChatId": job.lark_chat_id.as_deref(),
            "larkThreadId": job.lark_thread_id.as_deref(),
            "larkMessageId": job.lark_message_id.as_deref(),
        }
    }
}
