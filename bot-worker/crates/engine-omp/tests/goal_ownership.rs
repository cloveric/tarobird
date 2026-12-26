//! Ownership across delayed OMP responses and goal transitions.
mod common;
use common::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tb_engine_api::*;
use tb_engine_omp::omp_rpc_adapter::OmpRpcAdapter;
use tb_js::{AbortController, Promise, Value, json};

const BLOCKED: &str = "work in the background";

fn watching(stop: &AbortController) -> WatchGoal {
    WatchGoal {
        objective: "new".into(),
        abort_signal: Some(stop.signal()),
        mode: None,
        is_current_session: None,
        workspace_override: None,
        token_budget: None,
        on_approval_request: None,
        on_engine_event: Some(Rc::new(|_| Promise::resolved(()))),
    }
}

fn watch(adapter: &OmpRpcAdapter, input: WatchGoal) -> Promise<ThreadGoalResponse> {
    let adapter = adapter.clone();
    Promise::start(async move { adapter.watch_thread_goal("s", input).await })
}

fn goal_peer(cmd: &Value, omp: &FakeOmp) -> bool {
    match kind(cmd) {
        "get_state" => omp.reply(cmd, with(default_state(), json!({ "isSettled": false }))),
        "goal" if text(cmd, "op") == "create" => omp.reply(cmd, json!({ "goal": { "objective": "new", "status": "active" } })),
        "goal" if text(cmd, "op") == "pause" => omp.reply(cmd, json!({ "goal": { "objective": "new", "status": "paused" } })),
        _ => return finish_prompt(cmd, omp),
    }
    true
}

