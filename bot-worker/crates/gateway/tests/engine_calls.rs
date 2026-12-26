//! `tests/gateway-engine-tasks.test.ts`, `tests/gateway-engine-quota.test.ts`,
//! the worker part of `tests/claude-isolated-answer.test.ts`,
//! `tests/gateway-context-usage.test.ts`, `tests/gateway-operations.test.ts`,
//! the Gateway part of `tests/pi-session-controls.test.ts` and the stop of one
//! Teamwork input. What `Bridge` itself promises is tested with `Bridge`.
mod calls_support;
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use calls_support::{Connected, Temp, same, settle, steerable};
use support::{message, run, until};
use tb_core_api::{ActiveRun, Bridge, ControlScope, ConversationScope, CoreBridge, ServiceRuntime, TurnInput, TurnResponse};
use tb_engine_api::{
    AdapterUsage, ContextUsage, ControlOutcome, Engine, EngineTask, ExternalSession, IsolatedAnswerInput, IsolatedAnswerResult, QuotaOptions, QuotaResult,
    StopBackground, StopBackgroundResult, TaskControlResult, TaskSnapshot, TaskStatus,
};
use tb_engine_kit::account_quota::unavailable_quota;
use tb_engine_kit::task_input::bind_engine_task;
use tb_gateway::channel::TeamworkTurn;
use tb_gateway::context_usage::GatewayContextUsage;
use tb_gateway::engine_quota::{EngineQuotaOptions, GatewayEngineQuota};
use tb_gateway::engine_tasks::GatewayEngineTasks;
use tb_gateway::isolated_answer::{GatewayIsolatedAnswers, ISOLATED_CHAT_INSTRUCTIONS, IsolatedAnswerOptions};
use tb_gateway::operations::{GatewayMaintenance, GatewayOperations, OperationReports};
use tb_gateway::pi_session::GatewayPiSession;
use tb_gateway::teamwork_stop::{GatewayTeamworkStop, TeamworkChannel, gateway_teamwork_input_status};
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{AbortController, Deferred, JsError, Promise, Res, Value, json, obj, time};
use tb_state::session_store::{SessionRecord, SessionStore};

/// A bridge that answers from its fields and counts.
#[derive(Default)]
struct Fake {
    tasks: RefCell<TaskSnapshot>,
    /// The snapshots of the next reads, before `tasks`.
    next_tasks: RefCell<Vec<TaskSnapshot>>,
    detail: RefCell<Option<Value>>,
    listed: RefCell<Vec<String>>,
    stopped: RefCell<Vec<(String, String, Option<String>)>>,
    recovered: RefCell<Vec<String>>,
    control: RefCell<Option<Res<TaskControlResult>>>,
    background: RefCell<Option<StopBackgroundResult>>,
    usage: RefCell<Option<Res<Option<ContextUsage>>>>,
    usage_asked: RefCell<Vec<(Option<String>, bool)>>,
    pi: RefCell<Option<Value>>,
    changed: RefCell<Vec<Value>>,
    change: RefCell<Option<Rc<dyn Fn() -> Res<Value>>>>,
    isolated: RefCell<Option<Rc<dyn Fn(IsolatedAnswerInput) -> LocalFuture<'static, Res<IsolatedAnswerResult>>>>>,
    external: Vec<ExternalSession>,
}

fn accepted() -> TaskControlResult {
    TaskControlResult { outcome: ControlOutcome::Accepted, reason: None }
}

impl Fake {
    fn control(&self) -> Res<TaskControlResult> {
        self.control.borrow().clone().unwrap_or_else(|| Ok(accepted()))
    }
}

#[async_trait(?Send)]
impl CoreBridge for Fake {
    async fn handle_authorized_message(&self, _: TurnInput) -> Res<TurnResponse> {
        panic!("a foreground turn was started")
    }
    async fn list_tasks(&self, _: i64, conversation_key: &str) -> Res<TaskSnapshot> {
        self.listed.borrow_mut().push(conversation_key.to_owned());
        let mut next = self.next_tasks.borrow_mut();
        Ok(if next.is_empty() { self.tasks.borrow().clone() } else { next.remove(0) })
    }
    async fn get_task_detail(&self, _: i64, _: &str, _: &str) -> Res<Option<Value>> {
        Ok(self.detail.borrow().clone())
    }
    async fn stop_task(&self, scope: ControlScope, task_id: &str, source_input_id: Option<&str>) -> Res<TaskControlResult> {
        assert!(scope.is_current_session.unwrap()().await?);
        self.stopped.borrow_mut().push((scope.conversation_key, task_id.to_owned(), source_input_id.map(str::to_owned)));
        self.control()
    }
    async fn recover_session(&self, _: ControlScope, token: &str) -> Res<TaskControlResult> {
        self.recovered.borrow_mut().push(token.to_owned());
        self.control()
    }
    async fn stop_background_work(&self, _: i64, _: &str, options: StopBackground) -> Res<StopBackgroundResult> {
        assert_eq!(options.scope, Some("swarm"));
        Ok(self.background.borrow().clone().unwrap_or_default())
    }
    async fn get_context_usage(&self, scope: ConversationScope, workspace: Option<&str>, passive: bool) -> Res<Option<ContextUsage>> {
        assert!(workspace.is_none());
        self.usage_asked.borrow_mut().push((scope.conversation_key, passive));
        self.usage.borrow().clone().unwrap_or(Ok(None))
    }
    async fn get_pi_session(&self, _: ControlScope) -> Res<Value> {
        Ok(self.pi.borrow().clone().unwrap_or_else(|| json!({ "supported": true })))
    }
    async fn change_pi_session(&self, _: ControlScope, change: Value) -> Res<Value> {
        self.changed.borrow_mut().push(change);
        let answer = self.change.borrow().clone();
        answer.map_or_else(|| Ok(json!({ "outcome": "accepted" })), |answer| answer())
    }
    fn answer_isolated(&self, input: IsolatedAnswerInput) -> Option<LocalFuture<'static, Res<IsolatedAnswerResult>>> {
        let answer = self.isolated.borrow().clone();
        answer.map(|answer| answer(input))
    }
    async fn list_external_sessions(&self, _: Option<&str>, _: Option<usize>) -> Res<Vec<ExternalSession>> {
        Ok(self.external.clone())
    }
}

async fn hub(capabilities: &'static [&'static str]) -> Connected {
    Connected::new("codex", capabilities, |method, _| match method {
        "pi.session.authorize" => Some(json!({ "allowed": true })),
        _ => Some(Value::Null),
    })
    .await
}

