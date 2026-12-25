//! `pi-rpc-adapter.test.ts`: extension errors, sessions and process lifecycle.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::errors::{Incomplete, incomplete_details};
use tb_engine_api::{AdapterUsage, EngineAdapter, HistoryStateInput, Locale, RestartOptions, RestartOutcome};
use tb_engine_pi::pi_native_types::PiNativeEvent;
use tb_js::{json, json::stringify};

use crate::common::*;

/// Reports once, when Pi answers its first `get_state`.
fn startup_error(event: serde_json::Value) -> impl Fn(&serde_json::Value, &Pi) -> bool {
    let reported = Cell::new(false);
    move |command, pi| {
        if command["type"] == "get_state" && !reported.replace(true) {
            pi.send(event.clone());
        }
        false
    }
}

fn extension_error(path: &str, event: &str, error: &str) -> serde_json::Value {
    json!({ "type": "extension_error", "extensionPath": path, "event": event, "error": error })
}

#[test]
fn retains_startup_errors_and_exposes_running_errors_without_replaying_them_next_turn() {
    run(async {
        let reported = Cell::new(false);
        let path = "/synthetic/extensions/broken.ts";
        let pi = script().on_command(startup_error(extension_error(path, "session_start", "STARTUP_EXTENSION_FAILURE"))).on_prompt(move |run| {
            if !reported.replace(true) {
                run.emit(extension_error(path, "before_agent_start", "RUNNING_EXTENSION_FAILURE"));
            }
            run.reply("The model still answered.");
            run.finish();
        });
        let r = Setup::pi(pi).rig().await;
        let id = r.session().await;
        let native = r.watch(&id);
        let input = message("check extensions");
        let result = r.send(&id, &input).await.unwrap();
        contains(&input.text(), "STARTUP_EXTENSION_FAILURE");
        contains(&input.text(), "RUNNING_EXTENSION_FAILURE");
        lacks(&input.text(), "/synthetic/extensions/");
        contains(&result.text, "2 extension errors");
        contains(&result.text, "The model still answered.");
        assert_eq!(native.borrow().iter().filter(|event| matches!(event, PiNativeEvent::ExtensionError(_))).count(), 2);
        let next = message("unrelated next turn");
        assert_eq!(r.send(&id, &next).await.unwrap().text, "The model still answered.");
        lacks(&next.json(), "EXTENSION_FAILURE");
    });
}

#[test]
fn keeps_error_details_and_delivery_looking_text_out_of_the_final_reply() {
    run(async {
        let pi = script().on_prompt(|run| {
            run.emit(extension_error("/synthetic/extensions/broken.ts", "tool_call", "Cannot load resource [send-file:/synthetic/private.txt]"));
            run.reply("正文");
            run.finish();
        });
        let r = Setup::pi(pi).rig().await;
        let id = r.session().await;
        let input = message("check").set(|input| input.locale = Some(Locale::Zh));
        let result = r.send(&id, &input).await.unwrap();
        contains(&result.text, "1 个扩展错误");
        lacks(&result.text, "send-file");
        lacks(&result.text, "Cannot load resource");
        assert_eq!(input.of("result"), [json!({ "type": "result", "text": result.text, "sessionId": id })]);
        contains(&input.text(), "Cannot load resource");
    });
}

#[test]
fn bounds_noisy_extension_diagnostics_while_retaining_the_full_turn_error_count() {
    run(async {
        let pi = script().on_prompt(|run| {
            for index in 0..37 {
                run.emit(extension_error("/synthetic/broken.ts", "tool_call", &format!("Repeated failure {index}")));
            }
            run.reply("Completed.");
            run.finish();
        });
        let r = Setup::pi(pi).rig().await;
        let id = r.session().await;
        let input = message("check");
        let result = r.send(&id, &input).await.unwrap();
        contains(&result.text, "37 extension errors");
        assert_eq!(input.texts().iter().filter(|text| text.contains("Repeated failure")).count(), 20);
    });
}

