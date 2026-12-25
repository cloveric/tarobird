//! `src/gateway/group-schedules.ts`
use std::cell::RefCell;
use std::rc::Rc;

use async_trait::async_trait;
use tb_js::abort::check;
use tb_js::{JsError, Res, Value, obj, time};
use tb_protocol::group_schedules::{GROUP_SCHEDULE_UNREGISTERED, GROUP_SCHEDULES_CAPABILITY, group_schedule_fire_result_schema};
use tb_state::cron_errors::cron_access_denied_error;
use tb_state::cron_store::CronStore;
use tb_state::cron_store_schema::{CronChannel, CronDeliveryMode, CronJobRecord};

use crate::transport::{GatewayTransport, Json};
use tb_runtime::cron_scheduler::{CronExecutionOutcome, CronExecutor};

/// The room no longer accepts this schedule's input: it was archived, the Bot
/// or the schedule's registered creator left it, or it is not a group room.
/// The job is disabled like any schedule whose chat lost authorization.
const ROOM_UNAVAILABLE: [&str; 6] =
    ["bot_forbidden", "bot_deleted", "conversation_archived", "conversation_forbidden", "conversation_not_found", "group_schedule_not_group"];

/// The connection a group firing goes through.
#[async_trait(?Send)]
pub trait ScheduleHub {
    fn supports(&self, capability: &str) -> bool;
    async fn request(&self, method: &str, params: Value) -> Res<Json>;
}

#[async_trait(?Send)]
impl ScheduleHub for GatewayTransport {
    fn supports(&self, capability: &str) -> bool {
        self.supports(capability)
    }
    async fn request(&self, method: &str, params: Value) -> Res<Json> {
        self.request(method, params).await
    }
}

/// Orca parity: an agent-mode schedule in a group room or topic fires as a
/// visible input there. Direct chats, reminders, muted runs, and an older Hub
/// keep the legacy private run.
pub fn is_group_schedule_run(job: &CronJobRecord, hub: &dyn ScheduleHub) -> bool {
    job.channel == CronChannel::Lark
        && job.lark_chat_id.as_deref().is_some_and(|id| id.starts_with("gw_"))
        && job.chat_type == "group"
        && job.delivery_mode != CronDeliveryMode::Notify
        && !job.mute
        && hub.supports(GROUP_SCHEDULES_CAPABILITY)
}

/// Wraps the Gateway's cron executor. A group firing only asks the Hub to post
/// the input; the Bot then answers it through its ordinary room delivery, so
/// the engine never runs inside the scheduler for it.
pub fn with_group_schedule_runs(hub: Rc<dyn ScheduleHub>, cron_store: Rc<RefCell<Option<CronStore>>>, legacy: CronExecutor) -> CronExecutor {
    Rc::new(move |job, signal, lifecycle| {
        if !is_group_schedule_run(&job, &*hub) {
            return legacy(job, signal, lifecycle);
        }
        let (hub, cron_store, legacy) = (hub.clone(), cron_store.clone(), legacy.clone());
        Box::pin(async move {
            let started = lifecycle.as_ref().map(|lifecycle| (lifecycle.defer_timeout_until_started)());
            check(signal.as_ref())?;
            // Admission first: claims a one-shot, or rejects a recurring job that
            // was edited, disabled or removed since this firing was scheduled.
            if let Some(started) = started {
                started().await?;
            }
            check(signal.as_ref())?;
            let store = cron_store.borrow().clone();
            let current = match store.filter(|_| job.run_once) {
                Some(store) => store.get(&job.id).await?,
                None => None,
            };
            let claim = current.and_then(|current| current.run_once_execution);
            if job.run_once && claim.is_none() {
                return Err(JsError::new("schedule_conflict"));
            }
            // Stable for this one firing: a replayed request, or a second worker
            // of the same Bot firing the same minute, returns the input already
            // posted.
            let fire_id = match claim {
                Some(claim) => format!("once:{}", claim.id),
                None => format!("cron:{}:{}", job.updated_at, time::iso(time::now_ms().div_euclid(60_000) * 60_000)),
            };
            // Names the job only; the Hub decides whose post this is from its own
            // record of the App mutation that created or last edited it.
            let fire = obj! {
                "conversationId" ?: job.lark_chat_id.as_deref(),
                "jobId": job.id,
                "fireId": fire_id,
                "prompt": job.prompt,
                "title" ?: job.description.as_deref().filter(|title| !title.is_empty()),
                "locale" ?: job.locale.as_deref().filter(|locale| !locale.is_empty()),
            };
            let posted = hub.request("groupSchedule.fire", fire).await.and_then(|result| group_schedule_fire_result_schema().parse(&result));
            match posted {
                Ok(_) => Ok(Some(CronExecutionOutcome::Completed)),
                // Made in chat, by an older Host, or changed outside the App: the
                // Hub will not attribute it to anyone, so it keeps the private run.
                // The admission above is memoized, so the legacy run does not claim
                // again.
                Err(error) if error.message() == GROUP_SCHEDULE_UNREGISTERED => legacy(job, signal, lifecycle).await,
                Err(error) if ROOM_UNAVAILABLE.contains(&error.message()) => {
                    Err(cron_access_denied_error(Some(&format!("group schedule room unavailable: {}", error.message()))))
                }
                Err(error) => Err(error),
            }
        })
    })
}
