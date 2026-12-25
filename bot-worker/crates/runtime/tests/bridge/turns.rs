//! `tests/bridge.test.ts`: one message from the App to the engine, with the
//! bridge cases of `engine-override`, `persona-engine-wiring`,
//! `cron-conversation-context` and `engine-cli-update-restart`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::{ConversationScope, CoreBridge, ReplyContext, TurnInput};
use tb_engine_api::*;
use tb_js::{AbortController, Deferred, JsError, Promise, Res, json};
use tb_media::telemetry::{TelemetryAdapter, TelemetryTags};
use tb_media::turn_pool::{FileTurnPool, FileTurnPoolOptions, TurnPoolMetadata};
use tb_runtime::{BridgeOptions, Sessions};
use tb_state::turn_lock::bridge_conversation_lock_id;

use crate::support::*;

#[derive(Default)]
struct Telemetry {
    metrics: RefCell<Vec<(String, f64, TelemetryTags)>>,
    errors: RefCell<Vec<(String, TelemetryTags)>>,
    broken: Cell<bool>,
}

impl Telemetry {
    fn metric(&self, name: &str) -> Vec<f64> {
        self.metrics.borrow().iter().filter(|(known, ..)| known == name).map(|(_, value, _)| *value).collect()
    }
}

#[async_trait(?Send)]
impl TelemetryAdapter for Telemetry {
    async fn record_metric(&self, name: &str, value: f64, tags: TelemetryTags) -> Res {
        self.metrics.borrow_mut().push((name.to_owned(), value, tags));
        if self.broken.get() { Err(JsError::new("telemetry unavailable")) } else { Ok(()) }
    }
    async fn record_error(&self, error: &JsError, tags: TelemetryTags) -> Res {
        self.errors.borrow_mut().push((error.message().to_owned(), tags));
        if self.broken.get() { Err(JsError::new("telemetry unavailable")) } else { Ok(()) }
    }
}

/// Sends one message through a fresh bridge; answers what the engine received.
async fn received(options: BridgeOptions, input: TurnInput) -> UserMessageInput {
    let (sessions, adapter) = (ScriptedSessions::of(&unique("turn")), Adapter::answering("done"));
    run(&bridge_with(sessions, &adapter, options), input).await.unwrap();
    adapter.sent(0)
}

#[test]
fn a_message_goes_through_the_current_session() {
    local(async {
        let session = unique("telegram-84");
        let (sessions, adapter) = (ScriptedSessions::of(&session), Adapter::answering("done"));
        let answer = run(&bridge(sessions.clone(), &adapter), TurnInput { locale: Some(Locale::Zh), ..message("hello") }).await.unwrap();
        assert_eq!(answer.text, "done");
        assert_eq!(sessions.create.calls(), [ConversationScope { chat_id: 84, ..ConversationScope::default() }]);
        let (id, sent) = adapter.send.last();
        assert_eq!((id, sent.text.as_str(), sent.locale), (session, "hello", Some(Locale::Zh)));
        assert_eq!((sent.instructions, sent.turn_instructions, sent.request_output_dir, sent.engine_override), (None, None, None, None));
        assert!(sent.files.is_empty() && !sent.disable_runtime_timeout && sent.conversation_key.is_none());
        assert!(sessions.bound().is_empty(), "the engine confirmed no session");
    });
}

#[test]
fn native_goal_evidence_passes_through_unchanged() {
    local(async {
        let receipt = json!({ "command": "set", "acknowledged": true, "state": "active", "objective": "Verify the result", "capped": true });
        let update = json!({ "state": "accepted", "objective": "Verify the result" });
        let response = AdapterResponse {
            native_goal: Some(receipt),
            usage: Some(AdapterUsage { input_tokens: 10, output_tokens: 2, ..AdapterUsage::default() }),
            ..answer("Turn ended")
        };
        let (reported, answered) = (update.clone(), response.clone());
        let adapter = Adapter::new(move |_, input| {
            input.on_native_goal.unwrap()(reported.clone());
            ok(answered.clone())
        });
        let seen: Rc<RefCell<Vec<_>>> = Rc::default();
        let updates = seen.clone();
        let input = TurnInput { on_native_goal: Some(Rc::new(move |update| updates.borrow_mut().push(update))), ..message("/goal Verify the result") };
        assert_eq!(run(&bridge(ScriptedSessions::of(&unique("goal")), &adapter), input).await.unwrap(), response);
        assert_eq!(*seen.borrow(), [update]);
        assert_eq!(adapter.send.count(), 1);
    });
}

