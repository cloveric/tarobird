//! `pi-foreign-run-settle`, `pi-idle-sweep-race`, `pi-start-cancel` and
//! `pi-command-turn-instructions`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::{EngineAdapter, IsCurrentSession};
use tb_engine_pi::pi_bridge_host::open_pi_bridge_endpoint;
use tb_js::{AbortController, Promise, json};
use tb_media::native_search_mcp::{MANAGED_SEARCH_MCP_NAME, NativeSearchMcpPlan};

use crate::common::*;

/// Pi defers a prompt that arrives while it is emitting `agent_settled`, so
/// the other run's `agent_settled` reaches the adapter before the prompt's
/// answer. That earlier settle is not the end of the owner's turn.
#[test]
fn waits_for_the_run_its_own_prompt_started_when_an_extensions_run_settles_first() {
    run(async {
        let answers = |run: Run| {
            tb_js::spawn(async move {
                pause(20).await;
                run.answer("the owner's answer");
            });
        };
        let script = script().on_prompt(answers).on_command(|command, pi| {
            if command["type"] == "prompt" && pi.streaming() {
                // The extension's run ends while the prompt waits; Pi then runs the prompt itself.
                pi.set("isStreaming", false);
                pi.send(json!({ "type": "agent_end", "messages": [], "willRetry": false }));
                pi.send(json!({ "type": "agent_settled", "aborted": false }));
            }
            false
        });
        let r = Setup { bridge: false, ..Setup::pi(script) }.options(|options| options.turn_timeout_ms = Some(Some(5_000))).rig().await;
        let id = r.session().await;
        r.say(&id, "warm up").await;
        // An extension's own run is going when the owner writes.
        r.pi().set("isStreaming", true);
        r.pi().send(json!({ "type": "agent_start" }));
        pause(20).await;
        assert_eq!(r.say(&id, "question").await.text, "the owner's answer");
    });
}

/// The turn ends only when a notice that arrived while its result was being delivered has been delivered too.
#[test]
fn a_native_command_waits_for_a_notice_that_arrives_while_its_result_is_delivered() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        r.say(&id, "warm up").await;
        let (pi, shown) = (r.pi(), Rc::new(RefCell::new(Vec::new())));
        let seen = shown.clone();
        let command = message("/session").set(|input| {
            input.on_engine_event = Some(Rc::new(move |event| {
                let kind = json!(event)["type"].as_str().unwrap().to_owned();
                if kind == "result" {
                    pi.ui(json!({ "id": "n", "method": "notify", "message": "indexing done" }));
                }
                let seen = seen.clone();
                go(async move {
                    pause(20).await;
                    seen.borrow_mut().push(kind);
                    Ok(())
                })
            }));
        });
        r.send(&id, &command).await.unwrap();
        assert_eq!(*shown.borrow(), ["session", "result", "assistant_text"]);
    });
}

type Held = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;

/// The idle sweep of an expired worker, whose question to Pi is out until it is released.
async fn sweeping() -> (Rig, String, Promise<()>, Held) {
    let (hold, held) = (Rc::new(Cell::new(false)), Held::default());
    let (holds, keep) = (hold.clone(), held.clone());
    let script = script().models([model("alpha", "one"), model("alpha", "two")]).on_command(move |command, pi| {
        if command["type"] != "get_state" || !holds.replace(false) {
            return false;
        }
        let (command, pi) = (command.clone(), pi.clone());
        *keep.borrow_mut() = Some(Box::new(move || pi.handle(&command)));
        true
    });
    let setup = Setup { bridge: false, ..Setup::pi(script) }.native_default(None);
    let r = setup.options(|options| options.idle_worker_ttl_ms = Some(40)).rig().await;
    let id = r.session().await;
    r.say(&id, "hi").await;
    pause(60).await;
    hold.set(true);
    let swept = r.adapter.sweep_idle_workers();
    wait_for(|| held.borrow().is_some()).await;
    (r, id, swept, held)
}

async fn release(held: Held) {
    pause(10).await;
    let release = held.borrow_mut().take().unwrap();
    release();
}

#[test]
fn an_idle_sweep_does_not_close_the_worker_under_a_new_session_started_while_it_asked_pi() {
    run(async {
        let (r, id, swept, held) = sweeping().await;
        let native = r.native();
        let replaced = go(async move { native.new_session(&id).await });
        release(held).await;
        swept.await.unwrap();
        assert!(!replaced.await.unwrap().cancelled);
        assert_eq!(r.spawner.count(), 1);
        assert!(!r.pi().exited());
    });
}

