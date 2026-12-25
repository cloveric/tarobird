//! `src/gateway/schedules.ts` and `src/gateway/group-schedules.ts`: the parts
//! of `tests/gateway-schedules.test.ts` and
//! `tests/gateway-group-schedules.test.ts` that need neither the Hub's store
//! nor the running scheduler; both tests run whole with the service.
mod calls_support;
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use calls_support::{Connected, Temp, same};
use support::{message, run};
use tb_cards::tools::cron_add_tool::build_cron_input;
use tb_core_api::{Scheduler, ServiceRuntime};
use tb_gateway::group_schedules::{ScheduleHub, with_group_schedule_runs};
use tb_gateway::schedules::{GatewaySchedules, ScheduleSource};
use tb_gateway::transport::Json;
use tb_js::json::ValueExt;
use tb_js::{AbortController, JsError, Promise, Res, Value, json, time};
use tb_locale::Locale;
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};
use tb_protocol::schedules::scheduled_task_schema;
use tb_runtime::cron_scheduler::{CronExecutionLifecycle, CronExecutionOutcome, CronExecutor};
use tb_state::cron_errors::is_cron_access_denied_error;
use tb_state::cron_store::{CronJobInput, CronRunResult, CronStore, RunOnceTrigger};
use tb_state::cron_store_schema::{CronChannel, CronDeliveryMode, CronJobRecord, CronSessionMode};

#[derive(Default)]
struct Refreshed(Cell<usize>);

#[async_trait(?Send)]
impl Scheduler for Refreshed {
    async fn refresh(&self) -> Res {
        self.0.set(self.0.get() + 1);
        Ok(())
    }
    async fn run_job_now(&self, _: &str) -> Res<bool> {
        unreachable!()
    }
}

struct Fixture {
    hub: Connected,
    store: CronStore,
    scheduler: Rc<Refreshed>,
    runtime: ServiceRuntime,
    source: ScheduleSource,
    schedules: GatewaySchedules,
}

impl Fixture {
    async fn new() -> Self {
        let hub = Connected::new("codex", &[], |method, params| {
            assert_eq!(method, "conversation");
            let id = params.str_prop("conversationId").unwrap();
            let (kind, bot) = (if id == "gw_group" { "group" } else { "direct" }, if id == "gw_other" { "beta" } else { "bot" });
            Some(json!({ "id": id, "type": kind, "title": "Results", "ownerId": "owner", "botIds": [bot], "archived": false, "createdAt": 1 }))
        })
        .await;
        let store = CronStore::new(hub.state(), Some("UTC"));
        let source = ScheduleSource {
            store: Rc::new(RefCell::new(Some(store.clone()))),
            build_input: Rc::new(|payload, context| {
                assert_eq!(context.locale, Locale::Zh);
                assert_eq!(payload["deliveryMode"], "agent");
                Box::pin(async move { build_cron_input(&payload, &context).await })
            }),
            next_runs: Rc::new(|| {
                Box::new(|job| if job.enabled && job.target_at.is_none() && job.run_once { Value::Null } else { "2030-01-01T00:00:00.000Z".into() })
            }),
        };
        let (runtime, scheduler) = (ServiceRuntime::new(None), Rc::new(Refreshed::default()));
        runtime.scheduler.replace(Some(scheduler.clone()));
        let schedules = GatewaySchedules::new(runtime.clone(), hub.channel.clone(), source.clone(), hub.state(), "bot");
        Self { hub, store, scheduler, runtime, source, schedules }
    }

    async fn mutate(&self, mutation: Value) -> Res<Value> {
        self.schedules.call("schedules.mutate", json!({ "userId": "owner", "locale": "zh", "mutation": mutation })).await
    }

    async fn done(&self, mutation: Value) -> Value {
        self.mutate(mutation).await.unwrap()
    }

    async fn only_job(&self) -> CronJobRecord {
        let jobs = self.store.list().await.unwrap();
        assert_eq!(jobs.len(), 1);
        jobs[0].clone()
    }
}

fn settings(title: &str, timing: Value) -> Value {
    json!({ "title": title, "prompt": "Summarize progress", "timezone": "Asia/Shanghai", "timing": timing, "sessionMode": "new_per_run" })
}

