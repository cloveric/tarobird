//! Turns that do not end with an answer: failures, stops, time limits, usage
//! and budget (`core-service-compat.test.ts`, `core-service-shared-rules.test.ts`,
//! `failed-turn-usage.test.ts`, `claude-review-core.test.ts`).
use tb_core_api::{QueueCard, RECEIPT_DEFERRED_ERROR};
use tb_engine_api::NativeInputObserver;
use tb_engine_api::errors::{Incomplete, cancellation_unconfirmed, incomplete, native_input_unsent, with_failed_turn_usage};
use tb_engine_kit::turn_cancellation::{app_user_stop_reason, teamwork_stop_reason};
use tb_js::{AbortController, Deferred, JsError, json};
use tb_state::usage_store::TurnUsage;

use super::*;

/// The engine works until the turn is stopped.
fn works_until_stopped(bot: &Bot) -> Promise<()> {
    let started = Deferred::<()>::new();
    let entered = started.clone();
    bot.answer(move |input| {
        entered.resolve(());
        async move { Err(input.abort_signal.unwrap().cancelled().await) }
    });
    started.promise()
}

/// `/stop` for this conversation.
fn stop(bot: &Bot) {
    bot.runtime.active_runs.get(KEY).unwrap().abort_controller.abort_with(app_user_stop_reason());
}

#[test]
fn local_command_stop_uses_the_engine_termination() {
    for command in ["/compact", "/ultrareview check", "/context"] {
        for (error, cancelled) in [(None, true), (Some(tb_engine_api::errors::stop_too_late()), false), (Some(cancellation_unconfirmed(None, None)), false)] {
            local(async move {
                let bot = Bot::new(json!({ "engine": "claude" }));
                let entered = Deferred::<()>::new();
                let started = entered.promise();
                bot.answer(move |input| {
                    entered.resolve(());
                    let error = error.clone();
                    async move {
                        let reason = input.abort_signal.unwrap().cancelled().await;
                        Err(error.unwrap_or(reason))
                    }
                });
                tokio::join!(bot.ask(command), async {
                    started.await.unwrap();
                    stop(&bot)
                });
                let (outcome, end) = if cancelled { ("cancelled", "interrupted") } else { ("failed", "error") };
                assert_eq!(bot.outcomes(), [json!({ "outcome": outcome })], "{command}");
                assert!(bot.logged(json!({ "type": "turn.completed", "outcome": end })));
                assert_eq!(bot.channel.texts().last().is_some_and(|text| text == "已停止。"), cancelled);
                assert!(bot.runtime.active_runs.get(KEY).is_none());
                assert!(bot.obligations().await.is_empty());
            });
        }
    }
}

#[test]
fn details_of_an_engine_error_stay_out_of_the_chat() {
    for card in [true, false] {
        local(async move {
            let bot = if card { Bot::codex() } else { Bot::codex().without_card() };
            bot.fails(JsError::new("/Users/tester/.cctb/bot/engine exploded"));
            bot.ask("hello").await;
            let shown = if card { bot.card.last() } else { bot.channel.texts().join("\n") };
            assert!(shown.contains("引擎运行失败") && !shown.contains("/Users/tester") && !shown.contains("engine exploded"), "{shown}");
            // Only one of them says it.
            assert_eq!(bot.channel.sent.borrow().len(), usize::from(!card));
            assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "error" })));
            assert_eq!((bot.outcomes(), bot.obligations().await.len()), (vec![json!({ "outcome": "failed" })], 0));
        });
    }
}

#[test]
fn a_silent_engine_ends_as_an_idle_timeout() {
    for card in [true, false] {
        local(async move {
            let bot = if card { Bot::codex() } else { Bot::codex().without_card() };
            bot.fails(JsError::new("Codex app-server turn became inactive after 15 minutes"));
            bot.ask("do a long task").await;
            assert_eq!(bot.outcomes(), [json!({ "outcome": "inactivity_timeout", "limitMinutes": 15 })]);
            assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "idle_timeout" })));
            if card {
                assert_eq!((bot.card.last().as_str(), bot.channel.texts().len()), ("idle: 15", 0));
            } else {
                assert!(bot.channel.texts()[0].contains("15 分钟无响应"), "{:?}", bot.channel.texts());
            }
        });
    }
}

#[test]
fn a_turn_over_its_time_limit_says_so() {
    local(async {
        let bot = Bot::codex();
        bot.fails(JsError::new("Codex turn timed out after 30 minutes"));
        bot.ask("do a long task").await;
        assert_eq!(bot.card.last(), "limit: 30");
        assert_eq!(bot.outcomes(), [json!({ "outcome": "runtime_limit", "limitMinutes": 30 })]);
        assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "runtime_limit" })));
    });
}