#[test]
fn goal_change_excludes_prompts_and_compaction() {
    run(async {
        let dir = TempDir::new();
        let held = Rc::new(RefCell::new(None));
        let pending = held.clone();
        let (adapter, spawned) = scripted(options(&dir), move |cmd, omp| {
            if kind(cmd) == "goal" {
                *pending.borrow_mut() = Some(cmd.clone());
                return true;
            }
            finish_prompt(cmd, omp)
        });
        let owner = adapter.clone();
        let goal = Promise::start(async move { owner.set_thread_goal("s", SetGoal { objective: "first".into(), ..Default::default() }).await });
        until("goal create", || held.borrow().is_some()).await;
        let prompt = send(&adapter, "s", message("next")).await;
        let compact = send(&adapter, "s", typed("/compact")).await;
        let omp = spawned.last();
        omp.reply_empty(&held.take().unwrap());
        goal.await.unwrap();
        fails_with(prompt, BLOCKED);
        fails_with(compact, BLOCKED);
        assert!(!omp.received().iter().any(|cmd| matches!(kind(cmd), "prompt" | "compact")));
        send(&adapter, "s", message("after")).await.unwrap();
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn goal_mutations_do_not_interrupt_a_message_or_compaction() {
    for operation in ["prompt", "compact"] {
        run(async {
            let dir = TempDir::new();
            let held = Rc::new(RefCell::new(None));
            let pending = held.clone();
            let (adapter, spawned) = scripted(options(&dir), move |cmd, _| {
                if kind(cmd) != operation {
                    return false;
                }
                *pending.borrow_mut() = Some(cmd.clone());
                true
            });
            let running = send(&adapter, "s", if operation == "prompt" { message("first") } else { typed("/compact") });
            until(operation, || held.borrow().is_some()).await;
            fails_with(adapter.set_thread_goal("s", SetGoal { objective: "new".into(), ..Default::default() }).await, BLOCKED);
            fails_with(adapter.update_thread_goal("s", UpdateGoal { status: Some(GoalStatus::Paused), ..Default::default() }).await, BLOCKED);
            fails_with(adapter.clear_thread_goal("s", ClearGoal::default()).await, BLOCKED);
            let omp = spawned.last();
            assert!(!omp.received_types().contains(&"goal".into()));
            let cmd = held.take().unwrap();
            if !finish_prompt(&cmd, &omp) {
                omp.reply(&cmd, json!({ "tokensBefore": 100 }));
            }
            running.await.unwrap();
            adapter.destroy().await.unwrap();
        });
    }
}

#[test]
fn goal_replacement_ignores_the_old_failure_and_only_accepts_steering_when_ready() {
    run(async {
        let dir = TempDir::new();
        let held = Rc::new(RefCell::new(None));
        let pending = held.clone();
        let (adapter, spawned) = scripted(options(&dir), move |cmd, omp| {
            if kind(cmd) == "goal" && text(cmd, "op") == "drop" {
                *pending.borrow_mut() = Some(cmd.clone());
                return true;
            }
            goal_peer(cmd, omp)
        });
        let stop = AbortController::new();
        let goal = watch(&adapter, watching(&stop));
        until("drop", || held.borrow().is_some()).await;
        let omp = spawned.last();
        let early = send(&adapter, "s", message("too early")).await;
        omp.send(json!({ "type": "message_end", "message": { "role": "assistant", "stopReason": "error", "errorMessage": "previous run" } }));
        omp.reply_empty(&held.take().unwrap());
        until("state after create", || omp.received().iter().skip_while(|cmd| cmd["op"] != "create").any(|cmd| kind(cmd) == "get_state")).await;
        let compact = send(&adapter, "s", typed("/compact")).await;
        send(&adapter, "s", message("steer")).await.unwrap();
        omp.send(json!({ "type": "session_settled" }));
        assert_eq!(goal.await.unwrap().goal.unwrap().status, GoalStatus::Paused);
        fails_with(early, BLOCKED);
        fails_with(compact, BLOCKED);
        assert_eq!(omp.received().iter().filter(|cmd| kind(cmd) == "prompt").count(), 1);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn cancelling_a_goal_replies_once_and_releases_a_stuck_confirmation() {
    run(async {
        let dir = TempDir::new();
        let (adapter, spawned) = scripted(options(&dir), goal_peer);
        let stop = AbortController::new();
        let mut input = watching(&stop);
        let asked = Rc::new(Cell::new(0));
        let calls = asked.clone();
        input.on_approval_request = Some(Rc::new(move |request| {
            calls.set(calls.get() + 1);
            Box::pin(async move {
                if request.tool_name == "unresponsive" {
                    std::future::pending().await
                } else {
                    request.abort_signal.unwrap().cancelled().await;
                    Ok(allow(None))
                }
            })
        }));
        let goal = watch(&adapter, input);
        until("goal start", || spawned.processes.borrow().last().is_some_and(|omp| omp.received().iter().any(|cmd| cmd["op"] == "create"))).await;
        let omp = spawned.last();
        for id in ["delayed", "unresponsive"] {
            omp.send(json!({ "type": "extension_ui_request", "id": id, "method": "confirm", "title": id }));
        }
        until("confirmations", || asked.get() == 2).await;
        stop.abort();
        assert_eq!(goal.await.unwrap().goal.unwrap().status, GoalStatus::Paused);
        let replies: Vec<_> = omp.received().into_iter().filter(|cmd| kind(cmd) == "extension_ui_response").collect();
        assert_eq!(replies.len(), 2);
        for id in ["delayed", "unresponsive"] {
            assert!(replies.contains(&json!({ "type": "extension_ui_response", "id": id, "cancelled": true })));
        }
        // A leaked pending_ui entry keeps the worker in use and prevents a folder change.
        let extra = TempDir::new();
        send(&adapter, "s", UserMessageInput { extra_workspaces: vec![extra.text()], ..message("next") }).await.unwrap();
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn late_abort_failure_cannot_abort_the_next_prompt() {
    run(async {
        let dir = TempDir::new();
        let prompt = Rc::new(RefCell::new(None));
        let held = Rc::new(RefCell::new(None));
        let (current, pending) = (prompt.clone(), held.clone());
        let (adapter, spawned) = scripted(options(&dir), move |cmd, omp| {
            match kind(cmd) {
                "prompt" => {
                    *current.borrow_mut() = Some(cmd.clone());
                    omp.reply_empty(cmd);
                    omp.send(json!({ "type": "agent_start" }));
                }
                "abort_and_restore_queue" => *pending.borrow_mut() = Some(cmd.clone()),
                _ => return false,
            }
            true
        });
        let stop = AbortController::new();
        let first = send(&adapter, "s", UserMessageInput { abort_signal: Some(stop.signal()), ..message("first") });
        until("first prompt", || prompt.borrow().is_some()).await;
        stop.abort();
        until("abort", || held.borrow().is_some()).await;
        let omp = spawned.last();
        omp.send(json!({ "type": "prompt_result", "id": prompt.take().unwrap()["id"], "status": "aborted", "sessionSettled": true }));
        assert!(error(first.await).is("AbortError"));
        let next = send(&adapter, "s", message("next"));
        until("next prompt", || prompt.borrow().is_some()).await;
        omp.fail(&held.take().unwrap(), "unsupported", None);
        omp.answer("done");
        omp.finish(&prompt.take().unwrap(), true);
        assert_eq!(next.await.unwrap().text, "done");
        assert!(!omp.received_types().contains(&"abort".into()));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn goal_creation_reserves_the_session_before_worker_startup() {
    run(async {
        let dir = TempDir::new();
        let held = Rc::new(RefCell::new(None));
        let pending = held.clone();
        let first = Cell::new(true);
        let (adapter, spawned) = scripted(options(&dir), move |cmd, omp| {
            if kind(cmd) == "get_state" && first.replace(false) {
                *pending.borrow_mut() = Some(cmd.clone());
                return true;
            }
            goal_peer(cmd, omp)
        });
        let owner = adapter.clone();
        let goal = Promise::start(async move { owner.set_thread_goal("s", SetGoal { objective: "new".into(), ..Default::default() }).await });
        until("startup", || held.borrow().is_some()).await;
        fails_with(adapter.clear_thread_goal("s", ClearGoal::default()).await, BLOCKED);
        fails_with(send(&adapter, "s", typed("/compact")).await, BLOCKED);
        spawned.last().reply(&held.take().unwrap(), default_state());
        assert_eq!(goal.await.unwrap().goal.unwrap().objective, "new");
        adapter.destroy().await.unwrap();
    });
}