#[test]
fn a_session_that_keeps_its_provisional_id_is_stored_and_resumed() {
    local(async {
        for by_event in [true, false] {
            let f = Stored::new();
            let scope = ConversationScope::new(84, "lark:app_topic");
            let adapter = Adapter::new(move |session_id, input| {
                reply(async move {
                    if by_event {
                        emit(&input, session_event(&session_id)).await?;
                        emit(&input, session_event(&session_id)).await?;
                    }
                    Ok(answer_from("native answer", &session_id))
                })
            });
            let bridge = bridge(f.clone(), &adapter);
            run(&bridge, message_in(&scope, "hello")).await.unwrap();
            let native = f.session(&scope).await.unwrap();
            assert!(native.starts_with("tarobot-84-"));
            assert_eq!(*f.bound.borrow(), std::slice::from_ref(&native));
            assert_eq!(f.store.load().await.unwrap().chats.len(), 1);
            run(&bridge, message_in(&scope, "resume")).await.unwrap();
            assert_eq!(adapter.sessions(), [native.clone(), native.clone()]);
            f.bound.borrow_mut().clear();
            let one_off = unique("one_off");
            run(&bridge, TurnInput { session_id_override: Some(one_off.clone()), ..message_in(&scope, "hello") }).await.unwrap();
            assert_eq!(adapter.send.last().0, one_off);
            assert_eq!(*adapter.released.borrow(), [one_off]);
            assert!(f.bound.borrow().is_empty());
            assert_eq!(f.session(&scope).await.unwrap(), native);
        }
    });
}

#[test]
fn an_empty_session_override_counts_as_none() {
    local(async {
        let session = unique("ordinary");
        let native = unique("native");
        let (sessions, confirmed) = (ScriptedSessions::of(&session), native.clone());
        let adapter = Adapter::new(move |_, _| ok(answer_from("done", &confirmed)));
        run(&bridge(sessions.clone(), &adapter), TurnInput { session_id_override: Some(String::new()), ..message("hello") }).await.unwrap();
        assert_eq!(adapter.sessions(), [session]);
        assert_eq!(sessions.bound(), [native]);
    });
}

#[test]
fn joins_runtime_instructions_and_keeps_turn_guidance_apart() {
    local(async {
        let reads = Rc::new(Cell::new(0));
        let counted = reads.clone();
        let options = BridgeOptions {
            runtime_instructions: Some(Rc::new(move || {
                counted.set(counted.get() + 1);
                Some("  Runtime contract\n".to_owned())
            })),
            ..BridgeOptions::default()
        };
        let guided = |text: &str| Some(text.to_owned());
        let input = TurnInput { instructions: guided("Caller contract"), turn_instructions: guided("Verify this turn's delivery"), ..message("hello") };
        let sent = received(options.clone(), input).await;
        assert_eq!(reads.get(), 1);
        assert_eq!(sent.instructions.as_deref(), Some("Runtime contract\n\nCaller contract"));
        assert_eq!(sent.turn_instructions.as_deref(), Some("Verify this turn's delivery"));
        let sent = received(options, TurnInput { instructions: guided(" \n"), turn_instructions: guided(""), ..message("hello") }).await;
        assert_eq!((sent.instructions.as_deref(), sent.turn_instructions), (Some("Runtime contract"), None));
    });
}

#[test]
fn quotes_the_message_that_is_answered() {
    local(async {
        let quoting =
            |text: &str| TurnInput { reply_context: Some(ReplyContext { message_id: "99".to_owned(), text: text.to_owned() }), ..message("answer this") };
        let sent = received(BridgeOptions::default(), quoting("quoted text")).await;
        assert_eq!(sent.text, "answer this\n\n[Quoted message #99]\nquoted text");
        let sent = received(BridgeOptions::default(), quoting("")).await;
        assert_eq!(sent.text, "answer this\n\n[Quoted message #99]\n(no text content)");
        let plain = "/continue --upload archive-1\n\n[Archive Analysis Context]\nContinue from extracted workspace.";
        assert_eq!(received(BridgeOptions::default(), message(plain)).await.text, plain);
    });
}

