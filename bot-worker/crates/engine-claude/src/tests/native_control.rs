use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::TaskStatus;
use tb_js::json::{Map, ValueExt};
use tb_js::{JsError, Value, json};

use super::run;
use crate::native_control::*;
use ClaudeCommandState::*;

type Lifecycle = Rc<RefCell<Vec<(String, ClaudeCommandState)>>>;

struct Harness {
    control: ClaudeNativeControl,
    written: Rc<RefCell<Vec<Value>>>,
    lifecycle: Lifecycle,
}

fn harness() -> Harness {
    let written: Rc<RefCell<Vec<Value>>> = Rc::default();
    let lifecycle: Lifecycle = Rc::default();
    let (out, seen) = (written.clone(), lifecycle.clone());
    let control = ClaudeNativeControl::new(
        move |payload| out.borrow_mut().push(payload),
        Some(Box::new(move |uuid, state| seen.borrow_mut().push((uuid.to_owned(), state)))),
    );
    Harness { control, written, lifecycle }
}

impl Harness {
    fn last_request_id(&self) -> String {
        self.written.borrow().last().and_then(|frame| frame.str_prop("request_id")).unwrap_or_default().to_owned()
    }
    fn lifecycle(&self, uuid: &str, state: &str) -> bool {
        self.control.handle(&json!({ "type": "command_lifecycle", "command_uuid": uuid, "state": state }))
    }
    fn system(&self, frame: Value) {
        let mut frame = frame;
        frame["type"] = "system".into();
        assert!(!self.control.handle(&frame));
    }
}

fn kind(error: &JsError) -> Option<ControlFailure> {
    assert_eq!(error.name(), "ClaudeControlError");
    error.data().copied()
}

#[test]
fn correlates_only_its_own_control_responses() {
    run(async {
        let h = harness();
        let pending = h.control.request("interrupt", Map::new(), CONTROL_ACK_TIMEOUT_MS);
        let id = h.last_request_id();
        assert_eq!(id, "tarobot-ctl-1");
        assert_eq!(h.written.borrow()[0], json!({ "type": "control_request", "request_id": id, "request": { "subtype": "interrupt" } }));
        let reply =
            |id: &str, response: Value| json!({ "type": "control_response", "response": { "subtype": "success", "request_id": id, "response": response } });
        // Side questions and App MCP use their own ids.
        assert!(!h.control.handle(&reply("tarobot-side-x", json!({}))));
        assert!(h.control.handle(&reply(&id, json!({ "still_queued": [] }))));
        assert_eq!(pending.await.unwrap(), json!({ "still_queued": [] }));
        // A late duplicate of an already settled response is still consumed.
        assert!(h.control.handle(&reply(&id, json!({}))));
    });
}

#[test]
fn rejects_error_responses_timeouts_and_closed_channels() {
    run(async {
        let h = harness();
        let rejected = h.control.request("stop_task", json!({ "task_id": "t1" }).as_object().cloned().unwrap(), 5_000);
        assert_eq!(h.written.borrow()[0]["request"], json!({ "task_id": "t1", "subtype": "stop_task" }));
        h.control.handle(&json!({ "type": "control_response", "response": { "subtype": "error", "request_id": h.last_request_id(), "error": "Task t1 is not running (status: completed)" } }));
        let error = rejected.await.unwrap_err();
        assert_eq!(kind(&error), Some(ControlFailure::Rejected));
        assert!(is_rejected_control(&error) && error.message().contains("is not running"));
        let error = h.control.request("interrupt", Map::new(), 100).await.unwrap_err();
        assert_eq!((kind(&error), error.message()), (Some(ControlFailure::Timeout), "Claude interrupt was not acknowledged"));
        let closed = h.control.request("interrupt", Map::new(), 5_000);
        // Waiting for a command does not use up a request number.
        assert_eq!(h.last_request_id(), "tarobot-ctl-3");
        h.control.close(&JsError::new("gone"));
        assert_eq!(kind(&closed.await.unwrap_err()), Some(ControlFailure::Closed));
        assert_eq!(kind(&h.control.request("interrupt", Map::new(), 5_000).await.unwrap_err()), Some(ControlFailure::Closed));
    });
}

#[test]
fn reads_capabilities_from_every_init_frame() {
    let h = harness();
    assert!(!h.control.has(CLAUDE_MESSAGE_LIFECYCLE));
    h.system(json!({ "subtype": "init", "capabilities": ["interrupt_receipt_v1", "msg_lifecycle_v1", 7] }));
    assert!(h.control.has(CLAUDE_MESSAGE_LIFECYCLE));
    h.system(json!({ "subtype": "init", "capabilities": [] }));
    assert!(!h.control.has(CLAUDE_MESSAGE_LIFECYCLE));
    h.system(json!({ "subtype": "init", "capabilities": ["msg_lifecycle_v1"] }));
    // An init frame without the field grants nothing; earlier grants do not linger.
    h.system(json!({ "subtype": "init" }));
    assert!(!h.control.has(CLAUDE_MESSAGE_LIFECYCLE));
}

#[test]
fn evicts_settled_commands_before_a_live_prompt() {
    let h = harness();
    h.control.track("live-prompt");
    h.lifecycle("live-prompt", "started");
    for index in 0..300 {
        h.control.track(&format!("steer-{index}"));
        h.lifecycle(&format!("steer-{index}"), "completed");
    }
    assert_eq!(h.control.command_state("live-prompt"), Some(Started));
    assert_eq!(h.control.command_state("steer-299"), Some(Completed));
}

