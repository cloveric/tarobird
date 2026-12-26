//! `tests/pi-title.test.ts`, and the adapter's part of `tests/pi-title-session.test.ts`.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::errors::failed_turn_usage;
use tb_engine_api::{AdapterUsage, EngineAdapter, Method, OpenTitleInput, SideMessage, SideSession};
use tb_engine_kit::Env;
use tb_engine_kit::child::Signal;
use tb_engine_pi::pi_rpc_client::PiLaunchSpec;
use tb_engine_pi::pi_rpc_protocol::PiModelRef;
use tb_engine_pi::pi_title::*;
use tb_js::{AbortController, AbortSignal, JsError, Promise, Value, json, spawn};

use crate::common::*;

const TITLE: &str = r#"{"title":"Backup volume offline"}"#;

/// With extensions, MCP, skills and prompt templates off, the real process lists no command.
fn bare() -> Script {
    script().commands([]).models([text_model("fakeprov", "plain-model"), model("fakeprov", "thinker")])
}

fn answers() -> Script {
    bare().on_prompt(|run| run.answer(TITLE))
}

fn env() -> Env {
    let mut env = Env::new();
    env.set("PATH", "/synthetic/bin");
    env
}

struct Fixture {
    spawner: Spawner,
    killed: Rc<RefCell<Vec<Option<u32>>>>,
}

fn fixture(script: Script) -> Fixture {
    Fixture { spawner: Spawner::new(move |_, _| script.clone()), killed: Rc::default() }
}

impl Fixture {
    fn open_with(&self, model: Option<(&str, &str)>, signal: Option<AbortSignal>) -> Promise<PiTitleProcess> {
        let (spawner, killed) = (self.spawner.clone(), self.killed.clone());
        open_pi_title(PiTitleOptions {
            launch: PiLaunchSpec { command: "pi".into(), args: vec![] },
            cwd: "/synthetic/workspace".into(),
            env: env(),
            model: model.map(|(provider, model)| PiModelRef::new(provider, model)),
            signal,
            spawn_fn: Some(self.spawner.spawn_fn()),
            kill_process_tree_fn: Some(Rc::new(move |pid| {
                killed.borrow_mut().push(pid);
                spawner.last().exit(None, Some(Signal::SIGKILL));
                Promise::resolved(())
            })),
        })
    }

    async fn open(&self) -> PiTitleProcess {
        self.open_with(None, None).await.unwrap()
    }

    fn sent(&self) -> Vec<String> {
        self.spawner.last().kinds()
    }

    fn exited(&self) -> bool {
        self.spawner.last().exited()
    }
}

fn never() -> AbortSignal {
    AbortController::new().signal()
}

fn usage() -> AdapterUsage {
    AdapterUsage { input_tokens: 80, output_tokens: 20, cached_tokens: Some(40), cost_usd: Some(0.001), ..AdapterUsage::default() }
}

#[track_caller]
fn title_error(error: &JsError, message: &str) {
    assert!(error.is(PI_TITLE), "{error:?}");
    assert_eq!(error.message(), message);
}

