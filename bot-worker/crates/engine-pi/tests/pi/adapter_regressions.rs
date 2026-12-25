//! `pi-rpc-adapter.test.ts`: lifecycle regressions.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use tb_engine_api::EngineAdapter;
use tb_engine_api::errors::{INCOMPLETE_RESPONSE, IncompleteReason, incomplete_details};
use tb_engine_kit::Env;
use tb_engine_pi::pi_native_types::PiNativeEvent;
use tb_engine_pi::pi_rpc_client::PI_STARTUP;
use tb_engine_pi::pi_session_store::{PiSessionStore, PiSessionStoreOptions};
use tb_js::{AbortController, Deferred, Map, Value, json, spawn};
use tb_media::native_search_mcp::{MANAGED_SEARCH_MCP_NAME, NativeSearchMcpPlan};

use crate::common::*;

fn plan(keys: &[&str], values: &[(&str, &str)]) -> NativeSearchMcpPlan {
    let mut process_env = Env::new();
    for (key, value) in values {
        process_env.set(*key, *value);
    }
    NativeSearchMcpPlan {
        name: MANAGED_SEARCH_MCP_NAME.into(),
        command: "/synthetic/node".into(),
        args: vec!["/synthetic/search-mcp.js".into()],
        env_keys: keys.iter().map(|key| key.to_string()).collect(),
        process_env,
    }
}

fn with_search(setup: Setup, plan: NativeSearchMcpPlan) -> Setup {
    setup.options(move |options| options.native_search_mcp = Some(Rc::new(move || Some(plan.clone()))))
}

type Held = Rc<RefCell<Option<Box<dyn Fn()>>>>;

/// Holds the answer to the first `get_state`.
fn holds_first_state() -> (Held, Script) {
    let held = Held::default();
    let keep = held.clone();
    let script = script().on_command(move |command, pi| {
        if command["type"] != "get_state" || pi.sent("get_state").len() > 1 {
            return false;
        }
        let (pi, command) = (pi.clone(), command.clone());
        *keep.borrow_mut() = Some(Box::new(move || pi.handle(&command)));
        true
    });
    (held, script)
}

async fn until(held: &Held) {
    wait_for(|| held.borrow().is_some()).await;
}

fn release(held: &Held) {
    held.borrow().as_ref().unwrap()();
}

#[test]
fn does_not_leave_a_process_behind_when_it_is_destroyed_during_startup() {
    run(async {
        let (held, script) = holds_first_state();
        let r = Setup::pi(script).rig().await;
        let id = r.session().await;
        let turn = r.send(&id, &message("hi"));
        until(&held).await;
        let adapter = r.adapter.clone();
        let destroying = go(async move { adapter.destroy().await });
        pause(1).await;
        release(&held);
        destroying.await.unwrap();
        contains(refused(turn.await).message(), "destroyed");
        wait_for(|| r.pi().exited()).await;
        assert!(!r.adapter.has_pending_native_work());
    });
}

/// What a turn sends: prompts and stops, of all processes.
fn sent_to_pi(r: &Rig) -> Vec<String> {
    let kinds = r.spawner.all().iter().flat_map(|pi| pi.kinds()).collect::<Vec<_>>();
    kinds.into_iter().filter(|kind| matches!(kind.as_str(), "prompt" | "abort" | "clear_queue")).collect()
}

fn here(r: &Rig, message: Message) -> Message {
    let workspace = r.workspace.clone();
    message.set(|input| input.workspace_override = Some(workspace))
}

// A stop can arrive after `sendUserMessage` was called and before its turn exists: while the Bot
// configuration is read, while a start another caller began is awaited, or while the search server is
// registered. An abort listener attached afterwards is never called, so such a turn must not begin.

