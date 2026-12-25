//! Goals around a turn (`core-claude-native-goal.test.ts`,
//! `core-native-goal.test.ts`, `core-goal-flow-fixes.test.ts`,
//! `core-service-compat.test.ts`). What a finished goal turn looks like belongs
//! to the card; here `goal_turn_ended` stands for "Turn ended".
use tb_core_api::{ActiveRun, RunController};
use tb_engine_api::{GoalStatus, ThreadGoal};
use tb_js::{Deferred, JsError, json};

use super::*;

const OBJECTIVE: &str = "Synthetic native completion condition";

fn active() -> Value {
    json!({ "command": "set", "acknowledged": true, "state": "active", "objective": OBJECTIVE, "verifiedBy": ["command", "query"] })
}

/// `{ ...active, ...changes }`
fn receipt(changes: Value) -> Value {
    let mut receipt = active();
    receipt.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
    receipt
}

fn with_goal(text: &str, goal: Value) -> TurnResponse {
    AdapterResponse { text: text.to_owned(), native_goal: Some(goal), ..AdapterResponse::default() }.into()
}

fn goal_ended(bot: &Bot) -> bool {
    bot.card.options.borrow().as_ref().unwrap().goal_turn_ended
}

type Report = Rc<dyn Fn(Value)>;

#[test]
fn the_card_shows_a_goal_only_after_claude_accepted_it() {
    local(async {
        let bot = Bot::claude();
        let (entered, finish) = (Deferred::<Report>::new(), Deferred::<()>::new());
        let (started, gate) = (entered.clone(), finish.promise());
        bot.answer(move |input| {
            started.resolve(input.on_native_goal.clone().unwrap());
            let gate = gate.clone();
            async move {
                gate.await?;
                Ok(with_goal("Native answer", active()))
            }
        });
        let request = format!("/goal {OBJECTIVE}");
        let turn = async { bot.ask(&request).await };
        let native = async {
            let report = entered.promise().await.unwrap();
            assert!(bot.card.only(&["goal"]).is_empty());
            report(json!({ "state": "accepted", "objective": OBJECTIVE }));
            assert_eq!(bot.card.only(&["goal"]), [format!("goal: {OBJECTIVE}")]);
            finish.resolve(());
        };
        tokio::join!(turn, native);
        assert_eq!(bot.card.only(&["goal"]).last().unwrap(), "goal");
        assert!(goal_ended(&bot));
        // The card does not take the user's text for the goal of the run.
        assert_eq!(bot.cards.borrow()[0].goal_objective, None);
    });
}

#[test]
fn a_rejected_command_never_becomes_a_goal() {
    local(async {
        let bot = Bot::claude();
        bot.answer(|input| {
            let report = input.on_native_goal.unwrap();
            report(json!({ "state": "rejected", "message": "Hooks are restricted" }));
            // An old goal that is still there is not the acceptance of the new one.
            report(json!({ "state": "active", "objective": "Old retained condition" }));
            let rejection = json!({ "reason": "hooks_restricted", "message": "Hooks are restricted" });
            std::future::ready(Ok(with_goal("Hooks are restricted", receipt(json!({ "objective": "Old retained condition", "rejection": rejection })))))
        });
        bot.ask(&format!("/goal {OBJECTIVE}")).await;
        assert!(bot.card.only(&["goal"]).iter().all(|call| call == "goal"), "{:?}", bot.card.calls());
        let last = bot.card.last();
        assert!(last.starts_with("done: Hooks are restricted\n\n") && last.contains("existing native goal is still active"), "{last}");
        assert_eq!(bot.bridge.goals_cleared.get(), 0);
    });
}