#[test]
fn only_an_explicit_wish_removes_the_runtime_limit() {
    local(async {
        for (text, flag, disabled) in [
            ("请执行任务：把这批图都跑完，不设超时。", false, true),
            ("Run it with No Timeout please", false, true),
            ("把整套测试跑完", true, true),
            ("请执行任务：卸载 browser harness。", false, false),
        ] {
            let sent = received(BridgeOptions::default(), TurnInput { disable_runtime_timeout: flag, ..message(text) }).await;
            assert_eq!(sent.disable_runtime_timeout, disabled, "{text}");
        }
    });
}

#[test]
fn passes_output_folder_and_turn_environment_without_instructions() {
    local(async {
        let env = vec![("CCTB_SEND_TOKEN".to_owned(), "synthetic".to_owned())];
        let folder = r"C:\tmp\workspace\.telegram-out\req-123".to_owned();
        let input = TurnInput { extra_env: Some(env.clone()), request_output_dir: Some(folder.clone()), ..message("generate a file") };
        let sent = received(BridgeOptions::default(), input.clone()).await;
        assert_eq!((sent.extra_env, sent.request_output_dir, sent.instructions), (Some(env), Some(folder), None));
        let adapter = Adapter::answering("done");
        adapter.no_turn_env.set(true);
        run(&bridge(ScriptedSessions::of(&unique("env")), &adapter), input).await.unwrap();
        assert_eq!(adapter.sent(0).extra_env, None);
    });
}

#[test]
fn forwards_the_engine_override_of_one_turn() {
    local(async {
        let chosen = EngineOverride { model: Some("gpt-5.5".to_owned()), ..EngineOverride::default() };
        let sent = received(BridgeOptions::default(), TurnInput { engine_override: Some(chosen.clone()), ..message("Hello") }).await;
        assert_eq!(sent.engine_override, Some(chosen));
    });
}

/// The bridge part of `cron-conversation-context.test.ts`.
#[test]
fn a_scheduled_turn_works_in_the_given_workspace_without_touching_the_binding() {
    local(async {
        let (f, adapter) = (Stored::new(), Adapter::new(|session_id, _| ok(answer_from("report", &session_id))));
        let surface = bridge(f.clone(), &adapter).create_authenticated_surface().unwrap();
        let (scope, native) = (ConversationScope::new(1, "lark:gw_first"), unique("native_first"));
        f.select(&scope, &native).await;
        for one_off in [None, Some(unique("tarobot-cron"))] {
            let input = TurnInput {
                session_id_override: one_off.clone(),
                workspace_override: Some("/synthetic/external".to_owned()),
                ..message_in(&scope, "Send the report")
            };
            surface.handle_authorized_message(input).await.unwrap();
            let (session, sent) = adapter.send.last();
            assert_eq!((session, sent.workspace_override.as_deref()), (one_off.unwrap_or_else(|| native.clone()), Some("/synthetic/external")));
            assert_eq!(f.session(&scope).await.as_deref(), Some(&*native));
        }
    });
}

fn tools(instructions: &str, turn: &str, for_session: Option<AppPlatformTools>) -> AppPlatformTools {
    AppPlatformTools {
        background_artifact_signal: None,
        codex_background_artifacts: None,
        definitions: Rc::default(),
        instructions: instructions.to_owned(),
        turn_instructions: Some(turn.to_owned()),
        execution_instructions: None,
        is_registered: Rc::new(|_| ok(true)),
        for_session: for_session.map(|tools| -> Rc<dyn Fn(String) -> Reply<Option<AppPlatformTools>>> { Rc::new(move |_| ok(Some(tools.clone()))) }),
        register: Rc::new(|_| ok(())),
        call: Rc::new(|_| ok(ToolCallResult::default())),
    }
}