fn stop_request() -> Value {
    json!({ "conversationId": "chat", "userId": "owner", "taskId": "opaque_task", "requestId": "request" })
}

fn with(mut request: Value, key: &str, value: impl Into<Value>) -> Value {
    request[key] = value.into();
    request
}

fn stale() -> Value {
    json!({ "outcome": "rejected", "reason": "stale" })
}

fn unknown() -> Value {
    json!({ "outcome": "unknown", "reason": "uncertain" })
}

#[test]
fn lists_tasks_only_for_the_bound_conversation() {
    run(async {
        let (hub, bridge) = (hub(&[]).await, Rc::new(Fake::default()));
        bridge.tasks.borrow_mut().supported = true;
        let tasks = GatewayEngineTasks::new(bridge.clone(), hub.channel.clone(), hub.state());
        let list = || tasks.call("tasks.list", json!({ "conversationId": "chat" }));
        let nothing = json!({ "supported": true, "tasks": [] });
        same(&list().await.unwrap(), &nothing, "bound");
        assert_eq!(*bridge.listed.borrow(), ["lark:chat"]);
        steerable(&hub.channel, &[false]);
        same(&list().await.unwrap(), &nothing, "unbound");
        assert_eq!(bridge.listed.borrow().len(), 1);
        // The binding changes while the engine answers.
        steerable(&hub.channel, &[true, false]);
        bridge.tasks.borrow_mut().supported = false;
        same(&list().await.unwrap(), &nothing, "changed");
        steerable(&hub.channel, &[true]);
        same(&list().await.unwrap(), &json!({ "supported": false, "tasks": [] }), "an engine without tasks");
        steerable(&hub.channel, &[true, false]);
        bridge.detail.replace(Some(json!({ "id": "secret" })));
        let detail = tasks.call("tasks.detail", json!({ "conversationId": "chat", "taskId": "one" })).await.unwrap();
        same(&detail, &json!({ "supported": true, "detail": null }), "detail");
        assert_eq!(message(&tasks.call("tasks.other", json!({})).await.unwrap_err()), "unsupported_task_operation");
    });
}

#[test]
fn stops_a_task_once_for_all_devices_and_restarts() {
    run(async {
        let (hub, bridge) = (hub(&[]).await, Rc::new(Fake::default()));
        let create = || GatewayEngineTasks::new(bridge.clone(), hub.channel.clone(), hub.state());
        let tasks = create();
        let both = tokio::join!(tasks.call("tasks.stop", stop_request()), tasks.call("tasks.stop", stop_request()));
        let done = json!({ "outcome": "accepted" });
        assert_eq!((both.0.unwrap(), both.1.unwrap()), (done.clone(), done.clone()));
        assert_eq!(create().call("tasks.stop", stop_request()).await.unwrap(), done);
        // Another task or conversation under the same request id is not stopped.
        assert_eq!(tasks.call("tasks.stop", with(stop_request(), "taskId", "other")).await.unwrap(), stale());
        assert_eq!(tasks.call("tasks.stop", with(stop_request(), "conversationId", "other")).await.unwrap(), stale());
        assert_eq!(*bridge.stopped.borrow(), [("lark:chat".to_owned(), "opaque_task".to_owned(), None)]);
        // Neither is anything in a conversation whose binding changed.
        steerable(&hub.channel, &[false]);
        assert_eq!(tasks.call("tasks.stop", with(stop_request(), "requestId", "new")).await.unwrap(), stale());
        assert_eq!(bridge.stopped.borrow().len(), 1);
    });
}

#[test]
fn an_uncertain_stop_stays_uncertain() {
    run(async {
        let (hub, bridge) = (hub(&[]).await, Rc::new(Fake::default()));
        bridge.control.replace(Some(Err(JsError::new("lost receipt"))));
        for _ in 0..2 {
            let tasks = GatewayEngineTasks::new(bridge.clone(), hub.channel.clone(), hub.state());
            assert_eq!(tasks.call("tasks.stop", stop_request()).await.unwrap(), unknown());
        }
        assert_eq!(bridge.stopped.borrow().len(), 1);
    });
}

#[test]
fn recovers_a_session_at_most_once() {
    run(async {
        let (hub, bridge) = (hub(&[]).await, Rc::new(Fake::default()));
        let tasks = GatewayEngineTasks::new(bridge.clone(), hub.channel.clone(), hub.state());
        let request = json!({ "conversationId": "chat", "userId": "owner", "token": "fence", "requestId": "recover" });
        for _ in 0..2 {
            assert_eq!(tasks.call("tasks.recover", request.clone()).await.unwrap()["outcome"], "accepted");
        }
        assert_eq!(tasks.call("tasks.recover", with(request.clone(), "token", "new_fence")).await.unwrap(), stale());
        steerable(&hub.channel, &[false]);
        assert_eq!(tasks.call("tasks.recover", with(request, "requestId", "new")).await.unwrap(), stale());
        assert_eq!(*bridge.recovered.borrow(), ["fence"]);
    });
}

