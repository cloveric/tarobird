use std::cell::Cell;
use std::rc::Rc;

use tb_core_api::{AccessDecision, QueuePolicy, RECEIPT_DEFERRED_ERROR};
use tb_js::{JsError, json};
use tb_media::message_normalizer::IncomingMessage;

use crate::message_handler::batch::announces_upcoming_core_attachment;
use crate::message_handler::testing::{Fixture, group_message, inject_turn, local, message, metadata, settle, sleep, with_image};

const TEXT_BATCHES: QueuePolicy = QueuePolicy { preempt: false, batch_window_ms: 150 };

fn sources(bot: &Fixture) -> Vec<(String, String)> {
    let turns = bot.turns.borrow();
    let of = |attachment: &tb_media::message_normalizer::NormalizedAttachment| {
        (attachment.source_message_id.clone().unwrap_or_default(), attachment.file_key.clone())
    };
    turns.iter().flat_map(|turn| turn.attachments.iter().map(of)).collect()
}

fn pair(source: &str, key: &str) -> (String, String) {
    (source.into(), key.into())
}

#[test]
fn several_images_and_their_caption_are_one_turn() {
    local(async {
        let bot = Fixture::new();
        let burst = [
            bot.send(with_image(message("om_img1", ""), "key_1")),
            bot.send(with_image(message("om_img2", ""), "key_2")),
            bot.send(message("om_cap", "对比这两张图")),
        ];
        for waiting in burst {
            assert!(waiting.await.unwrap());
        }
        assert_eq!(bot.turn_texts(), ["对比这两张图\n\n[image:key_1]\n[image:key_2]"]);
        assert_eq!(sources(&bot), [pair("om_img1", "key_1"), pair("om_img2", "key_2")]);
        let turn = bot.turns.borrow()[0].clone();
        assert!(turn.history_input_merged);
        assert_eq!(turn.message_id, "om_cap");
        assert_eq!(turn.asr_routing_text.as_deref(), Some("[image:key_1]\n[image:key_2]\n对比这两张图"));
        // Earlier members end here; the turn itself reports for the newest.
        for id in ["om_img1", "om_img2"] {
            assert_eq!(bot.events_of(id), ["input.received | accepted", "command.handled | success | batch-merged"]);
        }
        assert_eq!(metadata(&bot.event("command.handled | success | batch-merged"), "mergedInto"), json!("om_cap"));
        assert_eq!(bot.events_of("om_cap"), ["input.received | accepted"]);
    });
}

#[test]
fn texts_of_a_batch_are_numbered_only_when_there_are_several() {
    local(async {
        let bot = Fixture::new();
        let burst = [bot.send(with_image(message("om_1", "看这张图"), "k1")), bot.send(message("om_2", "顺便算下尺寸"))];
        for waiting in burst {
            assert!(waiting.await.unwrap());
        }
        assert_eq!(bot.turn_texts(), ["#1\n看这张图\n\n#2\n顺便算下尺寸\n\n[image:k1]"]);
    });
}

#[test]
fn a_lone_image_waits_only_for_the_quiet_window() {
    local(async {
        let bot = Fixture::new();
        bot.channel.queue.replace(Some((bot.runtime.clone(), "lark:oc_chat".into())));
        let image = bot.send(with_image(message("om_1", ""), "k1"));
        sleep(450).await;
        assert!(bot.turns.borrow().is_empty());
        // Ingress opens again as soon as the message is part of the batch.
        assert_eq!(*bot.channel.admission.borrow(), [("release", 0), ("ready", 0)]);
        let second = bot.send(with_image(message("om_2", ""), "k2"));
        sleep(450).await;
        assert!(bot.turns.borrow().is_empty(), "every join opens a new window");
        sleep(100).await;
        assert!(image.is_settled() && second.is_settled());
        assert_eq!(bot.turns.borrow().len(), 1);
        assert!(!bot.turns.borrow()[0].attachments.is_empty() && bot.runtime.pending_batches.is_empty());
    });
}