/// `persona-engine-wiring.test.ts`
#[test]
fn names_the_file_of_the_bot_in_every_kind_of_turn() {
    local(async {
        let file = "/bots/alpha/workspace/AGENTS.md";
        let options = BridgeOptions { bot_instructions_path: Some(file.to_owned()), ..BridgeOptions::default() };
        let native = tools("Current native contract", "Current turn", Some(tools("Compatible native contract", "Compatible turn", None)));
        for app_platform_tools in [None, Some(native)] {
            let input = TurnInput {
                instructions: Some("Stable contract".to_owned()),
                turn_instructions: Some("Delivery guidance".to_owned()),
                app_platform_tools,
                ..message("Reload your AGENTS.md")
            };
            let sent = received(options.clone(), input).await;
            let guidance = sent.turn_instructions.unwrap();
            assert!(guidance.contains(file) && guidance.ends_with("\n\nDelivery guidance"), "{guidance}");
            assert_eq!(sent.instructions.as_deref(), Some("Stable contract"));
            if let Some(tools) = sent.app_platform_tools {
                let guidance = tools.turn_instructions.unwrap();
                assert!(guidance.contains(file) && guidance.ends_with("\n\nCurrent turn"), "{guidance}");
                let selected = tools.for_session.unwrap()("test-session".to_owned()).await.unwrap().unwrap();
                let guidance = selected.turn_instructions.unwrap();
                assert!(guidance.contains(file) && guidance.ends_with("\n\nCompatible turn"), "{guidance}");
                assert_eq!(selected.instructions, "Compatible native contract");
            }
        }
    });
}

#[test]
fn validates_an_external_thread_only_when_the_engine_can() {
    local(async {
        let adapter = Adapter::answering("done");
        let bridge = bridge(ScriptedSessions::of("unused"), &adapter);
        assert_eq!(bridge.validate_codex_thread("thread-123", None).await.unwrap_err().message(), "codex thread validation unsupported");
        assert_eq!(bridge.list_external_sessions(None, None).await.unwrap_err().message(), "external session listing unsupported");
        adapter.validate.always(|_| ok(None));
        assert_eq!(bridge.validate_codex_thread("thread-123", None).await.unwrap(), None);
        assert_eq!(adapter.validate.calls(), ["thread-123"]);
    });
}

/// An engine whose turns wait for `finish`, noting what has started.
fn holding(name: &'static str, started: &Rc<RefCell<Vec<&'static str>>>, finish: Promise<()>) -> Rc<Adapter> {
    let started = started.clone();
    Adapter::new(move |_, _| {
        started.borrow_mut().push(name);
        let finish = finish.clone();
        reply(async move {
            finish.await?;
            Ok(answer(name))
        })
    })
}

#[test]
fn turns_of_one_native_session_run_in_order_across_bridges() {
    local(async {
        let started: Rc<RefCell<Vec<_>>> = Rc::default();
        let (finish, session) = (Deferred::new(), unique("shared-engine-session"));
        let first_engine = holding("first", &started, finish.promise());
        let second_engine = holding("second", &started, Promise::resolved(()));
        let sessions = || ScriptedSessions::of(&session);
        let first = start(&bridge(sessions(), &first_engine), message("first"));
        until(|| *started.borrow() == ["first"]).await;
        let waits: Rc<RefCell<Vec<_>>> = Rc::default();
        let noted = waits.clone();
        let input = TurnInput {
            chat_id: 85,
            turn_lock_wait_notify_after_ms: Some(0),
            on_turn_lock_wait: Some(Rc::new(move |event| {
                noted.borrow_mut().push((event.session_id, event.waited_ms));
                ok(())
            })),
            ..message("second")
        };
        let second = start(&bridge(sessions(), &second_engine), input);
        until(|| !waits.borrow().is_empty()).await;
        sleep(25).await;
        assert_eq!(*started.borrow(), ["first"]);
        assert_eq!(waits.borrow()[0].0, session);
        finish.resolve(());
        assert_eq!((first.await.unwrap().text.as_str(), second.await.unwrap().text.as_str()), ("first", "second"));
        assert_eq!(*started.borrow(), ["first", "second"]);
        assert_eq!(waits.borrow().len(), 1, "one notice for one wait");
    });
}

