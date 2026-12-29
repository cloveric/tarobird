//! `tests/omp-rpc-adapter.test.ts`: ordinary turns, commands, workspaces,
//! compaction, queues, side questions and tasks.
mod common;

use common::*;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use tb_engine_api::*;
use tb_engine_omp::omp_rpc_adapter::{OmpAsideOptions, OmpRpcAdapter, OmpRpcAdapterOptions};
use tb_engine_omp::omp_rpc_protocol::OMP_PROTOCOL_VERSION_ERROR;
use tb_js::json::ValueExt;
use tb_js::{AbortController, JsError, Promise, Value, json, obj};

#[test]
fn keeps_the_goal_owner_until_the_native_abort_returns() {
    run(async {
        let dir = TempDir::new();
        let held = Rc::new(RefCell::new(None));
        let pause = held.clone();
        let (adapter, spawned) = scripted(options(&dir), move |cmd, omp| {
            match kind(cmd) {
                "get_state" => omp.reply(cmd, with(default_state(), json!({ "isSettled": false }))),
                "goal" if text(cmd, "op") == "create" => omp.reply(cmd, json!({ "goal": { "objective": "first", "status": "active" } })),
                "goal" if text(cmd, "op") == "pause" => omp.reply(cmd, json!({ "goal": { "objective": "first", "status": "paused" } })),
                "abort_and_restore_queue" => *pause.borrow_mut() = Some(cmd.clone()),
                _ => return false,
            }
            true
        });
        let stop = AbortController::new();
        let started = Rc::new(Cell::new(false));
        let seen = started.clone();
        let input = WatchGoal {
            source_message_id: None,
            objective: "first".into(),
            abort_signal: Some(stop.signal()),
            on_engine_event: Some(Rc::new(move |_| {
                seen.set(true);
                Promise::resolved(())
            })),
            mode: None,
            is_current_session: None,
            workspace_override: None,
            token_budget: None,
            on_approval_request: None,
        };
        let second = WatchGoal { objective: "second".into(), abort_signal: None, on_engine_event: None, ..input.clone() };
        let owner = adapter.clone();
        let first = Promise::start(async move { owner.watch_thread_goal("s", input).await });
        until("goal session", || started.get()).await;
        let replace = || adapter.watch_thread_goal("s", second.clone());
        fails_with(replace().await, "work in the background");
        stop.abort();
        until("abort request", || held.borrow().is_some()).await;
        assert!(adapter.has_pending_native_work());
        fails_with(replace().await, "work in the background");
        fails_with(adapter.send_user_message("s", message("next")).await, "work in the background");
        spawned.last().reply_empty(&held.take().unwrap());
        assert_eq!(first.await.unwrap().goal.unwrap().status, GoalStatus::Paused);
        assert!(!adapter.has_pending_native_work());
        adapter.destroy().await.unwrap();
    });
}

#[derive(Default)]
struct EffortTrace {
    writes: RefCell<Vec<String>>,
    prompts: RefCell<Vec<(Option<String>, Option<String>)>>,
}

#[test]
fn applies_effort_across_live_and_new_sessions_and_keeps_selected_and_effective_values_distinct() {
    run(async {
        let dir = TempDir::new();
        let persist = |effort: Option<&str>| dir.config(obj! { "engine": "omp", "effort" ?: effort });
        let config_path = persist(None);
        let sessions: Rc<RefCell<Vec<Rc<EffortTrace>>>> = Rc::default();
        let list = sessions.clone();
        let (spawn, kill, _) = spawner(move |index| {
            let trace = Rc::new(EffortTrace::default());
            list.borrow_mut().push(trace.clone());
            let has_ceiling = index == 0;
            let selected = RefCell::new(has_ceiling.then(|| "auto".to_owned()));
            let effective = RefCell::new(has_ceiling.then(|| "high".to_owned()));
            let fake = FakeOmp::new(move |cmd, omp| match kind(cmd) {
                "get_state" => {
                    let mut state = default_state();
                    let fields = state.as_object_mut().unwrap();
                    fields.remove("sessionFile");
                    fields.remove("thinkingLevel");
                    for (key, value) in [("configuredThinkingLevel", &selected), ("thinkingLevel", &effective)] {
                        if let Some(value) = &*value.borrow() {
                            fields.insert(key.into(), json!(value));
                        }
                    }
                    omp.reply(cmd, state);
                }
                "set_thinking_level" => {
                    let level = text(cmd, "level");
                    trace.writes.borrow_mut().push(level.into());
                    // A native session ceiling: success can still resolve max to xhigh.
                    *effective.borrow_mut() = match level {
                        "inherit" => None,
                        "max" if has_ceiling => Some("xhigh".into()),
                        "auto" => Some("high".into()),
                        _ => Some(level.into()),
                    };
                    *selected.borrow_mut() = if level == "auto" { Some("auto".into()) } else { effective.borrow().clone() };
                    omp.reply_empty(cmd);
                }
                "get_entries" => omp.reply(cmd, json!({ "entries": [], "leafId": null })),
                "prompt" => {
                    trace.prompts.borrow_mut().push((selected.borrow().clone(), effective.borrow().clone()));
                    omp.reply_empty(cmd);
                    omp.finish(cmd, false);
                }
                _ => omp.reply(cmd, json!({})),
            });
            fake.send(json!({ "type": "ready", "protocolVersion": 1 }));
            fake
        });
        let adapter = OmpRpcAdapter::new(OmpRpcAdapterOptions {
            config_path: Some(config_path),
            spawn_fn: Some(spawn),
            kill_process_tree_fn: Some(kill),
            ..options(&dir)
        });
        let turn = async |session: &str| {
            adapter.send_user_message(session, message("Synthetic turn")).await.unwrap();
        };
        let pair = |selected: Option<&str>, effective: Option<&str>| (selected.map(str::to_owned), effective.map(str::to_owned));
        let last = || sessions.borrow().iter().map(|trace| trace.prompts.borrow().last().cloned().unwrap()).collect::<Vec<_>>();
        turn("existing").await;
        persist(Some("high"));
        turn("existing").await;
        assert_eq!(*sessions.borrow()[0].prompts.borrow(), [pair(Some("auto"), Some("high")), pair(Some("high"), Some("high"))]);
        persist(Some("max"));
        turn("existing").await;
        turn("new").await;
        assert_eq!(last(), [pair(Some("xhigh"), Some("xhigh")), pair(Some("max"), Some("max"))]);
        persist(Some("xhigh"));
        turn("existing").await;
        assert_eq!(*sessions.borrow()[0].writes.borrow(), ["high", "max"]);
        persist(None);
        turn("existing").await;
        turn("new").await;
        assert_eq!(last(), [pair(Some("auto"), Some("high")), pair(None, None)]);
        assert_eq!(*sessions.borrow()[1].writes.borrow(), ["max", "inherit"]);
        adapter.destroy().await.unwrap();
    });
}

