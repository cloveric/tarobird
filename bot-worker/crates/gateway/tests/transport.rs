//! The connection against a scripted Hub on a real socket; the cases follow
//! tests/gateway-transport-limits, -liveness, -scoped-transport and
//! -metadata-timeout.
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use support::{Bot, Hub, message, obliging, run, until};
use tb_gateway::transport::{Delivery, GatewayTransport, GatewayTransportOptions, Release};
use tb_js::json::ValueExt;
use tb_js::{Deferred, JsError, Value, json, obj};
use tb_protocol::fragments::FRAGMENT_CAPABILITY;
use tb_protocol::fragments_node::frame_parts;
use tb_protocol::index::MAX_FRAME_BYTES;

fn input(id: &str) -> Value {
    obj! {
        "v": 1, "type": "instance.message",
        "message": obj! {
            "id": id, "conversationId": "chat", "authorId": "owner", "authorType": "user",
            "blocks": [obj! { "type": "text", "text": "Do this once" }], "status": "complete", "version": 1, "createdAt": 1
        },
        "conversation": obj! {
            "id": "chat", "type": "direct", "title": "Fixture", "ownerId": "owner", "botIds": ["bot"], "archived": false, "createdAt": 1
        },
    }
}

#[test]
fn refuses_other_addresses() {
    let mut options = GatewayTransportOptions {
        url: String::new(),
        bot_id: "bot".into(),
        secret: "fixture".into(),
        state_dir: "/nonexistent".into(),
        engine: None,
        model: None,
        effort: None,
        engine_quota_account_match: false,
        external_route_alert_unconfigured: false,
        host_bound: false,
        on_warning: None,
    };
    for (url, valid) in [
        ("ws://127.0.0.1:4000/instance", true),
        ("ws://[::1]:4000/instance", true),
        ("wss://127.0.0.1:4000/instance", false),
        ("ws://127.0.0.1:4000/other", false),
        ("ws://user@127.0.0.1:4000/instance", false),
        ("ws://example.com/instance", false),
        ("ws://127.0.0.1.example.com/instance", false),
    ] {
        options.url = url.into();
        assert_eq!(GatewayTransport::new(options.clone()).is_ok(), valid, "{url}");
    }
}

#[test]
fn rejects_new_oversized_requests_before_journaling_without_fragments() {
    run(async {
        let requests: Rc<RefCell<Vec<String>>> = Rc::default();
        let seen = requests.clone();
        let hub = Hub::start(move |link, frame| {
            if frame.str_prop("type") == Some("instance.request") {
                seen.borrow_mut().push(frame.str_prop("method").unwrap().to_owned());
            }
            obliging(&[])(link, frame);
        })
        .await;
        let bot = Bot::new(&hub.url);
        bot.ready().await;
        assert!(bot.transport.capabilities().is_empty());
        for _ in 0..4 {
            let error = bot.transport.request("publish", obj! { "text": "x".repeat(MAX_FRAME_BYTES) }).await.unwrap_err();
            assert_eq!(message(&error), "hub_update_required");
        }
        bot.transport.request("conversation", obj! { "conversationId": "fixture" }).await.unwrap();
        assert_eq!(*requests.borrow(), ["conversation"]);
        assert_eq!(*bot.warnings.borrow(), ["hub_update_required"; 4]);
        assert!(bot.outbox().is_empty());
        until("idle", || !bot.transport.is_busy()).await;
        bot.transport.disconnect().await.unwrap();
    });
}

#[test]
fn preserves_a_durable_large_request_for_an_older_hub() {
    run(async {
        let hub = Hub::start(obliging(&[])).await;
        let saved = obj! { "v": 1, "type": "instance.request", "id": "saved", "method": "publish", "params": obj! { "text": "saved answer".repeat(MAX_FRAME_BYTES / 10) } };
        let bot = Bot::with(&hub.url, "codex", Some(std::slice::from_ref(&saved)));
        bot.transport.connect().await.unwrap();
        until("warning", || bot.warnings.borrow().iter().any(|code| code == "hub_update_required")).await;
        assert_eq!(bot.outbox(), [saved]);
        assert!(bot.transport.is_busy(), "an unresolved delivery must not be reported as done");
        bot.transport.disconnect().await.unwrap();
    });
}

