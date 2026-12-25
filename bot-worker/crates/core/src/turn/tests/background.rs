//! What the engine reports besides its answer: background tasks, questions,
//! waits (`core-service-compat.test.ts`, `core-delivery-ledger-integration.test.ts`).
use tb_core_api::{ApprovalInput, ContinuationAnchor};
use tb_engine_api::{ApprovalDecision, ApprovalRequest, Engine, Locale, SteeringApplication};
use tb_js::{Deferred, bail, json};
use tb_media::turn_lock::BridgeTurnLockWaitEvent;
use tb_media::turn_pool::TurnPoolWaitEvent;
use tb_state::file_mutex::WaitReason;

use super::*;
use tb_delivery::approval_hook::set_request_core_approval;

fn finished(changes: Value) -> Value {
    let mut event = json!({ "type": "task_notification", "status": "completed" });
    event.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
    event
}

/// A turn whose engine reports this event before it answers.
async fn turn_with(bot: &Bot, event: Value) {
    bot.answer(move |input| {
        let event = event.clone();
        async move {
            report(&input, event).await;
            Ok(said("任务已启动。"))
        }
    });
    bot.ask("跑一个后台任务").await;
}

#[test]
fn the_result_of_a_background_task_is_a_card_of_its_own() {
    for (locale, header) in [("zh", "**后台任务完成**"), ("en", "**Background task completed**")] {
        local(async move {
            let bot = Bot::new(json!({ "engine": "codex", "locale": locale }));
            turn_with(&bot, finished(json!({ "text": "后台命令已经完成。", "taskId": "task-1" }))).await;
            let cards = bot.channel.cards();
            assert!(cards.len() == 1 && cards[0].contains(header) && cards[0].contains("后台命令已经完成。"), "{cards:?}");
            assert_eq!(bot.channel.sent.borrow()[0].2.reply_to.as_deref(), Some("om_1"));
            assert!(bot.channel.texts().is_empty());
            assert_eq!(bot.card.last(), "done: 任务已启动。");
            assert!(bot.logged(
                json!({ "type": "engine.event", "channel": "gateway", "conversationKey": KEY, "detail": "task_notification", "metadata": { "textChars": 9 } })
            ));
            // It is as durable as the answer.
            let rows = bot.obligations().await;
            assert!(
                rows.len() == 2 && rows.iter().all(|row| row.state() == "delivered") && rows.iter().any(|row| row.content().contains("后台命令已经完成。"))
            );
        });
    }
}

#[test]
fn a_stopped_task_is_not_called_completed() {
    local(async {
        let bot = Bot::codex();
        let text = "No completion record was found for this background shell command from the previous session.";
        bot.answer(move |input| async move {
            report(&input, finished(json!({ "status": "stopped", "origin": "unattributed", "text": text }))).await;
            Ok(said("好的。"))
        });
        let input = IncomingMessage { thread_id: Some("omt_report".to_owned()), ..group_message("om_1", "国内ETF份额日频历史哪里可以查到") };
        assert!(bot.run(input).await.unwrap());
        let cards = bot.channel.cards();
        assert!(cards.len() == 1 && cards[0].contains("**后台任务已停止**") && !cards[0].contains("后台任务完成"), "{cards:?}");
        // A task of an earlier session answers no message of this one.
        assert_eq!(bot.channel.sent.borrow()[0].2, SendOptions { reply_to: None, reply_in_thread: false });
    });
}

#[test]
fn a_suppressed_task_is_only_logged() {
    local(async {
        let bot = Bot::codex();
        turn_with(&bot, finished(json!({ "taskId": "bash-first", "status": "failed", "text": "INTERNAL_RETRY_FAILURE", "suppressUserDelivery": true }))).await;
        let obligations = bot.obligations().await.len();
        assert_eq!((bot.channel.sent.borrow().len(), bot.card.events.borrow().len(), obligations), (0, 0, 1));
        assert!(bot.logged(json!({ "type": "engine.event", "detail": "task_notification", "metadata": { "taskId": "bash-first", "status": "failed", "userDeliverySuppressed": true } })));
    });
}