#[test]
fn also_surfaces_startup_diagnostics_when_the_turn_runs_a_built_in_command() {
    run(async {
        let pi = script().on_command(startup_error(extension_error("/synthetic/broken.ts", "session_start", "RESOURCE_FAILED")));
        let r = Setup::pi(pi).rig().await;
        let id = r.session().await;
        let input = message("/session");
        let result = r.send(&id, &input).await.unwrap();
        contains(&result.text, "1 extension error occurred");
        lacks(&result.text, "RESOURCE_FAILED");
        assert!(r.pi().sent("prompt").is_empty());
        assert_eq!(input.of("result"), [json!({ "type": "result", "text": result.text, "sessionId": id })]);
    });
}

#[test]
fn creates_a_real_session_id_without_starting_pi_then_starts_it_with_native_flags_only() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        assert!(tb_js::re!("^[0-9a-f-]{36}$").test(&id));
        assert_eq!(r.spawner.count(), 0);
        let input = message("hello");
        let response = r.send(&id, &input).await.unwrap();
        let pi = r.pi();
        assert_eq!(pi.args[..2], ["--mode", "rpc"]);
        for wanted in [["--session-dir", &format!("{}/pi/sessions", r.state_dir)], ["--session-id", &id], ["-e", "/synthetic/dist/pi-bridge-extension.js"]] {
            assert!(pi.has_args(&wanted), "{wanted:?}");
        }
        // --model/--thinking would be re-applied on every fork and override a resumed session's own model.
        for unwanted in ["--model", "--thinking", "--session"] {
            assert!(!pi.has_args(&[unwanted]), "{unwanted}");
        }
        assert!(pi.env.get("TAROBIRD_PI_BRIDGE_TOKEN").is_some_and(|token| token.len() == 64));
        assert_eq!(pi.env.get("PI_CODING_AGENT_DIR"), Some(r.root.path("agent").as_str()));
        assert_eq!((response.text.as_str(), response.session_id.as_deref()), ("ok", Some(id.as_str())));
        assert_eq!(
            response.usage,
            Some(AdapterUsage { input_tokens: 80, output_tokens: 20, cached_tokens: Some(40), cost_usd: Some(0.001), ..AdapterUsage::default() })
        );
        assert_eq!(input.kinds(), ["session", "assistant_text", "assistant_text", "result"]);
        assert!(input.events.borrow()[1].get("delta").is_none());
        assert_eq!(input.events.borrow()[2]["delta"], true);
    });
}

#[test]
fn restart_session_ends_only_that_sessions_process_and_the_next_turn_starts_a_new_one_on_the_same_session() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        let restart = async || r.adapter.restart_session(&id, RestartOptions::default()).await.unwrap();
        assert!(matches!(restart().await, RestartOutcome::NotRunning));
        r.say(&id, "hello").await;
        assert_eq!(r.spawner.count(), 1);
        assert!(matches!(restart().await, RestartOutcome::Closed));
        assert!(matches!(restart().await, RestartOutcome::NotRunning));
        let response = r.say(&id, "again").await;
        assert_eq!((response.text.as_str(), response.session_id.as_deref()), ("ok", Some(id.as_str())));
        assert_eq!(r.spawner.count(), 2);
        contains(&r.pi().args.join(" "), &id);
    });
}

#[test]
fn retires_a_process_still_opening_the_same_session_without_letting_it_take_the_first_prompt() {
    run(async {
        let stuck = Rc::new(Cell::new(false));
        let seen = stuck.clone();
        let r = Setup::pi(script().on_command(move |command, _| command["type"] == "get_state" && !seen.replace(true))).rig().await;
        let id = r.session().await;
        let first = r.send(&id, &message("first"));
        wait_for(|| stuck.get()).await;
        let original = r.pi();
        assert!(matches!(r.adapter.restart_session(&id, RestartOptions::default()).await.unwrap(), RestartOutcome::Closed));
        assert_eq!(first.await.unwrap_err().name(), "AbortError");
        assert!(original.sent("prompt").is_empty());
        assert_eq!(r.say(&id, "next").await.session_id.as_deref(), Some(id.as_str()));
        assert_eq!(r.spawner.count(), 2);
    });
}