#[test]
fn sends_nothing_to_a_live_process_when_the_stop_comes_in_the_same_tick_as_the_message() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        r.send(&id, &here(&r, message("warm"))).await.unwrap();
        // Without an override the workspace is read from the Bot configuration first, which takes a file read.
        for overridden in [true, false] {
            let stop = AbortController::new();
            let stopped = message("stopped").stopped_by(&stop);
            let turn = r.send(&id, &if overridden { here(&r, stopped) } else { stopped });
            stop.abort();
            is_abort(turn.await);
        }
        assert_eq!(sent_to_pi(&r), ["prompt"]);
        // The process was left alone and has no turn: the next message runs on it.
        assert_eq!(r.say(&id, "next").await.text, "ok");
        assert_eq!(r.spawner.count(), 1);
    });
}

fn waits_for(gate: &Deferred<()>) -> Option<Rc<dyn Fn() -> tb_js::promise::LocalFuture<'static, ()>>> {
    let gate = gate.promise();
    Some(Rc::new(move || {
        let gate = gate.clone();
        Box::pin(async move { drop(gate.await) })
    }))
}

async fn registering(r: &Rig) {
    wait_for(|| r.spawner.count() == 1 && r.bridge().mcp_servers.borrow().len() == 1).await;
}

#[test]
fn sends_nothing_when_the_stop_comes_while_the_search_server_is_being_registered_and_keeps_the_process() {
    run(async {
        let gate = Deferred::new();
        let r = with_search(Setup { search_registration: waits_for(&gate), ..Setup::default() }, plan(&[], &[])).rig().await;
        let id = r.session().await;
        let stop = AbortController::new();
        let turn = r.send(&id, &message("stopped").stopped_by(&stop));
        registering(&r).await;
        stop.abort();
        gate.resolve(());
        is_abort(turn.await);
        assert!(sent_to_pi(&r).is_empty());
        assert_eq!(r.say(&id, "next").await.text, "ok");
        assert_eq!(r.spawner.count(), 1);
    });
}

fn usage(r: &Rig, id: &str) -> tb_js::Promise<Option<f64>> {
    let (adapter, id, workspace) = (r.adapter.clone(), id.to_owned(), r.workspace.clone());
    go(async move { Ok(adapter.get_context_usage(&id, Some(&workspace), false).await?.and_then(|usage| usage.context_window).map(|window| window as f64)) })
}

#[test]
fn sends_nothing_for_a_stopped_message_that_joined_another_callers_start_and_does_not_end_that_process() {
    run(async {
        let (held, script) = holds_first_state();
        let r = Setup::pi(script).rig().await;
        let id = r.session().await;
        let usage = usage(&r, &id);
        until(&held).await;
        let stop = AbortController::new();
        let turn = r.send(&id, &here(&r, message("stopped").stopped_by(&stop)));
        // The message is now waiting for the start the usage read began.
        pause(1).await;
        stop.abort();
        release(&held);
        is_abort(turn.await);
        assert_eq!(usage.await.unwrap(), Some(32000.0));
        assert!(sent_to_pi(&r).is_empty());
        assert!(!r.pi().exited());
        assert_eq!(r.say(&id, "next").await.text, "ok");
        assert_eq!(r.spawner.count(), 1);
    });
}