#[test]
fn a_stop_is_an_interruption_and_not_an_error() {
    for (config, request, note) in [
        (json!({ "engine": "codex" }), "first", None),
        (json!({ "engine": "antigravity", "antigravityRuntime": "acp" }), "/swarm research", Some("已停止当前 Swarm，并结束所有运行中的 worker。")),
        (
            json!({ "engine": "antigravity", "antigravityRuntime": "acp", "locale": "en" }),
            "/swarm research",
            Some("Stopped the active swarm and ended all running workers."),
        ),
    ] {
        for card in [true, false] {
            let config = config.clone();
            local(async move {
                let bot = if card { Bot::new(config) } else { Bot::new(config).without_card() };
                let started = works_until_stopped(&bot);
                let turn = async { bot.ask(request).await };
                let stops = async {
                    started.await.unwrap();
                    let run = bot.runtime.active_runs.get(KEY).unwrap();
                    // `/stop` relies on the card to show that it worked.
                    assert_eq!((run.has_run_card.get(), run.source_message_id.borrow().as_deref()), (card, Some("om_1")));
                    stop(&bot);
                };
                tokio::join!(turn, stops);
                assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "interrupted" })));
                assert!(!bot.logged(json!({ "type": "turn.completed", "outcome": "error" })));
                assert_eq!((bot.bridge.turns(), bot.outcomes()), (1, vec![json!({ "outcome": "cancelled" })]));
                if card {
                    let shown = note.map_or("interrupted".to_owned(), |note| format!("interrupted: {note}"));
                    assert_eq!((bot.card.last(), bot.channel.texts().len()), (shown, 0));
                } else {
                    assert_eq!(bot.channel.texts(), [note.unwrap_or("已停止。")]);
                }
            });
        }
    }
}

/// A partial answer keeps its place above what the stop leaves behind.
#[test]
fn a_stopped_swarm_keeps_its_partial_answer() {
    local(async {
        let bot = Bot::new(json!({ "engine": "antigravity", "antigravityRuntime": "acp", "locale": "en" }));
        bot.answer(|input| async move {
            stream(&input, "Two of three workers are done.").await;
            Err(JsError::new("Task was stopped by user"))
        });
        bot.ask("/swarm research").await;
        assert_eq!(bot.card.last(), "interrupted: Two of three workers are done.\n\nStopped the active swarm and ended all running workers.");
    });
}

#[test]
fn an_unconfirmed_stop_of_teamwork_is_reported_as_such() {
    local(async {
        let bot = Bot::codex();
        let controller = AbortController::new();
        let task = controller.clone();
        bot.answer(move |_| {
            task.abort_with(teamwork_stop_reason());
            std::future::ready(Err(cancellation_unconfirmed(None, None)))
        });
        let input = IncomingMessage { teamwork_controller: Some(controller), bot_source: Some(json!({ "botId": "other" })), ..message("om_1", "work") };
        assert!(bot.run(input).await.unwrap());
        assert_eq!(bot.outcomes(), [json!({ "outcome": "failed", "cancellationUnconfirmed": true })]);
        assert!(bot.card.last().starts_with("failed: "));
    });
}

/// The task was stopped while its answer arrived: nothing is delivered.
#[test]
fn an_answer_for_a_stopped_task_is_dropped() {
    local(async {
        let bot = Bot::codex();
        let controller = AbortController::new();
        let task = controller.clone();
        bot.answer(move |_| {
            task.abort_with(teamwork_stop_reason());
            std::future::ready(Ok(said("too late")))
        });
        let input = IncomingMessage { teamwork_controller: Some(controller), bot_source: Some(json!({ "botId": "other" })), ..message("om_1", "work") };
        assert!(bot.run(input).await.unwrap());
        assert_eq!((bot.card.last().as_str(), bot.outcomes(), bot.obligations().await.len()), ("interrupted", vec![json!({ "outcome": "cancelled" })], 0));
    });
}

#[test]
fn an_input_the_engine_did_not_take_settles_silently() {
    for (reason, card) in [("not_admitted", "discarded: not admitted"), ("withdrawn", "discarded: withdrawn")] {
        local(async move {
            let bot = Bot::claude();
            bot.answer(move |input| {
                assert!(input.native_review_admission && input.native_input.is_some_and(|input| input.id == "native-input"));
                std::future::ready(Err(native_input_unsent(reason)))
            });
            let observer = NativeInputObserver { id: "native-input".to_owned(), on_progress: Rc::new(|_| {}) };
            let input = IncomingMessage { native_review_admission: true, native_input: Some(observer), ..message("om_1", "hello") };
            assert!(bot.run(input).await.unwrap());
            assert_eq!((bot.bridge.turns(), bot.card.last().as_str()), (1, card));
            // No delivery-repair turn, generic failure text, or phantom active reply.
            assert_eq!((bot.channel.texts().len(), bot.runtime.active_runs.get(KEY).is_none()), (0, true));
            assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "interrupted", "detail": format!("native_input_{reason}") })));
        });
    }
}

/// The engine had not started: the replacement worker runs the same input.
#[test]
fn a_deferred_turn_goes_back_to_its_receipt() {
    local(async {
        let bot = Bot::codex();
        bot.fails(receipt_deferred());
        let error = bot.run(message("om_1", "hello")).await.unwrap_err();
        assert!(error.is(RECEIPT_DEFERRED_ERROR));
        assert_eq!(bot.card.last(), "discarded: not admitted");
        assert_eq!((bot.channel.texts().len(), bot.outcomes().len(), bot.runtime.active_runs.get(KEY).is_none()), (0, 0, true));
        assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "skipped", "detail": "deferred pending worker restart" })));
    });
}