#[test]
fn the_session_is_looked_up_inside_the_lock_of_the_conversation() {
    local(async {
        let started: Rc<RefCell<Vec<_>>> = Rc::default();
        let finish = Deferred::new();
        let sessions = ScriptedSessions::of(&unique("logical-session"));
        let first_engine = holding("chat", &started, finish.promise());
        let second_engine = holding("cron", &started, Promise::resolved(()));
        let scope = ConversationScope::new(84, "lark:oc_cron_race");
        let first = start(&bridge(sessions.clone(), &first_engine), message_in(&scope, "chat turn"));
        until(|| first_engine.send.count() == 1).await;
        let waits: Rc<RefCell<Vec<_>>> = Rc::default();
        let noted = waits.clone();
        let input = TurnInput {
            turn_lock_wait_notify_after_ms: Some(0),
            on_turn_lock_wait: Some(Rc::new(move |event| {
                noted.borrow_mut().push(event.session_id);
                ok(())
            })),
            ..message_in(&scope, "cron turn")
        };
        let second = start(&bridge(sessions.clone(), &second_engine), input);
        until(|| !waits.borrow().is_empty()).await;
        assert_eq!(*waits.borrow(), [bridge_conversation_lock_id(84, None, Some("lark:oc_cron_race"), Some(&sessions.namespace))]);
        // Otherwise the second turn would use a session the first may replace.
        assert_eq!((sessions.create.count(), second_engine.send.count()), (1, 0));
        finish.resolve(());
        first.await.unwrap();
        second.await.unwrap();
        assert_eq!((sessions.create.count(), second_engine.send.count()), (2, 1));
    });
}

#[test]
fn a_shared_pool_limits_turns_of_different_sessions() {
    local(async {
        let (root, prefix) = (temp("pool"), unique("session"));
        let sessions = ScriptedSessions::of("replaced");
        let named = prefix.clone();
        sessions.create.always(move |scope| ok(format!("{named}-{}", scope.chat_id)));
        let finish = Deferred::new();
        let held = finish.promise();
        let adapter = Adapter::new(move |session_id, _| {
            let held = held.clone();
            reply(async move {
                if session_id.ends_with("-84") {
                    held.await?;
                }
                Ok(answer(&session_id))
            })
        });
        let turn_pool = FileTurnPool::new(FileTurnPoolOptions {
            max_active: 1.0,
            pool_path: Some(root.join("pool.json")),
            poll_interval_ms: Some(5),
            ..FileTurnPoolOptions::default()
        });
        let bridge = bridge_with(sessions, &adapter, BridgeOptions { turn_pool: Some(turn_pool), ..BridgeOptions::default() });
        let first = start(&bridge, message("first"));
        until(|| adapter.send.count() == 1).await;
        let waits: Rc<RefCell<Vec<_>>> = Rc::default();
        let noted = waits.clone();
        let input = TurnInput {
            chat_id: 85,
            turn_pool_wait_notify_after_ms: Some(0),
            on_turn_pool_wait: Some(Rc::new(move |event| {
                noted.borrow_mut().push((event.active_count, event.max_active));
                ok(())
            })),
            ..message("second")
        };
        let second = start(&bridge, input);
        until(|| !waits.borrow().is_empty()).await;
        assert_eq!((waits.borrow()[0], adapter.send.count()), ((1, 1), 1));
        finish.resolve(());
        assert_eq!((first.await.unwrap().text, second.await.unwrap().text), (format!("{prefix}-84"), format!("{prefix}-85")));
    });
}