#[test]
fn does_not_hand_out_a_process_when_the_adapter_is_destroyed_or_pi_exits_while_the_search_server_is_being_registered() {
    run(async {
        let gate = Deferred::new();
        let retired = with_search(Setup { search_registration: waits_for(&gate), ..Setup::default() }, plan(&[], &[])).rig().await;
        let id = retired.session().await;
        let turn = retired.send(&id, &message("hi"));
        registering(&retired).await;
        // A second caller waiting for the same start gets no process either.
        let usage = usage(&retired, &id);
        pause(1).await;
        let adapter = retired.adapter.clone();
        let destroying = go(async move { adapter.destroy().await });
        gate.resolve(());
        destroying.await.unwrap();
        contains(refused(turn.await).message(), "destroyed");
        contains(refused(usage.await).message(), "destroyed");
        assert!(retired.pi().sent("prompt").is_empty() && retired.pi().sent("get_session_stats").is_empty());
        wait_for(|| retired.pi().exited()).await;
        assert!(!retired.adapter.has_pending_native_work());

        // Pi ends while the registration is still unanswered; answer only after the exit has been seen.
        let (exits, spawner) = (Rc::new(Cell::new(0)), Rc::new(RefCell::new(None::<Spawner>)));
        let known = spawner.clone();
        let registration: Rc<dyn Fn() -> tb_js::promise::LocalFuture<'static, ()>> = Rc::new(move || {
            exits.set(exits.get() + 1);
            let first = exits.get() == 1;
            let known = known.clone();
            Box::pin(async move {
                if first {
                    let pi = known.borrow().as_ref().unwrap().last();
                    pi.exit(Some(1), None);
                    pause(10).await;
                }
            })
        });
        let gone = with_search(Setup { search_registration: Some(registration), ..Setup::default() }, plan(&[], &[])).rig().await;
        *spawner.borrow_mut() = Some(gone.spawner.clone());
        let id = gone.session().await;
        let error = gone.fails(&id, &message("hi")).await;
        assert!(error.is(PI_STARTUP), "{error}");
        assert_eq!(error.get_str("reason").as_deref(), Some("exit"));
        // The ended process was not filed as this session's live one: the next message gets a process of its own.
        assert_eq!(gone.adapter.supports_session_steering(&id), Some(false));
        assert_eq!(gone.say(&id, "again").await.text, "ok");
        assert_eq!(gone.spawner.count(), 2);
    });
}

fn is_interrupted(error: &tb_js::JsError) {
    assert!(error.is(INCOMPLETE_RESPONSE), "{error}");
    assert_eq!(incomplete_details(error).unwrap().reason, IncompleteReason::Interrupted);
    contains(error.message(), "destroyed");
}

#[test]
fn fails_the_turn_whose_process_the_adapter_ends_when_it_is_destroyed_instead_of_returning_the_partial_reply() {
    run(async {
        // The run goes on after this reply.
        let r = Setup::pi(script().on_prompt(|run| run.reply("first half of the answer"))).rig().await;
        let id = r.session().await;
        let input = message("long task");
        let turn = r.send(&id, &input);
        wait_for(|| !input.of("assistant_text").is_empty()).await;
        r.adapter.destroy().await.unwrap();
        is_interrupted(&refused(turn.await));
        // What had been streamed is not presented as the finished answer.
        assert!(input.of("result").is_empty());
    });
}

#[test]
fn fails_a_command_turn_the_same_way_when_the_adapter_is_destroyed_while_its_command_is_running() {
    run(async {
        // Never answered.
        let r = Setup::pi(script().on_command(|command, _| command["type"] == "get_session_stats")).rig().await;
        let id = r.session().await;
        let input = message("/session");
        let turn = r.send(&id, &input);
        wait_for(|| r.spawner.count() > 0 && !r.pi().sent("get_session_stats").is_empty()).await;
        r.adapter.destroy().await.unwrap();
        is_interrupted(&refused(turn.await));
        // The command layer turns the lost process into reply text; that text is not this turn's result.
        assert!(input.of("result").is_empty());
    });
}

#[test]
fn puts_the_thinking_level_back_when_the_bot_effort_is_cleared_unless_the_conversation_chose_its_own() {
    run(async {
        let r = Setup::default().config(config("", "high")).rig().await;
        let (imposed, chosen) = (r.session().await, r.session().await);
        r.say(&imposed, "a").await;
        r.say(&chosen, "b").await;
        assert_eq!(r.chosen(&imposed).await.2, "high");
        r.native().set_thinking_level(&chosen, Some("low")).await.unwrap();
        r.write_config(config("", ""));
        r.say(&imposed, "a2").await;
        r.say(&chosen, "b2").await;
        // "medium" is what the session had before the Bot effort was applied.
        assert_eq!(r.chosen(&imposed).await.2, "medium");
        assert_eq!(r.chosen(&chosen).await.2, "low");
        assert!(r.record(&imposed).get("botDefaultThinking").is_none());
    });
}