#[test]
fn the_end_of_a_goal_turn_claims_no_more_than_its_receipt() {
    let cases = [
        (Some(active()), "goal is still active"),
        (Some(receipt(json!({ "capped": true, "evaluations": 3 }))), "goal is still active"),
        (Some(receipt(json!({ "state": "none" }))), "does not confirm"),
        (Some(receipt(json!({ "state": "unverified" }))), "could not be verified"),
        (None, "could not be verified"),
    ];
    for (receipt, expected) in cases {
        for card in [true, false] {
            let receipt = receipt.clone();
            local(async move {
                let bot = if card { Bot::claude() } else { Bot::claude().without_card() };
                bot.answer(move |_| {
                    let answer = AdapterResponse { text: "Native answer".to_owned(), native_goal: receipt.clone(), ..AdapterResponse::default() };
                    std::future::ready(Ok(answer.into()))
                });
                bot.ask(&format!("/goal {OBJECTIVE}")).await;
                let shown = if card { bot.card.last() } else { bot.channel.texts().join("\n") };
                assert!(shown.contains("Native answer") && shown.contains(expected), "{shown}");
                assert!(!card || goal_ended(&bot));
                assert_eq!(bot.bridge.goals_cleared.get(), 0);
                assert!(bot.obligations().await[0].content().contains(expected));
            });
        }
    }
}

#[test]
fn asking_for_a_goal_or_clearing_it_is_an_ordinary_turn() {
    for (command, receipt) in [
        ("/goal", json!({ "command": "status", "acknowledged": true, "state": "none", "verifiedBy": ["command"] })),
        ("/goal clear", json!({ "command": "clear", "acknowledged": true, "state": "none", "cleared": true, "verifiedBy": ["command"] })),
    ] {
        local(async move {
            let bot = Bot::claude();
            bot.answer(move |input| {
                input.on_native_goal.unwrap()(json!({ "state": "active", "objective": OBJECTIVE }));
                std::future::ready(Ok(with_goal("No goal set", receipt.clone())))
            });
            bot.ask(command).await;
            assert!(!goal_ended(&bot));
            assert!(bot.card.only(&["goal"]).iter().all(|call| call == "goal"), "{:?}", bot.card.calls());
        });
    }
}

#[test]
fn an_ordinary_turn_under_a_goal_shows_its_state() {
    local(async {
        let bot = Bot::claude();
        bot.answer(|_| std::future::ready(Ok(with_goal("Continued answer", receipt(json!({ "command": null }))))));
        bot.ask("Continue the work").await;
        assert!(goal_ended(&bot) && bot.card.last().contains("goal is still active"), "{}", bot.card.last());
        assert_eq!(bot.bridge.goals_cleared.get(), 0);
    });
}

#[test]
fn an_ordinary_turn_without_a_goal_does_not_mention_one() {
    local(async {
        let bot = Bot::claude();
        bot.says("Ordinary answer");
        bot.ask("Ordinary question").await;
        assert_eq!(bot.card.calls(), ["attempt", "done: Ordinary answer"]);
        assert!(!goal_ended(&bot));
    });
}

#[test]
fn a_stop_keeps_the_native_goal_and_says_how_to_clear_it() {
    for card in [true, false] {
        local(async move {
            let bot = if card { Bot::claude() } else { Bot::claude().without_card() };
            bot.answer(|input| async move {
                input.on_native_goal.as_ref().unwrap()(json!({ "state": "accepted", "objective": OBJECTIVE }));
                stream(&input, "Verified partial answer").await;
                Err(JsError::new("stopped by user"))
            });
            bot.ask(&format!("/goal {OBJECTIVE}")).await;
            let shown = if card { bot.card.last() } else { bot.channel.texts().join("\n") };
            assert!(shown.contains("Stopping this turn does not clear") && shown.contains("/goal clear"), "{shown}");
            assert!(!card || shown.starts_with("interrupted: Verified partial answer\n\n"), "{shown}");
            assert_eq!(bot.bridge.goals_cleared.get(), 0);
        });
    }
}