#[test]
fn a_stopped_swarm_is_reported_in_the_conversation() {
    run(async {
        let (hub, bridge) = (hub(&[]).await, Rc::new(Fake::default()));
        let tasks = GatewayEngineTasks::new(bridge.clone(), hub.channel.clone(), hub.state());
        let swarm = |request: &str| tasks.call("tasks.stop", with(with(stop_request(), "taskId", "swarm"), "requestId", request));
        assert_eq!(swarm("one").await.unwrap(), stale());
        assert!(hub.asked("message.send").is_empty());
        bridge.background.replace(Some(StopBackgroundResult { stopped: true, summary: Some("Stopped 3 members".into()) }));
        assert_eq!(swarm("two").await.unwrap(), json!({ "outcome": "accepted" }));
        let sent: Vec<String> =
            hub.requests.borrow().iter().map(|(_, params)| json::stringify(params)).filter(|text| text.contains("Stopped 3 members")).collect();
        assert_eq!(sent.len(), 1, "{:?}", hub.requests.borrow());
        assert!(sent[0].contains(r#""conversationId":"chat""#), "{sent:?}");
    });
}

fn swarm() -> Value {
    json!({
        "supported": true,
        "tasks": [{
            "id": "sw_1234", "label": "auth-fix", "kind": "subagent", "mode": "background", "status": "done", "canStop": false, "updatedAt": 1700000000000_i64,
            "owner": "bound", "role": "worker", "swarmState": "done", "model": "gemini-4-neon", "helper": false,
        }],
        "swarm": {
            "active": false, "title": "Finished swarm", "source": "files",
            "members": [{ "name": "auth-fix", "role": "worker", "state": "done", "model": "gemini-4-neon", "updatedAt": 1700000000000_i64 }],
            "posts": [], "updatedAt": 1700000000000_i64,
        },
    })
}

#[test]
fn older_hubs_get_no_swarm_fields() {
    run(async {
        let bridge = Rc::new(Fake::default());
        bridge.tasks.replace(serde_json::from_value(swarm()).unwrap());
        let list = async |capabilities| {
            let hub = hub(capabilities).await;
            GatewayEngineTasks::new(bridge.clone(), hub.channel.clone(), hub.state()).call("tasks.list", json!({ "conversationId": "chat" })).await.unwrap()
        };
        let plain = json!({ "supported": true, "tasks": [{
            "id": "sw_1234", "label": "auth-fix", "kind": "subagent", "mode": "background", "status": "done", "canStop": false, "updatedAt": 1700000000000_i64, "owner": "bound",
        }] });
        same(&list(&["runs.v1"]).await, &plain, "an older Hub");
        same(&list(&["conversations.tasks.swarm.v1"]).await, &swarm(), "a Hub with swarms");
    });
}

#[test]
fn reports_the_context_the_engine_knows() {
    run(async {
        let (hub, bridge) = (hub(&[]).await, Rc::new(Fake::default()));
        let context = GatewayContextUsage { bridge: bridge.clone(), channel: hub.channel.clone() };
        let read = || context.call(json!({ "conversationId": "chat" }));
        let known = |pressure, projected, window, compact| {
            bridge.usage.replace(Some(Ok(Some(ContextUsage {
                pressure_tokens: pressure,
                projected_tokens: projected,
                context_window: window,
                auto_compact_tokens: compact,
            }))));
        };
        known(Some(1200), None, Some(200_000), Some(167_000));
        same(&read().await.unwrap(), &json!({ "supported": true, "usedTokens": 1200, "windowTokens": 200_000, "autoCompactTokens": 167_000 }), "all");
        assert_eq!(*bridge.usage_asked.borrow(), [(Some("lark:chat".to_owned()), true)]);
        // The projection wins over the last sample, as for /context.
        known(Some(100), Some(900), Some(1000), None);
        same(&read().await.unwrap(), &json!({ "supported": true, "usedTokens": 900, "windowTokens": 1000 }), "projection");
        // A compaction point must be below the window.
        known(Some(5), None, Some(1000), Some(1000));
        same(&read().await.unwrap(), &json!({ "supported": true, "usedTokens": 5, "windowTokens": 1000 }), "compaction");
        let nothing = json!({ "supported": true });
        for (used, window) in [(None, None), (Some(5), None), (None, Some(1000)), (Some(5), Some(0))] {
            known(used, None, window, None);
            same(&read().await.unwrap(), &nothing, "no sample");
        }
        bridge.usage.replace(Some(Ok(None)));
        same(&read().await.unwrap(), &nothing, "no usage");
        // The binding changes while the engine answers.
        known(Some(5), None, Some(1000), None);
        steerable(&hub.channel, &[true, false]);
        same(&read().await.unwrap(), &nothing, "changed");
        let asked = bridge.usage_asked.borrow().len();
        same(&read().await.unwrap(), &nothing, "unbound");
        assert_eq!(bridge.usage_asked.borrow().len(), asked);
        steerable(&hub.channel, &[true]);
        bridge.usage.replace(Some(Err(JsError::new("Context usage is not available for this runtime"))));
        same(&read().await.unwrap(), &json!({ "supported": false }), "no source");
        assert!(context.call(json!({ "conversationId": "chat", "sessionId": "other" })).await.is_err());
        assert!(context.call(json!({ "conversationId": "../chat" })).await.is_err());
    });
}

fn change() -> Value {
    json!({ "botId": "pi_bot", "conversationId": "chat", "userId": "owner", "requestId": "request", "expectedSession": "opaque", "action": "model", "value": "provider/model" })
}

/// A Hub that allows Pi controls as long as `allowed` says so.
async fn pi_hub(allowed: Rc<dyn Fn() -> bool>) -> Connected {
    Connected::new("pi", &["pi.session.v1"], move |method, _| {
        Some(if method == "pi.session.authorize" { json!({ "allowed": allowed() }) } else { Value::Null })
    })
    .await
}

fn always(allowed: bool) -> Rc<dyn Fn() -> bool> {
    Rc::new(move || allowed)
}

#[test]
fn pi_controls_need_a_hub_that_knows_them() {
    run(async {
        let (hub, bridge) = (hub(&[]).await, Rc::new(Fake::default()));
        let pi = GatewayPiSession::new(bridge.clone(), hub.channel.clone(), hub.state(), "pi_bot");
        let read = json!({ "botId": "pi_bot", "conversationId": "chat", "userId": "owner" });
        assert_eq!(pi.call("pi.session.get", read).await.unwrap(), json!({ "supported": false }));
        assert_eq!(pi.call("pi.session.set", change()).await.unwrap(), json!({ "outcome": "rejected", "reason": "unsupported" }));
        assert!(hub.asked("pi.session.authorize").is_empty() && bridge.changed.borrow().is_empty());
    });
}

#[test]
fn pi_controls_need_the_owner_and_the_current_binding() {
    run(async {
        let bridge = Rc::new(Fake::default());
        bridge.pi.replace(Some(json!({ "supported": true, "session": { "wrong": true } })));
        let hub = pi_hub(always(true)).await;
        let pi = GatewayPiSession::new(bridge.clone(), hub.channel.clone(), hub.state(), "pi_bot");
        let read = |bot: &str| json!({ "botId": bot, "conversationId": "chat", "userId": "owner" });
        assert_eq!(pi.call("pi.session.get", read("other")).await.unwrap(), json!({ "supported": true }));
        steerable(&hub.channel, &[false]);
        assert_eq!(pi.call("pi.session.set", change()).await.unwrap(), stale());
        let hub = pi_hub(always(false)).await;
        let pi = GatewayPiSession::new(bridge.clone(), hub.channel.clone(), hub.state(), "pi_bot");
        assert_eq!(pi.call("pi.session.set", change()).await.unwrap(), stale());
        assert!(bridge.changed.borrow().is_empty());
        // Access that ends during the read hides its result.
        bridge.pi.replace(None);
        let asked = Cell::new(0);
        let hub = pi_hub(Rc::new(move || asked.replace(asked.get() + 1) == 0)).await;
        let pi = GatewayPiSession::new(bridge, hub.channel.clone(), hub.state(), "pi_bot");
        assert_eq!(pi.call("pi.session.get", read("pi_bot")).await.unwrap(), json!({ "supported": true }));
        assert_eq!(hub.asked("pi.session.authorize").len(), 2);
    });
}

#[test]
fn a_pi_change_happens_once_and_only_as_first_requested() {
    run(async {
        let (hub, bridge) = (pi_hub(always(true)).await, Rc::new(Fake::default()));
        let create = || GatewayPiSession::new(bridge.clone(), hub.channel.clone(), hub.state(), "pi_bot");
        let pi = create();
        let done = json!({ "outcome": "accepted" });
        let both = tokio::join!(pi.call("pi.session.set", change()), pi.call("pi.session.set", change()));
        assert_eq!((both.0.unwrap(), both.1.unwrap()), (done.clone(), done.clone()));
        assert_eq!(create().call("pi.session.set", change()).await.unwrap(), done);
        assert_eq!(*bridge.changed.borrow(), [json!({ "expectedSession": "opaque", "action": "model", "value": "provider/model" })]);
        // An uncertain change binds its request id to every field as well.
        bridge.change.replace(Some(Rc::new(|| Err(JsError::new("RPC timed out")))));
        let second = with(change(), "requestId", "second");
        assert_eq!(pi.call("pi.session.set", second.clone()).await.unwrap(), unknown());
        assert_eq!(create().call("pi.session.set", second.clone()).await.unwrap(), unknown());
        let others = [
            with(with(second.clone(), "action", "thinking"), "value", "high"),
            with(second.clone(), "value", Value::Null),
            with(second.clone(), "expectedSession", "next"),
            with(second, "conversationId", "other"),
        ];
        for other in others {
            assert_eq!(pi.call("pi.session.set", other).await.unwrap(), stale());
        }
        assert_eq!(bridge.changed.borrow().len(), 2);
    });
}

#[test]
fn a_pi_change_after_lost_access_is_never_called_rejected() {
    run(async {
        let allowed = Rc::new(Cell::new(true));
        let current = allowed.clone();
        let (hub, bridge) = (pi_hub(Rc::new(move || current.get())).await, Rc::new(Fake::default()));
        let pi = GatewayPiSession::new(bridge.clone(), hub.channel.clone(), hub.state(), "pi_bot");
        assert_eq!(pi.call("pi.session.set", change()).await.unwrap()["outcome"], "accepted");
        // No old receipt for a caller whose access was revoked.
        allowed.set(false);
        assert_eq!(pi.call("pi.session.set", change()).await.unwrap(), stale());
        assert_eq!(bridge.changed.borrow().len(), 1);
        allowed.set(true);
        let revoked = allowed.clone();
        bridge.change.replace(Some(Rc::new(move || {
            revoked.set(false);
            Ok(json!({ "outcome": "accepted" }))
        })));
        assert_eq!(pi.call("pi.session.set", with(change(), "requestId", "next")).await.unwrap(), unknown());
        for action in ["new", "fork", "reload", "bash"] {
            assert!(pi.call("pi.session.set", with(change(), "action", action)).await.unwrap_err().is("ZodError"));
        }
    });
}

fn at(ms: i64) -> String {
    time::iso(ms)
}

fn ready_quota() -> Value {
    let mut snapshot = unavailable_quota(Engine::Codex, "not_loaded", 1000, "unknown");
    snapshot["state"] = "ready".into();
    snapshot["pools"] = json!([{
        "id": "pool", "label": "Codex", "sharing": "shared", "availability": "unknown", "balances": [], "constraints": [],
        "windows": [{ "id": "short", "label": "5 hours", "metric": "percent", "usedPercent": 25, "availability": "unknown", "observedAt": at(1000), "expiresAt": at(61_000), "resetsAt": at(50_000) }],
    }]);
    snapshot
}

type Reads = Rc<RefCell<Vec<QuotaOptions>>>;

/// A quota handler whose engine answers with `read`, at a fixed time.
fn quota(
    engine: Engine,
    now: i64,
    read: impl Fn(&QuotaOptions) -> LocalFuture<'static, Res<Option<QuotaResult>>> + 'static,
) -> (Rc<GatewayEngineQuota>, Reads) {
    let reads = Reads::default();
    let seen = reads.clone();
    let options = EngineQuotaOptions {
        now: Rc::new(move || now),
        read: Some(Rc::new(move |options| {
            let reading = read(&options);
            seen.borrow_mut().push(options);
            reading
        })),
        ..EngineQuotaOptions::new("bot", engine)
    };
    (Rc::new(GatewayEngineQuota::new(options)), reads)
}

fn reading(revision: &str, snapshot: Value) -> LocalFuture<'static, Res<Option<QuotaResult>>> {
    let result = QuotaResult { revision: revision.into(), snapshot, proof: None };
    Box::pin(async move { Ok(Some(result)) })
}

fn refresh(expected: &str) -> Value {
    json!({ "scopeId": "bot", "expectedRevision": expected, "refresh": true })
}

fn refreshes(reads: &Reads) -> usize {
    reads.borrow().iter().filter(|options| options.refresh).count()
}

#[test]
fn quotas_are_read_without_the_private_proof() {
    run(async {
        let (quota, reads) = quota(Engine::Codex, 2000, |_| {
            let proof = Some(json!({ "engine": "codex", "scopeStamp": "private", "accountKey": "private" }));
            Box::pin(async move { Ok(Some(QuotaResult { revision: "one".into(), snapshot: ready_quota(), proof })) })
        });
        let reply = quota.call(json!({ "scopeId": "bot", "refresh": false })).await.unwrap();
        assert_eq!((reads.borrow().len(), refreshes(&reads)), (1, 0));
        let value = &reply["value"];
        assert_eq!((&value["botIds"], &value["sharing"], &value["revision"]), (&json!(["bot"]), &json!("unverified"), &json!("one")));
        assert!(!json::stringify(&reply).contains("private"));
        // Another Bot's or an unversioned refresh reads nothing.
        assert!(quota.call(json!({ "scopeId": "other", "refresh": false })).await.is_err());
        assert!(quota.call(json!({ "scopeId": "bot", "refresh": true })).await.is_err());
        assert_eq!(reads.borrow().len(), 1);
    });
}

#[test]
fn only_antigravity_gets_a_longer_passive_check() {
    run(async {
        tokio::time::pause();
        for (engine, passive) in [(Engine::Antigravity, 2_000), (Engine::Codex, 1_500), (Engine::Kimi, 1_500)] {
            let (quota, reads) = quota(engine, 2000, |_| reading("one", ready_quota()));
            quota.call(refresh("one")).await.unwrap();
            let reads = reads.borrow().clone();
            let limits: Vec<_> = reads.iter().map(|options| (options.refresh, options.timeout_ms)).collect();
            assert_eq!(limits, [(false, Some(passive)), (true, Some(15_000))]);
            let start = tokio::time::Instant::now();
            for options in reads {
                let limit = options.timeout_ms.unwrap() + 500;
                let _ = options.signal.unwrap().cancelled().await;
                assert!((limit..limit + 5).contains(&(start.elapsed().as_millis() as u64)));
            }
        }
    });
}

#[test]
fn refreshes_are_shared_and_not_repeated_at_once() {
    run(async {
        let gate = Deferred::<Option<QuotaResult>>::new();
        let waiting = gate.clone();
        let (quota, reads) =
            quota(Engine::Codex, 2000, move |options| if options.refresh { Box::pin(waiting.promise()) } else { reading("one", ready_quota()) });
        let call = || {
            let quota = quota.clone();
            Promise::start(async move { quota.call(refresh("one")).await })
        };
        let first = call();
        until("refresh", || refreshes(&reads) == 1).await;
        let second = call();
        settle().await;
        gate.resolve(Some(QuotaResult { revision: "one".into(), snapshot: ready_quota(), proof: None }));
        assert_eq!(first.await.unwrap(), second.await.unwrap());
        quota.call(refresh("one")).await.unwrap();
        assert_eq!(refreshes(&reads), 1);
    });
}

#[test]
fn another_account_gets_no_old_values() {
    run(async {
        let (changed, reads) = quota(Engine::Codex, 2000, |_| reading("new", ready_quota()));
        let value = changed.call(refresh("old")).await.unwrap()["value"].clone();
        assert_eq!((&value["revision"], &value["reason"], &value["pools"]), (&json!("new"), &json!("auth_changed"), &json!([])));
        assert_eq!(reads.borrow().len(), 1);

        // A refresh of the old login is not handed to the new one.
        let (gate, revision) = (Deferred::<Option<QuotaResult>>::new(), Rc::new(RefCell::new("one")));
        let (waiting, current) = (gate.clone(), revision.clone());
        let empty = |reason| unavailable_quota(Engine::Codex, reason, 2000, "unknown");
        let (moving, reads) =
            quota(
                Engine::Codex,
                2000,
                move |options| {
                    if options.refresh { Box::pin(waiting.promise()) } else { reading(*current.borrow(), empty("not_loaded")) }
                },
            );
        let running = moving.clone();
        let first = Promise::start(async move { running.call(refresh("one")).await });
        until("refresh", || refreshes(&reads) == 1).await;
        revision.replace("two");
        let second = moving.call(refresh("two")).await.unwrap();
        assert_eq!((&second["value"]["revision"], &second["value"]["pools"]), (&json!("two"), &json!([])));
        gate.resolve(Some(QuotaResult { revision: "two".into(), snapshot: empty("auth_changed"), proof: None }));
        first.await.unwrap();

        // A login that changed during its refresh may be read again at once.
        let revision = Rc::new(RefCell::new("one"));
        let (next, reads) = quota(Engine::Codex, 2000, move |options| {
            let reason = if options.refresh { "auth_changed" } else { "not_loaded" };
            if options.refresh {
                revision.replace("two");
            }
            reading(*revision.borrow(), empty(reason))
        });
        let value = next.call(refresh("one")).await.unwrap()["value"].clone();
        assert_eq!((&value["revision"], &value["reason"]), (&json!("two"), &json!("auth_changed")));
        assert!(value.prop("nextRefreshAt").is_none());
        next.call(refresh("two")).await.unwrap();
        assert_eq!(refreshes(&reads), 2);
    });
}

#[test]
fn passed_resets_make_a_reading_stale() {
    run(async {
        let read = async |snapshot: Value, now: i64| {
            let (quota, _) = quota(Engine::Codex, now, move |_| reading("one", snapshot.clone()));
            quota.call(json!({ "scopeId": "bot", "refresh": false })).await.unwrap()["value"].clone()
        };
        for now in [50_000, 70_000] {
            let value = read(ready_quota(), now).await;
            assert_eq!((&value["state"], &value["pools"][0]["windows"][0]["usedPercent"]), (&json!("stale"), &json!(25)));
        }
        let constrained = |pool: bool, resets_at: Option<i64>| {
            let mut value = unavailable_quota(Engine::Codex, "not_loaded", 1000, "unknown");
            let constraint = json!([obj! { "code": "ordinary_usage_blocked", "availability": "blocked", "resetsAt" ?: resets_at.map(at) }]);
            (value["state"], value["availability"], value["observedAt"]) = ("ready".into(), "blocked".into(), at(1000).into());
            if pool {
                value["pools"] = json!([{ "id": "pool", "label": "Codex", "sharing": "shared", "availability": "blocked", "windows": [], "balances": [], "constraints": constraint }]);
            } else {
                value["constraints"] = constraint;
            }
            value
        };
        for pool in [false, true] {
            let value = read(constrained(pool, Some(11_000)), 31_000).await;
            assert_eq!((&value["state"], &value["availability"]), (&json!("stale"), &json!("blocked")));
            assert!(json::stringify(&value).contains("ordinary_usage_blocked"));
        }
        assert_eq!(read(constrained(false, None), 61_000).await["state"], "stale");
        assert_eq!(read(constrained(false, Some(40_000)), 31_000).await["state"], "ready");
        assert_eq!(read(constrained(true, None), 60_999).await["state"], "ready");
    });
}

#[test]
fn engines_without_an_active_reading_are_never_refreshed() {
    run(async {
        let missing = GatewayEngineQuota::new(EngineQuotaOptions::new("bot", Engine::Pi)).call(json!({ "scopeId": "bot", "refresh": false })).await.unwrap();
        assert_eq!((&missing["value"]["state"], &missing["value"]["pools"]), (&json!("unsupported"), &json!([])));
        let (passive, reads) = quota(Engine::Claude, 2000, |_| reading("one", unavailable_quota(Engine::Claude, "no_passive_event", 2000, "unknown")));
        passive.call(refresh("one")).await.unwrap();
        assert_eq!((reads.borrow().len(), refreshes(&reads)), (1, 0));
    });
}

#[test]
fn the_account_proof_leaves_only_through_its_own_call() {
    run(async {
        let key: Rc<RefCell<Rc<[u8]>>> = Rc::new(RefCell::new(Rc::from([9; 32])));
        let (account, current) = ("a".repeat(64), key.clone());
        let proof = json!({ "engine": "codex", "scopeStamp": "rev_1", "accountKey": account });
        let quota = GatewayEngineQuota::new(EngineQuotaOptions {
            now: Rc::new(|| 2000),
            get_account_proof_key: Some(Rc::new(move || Some(current.borrow().clone()))),
            read: Some(Rc::new(move |options| {
                let proof = options.account_proof_key.map(|_| proof.clone());
                Box::pin(async move { Ok(Some(QuotaResult { revision: "rev_1".into(), snapshot: ready_quota(), proof })) })
            })),
            ..EngineQuotaOptions::new("bot", Engine::Codex)
        });
        let reply = quota.call(json!({ "scopeId": "bot", "refresh": false })).await.unwrap();
        assert!(!json::stringify(&reply).contains(&account));
        let ask = |revision: &str| quota.account_proof(&json!({ "scopeId": "bot", "expectedRevision": revision })).unwrap();
        same(&ask("rev_1"), &json!({ "scopeId": "bot", "revision": "rev_1", "accountKey": account }), "proof");
        same(&ask("other_rev"), &json!({ "scopeId": "bot", "revision": "other_rev" }), "another revision");
        key.replace(Rc::from([3; 32]));
        same(&ask("rev_1"), &json!({ "scopeId": "bot", "revision": "rev_1" }), "a new Hub key");
    });
}

struct Isolated {
    temp: Temp,
    unavailable: Rc<Cell<bool>>,
    answers: Rc<GatewayIsolatedAnswers>,
}

fn isolated(config: &str, answer: impl Fn(IsolatedAnswerInput) -> LocalFuture<'static, Res<IsolatedAnswerResult>> + 'static) -> Isolated {
    let (temp, bridge, unavailable) = (Temp::new(), Rc::new(Fake::default()), Rc::new(Cell::new(false)));
    temp.write("config.json", config);
    bridge.isolated.replace(Some(Rc::new(answer)));
    let off = unavailable.clone();
    let options = IsolatedAnswerOptions { state_dir: temp.0.clone(), bot_id: "claude-1".into(), bridge, unavailable: Rc::new(move || off.get()) };
    Isolated { temp, unavailable, answers: Rc::new(GatewayIsolatedAnswers::new(options)) }
}

fn isolated_id(index: u32) -> String {
    format!("00000000-0000-4000-8000-{index:012}")
}

fn isolated_request(index: u32) -> Value {
    json!({ "requestId": isolated_id(index), "message": "私密问题", "earlier": [], "canSave": false })
}

fn paid(text: &str, cost_usd: f64) -> LocalFuture<'static, Res<IsolatedAnswerResult>> {
    let usage = AdapterUsage { input_tokens: 1, output_tokens: 2, cached_tokens: Some(0), cost_usd: Some(cost_usd), ..AdapterUsage::default() };
    let answer = IsolatedAnswerResult { text: text.into(), usage: Some(usage) };
    Box::pin(async move { Ok(answer) })
}