fn daily(title: &str) -> Value {
    settings(title, json!({ "kind": "cron", "expression": "0 9 * * 1-5" }))
}

fn create(request: &str, conversation: &str, settings: Value) -> Value {
    json!({ "action": "create", "conversationId": conversation, "requestId": request, "settings": settings })
}

fn existing(job: &CronJobRecord, request: &str, more: Value) -> Value {
    let mut mutation = json!({ "id": job.id, "conversationId": job.lark_chat_id, "expectedUpdatedAt": job.updated_at, "requestId": request });
    mutation.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    mutation
}

fn failed(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}

fn reminder(conversation: &str) -> CronJobInput {
    CronJobInput {
        channel: Some(CronChannel::Lark),
        chat_id: 1,
        user_id: 2,
        lark_chat_id: Some(conversation.into()),
        cron_expr: "0 9 * * *".into(),
        prompt: "Keep this reminder".into(),
        ..CronJobInput::default()
    }
}

#[test]
fn mutations_are_authorized_durable_and_replay_safe() {
    run(async {
        let fixture = Fixture::new().await;
        assert_eq!(message(&fixture.mutate(create("wrong_bot", "gw_other", daily("Daily"))).await.unwrap_err()), "bot_forbidden");
        let mut zone = daily("Daily");
        zone["timezone"] = "invalid/zone".into();
        assert_eq!(fixture.done(create("bad_tz", "gw_results", zone)).await, failed("invalid_schedule"));
        let six = settings("Daily", json!({ "kind": "cron", "expression": "* * * * * *" }));
        assert_eq!(fixture.done(create("bad_cron", "gw_results", six)).await, failed("invalid_schedule"));
        assert_eq!(fixture.scheduler.0.get(), 0);
        let first = fixture.done(create("create_daily", "gw_results", daily("Daily"))).await;
        let mut job = fixture.only_job().await;
        same(&first, &json!({ "ok": true, "id": job.id }), "create");
        same(&fixture.done(create("create_daily", "gw_results", daily("Daily"))).await, &first, "replay");
        fixture.only_job().await;
        assert_eq!(fixture.scheduler.0.get(), 1);
        let key = build_core_conversation_key("gw_results", None);
        assert_eq!((job.chat_id, job.user_id), (stable_core_numeric_id(&key), stable_core_numeric_id("user:gwuser_owner")));
        assert_eq!((job.conversation_key.as_deref(), job.chat_type.as_str(), job.timezone.as_deref()), (Some(key.as_str()), "private", Some("Asia/Shanghai")));
        assert_eq!((job.delivery_mode, job.session_mode), (CronDeliveryMode::Agent, CronSessionMode::NewPerRun));

        let stale = job.clone();
        let updated = fixture.done(existing(&job, "edit_daily", json!({ "action": "update", "settings": daily("Updated") }))).await;
        same(&updated, &json!({ "ok": true }), "update");
        let pause = json!({ "action": "enabled", "enabled": false });
        assert_eq!(fixture.done(existing(&stale, "stale_pause", pause.clone())).await, failed("schedule_conflict"));
        job = fixture.only_job().await;
        assert_eq!(job.description.as_deref(), Some("Updated"));
        let request = existing(&job, "pause_daily", pause);
        for _ in 0..2 {
            assert_eq!(fixture.done(request.clone()).await, json!({ "ok": true }));
        }
        assert!(!fixture.only_job().await.enabled);
        // Another conversation cannot reach the job by its id.
        job = fixture.only_job().await;
        let mut elsewhere = existing(&job, "elsewhere", json!({ "action": "remove" }));
        elsewhere["conversationId"] = "gw_second".into();
        assert_eq!(fixture.done(elsewhere).await, failed("schedule_not_found"));
        assert_eq!(fixture.done(existing(&job, "remove_daily", json!({ "action": "remove" }))).await, json!({ "ok": true }));
        assert!(fixture.store.list().await.unwrap().is_empty());
        let unknown = existing(&job, "unknown", json!({ "action": "remove", "extra": 1 }));
        assert!(fixture.mutate(unknown).await.unwrap_err().is("ZodError"));
    });
}