#[test]
fn carries_large_messages_in_fragments_both_ways() {
    run(async {
        let received: Rc<Cell<usize>> = Rc::default();
        let seen = received.clone();
        let large = "é🐦x".repeat(500_000);
        let back = large.clone();
        let hub = Hub::start(move |link, frame| match frame.str_prop("type") {
            Some("instance.hello") => link.ready(&[FRAGMENT_CAPABILITY]),
            Some("instance.request") => {
                seen.set(frame["params"]["text"].as_str().unwrap().len());
                let reply = json::stringify(&obj! { "v": 1, "type": "instance.result", "id": frame["id"], "result": back.as_str() });
                for part in frame_parts(&reply).unwrap() {
                    link.raw(part);
                }
            }
            _ => {}
        })
        .await;
        let bot = Bot::new(&hub.url);
        bot.ready().await;
        let reply = bot.transport.request("publish", obj! { "text": large.as_str() }).await.unwrap();
        assert_eq!(received.get(), large.len());
        assert_eq!(reply.as_str(), Some(large.as_str()));
        until("idle", || !bot.transport.is_busy()).await;
        bot.transport.disconnect().await.unwrap();
    });
}

#[test]
fn never_persists_or_replays_a_live_command() {
    run(async {
        let seen: Rc<RefCell<Vec<String>>> = Rc::default();
        let methods = seen.clone();
        let hub = Hub::start(move |link, frame| match frame.str_prop("type") {
            Some("instance.hello") => link.ready(&[]),
            Some("instance.request") => {
                methods.borrow_mut().push(frame.str_prop("method").unwrap().to_owned());
                link.close();
            }
            _ => {}
        })
        .await;
        let bot = Bot::new(&hub.url);
        bot.ready().await;
        let error = bot.transport.request_live("workbench.command", obj! { "requestId": "live" }, None).await.unwrap_err();
        assert_eq!(message(&error), "gateway_disconnected");
        until("second connection", || hub.connections() == 2).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(*seen.borrow(), ["workbench.command"]);
        assert!(!bot.transport.is_busy());
        for (method, code) in [
            ("workbench.command", "workbench_requires_live_request"),
            ("canvas.agent.read", "canvas_agent_requires_live_request"),
            ("plugin.agent.call", "plugin_agent_requires_live_request"),
            ("queue.take", "queue_pull_requires_live_slot"),
            ("history.read", "history_requires_live_request"),
            ("history.anchor", "history_unsupported"),
        ] {
            assert_eq!(message(&bot.transport.request(method, obj! {}).await.unwrap_err()), code);
        }
        bot.transport.disconnect().await.unwrap();
        assert_eq!(message(&bot.transport.request("publish", obj! {}).await.unwrap_err()), "gateway_stopped");
    });
}

#[test]
fn an_aborted_live_command_has_an_unknown_outcome() {
    run(async {
        let hub = Hub::start(|link, frame| {
            if frame.str_prop("type") == Some("instance.hello") {
                link.ready(&[]);
            }
        })
        .await;
        let bot = Bot::new(&hub.url);
        bot.ready().await;
        let abort = tb_js::AbortController::new();
        let signal = abort.signal();
        let (error, ()) = tokio::join!(bot.transport.request_live("workbench.command", obj! {}, Some(&signal)), async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            abort.abort();
        });
        assert_eq!(message(&error.unwrap_err()), "workbench_outcome_unknown");
        assert!(!bot.transport.is_busy());
        bot.transport.disconnect().await.unwrap();
    });
}

/// (method, capability, code)
const OPTIONAL: [(&str, &str, &str); 4] = [
    ("input.progress", tb_protocol::native_input::NATIVE_INPUT_CAPABILITY, "native_input_unsupported"),
    ("run.scope.write", tb_protocol::run::RUN_SCOPES_CAPABILITY, "run_scopes_unsupported"),
    ("steer.outcome", tb_protocol::steering_outcome::STEERING_OUTCOME_CAPABILITY, "steering_outcome_unsupported"),
    ("groupDiscussion.lateReply", tb_protocol::group_discussion::GROUP_DISCUSSION_LATE_REPLY_CAPABILITY, "group_discussion_late_reply_unsupported"),
];

