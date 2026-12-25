//! Child sessions: their events, task list, stopping, and what the parent
//! says about them after its turn.
use tb_engine_kit::task_input::bind_task_event_sink;

use super::*;
use crate::testing::{expect, run, sleep, until};

fn child_text(session_id: &str, title: Option<&str>) -> Value {
    let child = tb_js::obj! { "id": "ses_det_1", "parentID": session_id, "depth": 1, "title" ?: title };
    json!({ "sessionId": session_id, "update": {
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": "started" },
        "_meta": { "opencode/child-session": child },
    } })
}

async fn status(adapter: &OpenCodeAcpAdapter, session_id: &str) -> &'static str {
    tasks(adapter, session_id).await[0].status.as_str()
}

fn accepted() -> Value {
    json!({ "outcome": "accepted" })
}

#[test]
fn ends_each_subagent_when_opencode_says_that_it_has_ended() {
    run(async {
        let bot = Bot::new("child-status");
        let child_env = bot.env(&[("MOCK_CHILD_UPDATES", "1")]);
        let adapter = bot.with(OpenCodeAcpAdapterOptions { child_env, wake_quiet_ms: Some(40), ..bot.options() });
        let events = Events::default();
        let id = seed(&adapter, events.message("[TWO_CHILDREN]")).await;
        let status = async || {
            let mut found: Vec<_> = tasks(&adapter, &id).await.iter().map(|task| format!("{}: {} {}", task.label, task.mode, task.status.as_str())).collect();
            found.sort();
            found
        };
        assert_eq!(status().await, ["Audit A: background running", "Audit B: background running"]);
        // The parent speaks of the first one while the second still works.
        until("the parent's word", || !events.of("task_notification").is_empty()).await;
        expect(events.of("task_notification"), json!([{ "text": "Audit A is done." }]));
        assert_eq!(status().await, ["Audit A: background done", "Audit B: background running"]);
        assert!(adapter.has_pending_native_work());
        // Without a tool call and without a word of the parent.
        until("the second one's end", || !adapter.has_pending_native_work()).await;
        assert_eq!(status().await, ["Audit A: background done", "Audit B: background error"]);
        let scoped = events.of("scoped");
        let scopes = scoped.iter().filter(|event| event.pointer("/event/type") == Some(&json!("scope_status"))).map(|event| {
            let part = |path| event.pointer(path).and_then(Value::as_str).unwrap_or_default().to_owned();
            [part("/scope/label"), part("/scope/parentCallId"), part("/event/status")].join(" ")
        });
        assert_eq!(scopes.collect::<Vec<_>>(), ["Audit A tc_a running", "Audit B tc_b running", "Audit A tc_a done", "Audit B tc_b error"]);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn isolates_stopped_launches_from_a_reused_child() {
    run(async {
        for pending in [false, true] {
            let bot = Bot::new("stop-unlinked");
            let adapter = bot.adapter();
            let id = seed(&adapter, message("seed")).await;
            let worker = adapter.worker(&id).unwrap();
            let wake = |tool: &str, status: &str, raw_input: Option<Value>| {
                let raw_output = (status != "in_progress").then(|| json!({ "metadata": { "sessionID": "ses_det_1", "status": "running" } }));
                let update = tb_js::obj! { "toolCallId": tool, "name": "subagent", "status": status, "rawInput" ?: raw_input, "rawOutput" ?: raw_output };
                adapter.track_wake(&worker, "tool_call_update", &update);
            };
            if pending {
                wake("old", "in_progress", Some(json!({ "description": "same" })));
                wake("other", "in_progress", Some(json!({ "description": "same" })));
            }
            adapter.handle_update(&worker, &child_text(&id, Some("same")));
            let task = tasks(&adapter, &id).await[0].id.clone();
            assert_eq!(worker.subagent("ses_det_1").unwrap().state.borrow().parent_tool_call_id, None);
            let resume = || Some(json!({ "sessionID": "ses_det_1" }));
            assert_eq!(stop(&adapter, &id, &task).await, accepted());
            wake("old", "completed", None);
            assert_eq!(status(&adapter, &id).await, "stopped");
            wake("new", "in_progress", resume());
            wake("new", "completed", None);
            assert_eq!(status(&adapter, &id).await, "running");
            wake("old", "failed", None);
            assert_eq!(status(&adapter, &id).await, "running");
            wake("resume", "in_progress", resume());
            assert_eq!(stop(&adapter, &id, &task).await, accepted());
            wake("old", "completed", None);
            assert_eq!(status(&adapter, &id).await, "stopped");
            wake("resume", "completed", None);
            assert_eq!(status(&adapter, &id).await, "running");
            adapter.destroy().await.unwrap();
        }
    });
}

#[test]
fn retains_parallel_resumes_across_a_stop() {
    run(async {
        for route in ["wake", "turn", "legacy turn"] {
            let bot = Bot::new("parallel-resume");
            let adapter = bot.adapter();
            let id = seed(&adapter, message("seed")).await;
            let worker = adapter.worker(&id).unwrap();
            adapter.handle_update(&worker, &child_text(&id, None));
            let task = tasks(&adapter, &id).await[0].id.clone();
            let wake = |tool: &str, status: &str| {
                let update = if status == "in_progress" {
                    json!({ "toolCallId": tool, "name": "subagent", "status": status, "rawInput": { "sessionID": "ses_det_1" } })
                } else {
                    let raw_output = json!({ "metadata": { "sessionID": "ses_det_1", "status": "running" } });
                    json!({ "toolCallId": tool, "name": "subagent", "status": status, "rawOutput": raw_output })
                };
                adapter.track_wake(&worker, "tool_call_update", &update);
            };
            assert_eq!(stop(&adapter, &id, &task).await, accepted());
            wake("first", "in_progress");
            wake("first", "completed");
            if route == "legacy turn" {
                let update = json!({ "toolCallId": "resume", "name": "subagent", "status": "in_progress", "rawInput": { "task_id": "ses_det_1" } });
                adapter.track_wake(&worker, "tool_call_update", &update);
            } else {
                wake("resume", "in_progress");
            }
            if route == "wake" {
                wake("parallel", "in_progress");
            }
            assert_eq!(stop(&adapter, &id, &task).await, accepted());
            wake("unobserved", "completed");
            assert_eq!(status(&adapter, &id).await, "stopped", "{route}");
            if route == "wake" {
                wake("resume", "completed");
            } else {
                say(&adapter, &id, "[RESUME_RECEIPT]").await;
            }
            assert_eq!(status(&adapter, &id).await, "running", "{route}");
            assert_eq!(stop(&adapter, &id, &task).await, accepted());
            wake("resume", "completed");
            assert_eq!(status(&adapter, &id).await, "stopped", "{route}");
            adapter.destroy().await.unwrap();
        }
    });
}

#[test]
fn keeps_a_stopped_child_terminal_on_late_parent_notifications() {
    run(async {
        let bot = Bot::new("stop-late");
        let adapter = bot.with(OpenCodeAcpAdapterOptions { wake_quiet_ms: Some(100), ..bot.options() });
        let id = seed(&adapter, message("[SUBAGENT_DETACHED_ONLY]")).await;
        let task = tasks(&adapter, &id).await[0].id.clone();
        assert_eq!(stop(&adapter, &id, &task).await, accepted());
        let events = Events::default();
        ask(&adapter, &id, events.message("[LATE_DELEGATE]")).await;
        until("the late update", || events.of("task_notification").iter().any(|event| event.str_prop("text") == Some("late update delivered"))).await;
        expect(tasks(&adapter, &id).await, json!([{ "id": task, "status": "stopped" }]));
        assert!(!adapter.has_pending_native_work());
        say(&adapter, &id, "[REUSE_CHILD]").await;
        expect(tasks(&adapter, &id).await, json!([{ "id": task, "status": "running" }]));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn releases_unfinished_tools_and_settles_textless_wakes() {
    run(async {
        let bot = Bot::new("tool-wake");
        let adapter = bot.with(OpenCodeAcpAdapterOptions { wake_quiet_ms: Some(100), ..bot.options() });
        let events = Events::default();
        let id = seed(&adapter, events.message("[INCOMPLETE_TOOL]")).await;
        let worker = adapter.worker(&id).unwrap();
        assert!(worker.tools.borrow().is_empty());
        assert!(worker.finished_tools.borrow().contains("unfinished"));
        until("the wake", || events.of("task_notification").iter().any(|event| event.str_prop("text") == Some("Wake text"))).await;
        until("the end of the wake", || !adapter.has_pending_native_work()).await;
        say(&adapter, &id, "[EMPTY_WAKE]").await;
        until("the pending call", || worker.pending_subagent_tools.borrow().contains_key("pending-probe")).await;
        until("the end of the empty wake", || !adapter.has_pending_native_work()).await;
        assert_eq!(events.of("task_notification").len(), 1);
        adapter.destroy().await.unwrap();
    });
}

fn is_status(event: &Value, status: &str) -> bool {
    event.pointer("/event/type") == Some(&json!("scope_status")) && event.pointer("/event/status") == Some(&json!(status))
}

fn inner<'a>(events: &'a [Value], kind: &str, tool: &str) -> &'a Value {
    let found = events.iter().map(|event| event.get("event").unwrap());
    let mut found = found.filter(|event| event.str_prop("type") == Some(kind) && event.str_prop("toolUseId") == Some(tool));
    found.next().unwrap_or_else(|| panic!("no {kind} of {tool}"))
}

#[test]
fn streams_the_scoped_events_of_children_and_grandchildren() {
    run(async {
        let bot = Bot::new("subagents");
        let adapter = bot.with(OpenCodeAcpAdapterOptions { wake_quiet_ms: Some(60), ..bot.options() });
        let (first, second) = (Events::default(), Events::default());
        let id = seed(&adapter, first.message("[SUBAGENT_SCOPED_LIFECYCLE]")).await;

        // Foreground subagent arrived BEFORE parent tool_call_update carried sessionID,
        // recovered from tool 1 failure, emitted diff on tool 2, and sealed cleanly as done ONCE.
        let foreground = first.of_scope("Audit auth module");
        assert_eq!(foreground.iter().filter(|event| is_status(event, "running")).count(), 1);
        assert!(foreground.iter().any(|event| {
            event.get("event").is_some_and(|event| {
                event.str_prop("type") == Some("thinking") && event.bool_prop("delta") == Some(true) && event.str_prop("text") == Some("Checking auth.ts...")
            })
        }));
        // Pending child tool stub was deferred until in_progress carried real rawInput.
        assert_eq!(inner(&foreground, "tool_use", "ses_fg_1:c_tool_1").get("toolInput"), Some(&json!({ "command": "grep token" })));
        let failed = inner(&foreground, "tool_result", "ses_fg_1:c_tool_1");
        expect(failed, json!({ "isError": true, "exitCode": 1, "output": "no matches" }));
        // Tool 2 edit diff + text arrived AFTER tool 1 failure: a recoverable tool failure does NOT close the scope!
        let edited = inner(&foreground, "tool_result", "ses_fg_1:c_tool_2");
        assert_eq!(edited.pointer("/changes/0/path"), Some(&json!("auth.ts")));
        assert!(foreground.iter().any(|event| event.pointer("/event/text") == Some(&json!("Auth check passed after retry."))));
        let ended: Vec<_> =
            foreground.iter().filter(|event| event.pointer("/event/type") == Some(&json!("scope_status")) && !is_status(event, "running")).collect();
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].get("event"), Some(&json!({ "type": "scope_status", "status": "done" })));
        assert!(foreground.iter().all(|event| event.bool_prop("detached") != Some(true)));

        // Failing foreground task subagent sealed cleanly as error with prompt-derived label.
        let broken = first.of_scope("Inspect broken endpoint");
        assert!(broken.iter().any(|event| is_status(event, "running")));
        assert_eq!(broken.iter().filter(|event| is_status(event, "error")).count(), 1);

        // Start a second turn while Turn 1's background subagent is STILL running and emitting post-turn updates!
        until("the child's updates", || {
            first.of_scope("Index codebase").iter().any(|event| event.pointer("/event/text") == Some(&json!("Post-turn child progress chunk.")))
        })
        .await;
        ask(&adapter, &id, second.message("unrelated turn 2")).await;

        // Post-turn updates from ses_bg_1 must land on the first turn's receiver with detached: true,
        // MUST NOT leak into the second turn, and MUST NOT be duplicated as task_notification!
        let background = first.of_scope("Index codebase");
        let detached = |event: &&Value| event.bool_prop("detached") == Some(true);
        assert!(background.iter().filter(detached).any(|event| is_status(event, "running")));
        assert!(background.iter().filter(detached).any(|event| event.pointer("/event/toolName") == Some(&json!("grep"))));
        assert!(first.of("task_notification").is_empty());
        assert!(second.of("scoped").is_empty());

        // Nested grandchild scope links to parent background scope.
        let parent_scope = background[0].pointer("/scope/id").unwrap();
        let nested = &first.of_scope("Scan packages")[0];
        assert_eq!(nested.pointer("/scope/parentId"), Some(parent_scope));
        assert_eq!(nested.pointer("/rootScope/id"), Some(parent_scope));

        // The task list is valid and reflects running + finished + parentId.
        let list = tasks(&adapter, &id).await;
        assert_eq!(adapter.list_tasks(&id).await.unwrap().foreground_stop_scope.as_deref(), Some("foreground"));
        let labelled = |label: &str| list.iter().find(|task| task.label == label).unwrap();
        let (background_task, nested_task) = (labelled("Index codebase"), labelled("Scan packages"));
        expect(background_task, json!({ "kind": "subagent", "mode": "background", "status": "running", "canStop": true, "owner": "bound" }));
        assert_ne!(background_task.id, "ses_bg_1"); // opaque worker-scoped handle
        assert!(background_task.progress.as_ref().unwrap().contains("Post-turn child progress chunk"));
        expect(nested_task, json!({ "mode": "background", "status": "running", "canStop": true, "parentId": background_task.id }));
        expect(labelled("Audit auth module"), json!({ "mode": "foreground", "status": "done", "canStop": false }));
        expect(labelled("Inspect broken endpoint"), json!({ "mode": "foreground", "status": "error", "canStop": false }));
        assert!(adapter.has_pending_native_work());

        // Rejects unknown/raw/terminal IDs cleanly, then stops the task via session/cancel + session/close and cascades to grandchild!
        let rejected = |reason: &str| json!({ "outcome": "rejected", "reason": reason });
        assert_eq!(stop(&adapter, "unknown-session", &background_task.id).await, rejected("not_ready"));
        assert_eq!(stop(&adapter, &id, "ses_bg_1").await, rejected("stale"));
        assert_eq!(stop(&adapter, &id, &labelled("Audit auth module").id).await, rejected("stale"));
        assert_eq!(stop(&adapter, &id, &background_task.id).await, accepted());
        assert_eq!(stop(&adapter, &id, &background_task.id).await, rejected("stale"));

        // ACP wire received both session/cancel and session/close for ses_bg_1.
        let wire = tb_js::json::parse(&say(&adapter, &id, "[QUERY_CANCEL_LOG]").await).unwrap();
        for list in ["cancelled", "closed"] {
            assert!(wire.arr_prop(list).unwrap().contains(&json!("ses_bg_1")), "{list}");
        }
        // Both the task and its nested grandchild are now sealed as stopped (once each).
        let after = tasks(&adapter, &id).await;
        for stopped in [background_task, nested_task] {
            let task = after.iter().find(|task| task.id == stopped.id).unwrap();
            expect(task, json!({ "status": "stopped", "canStop": false }));
        }
        assert!(!adapter.has_pending_native_work());
        assert_eq!(first.of_scope("Index codebase").iter().filter(|event| is_status(event, "stopped")).count(), 1);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn seals_quiet_children_when_the_parent_wakes_but_keeps_one_mid_tool() {
    run(async {
        let bot = Bot::new("bg-pair");
        let adapter = bot.with(OpenCodeAcpAdapterOptions { wake_quiet_ms: Some(50), ..bot.options() });
        let events = Events::default();
        let id = seed(&adapter, events.message("[SUBAGENT_BG_PAIR_WAKE]")).await;
        until("the wake", || !events.of("task_notification").is_empty()).await;
        // Both audits finished before the parent woke and sent no idle frame; the wake text names neither.
        let list = tasks(&adapter, &id).await;
        let mut statuses: Vec<_> = list.iter().map(|task| (task.label.as_str(), task.status)).collect();
        statuses.sort_by_key(|(label, _)| *label);
        assert_eq!(statuses, [("Audit A", TaskStatus::Done), ("Audit B", TaskStatus::Done), ("Long build", TaskStatus::Running)]);
        // Only the subagent still inside a tool keeps native work pending; once it ends, the worker can drain.
        assert!(adapter.has_pending_native_work());
        let long_build = list.iter().find(|task| task.label == "Long build").unwrap();
        assert_eq!(stop(&adapter, &id, &long_build.id).await, accepted());
        assert!(!adapter.has_pending_native_work());
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn protects_running_children_from_reaping_and_seals_them_on_destroy() {
    run(async {
        let bot = Bot::new("bounds");
        let adapter = bot.with(OpenCodeAcpAdapterOptions { idle_worker_ttl_ms: Some(30), idle_sweep_interval_ms: Some(20), ..bot.options() });
        let events = Events::default();
        let id = seed(&adapter, events.message("[SUBAGENT_DETACHED_ONLY]")).await;
        sleep(120).await;
        assert!(adapter.has_pending_native_work());
        let list = tasks(&adapter, &id).await;
        expect(&list, json!([{ "label": "Long runner", "status": "running", "canStop": true }]));
        adapter.destroy().await.unwrap();
        let stopped = events.of_scope("Long runner").into_iter().filter(|event| is_status(event, "stopped")).count();
        assert_eq!(stopped, 1);

        // An idle worker is closed; the next message starts another one.
        let adapter = bot.with(OpenCodeAcpAdapterOptions { idle_worker_ttl_ms: Some(30), idle_sweep_interval_ms: Some(20), ..bot.options() });
        let id = seed(&adapter, message("short")).await;
        until("the reaper", || adapter.worker(&id).is_none()).await;
        assert!(say(&adapter, &id, "[ECHO_META]").await.contains("resumed=1"));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn lists_the_commands_that_go_on_in_the_background_and_ends_them() {
    run(async {
        let bot = Bot::new("shells");
        let adapter = bot.with(OpenCodeAcpAdapterOptions { wake_quiet_ms: Some(40), ..bot.options() });
        let sink = bind_task_event_sink(Events::default().sink(), Some("msg_1"));
        let input = |text: &str| UserMessageInput { on_engine_event: Some(sink.clone()), ..message(text) };
        let id = seed(&adapter, input("[SHELL 60000]")).await;
        let shells = async || tasks(&adapter, &id).await.into_iter().filter(|task| task.kind == "shell").collect::<Vec<_>>();
        let statuses = async || shells().await.iter().map(|task| task.status).collect::<Vec<_>>();
        let first = shells().await.remove(0);
        expect(&first, json!({ "label": "wait 60000", "mode": "background", "status": "running", "canStop": true, "owner": "bound" }));
        assert!(adapter.has_pending_native_work());
        let stop_for = async |task: &str, input: &str| json!(adapter.stop_task(&id, task, Some(input)).await.unwrap());
        let stale = json!({ "outcome": "rejected", "reason": "stale" });
        assert_eq!(stop_for(&first.id, "msg_2").await, stale);
        ask(&adapter, &id, input("[SHELL 60000][CHILD]")).await;
        assert_eq!(statuses().await, [TaskStatus::Running, TaskStatus::Running]);
        assert_eq!(stop_for(&first.id, "msg_1").await, accepted());
        assert_eq!(statuses().await, [TaskStatus::Stopped, TaskStatus::Running]);
        assert_eq!(stop(&adapter, &id, &first.id).await, stale);
        assert_eq!(stop(&adapter, &id, &shells().await[1].id).await, accepted());
        ask(&adapter, &id, input("[SHELL 300]")).await;
        while statuses().await != [TaskStatus::Stopped, TaskStatus::Stopped, TaskStatus::Done] {
            sleep(20).await;
        }
        assert!(!adapter.has_pending_native_work());
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn ends_the_process_of_a_session_that_nobody_returns_to_through_it() {
    run(async {
        let bot = Bot::new("release");
        let configure = |mode: &str| bot.dir.write("config.json", format!(r#"{{"engine":"opencode","approvalMode":"{mode}"}}"#));
        let config_path = Some(configure("normal"));
        let adapter = bot.with(OpenCodeAcpAdapterOptions { config_path, idle_sweep_interval_ms: Some(20), ..bot.options() });
        let worker = |id: &str| adapter.worker(id).unwrap();
        let first = worker(&seed(&adapter, message("hello")).await);
        adapter.release_session(&first.session().unwrap());
        until("the end of the first", || first.exited.get()).await;

        // Work goes on; the third session needs another process anyway.
        let busy = seed(&adapter, message("[SUBAGENT_DETACHED_ONLY]")).await;
        let kept = seed(&adapter, message("hello")).await;
        let (second, third) = (worker(&busy), worker(&kept));
        adapter.release_session(&busy);
        configure("bypass");
        until("the end of the third", || third.exited.get()).await;
        assert!(!second.exited.get());
        let task = tasks(&adapter, &busy).await.remove(0);
        assert_eq!(stop(&adapter, &busy, &task.id).await, accepted());
        until("the end of the second", || second.exited.get()).await;

        assert!(say(&adapter, &kept, "hello").await.contains("echo:hello"));
        adapter.release_session("ses_unknown");
        sleep(80).await;
        assert!(!worker(&kept).exited.get());
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn bounds_the_history_of_children() {
    run(async {
        let bot = Bot::new("prune");
        let adapter = bot.adapter();
        let id = seed(&adapter, message("[SUBAGENT_PRUNE_STORM]")).await;
        let list = tasks(&adapter, &id).await;
        assert_eq!(list.len(), 128);
        let mut live: Vec<_> = list.iter().filter(|task| task.status == TaskStatus::Running).map(|task| task.label.as_str()).collect();
        live.sort_unstable();
        assert_eq!(live, ["Live runner 1", "Live runner 2"]);
        // The oldest closed tasks were pruned while the newest remain.
        assert!(list.iter().any(|task| task.label == "Batch task 134"));
        assert!(!list.iter().any(|task| task.label == "Batch task 1"));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn ties_a_task_to_the_message_that_started_it() {
    run(async {
        let bot = Bot::new("owner");
        let adapter = bot.adapter();
        let events = Events::default();
        let sink = bind_task_event_sink(events.sink(), Some("msg_owner_1"));
        let input = UserMessageInput { on_engine_event: Some(sink), ..message("[SUBAGENT_DETACHED_ONLY]") };
        let id = seed(&adapter, input).await;
        let task = tasks(&adapter, &id).await[0].clone();
        assert_eq!(tb_engine_kit::task_input::engine_task_input(&task).as_deref(), Some("msg_owner_1"));
        let other = adapter.stop_task(&id, &task.id, Some("msg_other")).await.unwrap();
        assert_eq!(json!(other), json!({ "outcome": "rejected", "reason": "stale" }));
        let own = adapter.stop_task(&id, &task.id, Some("msg_owner_1")).await.unwrap();
        assert_eq!(json!(own), accepted());
        expect(tasks(&adapter, &id).await, json!([{ "id": task.id, "status": "stopped", "canStop": false }]));
        adapter.destroy().await.unwrap();
    });
}
