//! `pi-rpc-adapter.test.ts`: turns, stops, dialogs and images.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::errors::{INCOMPLETE_RESPONSE, STEERING_REJECTED, failed_turn_usage};
use tb_engine_api::{AdapterUsage, ApprovalDecision, EngineAdapter, EngineStreamEvent, Locale};
use tb_engine_kit::child::Signal;
#[cfg(unix)]
use tb_engine_kit::child::fake::EngineWithCommand;
use tb_engine_pi::pi_native_types::{PI_NATIVE_UNCERTAIN, PiNativeEvent};
use tb_engine_pi::pi_rpc_protocol::PiModelRef;
use tb_js::{AbortController, Deferred, Promise, json, spawn};

use crate::common::*;

const NOTICES: &str = "Pi extension notices are available in this turn's run details.";

fn never() -> tb_js::promise::LocalFuture<'static, tb_js::Res<ApprovalDecision>> {
    Box::pin(std::future::pending())
}

#[test]
fn maps_tools_thinking_and_a_nested_call_and_reports_the_final_answer() {
    run(async {
        let r = Setup::pi(script().on_prompt(|run| {
            run.emit(json!({ "type": "message_start", "message": { "role": "assistant", "content": [], "stopReason": "pending" } }));
            run.emit(json!({ "type": "message_end", "message": {
                "role": "assistant", "content": [{ "type": "toolCall", "id": "t1", "name": "bash", "arguments": { "command": "ls" } }],
                "stopReason": "toolUse", "usage": { "input": 10, "output": 5, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 15 },
            } }));
            run.tool("t1", "bash", json!({ "command": "ls" }), "a\n");
            run.tool_with("t1/1", "read", json!({ "path": "a" }), "", false, Some("t1"));
            run.reply_with("final answer", &json!({ "thinking": "hmm" }));
            run.finish();
        }))
        .rig()
        .await;
        let id = r.session().await;
        let progress: Rc<RefCell<Vec<String>>> = Rc::default();
        let sink = progress.clone();
        let input = message("go").set(|input| input.on_progress = Some(Rc::new(move |partial| sink.borrow_mut().push(partial.to_owned()))));
        let response = r.send(&id, &input).await.unwrap();
        assert_eq!(response.text, "final answer");
        let usage = response.usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (90, 25));
        assert_eq!(input.kinds(), ["session", "tool_use", "tool_result", "tool_progress", "thinking", "assistant_text", "assistant_text", "result"]);
        let events = input.events.borrow();
        assert_eq!((&events[1]["toolName"], &events[1]["toolUseId"], &events[1]["toolInput"]), (&json!("bash"), &json!("t1"), &json!({ "command": "ls" })));
        assert_eq!((&events[2]["toolUseId"], &events[2]["output"], &events[2]["isError"]), (&json!("t1"), &json!("a\n"), &json!(false)));
        assert_eq!((&events[2]["exitCode"], &events[2]["durationMs"]), (&json!(0), &json!(5)));
        assert_eq!(events[3]["toolUseId"], "t1");
        assert_eq!(progress.borrow().last().unwrap(), "final answer");
    });
}

#[cfg(unix)]
#[test]
fn the_shell_of_a_command_ends_with_a_process_that_died_and_only_then() {
    for died in [true, false] {
        run(async {
            let mut engine = EngineWithCommand::start();
            let script = Script { pid: Some(engine.process.id()), ..script() };
            let r = Setup::pi(script.on_prompt(|run| {
                run.pi.send(json!({ "type": "tool_execution_start", "toolCallId": "t1", "toolName": "bash", "args": { "command": "sleep 60" } }));
            }))
            .rig()
            .await;
            let id = r.session().await;
            let turn = r.send(&id, &message("x"));
            pause(1_500).await;
            engine.die();
            if died {
                r.spawner.last().exit(None, Some(Signal::SIGKILL));
            } else {
                r.adapter.destroy().await.unwrap();
            }
            turn.await.unwrap_err();
            pause(1_000).await;
            assert_eq!(engine.command_goes_on(), !died);
        });
    }
}