#[test]
fn retires_optional_requests_before_replay_to_a_rolled_back_hub() {
    run(async {
        for (method, _, _) in OPTIONAL {
            let saved: Vec<Value> = [method, "run.write", "publish"]
                .iter()
                .enumerate()
                .map(|(index, method)| obj! { "v": 1, "type": "instance.request", "id": format!("saved_{index}"), "method": method, "params": obj! { "receipt": index } })
                .collect();
            let received: Rc<RefCell<Vec<Value>>> = Rc::default();
            let seen = received.clone();
            let hub = Hub::start(move |link, frame| {
                if frame.str_prop("type") == Some("instance.request") {
                    seen.borrow_mut().push(frame.clone());
                    if frame.str_prop("method") == Some(method) {
                        link.close();
                        return;
                    }
                }
                obliging(&[])(link, frame);
            })
            .await;
            let bot = Bot::with(&hub.url, "claude", Some(&saved));
            bot.transport.connect().await.unwrap();
            until("two requests", || received.borrow().len() == 2).await;
            assert_eq!(*received.borrow(), saved[1..]);
            until("empty outbox", || !bot.transport.is_busy()).await;
            assert!(bot.outbox().is_empty());
            assert_eq!(hub.connections(), 1);
            bot.transport.disconnect().await.unwrap();
        }
    });
}

#[test]
fn rejects_an_optional_request_after_capability_loss_and_replays_the_reply() {
    run(async {
        for (method, capability, code) in OPTIONAL {
            let after: Rc<RefCell<Vec<String>>> = Rc::default();
            let before: Rc<Cell<usize>> = Rc::default();
            let (replayed, counted) = (after.clone(), before.clone());
            let hub = Hub::start(move |link, frame| match frame.str_prop("type") {
                Some("instance.hello") if link.index == 1 => link.ready(&[capability]),
                Some("instance.hello") => link.ready(&[]),
                Some("instance.request") if link.index == 1 => counted.set(counted.get() + 1),
                Some("instance.request") => {
                    replayed.borrow_mut().push(frame.str_prop("method").unwrap().to_owned());
                    link.answer(&frame, "reply-saved".into());
                }
                _ => {}
            })
            .await;
            let bot = Bot::new(&hub.url);
            bot.ready().await;
            let scope = bot.transport.enqueue(method, obj! { "receipt": "scope" }).unwrap();
            let reply = bot.transport.enqueue("publish", obj! { "text": "complete final reply" }).unwrap();
            until("both arrive", || before.get() == 2).await;
            hub.link(1).close();
            assert_eq!(message(&scope.response.await.unwrap_err()), code);
            assert_eq!(reply.response.await.unwrap().as_str(), Some("reply-saved"));
            assert_eq!(*after.borrow(), ["publish"]);
            assert!(bot.outbox().is_empty());
            bot.transport.disconnect().await.unwrap();
        }
    });
}