#[test]
fn follows_a_session_replacement_an_extension_command_made_on_its_own() {
    run(async {
        let outside = "/synthetic/elsewhere/2026-01-01T00-00-02-000Z_ext-made.jsonl";
        let r = Setup::pi(script().commands([json!({ "name": "handoff", "source": "extension" })]).on_command(move |command, pi| {
            let mine = command["type"] == "prompt" && command["message"] == "/handoff";
            if mine {
                pi.set("sessionId", "ext-made");
                pi.set("sessionFile", outside);
                pi.respond(command, json!({ "disposition": "handled" }));
            }
            mine
        }))
        .rig()
        .await;
        let id = r.session().await;
        r.say(&id, "hello").await;
        let events = r.watch(&id);
        let input = message("/handoff");
        assert_eq!(r.send(&id, &input).await.unwrap().session_id.as_deref(), Some("ext-made"));
        let told: Vec<_> = input.of("session").iter().map(|event| event["sessionId"].clone()).collect();
        assert_eq!(told, [id.as_str(), "ext-made"]);
        let replaced = PiNativeEvent::SessionReplaced { previous_session_id: id, session_id: "ext-made".into(), reason: "native" };
        assert!(events.borrow().contains(&replaced));
        assert_eq!(r.record("ext-made")["externalPath"], outside);
        // The same process keeps serving the new session; the old id starts a process of its own.
        r.say("ext-made", "still here").await;
        assert_eq!(r.spawner.count(), 1);
    });
}

#[test]
fn notices_a_replacement_made_between_turns_and_never_keeps_two_processes_on_one_session() {
    run(async {
        let r = Setup::default().rig().await;
        let (first, second) = (r.session().await, r.session().await);
        r.say(&first, "a").await;
        r.say(&second, "b").await;
        let (one, two) = (r.spawner.at(0), r.spawner.at(1));
        one.set("sessionId", second.as_str());
        assert_eq!(r.say(&first, "after the switch").await.session_id.as_ref(), Some(&second));
        wait_for(|| two.exit_code.get() == Some(Some(0))).await;
        r.say(&second, "same process").await;
        assert_eq!(r.spawner.count(), 2);
        assert_eq!(one.sent("prompt").len(), 3);
    });
}

#[test]
fn gives_up_on_a_prompt_stuck_in_extension_preflight_and_ends_that_process() {
    run(async {
        // Only the first process swallows the prompt; its replacement behaves.
        let r = Setup::each(|index, _| if index == 0 { script().on_command(|command, _| command["type"] == "prompt") } else { script() }).rig().await;
        let id = r.session().await;
        let stop = AbortController::new();
        let turn = r.send(&id, &message("never acknowledged").stopped_by(&stop));
        wait_for(|| r.spawner.count() > 0 && !r.spawner.at(0).sent("prompt").is_empty()).await;
        let started = Instant::now();
        stop.abort();
        is_abort(turn.await);
        assert!(started.elapsed().as_millis() < 1_500);
        // `abort` cannot reach an extension handler, so the stop is only certain once the process is gone.
        wait_for(|| r.spawner.at(0).exit_code.get() == Some(None)).await;
        assert_eq!(r.say(&id, "fresh process").await.text, "ok");
        assert_eq!(r.spawner.count(), 2);
    });
}

#[test]
fn aborts_again_when_a_prompt_leaves_preflight_after_the_stop() {
    run(async {
        let held = Held::default();
        let keep = held.clone();
        let r = Setup::pi(script().on_prompt(|_| {}).on_command(move |command, pi| {
            if command["type"] != "prompt" {
                return false;
            }
            let (pi, command) = (pi.clone(), command.clone());
            *keep.borrow_mut() = Some(Box::new(move || pi.handle(&command)));
            true
        }))
        .options(|options| options.cancel_grace_ms = Some(400))
        .rig()
        .await;
        let id = r.session().await;
        let stop = AbortController::new();
        let turn = r.send(&id, &message("late start").stopped_by(&stop));
        until(&held).await;
        stop.abort();
        wait_for(|| r.pi().sent("abort").len() == 1).await;
        release(&held);
        is_abort(turn.await);
        assert_eq!(r.pi().sent("abort").len(), 2);
        assert!(!r.pi().running() && !r.pi().exited());
    });
}