#[test]
fn starts_a_process_with_nothing_loaded_and_asks_the_model_one_question() {
    run(async {
        let f = fixture(answers());
        let title = f.open_with(Some(("fakeprov", "thinker")), None).await.unwrap();
        let pi = f.spawner.last();
        let own = ["--no-session", "--no-tools", "--no-extensions", "--no-mcp", "--no-skills", "--no-prompt-templates", "--no-context-files", "--no-approve"];
        assert_eq!(PI_TITLE_ARGS, own);
        // The whole command line: no extension, session, model or tool selection on it.
        assert_eq!(pi.args[..2], ["--mode", "rpc"]);
        assert_eq!(pi.args[2..10], own);
        assert_eq!(pi.args[10], "--system-prompt");
        assert_eq!(pi.args.len(), 12);
        assert!(pi.args[11].contains("You have no tools"));
        // An argument, so it stays plain words: a Windows launcher that goes through cmd.exe must not find anything to interpret.
        assert!(pi.args[11].chars().all(|char| char.is_ascii_alphabetic() || char == ' ' || char == '.'));
        assert_eq!(pi.cwd, "/synthetic/workspace");
        assert!(pi.env == env());
        // The model has not been asked anything yet.
        assert_eq!(f.sent(), ["get_state", "get_commands", "set_model", "set_thinking_level"]);

        let question = "Write a title.\n{\"userRequest\":\"a\",\"botReply\":\"b\"}";
        let answer = title.ask(question, never()).await.unwrap();
        assert_eq!(answer, PiTitleAnswer { text: TITLE.into(), usage: Some(usage()) });
        // Nothing that writes the owner's Pi settings, a session or the queue.
        assert_eq!(f.sent(), ["get_state", "get_commands", "set_model", "set_thinking_level", "prompt"]);
        let prompt = &pi.sent("prompt")[0];
        assert_eq!(prompt["message"], question);
        assert_eq!(prompt.as_object().unwrap().len(), 3);
        let chosen = &pi.sent("set_model")[0];
        assert_eq!((&chosen["provider"], &chosen["modelId"]), (&json!("fakeprov"), &json!("thinker")));
        assert_eq!(pi.sent("set_thinking_level")[0]["level"], "off");
        title.dispose().await.unwrap();
        title.dispose().await.unwrap();
        assert!(pi.exited());
        title_error(&refused(title.ask("again", never()).await), "failed");
        assert_eq!(pi.sent("prompt").len(), 1);
    });
}

#[test]
fn uses_the_model_a_new_process_starts_with_when_the_conversation_names_none() {
    run(async {
        let f = fixture(answers());
        let title = f.open().await;
        assert_eq!(f.sent(), ["get_state", "get_commands", "set_thinking_level"]);
        title.dispose().await.unwrap();
        // Ended before it was asked: nothing can be asked any more.
        title_error(&refused(title.ask("late", never()).await), "failed");
        assert_eq!(f.sent().len(), 3);
    });
}

#[test]
fn refuses_a_process_that_loaded_anything_before_any_excerpt_is_written() {
    run(async {
        let f = fixture(answers().commands([json!({ "name": "mcp", "source": "extension" })]));
        title_error(&refused(f.open_with(None, None).await), "unsupported");
        assert_eq!(f.sent(), ["get_state", "get_commands"]);
        assert!(f.exited());

        // No list is no proof either.
        let silent = fixture(answers().on_command(|command, pi| {
            let asked = command["type"] == "get_commands";
            if asked {
                pi.respond(command, json!({}));
            }
            asked
        }));
        title_error(&refused(silent.open_with(None, None).await), "unsupported");
        assert!(silent.exited());
    });
}

#[test]
fn refuses_a_model_this_bare_process_does_not_have_before_any_excerpt_is_written() {
    run(async {
        let f = fixture(answers());
        title_error(&refused(f.open_with(Some(("extension-provider", "absent")), None).await), "unsupported");
        assert_eq!(f.sent(), ["get_state", "get_commands", "set_model"]);
        assert!(f.exited());
    });
}

#[test]
fn fails_closed_when_pi_does_not_start_as_it_does_for_an_option_it_does_not_know() {
    run(async {
        let f = fixture(Script { exit_at_start: Some((1, "Error: Unknown option: --no-mcp\n")), ..answers() });
        title_error(&refused(f.open_with(None, None).await), "failed");
        assert!(f.sent().iter().all(|kind| kind == "get_state"));
    });
}

#[test]
fn a_dialog_that_still_appears_is_cancelled() {
    run(async {
        let f = fixture(bare().on_prompt(|run| run.ask(json!({ "id": "ui_1", "method": "confirm", "title": "Trust?", "message": "" }), TITLE)));
        let title = f.open().await;
        assert_eq!(title.ask("text", never()).await.unwrap().text, TITLE);
        let responses = f.spawner.last().ui_responses.borrow().clone();
        assert_eq!(responses, [json!({ "type": "extension_ui_response", "id": "ui_1", "cancelled": true })]);
        title.dispose().await.unwrap();
    });
}