#[test]
fn carries_the_usage_already_billed_in_a_turn_whose_process_dies_and_in_a_stopped_turn() {
    run(async {
        let r = Setup::pi(script().on_prompt(|run| {
            run.reply_with("", &json!({ "stopReason": "toolUse" }));
            run.tool("t1", "bash", json!({ "command": "sleep 70" }), "");
            spawn(async move { run.pi.exit(None, Some(Signal::SIGKILL)) });
        }))
        .rig()
        .await;
        let id = r.session().await;
        let died = r.fails(&id, &message("x")).await;
        assert!(died.is(INCOMPLETE_RESPONSE));
        let billed = AdapterUsage { input_tokens: 80, output_tokens: 20, cached_tokens: Some(40), cost_usd: Some(0.001), ..AdapterUsage::default() };
        assert_eq!(failed_turn_usage(&died), Some(billed));

        let started = Rc::new(Cell::new(false));
        let running = started.clone();
        let s = Setup::pi(script().on_prompt(move |run| {
            run.reply_with("", &json!({ "stopReason": "toolUse" }));
            running.set(true);
        }))
        .rig()
        .await;
        let stop = AbortController::new();
        let id = s.session().await;
        let turn = s.send(&id, &message("y").stopped_by(&stop));
        wait_for(|| started.get()).await;
        stop.abort();
        let usage = failed_turn_usage(&turn.await.unwrap_err()).unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (80, 20));
    });
}

#[test]
fn surfaces_a_provider_failure_as_the_turns_error_not_as_an_answer() {
    run(async {
        let r = Setup::pi(script().on_prompt(|run| {
            run.reply_with("", &json!({ "stopReason": "error", "errorMessage": "401: {\"message\":\"invalid api key\"}" }));
            run.finish();
        }))
        .rig()
        .await;
        let id = r.session().await;
        contains(r.fails(&id, &message("x")).await.message(), "401: {\"message\":\"invalid api key\"}");
    });
}

#[test]
fn steers_only_a_live_run() {
    run(async {
        let gate = Deferred::new();
        let r = Setup::pi(script().held(&gate, "steered")).rig().await;
        let id = r.session().await;
        assert!(!r.steer(&id, "x").await.unwrap());
        assert!(r.steer_with(&id, "x", true).await.unwrap_err().is(STEERING_REJECTED));
        let turn = r.send(&id, &message("long"));
        r.running().await;
        assert_eq!(r.adapter.supports_session_steering(&id), Some(true));
        assert!(r.steer(&id, "change course").await.unwrap());
        assert_eq!(r.pi().sent("steer")[0]["message"], "change course");
        assert!(r.adapter.has_pending_native_work());
        gate.resolve(());
        turn.await.unwrap();
        // Idle Pi would only park the message in its queue.
        assert!(!r.steer(&id, "late").await.unwrap());
        assert_eq!(r.pi().sent("steer").len(), 1);
    });
}

/// "long" never finishes on its own.
fn endless() -> Script {
    script().on_prompt(|run| {
        if run.text() != "long" {
            run.answer("ok");
        }
    })
}

#[test]
fn stops_like_the_native_esc_queue_first_then_abort() {
    run(async {
        let r = Setup::pi(endless()).rig().await;
        let id = r.session().await;
        let stop = AbortController::new();
        let turn = r.send(&id, &message("long").stopped_by(&stop));
        r.running().await;
        stop.abort();
        assert_eq!(turn.await.unwrap_err().name(), "AbortError");
        // Queue first, then abort; once the run has settled the queue is cleared again for input that arrived late.
        assert_eq!(stops(&r.pi()), ["clear_queue", "abort", "clear_queue"]);
        assert!(!r.pi().exited());
        assert_eq!(r.say(&id, "after").await.session_id.as_deref(), Some(id.as_str()));
    });
}