#[test]
fn an_edited_group_task_says_whether_it_is_on() {
    run(async {
        let fixture = Fixture::new().await;
        fixture.done(create("group", "gw_group", daily("Group"))).await;
        let job = fixture.only_job().await;
        assert_eq!(job.chat_type, "group");
        let edited = fixture.done(existing(&job, "edit", json!({ "action": "update", "settings": daily("Edited") }))).await;
        same(&edited, &json!({ "ok": true, "enabled": true }), "edit");
    });
}

#[test]
fn one_time_tasks_without_a_time_stay_visible_and_repairable() {
    run(async {
        let fixture = Fixture::new().await;
        let healthy = fixture.store.add(reminder("gw_results")).await.unwrap();
        let invalid = CronJobInput { description: Some("Missing time".into()), run_once: Some(true), ..reminder("gw_results") };
        let invalid = fixture.store.add(invalid).await.unwrap();
        fixture.store.add(CronJobInput { channel: Some(CronChannel::Telegram), ..reminder("gw_results") }).await.unwrap();
        fixture.store.add(reminder("oc_elsewhere")).await.unwrap();
        let file = format!("{}/cron-jobs.json", fixture.hub.state());
        let before = std::fs::read(&file).unwrap();
        let list = fixture.schedules.call("schedules.list", json!({})).await.unwrap();
        assert!(list["jobs"].as_array().unwrap().iter().all(|job| scheduled_task_schema().accepts(job)));
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert_eq!(list["jobs"].as_array().unwrap().len(), 2);
        let expected = json!({
            "id": invalid.id, "conversationId": "gw_results", "title": "Missing time", "prompt": "Keep this reminder", "timezone": "UTC",
            "timing": { "kind": "once", "at": "" }, "validationError": "missing_run_time", "sessionMode": invalid.session_mode,
            "deliveryMode": invalid.delivery_mode, "enabled": true, "updatedAt": invalid.updated_at, "nextRunAt": null, "lastRunAt": null, "lastError": null,
        });
        same(&list["jobs"][1], &expected, "invalid");
        same(&list["jobs"][0]["timing"], &json!({ "kind": "cron", "expression": "0 9 * * *" }), "healthy");
        assert_eq!((&list["jobs"][0]["title"], &list["jobs"][0]["nextRunAt"]), (&json!("Keep this reminder"), &json!("2030-01-01T00:00:00.000Z")));

        let enable = |enabled: bool| json!({ "action": "enabled", "enabled": enabled });
        assert_eq!(fixture.done(existing(&invalid, "invalid_enable", enable(true))).await, failed("invalid_schedule"));
        assert_eq!(fixture.done(existing(&invalid, "invalid_pause", enable(false))).await, json!({ "ok": true }));
        let once = |at: &str| json!({ "action": "update", "settings": settings("Repaired", json!({ "kind": "once", "at": at })) });
        let paused = fixture.store.get(&invalid.id).await.unwrap().unwrap();
        assert!(fixture.mutate(existing(&paused, "invalid_edit", once(""))).await.is_err());
        let at = time::iso(time::now_ms() + 86_400_000);
        assert_eq!(fixture.done(existing(&paused, "repair_time", once(&at))).await, json!({ "ok": true }));
        let repaired = fixture.store.get(&invalid.id).await.unwrap().unwrap();
        assert_eq!((repaired.target_at.as_deref(), repaired.run_once), (Some(at.as_str()), true));
        let list = fixture.schedules.call("schedules.list", json!({})).await.unwrap();
        assert!(list["jobs"][1].prop("validationError").is_none());
        assert_eq!(fixture.done(existing(&repaired, "remove_repaired", json!({ "action": "remove" }))).await, json!({ "ok": true }));
        assert_eq!(fixture.store.get(&healthy.id).await.unwrap().unwrap(), healthy);
    });
}

