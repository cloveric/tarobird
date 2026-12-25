use std::cell::Cell;
use std::rc::Rc;

use tb_core_api::{ActiveRun, QueueCard, QueuePolicy, RECEIPT_DEFERRED_ERROR, RunController};
use tb_js::{Deferred, JsError, json};
use tb_media::message_normalizer::IncomingMessage;

use crate::message_handler::testing::{Fixture, denied, inject_turn, local, message, metadata, settle, sleep, with_image};

const KEY: &str = "lark:oc_chat";
const PREEMPT: QueuePolicy = QueuePolicy { preempt: true, batch_window_ms: 0 };

fn active_run(bot: &Fixture) -> Rc<ActiveRun> {
    let run = Rc::new(ActiveRun::default());
    bot.runtime.active_runs.set(KEY, run.clone());
    run
}

#[test]
fn messages_of_one_conversation_run_in_order() {
    local(async {
        let bot = Fixture::new();
        bot.channel.queue.replace(Some((bot.runtime.clone(), KEY.into())));
        let gate = Deferred::new();
        *bot.gate.borrow_mut() = Some(gate.promise());
        let first = bot.send(message("om_1", "first"));
        settle().await;
        let second = bot.send(message("om_2", "second"));
        settle().await;
        assert_eq!(bot.turn_texts(), ["first"]);
        // The second waits behind active work, so its config is settled at once.
        assert_eq!(*bot.channel.admission.borrow(), [("release", 1), ("release", 1), ("ready", 1)]);
        gate.resolve(());
        assert!(first.await.unwrap() && second.await.unwrap());
        assert_eq!(bot.turn_texts(), ["first", "second"]);
    });
}

#[test]
fn a_message_that_owns_the_slot_starts_at_once() {
    local(async {
        let bot = Fixture::new();
        let _busy = bot.occupy(KEY).await;
        bot.channel.owns_slot.set(true);
        assert!(bot.send(with_image(message("om_1", "hello"), "k1")).await.unwrap());
        assert_eq!(bot.turns.borrow().len(), 1);
        assert_eq!(*bot.channel.admission.borrow(), [("release", 0)]);
        assert!(bot.runtime.pending_batches.is_empty());
    });
}

#[test]
fn the_queue_goes_on_after_a_failed_turn() {
    local(async {
        let bot = Fixture::new();
        let ran = Rc::new(Cell::new(0));
        let count = ran.clone();
        inject_turn(move |_, message| {
            count.set(count.get() + 1);
            Box::pin(async move { if message.text == "first" { Err(JsError::new("engine failed")) } else { Ok(true) } })
        });
        let (first, second) = (bot.send(message("om_1", "first")), bot.send(message("om_2", "second")));
        assert_eq!(first.await.unwrap_err().message(), "engine failed");
        assert!(second.await.unwrap());
        assert_eq!(ran.get(), 2);
    });
}

#[test]
fn a_waiting_message_shows_one_card_with_its_own_cancel() {
    local(async {
        let bot = Fixture::new();
        let busy = bot.occupy(KEY).await;
        let first = bot.send(message("om_1", "first"));
        sleep(100).await;
        let queued = [first, bot.send(message("om_2", "second"))];
        sleep(9_000).await;
        assert!(bot.channel.cards().is_empty());
        sleep(1_100).await;
        let cards = bot.channel.cards();
        assert_eq!(cards.len(), 2);
        for (card, id) in cards.iter().zip(["om_1", "om_2"]) {
            assert_eq!(card["appQueue"]["taskId"], json!(id));
            let action = &card["body"]["elements"][1]["behaviors"][0]["value"];
            assert_eq!((&action["cctb_lark"], &action["conversationKey"], &action["taskId"]), (&json!("stop"), &json!(KEY), &json!(id)));
        }
        assert_eq!(bot.channel.sent.borrow()[0].options.reply_to.as_deref(), Some("om_1"));
        let waiting = bot.event("engine.lock.waiting | waiting for Lark conversation queue");
        assert_eq!(metadata(&waiting, "reason"), json!("conversation_queue"));
        assert!(metadata(&waiting, "waitedMs").is_i64());
        assert!(bot.runtime.queue_cards.get("om_1").unwrap().handle.is_some());
        assert_eq!(bot.runtime.queue_cards.len(), 2);
        assert!(!bot.runtime.queue_cards.has(KEY));
        busy.resolve(());
        for waiting in queued {
            assert!(waiting.await.unwrap());
        }
    });
}