#[test]
fn settles_stop_after_the_native_run_when_the_result_observer_never_returns() {
    run(async {
        let r = Setup::pi(script().on_prompt(|run| run.answer("native completed"))).rig().await;
        let id = r.session().await;
        let stop = AbortController::new();
        let seen = Rc::new(Cell::new(false));
        let result = seen.clone();
        let input = message("work").stopped_by(&stop).set(|input| {
            input.on_engine_event = Some(Rc::new(move |event| {
                if !matches!(event, EngineStreamEvent::Result { .. }) {
                    return Promise::resolved(());
                }
                result.set(true);
                Deferred::new().promise()
            }));
        });
        let turn = r.send(&id, &input);
        wait_for(|| seen.get()).await;
        stop.abort();
        assert_eq!(turn.await.unwrap_err().name(), "AbortError");
        assert!(!r.adapter.has_pending_native_work());
        assert_eq!(r.say(&id, "after").await.text, "native completed");
    });
}

#[test]
fn ends_the_process_when_pi_does_not_settle_after_a_stop() {
    run(async {
        let r = Setup::pi(script().on_prompt(|_| {}).on_command(|command, pi| {
            let aborts = command["type"] == "abort";
            if aborts {
                pi.done(command);
            }
            aborts
        }))
        .rig()
        .await;
        let id = r.session().await;
        let stop = AbortController::new();
        let turn = r.send(&id, &message("stuck").stopped_by(&stop));
        r.running().await;
        stop.abort();
        assert_eq!(turn.await.unwrap_err().name(), "AbortError");
        // Ended by the tree kill: a signal, no code.
        wait_for(|| r.pi().exit_code.get() == Some(None)).await;
    });
}

#[test]
fn times_out_a_silent_turn_but_not_one_waiting_for_the_owner() {
    run(async {
        let silent = Setup::pi(script().on_prompt(|_| {})).options(|options| options.inactivity_timeout_ms = Some(Some(40))).rig().await;
        let id = silent.session().await;
        contains(silent.fails(&id, &message("x")).await.message(), "became inactive after");

        let confirm = json!({ "id": "d1", "method": "confirm", "title": "Proceed?", "message": "" });
        let waiting = Setup::pi(script().on_prompt(move |run| run.ask(confirm.clone(), "after dialog")));
        let waiting = waiting.options(|options| options.inactivity_timeout_ms = Some(Some(40))).rig().await;
        let id = waiting.session().await;
        let (asked, decision) = (Rc::new(Cell::new(false)), Deferred::new());
        let (sink, decided) = (asked.clone(), decision.promise());
        let turn = waiting.send(
            &id,
            &message("x").asks_later(move |_| {
                sink.set(true);
                Box::pin(decided.clone())
            }),
        );
        wait_for(|| asked.get()).await;
        pause(120).await;
        decision.resolve(answer(json!({ "answers": { "Proceed?": "Yes" } })));
        assert_eq!(turn.await.unwrap().text, "after dialog");
        assert_eq!(*waiting.pi().ui_responses.borrow(), [json!({ "type": "extension_ui_response", "id": "d1", "confirmed": true })]);
    });
}