#[test]
fn a_task_that_ends_the_turn_is_not_reported_twice() {
    local(async {
        let bot = Bot::codex();
        turn_with(&bot, finished(json!({ "text": "# 审计完成\n\n完整报告。", "settlesCurrentTurn": true }))).await;
        let obligations = bot.obligations().await.len();
        assert_eq!((bot.channel.sent.borrow().len(), bot.card.events.borrow().len(), obligations), (0, 1, 1));
    });
}

#[test]
fn a_task_that_returns_a_file_block_sends_the_file() {
    local(async {
        let bot = Bot::codex();
        turn_with(&bot, finished(json!({ "text": "```file:report.md\n# Report\n\nAll clear.\n```" }))).await;
        assert_eq!(bot.channel.media(), [("file", Some("report.md".to_owned()), "# Report\n\nAll clear.\n".to_owned())]);
        let said = format!("{:?}{:?}", bot.channel.texts(), bot.channel.cards());
        assert!(!said.contains("file:report.md"), "{said}");
    });
}

#[test]
fn a_task_whose_card_is_refused_arrives_as_text_without_directives() {
    local(async {
        let bot = Bot::codex();
        let file = bot.dir.write("workspace/report.txt", "report body");
        bot.channel.refuse(|input| matches!(input, SendInput::Card(_)));
        turn_with(&bot, finished(json!({ "text": format!("报告已生成。\n[send-file:{file}]") }))).await;
        assert_eq!(bot.channel.files(), ["report.txt"]);
        let texts = bot.channel.texts().join("\n");
        assert!(texts.contains("报告已生成。") && !texts.contains("[send-file:"), "{texts}");
        assert!(bot.obligations().await.iter().all(|row| row.state() == "delivered"));
    });
}

#[test]
fn a_task_result_that_cannot_be_sent_stays_an_obligation() {
    local(async {
        let bot = Bot::codex();
        bot.channel.refuse(|_| true);
        turn_with(&bot, finished(json!({ "text": "report ready" }))).await;
        let rows = bot.obligations().await;
        let (task, answer): (Vec<_>, Vec<_>) = rows.iter().partition(|row| row.content().contains("report ready"));
        assert_eq!((task[0].state(), answer[0].state()), ("failed", "delivered"));
        assert!(bot.logged(json!({ "type": "engine.event.delivery_failed", "outcome": "error", "metadata": { "eventType": "task_notification" } })));
        assert_eq!(bot.outcomes(), [json!({ "outcome": "completed" })]);
    });
}

/// The engine keeps the callback for hours: a result after the turn arrives.
#[test]
fn a_task_may_finish_long_after_its_turn() {
    local(async {
        let bot = Bot::codex();
        let kept: Rc<RefCell<Option<TurnInput>>> = Rc::default();
        let slot = kept.clone();
        bot.answer(move |input| {
            slot.replace(Some(input));
            std::future::ready(Ok(said("任务已启动。")))
        });
        bot.ask("跑一个后台任务").await;
        let input = kept.take().unwrap();
        report(&input, finished(json!({ "text": "后台命令已经完成。" }))).await;
        assert_eq!((bot.channel.cards().len(), bot.obligations().await.len()), (1, 2));
    });
}