#[test]
fn has_no_inactivity_deadline_when_the_host_disabled_runtime_limits() {
    run(async {
        let gate = Deferred::new();
        let setup = Setup::pi(script().held(&gate, "late but fine")).options(|options| {
            options.inactivity_timeout_ms = Some(Some(30));
            options.turn_timeout_ms = Some(Some(30));
        });
        let r = setup.rig().await;
        let id = r.session().await;
        let turn = r.send(&id, &message("slow").set(|input| input.disable_runtime_timeout = true));
        pause(120).await;
        gate.resolve(());
        assert_eq!(turn.await.unwrap().text, "late but fine");
    });
}

#[test]
fn shows_extension_notices_to_the_owner_and_keeps_status_widgets_and_title_as_state() {
    run(async {
        let r = Setup::pi(script().on_prompt(|run| {
            let pi = &run.pi;
            pi.ui(json!({ "id": "n", "method": "notify", "message": "indexing done", "notifyType": "info" }));
            pi.ui(json!({ "id": "s", "method": "setStatus", "statusKey": "git", "statusText": "\u{1b}[38;5;5mmain ✓\u{1b}[0m\u{7}" }));
            let lines = json!(["\u{1b}[31mone\u{1b}[0m", "two\u{202e}"]);
            pi.ui(json!({ "id": "w", "method": "setWidget", "widgetKey": "todo", "widgetLines": lines, "widgetPlacement": "belowEditor" }));
            pi.ui(json!({ "id": "t", "method": "setTitle", "title": "pi - project\u{0}" }));
            pi.ui(json!({ "id": "e", "method": "set_editor_text", "text": "\u{1b}[36mtry this next\u{1b}[0m" }));
            run.answer("answer");
        }))
        .rig()
        .await;
        let id = r.session().await;
        let input = message("go");
        let response = r.send(&id, &input).await.unwrap();
        // Marked, so it cannot be read as something the model wrote.
        assert!(input.texts().contains(&"[Pi extension] indexing done".to_owned()));
        assert!(input.texts().contains(&"[Pi extension] Suggested input:\ntry this next".to_owned()));
        assert_eq!(response.text, "answer");
        let ui = r.native().get_state(&id).await.unwrap().to_value()["ui"].clone();
        // A proposal for the composer; the revision lets a UI tell a new proposal from one it already offered.
        let expected = json!({
            "status": { "git": "main ✓" }, "widgets": { "todo": { "lines": ["one", "two"], "placement": "belowEditor" } }, "title": "pi - project",
            "editorText": { "text": "try this next", "revision": 1 },
        });
        assert_eq!(ui, expected);

        r.pi().ui(json!({ "id": "n2", "method": "notify", "message": "background job finished" }));
        r.pi().ui(json!({ "id": "s2", "method": "setStatus", "statusKey": "git" }));
        pause(20).await;
        assert_eq!(r.native().get_state(&id).await.unwrap().ui.status, Map::new());
        let next = message("next");
        r.send(&id, &next).await.unwrap();
        // Said while no turn was running: delivered at the start of the next one, once.
        assert_eq!(next.texts()[0], "[Pi extension] background job finished");
        let third = message("third");
        r.send(&id, &third).await.unwrap();
        assert!(!third.texts().contains(&"[Pi extension] background job finished".to_owned()));
    });
}