#[test]
fn an_isolated_answer_is_counted_without_its_content() {
    run(async {
        let seen: Rc<RefCell<Vec<Value>>> = Rc::default();
        let inputs = seen.clone();
        let worker = isolated(r#"{"engine":"claude"}"#, move |input| {
            assert_eq!(input.instructions, ISOLATED_CHAT_INSTRUCTIONS);
            inputs.borrow_mut().push(input.input);
            paid("私密回答", 0.5)
        });
        same(
            &worker.answers.answer(isolated_request(1), None).await.unwrap(),
            &json!({ "ok": true, "result": { "type": "reply", "text": "私密回答" } }),
            "answer",
        );
        same(&seen.borrow()[0], &json!({ "message": "私密问题", "earlier": [], "canSave": false }), "input");
        let stored: String = worker.temp.names("").iter().filter_map(|name| std::fs::read_to_string(worker.temp.path(name)).ok()).collect();
        assert!(stored.contains("isolated-answer") && stored.contains("0.5"), "{stored}");
        assert!(!stored.contains("私密"));
    });
}

#[test]
fn isolated_answers_keep_to_the_budget_and_one_frame() {
    run(async {
        let calls = Rc::new(Cell::new(0));
        let counted = calls.clone();
        let worker = isolated(r#"{"engine":"claude","budgetUsd":1}"#, move |_| {
            counted.set(counted.get() + 1);
            paid("好", 5.0)
        });
        worker.answers.answer(isolated_request(1), None).await.unwrap();
        assert_eq!(worker.answers.answer(isolated_request(2), None).await.unwrap(), json!({ "ok": false, "error": "budget" }));
        let big: Vec<Value> =
            (0..5).map(|index| json!({ "id": format!("f{}", index + 1), "name": format!("{index}.md"), "text": "字".repeat(66_000) })).collect();
        assert_eq!(worker.answers.answer(with(isolated_request(3), "opened", big), None).await.unwrap(), json!({ "ok": false, "error": "failed" }));
        assert_eq!(calls.get(), 1);
        // A budget that cannot be read is not "no budget".
        worker.temp.write("config.json", r#"{"engine":"claude","budgetUsd":"much"}"#);
        assert_eq!(worker.answers.answer(isolated_request(4), None).await.unwrap()["ok"], false);
        assert_eq!(calls.get(), 1);
    });
}