#[test]
fn waits_of_more_than_a_moment_are_explained() {
    local(async {
        let bot = Bot::codex();
        bot.answer(|input| async move {
            assert_eq!(input.turn_pool_wait_notify_after_ms, Some(10_000));
            let wait = BridgeTurnLockWaitEvent {
                session_id: "codex-thread-1".to_owned(),
                waited_ms: 10_250,
                reason: WaitReason::FileLock,
                lock_path: "/tmp/tarocub-turn-locks/test.lock".to_owned(),
            };
            input.on_turn_lock_wait.unwrap()(wait).await.unwrap();
            for waited in [999, 10_250] {
                input.on_turn_lock_acquired.as_ref().unwrap()(waited).await.unwrap();
            }
            input.on_turn_pool_wait.unwrap()(TurnPoolWaitEvent { waited_ms: 12_000, active_count: 2, max_active: 2 }).await.unwrap();
            Ok(said("done"))
        });
        bot.ask("do work").await;
        let texts = bot.channel.texts();
        assert!(texts.len() == 2 && texts[0].contains("排队") && texts[1].contains("AI worker"), "{texts:?}");
        assert!(bot.channel.sent.borrow().iter().all(|(_, _, options)| options.reply_to.as_deref() == Some("om_1")));
        assert!(bot.logged(json!({
            "type": "engine.lock.waiting", "conversationKey": KEY,
            "metadata": { "sessionId": "codex-thread-1", "waitedMs": 10_250, "reason": "file_lock", "sourceChatId": CHAT, "messageId": "om_1" }
        })));
        assert!(bot.logged(json!({
            "type": "engine.lock.waiting", "detail": "waiting for shared AI worker capacity",
            "metadata": { "waitedMs": 12_000, "activeCount": 2, "maxActive": 2, "reason": "turn_pool" }
        })));
        let acquired: Vec<_> =
            bot.timeline().into_iter().filter(|event| event["detail"] == "engine.lock.acquired").map(|event| event["metadata"]["waitedMs"].clone()).collect();
        assert_eq!(acquired, [json!(10_250)]);
    });
}

/// Shows every question of an engine and never gets an answer, or fails.
fn question_cards(shown: bool) -> Rc<RefCell<Vec<ApprovalInput>>> {
    let questions: Rc<RefCell<Vec<ApprovalInput>>> = Rc::default();
    let log = questions.clone();
    set_request_core_approval(Some(Rc::new(move |input: ApprovalInput| {
        if !shown {
            return Box::pin(async { bail!("send failed") });
        }
        input.on_presented.as_ref().unwrap()(Some("card_question"));
        log.borrow_mut().push(input);
        Box::pin(std::future::pending())
    })));
    questions
}

fn question(options: &[&str]) -> Value {
    json!({
        "type": "user_input_request", "toolName": "request_user_input_async", "requestId": "question-1", "sessionId": "codex-thread-1",
        "toolInput": { "questions": [{ "title": "这套 8 张系列图文用哪种风格？", "options": options }] }
    })
}

#[test]
fn a_question_without_a_reply_is_a_card_to_choose_from() {
    local(async {
        let (bot, questions) = (Bot::codex(), question_cards(true));
        let options = ["高精度手绘科技科普（推荐）", "编辑插画水彩／现代绘本", "日式精致插画／马克笔"];
        turn_with(&bot, question(&options)).await;
        let asked = questions.take().pop().unwrap();
        let text = asked.request.tool_input.to_string();
        assert!(options.iter().chain(&["这套 8 张系列图文用哪种风格？"]).all(|expected| text.contains(expected)), "{text}");
        assert_eq!((asked.chat_id.as_str(), asked.conversation_key.as_deref(), asked.group), (CHAT, Some(KEY), Some(false)));
        assert_eq!((asked.reply_to.as_deref(), asked.reply_in_thread, asked.locale), (Some("om_1"), false, Some(Locale::Zh)));
        let source = asked.async_question.unwrap();
        assert_eq!((source.native_request_id.as_deref(), source.native_session_id.as_deref()), (Some("question-1"), Some("codex-thread-1")));
        // This engine takes no message into a running turn.
        assert!(source.answer_active_turn.is_none() && !source.is_current_turn.unwrap()());
        assert_eq!(bot.card.last(), "done: 任务已启动。");
    });
}

#[test]
fn a_question_that_cannot_be_shown_is_logged_and_the_turn_goes_on() {
    local(async {
        let (bot, _) = (Bot::codex(), question_cards(false));
        turn_with(&bot, question(&["A", "B"])).await;
        assert!(bot.logged(json!({
            "type": "engine.event.delivery_failed", "outcome": "error", "metadata": { "eventType": "user_input_request", "requestId": "question-1" }
        })));
        assert_eq!(bot.card.last(), "done: 任务已启动。");
    });
}

