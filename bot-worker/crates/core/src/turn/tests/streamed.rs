//! Answers the engine streamed before it failed, and answers that repeat an
//! older one (`core-service-compat.test.ts`).
use tb_engine_api::errors::{TURN_CANCELLED, native_input_unsent, with_failed_turn_usage};
use tb_js::{JsError, json};
use tb_state::delivery_obligation_store::{DeliveryChannel, DeliveryObligationInput, mark_delivery_delivered, record_delivery_obligation};

use super::*;

fn interrupted_stream() -> JsError {
    JsError::new("The stream was interrupted. Please continue the task you were working on.")
}

#[test]
fn files_streamed_before_an_interruption_are_delivered() {
    for (request, detail) in [("图给我看看", "delivery_followup_partial_recovered"), ("生成一张新封面", "streamed_artifact_partial_recovered")] {
        local(async move {
            let bot = Bot::codex();
            let image = bot.dir.write("workspace/recovered-cover.png", "image bytes");
            bot.answer(move |input| {
                let directive = format!("[send-image:{image}]");
                async move {
                    stream(&input, "P1 封面（本轮补发）\n").await;
                    stream(&input, &directive).await;
                    let usage = serde_json::from_value(json!({ "inputTokens": 4, "outputTokens": 9 })).unwrap();
                    Err(with_failed_turn_usage(interrupted_stream(), Some(&usage)))
                }
            });
            bot.ask(request).await;
            assert_eq!(bot.channel.media(), [("image", None, "image bytes".to_owned())]);
            let last = bot.card.last();
            assert!(last.starts_with("partial: P1 封面（本轮补发） / ") && !last.contains("continue the task"), "{last}");
            assert!(bot.logged(json!({ "type": "engine.event", "outcome": "recovered", "detail": detail, "metadata": { "artifactCount": 1 } })));
            assert!(bot.logged(json!({
                "type": "turn.completed", "outcome": "partial", "detail": "engine interrupted after recoverable artifact response",
                "metadata": { "recoveredEnginePartial": true }
            })));
            assert_eq!(bot.outcomes(), [json!({ "outcome": "failed" })]);
            // The usage of the failed call is recorded once, with the answer.
            let usage = bot.usage().await;
            assert_eq!((usage.total_input_tokens, usage.total_output_tokens, usage.request_count), (4.0, 9.0, 1.0));
        });
    }
}

#[test]
fn pictures_of_a_streamed_batch_are_delivered_when_the_engine_fails_later() {
    local(async {
        let bot = Bot::codex();
        let (first, second) = (bot.dir.write("workspace/01-cover.png", "first image"), bot.dir.write("workspace/02-detail.png", "second image"));
        bot.answer(move |input| {
            let files = json!([{ "path": first, "caption": "P1 封面" }, { "path": second, "caption": "P2 内页" }]);
            let directive = format!("```tool-call\n{}\n```", json!({ "name": "send.batch", "payload": { "files": files } }));
            async move {
                stream(&input, &directive).await;
                Err(JsError::new("API error (attempt 1): UNAVAILABLE (code 503): No capacity available for model"))
            }
        });
        bot.ask("生成两张图").await;
        let sent: Vec<_> = bot.channel.media().into_iter().map(|(kind, _, content)| (kind, content)).collect();
        assert_eq!(sent, [("image", "first image".to_owned()), ("image", "second image".to_owned())]);
        assert!(bot.logged(json!({ "type": "engine.event", "outcome": "recovered", "detail": "streamed_artifact_partial_recovered" })));
        assert!(bot.logged(json!({ "type": "file.accepted", "metadata": { "kind": "image" } })));
    });
}

/// A stop, a cancelled turn and an input that was never sent are not failures
/// to recover from.
#[test]
fn streamed_files_are_not_delivered_after_a_stop() {
    let stops = [
        (JsError::new("Task was stopped by user"), "interrupted"),
        (JsError::class(&[TURN_CANCELLED], "cancelled"), "interrupted"),
        (native_input_unsent("withdrawn"), "discarded: withdrawn"),
    ];
    for (error, ends) in stops {
        local(async move {
            let bot = Bot::codex();
            let image = bot.dir.write("workspace/stopped-cover.png", "image bytes");
            bot.answer(move |input| {
                let (directive, error) = (format!("[send-image:{image}]"), error.clone());
                async move {
                    stream(&input, &directive).await;
                    Err(error)
                }
            });
            bot.ask("图呢").await;
            assert_eq!((bot.channel.media().len(), bot.card.last().as_str()), (0, ends));
            assert!(!bot.logged(json!({ "outcome": "recovered" })));
            assert_eq!(bot.outcomes(), [json!({ "outcome": "cancelled" })]);
        });
    }
}