#[test]
fn isolated_failures_have_a_fixed_reason() {
    run(async {
        let worker = isolated(r#"{"engine":"claude"}"#, |_| Box::pin(async { Err(JsError::new("Not logged in · Please run /login in /srv/private-place")) }));
        assert_eq!(worker.answers.answer(isolated_request(1), None).await.unwrap(), json!({ "ok": false, "error": "auth" }));
        worker.unavailable.set(true);
        assert_eq!(worker.answers.answer(isolated_request(2), None).await.unwrap(), json!({ "ok": false, "error": "unavailable" }));
    });
}

#[test]
fn isolated_answers_can_be_stopped() {
    run(async {
        let started = Rc::new(Cell::new(0));
        let counted = started.clone();
        let worker = isolated(r#"{"engine":"claude"}"#, move |input| {
            counted.set(counted.get() + 1);
            Box::pin(async move {
                input.abort_signal.cancelled().await;
                Err(JsError::new("stopped"))
            })
        });
        let ask = |index| {
            let answers = worker.answers.clone();
            Promise::start(async move { answers.answer(isolated_request(index), None).await })
        };
        let (first, second) = (ask(1), ask(2));
        assert_eq!(ask(3).await.unwrap(), json!({ "ok": false, "error": "busy" }));
        until("both answers", || started.get() == 2).await;
        let cancel = || worker.answers.cancel(&json!({ "requestId": isolated_id(1) })).unwrap();
        assert_eq!(cancel(), json!({ "cancelled": true }));
        let cancelled = json!({ "ok": false, "error": "cancelled" });
        assert_eq!(first.await.unwrap(), cancelled);
        worker.answers.shutdown();
        assert_eq!(second.await.unwrap(), cancelled);
        assert_eq!(cancel(), json!({ "cancelled": false }));
    });
}

