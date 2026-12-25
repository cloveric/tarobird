//! `src/gateway/schedules.ts`
use std::cell::RefCell;
use std::rc::Rc;

use tb_core_api::ServiceRuntime;
use tb_engine_kit::secret_redaction::redact_secrets;
use tb_js::json::ValueExt;
use tb_js::string::head16;
use tb_js::{Res, Value, bail, json, obj, schema, time, z};
use tb_locale::{Locale, normalize_locale};
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};
use tb_protocol::index::{conversation_schema, id_schema};
use tb_protocol::schedules::schedule_mutation_schema;
use tb_state::cron_store::{CronJobUpdate, CronStore};
use tb_state::cron_store_schema::{CronChannel, CronJobRecord};

use crate::channel::GatewayChannel;
use crate::receipts::{ReceiptResult, Receipts};
use tb_cards::tools::CoreToolContext;
use tb_js::promise::LocalFuture;
use tb_state::cron_store::CronJobInput;

schema! {
    fn list_schema() = z::object([]).strict();
    fn mutate_schema() =
        z::object([("userId", id_schema()), ("locale", tb_locale::locale::locale_schema()), ("mutation", schedule_mutation_schema())]).strict();
}

/// When a job runs next: `createCronSnapshotter()` of
/// `src/runtime/cron-snapshot.ts`, whose returned function measures every job
/// of one listing from the same moment. The value is a time or `null`.
pub type NextRuns = Rc<dyn Fn() -> Box<dyn Fn(&CronJobRecord) -> Value>>;

/// `buildCronInput`
pub type BuildCronInput = Rc<dyn Fn(Value, CoreToolContext) -> LocalFuture<'static, Res<CronJobInput>>>;

/// `runtime.cronRuntime` and what is needed to write and show its jobs.
#[derive(Clone)]
pub struct ScheduleSource {
    /// `None` until the scheduler has started, see `ServiceRuntime.scheduler`.
    pub store: Rc<RefCell<Option<CronStore>>>,
    pub build_input: BuildCronInput,
    pub next_runs: NextRuns,
}

/// App task management uses the worker's existing durable store and scheduler.
/// Historical `lark:gw_` keys are retained; no Feishu transport is involved.
#[derive(Clone)]
pub struct GatewaySchedules {
    runtime: ServiceRuntime,
    channel: GatewayChannel,
    source: ScheduleSource,
    bot_id: String,
    state_dir: String,
    receipts: Receipts,
}

fn failed(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}

impl GatewaySchedules {
    pub fn new(runtime: ServiceRuntime, channel: GatewayChannel, source: ScheduleSource, state_dir: &str, bot_id: &str) -> Self {
        Self { runtime, channel, source, bot_id: bot_id.to_owned(), state_dir: state_dir.to_owned(), receipts: Receipts::new(state_dir) }
    }

    pub async fn call(&self, method: &str, raw: Value) -> Res<Value> {
        let store = self.source.store.borrow().clone();
        let Some(store) = store.filter(|_| self.runtime.scheduler().is_some()) else { return Ok(failed("scheduler_unavailable")) };
        if method == "schedules.list" {
            list_schema().parse(&raw)?;
            return self.list(&store).await;
        }
        let request = mutate_schema().parse(&raw)?;
        let (user_id, mutation) = (request.str_prop("userId").unwrap_or_default().to_owned(), request["mutation"].clone());
        let locale = normalize_locale(request.prop("locale"), Locale::En);
        // Even replays check the Bot's current membership before accessing receipts.
        let asked = self.channel.transport().request("conversation", obj! { "conversationId" ?: mutation.prop("conversationId") }).await?;
        let conversation = conversation_schema().parse(&asked)?;
        if !conversation.arr_prop("botIds").is_some_and(|bots| bots.iter().any(|bot| bot.as_str() == Some(&self.bot_id))) {
            bail!("bot_forbidden");
        }
        let key = format!("schedule:{user_id}:{}", mutation.str_prop("requestId").unwrap_or_default());
        let schedules = self.clone();
        let change = async move { schedules.change(&store, &user_id, locale, &mutation, &conversation).await };
        Ok(match self.receipts.run(&key, change).await? {
            ReceiptResult::Done(result) => result.unwrap_or_default(),
            _ => failed("operation_uncertain"),
        })
    }

