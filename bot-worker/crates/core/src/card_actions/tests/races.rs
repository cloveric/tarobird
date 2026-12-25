//! Races between an action, a stop, a deadline and the receipt of a card, which
//! `core-card-callback-security`, `gateway-card-states`, `gateway-async-questions`
//! and `core-goal-flow-fixes` test one by one.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_core_api::{ActiveRun, ApprovalInput, AsyncQuestion, PendingBatch, RunController};
use tb_engine_api::{AnswerPhase, AnswerProgress, ApprovalDecision, Engine, Locale};
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{AbortController, Deferred, Promise, Res, Value, json, obj};

use super::super::choice::claim_core_choice_card;
use super::super::settings::message_of;
use super::super::{
    ApprovalTextCommand, CORE_APPROVAL_TIMEOUT_MS, StopResult, drop_pending_core_attachment_burst, handle_core_approval_text_command, handle_core_card_action,
    render_core_conversation_stop, stop_core_conversation, stop_core_run_for_message,
};
use super::world::*;

fn mode() -> Value {
    questions([question("Which mode?", "Mode", &["Fast", "Careful"])])
}

fn ask(world: &World) -> (ApprovalInput, AbortController) {
    let controller = AbortController::new();
    let mut input = world.request(Engine::Claude, "AskUserQuestion", mode());
    input.abort_signal = Some(controller.signal());
    (input, controller)
}

