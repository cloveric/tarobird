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
        source_message_id: None,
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

fn user_message(text: &str) -> Value {
    json!({ "type": "message_start", "message": { "role": "user", "content": [{ "type": "text", "text": text }], "timestamp": 1 } })
}

#[test]
fn a_steer_for_the_goal_joins_its_run_and_reports_what_became_of_it() {
    // How the goal ends, and the reason for the input that omp never took.
    for (end, reason) in [("settled", "not_started"), ("stopped", "stopped"), ("cleared", "stopped"), ("exited", "engine_exit")] {
        run(async {
            let dir = TempDir::new();
            let (adapter, spawned) = scripted(options(&dir), goal_peer);
            let outcomes = Rc::new(RefCell::new(Vec::new()));
            let steer_goal = async |text: &'static str| {
                let seen = outcomes.clone();
                let on_outcome: Rc<dyn Fn(SteeringApplication, Option<bool>)> = Rc::new(move |outcome, _| seen.borrow_mut().push((text, json!(outcome))));
                adapter.steer_goal_turn("s", SteerInput { throw_on_error: true, on_outcome: Some(on_outcome), ..steer(text) }).await
            };
            assert_eq!(error(steer_goal("no goal").await).get_str("reason").as_deref(), Some("stale"));
            let stop = AbortController::new();
            let goal = watch(&adapter, watching(&stop));
            until("goal", || adapter.supports_goal_steering("s")).await;
            assert_eq!(adapter.supports_session_steering("s"), Some(false));
            assert!(steer_goal("taken").await.unwrap() && steer_goal("left").await.unwrap());
            let omp = spawned.last();
            omp.send(user_message("taken"));
            until("the first is taken", || !outcomes.borrow().is_empty()).await;
            match end {
                "settled" => {
                    omp.send(json!({ "type": "goal_updated", "goal": { "objective": "new", "status": "complete" } }));
                    omp.send(json!({ "type": "session_settled" }));
                }
                "stopped" => stop.abort(),
                "cleared" => assert!(adapter.clear_thread_goal("s", ClearGoal::default()).await.unwrap().0),
                _ => omp.exit(1),
            }
            assert_eq!(goal.await.is_err(), end == "exited");
            let expected = [("taken", json!({ "status": "applied", "via": "fold" })), ("left", json!({ "status": "dropped", "reason": reason }))];
            assert_eq!(*outcomes.borrow(), expected, "{end}");
            assert!(!adapter.supports_goal_steering("s"));
            assert_eq!(error(steer_goal("too late").await).get_str("reason").as_deref(), Some("stale"));
            let received = omp.received();
            let steered: Vec<_> = received.iter().filter(|cmd| kind(cmd) == "steer").map(|cmd| text(cmd, "message")).collect();
            assert_eq!(steered, ["taken", "left"]);
            assert!(!received.iter().any(|cmd| kind(cmd) == "prompt"));
            adapter.destroy().await.unwrap();
        });
    }
}

#[test]
fn a_message_that_joins_the_goals_run_is_steered_as_itself() {
    run(async {
        let dir = TempDir::new();
        let held = Rc::new(RefCell::new(None));
        let pending = held.clone();
        let (adapter, spawned) = scripted(options(&dir), move |cmd, omp| {
            if kind(cmd) == "prompt" {
                *pending.borrow_mut() = Some(cmd.clone());
                omp.reply_empty(cmd);
                omp.send(json!({ "type": "agent_start" }));
                return true;
            }
            goal_peer(cmd, omp)
        });
        let stop = AbortController::new();
        let goal = watch(&adapter, watching(&stop));
        until("goal", || adapter.supports_goal_steering("s")).await;
        let message = send(&adapter, "s", message("question"));
        until("message", || adapter.supports_session_steering("s") == Some(true)).await;
        assert!(!adapter.supports_goal_steering("s"));
        assert!(!adapter.steer_goal_turn("s", steer("for the goal")).await.unwrap());
        assert!(adapter.steer_active_turn("s", steer("for the message")).await.unwrap());
        let omp = spawned.last();
        omp.finish(&held.take().unwrap(), true);
        message.await.unwrap();
        until("goal alone", || adapter.supports_goal_steering("s")).await;
        stop.abort();
        goal.await.unwrap();
        let steered = omp.received().iter().filter(|cmd| kind(cmd) == "steer").count();
        assert_eq!(steered, 1);
        adapter.destroy().await.unwrap();
    });
}