#[test]
fn an_announced_image_is_waited_for() {
    local(async {
        let bot = Fixture::new();
        let instruction = bot.send(message("om_instruction", "我发你个图，帮我把名字抠出来，背景要透明"));
        sleep(14_000).await;
        assert!(bot.runtime.pending_batches.get("lark:oc_chat").unwrap().awaiting_attachment.get());
        let image = bot.send(with_image(message("om_signature", ""), "key_signature"));
        sleep(550).await;
        assert!(instruction.is_settled() && image.is_settled());
        assert_eq!(bot.turn_texts(), ["我发你个图，帮我把名字抠出来，背景要透明\n\n[image:key_signature]"]);
        assert_eq!(sources(&bot), [pair("om_signature", "key_signature")]);
    });
}

#[test]
fn an_announced_image_that_never_comes_does_not_hold_the_request() {
    local(async {
        let bot = Fixture::new();
        let turn = bot.send(message("om_1", "我稍后发一个文件，请帮我检查"));
        sleep(14_900).await;
        assert!(bot.turns.borrow().is_empty());
        sleep(200).await;
        assert!(turn.await.unwrap());
        assert_eq!(bot.turns.borrow().len(), 1);
        assert!(!bot.turns.borrow()[0].history_input_merged && bot.runtime.pending_batches.is_empty());
    });
}

#[test]
fn an_announcement_can_follow_the_first_image() {
    local(async {
        let bot = Fixture::new();
        let image = bot.send(with_image(message("om_1", ""), "k1"));
        settle().await;
        let more = bot.send(message("om_2", "我再发一张图"));
        sleep(10_000).await;
        assert!(bot.turns.borrow().is_empty());
        let last = bot.send(with_image(message("om_3", ""), "k2"));
        for waiting in [image, more, last] {
            assert!(waiting.await.unwrap());
        }
        assert_eq!(bot.turn_texts(), ["我再发一张图\n\n[image:k1]\n[image:k2]"]);
    });
}

#[test]
fn talk_about_other_attachments_is_not_held() {
    for text in [
        "我刚发的截图是什么意思",
        "我昨天发你的图片看了吗",
        "我之前发的文件还在吗",
        "我要发给客户的文档帮我润色一下",
        "我发的表格第三列不对",
        "马上帮我看下我发的文件",
        "接着分析我发的截图",
        "一会儿我发的截图你对比下上面那张",
        "稍后发的文件记得汇总",
        "我先发的那张截图和后面的有啥区别",
        "我发给你的文件打不开",
        "我再发一遍文件你还是打不开吗",
        "",
        " \n ",
        "Did you get the file I sent?",
    ] {
        assert!(!announces_upcoming_core_attachment(text), "{text}");
    }
}

#[test]
fn a_group_attachment_without_a_mention_belongs_to_who_announced_it() {
    local(async {
        for (sender, accepted) in [("ou_user", true), ("ou_other", false)] {
            let bot = Fixture { require_mention: Some(true), ..Fixture::new() };
            let instruction = bot.send(group_message("om_instruction", "我待会发你截图，帮我看看哪里错了", true));
            settle().await;
            let image = IncomingMessage { sender_id: sender.into(), ..with_image(group_message("om_image", "", false), "key_image") };
            assert_eq!(bot.send(image).await.unwrap(), accepted);
            assert!(instruction.await.unwrap());
            assert_eq!(bot.turns.borrow().len(), 1);
            assert_eq!(bot.turns.borrow()[0].attachments.len(), usize::from(accepted));
        }
        // Without an announcement nobody waits for it.
        let bot = Fixture { require_mention: Some(true), ..Fixture::new() };
        let first = bot.send(with_image(group_message("om_1", "看图", true), "k1"));
        settle().await;
        assert!(!bot.send(with_image(group_message("om_2", "", false), "k2")).await.unwrap());
        assert!(first.await.unwrap());
    });
}

#[test]
fn another_senders_message_stays_out_of_a_burst() {
    local(async {
        let bot = Fixture { require_mention: Some(false), ..Fixture::new() };
        let image = bot.send(with_image(group_message("om_1", "", false), "k1"));
        settle().await;
        let other = bot.send(IncomingMessage { sender_id: "ou_other".into(), ..group_message("om_2", "我说句别的", false) });
        assert!(other.await.unwrap());
        assert_eq!((bot.turn_texts(), bot.runtime.pending_batches.len()), (vec!["我说句别的".to_owned()], 1));
        assert!(image.await.unwrap());
        assert_eq!(bot.turn_texts()[1], "[image:k1]");
    });
}