#[test]
fn records_every_turn_and_survives_broken_telemetry() {
    local(async {
        let telemetry = Rc::new(Telemetry::default());
        let adapter = Rc::new(Adapter::default());
        let usage = AdapterUsage { input_tokens: 10, output_tokens: 5, cached_tokens: Some(2), cost_usd: Some(0.03), ..AdapterUsage::default() };
        adapter.send.once(move |_| ok(AdapterResponse { usage: Some(usage.clone()), ..answer("done") }));
        adapter.send.once(|_| fail("engine failed"));
        adapter.send.always(|_| ok(answer("done")));
        let mut telemetry_tags = TelemetryTags::new();
        telemetry_tags.insert("instanceName".to_owned(), "alpha".into());
        let options = BridgeOptions { telemetry: Some(telemetry.clone()), telemetry_tags, ..BridgeOptions::default() };
        let bridge = bridge_with(ScriptedSessions::of(&unique("telemetry")), &adapter, options);
        run(&bridge, message("hello")).await.unwrap();
        let names: Vec<_> = telemetry.metrics.borrow().iter().map(|(name, ..)| name.clone()).collect();
        assert_eq!(names, ["run_e2e_ms", "tokens_in", "tokens_out", "tokens_cached", "cost_usd"]);
        assert_eq!((telemetry.metric("tokens_in"), telemetry.metric("cost_usd")), (vec![10.0], vec![0.03]));
        let tags = telemetry.metrics.borrow()[0].2.clone();
        assert_eq!(serde_json::to_value(tags).unwrap(), json!({ "instanceName": "alpha", "outcome": "success", "chatType": "private" }));
        telemetry.metrics.borrow_mut().clear();
        assert_eq!(run(&bridge, message("fail")).await.unwrap_err().message(), "engine failed");
        assert_eq!(telemetry.metric("command_fail"), [1.0]);
        let errors = telemetry.errors.borrow().clone();
        assert_eq!(errors.len(), 1);
        assert_eq!(serde_json::to_value(&errors[0].1).unwrap(), json!({ "instanceName": "alpha", "outcome": "error", "phase": "turn", "chatType": "private" }));
        telemetry.broken.set(true);
        assert_eq!(run(&bridge, message("again")).await.unwrap().text, "done");
    });
}

/// `engine-cli-update-restart.test.ts`: the message goes back to the queue.
#[test]
fn a_deferred_message_is_no_failure() {
    local(async {
        let telemetry = Rc::new(Telemetry::default());
        let adapter = Adapter::answering("unused");
        let options = BridgeOptions { telemetry: Some(telemetry.clone()), ..BridgeOptions::default() };
        let bridge = bridge_with(Stored::new(), &adapter, options);
        let deferred = JsError::class(&["ReceiptDeferredError"], "deferred");
        let thrown = deferred.clone();
        let input = TurnInput { assert_before_engine_start: Some(Rc::new(move || Err(thrown.clone()))), ..message("later") };
        assert!(run(&bridge, input).await.unwrap_err().same(&deferred));
        assert_eq!(adapter.send.count(), 0);
        assert!(telemetry.metrics.borrow().is_empty() && telemetry.errors.borrow().is_empty());
    });
}

#[test]
fn an_announced_session_is_bound_once() {
    local(async {
        let native = unique("native");
        let sessions = ScriptedSessions::of(&unique("provisional"));
        let id = native.clone();
        let adapter = Adapter::new(move |_, input| {
            let id = id.clone();
            reply(async move {
                emit(&input, session_event(&id)).await?;
                Ok(answer_from("done", &id))
            })
        });
        let (events, observe) = recorder();
        let result = run(&bridge(sessions.clone(), &adapter), TurnInput { on_engine_event: Some(observe), ..message("hello") }).await.unwrap();
        assert_eq!(result, answer_from("done", &native));
        assert_eq!((adapter.send.count(), sessions.bound()), (1, vec![native.clone()]));
        assert_eq!(*events.borrow(), [session_event(&native)]);
    });
}

#[test]
fn simultaneous_announcements_share_one_binding() {
    local(async {
        let native = unique("native");
        let sessions = ScriptedSessions::of(&unique("provisional"));
        let stored = Deferred::new();
        let written = stored.promise();
        sessions.bind.always(move |_| reply(written.clone()));
        let (id, binds) = (native, sessions.clone());
        let adapter = Adapter::new(move |_, input| {
            let (id, binds, stored) = (id.clone(), binds.clone(), stored.clone());
            reply(async move {
                let (first, second) = (emit(&input, session_event(&id)), emit(&input, session_event(&id)));
                assert_eq!(binds.bind.count(), 1);
                assert!(!first.is_settled() && !second.is_settled());
                stored.resolve(());
                first.await?;
                second.await?;
                Ok(answer_from("done", &id))
            })
        });
        run(&bridge(sessions.clone(), &adapter), message("hello")).await.unwrap();
        assert_eq!(sessions.bind.count(), 1);
    });
}

#[test]
fn the_answer_binds_again_when_the_announcement_could_not() {
    local(async {
        let native = unique("native");
        let sessions = ScriptedSessions::of(&unique("provisional"));
        sessions.bind.once(|_| fail("store unavailable"));
        let id = native.clone();
        let adapter = Adapter::new(move |_, input| {
            let id = id.clone();
            reply(async move {
                assert_eq!(emit(&input, session_event(&id)).await.unwrap_err().message(), "store unavailable");
                Ok(answer_from("done", &id))
            })
        });
        run(&bridge(sessions.clone(), &adapter), message("hello")).await.unwrap();
        assert_eq!(sessions.bound(), [native.clone(), native]);
    });
}