#[test]
fn a_silent_connection_is_replaced_and_the_same_publication_replayed() {
    run(async {
        let received: Rc<RefCell<Vec<String>>> = Rc::default();
        let seen = received.clone();
        let hub = Hub::start(move |link, frame| match frame.str_prop("type") {
            Some("instance.hello") => link.ready(&[]),
            Some("instance.request") => {
                seen.borrow_mut().push(frame.str_prop("id").unwrap().to_owned());
                // The first response is lost after the Hub commits it.
                if link.index > 1 {
                    link.answer(&frame, "saved".into());
                } else {
                    link.freeze();
                }
            }
            _ => {}
        })
        .await;
        let bot = Bot::new(&hub.url);
        bot.ready().await;
        let publication = bot.transport.enqueue("publish", obj! { "text": "final answer" }).unwrap();
        until("first copy", || received.borrow().len() == 1).await;
        for _ in 0..2 {
            tokio::time::pause();
            tokio::time::advance(Duration::from_millis(30_001)).await;
            tokio::time::resume();
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(publication.response.await.unwrap().as_str(), Some("saved"));
        assert!(bot.warnings.borrow().iter().any(|code| code == "gateway_heartbeat_timeout"));
        assert_eq!((hub.connections(), bot.boots.get()), (2, 1));
        let ids = received.borrow().clone();
        assert_eq!((ids.len(), ids[0] == ids[1]), (2, true));
        assert!(bot.outbox().is_empty());
        bot.transport.disconnect().await.unwrap();
    });
}

#[test]
fn a_responsive_connection_survives_heartbeats_while_recovery_is_pending() {
    run(async {
        let hub = Hub::start(obliging(&[])).await;
        let bot = Bot::new(&hub.url);
        let held: Deferred<()> = Deferred::new();
        let (waiting, booted) = (held.promise(), bot.boots.clone());
        bot.transport.on_boot(move || {
            booted.set(booted.get() + 1);
            Box::pin(waiting.clone())
        });
        bot.ready().await;
        for beat in 1..=4 {
            tokio::time::pause();
            tokio::time::advance(Duration::from_millis(30_001)).await;
            tokio::time::resume();
            until("ping", || hub.pings.get() == beat).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!(hub.connections(), 1);
        }
        assert!(bot.transport.is_busy());
        held.resolve(());
        until("idle", || !bot.transport.is_busy()).await;
        bot.transport.disconnect().await.unwrap();
    });
}

#[test]
fn reconnects_when_the_hub_never_becomes_ready() {
    run(async {
        let hub = Hub::start(|link, frame| {
            if link.index > 1 {
                obliging(&[])(link, frame);
            }
        })
        .await;
        let bot = Bot::new(&hub.url);
        bot.transport.connect().await.unwrap();
        until("first connection", || hub.connections() == 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(15_001)).await;
        tokio::time::resume();
        until("boot", || bot.boots.get() == 1).await;
        assert_eq!(*bot.warnings.borrow(), ["gateway_ready_timeout"]);
        assert_eq!(hub.connections(), 2);
        bot.transport.disconnect().await.unwrap();
    });
}

#[test]
fn stale_input_does_not_cross_the_boot_barrier() {
    for phase in ["reconnect", "closed", "stop"] {
        run(async move {
            let hub = Hub::start(|link, frame| {
                if frame.str_prop("type") == Some("instance.hello") {
                    link.ready(&[]);
                    link.send(input("prompt"));
                }
            })
            .await;
            let bot = Bot::new(&hub.url);
            let held: Deferred<()> = Deferred::new();
            let (waiting, booted) = (held.promise(), bot.boots.clone());
            bot.transport.on_boot(move || {
                booted.set(booted.get() + 1);
                Box::pin(waiting.clone())
            });
            let invoked: Rc<RefCell<Vec<Delivery>>> = Rc::default();
            let deliveries = invoked.clone();
            bot.transport.on_message(move |delivery| {
                deliveries.borrow_mut().push(delivery);
                Box::pin(async { Ok(()) })
            });
            bot.ready().await;
            tokio::time::sleep(Duration::from_millis(30)).await;
            match phase {
                "reconnect" => {
                    hub.link(1).close();
                    until("second connection", || hub.connections() == 2).await;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    held.resolve(());
                    until("idle", || !bot.transport.is_busy()).await;
                    assert_eq!(invoked.borrow().len(), 1);
                    assert_eq!(invoked.borrow()[0].message["id"], "prompt");
                }
                "closed" => {
                    hub.link(1).close();
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    held.resolve(());
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    assert!(invoked.borrow().is_empty());
                }
                _ => {
                    let transport = bot.transport.clone();
                    let stopped = tb_js::Promise::start(async move { transport.disconnect().await });
                    held.resolve(());
                    stopped.await.unwrap();
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    assert!(invoked.borrow().is_empty());
                }
            }
            assert_eq!(bot.boots.get(), 1);
            bot.transport.disconnect().await.unwrap();
        });
    }
}

#[test]
fn concurrent_requests_share_a_write_and_replay_in_order() {
    run(async {
        let observed: Rc<RefCell<Vec<i64>>> = Rc::default();
        let seen = observed.clone();
        let hub = Hub::start(move |link, frame| {
            if frame.str_prop("type") == Some("instance.request") {
                seen.borrow_mut().push(frame["params"]["position"].as_i64().unwrap());
            }
            obliging(&[])(link, frame);
        })
        .await;
        let bot = Bot::new(&hub.url);
        let sends: Vec<_> = (0..40).map(|position| bot.transport.enqueue("publish", obj! { "position": position }).unwrap()).collect();
        for send in &sends {
            send.persisted.clone().await.unwrap();
        }
        let positions: Vec<i64> = bot.outbox().iter().map(|request| request["params"]["position"].as_i64().unwrap()).collect();
        assert_eq!(positions, (0..40).collect::<Vec<_>>());
        bot.transport.connect().await.unwrap();
        for send in sends {
            send.response.await.unwrap();
        }
        assert_eq!(*observed.borrow(), (0..40).collect::<Vec<_>>());
        assert!(bot.outbox().is_empty());
        bot.transport.disconnect().await.unwrap();
    });
}

#[test]
fn a_connection_lost_during_a_blocked_replay_does_not_hold_the_next_one() {
    run(async {
        let hub = Hub::start(|link, frame| {
            if link.index == 1 {
                // Accepts the Bot and then stops reading, like a Hub that hangs.
                link.ready(&[FRAGMENT_CAPABILITY]);
                link.freeze();
                return;
            }
            obliging(&[FRAGMENT_CAPABILITY])(link, frame);
        })
        .await;
        let saved = obj! { "v": 1, "type": "instance.request", "id": "saved", "method": "publish", "params": obj! { "text": "saved answer".repeat(700_000) } };
        let bot = Bot::with(&hub.url, "codex", Some(std::slice::from_ref(&saved)));
        bot.transport.connect().await.unwrap();
        until("first connection", || hub.connections() == 1).await;
        let later = bot.transport.enqueue("publish", obj! { "text": "later" }).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        hub.link(1).close();
        until("second connection", || hub.connections() == 2).await;
        tokio::time::timeout(Duration::from_secs(30), later.response).await.expect("the later answer arrives").unwrap();
        until("idle", || !bot.transport.is_busy()).await;
        assert!(bot.outbox().is_empty());
        tokio::time::timeout(Duration::from_secs(2), bot.transport.disconnect()).await.expect("stops").unwrap();
    });
}

#[test]
fn a_failed_write_rejects_its_requests_and_keeps_the_committed_ones() {
    run(async {
        let bot = Bot::new("ws://127.0.0.1:1/instance");
        bot.transport.enqueue("publish", obj! { "index": 0 }).unwrap().persisted.await.unwrap();
        // A folder in place of the file makes the next replace fail.
        let file = format!("{}/gateway-outbox.json", bot.directory);
        let before = std::fs::read(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(format!("{file}/occupied")).unwrap();
        for index in 1..=3 {
            let sent = bot.transport.enqueue("publish", obj! { "index": index }).unwrap();
            assert!(sent.persisted.await.is_err());
            assert!(sent.response.await.is_err());
        }
        std::fs::remove_dir_all(&file).unwrap();
        std::fs::write(&file, before).unwrap();
        bot.transport.enqueue("publish", obj! { "index": 4 }).unwrap().persisted.await.unwrap();
        let saved: Vec<i64> = bot.outbox().iter().map(|request| request["params"]["index"].as_i64().unwrap()).collect();
        assert_eq!(saved, [0, 4]);
        bot.transport.disconnect().await.unwrap();
    });
}

#[test]
fn a_stopped_connection_can_be_used_again() {
    run(async {
        let hub = Hub::start(obliging(&[])).await;
        let bot = Bot::new(&hub.url);
        for _ in 0..2 {
            bot.transport.connect().await.unwrap();
            bot.transport.request("conversation", obj! { "conversationId": "fixture" }).await.unwrap();
            until("idle", || !bot.transport.is_busy()).await;
            bot.transport.disconnect().await.unwrap();
        }
        assert_eq!(bot.boots.get(), 1);
    });
}

#[test]
fn settings_calls_end_before_the_hub_gives_up_unless_already_written() {
    run(async {
        let answers: Rc<RefCell<Vec<Value>>> = Rc::default();
        let seen = answers.clone();
        let hub = Hub::start(move |link, frame| match frame.str_prop("type") {
            Some("instance.hello") => {
                link.ready(&[]);
                for (id, method) in [("before", "model.set"), ("after", "effort.set"), ("other", "status.get"), ("fails", "status.fail")] {
                    link.send(obj! { "v": 1, "type": "instance.call", "id": id, "method": method, "params": obj! {}, "timeoutMs": 400 });
                }
            }
            Some("instance.result") => seen.borrow_mut().push(frame),
            _ => {}
        })
        .await;
        let bot = Bot::new(&hub.url);
        bot.transport.on_call(|method, _, meta| {
            Box::pin(async move {
                match method.as_str() {
                    // Waits for something and is told to give up in time.
                    "model.set" => Err(meta.signal.unwrap().cancelled().await),
                    // The irrevocable write has begun: no false "timed out".
                    "effort.set" => {
                        let _commit: Release = meta.on_commit_start.unwrap()();
                        Err(meta.signal.unwrap().cancelled().await)
                    }
                    "status.get" => {
                        assert!(meta.signal.is_none() && meta.deadline_at.is_none());
                        Ok(obj! { "ok": true })
                    }
                    _ => Err(JsError::new("private detail")),
                }
            })
        });
        bot.transport.connect().await.unwrap();
        until("answers", || answers.borrow().len() == 4).await;
        let outcome = |id: &str| {
            let answers = answers.borrow();
            let answer = answers.iter().find(|answer| answer["id"] == id).unwrap();
            answer.str_prop("error").map_or_else(|| json::stringify(&answer["result"]), str::to_owned)
        };
        assert_eq!(
            [outcome("before"), outcome("after"), outcome("other"), outcome("fails")],
            ["gateway_call_timeout", "gateway_call_failed", "{\"ok\":true}", "gateway_call_failed"]
        );
        bot.transport.disconnect().await.unwrap();
    });
}

#[test]
fn takes_queued_input_and_holds_settings_back_until_it_is_admitted() {
    run(async {
        let order: Rc<RefCell<Vec<&'static str>>> = Rc::default();
        let hub = Hub::start(|link, frame| match frame.str_prop("type") {
            Some("instance.hello") => link.ready(&[tb_protocol::prompt_queue::PROMPT_QUEUE_PULL_CAPABILITY]),
            Some("instance.request") if frame.str_prop("method") == Some("queue.take") => {
                if frame["params"]["conversationId"] == "empty" {
                    link.answer(&frame, Value::Null);
                    return;
                }
                let queued = input("queued");
                link.answer(&frame, obj! { "message": queued["message"], "conversation": queued["conversation"], "ticketNotice": true });
                link.send(obj! { "v": 1, "type": "instance.call", "id": "set", "method": "model.set", "params": obj! {} });
            }
            _ => {}
        })
        .await;
        let bot = Bot::new(&hub.url);
        let called = order.clone();
        bot.transport.on_call(move |_, _, _| {
            called.borrow_mut().push("settings");
            Box::pin(async { Ok(Value::Null) })
        });
        bot.ready().await;
        let accepted = order.clone();
        let taken = bot.transport.take_queued("chat", move |_| accepted.borrow_mut().push("accepted")).await.unwrap().unwrap();
        assert_eq!((taken.message["id"].as_str(), taken.ticket_notice, taken.canvas_connected), (Some("queued"), Some(true), false));
        until("settings", || order.borrow().len() == 2).await;
        assert_eq!(*order.borrow(), ["accepted", "settings"]);
        assert!(bot.transport.take_queued("empty", |_| unreachable!()).await.unwrap().is_none());
        bot.transport.disconnect().await.unwrap();
    });
}

/// The worker side of `tests/gateway-title-summary-report.test.ts`: exactly one
/// of the two reports, and none before the service knows the engine.
#[test]
fn reports_at_hello_whether_the_engine_can_write_titles() {
    run(async {
        use tb_protocol::conversation_title::{TITLE_SUMMARY_CAPABILITY, TITLE_SUMMARY_UNSUPPORTED_CAPABILITY};
        for (known, expected) in [(None, None), (Some(true), Some(TITLE_SUMMARY_CAPABILITY)), (Some(false), Some(TITLE_SUMMARY_UNSUPPORTED_CAPABILITY))] {
            let frames: Rc<RefCell<Vec<Value>>> = Rc::default();
            let seen = frames.clone();
            let hub = Hub::start(move |link, frame| {
                seen.borrow_mut().push(frame.clone());
                obliging(&[])(link, frame);
            })
            .await;
            let bot = Bot::new(&hub.url);
            if let Some(can_write) = known {
                bot.transport.set_title_summary(can_write);
            }
            bot.ready().await;
            let hello = frames.borrow()[0].clone();
            let reported: Vec<_> = hello["capabilities"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
            let reported: Vec<_> = reported.into_iter().filter(|name| name.starts_with("conversations.title-summary")).collect();
            assert_eq!(reported, expected.into_iter().collect::<Vec<_>>());
            bot.transport.disconnect().await.unwrap();
        }
    });
}

#[test]
fn announces_the_stored_settings_and_refreshes_them() {
    run(async {
        let frames: Rc<RefCell<Vec<Value>>> = Rc::default();
        let seen = frames.clone();
        let hub = Hub::start(move |link, frame| {
            seen.borrow_mut().push(frame.clone());
            obliging(&[])(link, frame);
        })
        .await;
        let bot = Bot::new(&hub.url);
        let config = format!("{}/config.json", bot.directory);
        std::fs::write(&config, r#"{"engine":"codex","model":"new","effort":"high","workspacePath":" /work "}"#).unwrap();
        bot.ready().await;
        let hello = frames.borrow()[0].clone();
        let shown = |status: &Value| ["engine", "model", "effort", "workspacePath"].map(|key| status[key].as_str().unwrap_or("-").to_owned());
        assert_eq!(shown(&hello), ["codex", "new", "high", "/work"]);
        assert_eq!((hello["botId"].as_str(), hello["secret"].as_str()), (Some("bot"), Some("fixture")));
        std::fs::write(&config, r#"{"engine":"codex","model":"newer"}"#).unwrap();
        bot.transport.refresh_status().await.unwrap();
        // Damaged settings keep the last valid ones.
        std::fs::write(&config, "{").unwrap();
        bot.transport.refresh_status().await.unwrap();
        until("two refreshes", || frames.borrow().len() == 3).await;
        for frame in &frames.borrow()[1..] {
            assert_eq!(frame["type"], "ping");
            assert_eq!(shown(&frame["status"])[..3], ["codex", "newer", ""]);
        }
        bot.transport.disconnect().await.unwrap();
    });
}

#[test]
fn a_damaged_frame_drops_the_connection_and_backs_off() {
    run(async {
        let hub = Hub::start(|link, frame| match frame.str_prop("type") {
            Some("instance.hello") if link.index == 1 => link.raw("{".into()),
            Some("instance.hello") if link.index == 2 => link.send(obj! { "v": 1, "type": "unknown" }),
            _ => obliging(&[])(link, frame),
        })
        .await;
        let bot = Bot::new(&hub.url);
        let started = std::time::Instant::now();
        bot.transport.connect().await.unwrap();
        until("boot", || bot.boots.get() == 1).await;
        assert_eq!(*bot.warnings.borrow(), ["gateway_receive_failed"; 2]);
        // 250 ms, then 500 ms.
        assert!(started.elapsed() >= Duration::from_millis(740), "{:?}", started.elapsed());
        bot.transport.disconnect().await.unwrap();
    });
}