#[test]
fn resumes_an_existing_session_file_by_absolute_path_and_refuses_one_from_another_workspace() {
    run(async {
        let r = Setup::default().rig().await;
        let dir = r.sessions_dir();
        let here = format!("{dir}/2026-01-01T00-00-00-000Z_resume-here.jsonl");
        write(&here, &session_header("resume-here", &r.workspace));
        write(&format!("{dir}/2026-01-01T00-00-00-000Z_resume-else.jsonl"), &session_header("resume-else", &r.root.path("other")));
        r.say("resume-here", "hi").await;
        assert!(r.pi().has_args(&["--session", &here]));
        assert!(!r.pi().has_args(&["--session-id"]));
        // By id from another directory Pi asks [y/N] on the terminal and reads the first command as the answer.
        contains(r.fails("resume-else", &message("hi")).await.message(), "another workspace");
        assert_eq!(r.spawner.count(), 1);
        contains(r.fails("../escape", &message("hi")).await.message(), "Invalid Pi session id");
    });
}

#[test]
fn restores_a_session_through_a_linked_workspace_after_an_idle_close_and_still_rejects_another_workspace() {
    run(async {
        let r = Setup::default().options(|options| options.idle_worker_ttl_ms = Some(0)).rig().await;
        let link = r.root.path("workspace-link");
        std::os::unix::fs::symlink(&r.workspace, &link).unwrap();
        let id = "linked-workspace";
        write(&format!("{}/2026-01-01_{id}.jsonl", r.sessions_dir()), &format!("{}\n", stringify(&json!({ "type": "session", "id": id, "cwd": r.workspace }))));
        assert_eq!(r.adapter.validate_external_session(id, Some(&link)).await.unwrap().unwrap().session_id, id);
        let linked = |text| message(text).set(|input| input.workspace_override = Some(link.clone()));
        r.send(id, &linked("first")).await.unwrap();
        r.sweep().await;
        r.send(id, &linked("again")).await.unwrap();
        assert_eq!(r.spawner.count(), 2);
        contains(r.adapter.validate_external_session(id, Some(&r.root.path("other"))).await.unwrap_err().message(), "another workspace");
    });
}

#[test]
fn does_not_reuse_a_pending_worker_for_the_same_id_in_another_workspace() {
    run(async {
        let held: Rc<RefCell<Option<(serde_json::Value, Pi)>>> = Rc::default();
        let (keep, taken) = (held.clone(), Cell::new(false));
        let pi = script().on_command(move |command, pi| {
            let hold = command["type"] == "get_state" && !taken.replace(command["type"] == "get_state" || taken.get());
            if hold {
                *keep.borrow_mut() = Some((command.clone(), pi.clone()));
            }
            hold
        });
        let r = Setup::pi(pi).rig().await;
        let adapter = r.adapter.clone();
        let first = go(async move { adapter.get_context_usage("pending-workspace", None, false).await });
        wait_for(|| held.borrow().is_some()).await;
        let (adapter, other) = (r.adapter.clone(), r.root.path("other"));
        let second = go(async move { adapter.get_context_usage("pending-workspace", Some(&other), false).await });
        pause(10).await;
        let (command, pi) = held.take().unwrap();
        pi.handle(&command);
        first.await.unwrap();
        contains(second.await.unwrap_err().message(), "another workspace");
        assert_eq!(r.spawner.count(), 1);
    });
}

#[test]
fn answers_a_passive_context_reading_only_from_a_process_that_is_already_running_and_starts_none() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        let passive = async || r.adapter.get_context_usage(&id, None, true).await.unwrap();
        assert_eq!(passive().await, None);
        assert_eq!(r.spawner.count(), 0);
        r.say(&id, "hello").await;
        let asked = r.pi().sent("get_session_stats").len();
        let usage = passive().await.unwrap();
        assert_eq!((usage.pressure_tokens, usage.context_window), (Some(266), Some(32000)));
        assert_eq!(r.pi().sent("get_session_stats").len(), asked + 1);
        r.pi().exit(Some(0), None);
        pause(20).await;
        assert_eq!(passive().await, None);
        assert_eq!(r.spawner.count(), 1);
    });
}