#[test]
fn a_listed_error_shows_no_secret_and_nothing_works_without_a_scheduler() {
    run(async {
        let fixture = Fixture::new().await;
        let job = fixture.store.add(reminder("gw_results")).await.unwrap();
        let result = CronRunResult { error: Some("failed with Bearer fixture-token".into()), ran_at: time::iso(1_000), ..CronRunResult::default() };
        fixture.store.record_run(&job.id, result, None).await.unwrap();
        let list = fixture.schedules.call("schedules.list", json!({})).await.unwrap();
        assert_eq!(list["jobs"][0]["lastError"], "failed with Bearer [redacted]");
        assert_eq!(list["jobs"][0]["lastRunAt"], "1970-01-01T00:00:01.000Z");
        assert!(fixture.schedules.call("schedules.list", json!({ "extra": 1 })).await.is_err());
        fixture.source.store.replace(None);
        assert_eq!(fixture.schedules.call("schedules.list", json!({})).await.unwrap(), failed("scheduler_unavailable"));
        fixture.source.store.replace(Some(fixture.store.clone()));
        fixture.runtime.scheduler.replace(None);
        assert_eq!(fixture.done(create("late", "gw_results", daily("Late"))).await, failed("scheduler_unavailable"));
    });
}

// Runs in group rooms.

struct Room {
    supports: Cell<bool>,
    answer: RefCell<Result<Value, &'static str>>,
    fired: RefCell<Vec<Value>>,
    order: Rc<RefCell<Vec<&'static str>>>,
}

#[async_trait(?Send)]
impl ScheduleHub for Room {
    fn supports(&self, capability: &str) -> bool {
        assert_eq!(capability, tb_protocol::group_schedules::GROUP_SCHEDULES_CAPABILITY);
        self.supports.get()
    }
    async fn request(&self, method: &str, params: Value) -> Res<Json> {
        assert_eq!(method, "groupSchedule.fire");
        self.order.borrow_mut().push("fire");
        self.fired.borrow_mut().push(params);
        self.answer.borrow().clone().map(Json::from).map_err(JsError::new)
    }
}

struct Runs {
    temp: Temp,
    store: CronStore,
    room: Rc<Room>,
    /// Runs of the legacy executor.
    private: Rc<RefCell<Vec<String>>>,
    execute: CronExecutor,
}

impl Runs {
    fn new() -> Self {
        let temp = Temp::new();
        let store = CronStore::new(&temp.0, Some("UTC"));
        let posted = json!({ "messageId": "msg_posted", "duplicate": false });
        let room = Rc::new(Room { supports: Cell::new(true), answer: RefCell::new(Ok(posted)), fired: RefCell::default(), order: Rc::default() });
        let private = Rc::<RefCell<Vec<String>>>::default();
        let ran = private.clone();
        let legacy: CronExecutor = Rc::new(move |job, _, _| {
            ran.borrow_mut().push(job.prompt);
            Box::pin(async { Ok(Some(CronExecutionOutcome::ReminderSent)) })
        });
        let execute = with_group_schedule_runs(room.clone(), Rc::new(RefCell::new(Some(store.clone()))), legacy);
        Self { temp, store, room, private, execute }
    }

    fn answering(&self, answer: Result<Value, &'static str>) {
        *self.room.answer.borrow_mut() = answer;
    }

    async fn job(&self, more: CronJobInput) -> CronJobRecord {
        let delivery_mode = more.delivery_mode.or(Some(CronDeliveryMode::Agent));
        let input =
            CronJobInput { chat_type: Some("group".into()), delivery_mode, description: Some("Daily digest".into()), locale: Some("en".into()), ..more };
        self.store.add(input).await.unwrap()
    }

    /// Admission that is noted, or refused.
    fn lifecycle(&self, admitted: Res) -> CronExecutionLifecycle {
        let order = self.room.order.clone();
        CronExecutionLifecycle {
            defer_timeout_until_started: Rc::new(move || {
                order.borrow_mut().push("defer");
                let (order, admitted) = (order.clone(), admitted.clone());
                Rc::new(move || {
                    order.borrow_mut().push("admit");
                    let admitted = admitted.clone();
                    Promise::start(async move { admitted })
                })
            }),
        }
    }
}