#[test]
fn keeps_a_tasks_kind_and_maps_terminal_edges() {
    let h = harness();
    h.system(json!({ "subtype": "task_started", "task_id": "a", "task_type": "local_agent", "description": "Agent" }));
    h.system(json!({ "subtype": "task_started", "task_id": "a", "description": "Agent resumed" }));
    assert_eq!(h.control.task("a").unwrap().kind, "agent");
    h.system(json!({ "subtype": "task_notification", "task_id": "a", "status": "failed" }));
    h.system(json!({ "subtype": "task_started", "task_id": "b", "task_type": "local_bash", "description": "b", "is_backgrounded": true }));
    h.system(json!({ "subtype": "background_tasks_changed", "tasks": [] }));
    // Missing from the level is unknown until its own bookend names the outcome.
    let ended = || h.control.ended_tasks().into_iter().map(|task| (task.task_id, task.ended.unwrap())).collect::<Vec<_>>();
    assert_eq!(ended(), [("a".to_owned(), TaskStatus::Error), ("b".to_owned(), TaskStatus::Unknown)]);
    h.system(json!({ "subtype": "task_notification", "task_id": "b", "status": "stopped" }));
    assert_eq!(ended()[1].1, TaskStatus::Stopped);
}

#[test]
fn tracks_lifecycle_only_for_own_uuids_and_keeps_the_first_terminal_state() {
    run(async {
        let h = harness();
        h.control.track("mine");
        assert!(h.lifecycle("foreign", "started"));
        assert_eq!(h.control.command_state("foreign"), None);
        let started = h.control.wait_for_command("mine", &[Started], 1_000);
        h.lifecycle("mine", "queued");
        h.lifecycle("mine", "started");
        assert_eq!(started.await.unwrap(), Some(Started));
        h.lifecycle("mine", "cancelled");
        h.lifecycle("mine", "completed");
        assert_eq!(h.control.command_state("mine"), Some(Cancelled));
        assert_eq!(*h.lifecycle.borrow(), [("mine".to_owned(), Queued), ("mine".to_owned(), Started), ("mine".to_owned(), Cancelled)]);
        // A waiter for a state that can no longer happen settles on the terminal state.
        h.control.track("other");
        let queued = h.control.wait_for_command("other", &[Queued], 1_000);
        h.lifecycle("other", "refused");
        assert_eq!(queued.await.unwrap(), Some(Refused));
        // A wait ends by itself.
        h.control.track("silent");
        assert_eq!(h.control.wait_for_command("silent", &[Queued], 1_000).await.unwrap(), None);
    });
}

#[test]
fn maintains_live_tasks_from_edges_and_the_replace_level() {
    run(async {
        let h = harness();
        h.system(json!({ "subtype": "task_started", "task_id": "fg", "task_type": "local_agent", "description": "Review", "subagent_type": "general-purpose", "is_backgrounded": false, "tool_use_id": "toolu_fg" }));
        h.system(json!({ "subtype": "task_started", "task_id": "bg", "task_type": "local_bash", "description": "Build", "is_backgrounded": true }));
        h.system(json!({ "subtype": "background_tasks_changed", "tasks": [{ "task_id": "bg", "task_type": "local_bash", "description": "Build" }, { "task_id": "late", "task_type": "local_workflow", "description": "Spec" }] }));
        let live = || h.control.list_tasks().into_iter().map(|task| (task.task_id, task.kind, task.background)).collect::<Vec<_>>();
        assert_eq!(live(), [("fg".to_owned(), "agent", false), ("bg".to_owned(), "bash", true), ("late".to_owned(), "workflow", true)]);
        h.system(json!({ "subtype": "task_updated", "task_id": "fg", "patch": { "is_backgrounded": true } }));
        assert!(h.control.task("fg").unwrap().background);
        let ended = h.control.wait_for_task_end("bg", 1_000);
        // Missing from the level means ended even when its own bookend was lost.
        h.system(json!({ "subtype": "background_tasks_changed", "tasks": [{ "task_id": "fg", "task_type": "local_agent", "description": "Review" }] }));
        assert_eq!(ended.await.unwrap().as_deref(), Some("ended"));
        assert_eq!(live().len(), 1);
        h.system(json!({ "subtype": "task_updated", "task_id": "fg", "patch": { "status": "killed" } }));
        assert_eq!(live(), []);
        h.system(json!({ "subtype": "task_started", "task_id": "x", "task_type": "local_bash", "description": "x" }));
        h.control.close(&JsError::new("exit"));
        assert_eq!(live(), []);
    });
}

#[test]
fn never_forgets_a_live_command_for_a_new_one_below_the_hard_bound() {
    let h = harness();
    for index in 0..256 {
        h.control.track(&format!("live-{index}"));
    }
    assert!(!h.control.can_track());
    h.lifecycle("live-7", "cancelled");
    assert!(h.control.can_track());
    h.control.track("next");
    assert_eq!(h.control.command_state("live-7"), None);
    h.control.track("prompt-258");
    for live in ["live-0", "next", "prompt-258"] {
        assert_eq!(h.control.command_state(live), Some(Written), "{live}");
    }
    // Settled history is shed first once some exists.
    h.lifecycle("live-3", "completed");
    h.control.track("prompt-259");
    assert_eq!(h.control.command_state("live-3"), None);
    assert_eq!(h.control.command_state("live-0"), Some(Written));
    // Memory stays bounded: past the hard bound the oldest live one goes.
    for index in 0..1024 {
        h.control.track(&format!("more-{index}"));
    }
    assert_eq!(h.control.command_state("live-0"), None);
    assert_eq!(h.control.command_state("more-1023"), Some(Written));
}