#[test]
fn maps_every_extension_dialog_to_the_question_form_and_back() {
    run(async {
        let r = Setup::pi(script().on_prompt(|run| {
            let pi = run.pi.clone();
            pi.on_ui_response(move || {
                if run.pi.ui_responses.borrow().len() == 4 {
                    run.answer("ok");
                }
            });
            pi.ui(json!({ "id": "s", "method": "select", "title": "Pick", "options": ["A", "B"] }));
            pi.ui(json!({ "id": "c", "method": "confirm", "title": "Sure?", "message": "detail" }));
            pi.ui(json!({ "id": "i", "method": "input", "title": "Name", "placeholder": "type" }));
            pi.ui(json!({ "id": "e", "method": "editor", "title": "Edit", "prefill": "old" }));
            pi.ui(json!({ "id": "n", "method": "notify", "message": "heads up", "notifyType": "warning" }));
        }))
        .rig()
        .await;
        let id = r.session().await;
        let native = r.watch(&id);
        let (input, asked) = message("go").asks(|request| {
            let answers = json!({ "Pick": "B", "Sure?\n\ndetail": "No", "Name": "typed", "Edit": "" });
            answer_label(request, answers[question(request)["question"].as_str().unwrap()].as_str().unwrap())
        });
        r.send(&id, &input).await.unwrap();
        assert_eq!(asked.tools(), ["AskUserQuestion"; 4]);
        assert!(asked.0.borrow().iter().all(|request| request.engine.as_str() == "pi"));
        let forms: Vec<_> = asked.0.borrow().iter().map(question).collect();
        let check = |index: usize, expected: serde_json::Value| {
            for (key, value) in expected.as_object().unwrap() {
                assert_eq!(&forms[index][key], value, "{key} of {}", forms[index]);
            }
        };
        let labels = |index: usize| forms[index]["options"].as_array().unwrap().iter().map(|option| option["label"].clone()).collect::<Vec<_>>();
        // A choice must say it takes no free text: the shared card shows a text box by default, and typing there would cancel the dialog.
        check(0, json!({ "question": "Pick", "multiSelect": false, "allowFreeText": false }));
        assert_eq!(labels(0), ["A", "B"]);
        check(1, json!({ "question": "Sure?\n\ndetail", "allowFreeText": false }));
        assert_eq!(labels(1), ["Yes", "No"]);
        check(2, json!({ "question": "Name", "options": [], "allowFreeText": true, "required": false }));
        assert_eq!((&forms[2]["input"]["kind"], &forms[2]["input"]["placeholder"]), (&json!("text"), &json!("type")));
        check(3, json!({ "question": "Edit", "options": [], "allowFreeText": true, "required": false }));
        assert_eq!((&forms[3]["input"]["kind"], &forms[3]["input"]["prefill"]), (&json!("multiline"), &json!("old")));
        let mut responses = r.pi().ui_responses.borrow().clone();
        responses.sort_by_key(|response| response["id"].as_str().unwrap().to_owned());
        let expected = json!([
            { "type": "extension_ui_response", "id": "c", "confirmed": false },
            { "type": "extension_ui_response", "id": "e", "value": "" },
            { "type": "extension_ui_response", "id": "i", "value": "typed" },
            { "type": "extension_ui_response", "id": "s", "value": "B" },
        ]);
        assert_eq!(serde_json::Value::Array(responses), expected);
        assert!(native.borrow().contains(&PiNativeEvent::Notify { level: "warning".into(), text: "heads up".into() }));
    });
}

fn cancelled(id: &str) -> serde_json::Value {
    json!({ "type": "extension_ui_response", "id": id, "cancelled": true })
}

#[test]
fn cancels_a_dialog_nobody_can_answer_a_timed_dialog_at_its_deadline_and_open_dialogs_at_a_stop() {
    run(async {
        let pick = json!({ "id": "x", "method": "select", "title": "Pick", "options": ["A"] });
        let unattended = Setup::pi(script().on_prompt(move |run| run.ask(pick.clone(), "ok"))).rig().await;
        let id = unattended.session().await;
        unattended.say(&id, "go").await;
        assert_eq!(*unattended.pi().ui_responses.borrow(), [cancelled("x")]);

        let quick = json!({ "id": "t", "method": "confirm", "title": "Quick?", "message": "", "timeout": 30 });
        let timed = Setup::pi(script().on_prompt(move |run| run.ask(quick.clone(), "ok"))).rig().await;
        let id = timed.session().await;
        let aborted = Rc::new(Cell::new(false));
        let sink = aborted.clone();
        let input = message("go").asks_later(move |request| {
            let (signal, sink) = (request.abort_signal.unwrap(), sink.clone());
            Box::pin(async move {
                signal.cancelled().await;
                sink.set(true);
                Ok(ApprovalDecision::Deny)
            })
        });
        timed.send(&id, &input).await.unwrap();
        wait_for(|| aborted.get()).await;
        assert_eq!(*timed.pi().ui_responses.borrow(), [cancelled("t")]);

        let stopped = Setup::pi(script().on_prompt(|run| run.pi.ui(json!({ "id": "o", "method": "input", "title": "Wait" })))).rig().await;
        let id = stopped.session().await;
        let stop = AbortController::new();
        let turn = stopped.send(&id, &message("go").stopped_by(&stop).asks_later(|_| never()));
        stopped.running().await;
        pause(20).await;
        stop.abort();
        assert_eq!(turn.await.unwrap_err().name(), "AbortError");
        assert!(stopped.pi().ui_responses.borrow().contains(&cancelled("o")));
    });
}