#[test]
fn a_late_report_of_a_finished_turn_changes_nothing() {
    local(async {
        let bot = Bot::claude();
        let kept: Rc<RefCell<Option<Report>>> = Rc::default();
        let slot = kept.clone();
        bot.answer(move |input| {
            slot.replace(input.on_native_goal);
            std::future::ready(Ok(with_goal("First answer", active())))
        });
        bot.says("Ordinary answer");
        bot.ask(&format!("/goal {OBJECTIVE}")).await;
        bot.ask("Ordinary question").await;
        let before = bot.card.calls();
        kept.take().unwrap()(json!({ "state": "accepted", "objective": "Late stale goal" }));
        assert_eq!(bot.card.calls(), before);
        assert!(!goal_ended(&bot));
    });
}

#[test]
fn a_repair_has_its_own_receipt() {
    for (verified, expected) in [(true, "does not confirm"), (false, "could not be verified")] {
        local(async move {
            let bot = Bot::claude();
            let kept: Rc<RefCell<Option<Report>>> = Rc::default();
            let slot = kept.clone();
            bot.answer(move |input| {
                slot.replace(input.on_native_goal);
                let mut answer = metered("Native answer\n[send.batch=/not-a-valid-directive]", json!({ "inputTokens": 10, "outputTokens": 5 }));
                answer.response.native_goal = Some(active());
                std::future::ready(Ok(answer))
            });
            bot.answer(move |_| {
                kept.take().unwrap()(json!({ "state": "accepted", "objective": "Stale attempt objective" }));
                let mut answer = metered("No artifact was available", json!({ "inputTokens": 7, "outputTokens": 3 }));
                answer.response.native_goal = verified.then(|| receipt(json!({ "state": "none" })));
                std::future::ready(Ok(answer))
            });
            bot.ask(&format!("/goal {OBJECTIVE}")).await;
            assert!(!format!("{:?}", bot.card.calls()).contains("Stale attempt objective"));
            let last = bot.card.last();
            assert!(last.contains(expected) && !last.contains("goal is still active"), "{last}");
            let usage = bot.usage().await;
            assert_eq!((usage.total_input_tokens, usage.total_output_tokens), (17.0, 8.0));
        });
    }
}

fn saved(status: &str) -> ThreadGoalResponse {
    let goal: ThreadGoal = serde_json::from_value(json!({
        "threadId": "native-goal-session", "objective": "Original objective", "status": status, "tokenBudget": 1000,
        "tokensUsed": 42, "timeUsedSeconds": 3, "createdAt": 1, "updatedAt": 2
    }))
    .unwrap();
    ThreadGoalResponse { goal: Some(goal), session_id: None }
}

#[test]
fn an_unwatched_goal_is_paused_before_an_ordinary_turn() {
    local(async {
        let bot = Bot::new(json!({ "engine": "codex", "locale": "en" }));
        bot.bridge.goal.replace(Some(saved("active")));
        bot.says("normal reply");
        bot.ask("Question after reconnect").await;
        let updates = bot.bridge.goal_updates.take();
        assert_eq!(updates.len(), 1);
        assert_eq!(
            (updates[0].status, updates[0].automatic, updates[0].scope.session_id.as_deref()),
            (Some(GoalStatus::Paused), true, Some("native-goal-session"))
        );
        assert!(updates[0].objective.is_none() && updates[0].token_budget.is_none());
        assert_eq!((bot.bridge.goals_cleared.get(), bot.bridge.turns()), (0, 1));
        assert!(bot.channel.texts()[0].contains("/goal resume"), "{:?}", bot.channel.texts());
    });
}

#[test]
fn any_other_saved_goal_is_left_alone() {
    for goal in [Some("paused"), Some("blocked"), Some("usageLimited"), Some("budgetLimited"), Some("complete"), None] {
        local(async move {
            let bot = Bot::codex();
            // Without a goal here it cannot even be read, which is no error either.
            bot.bridge.goal.replace(goal.map(saved));
            bot.says("normal reply");
            bot.ask("写个普通回复").await;
            assert_eq!((bot.bridge.goal_updates.borrow().len(), bot.bridge.goals_cleared.get(), bot.bridge.turns()), (0, 0, 1));
            assert_eq!(bot.card.last(), "done: normal reply");
        });
    }
}

