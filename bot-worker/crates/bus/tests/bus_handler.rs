//! `tests/bus-handler.test.ts` of the original.
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use support::{FakeBridge, Folder, log, reply, run, until};
use tb_bus::bus_handler::create_bus_talk_handler;
use tb_bus::bus_protocol::BusTalkRequest;
use tb_core_api::{BusTalkResponse, TurnResponse};
use tb_engine_api::{AdapterResponse, AdapterUsage};
use tb_js::json::ValueExt;
use tb_js::{AbortController, Deferred, JsError, Promise, Value, obj};

fn request(prompt: &str, depth: i64) -> BusTalkRequest {
    BusTalkRequest { from_instance: "caller".into(), prompt: prompt.into(), depth, ..Default::default() }
}

fn with_usage(cost: f64) -> TurnResponse {
    let usage = AdapterUsage { input_tokens: 11, output_tokens: 7, cached_tokens: Some(2), cost_usd: Some(cost), ..AdapterUsage::default() };
    AdapterResponse { text: "done".into(), usage: Some(usage), ..Default::default() }.into()
}

/// One task to a Bot with this configuration.
async fn handle(folder: &Folder, config: &str, bridge: Rc<FakeBridge>, prompt: &str, depth: i64) -> BusTalkResponse {
    let handler = create_bus_talk_handler(bridge, &folder.bot("worker", config), "worker");
    handler(request(prompt, depth), AbortController::new().signal()).await.unwrap()
}

/// Without what differs in every run.
fn event(line: &Value) -> Value {
    let mut line = line.as_object().unwrap().clone();
    assert!(line.shift_remove("timestamp").is_some());
    if let Some(Value::Object(metadata)) = line.get_mut("metadata")
        && let Some(duration) = metadata.get_mut("durationMs")
    {
        assert!(duration.as_i64().is_some_and(|duration| duration >= 0));
        *duration = 0.into();
    }
    Value::Object(line)
}

fn events(folder: &Folder, name: &str) -> Vec<Value> {
    log(&format!("{}/worker", folder.path()), name).iter().map(event).collect()
}

#[test]
fn the_timeout_policy_is_read_for_every_turn() {
    run(async {
        let folder = Folder::new();
        let bridge = FakeBridge::answering("done");
        let handler = create_bus_talk_handler(bridge.clone(), &folder.bot("worker", "{}"), "worker");
        for config in [r#"{"disableRuntimeTimeout":true}"#, r#"{"disableRuntimeTimeout":false}"#, "{}"] {
            folder.bot("worker", config);
            handler(request("Long task", 1), AbortController::new().signal()).await.unwrap();
        }
        // A corrupt configuration cannot establish the budget. It must never start a turn.
        folder.bot("worker", "{broken");
        let error = handler(request("Long task", 1), AbortController::new().signal()).await.expect_err("invalid budget must block a turn");
        assert!(error.is("EngineConfigError") && error.message().contains("budget"));
        let turns = bridge.turns.borrow();
        assert_eq!(turns.iter().map(|turn| turn.disable_runtime_timeout).collect::<Vec<_>>(), [true, false, false]);
        assert_eq!(turns.iter().map(|turn| turn.chat_id).collect::<Vec<_>>(), [-1, -2, -3]);
        assert_eq!((turns[0].user_id, turns[0].chat_type.as_str(), turns[0].text.as_str()), (0, "bus", "Long task"));
    });
}

#[test]
fn every_turn_has_a_fresh_session() {
    run(async {
        let folder = Folder::new();
        let bridge = FakeBridge::answering("done");
        // The second handler stands for the worker after a restart.
        for prompt in ["one", "two"] {
            handle(&folder, "{}", bridge.clone(), prompt, 0).await;
        }
        let sessions: Vec<String> = bridge.turns.borrow().iter().map(|turn| turn.session_id_override.clone().unwrap()).collect();
        assert!(sessions.iter().all(|session| session.starts_with("tarobot-bus-") && session.len() == 48), "{sessions:?}");
        assert_ne!(sessions[0], sessions[1]);
    });
}

#[test]
fn a_successful_turn_is_counted_and_logged() {
    run(async {
        let folder = Folder::new();
        let result = handle(&folder, "{}", FakeBridge::new(|_| async { Ok(with_usage(0.33)) }), "hello", 2).await;
        assert!(result.success && result.text == "done" && result.from_instance.as_deref() == Some("worker"), "{result:?}");
        assert_eq!((result.protocol_version, result.capabilities.unwrap().len()), (Some(1), 2));
        let usage = tb_js::json::parse(&folder.read("worker/usage.json")).unwrap();
        assert_eq!(
            ["requestCount", "totalInputTokens", "totalOutputTokens", "totalCachedTokens", "totalCostUsd"].map(|key| usage.f64_prop(key).unwrap()),
            [1.0, 11.0, 7.0, 2.0, 0.33],
        );
        assert_eq!(
            events(&folder, "audit"),
            [obj! {
                "type": "bus.handle", "instanceName": "worker", "outcome": "success",
                "metadata": obj! { "fromInstance": "caller", "depth": 2, "durationMs": 0, "responseChars": 4 },
            }]
        );
        assert_eq!(
            events(&folder, "timeline"),
            [
                obj! { "type": "turn.started", "instanceName": "worker", "channel": "bus", "chatId": -1, "userId": 0, "metadata": obj! { "fromInstance": "caller", "depth": 2 } },
                obj! {
                    "type": "turn.completed", "instanceName": "worker", "channel": "bus", "chatId": -1, "userId": 0, "outcome": "success",
                    "metadata": obj! { "fromInstance": "caller", "depth": 2, "responseChars": 4, "durationMs": 0 },
                },
            ]
        );
    });
}