#[test]
fn a_cancelled_task_does_not_show_its_card_again() {
    local(async {
        let bot = Fixture::new();
        let _busy = bot.occupy(KEY).await;
        let _queued = bot.send(message("om_1", "first"));
        settle().await;
        bot.runtime.cancelled_queue_task_ids.borrow_mut().insert("om_1".into());
        sleep(11_000).await;
        assert!(bot.channel.cards().is_empty());
        assert_eq!(bot.events_of("om_1"), ["input.received | accepted"]);
    });
}

#[test]
fn an_existing_card_is_updated_or_replaced() {
    local(async {
        for refused in [false, true] {
            let bot = Fixture::new();
            let _busy = bot.occupy(KEY).await;
            bot.channel.refuse_updates.set(refused);
            bot.runtime.queue_cards.set("om_1", QueueCard { message_id: "om_old".into(), handle: None, on_cancelled: None });
            let _queued = bot.send(message("om_1", "first"));
            sleep(11_000).await;
            let card = bot.runtime.queue_cards.get("om_1").unwrap().message_id;
            if refused {
                assert_eq!((bot.channel.recalled.borrow().as_slice(), card.as_str()), (["om_old".to_owned()].as_slice(), "om_sent_1"));
            } else {
                assert_eq!((bot.channel.updates.borrow().len(), card.as_str()), (1, "om_old"));
                assert!(bot.channel.sent.borrow().is_empty() && bot.channel.recalled.borrow().is_empty());
            }
        }
    });
}

#[test]
fn a_card_that_arrives_after_the_task_started_is_recalled() {
    local(async {
        // The first card, an update of it, and a plain card after a refused one.
        for case in 0..3 {
            let bot = Fixture::new();
            let (busy, hold) = (bot.occupy(KEY).await, Deferred::new());
            if case == 1 {
                bot.runtime.queue_cards.set("om_1", QueueCard { message_id: "om_old".into(), handle: None, on_cancelled: None });
                *bot.channel.hold_update.borrow_mut() = Some(hold.promise());
            } else {
                bot.channel.refuse_cards.set(case / 2);
                *bot.channel.hold_card.borrow_mut() = Some(hold.promise());
            }
            let queued = bot.send(message("om_1", "first"));
            sleep(11_000).await;
            busy.resolve(());
            assert!(queued.await.unwrap());
            hold.resolve(());
            settle().await;
            assert_eq!(*bot.channel.recalled.borrow(), [if case == 1 { "om_old" } else { "om_sent_1" }], "case {case}");
            assert!(bot.runtime.queue_cards.is_empty());
        }
    });
}

#[test]
fn without_cards_the_wait_is_told_as_text() {
    local(async {
        let bot = Fixture::new();
        let _busy = bot.occupy(KEY).await;
        bot.channel.refuse_cards.set(2);
        let _queued = bot.send(message("om_1", "first"));
        sleep(11_000).await;
        let texts = bot.channel.texts();
        assert!(texts.len() == 1 && texts[0].contains("这条消息已排队"), "{texts:?}");
        assert!(!texts[0].contains("sk-test1234567890abcdef"));
        assert!(bot.runtime.queue_cards.is_empty());
    });
}

#[test]
fn a_card_that_cannot_be_delivered_is_recorded() {
    local(async {
        let bot = Fixture::new();
        let _busy = bot.occupy(KEY).await;
        bot.channel.offline.set(true);
        let _queued = bot.send(message("om_1", "first"));
        sleep(11_000).await;
        let failed = bot.event("engine.event.delivery_failed | error | gateway_stopped");
        assert_eq!((metadata(&failed, "eventType"), metadata(&failed, "phase")), (json!("engine.lock.waiting"), json!("queue")));
    });
}