#[test]
fn uses_the_current_configured_workspace_for_session_listing_resume_validation_and_context_controls() {
    run(async {
        let r = Setup::default().rig().await;
        let custom = r.root.dir("custom-workspace");
        r.write_config(json!({ "approvalMode": "bypass", "workspacePath": custom }));
        let id = "custom-workspace";
        write(&format!("{}/2026-01-01_{id}.jsonl", r.sessions_dir()), &format!("{}\n", stringify(&json!({ "type": "session", "id": id, "cwd": custom }))));
        let listed = r.adapter.list_external_sessions(None, None).await.unwrap();
        assert_eq!(listed.iter().map(|row| row.session_id.as_str()).collect::<Vec<_>>(), [id]);
        assert_eq!(r.adapter.validate_external_session(id, None).await.unwrap().unwrap().cwd, custom);
        r.adapter.get_context_usage(id, None, false).await.unwrap();
        assert_eq!(r.pi().cwd, custom);
        r.write_config(json!({ "approvalMode": "bypass", "workspacePath": r.workspace }));
        contains(r.adapter.get_context_usage(id, None, false).await.unwrap_err().message(), "another workspace");
        // An explicit conversation binding still wins over the Bot's current default workspace.
        r.adapter.get_context_usage(id, Some(&custom), false).await.unwrap();
    });
}

#[test]
fn reports_startup_failures_without_leaking_native_paths() {
    run(async {
        let pi = Script { exit_at_start: Some((1, "Error: bad flag\n  /synthetic/accounts/someone/pi/docs/cli.md\n")), ..script() };
        let r = Setup::pi(pi).rig().await;
        let id = r.session().await;
        let error = r.fails(&id, &message("hi")).await;
        contains(error.message(), "Pi exited during startup: Error: bad flag");
        lacks(error.message(), "someone");
    });
}

#[test]
fn fails_an_interrupted_turn_and_starts_a_fresh_process_for_the_next_message() {
    run(async {
        let runs = Cell::new(0);
        let r = Setup::pi(script().on_prompt(move |run| {
            runs.set(runs.get() + 1);
            if runs.get() == 1 {
                return run.pi.exit(Some(1), None);
            }
            run.reply("back");
            run.finish();
        }))
        .rig()
        .await;
        let id = r.session().await;
        let error = r.fails(&id, &message("die")).await;
        assert_eq!(incomplete_details(&error), Some(Incomplete::INTERRUPTED));
        assert_eq!(r.say(&id, "again").await.text, "back");
        assert_eq!(r.spawner.count(), 2);
    });
}

fn logged(setup: Setup, ttl: u64) -> (Setup, Rc<RefCell<Vec<String>>>) {
    let lines: Rc<RefCell<Vec<String>>> = Rc::default();
    let sink = lines.clone();
    let setup = setup.options(move |options| {
        options.idle_worker_ttl_ms = Some(ttl);
        options.log = Some(Rc::new(move |line| sink.borrow_mut().push(line.to_owned())));
    });
    (setup, lines)
}

#[test]
fn asks_pi_instead_of_trusting_a_cached_run_flag_before_keeping_an_expired_idle_worker() {
    run(async {
        // A cached isStreaming left at true made the sweep skip the worker before ever asking Pi again.
        let (setup, lines) = logged(Setup::default(), 0);
        let r = setup.rig().await;
        let id = r.session().await;
        r.say(&id, "hi").await;
        let pi = r.pi();
        pi.send(json!({ "type": "agent_start" }));
        pause(10).await;
        assert!(r.adapter.has_pending_native_work());
        r.sweep().await;
        wait_for(|| pi.exited()).await;
        assert!(lines.borrow().iter().any(|line| line.contains(&id[..8]) && line.contains("closed")));
    });
}

#[test]
fn says_once_why_an_expired_idle_worker_is_kept_and_again_only_when_the_reason_changes() {
    run(async {
        let (setup, lines) = logged(Setup::default(), 0);
        let r = setup.rig().await;
        let id = r.session().await;
        r.say(&id, "hi").await;
        let pi = r.pi();
        pi.follow_up.borrow_mut().push("parked".into());
        r.sweep().await;
        r.sweep().await;
        assert_eq!(lines.borrow().iter().filter(|line| line.contains("kept")).count(), 1);
        contains(&lines.borrow()[0], "pending messages: 1");
        lacks(&lines.borrow()[0], "parked");
        pi.follow_up.borrow_mut().clear();
        r.sweep().await;
        wait_for(|| pi.exited()).await;
        contains(lines.borrow().last().unwrap(), "closed");
    });
}

