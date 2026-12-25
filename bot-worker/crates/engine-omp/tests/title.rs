//! `tests/omp-title.test.ts`.
#![cfg(unix)]
mod common;

use std::rc::Rc;

use common::*;
use tb_engine_api::errors::failed_turn_usage;
use tb_engine_api::*;
use tb_engine_kit::Env;
use tb_engine_omp::omp_rpc_adapter::{OmpRpcAdapter, OmpRpcAdapterOptions};
use tb_engine_omp::omp_rpc_client::KillProcessTreeFn;
use tb_engine_omp::omp_title::*;
use tb_js::json::stringify;
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, Value, json};

const TITLE: &str = r#"{"title":"Backup drive"}"#;

fn reply(extra: Value) -> Value {
    let usage = json!({ "input": 80, "output": 20, "cacheRead": 40, "cacheWrite": 0, "totalTokens": 140, "cost": { "total": 0.001 } });
    with(json!({ "role": "assistant", "content": [{ "type": "text", "text": TITLE }], "stopReason": "stop", "usage": usage }), extra)
}

fn usage(replies: u64) -> AdapterUsage {
    AdapterUsage {
        input_tokens: 80 * replies,
        output_tokens: 20 * replies,
        cached_tokens: Some(40 * replies),
        cost_usd: Some(0.001 * replies as f64),
        ..AdapterUsage::default()
    }
}

fn finish(omp: &FakeOmp, replies: &[Value]) {
    for message in replies {
        omp.send(json!({ "type": "message_end", "message": message }));
    }
    omp.send(json!({ "type": "agent_end" }));
}

/// What a process does once it runs.
#[derive(Clone, Copy, PartialEq)]
enum Fake {
    Ready,
    Silent,
    /// What OMP does with an option it does not know.
    Refuses,
}

struct Fixture {
    spawn: tb_engine_kit::SpawnFn,
    kill: KillProcessTreeFn,
    spawned: Spawned,
}

/// An OMP that knows one model and answers a prompt with `on_prompt`.
fn omp_that(fake: Fake, on_prompt: impl Fn(&FakeOmp) + 'static) -> Fixture {
    let on_prompt = Rc::new(on_prompt);
    let (spawn, kill, spawned) = spawner(move |_| {
        let on_prompt = on_prompt.clone();
        let omp = FakeOmp::new(move |command, omp| {
            if kind(command) == "set_model" && command["modelId"] != "known" {
                return omp.fail(command, "Model not found", None);
            }
            answer_default(command, omp);
            if kind(command) == "prompt" {
                on_prompt(omp);
            }
        });
        match fake {
            Fake::Ready => omp.ready(),
            Fake::Silent => {}
            Fake::Refuses => omp.exit(1),
        }
        omp
    });
    Fixture { spawn, kill, spawned }
}

fn omp(on_prompt: impl Fn(&FakeOmp) + 'static) -> Fixture {
    omp_that(Fake::Ready, on_prompt)
}

fn answering() -> Fixture {
    omp(|omp| finish(omp, &[reply(json!({}))]))
}

fn env() -> Env {
    let mut env = Env::new();
    env.set("PATH", "/synthetic/bin");
    env
}

impl Fixture {
    fn open_with(&self, model: Option<(&str, &str)>, signal: Option<AbortSignal>) -> Promise<OmpTitleProcess> {
        open_omp_title(OmpTitleOptions {
            launch: launch(),
            cwd: "/synthetic/workspace".into(),
            env: env(),
            model: model.map(|(provider, model)| (provider.into(), model.into())),
            signal,
            spawn_fn: Some(self.spawn.clone()),
            kill_process_tree_fn: Some(self.kill.clone()),
        })
    }

    async fn open(&self) -> OmpTitleProcess {
        self.open_with(None, None).await.unwrap()
    }

    fn alive(&self) -> usize {
        self.spawned.processes.borrow().iter().filter(|omp| !omp.killed()).count()
    }
}

