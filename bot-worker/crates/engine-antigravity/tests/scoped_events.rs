//! The parts of `tests/antigravity-tasks.test.ts` that follow a live worker,
//! and the parser part of `tests/antigravity-swarm.test.ts`.
mod common;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use common::{TempDir, run};
use tb_engine_antigravity::antigravity_scoped_events::*;
use tb_engine_antigravity::antigravity_swarm::*;
use tb_engine_antigravity::antigravity_tasks::{WorkflowChildValidation, validate_workflow_child};
use tb_engine_api::{EngineStreamEvent, EventSink, ScopedEvent, TaskStatus, event_sink};
use tb_js::{Value, json, time};

struct Fixture {
    brain: TempDir,
    clock: Rc<Cell<f64>>,
    events: Rc<RefCell<Vec<EngineStreamEvent>>>,
}

const PARENT: &str = "parent-01";

impl Fixture {
    fn new() -> Self {
        Self { brain: TempDir::new("scoped"), clock: Rc::new(Cell::new(time::now_ms() as f64)), events: Rc::default() }
    }
    fn monitor(&self) -> AntigravityScopedMonitor {
        let clock = self.clock.clone();
        AntigravityScopedMonitor::new(ScopedMonitorOptions {
            brain_dir: self.brain.text(),
            get_session_id: Rc::new(|| Some(PARENT.to_owned())),
            is_worker_live: Rc::new(|| true),
            poll_interval_ms: Some(1_000_000),
            now: Rc::new(move || clock.get()),
        })
    }
    fn emit(&self) -> EventSink {
        let events = self.events.clone();
        event_sink(move |event| events.borrow_mut().push(event))
    }
    fn system(&self, name: &str, content: &str) {
        self.brain.write(&format!("{PARENT}/.system_generated/{name}"), content);
    }
    fn subagent(&self, id: &str, role: &str) {
        let meta = json!({ "conversationId": id, "subagentDescriptor": { "typeName": "research", "role": role }, "state": "SUBAGENT_STATE_ALIVE" });
        self.system(&format!("subagents/{id}.json"), &meta.to_string());
    }
    fn transcript(&self, id: &str, steps: &[Value]) {
        let text: String = steps.iter().map(|step| format!("{step}\n")).collect();
        self.brain.write(&format!("{id}/.system_generated/logs/transcript.jsonl"), text);
    }
    fn append(&self, id: &str, steps: &[Value]) {
        let path = format!("{id}/.system_generated/logs/transcript.jsonl");
        let known = std::fs::read_to_string(self.brain.path(&path)).unwrap_or_default();
        let text: String = steps.iter().map(|step| format!("{step}\n")).collect();
        self.brain.write(&path, known + &text);
    }
    /// A finished child whose folder and transcript are from another time.
    fn backdated(&self, id: &str, at: f64, marker: &str) {
        let created = |ms: f64| time::iso((at + ms) as i64);
        self.transcript(
            id,
            &[
                json!({ "step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": created(0.0), "content": format!("<USER_REQUEST>{marker}</USER_REQUEST>") }),
                json!({ "step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": created(500.0), "content": marker }),
            ],
        );
        for name in [format!("{id}/.system_generated/logs/transcript.jsonl"), id.to_owned()] {
            let when = SystemTime::UNIX_EPOCH + Duration::from_millis(at as u64);
            std::fs::File::open(self.brain.path(&name)).unwrap().set_modified(when).unwrap();
        }
    }
    fn launch(&self, monitor: &AntigravityScopedMonitor, id: Option<&str>, role: &str, call: &str) {
        monitor.track_subagent_launch(SubagentLaunch {
            conversation_id: id.map(str::to_owned),
            role: Some(role.to_owned()),
            type_name: Some("research".to_owned()),
            parent_call_id: Some(call.to_owned()),
            emit: self.emit(),
        });
    }
    /// `label: what happened`
    fn seen(&self) -> Vec<String> {
        let events = self.events.borrow();
        let scoped = events.iter().filter_map(|event| if let EngineStreamEvent::Scoped(scoped) = event { Some(scoped) } else { None });
        scoped
            .map(|scoped| {
                assert!(scoped.detached && scoped.task_id.as_ref() == Some(&scoped.scope.id));
                let what = match &scoped.event {
                    ScopedEvent::ScopeStatus { status, .. } => status.clone(),
                    ScopedEvent::Thinking(text) => format!("thinks {}", text.text),
                    ScopedEvent::AssistantText(text) => format!("says {}", text.text),
                    ScopedEvent::ToolUse(tool) => format!("uses {} {}", tool.tool_name, tool.tool_input.clone().unwrap_or_default()),
                    ScopedEvent::ToolResult(tool) => {
                        let error = if tool.is_error == Some(true) { "!" } else { "" };
                        format!("gets{error} {}", tool.output.clone().unwrap_or_default())
                    }
                    other => format!("{other:?}"),
                };
                format!("{}: {what}", scoped.scope.label.clone().unwrap())
            })
            .collect()
    }
    fn count(&self, what: &str) -> usize {
        self.seen().iter().filter(|entry| entry.contains(what)).count()
    }
}