#[test]
fn names_what_keeps_an_idle_worker_fresh_after_its_last_turn() {
    run(async {
        let (setup, lines) = logged(Setup::default(), 40);
        let r = setup.rig().await;
        let id = r.session().await;
        r.say(&id, "hi").await;
        pause(60).await;
        r.adapter.get_history_state(&id, HistoryStateInput::default()).await.unwrap();
        r.sweep().await;
        assert!(tb_js::re!(r"kept fresh by a conversation history read; last turn \d+ s ago").test(lines.borrow().last().unwrap()));
        pause(1_100).await;
        r.adapter.get_history_state(&id, HistoryStateInput::default()).await.unwrap();
        r.sweep().await;
        assert_eq!(lines.borrow().iter().filter(|line| line.contains("kept fresh")).count(), 1);
        assert!(!r.pi().exited());
    });
}

#[test]
fn does_not_let_a_state_reply_read_before_a_run_settled_overwrite_the_settle_that_followed_it() {
    run(async {
        // Pi writes a get_state reply (still streaming) and then agent_settled into one stdout chunk; the
        // reply's await resumes after the event and wrote isStreaming back to true.
        let racing = Rc::new(Cell::new(false));
        let race = racing.clone();
        let r = Setup::pi(script().on_command(move |command, pi| {
            if command["type"] != "get_state" || !race.replace(false) {
                return false;
            }
            let state = with(serde_json::Value::Object(pi.state.borrow().clone()), json!({ "isStreaming": true, "messageCount": 0, "pendingMessageCount": 0 }));
            pi.send_raw(&format!("{}\n{}\n", stringify(&response(command, state)), stringify(&json!({ "type": "agent_settled", "aborted": false }))));
            true
        }))
        .rig()
        .await;
        let id = r.session().await;
        r.say(&id, "hi").await;
        assert!(!r.adapter.has_pending_native_work());
        racing.set(true);
        r.native().get_state(&id).await.unwrap();
        pause(10).await;
        assert!(!r.adapter.has_pending_native_work());
    });
}

#[test]
fn closes_idle_workers_only_after_pi_itself_reports_nothing_pending() {
    run(async {
        let r = Setup::default().options(|options| options.idle_worker_ttl_ms = Some(0)).rig().await;
        let id = r.session().await;
        r.say(&id, "hi").await;
        let pi = r.pi();
        pi.follow_up.borrow_mut().push("parked".into());
        r.sweep().await;
        assert!(!pi.exited());
        pi.follow_up.borrow_mut().clear();
        r.sweep().await;
        wait_for(|| pi.exited()).await;
        assert!(!r.adapter.has_pending_native_work());
    });
}

#[test]
fn lists_and_validates_sessions_of_this_workspace() {
    run(async {
        let r = Setup::default().rig().await;
        let named = stringify(&json!({ "type": "session_info", "id": "a", "parentId": null, "name": "named session" }));
        write(&format!("{}/2026-01-01T00-00-00-000Z_listed.jsonl", r.sessions_dir()), &format!("{}{named}\n", session_header("listed", &r.workspace)));
        let listed = r.adapter.list_external_sessions(Some(&r.workspace), None).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!((listed[0].session_id.as_str(), listed[0].title.as_deref(), &listed[0].cwd), ("listed", Some("named session"), &r.workspace));
        let valid = r.adapter.validate_external_session("listed", None).await.unwrap().unwrap();
        assert_eq!((valid.session_id.as_str(), valid.title.as_deref()), ("listed", Some("named session")));
        contains(r.adapter.validate_external_session("missing", None).await.unwrap_err().message(), "not found");
        let usage = r.adapter.get_context_usage("listed", None, false).await.unwrap().unwrap();
        assert_eq!((usage.pressure_tokens, usage.context_window), (Some(266), Some(32000)));
    });
}