fn sent(omp: &FakeOmp) -> Vec<String> {
    omp.received_types().into_iter().filter(|kind| kind != "negotiate_protocol").collect()
}

fn never() -> AbortSignal {
    AbortController::new().signal()
}

#[track_caller]
fn refused<T>(result: Res<T>) -> JsError {
    result.err().expect("a refusal")
}

#[track_caller]
fn title_error(error: &JsError, message: &str) {
    assert!(error.is(OMP_TITLE_ERROR), "{error:?}");
    assert_eq!(error.message(), message);
}

#[test]
fn asks_one_question_in_a_process_with_nothing_loaded() {
    run(async {
        let f = answering();
        let title = f.open_with(Some(("prov", "known")), None).await.unwrap();
        let omp = f.spawned.last();
        let own =
            ["--no-session", "--no-tools", "--no-extensions", "--no-skills", "--no-rules", "--no-context-files", "--no-title", "--no-lsp", "--thinking=low"];
        assert_eq!(OMP_TITLE_ARGS, own);
        // The whole command line.
        let args = f.spawned.args.borrow()[0].clone();
        assert_eq!(args[..2], ["--mode", "rpc"]);
        assert_eq!(args[2..11], own);
        assert_eq!(args[11], "--system-prompt");
        assert_eq!(args.len(), 13);
        assert!(args[12].chars().all(|char| char.is_ascii_alphabetic() || char == ' ' || char == '.'));
        assert_eq!(f.spawned.cwds.borrow()[0], "/synthetic/workspace");
        assert_eq!(f.spawned.envs.borrow()[0], [("PATH".to_owned(), "/synthetic/bin".to_owned())]);
        // The model has not been asked anything yet, and it was chosen by its exact name.
        assert_eq!(sent(&omp), ["set_model"]);
        let chosen = omp.received().pop().unwrap();
        assert_eq!((&chosen["provider"], &chosen["modelId"], &chosen["thinkingLevel"]), (&json!("prov"), &json!("known"), &json!("low")));

        let answer = title.ask("the excerpts", never()).await.unwrap();
        assert_eq!(answer, OmpTitleAnswer { text: TITLE.into(), usage: Some(usage(1)) });
        assert_eq!(sent(&omp), ["set_model", "prompt"]);
        assert_eq!(omp.received().pop().unwrap()["message"], "the excerpts");
        title_error(&refused(title.ask("again", never()).await), "failed");
        assert_eq!(sent(&omp), ["set_model", "prompt"]);
        title.dispose().await.unwrap();
        title.dispose().await.unwrap();
        assert_eq!(f.alive(), 0);
    });
}

#[test]
fn refuses_a_tool_a_retry_another_model_and_anything_but_one_finished_answer_and_keeps_the_cost() {
    type OnPrompt = Box<dyn Fn(&FakeOmp)>;
    let event = |event: Value| -> OnPrompt {
        Box::new(move |omp| {
            omp.send(event.clone());
            // An answer that comes with it is not taken.
            finish(omp, &[reply(json!({}))]);
        })
    };
    let replies = |replies: Vec<Value>| -> OnPrompt { Box::new(move |omp| finish(omp, &replies)) };
    let tool_call = json!({ "content": [{ "type": "toolCall", "id": "1", "name": "read", "arguments": {} }] });
    let after_a_reply: OnPrompt = Box::new(|omp| {
        omp.send(json!({ "type": "message_end", "message": reply(json!({})) }));
        omp.send(json!({ "type": "tool_execution_start", "toolName": "read" }));
    });
    let cases: Vec<(OnPrompt, Option<AdapterUsage>)> = vec![
        (after_a_reply, Some(usage(1))),
        (event(json!({ "type": "message_update", "assistantMessageEvent": { "type": "toolcall_start" } })), None),
        (event(json!({ "type": "auto_retry_start", "attempt": 1 })), None),
        (event(json!({ "type": "retry_fallback_applied", "to": "other" })), None),
        (replies(vec![reply(json!({ "stopReason": "length" }))]), Some(usage(1))),
        (replies(vec![reply(tool_call)]), Some(usage(1))),
        (replies(vec![reply(json!({})), reply(json!({}))]), Some(usage(2))),
        (replies(vec![]), None),
        (Box::new(|omp| omp.exit(0)), None),
    ];
    for (index, (on_prompt, cost)) in cases.into_iter().enumerate() {
        run(async {
            let f = omp(on_prompt);
            let title = f.open().await;
            let error = refused(title.ask("x", never()).await);
            title_error(&error, "failed");
            assert_eq!(failed_turn_usage(&error), cost, "case {index}");
            // Before anybody disposes of it.
            assert_eq!(f.alive(), 0, "case {index}");
            title.dispose().await.unwrap();
        });
    }
}