#[test]
fn reaching_and_exceeding_the_budget() {
    run(async {
        let folder = Folder::new();
        let bridge = FakeBridge::new(|_| async { Ok(with_usage(0.6)) });
        assert!(handle(&folder, r#"{"budgetUsd":0.5}"#, bridge.clone(), "hello", 0).await.success);
        let detail = "budget threshold reached: $0.6000 / $0.50";
        let audit = events(&folder, "audit");
        assert_eq!((audit[1].str_prop("type"), audit[1].str_prop("detail")), (Some("bus.reply"), Some(detail)));
        let timeline = events(&folder, "timeline");
        assert_eq!(
            timeline[1],
            obj! {
                "type": "budget.threshold_reached", "instanceName": "worker", "channel": "bus", "chatId": -1, "userId": 0, "detail": detail,
                "metadata": obj! { "fromInstance": "caller", "depth": 0, "totalCostUsd": 0.6, "budgetUsd": 0.5 },
            }
        );

        let refused = handle(&folder, r#"{"budgetUsd":0.5}"#, bridge.clone(), "hello", 0).await;
        assert_eq!((refused.success, refused.error_code.as_deref(), refused.retryable), (false, Some("budget_exhausted"), Some(false)));
        assert!(refused.error.unwrap().contains("Budget exhausted"));
        assert_eq!(bridge.turns.borrow().len(), 1);
        assert_eq!(
            events(&folder, "audit")[2],
            obj! {
                "type": "bus.reply", "instanceName": "worker", "outcome": "reply", "detail": "budget exhausted",
                "metadata": obj! { "fromInstance": "caller", "depth": 0, "durationMs": 0 },
            }
        );
        assert_eq!(events(&folder, "timeline").last().unwrap().str_prop("type"), Some("budget.blocked"));
    });
}

#[test]
fn a_result_that_races_the_cancellation_is_counted_but_not_delivered() {
    run(async {
        let folder = Folder::new();
        let abort = AbortController::new();
        let signal = abort.signal();
        let bridge = FakeBridge::new(move |_| {
            abort.abort();
            async { Ok(with_usage(0.01)) }
        });
        let handler = create_bus_talk_handler(bridge.clone(), &folder.bot("worker", "{}"), "worker");
        let result = handler(request("race", 0), signal.clone()).await.unwrap();
        assert_eq!((result.success, result.error_code.as_deref(), result.retryable), (false, Some("cancelled"), Some(false)));
        assert_eq!(tb_js::json::parse(&folder.read("worker/usage.json")).unwrap().f64_prop("totalCostUsd"), Some(0.01));
        let ends: Vec<Value> = events(&folder, "timeline").into_iter().filter(|event| event["type"] == "turn.completed").collect();
        assert_eq!(ends.iter().map(|event| event.str_prop("outcome")).collect::<Vec<_>>(), [Some("interrupted")]);
        assert_eq!(events(&folder, "audit")[0]["metadata"]["cancelled"], true);
        // Cancelled before it began: the engine is not asked at all.
        assert_eq!(handler(request("late", 0), signal).await.unwrap().error_code.as_deref(), Some("cancelled"));
        assert_eq!(bridge.turns.borrow().len(), 1);
    });
}

#[test]
fn turns_are_not_limited_here() {
    run(async {
        let folder = Folder::new();
        let waiting: Rc<RefCell<Vec<Deferred<TurnResponse>>>> = Rc::default();
        let queue = waiting.clone();
        let bridge = FakeBridge::new(move |_| {
            let turn = Deferred::new();
            queue.borrow_mut().push(turn.clone());
            turn.promise()
        });
        let handler = create_bus_talk_handler(bridge, &folder.bot("worker", "{}"), "worker");
        let talks: Vec<_> = (0..6).map(|index| Promise::start(handler(request(&format!("m{index}"), 0), AbortController::new().signal()))).collect();
        until("all turns run", || waiting.borrow().len() == 6).await;
        waiting.borrow().iter().for_each(|turn| assert!(turn.resolve(reply("done"))));
        for talk in talks {
            assert!(talk.await.unwrap().success);
        }
    });
}

#[test]
fn a_failed_turn_is_classified() {
    run(async {
        for (message, category, code) in
            [("unauthorized", "auth", "auth"), ("DeepSeek Harness agent failed: Content Exists Risk", "engine-content-policy", "engine_content_policy")]
        {
            let folder = Folder::new();
            let calls = Rc::new(Cell::new(0));
            let count = calls.clone();
            let bridge = FakeBridge::new(move |_| {
                count.set(count.get() + 1);
                async move { Err(JsError::new(message)) }
            });
            let result = handle(&folder, "{}", bridge, "hello", 1).await;
            assert_eq!(
                (result.success, result.error.as_deref(), result.error_code.as_deref(), result.retryable),
                (false, Some(message), Some(code), Some(false))
            );
            assert_eq!(calls.get(), 1);
            let metadata = obj! { "fromInstance": "caller", "depth": 1, "durationMs": 0, "failureCategory": category };
            assert_eq!(
                events(&folder, "audit"),
                [obj! { "type": "bus.handle", "instanceName": "worker", "outcome": "error", "detail": message, "metadata": metadata.clone() }]
            );
            assert_eq!(events(&folder, "timeline")[1]["metadata"], metadata);
        }
    });
}