/// Holds every send (or update) from now on; the returned promise lets them go.
fn hold(world: &World, kind: &'static str) -> Deferred<()> {
    let gate = Deferred::new();
    let promise = gate.promise();
    world.channel.hook.set(move |call| {
        let promise = promise.clone();
        call.get(kind).map(|_| Box::pin(promise) as LocalFuture<'static, Res>)
    });
    gate
}

/// A number of turns of the event loop, with some time for the files.
async fn steps(count: usize) {
    for _ in 0..count {
        std::thread::sleep(Duration::from_micros(100));
        tokio::task::yield_now().await;
    }
}

/// Tries a stop later and later, until the action was ahead of it three times
/// running, so that every step of the action has met one.
fn at_every_step(attempt: impl Fn(usize) -> bool) {
    let (mut ahead, mut stopped) = (0, 0);
    for count in (0..3000).step_by(2) {
        if attempt(count) {
            ahead += 1;
        } else {
            (ahead, stopped) = (0, stopped + 1);
        }
        if ahead == 3 {
            assert!(stopped > 10, "only {stopped} stops were ahead of the action");
            return;
        }
    }
    panic!("the action was never ahead of the stop");
}

fn is_denied(decision: &Promise<ApprovalDecision>) -> bool {
    decision_value(&decision.peek().expect("a decision")).str_prop("behavior") == Some("deny")
}

async fn stop(world: &World) -> StopResult {
    stop_core_conversation(&world.runtime, KEY, Some(&world.state.0), world.bridge().as_ref(), Some(Locale::Zh)).await
}

#[test]
fn a_card_whose_receipt_comes_after_a_stop_or_the_deadline_is_closed() {
    for deadline in [false, true] {
        for tool in ["AskUserQuestion", "Bash"] {
            local(async {
                let world = World::new();
                let gate = hold(&world, "send");
                let (mut input, controller) = ask(&world);
                input.request.tool_name = tool.to_owned();
                let decision = world.ask(input);
                quiet().await;
                assert_eq!((world.calls.of("send").len(), decision.is_settled()), (1, false));
                if deadline {
                    tokio::time::advance(Duration::from_millis(CORE_APPROVAL_TIMEOUT_MS)).await;
                } else {
                    controller.abort();
                }
                quiet().await;
                // Nothing can be updated before the receipt is here.
                assert!(is_denied(&decision) && world.calls.of("update").is_empty());
                assert!(world.runtime.pending_approvals.is_empty());
                gate.resolve(());
                quiet().await;
                let expected = match (deadline, tool) {
                    (false, "Bash") => "审批已取消",
                    (false, _) => "选择已取消",
                    (true, "Bash") => "审批已超时",
                    (true, _) => "选择已超时",
                };
                assert!(world.calls.card("m1").contains(expected), "{}", world.calls.card("m1"));
                assert_eq!(world.calls.of("update").len(), 1);
            });
        }
    }
}

#[test]
fn a_card_whose_receipt_comes_after_a_decision_by_text_is_withdrawn() {
    local(async {
        let world = World::new();
        let gate = hold(&world, "send");
        let decision = world.ask(world.request(Engine::Claude, "Bash", obj! { "command": "ls" }));
        quiet().await;
        let command = ApprovalTextCommand {
            channel: world.channel(),
            runtime: world.runtime.clone(),
            chat_id: "oc_chat".to_owned(),
            message_id: "om_command".to_owned(),
            conversation_key: KEY.to_owned(),
            group: false,
            user_id: None,
            reply_in_thread: false,
            text: "/deny".to_owned(),
            locale: None,
        };
        let handled =
            Promise::start(async move { handle_core_approval_text_command(command).await.map(|outcome| outcome.is_some_and(|outcome| outcome.success)) });
        quiet().await;
        assert!(is_denied(&decision));
        gate.resolve(());
        assert!(handled.await.unwrap());
        quiet().await;
        assert_eq!(json::stringify(&world.calls.of("recall")), r#"[{"recall":"m1"}]"#);
    });
}

#[test]
fn a_replacement_form_whose_receipt_comes_after_a_stop_is_closed_as_well() {
    local(async {
        let world = World::new();
        let (input, controller) = ask(&world);
        let decision = world.ask(input);
        quiet().await;
        let gate = hold(&world, "send");
        let (tap, id) = (world.input("m1", Value::Null), world.pending());
        let submit = Promise::start({
            let mut tap = tap;
            tap.event.action = obj! { "value": obj! { "cctb_lark": "ask_user_question", "action": "form_submit", "requestId": id }, "form_value": obj! { "q0": Vec::<Value>::new() } };
            handle_core_card_action(tap)
        });
        quiet().await;
        assert_eq!(world.calls.of("send").len(), 2);
        controller.abort();
        quiet().await;
        assert!(is_denied(&decision));
        gate.resolve(());
        assert!(submit.await.unwrap());
        quiet().await;
        for card in ["m1", "m2"] {
            assert!(world.calls.card(card).contains("选择已取消"), "{card}: {}", world.calls.card(card));
        }
    });
}

/// An asynchronous question of a turn that is over, or of one that takes
/// answers through `steer`.
fn asynchronous(world: &World, live: bool, steer: Option<Deferred<bool>>) -> (ApprovalInput, AbortController) {
    let (mut input, controller) = ask(world);
    input.request.engine = Engine::Codex;
    let calls = world.calls.clone();
    input.async_question = Some(AsyncQuestion {
        native_request_id: Some("native".to_owned()),
        native_session_id: None,
        is_current_turn: Some(Rc::new(move || live)),
        answer_active_turn: steer.map(|steer| {
            Rc::new(move |text: String, _| {
                calls.push(obj! { "answer": text });
                Box::pin(steer.promise()) as LocalFuture<'static, Res<bool>>
            }) as tb_core_api::AnswerActiveTurn
        }),
    });
    (input, controller)
}

fn submitting(world: &World, id: &str) -> Promise<bool> {
    let mut tap = world.input("m1", Value::Null);
    tap.event.action = obj! { "value": obj! { "cctb_lark": "ask_user_question", "action": "form_submit", "requestId": id }, "form_value": obj! { "q0": "0" } };
    Promise::start(handle_core_card_action(tap))
}

#[test]
fn a_stop_during_a_pending_steer_is_not_replaced_by_a_receipt() {
    for accepted in [true, false] {
        local(async {
            let world = World::with(obj! { "engine": "codex", "locale": "zh" });
            let steer = Deferred::new();
            let (input, _controller) = asynchronous(&world, true, Some(steer.clone()));
            let decision = world.ask(input);
            quiet().await;
            let submit = submitting(&world, &world.pending());
            quiet().await;
            assert_eq!(world.calls.of("answer").len(), 1);
            let stopped = stop(&world).await;
            assert_eq!(stopped.cancelled_questions, 1);
            steer.resolve(accepted);
            assert!(submit.await.unwrap());
            quiet().await;
            assert!(is_denied(&decision));
            let card = world.calls.card("m1");
            assert!(card.contains("选择已取消") && !card.contains("已提交"), "{card}");
            assert!(world.calls.of("turn").is_empty() && !world.runtime.chat_queue.is_busy(KEY));
        });
    }
}

#[test]
fn a_stop_during_the_binding_read_keeps_the_answer_from_the_turn_and_the_queue() {
    for live in [true, false] {
        local(async {
            let world = World::with(obj! { "engine": "codex", "locale": "zh" });
            let steer = Deferred::new();
            steer.resolve(true);
            let (input, _controller) = asynchronous(&world, live, Some(steer));
            let decision = world.ask(input);
            quiet().await;
            let gate = hold(&world, "canSteer");
            let submit = submitting(&world, &world.pending());
            quiet().await;
            stop(&world).await;
            gate.resolve(());
            assert!(submit.await.unwrap());
            quiet().await;
            assert!(is_denied(&decision) && world.runtime.pending_approvals.is_empty());
            assert!(world.calls.of("answer").is_empty() && world.calls.of("turn").is_empty() && !world.runtime.chat_queue.is_busy(KEY));
            assert!(world.calls.card("m1").contains("选择已取消"));
            // Not even a word about an answer that was queued and skipped.
            assert_eq!(world.calls.of("send").len(), 1);
        });
    }
}

#[test]
fn a_form_submitted_twice_is_answered_once() {
    for live in [true, false] {
        for apart in [0, 1, 7, 40] {
            local(async {
                let world = World::with(obj! { "engine": "codex", "locale": "zh" });
                let steer = Deferred::new();
                let (input, _controller) = asynchronous(&world, live, Some(steer.clone()));
                let decision = world.ask(input);
                quiet().await;
                let id = world.pending();
                let first = submitting(&world, &id);
                steps(apart).await;
                let second = submitting(&world, &id);
                quiet().await;
                steer.resolve(true);
                assert!(first.await.unwrap() && second.await.unwrap());
                tokio::time::sleep(Duration::from_secs(5)).await;
                assert!(decision.is_settled() && !is_denied(&decision));
                let reached = (world.calls.of("answer").len(), world.calls.of("turn").len());
                assert_eq!(reached, if live { (1, 0) } else { (0, 1) }, "{apart} steps apart");
                assert!(world.calls.card("m1").contains("已提交"));
            });
        }
    }
}

/// Claude keeps the callback until it has worked on the answer; the request, its
/// form and the answers are gone after that.
#[test]
fn an_answered_question_is_not_kept_after_its_last_progress() {
    local(async {
        let world = World::new();
        let (mut input, _controller) = ask(&world);
        input.request.supports_answer_progress = true;
        let decision = world.ask(input);
        quiet().await;
        let id = world.pending();
        let request = Rc::downgrade(&world.runtime.pending_approvals.get(&id).unwrap());
        assert!(submitting(&world, &id).await.unwrap());
        quiet().await;
        let Some(Ok(ApprovalDecision::Allow { on_answer_progress: Some(report), .. })) = decision.peek() else { panic!("no progress callback") };
        let before = world.calls.card("m1");
        report(AnswerProgress { phase: AnswerPhase::Finished, tool_name: None });
        quiet().await;
        assert_ne!(world.calls.card("m1"), before);
        drop((report, decision));
        assert!(request.upgrade().is_none());
    });
}

#[test]
fn a_request_of_a_stopped_turn_is_denied_without_a_card() {
    for tool in ["AskUserQuestion", "Bash"] {
        local(async {
            let world = World::new();
            let (mut input, controller) = ask(&world);
            input.request.tool_name = tool.to_owned();
            controller.abort();
            let decision = world.ask(input);
            quiet().await;
            assert!(is_denied(&decision) && world.runtime.pending_approvals.is_empty());
            assert!(world.calls.take().is_empty());
        });
    }
}

/// Whatever step the stop meets, the answer either reached the engine and the
/// card says so, or it did not and the card says that.
#[test]
fn a_stop_at_any_step_of_an_answer_ends_in_one_way_only() {
    at_every_step(|count| {
        local(async {
            let world = World::with(obj! { "engine": "claude", "locale": "zh" });
            let (input, controller) = ask(&world);
            let decision = world.ask(input);
            quiet().await;
            let submit = submitting(&world, &world.pending());
            steps(count).await;
            controller.abort();
            assert!(submit.await.unwrap());
            quiet().await;
            let (denied, card) = (is_denied(&decision), world.calls.card("m1"));
            // The submit itself closes the card when it finds the question gone.
            let closed = card.contains("选择已取消") || card.contains("问题已失效");
            assert_eq!((closed, card.contains("已提交")), (denied, !denied), "after {count} steps: {card}");
            assert!(world.runtime.pending_approvals.is_empty());
            !denied
        })
    });
}

#[test]
fn a_stop_at_any_step_of_a_decision_ends_in_one_way_only() {
    at_every_step(|count| {
        local(async {
            let world = World::with(obj! { "engine": "claude", "locale": "zh" });
            let controller = AbortController::new();
            let mut input = world.request(Engine::Claude, "Bash", obj! { "command": "ls" });
            input.abort_signal = Some(controller.signal());
            let decision = world.ask(input);
            quiet().await;
            let mut tap = world.input("m1", Value::Null);
            tap.event.action = obj! { "value": obj! { "cctb_lark": "approval", "requestId": world.pending(), "decision": "allow_once" } };
            let handled = Promise::start(handle_core_card_action(tap));
            steps(count).await;
            controller.abort();
            assert!(handled.await.unwrap());
            quiet().await;
            let (denied, card) = (is_denied(&decision), world.calls.card("m1"));
            assert_eq!((card.contains("审批已取消"), card.contains("已允许一次")), (denied, !denied), "after {count} steps: {card}");
            !denied
        })
    });
}

#[test]
fn an_answer_after_the_turn_starts_one_follow_up_or_none_when_a_stop_meets_it() {
    at_every_step(|count| {
        local(async {
            let world = World::with(obj! { "engine": "codex", "locale": "zh" });
            let (input, _controller) = asynchronous(&world, false, None);
            let _decision = world.ask(input);
            quiet().await;
            let id = world.pending();
            let submits = [submitting(&world, &id), submitting(&world, &id)];
            steps(count).await;
            stop(&world).await;
            for submit in submits {
                assert!(submit.await.unwrap());
            }
            quiet().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            let (turns, card) = (world.calls.of("turn").len(), world.calls.card("m1"));
            assert!(turns <= 1, "after {count} steps: {turns} turns");
            assert!(turns == 0 || !card.contains("选择已取消"), "after {count} steps: {card}");
            assert!(world.runtime.pending_approvals.is_empty() && !world.runtime.chat_queue.is_busy(KEY));
            turns == 1
        })
    });
}

#[test]
fn a_goal_keeps_its_question_until_the_goal_itself_is_stopped() {
    local(async {
        let world = World::with(obj! { "engine": "codex", "locale": "zh" });
        let goal = RunController::goal();
        let run = Rc::new(ActiveRun { abort_controller: goal.clone(), ..ActiveRun::default() });
        world.runtime.active_runs.set(KEY, run);
        let turns: Vec<Rc<ActiveRun>> =
            (0..2).map(|_| Rc::new(ActiveRun { abort_controller: AbortController::new().into(), ..ActiveRun::default() })).collect();
        turns.iter().for_each(|turn| goal.attach_concurrent_turn(turn));
        world.runtime.concurrent_runs.set(KEY, turns.clone());
        let (mut input, _own) = asynchronous(&world, true, None);
        input.abort_signal = Some(goal.signal());
        let decision = world.ask(input);
        quiet().await;

        // Every turn beside the goal is stopped first.
        assert_eq!(stop(&world).await.cancelled_questions, 0);
        assert!(turns.iter().all(|turn| turn.abort_controller.signal().is_aborted()) && !goal.signal().is_aborted());
        assert!(!decision.is_settled() && world.runtime.pending_approvals.len() == 1);
        assert!(world.calls.of("stopBackgroundWork").is_empty());

        world.runtime.concurrent_runs.delete(KEY);
        stop(&world).await;
        quiet().await;
        assert!(goal.signal().is_aborted() && is_denied(&decision));
        assert!(world.calls.card("m1").contains("选择已取消"));
    });
}

#[test]
fn a_stop_of_one_message_leaves_every_other_turn_alone() {
    local(async {
        let world = World::new();
        let (_, foreground) = world.active(Some("om_first"));
        let beside = AbortController::new();
        let run = Rc::new(ActiveRun { abort_controller: beside.clone().into(), ..ActiveRun::default() });
        *run.source_message_id.borrow_mut() = Some("om_second".to_owned());
        world.runtime.concurrent_runs.set(KEY, vec![run]);
        assert!(!stop_core_run_for_message(&world.runtime, KEY, "om_unknown"));
        assert!(!stop_core_run_for_message(&world.runtime, "lark:oc_other", "om_first"));
        assert!(stop_core_run_for_message(&world.runtime, KEY, "om_second"));
        assert!(beside.signal().is_aborted() && !foreground.signal().is_aborted());
        // It has been stopped already.
        assert!(!stop_core_run_for_message(&world.runtime, KEY, "om_second"));
    });
}

#[test]
fn a_stop_drops_the_attachments_that_still_wait_for_their_message() {
    local(async {
        let world = World::with(obj! { "engine": "claude", "locale": "zh" });
        let message = |id: &str| message_of(&world.input(id, Value::Null), "", KEY, false);
        let (fired, waiter) = (Rc::new(Cell::new(false)), Deferred::new());
        let own = fired.clone();
        let batch = PendingBatch {
            normalized: message("om_1").into(),
            members: vec![message("om_1"), message("om_2")].into(),
            texts: RefCell::default(),
            awaiting_attachment: Cell::new(false),
            on_wait: RefCell::new(Rc::new(|_| Box::pin(async { Ok(()) }))),
            timer: Some(tb_js::timer::set_timeout(1_000, move || own.set(true))).into(),
            waiting: vec![waiter.clone()].into(),
        };
        world.runtime.pending_batches.set(KEY, Rc::new(batch));
        let stopped = stop(&world).await;
        assert!(waiter.promise().await.unwrap());
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!fired.get(), "the batch must not start after the stop");
        assert!(drop_pending_core_attachment_burst(&world.runtime, KEY).is_none());
        let text = render_core_conversation_stop(&stopped, Locale::Zh, false).unwrap();
        assert!(text.contains("已同时取消 2 条尚未合并成任务的待发送消息。"), "{text}");
        let timeline = world.state.timeline();
        let noted = |entry: &&Value| entry["type"] == "command.handled" && entry["outcome"] == "noop" && entry["detail"] == "batch-cancelled";
        assert_eq!(timeline.iter().filter(noted).count(), 2, "{timeline:?}");
    });
}

#[test]
fn the_notice_about_background_work_does_not_depend_on_its_end() {
    local(async {
        let mut world = World::new();
        let bridge = Rc::get_mut(world.bridge.as_mut().unwrap()).unwrap();
        bridge.background.summary = Some("One task may still be running.".to_owned());
        let decision = world.ask(world.request(Engine::Claude, "Bash", obj! { "command": "ls" }));
        quiet().await;
        let stopped = stop(&world).await;
        assert!(!stopped.background_stopped);
        assert_eq!(render_core_conversation_stop(&stopped, Locale::En, false).unwrap(), "One task may still be running.");
        // Without a confirmed end its request stays open.
        assert!(!decision.is_settled());
    });
}

#[test]
fn the_newest_claims_of_choice_cards_are_remembered() {
    local(async {
        let world = World::new();
        for index in 0..600 {
            assert!(claim_core_choice_card(&world.runtime, &format!("om_{index}"), "Yes").is_some());
        }
        assert_eq!(world.runtime.choice_cards.len(), 512);
        assert!(claim_core_choice_card(&world.runtime, "om_599", "No").is_none());
        assert!(claim_core_choice_card(&world.runtime, "om_88", "No").is_none());
        // This one was forgotten.
        assert!(claim_core_choice_card(&world.runtime, "om_87", "No").is_some());
    });
}

/// The same request, tapped from everywhere but its own card.
#[test]
fn nobody_else_decides_and_no_other_conversation() {
    local(async {
        let world = World::with(obj! { "engine": "claude", "locale": "zh" });
        let owner = tb_media::message_normalizer::stable_core_numeric_id("user:ou_user");
        let mut input = world.request(Engine::Claude, "Bash", obj! { "command": "ls" });
        input.requester_user_id = Some(owner);
        let decision = world.ask(input);
        quiet().await;
        let id = world.pending();
        let value = |choice: &str| obj! { "value": obj! { "cctb_lark": "approval", "requestId": id.as_str(), "decision": choice } };
        let taps: [&dyn Fn(&mut tb_core_api::CardActionEvent); 3] =
            [&|event| event.operator_id = "ou_other".to_owned(), &|event| event.chat_id = "oc_other".to_owned(), &|event| {
                event.message_id = "om_other".to_owned()
            }];
        for change in taps {
            for choice in ["allow_once", "allow_session", "deny"] {
                let mut tap = world.input("m1", value(choice));
                change(&mut tap.event);
                assert!(handle_core_card_action(tap).await.unwrap());
                quiet().await;
                assert!(!decision.is_settled() && world.runtime.pending_approvals.has(&id));
            }
        }
        assert!(world.calls.of("update").is_empty() && world.calls.of("checkAccess").is_empty());
        assert!(world.tap("m1", value("deny")["value"].clone()).await);
        assert!(is_denied(&decision));
    });
}