fn planner(step: usize, more: Value) -> Value {
    let mut value = json!({ "step_index": step, "type": "PLANNER_RESPONSE", "status": "DONE" });
    value.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    value
}

fn generic(step: usize, status: &str, content: &str) -> Value {
    json!({ "step_index": step, "type": "GENERIC", "status": status, "content": content })
}

#[test]
fn streams_subagents_and_workflow_children_and_seals_them_on_close() {
    run(async {
        let fixture = Fixture::new();
        // An earlier subagent must not be shown.
        fixture.subagent("old-sub-0001", "Historical Scout");
        let monitor = fixture.monitor();
        let _ = monitor.prepare_baseline().await;
        fixture.subagent("live-sub-a", "Product Lead");
        fixture.subagent("live-sub-b", "Visual Designer");
        fixture.transcript(
            "live-sub-a",
            &[
                planner(
                    1,
                    json!({
                        "thinking": "Checking header Bearer synthetic-live-secret before reading.",
                        "tool_calls": [{ "name": "read_file", "args": { "Path": "/home/example/spec.md", "token": "synthetic-tool-secret" } }],
                    }),
                ),
                generic(2, "DONE", "Created At: 2026-12-10T14:00:02Z\nRead 42 lines."),
            ],
        );
        fixture.system("tasks/task-5.log", "- [phase] Audit\n- [agent:self] Lane X: running (wf-lane-x)\n");
        fixture.launch(&monitor, Some("live-sub-a"), "Product Lead", "call_a");
        // This one is found through its file.
        fixture.launch(&monitor, None, "Visual Designer", "call_b");
        fixture.launch(&monitor, None, "Visual Designer", "call_b");
        monitor.track_workflow_launch(Some("task-5"), Some("call_wf"), fixture.emit());
        monitor.poll_now().await;
        let seen = fixture.seen();
        assert_eq!(
            seen,
            [
                "research: Product Lead: running".to_owned(),
                "research: Visual Designer: running".to_owned(),
                "self: Lane X · Audit: running".to_owned(),
                seen[3].clone(),
                r#"research: Product Lead: uses read_file {"Path":"/home/example/spec.md","token":"[redacted]"}"#.to_owned(),
                "research: Product Lead: gets Read 42 lines.".to_owned(),
            ]
        );
        assert!(seen[3].starts_with("research: Product Lead: thinks Checking header") && !seen[3].contains("synthetic-live-secret"));

        let message = json!({ "id": "done-a", "sender": "live-sub-a", "timestamp": "2026-12-10T14:00:05Z", "content": "Spec ready" });
        fixture.system("messages/done-a.json", &message.to_string());
        monitor.poll_now().await;
        assert!(monitor.has_active_scopes());
        monitor.close(TaskStatus::Stopped).await;
        assert_eq!(
            fixture.seen()[6..],
            ["research: Product Lead: says Spec ready", "research: Product Lead: done", "research: Visual Designer: stopped", "self: Lane X · Audit: stopped",]
        );
        assert!(!monitor.has_active_scopes());
    });
}