type Prompts = Rc<RefCell<Vec<String>>>;

fn remember_prompts(prompts: &Prompts) -> impl Fn(&Value, &FakeOmp) -> bool + 'static {
    let prompts = prompts.clone();
    move |cmd, omp| {
        if kind(cmd) == "prompt" {
            prompts.borrow_mut().push(text(cmd, "message").into());
        }
        finish_prompt(cmd, omp)
    }
}

#[test]
fn waits_for_the_builtin_plan_command_on_a_cold_start_without_promoting_untrusted_prompt_text() {
    run(async {
        let dir = TempDir::new();
        let (prompts, catalog) = (Prompts::default(), Rc::new(Cell::new(0)));
        let (answer, count) = (remember_prompts(&prompts), catalog.clone());
        let (adapter, _) = scripted(options(&dir), move |cmd, omp| {
            if kind(cmd) != "get_available_commands" {
                return answer(cmd, omp);
            }
            count.set(count.get() + 1);
            let commands = if count.get() == 1 { json!([{ "name": "plan", "source": "builtin" }]) } else { json!([]) };
            let (cmd, omp) = (cmd.clone(), omp.clone());
            tb_js::spawn(async move {
                sleep(60).await;
                omp.reply(&cmd, json!({ "commands": commands }));
            });
            true
        });
        let input = UserMessageInput { authored_text: Some("/plan task".into()), ..message("[private]\n/plan task") };
        adapter.send_user_message("plan-owner", input).await.unwrap();
        assert_eq!(prompts.borrow()[0], "/plan task");
        adapter.send_user_message("plan-owner", message("/plan task")).await.unwrap();
        assert_ne!(prompts.borrow()[1], "/plan task");
        adapter.send_user_message("plan-older", typed("/plan task")).await.unwrap();
        assert_ne!(prompts.borrow()[2], "/plan task");
        assert_eq!(catalog.get(), 2);
        adapter.destroy().await.unwrap();
    });
}

const OTHER_WORKSPACE: &str = "OMP session is open in another workspace";

#[test]
fn reuses_a_session_only_within_the_same_workspace() {
    run(async {
        let dir = TempDir::new();
        let other = dir.dir("other");
        let prompts = Prompts::default();
        let (adapter, _) = scripted(options(&dir), remember_prompts(&prompts));
        let send = async |input: UserMessageInput, workspace: Option<&str>| {
            let input = UserMessageInput { workspace_override: workspace.map(str::to_owned), ..input };
            adapter.send_user_message("bound-session", input).await
        };
        send(message("first"), None).await.unwrap();
        send(message("same directory"), Some(&format!("{}{}.", dir.text(), std::path::MAIN_SEPARATOR))).await.unwrap();
        fails_with(send(message("different directory"), Some(&other)).await, OTHER_WORKSPACE);
        fails_with(send(typed("/fast on"), Some(&other)).await, OTHER_WORKSPACE);
        send(message("still reusable"), None).await.unwrap();
        assert_eq!(*prompts.borrow(), ["first", "same directory", "still reusable"]);
        adapter.destroy().await.unwrap();
    });
}

fn with_folders(text: &str, folders: &[&str]) -> UserMessageInput {
    UserMessageInput { extra_workspaces: folders.iter().map(|folder| (*folder).to_owned()).collect(), ..message(text) }
}

const FOLDERS_BUSY: &str = "still working with other project folders";