#[test]
fn a_retiring_worker_takes_no_new_input() {
    local(async {
        let bot = Bot::codex();
        bot.channel.defers.set(true);
        bot.runtime.queue_cards.set("om_1", QueueCard { message_id: "card_queued".to_owned(), handle: None, on_cancelled: None });
        let error = bot.run(message("om_1", "hello")).await.unwrap_err();
        assert!(error.is(RECEIPT_DEFERRED_ERROR));
        assert_eq!((bot.bridge.turns(), bot.cards.borrow().len(), bot.channel.recalled.borrow().clone()), (0, 0, vec!["card_queued".to_owned()]));
    });
}

/// Billed model calls count even when the turn fails after them.
#[test]
fn usage_of_a_failed_turn_is_recorded_once() {
    let billed = json!({ "inputTokens": 4, "outputTokens": 102, "cachedTokens": 40335, "costUsd": 0.00829 });
    let nothing = json!({ "inputTokens": 0, "outputTokens": 0, "cachedTokens": 0, "costUsd": 0 });
    for (usage, requests) in [(Some(billed), 1.0), (Some(nothing), 0.0), (None, 0.0)] {
        local(async move {
            let bot = Bot::new(json!({ "engine": "pi", "locale": "en" }));
            let usage = usage.map(|usage| serde_json::from_value(usage).unwrap());
            bot.fails(with_failed_turn_usage(incomplete("Pi exited before the turn finished", Incomplete::INTERRUPTED), usage.as_ref()));
            bot.ask("hello").await;
            let recorded = bot.usage().await;
            assert_eq!(recorded.request_count, requests);
            let totals = (recorded.total_input_tokens, recorded.total_output_tokens, recorded.total_cached_tokens);
            assert_eq!(totals, if requests > 0.0 { (4.0, 102.0, 40335.0) } else { (0.0, 0.0, 0.0) });
            assert!((recorded.total_cost_usd - 0.00829 * requests).abs() < 1e-8);
        });
    }
}

#[test]
fn an_exhausted_budget_stops_the_turn_before_the_engine() {
    local(async {
        let bot = Bot::new(json!({ "engine": "codex", "budgetUsd": 1, "locale": "en" }));
        let spent = TurnUsage { input_tokens: 1.0, output_tokens: 1.0, cost_usd: Some(1.5), ..TurnUsage::default() };
        UsageStore::new(&bot.state_dir()).record(spent).await.unwrap();
        bot.ask("hello").await;
        assert_eq!((bot.bridge.turns(), bot.cards.borrow().len(), bot.outcomes()), (0, 0, vec![json!({ "outcome": "failed" })]));
        assert!(bot.channel.texts()[0].contains("$1.5000 used of $1.00"), "{:?}", bot.channel.texts());
        assert!(bot.logged(
            json!({ "type": "turn.completed", "outcome": "noop", "detail": "budget exhausted", "metadata": { "phase": "budget", "totalCostUsd": 1.5 } })
        ));
    });
}

#[test]
fn a_failed_download_names_the_file_problem_without_its_path() {
    for (locale, text) in
        [("zh", "错误：文件处理失败，请换一个文件或缩小文件后重试。"), ("en", "Error: file processing failed. Try a smaller or different file.")]
    {
        local(async move {
            let bot = Bot::new(json!({ "engine": "codex", "locale": locale }));
            bot.channel.download_fails.replace(Some(JsError::new(format!("/private/tmp/{}/download failed", bot.state_dir()))));
            assert!(bot.run(super::media::with_file(message("om_1", "see file"), "file", "note.txt")).await.unwrap());
            assert_eq!((bot.bridge.turns(), bot.channel.texts()), (0, vec![text.to_owned()]));
            assert!(bot.runtime.active_runs.get(KEY).is_none());
            assert_eq!(bot.outcomes(), [json!({ "outcome": "failed" })]);
            assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "error", "metadata": { "phase": "prepare" } })));
        });
    }
}

/// Whoever waits for the turn may go; the turn does not.
#[test]
fn a_turn_ends_on_its_own_when_nobody_waits_for_it() {
    local(async {
        let bot = Bot::codex();
        let (started, finish) = (Deferred::<()>::new(), Deferred::<()>::new());
        let (entered, gate) = (started.clone(), finish.promise());
        bot.answer(move |_| {
            entered.resolve(());
            let gate = gate.clone();
            async move {
                gate.await?;
                Ok(said("the answer"))
            }
        });
        tokio::select! {
            _ = bot.run(message("om_1", "hello")) => panic!("the engine still works"),
            _ = started.promise() => {}
        }
        assert!(bot.runtime.active_runs.get(KEY).is_some());
        finish.resolve(());
        while bot.runtime.active_runs.get(KEY).is_some() {
            settle().await;
        }
        assert_eq!((bot.card.last().as_str(), bot.obligations().await[0].state()), ("done: the answer", "delivered"));
    });
}