struct Supervisor(Cell<usize>);

#[async_trait(?Send)]
impl GatewayMaintenance for Supervisor {
    async fn restart_when_idle(&self) -> Res<Value> {
        self.0.set(self.0.get() + 1);
        Ok(json!({ "deferred": true, "text": "Restart deferred until idle" }))
    }
    async fn status(&self) -> Res<Value> {
        Ok(json!({ "running": true }))
    }
}

#[test]
fn a_restart_needs_its_supervisor_and_titles_are_clean() {
    run(async {
        let temp = Temp::new();
        temp.write("config.json", r#"{"engine":"claude","locale":"en"}"#);
        let bridge: Bridge = Rc::new(Fake {
            external: vec![ExternalSession {
                session_id: "session_example".into(),
                cwd: "/workspace".into(),
                title: Some("Named\0 session\nfirst question".into()),
                updated_at: Some("2026-10-01T00:00:00.000Z".into()),
            }],
            ..Fake::default()
        });
        let reports = OperationReports {
            capabilities: Rc::new(|| Box::pin(async { Ok(json!({ "groups": [] })) })),
            dashboard: Rc::new(|live| Box::pin(async move { Ok(json!({ "live": live })) })),
            usage: Rc::new(|| Box::pin(async { Ok(json!({ "total": { "costUsd": 1 }, "source": "usage.json" })) })),
        };
        let runtime = ServiceRuntime::new(None);
        let create = |maintenance| GatewayOperations::new(bridge.clone(), runtime.clone(), &temp.0, reports.clone(), maintenance);
        let operations = create(None);
        assert_eq!(message(&operations.call("restart").await.unwrap_err()), "gateway_restart_requires_owning_supervisor");
        assert_eq!(message(&operations.call("other").await.unwrap_err()), "unknown_gateway_operation");
        let supervisor = Rc::new(Supervisor(Cell::new(0)));
        let owned = create(Some(supervisor.clone()));
        same(&owned.call("restart").await.unwrap(), &json!({ "deferred": true, "text": "Restart deferred until idle" }), "restart");
        assert_eq!((supervisor.0.get(), owned.call("service.status").await.unwrap()), (1, json!({ "running": true })));
        assert_eq!(operations.call("service.status").await.unwrap()["managed"], false);
        let sessions = SessionStore::new(&temp.path("session.json"));
        for (index, key) in ["lark:original", "lark:gw_bound"].into_iter().enumerate() {
            let record = SessionRecord {
                telegram_chat_id: index as i64 + 1,
                conversation_key: Some(key.into()),
                codex_session_id: "session_example".into(),
                updated_at: "2026-10-01T00:00:00.000Z".into(),
                ..SessionRecord::default()
            };
            sessions.upsert(record).await.unwrap();
        }
        let listed = json!([{ "id": "session_example", "title": "Named  session first question", "updatedAt": "2026-10-01T00:00:00.000Z", "status": "idle" }]);
        same(&operations.call("sessions").await.unwrap(), &listed, "sessions");
        runtime.active_runs.set("lark:chat", Rc::new(ActiveRun::default()));
        let status = operations.call("status").await.unwrap();
        let keys: Vec<&str> = status.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["engine", "model", "effort", "activeTurns", "queued", "approvals", "uptimeSeconds", "memoryBytes", "usage", "usageSource"]);
        assert_eq!((&status["engine"], &status["activeTurns"], &status["usageSource"]), (&json!("claude"), &json!(1), &json!("usage.json")));
        assert!(status["memoryBytes"].as_u64().unwrap() > 1_000_000, "{status}");
        let live = operations.call("dashboard").await.unwrap()["live"].clone();
        assert_eq!((&live["activeCount"], &live["active"][0]["conversation"], &live["schedulerAvailable"]), (&json!(1), &json!("lark:chat"), &json!(false)));
    });
}