#[test]
fn an_idle_sweep_does_not_close_the_worker_under_a_model_change_made_through_a_live_session() {
    run(async {
        let (r, id, swept, held) = sweeping().await;
        let live = r.native().get_live_session(&id).unwrap();
        let current: IsCurrentSession = Rc::new(|| Box::pin(async { Ok(true) }));
        let changed = go(async move { live.set_model(Some(("alpha".into(), "two".into())), current).await });
        release(held).await;
        swept.await.unwrap();
        let _ = changed.await;
        assert!(!r.pi().exited());
    });
}

/// After Pi's handshake a start can still wait on Pi: for the bridge
/// extension to connect (20 s), for the search server registration (300 s).
async fn waiting(registration: bool) -> (Rig, String) {
    let never: Rc<dyn Fn() -> tb_js::promise::LocalFuture<'static, ()>> = Rc::new(|| Box::pin(std::future::pending()));
    let setup = Setup { search_registration: registration.then_some(never), ..Setup::default() };
    let plan = NativeSearchMcpPlan {
        name: MANAGED_SEARCH_MCP_NAME.into(),
        command: "/synthetic/node".into(),
        args: vec!["/synthetic/search-mcp.js".into()],
        env_keys: vec![],
        process_env: tb_engine_kit::Env::new(),
    };
    let setup = setup.options(move |options| {
        options.native_search_mcp = Some(Rc::new(move || Some(plan.clone())));
        if !registration {
            // Nobody connects.
            options.open_bridge_fn = Some(Rc::new(|input| Box::pin(open_pi_bridge_endpoint(input))));
        }
    });
    let r = setup.rig().await;
    let id = r.session().await;
    (r, id)
}

async fn registering(r: &Rig) {
    wait_for(|| r.spawner.count() == 1 && r.bridge().mcp_servers.borrow().len() == 1).await;
}

async fn soon<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(1), work).await.expect("still waiting")
}

#[test]
fn a_stop_ends_the_wait_for_the_search_server_registration() {
    run(async {
        let (r, id) = waiting(true).await;
        let stop = AbortController::new();
        let turn = r.send(&id, &message("hi").stopped_by(&stop));
        registering(&r).await;
        stop.abort();
        is_abort(soon(turn).await);
    });
}

#[test]
fn destroy_ends_the_wait_for_the_search_server_registration_and_for_the_bridge_to_connect() {
    run(async {
        for registration in [true, false] {
            let (r, id) = waiting(registration).await;
            let turn = r.send(&id, &message("hi"));
            if registration {
                registering(&r).await;
            } else {
                wait_for(|| r.spawner.count() == 1).await;
            }
            soon(r.adapter.destroy()).await.unwrap();
            contains(refused(soon(turn).await).message(), "destroyed");
        }
    });
}

/// A prompt template or `/skill:` is sent bare so Pi dispatches it. The Host's
/// private guidance still reaches the model, through the bridge.
#[test]
fn gives_a_prompt_templates_run_the_turns_private_instructions_without_changing_the_line_pi_dispatches() {
    run(async {
        let seen: Rc<RefCell<Option<String>>> = Rc::default();
        let sink = seen.clone();
        let setup = Setup::with_bridge(move |bridges| {
            script().commands([json!({ "name": "review", "source": "prompt" })]).on_prompt(move |run| {
                let (bridges, sink) = (bridges.clone(), sink.clone());
                tb_js::spawn(async move {
                    *sink.borrow_mut() = bridges.last().handler.instructions().await.unwrap();
                    run.answer("reviewed");
                });
            })
        });
        let r = setup.rig().await;
        let id = r.session().await;
        let input = message("/review").set(|input| {
            input.instructions = Some("stable rule".into());
            input.turn_instructions = Some("turn rule".into());
        });
        assert_eq!(r.send(&id, &input).await.unwrap().text, "reviewed");
        let prompts = field(&r.pi(), "prompt", "message");
        let own: Vec<_> = prompts.iter().filter(|text| !text.as_str().unwrap().starts_with("/tarobird-bridge ")).collect();
        assert_eq!(own, [&json!("/review")]);
        let seen = seen.borrow().clone().unwrap();
        contains(&seen, "stable rule");
        contains(&seen, "turn rule");
    });
}