#[test]
fn does_not_fall_back_to_another_model_or_an_omp_without_these_options() {
    run(async {
        let unknown = answering();
        title_error(&refused(unknown.open_with(Some(("prov", "from-an-extension")), None).await), "unsupported");
        assert_eq!(sent(&unknown.spawned.last()), ["set_model"]);
        assert_eq!(unknown.alive(), 0);
        let old = omp_that(Fake::Refuses, |_| {});
        title_error(&refused(old.open_with(None, None).await), "failed");
    });
}

#[test]
fn ends_the_process_when_the_caller_withdraws() {
    run(async {
        let slow = omp(|_| {});
        let title = slow.open().await;
        let stop = AbortController::new();
        let asking = title.ask("x", stop.signal());
        until("the prompt", || sent(&slow.spawned.last()) == ["prompt"]).await;
        stop.abort_with(JsError::new("stopped"));
        // Told to end at once.
        assert_eq!(slow.alive(), 0);
        assert_eq!(refused(asking.await).message(), "stopped");

        let silent = omp_that(Fake::Silent, |_| {});
        let quit = AbortController::new();
        let opening = silent.open_with(None, Some(quit.signal()));
        until("the process", || silent.spawned.count() == 1).await;
        quit.abort_with(JsError::new("gone"));
        assert_eq!(refused(opening.await).message(), "gone");
        assert_eq!(silent.alive(), 0);

        let none = answering();
        assert_eq!(refused(none.open_with(None, Some(quit.signal())).await).message(), "gone");
        assert_eq!(none.spawned.count(), 0);
    });
}

#[test]
fn a_withdrawn_request_does_not_wait_for_the_model_to_be_chosen() {
    run(async {
        let (spawn, kill, spawned) = spawner(|_| {
            let omp = FakeOmp::new(|command, omp| {
                if kind(command) == "negotiate_protocol" {
                    answer_default(command, omp);
                }
            });
            omp.ready();
            omp
        });
        let f = Fixture { spawn, kill, spawned };
        let stop = AbortController::new();
        let opening = f.open_with(Some(("prov", "known")), Some(stop.signal()));
        until("set_model", || f.spawned.count() == 1 && sent(&f.spawned.last()) == ["set_model"]).await;
        stop.abort_with(JsError::new("stopped"));
        assert_eq!(refused(opening.await).message(), "stopped");
        assert_eq!(f.alive(), 0);
    });
}

fn adapter(dir: &TempDir, f: &Fixture, config: Option<Value>) -> OmpRpcAdapter {
    OmpRpcAdapter::new(OmpRpcAdapterOptions {
        child_env: env(),
        config_path: config.map(|config| dir.config(config)),
        spawn_fn: Some(f.spawn.clone()),
        kill_process_tree_fn: Some(f.kill.clone()),
        ..options(dir)
    })
}

fn input(session: &str) -> OpenTitleInput {
    OpenTitleInput { source_session_id: session.into(), ..OpenTitleInput::default() }
}

fn question() -> SideMessage {
    SideMessage {
        text: "the excerpts".into(),
        attachments: vec![],
        app_platform_tools: None,
        turn_instructions: Some("private instructions".into()),
        on_engine_event: Rc::new(|_| Promise::resolved(())),
        abort_signal: never(),
    }
}