#[test]
fn cancels_a_timed_extension_dialog_even_when_its_observer_never_returns() {
    for blocks_progress in [false, true] {
        run(async {
            let quick = json!({ "id": "timed", "method": "confirm", "title": "Quick?", "message": "", "timeout": 50 });
            let r = Setup::pi(script().on_prompt(move |run| run.ask(quick.clone(), "continued"))).rig().await;
            let id = r.session().await;
            let held = Deferred::<()>::new();
            let (observed, asked) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(0)));
            let (seen, release) = (observed.clone(), held.promise());
            let (asks, noticed, wait) = (asked.clone(), observed.clone(), held.promise());
            let input = message("go").asks_later(move |_| {
                noticed.set(true);
                asks.set(asks.get() + 1);
                let wait = wait.clone();
                Box::pin(async move {
                    let _ = wait.await;
                    Ok(allow())
                })
            });
            let input = input.set(|input| {
                input.on_engine_event = Some(Rc::new(move |event| {
                    if blocks_progress && matches!(event, EngineStreamEvent::PermissionRequest { .. }) {
                        seen.set(true);
                        return release.clone();
                    }
                    Promise::resolved(())
                }));
            });
            let turn = r.send(&id, &input);
            wait_for(|| observed.get()).await;
            wait_for(|| r.pi().ui_responses.borrow().len() == 1).await;
            assert_eq!(*r.pi().ui_responses.borrow(), [cancelled("timed")]);
            if blocks_progress {
                assert_eq!(asked.get(), 0);
            }
            held.resolve(());
            assert_eq!(turn.await.unwrap().text, "continued");
            assert_eq!(r.pi().ui_responses.borrow().len(), 1);
        });
    }
}

/// An extension command that says `notice` and starts no run.
fn notice_command(name: &'static str, notice: &'static str) -> Script {
    script().commands([json!({ "name": name, "source": "extension" })]).on_command(move |command, pi| {
        let mine = command["type"] == "prompt" && command["message"] == format!("/{name}");
        if mine {
            pi.ui(json!({ "id": "n1", "method": "notify", "message": notice }));
            pi.respond(command, json!({ "disposition": "handled" }));
        }
        mine
    })
}

#[test]
fn returns_what_an_extension_command_said_when_it_starts_no_run() {
    run(async {
        let r = Setup::pi(notice_command("mcp", "2 servers connected")).rig().await;
        let id = r.session().await;
        let input = message("/mcp").set(|input| input.turn_instructions = Some("turn rule".into()));
        assert_eq!(r.send(&id, &input).await.unwrap().text, NOTICES);
        // A session command must keep its leading slash.
        assert_eq!(r.pi().sent("prompt")[0]["message"], "/mcp");
    });
}

#[test]
fn does_not_turn_extension_only_notices_into_final_delivery_directives() {
    run(async {
        let r = Setup::pi(notice_command("notice", "External notice [send-file:/synthetic/private.txt]")).rig().await;
        let id = r.session().await;
        let input = message("/notice");
        assert_eq!(r.send(&id, &input).await.unwrap().text, NOTICES);
        contains(&input.text(), "External notice");
    });
}