#[test]
fn slash_commands_do_not_join_a_burst() {
    local(async {
        let bot = Fixture::new();
        let image = bot.send(with_image(message("om_1", ""), "k1"));
        settle().await;
        assert!(bot.send(message("om_2", "/status")).await.unwrap());
        assert_eq!(bot.turn_texts(), ["/status"]);
        assert!(image.await.unwrap());
    });
}

#[test]
fn texts_in_quick_succession_are_one_turn_where_that_is_switched_on() {
    local(async {
        let bot = Fixture::with_policy(TEXT_BATCHES);
        let (first, second) = (bot.send(message("om_1", "first dense message")), bot.send(message("om_2", "second dense message")));
        assert!(first.await.unwrap() && second.await.unwrap());
        assert_eq!(bot.turn_texts(), ["#1\nfirst dense message\n\n#2\nsecond dense message"]);
        assert!(bot.turns.borrow()[0].history_input_merged);
        // Never in groups, where the texts may come from different people.
        let bot = Fixture { require_mention: Some(false), ..Fixture::with_policy(TEXT_BATCHES) };
        let (first, second) = (bot.send(group_message("om_1", "one", false)), bot.send(group_message("om_2", "two", false)));
        assert!(first.await.unwrap() && second.await.unwrap());
        assert_eq!(bot.turn_texts(), ["one", "two"]);
    });
}

#[test]
fn only_the_newest_message_of_a_failed_batch_reports_the_error() {
    local(async {
        let bot = Fixture::with_policy(TEXT_BATCHES);
        inject_turn(|_, _| Box::pin(async { Err(JsError::new("boom-access")) }));
        let (first, second) = (bot.send(message("om_1", "first")), bot.send(message("om_2", "second")));
        assert!(first.await.unwrap());
        assert_eq!(second.await.unwrap_err().message(), "boom-access");
        assert_eq!(metadata(&bot.event("command.handled | error | batch-merged"), "mergedInto"), json!("om_2"));
        assert_eq!(bot.bridge.checks.borrow().len(), 2);
    });
}

#[test]
fn a_failed_access_check_before_a_preemption_reports_once_too() {
    local(async {
        let bot = Fixture::with_policy(QueuePolicy { preempt: true, batch_window_ms: 150 });
        let busy = bot.occupy("lark:oc_chat").await;
        let waiting = bot.send(message("om_0", "/q waits"));
        settle().await;
        let checks = Rc::new(Cell::new(0));
        *bot.bridge.access.borrow_mut() = Some(Rc::new(move |_| {
            checks.set(checks.get() + 1);
            let fails = checks.get() > 2;
            Box::pin(async move { if fails { Err(JsError::new("boom-access")) } else { Ok(AccessDecision::Allow) } })
        }));
        let (first, second) = (bot.send(message("om_1", "first")), bot.send(message("om_2", "second")));
        assert!(first.await.unwrap());
        assert_eq!(second.await.unwrap_err().message(), "boom-access");
        busy.resolve(());
        assert!(waiting.await.unwrap());
        assert_eq!(bot.turn_texts(), ["waits"]);
    });
}

#[test]
fn a_deferred_batch_rolls_back_every_message() {
    local(async {
        // Deferred when the window closes, and when an explicit flush runs.
        for flushed in [false, true] {
            let bot = Fixture::new();
            let busy = bot.occupy("lark:oc_chat").await;
            let burst = [bot.send(with_image(message("om_1", ""), "k1")), bot.send(with_image(message("om_2", ""), "k2"))];
            settle().await;
            let next = flushed.then(|| bot.send(message("om_3", "/q next")));
            settle().await;
            bot.channel.defers.set(true);
            busy.resolve(());
            for waiting in burst.into_iter().chain(next) {
                assert!(waiting.await.unwrap_err().is(RECEIPT_DEFERRED_ERROR));
            }
            assert_eq!(bot.events_of("om_1").last().unwrap(), "command.handled | skipped | batch-merged");
            assert_eq!(bot.events_of("om_2").last().unwrap(), "turn.completed | skipped | deferred pending worker restart");
            assert!(bot.turns.borrow().is_empty());
        }
    });
}