#[test]
fn ends_the_process_at_the_first_sign_of_a_tool_and_returns_no_answer() {
    run(async {
        let f = fixture(bare().on_prompt(|run| {
            run.tool("call_1", "bash", json!({ "command": "true" }), "ok");
            spawn(async move {
                pause(20).await;
                run.answer(r#"{"title":"After a tool"}"#);
            });
        }));
        let title = f.open().await;
        title_error(&refused(title.ask("text", never()).await), "failed");
        assert!(!f.killed.borrow().is_empty());
        wait_for(|| f.exited()).await;
        assert!(!f.sent().contains(&"abort".to_owned()));
        title.dispose().await.unwrap();
    });
}

#[test]
fn ends_the_process_on_a_tool_call_a_tool_result_a_shell_line_or_a_retry() {
    let events = [
        json!({ "type": "message_update", "assistantMessageEvent": { "type": "toolcall_start", "contentIndex": 0, "id": "call_1", "toolName": "read" } }),
        json!({ "type": "turn_end", "message": { "role": "assistant", "content": [] }, "toolResults": [{ "role": "toolResult" }] }),
        json!({ "type": "bash_execution_update", "delta": "x" }),
        json!({ "type": "auto_retry_start", "attempt": 1, "maxAttempts": 3, "delayMs": 2000, "errorMessage": "overloaded" }),
    ];
    for event in events {
        run(async {
            // An answer that comes with it is not taken.
            let f = fixture(bare().on_prompt(move |run| {
                run.emit(event.clone());
                run.answer(TITLE);
            }));
            let title = f.open().await;
            title_error(&refused(title.ask("text", never()).await), "failed");
            assert!(!f.killed.borrow().is_empty());
            wait_for(|| f.exited()).await;
        });
    }
}

#[test]
fn returns_no_answer_for_an_unfinished_reply_and_still_reports_what_the_model_call_cost() {
    let replies = [json!({ "stopReason": "error", "errorMessage": "401 unauthorized" }), json!({ "stopReason": "length" }), json!({ "stopReason": "toolUse" })];
    for extra in replies {
        run(async {
            let f = fixture(bare().on_prompt(move |run| {
                run.reply_with(r#"{"title":"Unfinished"}"#, &extra);
                run.finish();
            }));
            let error = refused(f.open().await.ask("text", never()).await);
            title_error(&error, "failed");
            assert_eq!(failed_turn_usage(&error), Some(usage()));
            wait_for(|| f.exited()).await;
        });
    }
}

#[test]
fn returns_no_answer_for_two_model_replies_in_what_must_be_one_call() {
    run(async {
        let f = fixture(bare().on_prompt(|run| {
            run.reply("first");
            run.answer(r#"{"title":"Second"}"#);
        }));
        let error = refused(f.open().await.ask("text", never()).await);
        title_error(&error, "failed");
        // Both were paid for.
        let both = AdapterUsage { input_tokens: 160, output_tokens: 40, cached_tokens: Some(80), cost_usd: Some(0.002), ..AdapterUsage::default() };
        assert_eq!(failed_turn_usage(&error), Some(both));
    });
}

#[test]
fn returns_no_answer_when_pi_says_it_will_try_again() {
    run(async {
        let f = fixture(bare().on_prompt(|run| {
            run.reply(TITLE);
            run.emit(json!({ "type": "agent_end", "messages": [], "willRetry": true }));
        }));
        title_error(&refused(f.open().await.ask("text", never()).await), "failed");
        wait_for(|| f.exited()).await;
    });
}

#[test]
fn stops_the_process_when_the_request_is_cancelled_while_starting_or_while_the_model_answers() {
    run(async {
        let starting = fixture(Script { silent: true, ..answers() });
        let early = AbortController::new();
        let opening = starting.open_with(None, Some(early.signal()));
        wait_for(|| starting.spawner.count() == 1).await;
        early.abort_with(JsError::new("cancelled"));
        // Told to end at once, not when somebody next waits for it.
        assert!(!starting.killed.borrow().is_empty());
        assert_eq!(refused(opening.await).message(), "cancelled");
        assert!(starting.exited());

        let answering = fixture(bare().on_prompt(|_| {}));
        let title = answering.open().await;
        let late = AbortController::new();
        let asking = title.ask("text", late.signal());
        wait_for(|| answering.sent().contains(&"prompt".to_owned())).await;
        late.abort_with(JsError::new("deadline"));
        assert!(!answering.killed.borrow().is_empty());
        assert_eq!(refused(asking.await).message(), "deadline");
        wait_for(|| answering.exited()).await;

        // Withdrawn before anything ran: no process at all.
        let none = fixture(answers());
        let gone = AbortController::new();
        gone.abort_with(JsError::new("gone"));
        assert_eq!(refused(none.open_with(None, Some(gone.signal())).await).message(), "gone");
        assert_eq!(none.spawner.count(), 0);
    });
}

#[test]
fn fails_when_the_process_ends_before_it_answers() {
    run(async {
        let f = fixture(bare().on_prompt(|run| run.pi.exit(Some(1), None)));
        title_error(&refused(f.open().await.ask("text", never()).await), "failed");
    });
}

fn is_title(pi: &Pi) -> bool {
    pi.has_args(&["--no-tools"])
}

/// The conversation's process lists the owner's commands; the bare title process lists none, as the real one does.
fn stack(title: Script) -> Setup {
    let models = || [text_model("fakeprov", "chat-model"), text_model("fakeprov", "bot-default"), text_model("fakeprov", "pi-default")];
    Setup::each(move |_, args| {
        if args.iter().any(|arg| arg == "--no-tools") {
            return Script { model: Some(text_model("fakeprov", "pi-default")), ..title.clone().models(models()) };
        }
        Script { model: Some(text_model("fakeprov", "chat-model")), ..script().commands([json!({ "name": "ext", "source": "extension" })]).models(models()) }
    })
}

impl Rig {
    fn titles(&self) -> Vec<Pi> {
        self.spawner.all().into_iter().filter(is_title).collect()
    }

    fn title(&self, session_id: &str) -> Promise<Rc<dyn SideSession>> {
        let (adapter, input) = (self.adapter.clone(), OpenTitleInput { source_session_id: session_id.into(), ..OpenTitleInput::default() });
        go(async move { adapter.open_title_session(input).await })
    }
}

fn question(signal: AbortSignal) -> SideMessage {
    SideMessage {
        text: "the excerpts".into(),
        attachments: vec![],
        app_platform_tools: None,
        turn_instructions: Some("private instructions".into()),
        on_engine_event: Rc::new(|_| Promise::resolved(())),
        abort_signal: signal,
    }
}

fn chosen_model(pi: &Pi) -> Vec<Value> {
    pi.sent("set_model").iter().map(|command| command["modelId"].clone()).collect()
}

#[test]
fn writes_the_title_in_a_bare_process_of_its_own_and_asks_the_conversation_s_process_nothing() {
    run(async {
        let rig = stack(answers()).rig().await;
        assert!(rig.adapter.title_capability() && rig.adapter.supports(Method::OpenTitleSession));
        // Asking what the engine can do starts nothing.
        assert_eq!(rig.spawner.count(), 0);
        let id = rig.session().await;
        rig.say(&id, "Inspect the backup error.").await;
        let worker = rig.pi();
        let before = worker.received().len();

        let title = rig.title(&id).await.unwrap();
        assert!(title.native_id().starts_with("pi-title-"));
        let answer = title.send(question(never())).await.unwrap();
        assert_eq!((answer.text.as_str(), answer.usage), (TITLE, Some(usage())));
        title.dispose().await.unwrap();

        // The conversation's process: not one command more, still running.
        assert_eq!(rig.spawner.count(), 2);
        assert_eq!(worker.received().len(), before);
        assert!(!worker.exited());
        let [process] = rig.titles().try_into().ok().unwrap();
        for flag in PI_TITLE_ARGS {
            assert!(process.has_args(&[flag]), "{flag}");
        }
        for flag in ["-e", "--extension", "--session", "--session-id", "--session-dir"] {
            assert!(!process.has_args(&[flag]), "{flag}");
        }
        assert_eq!(process.env.iter().collect::<Vec<_>>(), [("PI_CODING_AGENT_DIR", rig.root.path("agent").as_str())]);
        // The conversation's model, read from memory.
        assert_eq!(chosen_model(&process), ["chat-model"]);
        // Only the text: no Bot instructions, App tool text or attachments.
        assert_eq!(process.sent("prompt")[0]["message"], "the excerpts");
        assert!(!process.received().iter().any(|command| tb_js::json::stringify(command).contains("private instructions")));
        assert!(process.exited());

        // The conversation goes on in the same process and session.
        rig.say(&id, "And now?").await;
        assert_eq!(rig.spawner.count(), 2);
        assert_eq!(worker.sent("prompt").len(), 2);
        rig.adapter.destroy().await.unwrap();
    });
}

#[test]
fn takes_the_model_from_the_live_conversation_else_the_bot_s_default_else_pi_s_own() {
    run(async {
        let configured = stack(answers()).config(json!({ "approvalMode": "bypass", "model": "fakeprov/bot-default" })).rig().await;
        // No process is up for this session: the Bot's configured default.
        let idle = configured.title("not-running").await.unwrap();
        assert_eq!(chosen_model(&configured.titles()[0]), ["bot-default"]);
        idle.dispose().await.unwrap();
        assert!(configured.titles()[0].exited());

        // Neither a live process nor a configured default: the model a new Pi process starts with.
        let plain = stack(answers()).rig().await;
        let own = plain.title("not-running").await.unwrap();
        assert_eq!(plain.titles()[0].kinds(), ["get_state", "get_commands", "set_thinking_level"]);
        own.dispose().await.unwrap();
    });
}

#[test]
fn ends_a_title_process_with_the_adapter_and_opens_none_afterwards() {
    run(async {
        let rig = stack(bare().on_prompt(|_| {})).rig().await;
        let title = rig.title("any").await.unwrap();
        let sending = go(async move { title.send(question(never())).await });
        wait_for(|| !rig.titles()[0].sent("prompt").is_empty()).await;
        rig.adapter.destroy().await.unwrap();
        assert!(rig.titles()[0].exited());
        assert!(sending.await.is_err());
        // Not "unsupported": a Bot that is stopping can write titles again once it is back.
        assert_eq!(refused(rig.title("any").await).message(), "Pi adapter has been destroyed");
        assert_eq!(rig.titles().len(), 1);
    });
}

#[test]
fn a_title_still_starting_when_the_adapter_ends_leaves_no_process() {
    run(async {
        let rig = stack(Script { silent: true, ..bare() }).rig().await;
        let opening = rig.title("any");
        wait_for(|| rig.titles().len() == 1).await;
        rig.adapter.destroy().await.unwrap();
        assert!(rig.titles()[0].exited());
        assert!(opening.await.is_err());
    });
}

#[test]
fn retains_a_billed_message_before_a_failed_prompt_acknowledgement() {
    run(async {
        let f = fixture(bare().on_command(|command, pi| {
            if command["type"] != "prompt" {
                return false;
            }
            pi.send(json!({ "type": "message_end", "message": { "role": "assistant", "content": [], "usage": { "input": 12, "output": 3, "cost": { "total": 0.5 } } } }));
            pi.fail(command, "failed to acknowledge");
            true
        }));
        let title = f.open().await;
        let error = refused(title.ask("text", never()).await);
        let usage = failed_turn_usage(&error).unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens, usage.cost_usd), (12, 3, Some(0.5)));
        title.dispose().await.unwrap();
    });
}