#[test]
fn keeps_a_confirmed_model_write_followed_by_a_failed_read_uncertain_including_when_clearing_a_default() {
    run(async {
        let fail_state = Rc::new(Cell::new(false));
        let fails = fail_state.clone();
        let r = Setup::pi(script().on_command(move |command, pi| {
            let fail = command["type"] == "get_state" && fails.get();
            if fail {
                pi.fail(command, "Model not found: fakeprov2/dup-model");
            }
            fail
        }))
        .rig()
        .await;
        let id = r.session().await;
        r.say(&id, "start").await;
        r.write_config(json!({ "approvalMode": "bypass", "model": "fakeprov2/dup-model" }));
        fail_state.set(true);
        let live = r.native().get_live_session(&id).unwrap();
        let current = || -> tb_engine_api::IsCurrentSession { Rc::new(|| Box::pin(async { Ok(true) })) };
        assert!(live.set_model(None, current()).await.unwrap_err().is(PI_NATIVE_UNCERTAIN));
        assert_eq!(r.pi().state.borrow()["model"]["provider"], "fakeprov2");
        let error = live.set_model(Some(("fakeprov".into(), "dup-model".into())), current()).await.unwrap_err();
        assert!(error.is(PI_NATIVE_UNCERTAIN));
    });
}

const PIXEL: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

fn from_base64(text: &str) -> Vec<u8> {
    tb_js::hash::from_base64(text)
}

#[test]
fn withholds_images_from_a_text_only_model_and_says_why() {
    run(async {
        let r = Setup::pi(Script { model: Some(text_model("fakeprov", "plain-model")), ..script() }).rig().await;
        let file = r.root.path("pixel.png");
        std::fs::write(&file, from_base64(PIXEL)).unwrap();
        let id = r.session().await;
        let notes = r.notices(&id);
        r.send(&id, &message("look").set(|input| input.files = vec![file.clone()])).await.unwrap();
        let prompt = r.pi().sent("prompt")[0].clone();
        assert!(prompt.get("images").is_none());
        contains(prompt["message"].as_str().unwrap(), &format!("Attachment: {file}"));
        assert_eq!(notes.borrow().len(), 1);

        r.native().set_model(&id, Some(PiModelRef::new("fakeprov", "dup-model"))).await.unwrap();
        r.send(&id, &message("look again").set(|input| input.files = vec![file.clone()])).await.unwrap();
        assert_eq!(r.pi().sent("prompt")[1]["images"], json!([{ "type": "image", "data": PIXEL, "mimeType": "image/png" }]));
    });
}

#[test]
fn sends_a_bmp_for_pi_to_convert_and_says_which_images_went_by_path_only() {
    run(async {
        let r = Setup::default().rig().await;
        let mut bmp = vec![0_u8; 70];
        for (at, bytes) in [(0, &b"BM"[..]), (2, &[70]), (10, &[54]), (14, &[40]), (18, &[2]), (22, &[2]), (26, &[1]), (28, &[24])] {
            bmp[at..at + bytes.len()].copy_from_slice(bytes);
        }
        let scan = r.root.path("scan.bmp");
        std::fs::write(&scan, &bmp).unwrap();
        // Over the per-message budget by size alone, so it is never read: a sparse file is enough.
        let huge = r.root.path("huge.png");
        std::fs::write(&huge, from_base64("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJ")).unwrap();
        std::fs::OpenOptions::new().write(true).open(&huge).unwrap().set_len(65 * 1024 * 1024).unwrap();
        let id = r.session().await;
        let notes = r.notices(&id);
        let turn = message("look").set(|input| {
            input.files = vec![scan, huge.clone()];
            input.locale = Some(Locale::Zh);
        });
        r.send(&id, &turn).await.unwrap();
        let prompt = r.pi().sent("prompt")[0].clone();
        assert_eq!(prompt["images"], json!([{ "type": "image", "data": tb_js::hash::base64(&bmp), "mimeType": "image/bmp" }]));
        contains(prompt["message"].as_str().unwrap(), &format!("Attachment: {huge}"));
        let withheld = "以下图片没有直接发给模型，只以文件路径提供：huge.png（单张超过 64 MiB）。";
        assert_eq!(*notes.borrow(), [("warning".to_owned(), withheld.to_owned())]);
        assert!(turn.texts().contains(&format!("[Pi] {withheld}")));

        assert_eq!(r.native().follow_up(&id, "later", vec![huge]).await.unwrap(), "queued");
        assert!(r.pi().sent("follow_up").last().unwrap().get("images").is_none());
        assert_eq!(notes.borrow().last().unwrap().1, "Sent as file paths only, not as images: huge.png (over 64 MiB).");
    });
}