#[test]
fn restarts_an_idle_worker_when_the_extra_folders_change_on_the_same_session() {
    run(async {
        let dir = TempDir::new();
        let (adapter, spawned) = scripted(options(&dir), finish_prompt);
        for folders in [&["/tmp/api", "/tmp/docs"][..], &["/tmp/api", "/tmp/docs"], &[], &[]] {
            adapter.send_user_message("folder-session", with_folders("x", folders)).await.unwrap();
        }
        assert_eq!(spawned.folders(), [vec!["--add-dir=/tmp/api".to_owned(), "--add-dir=/tmp/docs".into()], vec![]]);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn never_answers_a_message_in_a_process_that_has_another_messages_folders() {
    run(async {
        let dir = TempDir::new();
        let prompts = Prompts::default();
        let running: Rc<RefCell<Option<(Value, FakeOmp)>>> = Rc::default();
        let (list, current) = (prompts.clone(), running.clone());
        let (adapter, spawned) = scripted(options(&dir), move |cmd, omp| {
            if kind(cmd) != "prompt" {
                return false;
            }
            list.borrow_mut().push(text(cmd, "message").into());
            omp.reply(cmd, json!({}));
            *current.borrow_mut() = Some((cmd.clone(), omp.clone()));
            true
        });
        let finish = || {
            let (cmd, omp) = running.take().unwrap();
            omp.finish(&cmd, false);
        };
        let start = |text: &str, folders: &[&str]| send(&adapter, "race-session", with_folders(text, folders));
        // The other two arrive while the first one's process is starting.
        let first = start("first", &["/tmp/api"]);
        let (second, none) = (start("second", &["/tmp/private"]), start("none", &[]));
        fails_with(second.await, FOLDERS_BUSY);
        fails_with(none.await, FOLDERS_BUSY);
        until("the first prompt", || prompts.borrow().len() == 1).await;
        // Nor may a message close the process that is answering.
        fails_with(start("later", &[]).await, FOLDERS_BUSY);
        finish();
        first.await.unwrap();
        assert_eq!(*prompts.borrow(), ["first"]);
        assert_eq!(spawned.folders(), [["--add-dir=/tmp/api"]]);
        let next = start("later", &["/tmp/private"]);
        until("the second prompt", || prompts.borrow().len() == 2).await;
        finish();
        next.await.unwrap();
        assert_eq!(spawned.folders(), [["--add-dir=/tmp/api"], ["--add-dir=/tmp/private"]]);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn keeps_a_process_that_a_message_has_taken_but_not_started_yet() {
    run(async {
        let dir = TempDir::new();
        let (adapter, _) = scripted(options(&dir), finish_prompt);
        let start = |folder: &str| send(&adapter, "admission-session", with_folders("x", &[folder]));
        start("/tmp/api").await.unwrap();
        let (same, other) = (start("/tmp/api"), start("/tmp/private"));
        same.await.unwrap();
        fails_with(other.await, FOLDERS_BUSY);
        start("/tmp/private").await.unwrap();
        adapter.destroy().await.unwrap();
    });
}

#[cfg(unix)]
#[test]
fn keeps_a_running_worker_bound_to_the_workspace_resolved_at_launch() {
    run(async {
        let dir = TempDir::new();
        let (original, other, alias) = (dir.dir("original"), dir.dir("other"), dir.path("alias"));
        std::os::unix::fs::symlink(&original, &alias).unwrap();
        let prompts = Prompts::default();
        let (adapter, spawned) = scripted(options(&dir), remember_prompts(&prompts));
        let send = async |text: &str, workspace: &str| {
            adapter.send_user_message("linked-session", UserMessageInput { workspace_override: Some(workspace.into()), ..message(text) }).await
        };
        send("first", &alias).await.unwrap();
        send("equivalent physical path", &original).await.unwrap();
        send("stable alias", &alias).await.unwrap();
        assert_eq!(*spawned.cwds.borrow(), [original.as_str()]);
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&other, &alias).unwrap();
        fails_with(send("retargeted alias", &alias).await, OTHER_WORKSPACE);
        fails_with(send("new physical path", &other).await, OTHER_WORKSPACE);
        assert_eq!(*prompts.borrow(), ["first", "equivalent physical path", "stable alias"]);
        adapter.destroy().await.unwrap();
    });
}

#[cfg(unix)]
#[test]
fn rejects_a_different_workspace_while_a_linked_session_worker_is_starting() {
    run(async {
        let dir = TempDir::new();
        let (original, other, alias) = (dir.dir("original"), dir.dir("other"), dir.path("alias"));
        std::os::unix::fs::symlink(&original, &alias).unwrap();
        let held: Rc<RefCell<Option<(Value, FakeOmp)>>> = Rc::default();
        let goals = Rc::new(Cell::new(0));
        let (state, created) = (held.clone(), goals.clone());
        let (adapter, _) = scripted(options(&dir), move |cmd, omp| match kind(cmd) {
            "goal" => {
                created.set(created.get() + 1);
                omp.reply(cmd, json!({ "goal": null }));
                true
            }
            "get_state" if state.borrow().is_none() => {
                *state.borrow_mut() = Some((cmd.clone(), omp.clone()));
                true
            }
            _ => false,
        });
        let set_goal = |objective: &str, workspace: &str| {
            let input = SetGoal { objective: objective.into(), workspace_override: Some(workspace.into()), ..Default::default() };
            let adapter = adapter.clone();
            Promise::start(async move { adapter.set_thread_goal("starting-session", input).await })
        };
        let first = set_goal("same workspace", &alias);
        until("the startup", || held.borrow().is_some()).await;
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&other, &alias).unwrap();
        let second = set_goal("different workspace", &other);
        let (cmd, omp) = held.borrow().clone().unwrap();
        omp.reply(&cmd, default_state());
        fails_with(second.await, OTHER_WORKSPACE);
        assert_eq!(first.await.unwrap().session_id.as_deref(), Some("starting-session"));
        assert_eq!(goals.get(), 1);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn preserves_command_output_as_literal_presentation() {
    for mode in ["local", "fallback", "compact", "assistant"] {
        run(async {
            let dir = TempDir::new();
            let sample = "Sample presentation text with ```";
            let events = Events::default();
            let options = OmpRpcAdapterOptions { carries_host_directives: Some(Rc::new(|text| text.starts_with("Sample presentation"))), ..options(&dir) };
            let (adapter, _) = scripted(options, move |cmd, omp| {
                if kind(cmd) == "compact" && mode == "compact" {
                    omp.reply(cmd, json!({ "summary": sample }));
                    return true;
                }
                if kind(cmd) != "prompt" {
                    return false;
                }
                if mode != "assistant" {
                    omp.send(json!({ "type": "command_output", "text": sample }));
                }
                let agent_invoked = mode != "local";
                omp.reply(cmd, json!({ "agentInvoked": agent_invoked }));
                if mode == "assistant" {
                    omp.answer(sample);
                }
                if agent_invoked {
                    omp.finish(cmd, true);
                }
                true
            });
            let input = UserMessageInput { on_engine_event: Some(events.sink()), ..typed(if mode == "compact" { "/compact" } else { "sample request" }) };
            let result = adapter.send_user_message("conv-presentation", input).await.unwrap();
            let literal = format!("````\n{sample}\n````");
            assert_eq!(result.text, if mode == "assistant" { sample } else { &literal }, "{mode}");
            if mode == "local" || mode == "fallback" {
                assert!(events.of("assistant_text").iter().any(|event| event["text"] == literal.as_str()), "{mode}");
            }
            adapter.destroy().await.unwrap();
        });
    }
}

#[test]
fn distinguishes_skipped_automatic_compactions_from_failures_and_the_final_success() {
    run(async {
        let dir = TempDir::new();
        let events = Events::default();
        let (adapter, _) = scripted(options(&dir), |cmd, omp| {
            if kind(cmd) != "prompt" {
                return false;
            }
            omp.reply(cmd, json!({}));
            omp.send(json!({ "type": "agent_start" }));
            for result in [
                json!({ "skipped": true, "errorMessage": "Auto-shake found nothing eligible to drop" }),
                json!({ "skipped": true }),
                json!({ "skipped": true, "aborted": true }),
                json!({ "errorMessage": "No document returned" }),
                json!({ "aborted": false }),
            ] {
                omp.send(json!({ "type": "auto_compaction_start", "reason": "threshold" }));
                omp.send(with(json!({ "type": "auto_compaction_end" }), result));
            }
            omp.finish(cmd, false);
            true
        });
        adapter.send_user_message("auto-compact", UserMessageInput { on_engine_event: Some(events.sink()), ..message("test") }).await.unwrap();
        assert_eq!(
            events.statuses("context_compaction"),
            ["started", "skipped", "started", "skipped", "started", "failed", "started", "failed", "started", "completed"]
        );
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn finishes_a_native_compact_no_op_without_reporting_a_failed_or_completed_compaction() {
    run(async {
        let dir = TempDir::new();
        let (events, count) = (Events::default(), Rc::new(Cell::new(0)));
        let calls = count.clone();
        let (adapter, _) = scripted(options(&dir), move |cmd, omp| {
            if kind(cmd) != "compact" {
                return false;
            }
            let skip = calls.replace(calls.get() + 1) == 0;
            let error = if skip { "Nothing to compact (session too small)" } else { "Compaction failed: no available model" };
            omp.send(json!({ "type": "manual_compaction_start" }));
            omp.send(json!({ "type": "manual_compaction_end", "skipped": skip, "aborted": false, "errorMessage": error }));
            omp.fail(cmd, error, None);
            true
        });
        let input = || UserMessageInput { locale: Some(Locale::En), on_engine_event: Some(events.sink()), ..typed("/compact retain decisions") };
        let result = adapter.send_user_message("conv-compact", input()).await.unwrap();
        let shown = result.text.to_lowercase();
        assert!(shown.contains("too short") || shown.contains("nothing to compact"), "{shown}");
        assert_eq!(events.statuses("context_compaction"), ["started", "skipped"]);
        fails_with(adapter.send_user_message("conv-compact", input()).await, "Compaction failed: no available model");
        assert_eq!(events.statuses("context_compaction"), ["started", "skipped", "started", "failed"]);
        assert_eq!((count.get(), events.all().len()), (2, 4));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn uses_the_bound_workers_builtin_fast_command_and_does_not_start_a_cold_session() {
    run(async {
        let dir = TempDir::new();
        let (prompts, allow_fast) = (Prompts::default(), Rc::new(Cell::new(true)));
        let (list, allowed) = (prompts.clone(), allow_fast.clone());
        let (adapter, spawned) = scripted(options(&dir), move |cmd, omp| match kind(cmd) {
            "get_available_commands" => {
                omp.reply(cmd, json!({ "commands": [{ "name": "fast", "source": if allowed.get() { "builtin" } else { "extension" } }] }));
                true
            }
            "prompt" => {
                let message = text(cmd, "message");
                list.borrow_mut().push(message.into());
                let fast = message.starts_with("/fast");
                omp.send(json!({ "type": "command_output", "text": if fast { "Native fast reply." } else { "Ready." } }));
                omp.reply(cmd, json!({ "agentInvoked": !fast }));
                if !fast {
                    omp.finish(cmd, true);
                }
                true
            }
            _ => false,
        });
        let invoke = async |command: &str| {
            let input = UserMessageInput { locale: Some(Locale::En), instructions: Some("Private instructions.".into()), ..typed(command) };
            adapter.send_user_message("conv-fast", input).await.unwrap().text
        };
        assert!(invoke("/fast status").await.contains("before using OMP Fast Mode"));
        assert_eq!(spawned.count(), 0);
        adapter.send_user_message("conv-fast", message("Ready")).await.unwrap();
        for command in ["/fast ultra", "/fast unknown", "/FAST status", "/fast:on"] {
            assert_eq!(invoke(command).await, "Native fast reply.");
        }
        allow_fast.set(false);
        assert!(invoke("/fast on").await.contains("not available"));
        assert_eq!(*prompts.borrow(), ["Ready", "/fast ultra", "/fast unknown", "/fast status", "/fast on"]);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn settles_unowned_startup_dialogs_and_still_routes_live_dialogs_to_their_turn() {
    run(async {
        let dir = TempDir::new();
        let (replies, approved) = (Rc::new(RefCell::new(Vec::new())), Rc::new(Cell::new(0)));
        let (seen, answers) = (RefCell::new(HashSet::new()), replies.clone());
        let held: Rc<RefCell<BTreeMap<String, Value>>> = Rc::default();
        let (adapter, _) = scripted(options(&dir), move |cmd, omp| {
            let method = kind(cmd).to_owned();
            if matches!(&*method, "get_state" | "open_session") && seen.borrow_mut().insert(method.clone()) {
                held.borrow_mut().insert(method.clone(), cmd.clone());
                omp.send(json!({ "type": "extension_ui_request", "method": "notify", "id": format!("status-{method}") }));
                omp.send(json!({ "type": "extension_ui_request", "method": "cancel", "id": format!("cancel-{method}"), "targetId": "unknown" }));
                omp.send(json!({ "type": "extension_ui_request", "method": "confirm", "id": method, "title": "Confirm startup action?" }));
                return true;
            }
            match &*method {
                "prompt" => {
                    omp.reply(cmd, json!({}));
                    held.borrow_mut().insert("live".into(), cmd.clone());
                    omp.send(json!({ "type": "extension_ui_request", "method": "confirm", "id": "live", "title": "Confirm turn action?" }));
                    true
                }
                "extension_ui_response" => {
                    answers.borrow_mut().push(cmd.clone());
                    let id = text(cmd, "id").to_owned();
                    let command = held.borrow_mut().remove(&id);
                    match (&*id, command) {
                        (_, None) => {}
                        ("get_state", Some(command)) => omp.reply(&command, default_state()),
                        ("open_session", Some(command)) => omp.reply(&command, json!({ "cancelled": false })),
                        (_, Some(command)) => {
                            omp.send(json!({ "type": "command_output", "text": "Ready" }));
                            omp.finish(&command, false);
                        }
                    }
                    true
                }
                _ => false,
            }
        });
        let count = approved.clone();
        let on_approval_request = approvals(move |_| {
            count.set(count.get() + 1);
            allow(None)
        });
        let result =
            adapter.send_user_message("startup-dialog", UserMessageInput { on_approval_request: Some(on_approval_request), ..message("Start") }).await.unwrap();
        assert_eq!(result.text, "Ready");
        assert_eq!(
            *replies.borrow(),
            [
                json!({ "type": "extension_ui_response", "id": "get_state", "cancelled": true }),
                json!({ "type": "extension_ui_response", "id": "open_session", "cancelled": true }),
                json!({ "type": "extension_ui_response", "id": "live", "confirmed": true }),
            ]
        );
        assert_eq!(approved.get(), 1);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn projects_only_confirmed_native_todo_results_as_replaceable_plans() {
    run(async {
        let dir = TempDir::new();
        let events = Events::default();
        let sequence = Cell::new(0);
        let (adapter, _) = scripted(options(&dir), move |cmd, omp| {
            if kind(cmd) != "prompt" {
                return false;
            }
            omp.reply(cmd, json!({ "agentInvoked": true }));
            omp.send(json!({ "type": "agent_start" }));
            let todo = |tasks: Value, is_error: bool, has_details: bool| {
                sequence.set(sequence.get() + 1);
                let id = format!("todo-{}", sequence.get());
                omp.send(
                    json!({ "type": "tool_execution_start", "toolName": "todo", "toolCallId": id, "args": { "op": "init", "items": ["Uncommitted input"] } }),
                );
                let mut result = json!({ "content": [{ "type": "text", "text": "Native todo output." }] });
                if has_details {
                    result["details"] = json!({ "op": "init", "storage": "session", "phases": [{ "name": "Tasks", "tasks": tasks }] });
                }
                omp.send(json!({ "type": "tool_execution_end", "toolName": "todo", "toolCallId": id, "isError": is_error, "result": result }));
            };
            let task = |content: &str, status: &str| json!({ "content": content, "status": status });
            todo(json!([task("Alpha", "in_progress"), task("Beta", "pending")]), false, true);
            todo(json!([task("Uncommitted", "completed")]), true, true);
            omp.send(json!({ "type": "tool_execution_end", "toolName": "todo", "parentToolCallId": "child-delegate", "result": {
                "details": { "storage": "session", "phases": [{ "name": "Child", "tasks": [task("Child plan", "completed")] }] },
            } }));
            todo(json!([task("Missing details", "completed")]), false, false);
            todo(json!([task("Beta renamed", "completed"), task("Alpha", "completed")]), false, true);
            todo(json!([task("Beta renamed", "completed"), task("Dropped", "abandoned")]), false, true);
            todo(json!([]), false, true);
            omp.send(json!({ "type": "command_output", "text": "Done" }));
            omp.finish(cmd, true);
            true
        });
        let input = UserMessageInput { on_engine_event: Some(events.sink()), ..message("Use the todo tool") };
        adapter.send_user_message("conv-todo", input).await.unwrap();
        let plans: Vec<Vec<String>> = events
            .of("plan_update")
            .iter()
            .map(|event| event.arr_prop("todos").unwrap().iter().map(|item| format!("{}:{}", text(item, "content"), text(item, "status"))).collect())
            .collect();
        assert_eq!(
            plans,
            [vec!["Alpha:in_progress", "Beta:pending"], vec!["Beta renamed:completed", "Alpha:completed"], vec!["Beta renamed:completed"], vec![]]
        );
        assert_eq!(events.of("tool_result").len(), 7);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn negotiates_v2_reassembles_chunked_frames_and_ends_a_turn_on_prompt_result_and_session_settled() {
    run(async {
        let dir = TempDir::new();
        let events = Events::default();
        let negotiated = Rc::new(Cell::new(false));
        let seen = negotiated.clone();
        let (adapter, _) = scripted(options(&dir), move |cmd, omp| match kind(cmd) {
            "negotiate_protocol" => {
                seen.set(cmd["protocolVersion"] == 2);
                false
            }
            "get_state" => {
                omp.send_chunked(&json!({ "id": cmd["id"], "type": "response", "command": "get_state", "success": true, "data": default_state() }), 32);
                true
            }
            "prompt" => {
                omp.reply_empty(cmd);
                // A non-terminal agent_end (yielded: false) must not end the turn.
                omp.send(json!({ "type": "agent_start" }));
                omp.send(json!({ "type": "message_update", "messageId": "m1", "assistantMessageEvent": { "type": "thinking_delta", "contentIndex": 0, "delta": "Planning..." }, "message": { "role": "assistant", "content": [] } }));
                omp.send(json!({ "type": "agent_end", "messages": [], "isTerminal": false, "yielded": false }));
                omp.send(json!({ "type": "message_update", "messageId": "m1", "assistantMessageEvent": { "type": "text_delta", "contentIndex": 1, "delta": "Hello from omp!" }, "message": { "role": "assistant", "content": [] } }));
                omp.send(json!({ "type": "message_end", "messageId": "m1", "message": { "role": "assistant", "content": [{ "type": "thinking", "thinking": "Planning..." }, { "type": "text", "text": "Hello from omp!" }], "stopReason": "stop" } }));
                omp.send(json!({ "type": "agent_end", "messages": [], "isTerminal": true, "yielded": true }));
                omp.send(json!({ "type": "prompt_result", "id": cmd["id"], "agentInvoked": true, "status": "completed", "sessionSettled": false }));
                let omp = omp.clone();
                tb_js::spawn(async move {
                    sleep(20).await;
                    omp.send(json!({ "type": "session_settled" }));
                });
                true
            }
            _ => false,
        });
        let started = std::time::Instant::now();
        let result = adapter.send_user_message("conv-1", UserMessageInput { on_engine_event: Some(events.sink()), ..message("Say hi") }).await.unwrap();
        assert!(started.elapsed().as_millis() >= 20);
        assert!(negotiated.get());
        assert_eq!(result.text, "Hello from omp!");
        assert!(!events.of("thinking").is_empty() && !events.of("assistant_text").is_empty());
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn aborts_a_running_turn_cleanly_via_the_abort_command() {
    run(async {
        let dir = TempDir::new();
        let prompt: Rc<RefCell<Option<Value>>> = Rc::default();
        let current = prompt.clone();
        let (adapter, spawned) = scripted(options(&dir), move |cmd, omp| match kind(cmd) {
            "prompt" => {
                *current.borrow_mut() = Some(cmd.clone());
                omp.reply_empty(cmd);
                omp.send(json!({ "type": "agent_start" }));
                true
            }
            "abort_and_restore_queue" => {
                omp.reply(cmd, json!({ "steering": [], "followUp": [] }));
                omp.send(json!({ "type": "prompt_result", "id": current.borrow().as_ref().unwrap()["id"], "agentInvoked": true, "status": "aborted", "sessionSettled": true }));
                omp.send(json!({ "type": "session_settled" }));
                true
            }
            _ => false,
        });
        let controller = AbortController::new();
        let turn = send(&adapter, "conv-stop", UserMessageInput { abort_signal: Some(controller.signal()), ..message("Long task") });
        until("the prompt", || prompt.borrow().is_some()).await;
        controller.abort_with(JsError::new("user_stop"));
        let stopped = error(turn.await);
        assert!(stopped.is("AbortError") && stopped.message().contains("aborted"));
        assert!(spawned.last().received_types().contains(&"abort_and_restore_queue".into()));
        assert!(!spawned.last().killed());
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn retires_interrupted_manual_compaction_and_reopens_the_same_session() {
    for cause in ["silent inactivity", "inactivity after start", "stop with abort acknowledgement", "stop with compact reply"] {
        run(async {
            let dir = TempDir::new();
            let session_file = dir.write("native-session.jsonl", format!("{}\n", json!({ "type": "session", "id": "omp-sess-1", "cwd": dir.text() })));
            let is_stop = cause.starts_with("stop");
            let compact_id: Rc<RefCell<Option<Value>>> = Rc::default();
            let processes: Rc<RefCell<Vec<FakeOmp>>> = Rc::default();
            let (id, list, file) = (compact_id.clone(), processes.clone(), session_file.clone());
            let (spawn, kill, spawned) = spawner(move |_| {
                let (id, others, file) = (id.clone(), list.clone(), file.clone());
                let fake = FakeOmp::new(move |cmd, omp| match kind(cmd) {
                    "get_state" => omp.reply(cmd, with(default_state(), json!({ "sessionFile": file }))),
                    "get_entries" => omp.reply(cmd, json!({ "entries": [], "leafId": null })),
                    "compact" => {
                        if cause != "silent inactivity" {
                            omp.send(json!({ "type": "manual_compaction_start" }));
                        }
                        *id.borrow_mut() = Some(cmd["id"].clone());
                    }
                    "abort_and_restore_queue" => {
                        if is_stop {
                            omp.reply(cmd, json!({ "steering": [], "followUp": [] }));
                        }
                        if cause == "stop with compact reply" {
                            omp.send(json!({ "type": "command_output", "text": "Output after Stop" }));
                            omp.send(json!({ "type": "response", "id": *id.borrow(), "command": "compact", "success": true }));
                        }
                    }
                    "prompt" => {
                        omp.reply_empty(cmd);
                        // The retired process's unscoped frames arrive during the new turn.
                        let retired = others.borrow()[0].clone();
                        retired.send(json!({ "type": "response", "id": *id.borrow(), "command": "compact", "success": true }));
                        retired.send(json!({ "type": "manual_compaction_end", "aborted": false }));
                        retired.send(json!({ "type": "command_output", "text": "Output from retired compaction" }));
                        omp.send(json!({ "type": "command_output", "text": "Fresh turn output" }));
                        omp.finish(cmd, true);
                    }
                    _ => omp.reply(cmd, json!({})),
                });
                list.borrow_mut().push(fake.clone());
                fake.ready();
                fake
            });
            let adapter = OmpRpcAdapter::new(OmpRpcAdapterOptions {
                spawn_fn: Some(spawn),
                kill_process_tree_fn: Some(kill),
                inactivity_timeout_ms: Some(Some(35)),
                cancel_grace_ms: Some(20),
                ..options(&dir)
            });
            let (compact_events, next_events, controller) = (Events::default(), Events::default(), AbortController::new());
            let turn = send(
                &adapter,
                "conv-compact-stop",
                UserMessageInput {
                    abort_signal: Some(controller.signal()),
                    disable_runtime_timeout: is_stop,
                    on_engine_event: Some(compact_events.sink()),
                    ..typed("/compact")
                },
            );
            until("the compaction", || compact_id.borrow().is_some()).await;
            assert!(!adapter.steer_active_turn("conv-compact-stop", steer("during compact")).await.unwrap(), "{cause}");
            assert!(!processes.borrow()[0].received_types().contains(&"steer".into()));
            if is_stop {
                controller.abort();
            }
            let outcome = error(tokio::time::timeout(std::time::Duration::from_millis(750), turn).await.expect("the compaction ends"));
            if is_stop {
                assert!(outcome.is("AbortError") && outcome.message().to_lowercase().contains("aborted"), "{cause}: {}", outcome.message());
            } else {
                assert!(outcome.message().contains("inactive"), "{cause}: {}", outcome.message());
            }
            assert!(processes.borrow()[0].received_types().contains(&"abort_and_restore_queue".into()), "{cause}");
            let expected: &[&str] = if cause == "silent inactivity" { &[] } else { &["started", "failed"] };
            assert_eq!(compact_events.statuses("context_compaction"), expected, "{cause}");
            if let [started, failed] = &compact_events.all()[..] {
                assert_eq!(started["id"], failed["id"]);
            }

            let next = adapter
                .send_user_message("conv-compact-stop", UserMessageInput { on_engine_event: Some(next_events.sink()), ..message("Continue") })
                .await
                .unwrap();
            assert_eq!((next.session_id.as_deref(), &*next.text), (Some("conv-compact-stop"), "Fresh turn output"), "{cause}");
            assert_eq!(spawned.count(), 2);
            assert!(spawned.get(0).killed());
            assert!(spawned.get(1).received().iter().any(|cmd| cmd["type"] == "switch_session" && cmd["sessionPath"] == session_file.as_str()), "{cause}");
            assert_eq!(next_events.all().len(), 1, "{cause}");
            assert_eq!(next_events.of("assistant_text")[0]["text"], "Fresh turn output");
            assert_eq!(compact_events.all().len(), expected.len());
            adapter.destroy().await.unwrap();
        });
    }
}

#[test]
fn supports_the_three_queues_steer_follow_up_and_aside() {
    run(async {
        let dir = TempDir::new();
        let prompt: Rc<RefCell<Option<Value>>> = Rc::default();
        let current = prompt.clone();
        let (adapter, spawned) = scripted(options(&dir), move |cmd, omp| match kind(cmd) {
            "prompt" => {
                *current.borrow_mut() = Some(cmd.clone());
                omp.reply_empty(cmd);
                omp.send(json!({ "type": "agent_start" }));
                true
            }
            "steer" => {
                omp.reply_empty(cmd);
                omp.send(json!({ "type": "queue_update", "steering": [cmd["message"]], "followUp": [] }));
                true
            }
            "follow_up" => {
                omp.reply_empty(cmd);
                omp.send(json!({ "type": "queue_update", "steering": [], "followUp": [cmd["message"]] }));
                true
            }
            "btw" => {
                let record = |answer: &str, status: &str| json!({ "id": "btw-1", "question": cmd["question"], "answer": answer, "status": status, "leafId": null, "createdAt": 1, "updatedAt": 1 });
                omp.send(json!({ "type": "btw_record", "record": record("", "running") }));
                omp.reply(cmd, json!({ "record": record("", "running") }));
                omp.send(json!({ "type": "btw_delta", "recordId": "btw-1", "delta": "Side answer." }));
                omp.send(json!({ "type": "btw_record", "record": record("Side answer.", "complete") }));
                let (omp, prompt) = (omp.clone(), current.borrow().clone().unwrap());
                tb_js::spawn(async move {
                    sleep(10).await;
                    omp.answer("Steered done.");
                    omp.finish(&prompt, true);
                    omp.send(json!({ "type": "session_settled" }));
                });
                true
            }
            _ => false,
        });
        let turn = send(&adapter, "conv-q", message("Start work"));
        until("the prompt", || prompt.borrow().is_some()).await;
        adapter.steer_session("conv-q", "Change focus").await.unwrap();
        adapter.follow_up_session("conv-q", "Also add tests").await.unwrap();
        let aside = adapter.ask_aside("conv-q", "Why this lock?", OmpAsideOptions::default()).await.unwrap();
        assert_eq!(aside["answer"], "Side answer.");
        assert_eq!(turn.await.unwrap().text, "Steered done.");
        let received = spawned.last().received();
        for (kind, key, value) in [("steer", "message", "Change focus"), ("follow_up", "message", "Also add tests"), ("btw", "question", "Why this lock?")] {
            assert!(received.iter().any(|cmd| cmd["type"] == kind && cmd[key] == value), "{kind}");
        }
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn settles_a_cancelled_side_question_locally_while_native_work_drains() {
    for (late, dispose) in [(true, false), (false, false), (true, true)] {
        run(async {
            let dir = TempDir::new();
            let record = json!({ "id": "side-fixture", "question": "Review the context", "answer": "", "status": "running", "createdAt": 1, "updatedAt": 1 });
            let asked: Rc<RefCell<Option<(Value, FakeOmp)>>> = Rc::default();
            let cancellations: Rc<RefCell<Vec<Value>>> = Rc::default();
            let (question, cancelled, running) = (asked.clone(), cancellations.clone(), record.clone());
            let (adapter, _) = scripted(options(&dir), move |cmd, omp| match kind(cmd) {
                "prompt" => {
                    omp.reply_empty(cmd);
                    omp.finish(cmd, true);
                    true
                }
                "btw" => {
                    *question.borrow_mut() = Some((cmd.clone(), omp.clone()));
                    if !late {
                        omp.reply(cmd, json!({ "record": running }));
                    }
                    true
                }
                "btw_cancel" => {
                    cancelled.borrow_mut().push(cmd["recordId"].clone());
                    omp.reply(cmd, json!({ "cancelled": true }));
                    true
                }
                _ => false,
            });
            let abort = AbortController::new();
            adapter.send_user_message("aside-cancel", message("Open context")).await.unwrap();
            assert!(!adapter.has_pending_native_work());
            let session = if dispose {
                Some(adapter.open_side_session(OpenSideInput { source_session_id: "aside-cancel".into(), ..Default::default() }).await.unwrap())
            } else {
                None
            };
            let side: Promise<()> = match &session {
                Some(session) => {
                    let session = session.clone();
                    let input = SideMessage {
                        text: "Review the context".into(),
                        attachments: Vec::new(),
                        app_platform_tools: None,
                        turn_instructions: None,
                        on_engine_event: event_sink(|_| {}),
                        abort_signal: AbortController::new().signal(),
                    };
                    Promise::start(async move { session.send(input).await.map(drop) })
                }
                None => {
                    let (adapter, signal) = (adapter.clone(), abort.signal());
                    Promise::start(async move {
                        adapter.ask_aside("aside-cancel", "Review the context", OmpAsideOptions { signal: Some(signal), ..Default::default() }).await.map(drop)
                    })
                }
            };
            until("the question", || asked.borrow().is_some()).await;
            let blocked = async || adapter.get_history_state("aside-cancel", HistoryStateInput::default()).await.unwrap().blocked;
            assert!(adapter.has_pending_native_work());
            assert_eq!(blocked().await, Some(HistoryBlocked::Busy));
            match &session {
                Some(session) => session.dispose().await.unwrap(),
                None => abort.abort(),
            }
            assert!(error(side.await).is("AbortError"));
            assert!(adapter.has_pending_native_work());
            let (cmd, omp) = asked.borrow().clone().unwrap();
            if late {
                assert!(cancellations.borrow().is_empty());
                omp.reply(&cmd, json!({ "record": record }));
            }
            until("the cancellation", || *cancellations.borrow() == ["side-fixture"]).await;
            assert!(adapter.has_pending_native_work());
            assert_eq!(blocked().await, Some(HistoryBlocked::Busy));
            omp.send(json!({ "type": "btw_record", "record": with(record, json!({ "status": "cancelled" })) }));
            until("the end of the native work", || !adapter.has_pending_native_work()).await;
            assert_eq!(blocked().await, None);
            adapter.destroy().await.unwrap();
        });
    }
}

#[test]
fn maps_subagents_into_scoped_events_tasks_and_cancel_subagent() {
    run(async {
        let dir = TempDir::new();
        let prompt: Rc<RefCell<Option<Value>>> = Rc::default();
        let current = prompt.clone();
        let sub = |status: &str| json!({ "type": "subagent_lifecycle", "payload": { "id": "sub-1", "index": 0, "agent": "explore", "description": "Explore codebase", "status": status } });
        let (adapter, spawned) = scripted(options(&dir), move |cmd, omp| match kind(cmd) {
            "cancel_subagent" => {
                omp.reply(cmd, json!({ "cancelled": true }));
                omp.send(sub("aborted"));
                true
            }
            "prompt" => {
                omp.reply_empty(cmd);
                omp.send(json!({ "type": "agent_start" }));
                omp.send(sub("started"));
                omp.send(json!({ "type": "subagent_progress", "payload": { "index": 0, "agent": "explore", "status": "running", "currentTool": "grep", "currentToolArgs": "src/" } }));
                *current.borrow_mut() = Some(cmd.clone());
                true
            }
            _ => false,
        });
        let events = Events::default();
        let turn = send(&adapter, "conv-sub", UserMessageInput { on_engine_event: Some(events.sink()), ..message("Run subagent") });
        until("the sub-agent", || !events.of("scoped").is_empty()).await;
        let tasks = adapter.list_tasks("conv-sub").await.unwrap().tasks;
        assert_eq!((&*tasks[0].kind, &*tasks[0].label, tasks[0].status), ("subagent", "Explore codebase", TaskStatus::Running));
        let stopped = adapter.stop_task("conv-sub", &tasks[0].id, None).await.unwrap();
        assert_eq!(stopped.outcome, ControlOutcome::Accepted);
        let omp = spawned.last();
        assert!(omp.received().iter().any(|cmd| cmd["type"] == "cancel_subagent" && cmd["subagentId"] == "sub-1"));
        omp.send(sub("completed"));
        omp.answer("Subagent finished.");
        omp.finish(prompt.borrow().as_ref().unwrap(), true);
        turn.await.unwrap();
        assert!(events.of("scoped").iter().any(|event| event["scope"]["kind"] == "subagent"));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn reports_an_unsupported_protocol_version_and_prompt_result_errors() {
    run(async {
        let dir = TempDir::new();
        let (spawn, kill, _) = spawner(|_| {
            let fake = FakeOmp::new(|_, _| {});
            fake.send(json!({ "type": "ready", "protocolVersion": 99, "supportedProtocolVersions": [99], "maxFrameBytes": 1048576 }));
            fake
        });
        let adapter = OmpRpcAdapter::new(OmpRpcAdapterOptions { spawn_fn: Some(spawn), kill_process_tree_fn: Some(kill), ..options(&dir) });
        assert!(error(adapter.send_user_message("conv-v99", message("hi")).await).is(OMP_PROTOCOL_VERSION_ERROR));
        adapter.destroy().await.unwrap();

        let (adapter, _) = scripted(options(&dir), |cmd, omp| {
            if kind(cmd) != "prompt" {
                return false;
            }
            omp.reply_empty(cmd);
            omp.send(json!({ "type": "prompt_result", "id": cmd["id"], "agentInvoked": true, "status": "error", "error": { "message": "Session cost cap exceeded", "code": "cost_cap", "retryable": false }, "sessionSettled": true }));
            omp.send(json!({ "type": "session_settled" }));
            true
        });
        let failed = error(adapter.send_user_message("conv-err", message("hi")).await);
        assert!(failed.message().contains("cost cap") && failed.has_code("cost_cap"));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn a_malformed_chunk_rejects_pending_commands_at_once_instead_of_an_expected_exit() {
    run(async {
        let dir = TempDir::new();
        let (adapter, _) = scripted(options(&dir), |cmd, omp| {
            if kind(cmd) != "prompt" {
                return false;
            }
            omp.send(json!({ "type": "rpc_chunk", "chunkId": "bad-chunk", "index": 1, "count": 2, "byteLength": 10, "data": "YWJj" }));
            true
        });
        let failed = error(adapter.send_user_message("conv-frame", message("boom")).await);
        assert!(failed.is(tb_engine_omp::omp_rpc_protocol::OMP_FRAME_ERROR), "{failed:?}");
        adapter.destroy().await.unwrap();
    });
}