#[test]
fn a_group_firing_only_posts_its_input_after_admission() {
    run(async {
        let runs = Runs::new();
        let job = runs.job(reminder("gw_room")).await;
        let outcome = (runs.execute)(job.clone(), None, Some(runs.lifecycle(Ok(())))).await.unwrap();
        assert_eq!(outcome, Some(CronExecutionOutcome::Completed));
        assert_eq!(*runs.room.order.borrow(), ["defer", "admit", "fire"]);
        let fired = runs.room.fired.borrow()[0].clone();
        let fire_id = fired.str_prop("fireId").unwrap().to_owned();
        let minute = fire_id.strip_prefix(&format!("cron:{}:", job.updated_at)).unwrap();
        assert!(minute.ends_with(":00.000Z") && (time::now_ms() - time::parse(minute).unwrap()) < 120_000, "{fire_id}");
        let expected = json!({
            "conversationId": "gw_room", "jobId": job.id, "fireId": fire_id, "prompt": "Keep this reminder", "title": "Daily digest", "locale": "en",
        });
        same(&fired, &expected, "fire");
        assert!(runs.private.borrow().is_empty());
        // Not admitted, or stopped: nothing is posted.
        let refused = (runs.execute)(job.clone(), None, Some(runs.lifecycle(Err(JsError::new("schedule_conflict"))))).await;
        assert_eq!(message(&refused.unwrap_err()), "schedule_conflict");
        let stop = AbortController::new();
        stop.abort();
        assert!((runs.execute)(job, Some(stop.signal()), None).await.is_err());
        assert_eq!(runs.room.fired.borrow().len(), 1);
    });
}

#[test]
fn a_one_time_firing_is_named_by_its_claim() {
    run(async {
        let runs = Runs::new();
        let at = time::iso(time::now_ms() + 3_600_000);
        let job = runs.job(CronJobInput { run_once: Some(true), target_at: Some(at), ..reminder("gw_room") }).await;
        assert_eq!(message(&(runs.execute)(job.clone(), None, None).await.unwrap_err()), "schedule_conflict");
        let claimed = runs.store.claim_run_once(&job.id, &job.updated_at, RunOnceTrigger::Manual, None).await.unwrap();
        (runs.execute)(job, None, None).await.unwrap();
        assert_eq!(runs.room.fired.borrow()[0]["fireId"], format!("once:{}", claimed.run_once_execution.unwrap().id));
        assert!(!runs.temp.names("").is_empty());
    });
}

#[test]
fn everything_else_keeps_the_private_run() {
    run(async {
        let runs = Runs::new();
        let direct = CronJobInput { chat_type: Some("private".into()), ..reminder("gw_room") };
        let mut jobs = vec![runs.store.add(direct).await.unwrap()];
        for more in [
            CronJobInput { mute: Some(true), ..reminder("gw_room") },
            CronJobInput { delivery_mode: Some(CronDeliveryMode::Notify), ..reminder("gw_room") },
            reminder("oc_elsewhere"),
        ] {
            jobs.push(runs.job(more).await);
        }
        for job in jobs {
            assert_eq!((runs.execute)(job, None, None).await.unwrap(), Some(CronExecutionOutcome::ReminderSent));
        }
        let job = runs.job(reminder("gw_room")).await;
        runs.room.supports.set(false);
        (runs.execute)(job.clone(), None, None).await.unwrap();
        assert!(runs.room.fired.borrow().is_empty());
        runs.room.supports.set(true);
        // A task that the App did not register is not posted under a name.
        runs.answering(Err("group_schedule_unregistered"));
        (runs.execute)(job.clone(), None, None).await.unwrap();
        assert_eq!((runs.private.borrow().len(), runs.room.fired.borrow().len()), (6, 1));
        // A room that is gone disables the job; a busy one is tried again.
        for error in ["bot_forbidden", "conversation_archived", "conversation_forbidden"] {
            runs.answering(Err(error));
            let failed = (runs.execute)(job.clone(), None, None).await.unwrap_err();
            assert!(is_cron_access_denied_error(&failed));
            assert_eq!(message(&failed), format!("group schedule room unavailable: {error}"));
        }
        runs.answering(Err("group_discussion_active"));
        let busy = (runs.execute)(job.clone(), None, None).await.unwrap_err();
        assert!(!is_cron_access_denied_error(&busy) && message(&busy) == "group_discussion_active");
        // An answer that is not a receipt proves nothing.
        runs.answering(Ok(json!({ "messageId": "msg_posted" })));
        assert!((runs.execute)(job, None, None).await.unwrap_err().is("ZodError"));
        assert_eq!(runs.private.borrow().len(), 6);
    });
}