/// The App connection of one Teamwork input `msg` in `chat`.
#[derive(Default)]
struct Teamwork {
    turn: RefCell<Option<Rc<TeamworkTurn>>>,
    session: Option<String>,
    processing: Cell<bool>,
    queued: Cell<bool>,
    deferring: Cell<bool>,
}

#[async_trait(?Send)]
impl TeamworkChannel for Teamwork {
    fn teamwork_turn(&self, _: &str, message_id: &str) -> Option<Rc<TeamworkTurn>> {
        self.turn.borrow().clone().filter(|_| message_id == "msg")
    }
    fn teamwork_engine_session(&self, _: &str, _: &str) -> Option<String> {
        self.session.clone()
    }
    fn is_input_processing(&self, _: &str, _: &str) -> bool {
        self.processing.get()
    }
    fn is_input_queued(&self, _: &str, _: &str) -> bool {
        self.queued.get()
    }
    fn should_defer_new_input(&self) -> bool {
        self.deferring.get()
    }
    async fn can_steer_conversation(&self, _: &str) -> Res<bool> {
        Ok(true)
    }
}

/// A background task, bound to the input `msg` if `owned`.
fn task(id: &str, kind: &str, status: TaskStatus, owned: bool) -> EngineTask {
    let status = json!(status);
    let task = json!({ "id": id, "label": format!("{id} {}", tb_js::hash::uuid()), "kind": kind, "mode": "background", "status": status, "canStop": true, "updatedAt": 1 });
    let task: EngineTask = serde_json::from_value(task).unwrap();
    bind_engine_task(task, owned.then_some("msg"))
}

fn snapshot(scope: Option<&str>, tasks: Vec<EngineTask>) -> TaskSnapshot {
    TaskSnapshot { supported: true, tasks, foreground_stop_scope: scope.map(str::to_owned), ..TaskSnapshot::default() }
}