#[test]
fn a_topic_keeps_its_own_conversation() {
    local(async {
        let sessions = ScriptedSessions::of(&unique("topic-session"));
        let native = unique("topic-session-2");
        let id = native.clone();
        let adapter = Adapter::new(move |_, _| ok(answer_from("done", &id)));
        let scope = ConversationScope { chat_id: -100123, message_thread_id: Some(7), conversation_key: Some("chat:-100123:topic:7".to_owned()) };
        let surface = bridge(sessions.clone(), &adapter).create_authenticated_surface().unwrap();
        surface.handle_authorized_message(TurnInput { chat_type: "supergroup".to_owned(), ..message_in(&scope, "hello topic") }).await.unwrap();
        assert_eq!(sessions.create.calls(), std::slice::from_ref(&scope));
        assert_eq!(sessions.bind.calls(), [(scope, native)]);
        assert_eq!(adapter.sent(0).conversation_key.as_deref(), Some("chat:-100123:topic:7"));
    });
}

#[test]
fn a_stopped_message_never_reaches_the_engine() {
    local(async {
        let (adapter, stop) = (Adapter::answering("unused"), AbortController::new());
        let sessions = ScriptedSessions::of(&unique("stopped"));
        stop.abort_with(JsError::new("stopped before it began"));
        let input = TurnInput { abort_signal: Some(stop.signal()), ..message("hello") };
        assert_eq!(run(&bridge(sessions.clone(), &adapter), input).await.unwrap_err().message(), "stopped before it began");
        assert_eq!((adapter.send.count(), sessions.create.count()), (0, 0));
    });
}

#[test]
fn the_first_event_that_follows_the_input_commits_it() {
    local(async {
        let committed = Rc::new(Cell::new(0));
        let (count, seen) = (committed.clone(), committed.clone());
        let adapter = Adapter::new(move |_, input| {
            let seen = seen.clone();
            reply(async move {
                for value in [
                    json!({ "type": "session", "sessionId": "" }),
                    json!({ "type": "native_input_wait", "status": "started" }),
                    json!({ "type": "context_compaction", "id": "c", "status": "started" }),
                ] {
                    emit(&input, event(value)).await?;
                }
                assert_eq!(seen.get(), 0);
                emit(&input, text_event("Working")).await?;
                assert_eq!(seen.get(), 1);
                Ok(answer("done"))
            })
        });
        let input = TurnInput { on_engine_input_committed: Some(Rc::new(move || count.set(count.get() + 1))), ..message("hello") };
        run(&bridge(ScriptedSessions::of(&unique("commit")), &adapter), input).await.unwrap();
        // The answer itself is a receipt as well.
        assert_eq!(committed.get(), 2);
    });
}

#[test]
fn the_pool_learns_which_conversation_and_session_waits() {
    local(async {
        let root = temp("pool-metadata");
        let pool_path = root.join("pool.json");
        let turn_pool = FileTurnPool::new(FileTurnPoolOptions { max_active: 2.0, pool_path: Some(pool_path.clone()), ..FileTurnPoolOptions::default() });
        let session = unique("pooled");
        let adapter = Adapter::new(move |_, _| ok(answer(&std::fs::read_to_string(&pool_path).unwrap())));
        let options = BridgeOptions {
            turn_pool: Some(turn_pool),
            turn_pool_metadata: TurnPoolMetadata { instance_name: Some("alpha".to_owned()), ..TurnPoolMetadata::default() },
            ..BridgeOptions::default()
        };
        let sessions: Rc<dyn Sessions> = ScriptedSessions::of(&session);
        let lease = run(&bridge_with(sessions, &adapter, options), message_in(&ConversationScope::new(84, "lark:pooled"), "hello")).await.unwrap().text;
        for part in [r#""instanceName":"#, "alpha", r#""conversationKey":"#, "lark:pooled", &session] {
            assert!(lease.contains(part), "{part} in {lease}");
        }
    });
}