#[test]
fn stays_live_across_tool_errors_and_interim_messages() {
    run(async {
        let fixture = Fixture::new();
        let monitor = fixture.monitor();
        let _ = monitor.prepare_baseline().await;
        fixture.subagent("sub-1", "Debugger");
        let read = |step, path: &str| planner(step, json!({ "tool_calls": [{ "name": "read_file", "args": { "Path": path } }] }));
        let first = [
            read(1, "/missing.json"),
            generic(2, "ERROR", "ENOENT: no such file\nTask logs are available at: file:///home/example/.system_generated/tasks/task-2.log"),
        ];
        fixture.transcript("sub-1", &first);
        fixture.launch(&monitor, Some("sub-1"), "Debugger", "call_1");
        monitor.poll_now().await;
        assert!(monitor.has_active_scopes());
        assert_eq!(fixture.seen().last().unwrap(), "research: Debugger: gets! ENOENT: no such file");

        let message = json!({ "sender": "sub-1", "timestamp": "2026-12-10T15:00:03Z", "content": "Found missing file, checking fallback path..." });
        fixture.system("messages/interim.json", &message.to_string());
        let recipient = "0f8fad5b-d9cb-469f-a165-70867728950e";
        fixture.append(
            "sub-1",
            &[
                planner(3, json!({ "tool_calls": [{ "name": "send_message", "args": { "Message": "interim", "Recipient": recipient } }] })),
                generic(4, "DONE", &format!("Message sent to {recipient}")),
                read(5, "/fallback.json"),
            ],
        );
        monitor.poll_now().await;
        assert!(monitor.has_active_scopes());
        assert_eq!(
            fixture.seen()[3..],
            [
                r#"research: Debugger: uses send_message {"Message":"interim"}"#,
                "research: Debugger: gets Message sent.",
                r#"research: Debugger: uses read_file {"Path":"/fallback.json"}"#,
            ]
        );
        fixture.append("sub-1", &[generic(6, "DONE", "{\"ok\":true}"), planner(7, json!({ "content": "Recovered and verified fallback config." }))]);
        monitor.poll_now().await;
        assert!(!monitor.has_active_scopes());
        assert_eq!(
            fixture.seen()[6..],
            [r#"research: Debugger: gets {"ok":true}"#, "research: Debugger: says Recovered and verified fallback config.", "research: Debugger: done",]
        );
    });
}

#[test]
fn finished_scopes_make_room_for_the_next_ones() {
    run(async {
        let fixture = Fixture::new();
        let monitor = fixture.monitor();
        let _ = monitor.prepare_baseline().await;
        for index in 1..=35 {
            let id = format!("seq-child-{index:02}");
            fixture.subagent(&id, &format!("Scout {index}"));
            fixture.transcript(&id, &[planner(1, json!({ "content": format!("Done {index}") }))]);
            fixture.launch(&monitor, Some(&id), &format!("Scout {index}"), &format!("call_{index}"));
            monitor.poll_now().await;
        }
        let done: Vec<_> = fixture.seen().into_iter().filter(|entry| entry.ends_with(": done")).collect();
        assert_eq!((done.len(), done[34].as_str()), (35, "research: Scout 35: done"));
        assert!(!monitor.has_active_scopes());
    });
}

#[test]
fn a_long_run_is_streamed_once_and_its_growth_is_activity() {
    run(async {
        let fixture = Fixture::new();
        fixture.system("logs/transcript.jsonl", "");
        let monitor = fixture.monitor();
        let _ = monitor.prepare_baseline().await;
        let calls = |from: usize, count: usize| -> Vec<Value> {
            let call = |step: usize| planner(step, json!({ "tool_calls": [{ "name": "view_file", "args": { "Path": format!("/tmp/f{step}") } }] }));
            (0..count).flat_map(|index| [call(from + index * 2), generic(from + index * 2 + 1, "DONE", "ok")]).collect()
        };
        fixture.append("long-1", &calls(0, 300));
        fixture.launch(&monitor, Some("long-1"), "Researcher", "call_long");
        monitor.poll_now().await;
        fixture.append("long-1", &calls(600, 5));
        monitor.poll_now().await;
        monitor.poll_now().await;
        assert_eq!((fixture.count(": uses "), fixture.count(": gets ")), (305, 305));
        let paths: HashSet<_> = fixture.seen().into_iter().filter(|entry| entry.contains(": uses ")).collect();
        assert_eq!(paths.len(), 305);

        // Steps that emit nothing still count as activity, so a busy child is not closed as idle.
        let twenty_minutes = || fixture.clock.set(fixture.clock.get() + 20.0 * 60_000.0);
        twenty_minutes();
        fixture.append("long-1", &[json!({ "step_index": 610, "type": "USER_INPUT", "status": "DONE", "content": "<USER_REQUEST>continue</USER_REQUEST>" })]);
        monitor.poll_now().await;
        twenty_minutes();
        monitor.poll_now().await;
        assert!(monitor.has_active_scopes());
        twenty_minutes();
        monitor.poll_now().await;
        assert_eq!(fixture.seen().last().unwrap(), "research: Researcher: unknown");
    });
}

#[test]
fn a_launch_with_another_role_claims_only_one_subagent() {
    run(async {
        let fixture = Fixture::new();
        fixture.system("subagents/none.txt", "");
        let monitor = fixture.monitor();
        let _ = monitor.prepare_baseline().await;
        fixture.launch(&monitor, None, "Alpha", "call_alpha");
        fixture.subagent("fb-child-1", "Beta");
        fixture.subagent("fb-child-2", "Gamma");
        monitor.poll_now().await;
        assert_eq!(fixture.count(": running"), 1);
    });
}

#[test]
fn shows_only_children_of_the_workflow() {
    run(async {
        let fixture = Fixture::new();
        let now = time::now_ms() as f64;
        fixture.backdated("late-child-a", now - 10_000.0, "LATE_CALL_CHILD");
        fixture.backdated("late-victim-old", now - 600_000.0, "VICTIM_SECRET");
        fixture.backdated(PARENT, now, "PARENT_PRIVATE");
        let log = format!(
            "- [phase] Build\n- [agent:self] Lane A: running (late-child-a)\n- [agent:self] Forged: running (late-victim-old)\n\
             - [agent:self] Self: running ({PARENT})\n- [agent:self] Up: running (../late-victim-old)\n"
        );
        fixture.system("tasks/task-4.log", &log);
        let monitor = fixture.monitor();
        let _ = monitor.prepare_baseline().await;
        // Completion with a task id but no earlier in_progress launch record (e.g. pruned after 30 s).
        monitor.track_workflow_launch(Some("task-4"), Some("wf_late_call"), fixture.emit());
        monitor.poll_now().await;
        monitor.close(TaskStatus::Stopped).await;
        assert_eq!(fixture.seen(), ["self: Lane A · Build: running", "self: Lane A · Build: says LATE_CALL_CHILD", "self: Lane A · Build: stopped"]);
    });
}

#[test]
fn a_workflow_ends_after_long_progress_of_its_children() {
    run(async {
        let fixture = Fixture::new();
        fixture.system("logs/transcript.jsonl", "");
        let monitor = fixture.monitor();
        let _ = monitor.prepare_baseline().await;
        monitor.track_workflow_launch(None, Some("wf_slow"), fixture.emit());
        fixture.system("tasks/task-3.log", "a shell command\n");
        fixture.system("tasks/task-4.log", "- [phase] Audit\n- [agent:self] Lane A: running (child-slow)\n");
        fixture.backdated("child-slow", fixture.clock.get(), "First progress");
        monitor.poll_now().await;
        assert_eq!(fixture.seen()[0], "self: Lane A · Audit: running");
        for step in [2, 3] {
            fixture.clock.set(fixture.clock.get() + 20.0 * 60_000.0);
            fixture.append("child-slow", &[planner(step, json!({ "thinking": format!("Progress {step}") }))]);
            monitor.poll_now().await;
        }
        assert!(monitor.has_active_scopes());
        fixture.system("tasks/task-4.log", "- [phase] Audit\n- [agent:self] Lane A: done (child-slow): \"Audit complete.\"\n");
        monitor.poll_now().await;
        let seen = fixture.seen();
        assert_eq!(seen[seen.len() - 2..], ["self: Lane A · Audit: says Audit complete.", "self: Lane A · Audit: done"]);
    });
}

#[test]
fn polls_on_its_own_until_nothing_is_left() {
    run(async {
        let fixture = Fixture::new();
        fixture.subagent("own-1", "Runner");
        let clock = fixture.clock.clone();
        let monitor = AntigravityScopedMonitor::new(ScopedMonitorOptions {
            brain_dir: fixture.brain.text(),
            get_session_id: Rc::new(|| Some(PARENT.to_owned())),
            is_worker_live: Rc::new(|| true),
            poll_interval_ms: Some(20),
            now: Rc::new(move || clock.get()),
        });
        fixture.launch(&monitor, Some("own-1"), "Runner", "call_1");
        time::sleep(200).await;
        assert!(monitor.has_active_scopes());
        fixture.transcript("own-1", &[planner(1, json!({ "content": "Finished alone" }))]);
        assert!(common::until(|| !monitor.has_active_scopes(), 3_000).await);
        assert_eq!(fixture.seen()[1..], ["research: Runner: says Finished alone", "research: Runner: done"]);
    });
}

#[test]
fn reads_the_head_of_a_childs_transcript_once() {
    let fixture = Fixture::new();
    let start = time::now_ms() as f64 - 2_000.0;
    let input = |at: f64| json!({ "step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": time::iso(at as i64), "content": "x" });
    let check = |start: f64| validate_workflow_child(&fixture.brain.text(), PARENT, Some("head-child"), Some(start), &HashSet::new());
    fixture.transcript("head-child", &[input(start + 500.0)]);
    assert_eq!(check(start), WorkflowChildValidation::Allow { readable: true });
    // Same file, same workflow start: the passed head is not read again.
    fixture.transcript("head-child", &[input(start - 600_000.0)]);
    assert_eq!(check(start), WorkflowChildValidation::Allow { readable: true });
    // A different workflow start, or a replaced file (new inode), reads the head again.
    assert_eq!(check(start + 1.0), WorkflowChildValidation::Reject);
    let path = fixture.brain.path("head-child/.system_generated/logs/transcript.jsonl");
    std::fs::write(format!("{path}.new"), format!("{}\n", input(start - 600_000.0))).unwrap();
    std::fs::rename(format!("{path}.new"), &path).unwrap();
    assert_eq!(check(start), WorkflowChildValidation::Reject);
}

#[test]
fn keeps_explicit_swarm_outcomes_apart_from_finished_tools_and_a_stale_roster() {
    run(async {
        let mut swarm = AcpSwarmState { active: true, started_at: 1.0, updated_at: 1.0, ..AcpSwarmState::default() };
        for update in [
            json!({ "sessionUpdate": "swarm_member", "member": { "name": "worker", "phase": "FAILED" } }),
            json!({ "sessionUpdate": "swarm_member", "member": { "name": "worker", "role": "worker" } }),
            json!({ "sessionUpdate": "tool_call_update", "name": "read_file", "status": "completed", "_meta": { "workerName": "observer" } }),
            json!({ "sessionUpdate": "tool_call_update", "name": "swarm", "status": "failed", "rawInput": { "action": "kill", "name": "worker" } }),
            json!({ "sessionUpdate": "swarm_status", "status": "completed" }),
        ] {
            apply_swarm_acp_update(&mut swarm, &update, time::now_ms() as f64, false);
        }
        let brain = TempDir::new("swarm-stale");
        let members = json!({ "status": "running", "members": { "worker": { "role": "worker", "phase": "RUNNING" } } });
        brain.write("stale-board/.system_generated/swarm/members.json", members.to_string());
        let files = read_swarm_board_files(&brain.text(), "stale-board", 0.0).await;
        let board = merge_swarm_snapshots(Some(&swarm), &files).unwrap();
        assert!(!board.active);
        let members: Vec<_> = board.members.iter().map(|member| (member.name.as_str(), member.state.as_str())).collect();
        assert_eq!(members, [("worker", "failed"), ("observer", "unknown")]);
        let tasks = swarm_members_to_engine_tasks("stale-board", Some(&board), None);
        assert_eq!(tasks.iter().map(|task| task.status).collect::<Vec<_>>(), [TaskStatus::Error, TaskStatus::Unknown]);
    });
}

#[test]
fn finds_the_worker_behind_a_call() {
    let named = |meta: Value, call: Value| extract_worker_attribution(Some(&meta), Some(&call), None);
    assert_eq!(named(json!({ "workerName": "auth-fix" }), Value::Null).as_deref(), Some("auth-fix"));
    assert_eq!(named(Value::Null, json!({ "rawInput": { "memberName": "@ui-check" } })).as_deref(), Some("ui-check"));
    assert_eq!(named(Value::Null, json!({ "title": "[reviewer] npm test" })).as_deref(), Some("reviewer"));
    assert_eq!(named(json!({ "sender": "system" }), Value::Null), None);
}