fn teamwork_turn(engine_entered: bool) -> Rc<TeamworkTurn> {
    Rc::new(TeamworkTurn { conversation_id: "chat".into(), controller: AbortController::new(), engine_entered: Cell::new(engine_entered) })
}

fn teamwork_input() -> Value {
    json!({ "conversationId": "chat", "messageId": "msg" })
}

#[test]
fn a_teamwork_stop_preserves_other_work() {
    run(async {
        // `(engine, scope of an interrupt, other task, stopped)`
        let shell = || task("other", "shell", TaskStatus::Running, false);
        let agent = || task("other", "subagent", TaskStatus::Running, false);
        let cases = [
            ("deepseek", Some("all"), agent(), true),
            ("codex", None, agent(), true),
            ("codex", Some("all"), shell(), false),
            ("codex", Some("subagents"), shell(), true),
            ("codex", Some("subagents"), agent(), false),
            ("claude", Some("subagents"), shell(), true),
            ("claude", Some("subagents"), agent(), false),
            ("claude", Some("foreground"), shell(), false),
            ("kimi", None, shell(), false),
        ];
        for (engine, scope, other, stops) in cases {
            let (temp, bridge) = (Temp::new(), Rc::new(Fake::default()));
            bridge.tasks.replace(snapshot(scope, vec![other]));
            let turn = teamwork_turn(true);
            let channel = Rc::new(Teamwork { turn: RefCell::new(Some(turn.clone())), ..Teamwork::default() });
            let runs: Rc<RefCell<Vec<String>>> = Rc::default();
            let stopped = runs.clone();
            let stop_run = Rc::new(move |key: &str, message: &str| stopped.borrow_mut().push(format!("{key} {message}")));
            let stop = GatewayTeamworkStop::new(bridge, channel, &temp.0, engine, stop_run);
            let reply = stop.call(teamwork_input()).await.unwrap();
            let foreground = if stops { "pending" } else { "unsupported" };
            same(&reply, &json!({ "foreground": foreground, "background": [], "backgroundUnknown": "unattributed" }), &format!("{engine} {scope:?}"));
            assert_eq!((turn.controller.signal().is_aborted(), runs.borrow().len()), (stops, usize::from(stops)));
            assert!(runs.borrow().iter().all(|run| run == "lark:chat msg"));
        }
    });
}

#[test]
fn a_teamwork_stop_ends_exactly_its_own_background_tasks() {
    run(async {
        let (temp, bridge) = (Temp::new(), Rc::new(Fake::default()));
        let running = [task("one", "subagent", TaskStatus::Running, true), task("two", "shell", TaskStatus::Running, true)];
        let fixed = bind_engine_task(EngineTask { can_stop: false, ..task("three", "shell", TaskStatus::Running, false) }, Some("msg"));
        let over = [task("four", "shell", TaskStatus::Stopped, true), task("five", "shell", TaskStatus::Done, true)];
        let gone = task("one", "subagent", TaskStatus::Stopped, true);
        let before = snapshot(None, [&running[..], &[fixed], &over].concat());
        // The first task has stopped when it is read again, the second has not.
        let after = snapshot(None, vec![gone, running[1].clone()]);
        bridge.next_tasks.replace(vec![before.clone(), before]);
        bridge.tasks.replace(after);
        let channel = Rc::new(Teamwork { session: Some("lark:session".into()), ..Teamwork::default() });
        let stop = GatewayTeamworkStop::new(bridge.clone(), channel, &temp.0, "claude", Rc::new(|_, _| panic!("no turn runs")));
        let reply = stop.call(teamwork_input()).await.unwrap();
        let outcomes = json!([
            { "taskId": "one", "outcome": "cancelled" }, { "taskId": "two", "outcome": "pending" }, { "taskId": "three", "outcome": "unsupported" },
            { "taskId": "four", "outcome": "cancelled" }, { "taskId": "five", "outcome": "settled" },
        ]);
        same(&reply, &json!({ "foreground": "settled", "background": outcomes }), "outcomes");
        let stopped = |id: &str| ("lark:session".to_owned(), id.to_owned(), Some("msg".to_owned()));
        assert_eq!(*bridge.stopped.borrow(), [stopped("one"), stopped("two")]);
        assert!(bridge.listed.borrow().iter().all(|key| key == "lark:session"));

        // An engine without a task list says nothing about the background.
        let bridge = Rc::new(Fake::default());
        let stop = GatewayTeamworkStop::new(bridge, Rc::new(Teamwork::default()), &temp.0, "codex", Rc::new(|_, _| {}));
        same(&stop.call(teamwork_input()).await.unwrap(), &json!({ "foreground": "settled", "background": [], "backgroundUnknown": "unsupported" }), "no list");
    });
}

#[test]
fn the_state_of_a_teamwork_input_needs_exact_evidence() {
    run(async {
        let (bridge, channel, runtime) = (Rc::new(Fake::default()), Teamwork::default(), ServiceRuntime::new(None));
        bridge.tasks.borrow_mut().supported = true;
        let core: Bridge = bridge.clone();
        let status = async || gateway_teamwork_input_status(&core, &channel, &runtime, &teamwork_input()).await.unwrap();
        assert_eq!(status().await, "inactive");
        channel.deferring.set(true);
        assert_eq!(status().await, "unknown");
        channel.deferring.set(false);
        channel.queued.set(true);
        assert_eq!(status().await, "queued");
        // A run of the same input that the channel is processing.
        let active = Rc::new(ActiveRun::default());
        active.source_message_id.replace(Some("msg".into()));
        runtime.concurrent_runs.set("lark:chat", vec![active.clone()]);
        assert_eq!(status().await, "queued");
        channel.processing.set(true);
        assert_eq!(status().await, "running");
        active.abort_controller.abort();
        assert_eq!(status().await, "inactive");
        runtime.concurrent_runs.delete("lark:chat");
        channel.queued.set(false);
        // Only its own tasks keep it alive.
        bridge.tasks.replace(snapshot(None, vec![task("other", "shell", TaskStatus::Running, false)]));
        assert_eq!(status().await, "inactive");
        bridge.tasks.replace(snapshot(None, vec![task("own", "shell", TaskStatus::Unknown, true)]));
        assert_eq!(status().await, "unknown");
        bridge.tasks.replace(snapshot(None, vec![task("own", "shell", TaskStatus::Running, true)]));
        assert_eq!(status().await, "running");
        let turn = teamwork_turn(true);
        turn.controller.abort();
        channel.turn.replace(Some(turn));
        assert_eq!(status().await, "inactive");
    });
}