#[test]
fn a_streamed_answer_without_files_or_with_a_refused_one_stays_a_failure() {
    for directive in ["", "\n[send-image:/not/in/the/workspace.png]"] {
        local(async move {
            let bot = Bot::codex();
            bot.answer(move |input| async move {
                stream(&input, &format!("Half an answer{directive}")).await;
                Err(interrupted_stream())
            });
            bot.ask("生成一张新封面").await;
            assert!(bot.card.last().starts_with("failed: "), "{}", bot.card.last());
            assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "partial" })));
            assert!(!bot.logged(json!({ "outcome": "recovered" })));
            assert_eq!((bot.outcomes(), bot.obligations().await.len()), (vec![json!({ "outcome": "failed" })], 0));
        });
    }
}

/// Files of the attempt that the engine gave up are not delivered.
#[test]
fn an_engine_retry_starts_the_copy_of_the_stream_again() {
    local(async {
        let bot = Bot::codex();
        let (old, new) = (bot.dir.write("workspace/old.txt", "old"), bot.dir.write("workspace/new.txt", "new"));
        bot.answer(move |input| {
            let (old, new) = (format!("[send-file:{old}]"), format!("[send-file:{new}]"));
            async move {
                stream(&input, &old).await;
                report(&input, json!({ "type": "engine_retry", "status": "retrying", "attempt": 1, "reason": "connection", "delayMs": 0 })).await;
                stream(&input, &new).await;
                Err(interrupted_stream())
            }
        });
        bot.ask("生成报告").await;
        assert_eq!(bot.channel.files(), ["new.txt"]);
        // One attempt for the turn, one for the engine's own retry.
        assert_eq!(bot.card.only(&["attempt"]).len(), 2);
    });
}

const PREVIOUS: &str = "可以，这版更像微信一点，但抓手还在：第一，保留核心结论；第二，补充执行步骤；第三，明确下一步负责人。";
const SHORT: &str = "可以，这版更像微信一点，但抓手还在。";

async fn delivered_before(bot: &Bot) {
    let input = DeliveryObligationInput {
        channel: DeliveryChannel::Lark,
        chat_id: CHAT.to_owned(),
        conversation_key: Some(KEY.to_owned()),
        reply_to: Some("om_previous".to_owned()),
        reply_in_thread: None,
        content: PREVIOUS.to_owned(),
        allow_large_content: false,
    };
    let id = record_delivery_obligation(&bot.state_dir(), input).await.unwrap();
    mark_delivery_delivered(&bot.state_dir(), &id).await;
}

#[test]
fn a_short_answer_that_repeats_the_last_one_is_noted_but_not_repeated() {
    for (tool, noted) in [("WebSearch", true), ("Write", false)] {
        local(async move {
            let bot = Bot::codex();
            delivered_before(&bot).await;
            bot.answer(move |input| async move {
                report(&input, json!({ "type": "tool_use", "toolName": tool, "toolUseId": "tool-1", "toolInput": { "file_path": "/tmp/result.txt" } })).await;
                report(&input, json!({ "type": "tool_result", "toolName": tool, "toolUseId": "tool-1", "output": "results" })).await;
                report(&input, json!({ "type": "result", "text": SHORT })).await;
                Ok(said(SHORT))
            });
            bot.ask("请只复述上一条的第一句话").await;
            assert_eq!((bot.bridge.turns(), bot.card.last()), (1, format!("done: {SHORT}")));
            let observed = json!({
                "type": "engine.event", "outcome": "observed", "detail": "response_matches_previous_prefix",
                "metadata": { "automaticReplay": false, "sessionPreserved": true }
            });
            assert_eq!(bot.logged(observed), noted, "{tool}");
        });
    }
}