/// The answer of the user goes into the running turn; the run card continues
/// below it when the engine has taken it.
#[test]
fn an_answered_question_steers_the_running_turn() {
    for reports_adoption in [true, false] {
        local(async move {
            let (bot, questions) = (Bot::codex(), question_cards(true));
            bot.bridge.steers.set(true);
            bot.bridge.reports_adoption.set(reports_adoption);
            let (asked, finish) = (Deferred::<()>::new(), Deferred::<()>::new());
            let (shown, gate) = (asked.clone(), finish.promise());
            bot.answer(move |input| {
                let (shown, gate) = (shown.clone(), gate.clone());
                async move {
                    report(&input, question(&["A", "B"])).await;
                    shown.resolve(());
                    gate.await?;
                    Ok(said("done"))
                }
            });
            let turn = async { bot.ask("make a picture").await };
            let user = async {
                asked.promise().await.unwrap();
                let source = questions.take().pop().unwrap().async_question.unwrap();
                assert!(source.is_current_turn.unwrap()());
                let answer = source.answer_active_turn.unwrap();
                let anchor = ContinuationAnchor { after_action_id: Some("receipt-1".to_owned()), ..ContinuationAnchor::default() };
                assert!(answer("A".to_owned(), Some(anchor)).await.unwrap());
                let steered = bot.bridge.steered.take().pop().unwrap();
                assert_eq!((steered.text.as_str(), steered.scope.conversation_key.as_deref()), ("A", Some(KEY)));
                assert!(steered.throw_on_error && steered.is_current_turn.unwrap()());
                if reports_adoption {
                    assert_eq!(bot.card.only(&["split"]).len(), 0);
                    steered.on_outcome.unwrap()(SteeringApplication::Applied { via: "fold".to_owned() }, Some(true));
                    settle().await;
                }
                assert_eq!(bot.card.only(&["split"]), ["split: receipt-1"]);
                finish.resolve(());
                answer
            };
            let ((), answer) = tokio::join!(turn, user);
            // The turn is over: its question no longer reaches any engine.
            assert!(!answer("B".to_owned(), None).await.unwrap());
            assert!(bot.bridge.steered.borrow().is_empty());
        });
    }
}

#[test]
fn an_approval_shows_that_the_run_waits() {
    for (tool, phase, split) in [("Bash", "WaitingApproval", false), ("AskUserQuestion", "WaitingAnswer", true)] {
        local(async move {
            let mut bot = Bot::claude();
            let asked: Rc<RefCell<Vec<ApprovalInput>>> = Rc::default();
            let (log, card) = (asked.clone(), bot.card.clone());
            bot.hooks.request_approval = Some(Rc::new(move |input: ApprovalInput| {
                assert_eq!(card.last(), format!("phase: {phase}"));
                input.on_submitted.as_ref().unwrap()(Some("receipt-1"));
                log.borrow_mut().push(input);
                Box::pin(async { Ok(ApprovalDecision::Allow { session: false, updated_input: None, on_answer_progress: None }) })
            }));
            bot.answer(move |input| async move {
                let request = ApprovalRequest {
                    engine: Engine::Claude,
                    tool_name: tool.to_owned(),
                    tool_input: json!({}),
                    worker_name: None,
                    cwd: None,
                    session_id: None,
                    abort_signal: None,
                    permission_suggestions: None,
                    approval_scopes: None,
                    supports_answer_progress: false,
                };
                input.on_approval_request.unwrap()(request).await?;
                Ok(said("done"))
            });
            bot.ask("work").await;
            let input = asked.borrow_mut().pop().unwrap();
            assert_eq!((input.chat_id.as_str(), input.conversation_key.as_deref(), input.reply_to.as_deref()), (CHAT, Some(KEY), Some("om_1")));
            let working: Vec<String> =
                [format!("phase: {phase}")].into_iter().chain(split.then(|| "split: receipt-1".to_owned())).chain(["phase: Working".to_owned()]).collect();
            assert_eq!(bot.card.only(&["phase", "split"]), working);
        });
    }
}