    async fn list(&self, store: &CronStore) -> Res<Value> {
        let next_run = (self.source.next_runs)();
        let shown = |job: &CronJobRecord| {
            let conversation_id = job.lark_chat_id.as_deref().filter(|id| id.starts_with("gw_") && job.channel == CronChannel::Lark)?;
            let target_at = job.target_at.as_deref().unwrap_or_default();
            let timing = if job.run_once { json!({ "kind": "once", "at": target_at }) } else { json!({ "kind": "cron", "expression": job.cron_expr }) };
            let title = job.description.clone().filter(|title| !title.is_empty()).unwrap_or_else(|| head16(&job.prompt, 80).to_owned());
            let last_error = job.last_error.as_deref().filter(|error| !error.is_empty()).map(redact_secrets);
            Some(obj! {
                "id": job.id,
                "conversationId": conversation_id,
                "title": title,
                "prompt": job.prompt,
                "timezone": job.timezone.as_deref().unwrap_or("UTC"),
                "timing": timing,
                "validationError" ?: (job.run_once && target_at.is_empty()).then_some("missing_run_time"),
                "sessionMode": job.session_mode,
                "deliveryMode": job.delivery_mode,
                "enabled": job.enabled,
                "updatedAt": job.updated_at,
                "nextRunAt": next_run(job),
                "lastRunAt": job.last_run_at,
                "lastError": last_error,
            })
        };
        let jobs: Vec<Value> = store.list().await?.iter().filter_map(shown).collect();
        Ok(json!({ "jobs": jobs, "schedulerAvailable": true }))
    }

    async fn change(&self, store: &CronStore, user_id: &str, locale: Locale, mutation: &Value, conversation: &Value) -> Res<Value> {
        let action = mutation.str_prop("action").unwrap_or_default();
        let conversation_id = conversation.str_prop("id").unwrap_or_default();
        let group = conversation.str_prop("type") == Some("group");
        let mut input = None;
        if let Some(settings) = mutation.prop("settings").filter(|_| matches!(action, "create" | "update")) {
            let key = build_core_conversation_key(conversation_id, None);
            let timing = &settings["timing"];
            let once = timing.str_prop("kind") == Some("once");
            let payload = obj! {
                "prompt" ?: settings.prop("prompt"),
                "description" ?: settings.prop("title"),
                "timezone" ?: settings.prop("timezone"),
                "sessionMode" ?: settings.prop("sessionMode"),
                "deliveryMode": "agent",
                "at" ?: timing.prop("at").filter(|_| once),
                "cron" ?: timing.prop("expression").filter(|_| !once),
            };
            let context = CoreToolContext {
                state_dir: self.state_dir.clone(),
                chat_id: stable_core_numeric_id(&key),
                user_id: stable_core_numeric_id(&format!("user:gwuser_{user_id}")),
                chat_type: Some(if group { "group" } else { "private" }.to_owned()),
                conversation_key: Some(key),
                lark_chat_id: Some(conversation_id.to_owned()),
                locale,
                scheduler: None,
                message_thread_id: None,
                lark_thread_id: None,
                lark_message_id: None,
                instance_name: None,
                update_id: None,
            };
            match (self.source.build_input)(payload, context).await {
                Ok(built) => input = Some(built),
                Err(_) => return Ok(failed("invalid_schedule")),
            }
        }
        let (mut created, mut edited_enabled) = (None, None);
        if action == "create" {
            created = Some(store.add(input.unwrap_or_default()).await?.id);
        } else {
            let old = store.get(mutation.str_prop("id").unwrap_or_default()).await?;
            let Some(old) = old.filter(|old| old.channel == CronChannel::Lark && old.lark_chat_id.as_deref() == Some(conversation_id)) else {
                return Ok(failed("schedule_not_found"));
            };
            if action == "update" && group {
                edited_enabled = Some(old.enabled);
            }
            let expected = mutation.str_prop("expectedUpdatedAt");
            if Some(old.updated_at.as_str()) != expected {
                return Ok(failed("schedule_conflict"));
            }
            let enabled = mutation.bool_prop("enabled");
            if action == "enabled" && enabled == Some(true) && old.run_once {
                let target = old.target_at.as_deref().filter(|target| !target.is_empty());
                if target.is_none_or(|target| time::parse(target).is_some_and(|at| at <= time::now_ms())) {
                    return Ok(failed("invalid_schedule"));
                }
            }
            let changed = match (action, input) {
                ("remove", _) => store.remove(&old.id, expected).await.map(drop),
                ("enabled", _) => store.update(&old.id, CronJobUpdate { enabled, ..CronJobUpdate::default() }, expected).await.map(drop),
                (_, input) => {
                    let input = input.unwrap_or_default();
                    let patch = CronJobUpdate {
                        prompt: Some(input.prompt),
                        description: input.description.map(Some),
                        cron_expr: Some(input.cron_expr),
                        timezone: input.timezone,
                        run_once: Some(input.run_once.unwrap_or(false)),
                        target_at: Some(input.target_at),
                        session_mode: input.session_mode,
                        ..CronJobUpdate::default()
                    };
                    store.update(&old.id, patch, expected).await.map(drop)
                }
            };
            match changed {
                Err(error) if error.message() == "schedule_conflict" => return Ok(failed("schedule_conflict")),
                changed => changed?,
            }
        }
        if let Some(scheduler) = self.runtime.scheduler() {
            scheduler.refresh().await?;
        }
        // The Hub records an App-created group task by this id (`group_schedules`).
        Ok(obj! { "ok": true, "id" ?: created.filter(|id| !id.is_empty()), "enabled" ?: edited_enabled })
    }
}