#[test]
fn carries_out_the_live_native_command_instead_of_steering_the_model_with_it() {
    for text in ["/model fakeprov2/dup-model", "  /model fakeprov2/dup-model  "] {
        run(async {
            let gate = Deferred::new();
            let r = Setup::pi(script().held(&gate, "done")).rig().await;
            let id = r.session().await;
            let input = message("long");
            let turn = r.send(&id, &input);
            r.running().await;
            for text in [text, "/tree", "/login", "actually, use tabs"] {
                assert!(r.steer(&id, text).await.unwrap(), "{text}");
            }
            assert_eq!(models(&r.pi()), ["fakeprov2/dup-model"]);
            assert_eq!(field(&r.pi(), "steer", "message"), ["actually, use tabs"]);
            gate.resolve(());
            turn.await.unwrap();
            contains(&input.text(), "fakeprov2/dup-model");
            assert!(input.texts().contains(&"/tree can run once the current reply has finished.".to_owned()));
            contains(&input.text(), "pi auth login");
        });
    }
}

#[test]
fn registers_the_host_search_server_for_the_process_only_with_credentials_for_the_server_alone() {
    run(async {
        let outcomes: Rc<RefCell<Vec<bool>>> = Rc::default();
        let sink = outcomes.clone();
        let search = plan(&["BRAVE_API_KEY", "MISSING_KEY"], &[("BRAVE_API_KEY", "s3cr$t!")]);
        let setup = Setup::with_bridge(|bridges| {
            script().on_prompt(move |run| {
                let (bridge, sink) = (bridges.last(), sink.clone());
                spawn(async move {
                    for name in [format!("mcp__{MANAGED_SEARCH_MCP_NAME}__web_search"), "mcp__other__web_search".to_owned()] {
                        let answer = bridge.approve(wants("other", &name)).await;
                        sink.borrow_mut().push(answer.allow);
                    }
                    run.answer("ok");
                });
            })
        });
        let r = with_search(setup.config(normal()), search.clone()).rig().await;
        let id = r.session().await;
        r.say(&id, "search").await;
        let registered = r.bridge().mcp_servers.borrow().clone();
        assert_eq!((registered.len(), registered[0].as_array().unwrap().len()), (1, 1));
        let server = &registered[0][0];
        assert_eq!(server["name"], MANAGED_SEARCH_MCP_NAME);
        assert_eq!((&server["config"]["command"], &server["config"]["args"]), (&json!("/synthetic/node"), &json!(["/synthetic/search-mcp.js"])));
        assert_eq!((&server["config"]["exposure"], &server["config"]["env"]), (&json!("direct"), &json!({ "BRAVE_API_KEY": "s3cr$$t!" })));
        // The key reaches the MCP child through the bridge; it is not in Pi's own environment or arguments.
        lacks(&format!("{:?} {:?}", r.pi().args, r.pi().env), "s3cr");
        assert_eq!(*outcomes.borrow(), [true, false]);

        let owned = with_search(Setup::default().config(normal()), search).rig().await;
        let own: Value = json!({ "mcpServers": { "brave-search": { "command": "npx", "args": ["server-brave-search"], "enabled": false } } });
        write(&owned.root.path("agent/mcp.json"), &own.to_string());
        let id = owned.session().await;
        owned.say(&id, "search").await;
        // The owner has a search server of their own, here deliberately disabled: that decision stands.
        assert!(owned.bridge().mcp_servers.borrow().is_empty());
    });
}

#[test]
fn keeps_both_records_when_two_sessions_are_first_written_at_the_same_time() {
    run(async {
        let root = TempDir::new("pi-store");
        let store = || PiSessionStore::new(PiSessionStoreOptions { state_dir: root.0.clone(), child_env: Env::new(), home_dir: None });
        let first = store();
        let source = |name: &str| vec![("modelSource", Some(Value::from(name)))];
        let (one, two, three) = tokio::join!(
            first.update_record("session-one", source("session")),
            first.update_record("session-two", source("native")),
            first.set_trust_decision("/synthetic/ws", "yes")
        );
        one.unwrap();
        two.unwrap();
        three.unwrap();
        let state: Value = serde_json::from_str(&read(&root.path("pi/state.json"))).unwrap();
        assert_eq!(state["sessions"]["session-one"]["modelSource"], "session");
        assert_eq!(state["sessions"]["session-two"]["modelSource"], "native");
        assert_eq!(store().trust_decision("/synthetic/ws").await.unwrap().as_deref(), Some("yes"));
    });
}