/// Engines without a goal that can be paused keep the older rule; Claude's
/// native goal is never touched.
#[test]
fn other_engines_clear_a_saved_goal() {
    for (engine, cleared) in [("kimi", 1), ("claude", 0)] {
        local(async move {
            let bot = Bot::new(json!({ "engine": engine }));
            bot.bridge.goal.replace(Some(saved("active")));
            bot.says("normal reply");
            bot.ask("hello").await;
            assert_eq!((bot.bridge.goals_cleared.get(), bot.bridge.goal_updates.borrow().len()), (cleared, 0), "{engine}");
        });
    }
}

fn pursuit(bot: &Bot, controller: RunController) {
    let run = Rc::new(ActiveRun { abort_controller: controller, ..ActiveRun::default() });
    run.goal_watch.set(true);
    run.has_run_card.set(true);
    bot.runtime.active_runs.set(KEY, run);
}

#[test]
fn a_pursued_goal_keeps_the_conversation_while_a_turn_runs() {
    for goal in [RunController::goal(), RunController::default()] {
        local(async move {
            let bot = Bot::codex();
            // A watched goal is never paused.
            bot.bridge.goal.replace(Some(saved("active")));
            pursuit(&bot, goal.clone());
            let own = goal.signal();
            bot.answer(move |input| {
                assert!(!input.abort_signal.unwrap().same(&own));
                std::future::ready(Ok(said("ordinary answer")))
            });
            assert!(bot.run(message("om_1", "进展如何？")).await.unwrap());
            assert!(!goal.signal().is_aborted() && bot.runtime.active_runs.get(KEY).unwrap().abort_controller.same(&goal));
            assert!(goal.live_concurrent_turn().is_none() && bot.bridge.goal_updates.borrow().is_empty());
            assert_eq!(bot.card.last(), "done: ordinary answer");
        });
    }
}

#[test]
fn a_stop_during_a_pursuit_ends_the_ordinary_turn_first() {
    local(async {
        let bot = Bot::codex();
        let goal = RunController::goal();
        pursuit(&bot, goal.clone());
        let started = Deferred::<()>::new();
        let entered = started.clone();
        bot.answer(move |input| {
            entered.resolve(());
            async move { Err(input.abort_signal.unwrap().cancelled().await) }
        });
        let turn = async { assert!(bot.run(message("om_1", "帮我算一下")).await.unwrap()) };
        let stop = async {
            started.promise().await.unwrap();
            assert!(goal.live_concurrent_turn().is_some());
            // The goal's own card stays the one of the slot.
            assert!(bot.runtime.active_runs.get(KEY).unwrap().split_run_card.borrow().is_none());
            goal.abort();
        };
        tokio::join!(turn, stop);
        assert_eq!((bot.card.last().as_str(), goal.signal().is_aborted()), ("interrupted", false));
        goal.abort();
        assert!(goal.signal().is_aborted());
    });
}

#[test]
fn a_finished_turn_does_not_remove_a_newer_run() {
    local(async {
        let bot = Bot::codex();
        let newer = RunController::default();
        let (runs, run) = (bot.runtime.active_runs.clone(), Rc::new(ActiveRun { abort_controller: newer.clone(), ..ActiveRun::default() }));
        bot.answer(move |_| {
            runs.set(KEY, run.clone());
            std::future::ready(Ok(said("normal answer")))
        });
        assert!(bot.run(message("om_1", "hello")).await.unwrap());
        assert!(bot.runtime.active_runs.get(KEY).unwrap().abort_controller.same(&newer));
    });
}