#[test]
fn serves_the_bot_without_its_btw_side_which_can_read_files() {
    run(async {
        let dir = TempDir::new();
        let f = answering();
        let adapter = adapter(&dir, &f, None);
        let side = adapter.side_capability(None, false);
        assert!(side.native_context && side.read_only == SideReadOnly::Enforced);
        assert!(adapter.title_capability() && adapter.supports(Method::OpenTitleSession));
        let title = adapter.open_title_session(input("session_main")).await.unwrap();
        assert!(title.native_id().starts_with("omp-title-"));
        let answer = title.send(question()).await.unwrap();
        assert_eq!((answer.text.as_str(), answer.usage), (TITLE, Some(usage(1))));
        let omp = f.spawned.last();
        assert!(!omp.received().iter().any(|command| stringify(command).contains("private instructions")));
        assert_eq!(sent(&omp), ["prompt"]);
        title.dispose().await.unwrap();
        assert_eq!(f.alive(), 0);

        // One nobody disposed of ends with the adapter.
        adapter.open_title_session(input("session_main")).await.unwrap();
        assert_eq!(f.alive(), 1);
        adapter.destroy().await.unwrap();
        assert_eq!(f.spawned.count(), 2);
        assert_eq!(f.alive(), 0);
        assert_eq!(refused(adapter.open_title_session(input("session_main")).await).message(), "omp adapter is destroyed");
        assert_eq!(f.spawned.count(), 2);
    });
}

#[test]
fn a_title_still_starting_when_the_adapter_ends_leaves_no_process() {
    run(async {
        let dir = TempDir::new();
        let f = omp_that(Fake::Silent, |_| {});
        let adapter = adapter(&dir, &f, None);
        let opening = Promise::start({
            let adapter = adapter.clone();
            async move { adapter.open_title_session(input("any")).await }
        });
        until("the process", || f.spawned.count() == 1).await;
        adapter.destroy().await.unwrap();
        assert_eq!(f.alive(), 0);
        assert_eq!(refused(opening.await).message(), "omp adapter is destroyed");
    });
}

#[test]
fn takes_the_model_of_the_live_conversation_else_the_bot_s_and_asks_the_conversation_s_process_nothing() {
    run(async {
        let dir = TempDir::new();
        let config = json!({ "engine": "omp", "approvalMode": "bypass", "model": "prov/known" });
        let live = json!({ "id": "known", "provider": "of-the-conversation", "name": "Known" });
        let (spawn, kill, spawned) = spawner(move |_| {
            let live = live.clone();
            let omp = FakeOmp::new(move |command, omp| match kind(command) {
                "get_state" => omp.reply(command, with(default_state(), json!({ "model": live }))),
                "set_model" => omp.reply(command, live.clone()),
                "prompt" => {
                    omp.reply(command, json!({}));
                    finish(omp, &[reply(json!({}))]);
                    omp.finish(command, true);
                }
                _ => answer_default(command, omp),
            });
            omp.ready();
            omp
        });
        let f = Fixture { spawn, kill, spawned };
        let adapter = adapter(&dir, &f, Some(config));
        let provider = |index: usize| {
            let commands = f.spawned.get(index).received();
            commands.iter().find(|command| kind(command) == "set_model").map(|command| command["provider"].clone())
        };
        let idle = adapter.open_title_session(input("conv")).await.unwrap();
        assert_eq!(provider(0), Some(json!("prov")));
        idle.dispose().await.unwrap();

        adapter.send_user_message("conv", message("hello")).await.unwrap();
        let worker = f.spawned.get(1);
        let before = worker.received().len();
        let title = adapter.open_title_session(input("conv")).await.unwrap();
        title.send(question()).await.unwrap();
        title.dispose().await.unwrap();
        assert_eq!(f.spawned.count(), 3);
        assert_eq!(provider(2), Some(json!("of-the-conversation")));
        assert_eq!(worker.received().len(), before);
        assert!(!worker.killed());
        adapter.destroy().await.unwrap();
        assert_eq!(f.alive(), 0);
    });
}