#[test]
fn a_retiring_worker_shows_no_wait_and_defers_the_task() {
    local(async {
        let bot = Fixture::new();
        let busy = bot.occupy(KEY).await;
        let queued = bot.send(message("om_1", "first"));
        settle().await;
        bot.channel.defers.set(true);
        sleep(11_000).await;
        assert!(bot.channel.cards().is_empty());
        bot.runtime.queue_cards.set("om_1", QueueCard { message_id: "om_card".into(), handle: None, on_cancelled: None });
        busy.resolve(());
        assert!(queued.await.unwrap_err().is(RECEIPT_DEFERRED_ERROR));
        assert_eq!(*bot.channel.recalled.borrow(), ["om_card"]);
        assert!(bot.runtime.queue_cards.is_empty() && bot.turns.borrow().is_empty());
        assert_eq!(bot.events_of("om_1").last().unwrap(), "turn.completed | skipped | deferred pending worker restart");
    });
}

#[test]
fn a_skipped_task_says_so_once() {
    local(async {
        for (config, expected) in [("{}", "已跳过排队中的任务。"), (r#"{ "locale": "en" }"#, "Queued task skipped.")] {
            for (has_card, refused) in [(false, false), (true, false), (true, true)] {
                let bot = Fixture::new();
                bot.state.write("config.json", config);
                let busy = bot.occupy(KEY).await;
                bot.channel.refuse_updates.set(refused);
                let queued = bot.send(message("om_1", "first"));
                settle().await;
                if has_card {
                    bot.runtime.queue_cards.set("om_1", QueueCard { message_id: "om_card".into(), handle: None, on_cancelled: None });
                }
                assert!(bot.runtime.chat_queue.cancel(KEY, "om_1"));
                busy.resolve(());
                assert!(queued.await.unwrap());
                assert!(bot.turns.borrow().is_empty() && bot.runtime.queue_cards.is_empty());
                assert_eq!(*bot.channel.outcomes.borrow(), [json!({ "outcome": "cancelled" })]);
                assert_eq!(metadata(&bot.event("turn.completed | skipped | queued turn skipped"), "phase"), json!("queue"));
                if has_card && !refused {
                    let updates = bot.channel.updates.borrow();
                    assert_eq!((updates[0].0.as_str(), &updates[0].1["appQueue"]["state"]), ("om_card", &json!("skipped")));
                    assert_eq!(updates[0].1["body"]["elements"][0]["content"], json!(expected));
                    assert!(bot.channel.sent.borrow().is_empty());
                } else {
                    assert_eq!(bot.channel.texts(), [expected]);
                }
            }
        }
    });
}

#[test]
fn a_task_cancelled_from_its_card_ends_silently() {
    local(async {
        let bot = Fixture::new();
        let busy = bot.occupy(KEY).await;
        let queued = bot.send(message("om_1", "first"));
        settle().await;
        bot.runtime.queue_cards.set("om_1", QueueCard { message_id: "om_card".into(), handle: None, on_cancelled: None });
        bot.runtime.cancelled_queue_task_ids.borrow_mut().insert("om_1".into());
        bot.runtime.chat_queue.cancel(KEY, "om_1");
        busy.resolve(());
        assert!(queued.await.unwrap());
        assert_eq!(bot.events_of("om_1").last().unwrap(), "turn.completed | skipped | queued turn cancelled by user");
        assert!(bot.channel.sent.borrow().is_empty() && bot.channel.updates.borrow().is_empty());
        assert!(bot.runtime.queue_cards.is_empty() && bot.runtime.cancelled_queue_task_ids.borrow().is_empty());
        assert_eq!(*bot.channel.outcomes.borrow(), [json!({ "outcome": "cancelled" })]);
    });
}

#[test]
fn an_explicit_preempt_policy_replaces_the_active_turn() {
    local(async {
        let bot = Fixture::with_policy(PREEMPT);
        let run = active_run(&bot);
        let busy = bot.occupy(KEY).await;
        let waiting = bot.send(message("om_q", "/q later"));
        settle().await;
        assert!(!run.abort_controller.signal().is_aborted());
        let replacing = bot.send(message("om_1", "replace the active run"));
        settle().await;
        assert!(run.abort_controller.signal().is_aborted());
        busy.resolve(());
        assert!(waiting.await.unwrap() && replacing.await.unwrap());
        assert_eq!(bot.turn_texts(), ["replace the active run"]);
    });
}

#[test]
fn by_default_nothing_is_replaced() {
    local(async {
        let bot = Fixture::new();
        assert_eq!(bot.runtime.queue_policy, QueuePolicy { preempt: false, batch_window_ms: 0 });
        let run = active_run(&bot);
        assert!(bot.send(message("om_1", "hello")).await.unwrap());
        assert!(!run.abort_controller.signal().is_aborted());
    });
}

#[test]
fn preemption_spares_goals_strangers_paused_queues_and_later_tasks() {
    local(async {
        // A goal pursuit survives ordinary traffic; the turn beside it does not.
        let bot = Fixture::with_policy(PREEMPT);
        let goal = Rc::new(ActiveRun { abort_controller: RunController::goal(), goal_watch: Cell::new(true), ..ActiveRun::default() });
        bot.runtime.active_runs.set(KEY, goal.clone());
        assert!(bot.send(message("om_1", "hello")).await.unwrap());
        let beside = Rc::new(ActiveRun::default());
        goal.abort_controller.attach_concurrent_turn(&beside);
        assert!(bot.send(message("om_2", "hello")).await.unwrap());
        assert!(beside.abort_controller.signal().is_aborted() && !goal.abort_controller.signal().is_aborted());

        // Access is checked before anything is aborted. The first check admits
        // the message, the second belongs to the preemption.
        let bot = Fixture::with_policy(PREEMPT);
        let (run, asked) = (active_run(&bot), Rc::new(Cell::new(0)));
        *bot.bridge.access.borrow_mut() = Some(Rc::new(move |_| {
            asked.set(asked.get() + 1);
            let decision = if asked.get() == 2 { denied(None) } else { tb_core_api::AccessDecision::Allow };
            Box::pin(async move { Ok(decision) })
        }));
        assert!(bot.send(message("om_1", "hello")).await.unwrap());
        assert!(!run.abort_controller.signal().is_aborted() && bot.channel.sent.borrow().is_empty());

        // Tasks that arrive during that check stay, and so does a paused queue.
        let bot = Fixture::with_policy(PREEMPT);
        let (busy, gate, asked) = (bot.occupy(KEY).await, Deferred::<()>::new(), Rc::new(Cell::new(0)));
        let _before = bot.send(message("om_before", "/q before"));
        settle().await;
        let opens = gate.promise();
        *bot.bridge.access.borrow_mut() = Some(Rc::new(move |_| {
            asked.set(asked.get() + 1);
            let wait = (asked.get() == 2).then(|| opens.clone());
            Box::pin(async move {
                if let Some(wait) = wait {
                    wait.await?;
                }
                Ok(tb_core_api::AccessDecision::Allow)
            })
        }));
        let replacing = bot.send(message("om_1", "replace"));
        settle().await;
        let later = bot.send(message("om_later", "/q later"));
        settle().await;
        gate.resolve(());
        settle().await;
        busy.resolve(());
        assert!(later.await.unwrap() && replacing.await.unwrap());
        assert_eq!(bot.turn_texts(), ["later", "replace"]);

        let bot = Fixture::with_policy(PREEMPT);
        let (run, pause) = (active_run(&bot), bot.runtime.chat_queue.pause(KEY).unwrap());
        let waiting = bot.send(message("om_1", "hello"));
        settle().await;
        assert!(!run.abort_controller.signal().is_aborted() && bot.turns.borrow().is_empty());
        pause.release();
        assert!(waiting.await.unwrap());
    });
}

#[test]
fn an_explicitly_queued_message_loses_only_its_prefix() {
    local(async {
        for (sent, expected) in [
            ("/q 干完当前的再做这个任务", "干完当前的再做这个任务"),
            ("/queue later", "later"),
            ("/Q\n多行\n内容", "\n多行\n内容"),
            ("/q price $$100 and $& and $`", "price $$100 and $& and $`"),
            ("/q@tarocub_bot 排在后面再做", "排在后面再做"),
        ] {
            let bot = Fixture::new();
            active_run(&bot);
            assert!(bot.send(message("om_1", sent)).await.unwrap());
            assert_eq!(bot.turn_texts(), [expected]);
        }
    });
}

#[test]
fn an_explicitly_queued_message_never_joins_a_batch_or_preempts() {
    local(async {
        let bot = Fixture::with_policy(QueuePolicy { preempt: true, batch_window_ms: 10_000 });
        let run = active_run(&bot);
        assert!(bot.send(message("om_1", "/q 干完当前的再做这个")).await.unwrap());
        assert!(bot.runtime.pending_batches.is_empty() && !run.abort_controller.signal().is_aborted());
        assert_eq!(bot.turn_texts(), ["干完当前的再做这个"]);
    });
}

#[test]
fn the_queue_command_alone_explains_itself() {
    local(async {
        let bot = Fixture::new();
        assert!(bot.send(message("om_1", "/q")).await.unwrap());
        assert!(bot.channel.texts()[0].contains("/q <"));
        assert_eq!(bot.events_of("om_1").last().unwrap(), "command.handled | success | /q");
        bot.state.write("config.json", r#"{ "locale": "en" }"#);
        assert!(bot.send(message("om_2", "/queue ")).await.unwrap());
        assert!(bot.channel.texts()[1].starts_with("Usage: /q <message>"));
        assert!(bot.turns.borrow().is_empty());
    });
}

#[test]
fn an_explicitly_queued_message_and_a_quote_go_behind_a_parked_burst() {
    local(async {
        for quoted in [false, true] {
            let bot = Fixture::new();
            bot.channel.messages.borrow_mut().insert("om_quoted".into(), r#"{"text":"被引用的内容"}"#.into());
            let burst = bot.send(with_image(message("om_img", "先看这张图"), "k1"));
            settle().await;
            assert_eq!(bot.runtime.pending_batches.len(), 1);
            let next = if quoted {
                IncomingMessage { reply_to_message_id: Some("om_quoted".into()), ..message("om_next", "这段什么意思") }
            } else {
                message("om_next", "/q 这段什么意思")
            };
            let next = bot.send(next);
            assert!(burst.await.unwrap() && next.await.unwrap());
            assert_eq!(bot.turn_texts(), ["先看这张图\n\n[image:k1]", "这段什么意思"]);
            let notices = bot.channel.texts();
            let expected: &[&str] = if quoted { &[] } else { &["已先提交上一批附件；这条消息已紧接着排队。"] };
            assert_eq!(notices, expected);
        }
    });
}

#[test]
fn a_flushed_burst_keeps_a_card_of_its_own() {
    local(async {
        let bot = Fixture::new();
        let busy = bot.occupy(KEY).await;
        let burst = bot.send(with_image(message("om_wait_img", "先看图"), "k1"));
        settle().await;
        let queued = bot.send(message("om_wait_q", "/q 再回答"));
        sleep(11_000).await;
        let mut tasks: Vec<_> = bot.channel.cards().iter().map(|card| card["appQueue"]["taskId"].to_string()).collect();
        tasks.sort();
        assert_eq!(tasks, [r#""om_wait_img""#, r#""om_wait_q""#]);
        busy.resolve(());
        assert!(burst.await.unwrap() && queued.await.unwrap());
    });
}
