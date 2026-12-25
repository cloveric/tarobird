use tb_core_api::{Channel, QueueCard};
use tb_delivery::delivery::reply_options;
use tb_engine_api::{AdapterUsage, Locale};
use tb_js::{Value, json};
use tb_media::message_normalizer::{IncomingMessage, NormalizedBridgeMessage, ResourceDescriptor, normalize_core_message};

use crate::message_handler::testing::{Fixture, local, message};
use crate::shared_turn::{claude_goal_receipt_text, is_whole_response_file_block_text, merge_core_turn_usage, transition_queued_core_card_to_started};

fn with_file(kind: &str, name: &str, mime: Option<&str>, recording: Option<bool>) -> NormalizedBridgeMessage {
    let resource = ResourceDescriptor {
        kind: kind.into(),
        file_key: Some("fk_1".into()),
        file_name: Some(name.into()),
        mime: mime.map(str::to_owned),
        recording,
        ..Default::default()
    };
    normalize_core_message(IncomingMessage { resources: vec![resource], ..message("om_1", "处理附件") }, false).unwrap()
}

#[test]
fn a_started_card_says_what_is_being_prepared() {
    local(async {
        let media = "已结束排队，正在转写音视频（包含下载准备）；完成后会自动交给模型继续处理。";
        let files = "已结束排队，正在读取附件；完成后会自动继续处理。";
        for (message, expected) in [
            (with_file("file", "meeting.m4a", Some("audio/mp4"), None), files),
            (with_file("audio", "meeting.m4a", None, None), files),
            (with_file("audio", "meeting.m4a", None, Some(false)), files),
            (with_file("audio", "any.webm", None, Some(true)), media),
            (with_file("video", "clip", None, None), media),
            (with_file("file", "clip.mp4", Some("video/mp4"), None), media),
            (with_file("file", "clip.mp4", Some("Audio/mp4"), None), files),
            (normalize_core_message(message("om_1", "hello"), false).unwrap(), "已结束排队，当前任务已经开始处理。"),
        ] {
            let bot = Fixture::new();
            let channel: Channel = bot.channel.clone();
            transition_queued_core_card_to_started(&channel, &bot.runtime, &message, Locale::Zh).await;
            assert!(bot.channel.updates.borrow().is_empty(), "no queued card, nothing to change");
            bot.runtime.queue_cards.set("om_1", QueueCard { message_id: "om_card".into(), handle: None, on_cancelled: None });
            transition_queued_core_card_to_started(&channel, &bot.runtime, &message, Locale::Zh).await;
            let updates = bot.channel.updates.borrow().clone();
            assert_eq!(updates[0].1["body"]["elements"][0]["content"], json!(expected));
            assert_eq!(updates[0].1["appQueue"]["state"], json!("started"));
            assert!(bot.runtime.queue_cards.has("om_1"), "the run card takes it over");
        }
    });
}

#[test]
fn a_queued_card_that_cannot_change_is_removed() {
    local(async {
        let bot = Fixture::new();
        bot.channel.refuse_updates.set(true);
        bot.runtime.queue_cards.set("om_1", QueueCard { message_id: "om_card".into(), handle: None, on_cancelled: None });
        let channel: Channel = bot.channel.clone();
        let message = normalize_core_message(message("om_1", "hello"), false).unwrap();
        transition_queued_core_card_to_started(&channel, &bot.runtime, &message, Locale::Zh).await;
        assert!(bot.runtime.queue_cards.is_empty());
        assert_eq!(*bot.channel.recalled.borrow(), ["om_card"]);
    });
}

#[test]
fn usage_of_two_attempts_is_added_up() {
    let usage =
        |input, cached, cost| Some(AdapterUsage { input_tokens: input, output_tokens: 1, cached_tokens: cached, cost_usd: cost, ..AdapterUsage::default() });
    assert_eq!(merge_core_turn_usage(None, usage(1, None, None)), usage(1, None, None));
    assert_eq!(merge_core_turn_usage(usage(1, None, None), None), usage(1, None, None));
    let sum = merge_core_turn_usage(usage(1, None, Some(0.5)), usage(2, Some(3), None)).unwrap();
    assert_eq!((sum.input_tokens, sum.output_tokens, sum.cached_tokens, sum.cost_usd), (3, 2, Some(3), Some(0.5)));
    let sum = merge_core_turn_usage(usage(1, None, None), usage(2, None, None)).unwrap();
    assert_eq!((sum.cached_tokens, sum.cost_usd), (None, None));
}

#[test]
fn a_file_block_counts_only_alone_and_with_content() {
    assert!(is_whole_response_file_block_text("\n```file:a.md\ntext\n```\n"));
    for text in ["```file:a.md\n```", "```file: \nx\n```", "intro\n```file:a.md\ntext\n```", "```file:a.md\nx\n``` outro", "plain"] {
        assert!(!is_whole_response_file_block_text(text), "{text}");
    }
}

#[test]
fn the_goal_receipt_says_only_what_claude_confirmed() {
    let text = |receipt: Value| claude_goal_receipt_text(Some(&receipt), Locale::Zh);
    assert_eq!(text(json!({ "state": "active", "rejection": "x" })), "Claude 未受理这个目标。原有目标仍保留。可用 /goal 查询原生状态。");
    assert_eq!(text(json!({ "state": "none", "rejection": "x" })), "Claude 未受理这个目标。可用 /goal 查询原生状态。");
    assert!(text(json!({ "state": "active", "capped": true })).contains("目标检查次数限制"));
    assert!(text(json!({ "state": "active" })).starts_with("本轮已结束；"));
    assert_eq!(text(json!({ "state": "none", "cleared": true })), "Claude 已确认清除目标。");
    assert!(text(json!({ "state": "none" })).contains("不代表已确认达成"));
    assert_eq!(claude_goal_receipt_text(None, Locale::Zh), "尚未核实原生目标状态，可用 /goal 查询。");
}

#[test]
fn options_need_a_message_to_reply_to() {
    assert_eq!(reply_options(None, true), Default::default());
    assert_eq!(reply_options(Some(""), true), Default::default());
    let options = reply_options(Some("om_1"), true);
    assert_eq!((options.reply_to.as_deref(), options.reply_in_thread), (Some("om_1"), true));
}
