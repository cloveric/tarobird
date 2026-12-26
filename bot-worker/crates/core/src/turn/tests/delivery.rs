//! The ledger, the card and the files of an answer
//! (`core-delivery-ledger-integration.test.ts`, `core-service-compat.test.ts`,
//! `codex-web-citations.test.ts`).
use tb_core_api::QueueCard;
use tb_js::{Deferred, JsError, json};
use tb_state::file_workflow_store::{FileWorkflowKind, FileWorkflowRecord, FileWorkflowStatus, FileWorkflowStore};

use super::*;

#[test]
fn the_final_answer_is_an_obligation_until_it_is_delivered() {
    local(async {
        let bot = Bot::codex();
        let state_dir = bot.state_dir();
        bot.answer(move |_| {
            let state_dir = state_dir.clone();
            async move {
                assert!(read_delivery_obligations(&state_dir).await.is_empty());
                Ok(metered("the final engine answer", json!({ "inputTokens": 11, "outputTokens": 7, "cachedTokens": 3, "costUsd": 0.0012 })))
            }
        });
        bot.ask("hello there").await;
        let rows = bot.obligations().await;
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].state(), rows[0].content(), rows[0].chat_id(), rows[0].reply_to()), ("delivered", "the final engine answer", CHAT, Some("om_1")));
        assert_eq!(bot.card.calls(), ["attempt", "done: the final engine answer"]);
        assert_eq!(bot.card.options.take(), Some(FinishOptions { goal_turn_ended: false, file_message_ids: Some(vec![]) }));
        // The card is the reply; nothing repeats it.
        assert_eq!(bot.channel.sent.borrow().len(), 0);
        let usage = bot.usage().await;
        assert_eq!((usage.total_input_tokens, usage.total_output_tokens, usage.total_cached_tokens, usage.request_count), (11.0, 7.0, 3.0, 1.0));
        assert!(bot.logged(json!({
            "type": "engine.event.card_finish", "detail": "fit", "metadata": { "shown": true, "reason": "fit", "answerChars": 23, "answerBytes": 23 }
        })));
        assert!(bot.logged(json!({
            "type": "turn.completed", "outcome": "success", "channel": "gateway", "conversationKey": KEY, "metadata": { "responseChars": 23, "attachments": 0 }
        })));
        assert_eq!(bot.outcomes(), [json!({ "outcome": "completed" })]);
    });
}

/// With the run card of the App instead of the scripted one.
#[test]
fn the_live_card_shows_the_run_and_then_its_answer() {
    local(async {
        let mut bot = Bot::codex();
        bot.hooks.create_run_card = None;
        bot.answer(|input| async move {
            report(&input, json!({ "type": "tool_use", "toolName": "Read", "toolInput": { "path": "README.md" }, "toolUseId": "read-1" })).await;
            tokio::time::sleep(Duration::from_secs(30)).await;
            stream(&input, "the final").await;
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(said("the final engine answer"))
        });
        bot.ask("hello there").await;
        let updates = bot.channel.updates.take();
        assert_eq!((bot.channel.cards().len(), bot.channel.texts().len()), (1, 0));
        assert!(updates.iter().any(|card| card.contains("**Read**")), "{updates:?}");
        assert!(updates.last().unwrap().contains("the final engine answer"), "{updates:?}");
        assert_eq!((bot.obligations().await[0].state(), bot.outcomes()), ("delivered", vec![json!({ "outcome": "completed" })]));
    });
}

#[test]
fn an_answer_the_card_cannot_show_is_sent_as_text() {
    for card in [true, false] {
        local(async move {
            let bot = if card { Bot::codex() } else { Bot::codex().without_card() };
            bot.card.hidden.set(true);
            bot.says("the final engine answer");
            bot.ask("hello").await;
            assert_eq!(bot.channel.texts(), ["the final engine answer"]);
            assert_eq!(bot.channel.sent.borrow()[0].2.reply_to.as_deref(), Some("om_1"));
            assert_eq!(bot.obligations().await[0].state(), "delivered");
            // Without a card there is nothing to finish.
            assert_eq!(bot.logged(json!({ "type": "engine.event.card_finish", "detail": "update-failed", "metadata": { "shown": false } })), card);
        });
    }
}

#[test]
fn the_run_card_is_finished_only_after_the_files() {
    local(async {
        let bot = Bot::codex();
        let image = bot.dir.write("workspace/out/cover.png", "image body");
        let (started, uploaded) = (Deferred::<()>::new(), Deferred::<()>::new());
        let (signal, gate) = (started.clone(), uploaded.promise());
        bot.channel.gate.replace(Some(Rc::new(move |input| {
            is_media(input).then(|| {
                signal.resolve(());
                gate.clone()
            })
        })));
        bot.says(format!("图片已生成。\n[send-image:{image}]"));
        let turn = async { bot.ask("生成图片").await };
        let watch = async {
            started.promise().await.unwrap();
            settle().await;
            assert_eq!(bot.card.last(), "delivering: 图片已生成。");
            // A crash now finds an answer that may be partly delivered.
            assert_eq!(bot.obligations().await[0].state(), "attempting");
            assert!(bot.outcomes().is_empty());
            uploaded.resolve(());
        };
        tokio::join!(turn, watch);
        assert_eq!(bot.card.last(), "done: 图片已生成。");
        assert_eq!(bot.obligations().await[0].state(), "delivered");
    });
}

#[test]
fn a_file_with_brackets_in_its_name_is_delivered() {
    local(async {
        let bot = Bot::codex();
        let file = bot.dir.write("workspace/out/report [video-id].txt", "report body");
        bot.says(format!("Here [send-file:{file}]"));
        bot.ask("make report").await;
        assert_eq!(bot.channel.media(), [("file", Some("report [video-id].txt".to_owned()), "report body".to_owned())]);
        assert!(bot.logged(json!({
            "type": "file.accepted", "channel": "gateway", "metadata": { "fileName": "report [video-id].txt", "bytes": 11, "via": "post-turn" }
        })));
    });
}

#[test]
fn an_unconfirmed_file_keeps_the_obligation_and_ends_the_turn_partially() {
    local(async {
        let bot = Bot::codex();
        let image = bot.dir.write("workspace/report.png", "image bytes");
        bot.channel.refuse(is_media);
        bot.says(format!("report ready\n\n[send-image:{image}]"));
        bot.ask("send report").await;
        let rows = bot.obligations().await;
        assert_eq!((rows.len(), rows[0].state(), rows[0].last_error()), (1, "failed", Some("post-turn delivery remained unconfirmed")));
        assert_eq!(bot.card.last(), "not delivered: report ready / 结果已生成，但附件或后续内容未确认送达。");
        assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "partial", "detail": "engine completed; post-turn delivery unconfirmed" })));
        assert_eq!(bot.outcomes(), [json!({ "outcome": "failed" })]);
    });
}

#[test]
fn a_missing_file_is_named_and_its_sibling_still_sent() {
    local(async {
        let bot = Bot::codex();
        let (cover, typo) = (bot.dir.write("workspace/cover.jpg", "cover bytes"), bot.dir.path("workspace/page-3.png"));
        let answer = format!("images ready\n```tool-call\n{}\n```", json!({ "name": "send.batch", "payload": { "images": [cover, typo] } }));
        bot.says(&answer);
        bot.ask("send images").await;
        // A second engine turn cannot make a file that does not exist.
        assert_eq!((bot.bridge.turns(), bot.channel.media().len()), (1, 1));
        let texts = bot.channel.texts().join("\n");
        assert!(texts.contains("文件不存在") && texts.contains("page-3.png"), "{texts}");
        let rows = bot.obligations().await;
        assert_eq!((rows.len(), rows[0].state(), rows[0].content()), (1, "failed", answer.as_str()));
        assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "partial" })));
    });
}

#[test]
fn credentials_are_never_sent() {
    local(async {
        let bot = Bot::codex();
        let secret = bot.dir.write("workspace/.env.local", "ACCESS_KEY_ID=placeholder\n");
        bot.says(format!("配置在这。[send-file:{secret}]"));
        bot.ask("把配置发我").await;
        assert_eq!(bot.channel.media(), []);
        let texts = bot.channel.texts().join("\n");
        assert!(texts.contains("拒绝发送凭据类文件") && texts.contains(".env.local"), "{texts}");
    });
}

#[test]
fn a_refused_upload_is_named() {
    local(async {
        let bot = Bot::codex();
        let file = bot.dir.write("workspace/report_pack.zip", "small but rejected");
        bot.channel.refuse(is_media);
        bot.says(format!("发包。[send-file:{file}]"));
        bot.ask("发我").await;
        let texts = bot.channel.texts().join("\n");
        assert!(texts.contains("report_pack.zip") && texts.contains("上传失败") && !texts.contains("读取文件失败"), "{texts}");
    });
}

#[test]
fn failed_bookkeeping_before_an_upload_keeps_the_file_recoverable() {
    local(async {
        let bot = Bot::codex();
        let image = bot.dir.write("workspace/report.png", "image bytes");
        // Usage is recorded before the files are delivered. A directory in place
        // of its file makes only that step fail.
        std::fs::create_dir(bot.dir.path("usage.json")).unwrap();
        bot.says(format!("report ready\n\n[send-image:{image}]"));
        bot.ask("send report").await;
        assert_eq!(bot.channel.media(), []);
        assert_eq!(bot.card.last(), "not delivered: report ready\n\n[send-image:".to_owned() + &image + "] / 结果已生成，但附件或后续内容交付失败。");
        assert_eq!(bot.obligations().await[0].state(), "failed");
        assert!(bot.logged(json!({ "type": "engine.event.delivery_failed", "outcome": "error", "metadata": { "phase": "post-engine" } })));
        assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "partial", "detail": "engine completed; post-engine delivery failed" })));
        assert_eq!(bot.outcomes(), [json!({ "outcome": "failed" })]);
    });
}

#[test]
fn an_answer_that_was_shown_stays_delivered_when_bookkeeping_fails() {
    local(async {
        let bot = Bot::codex();
        std::fs::create_dir(bot.dir.path("usage.json")).unwrap();
        bot.says("the final engine answer");
        bot.ask("hello").await;
        assert_eq!(bot.card.calls(), ["attempt", "done: the final engine answer"]);
        assert_eq!(bot.obligations().await[0].state(), "delivered");
        assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "partial" })));
    });
}

#[test]
fn a_failed_card_still_waits_for_the_pending_write() {
    local(async {
        let bot = Bot::codex();
        bot.card.finish_fails.set(true);
        bot.answer(|_| async { Ok(metered("answer", json!({ "inputTokens": 11, "outputTokens": 7 }))) });
        let release = Deferred::<()>::new();
        let held = release.promise();
        let lock = with_file_mutex(&bot.dir.path("usage.json"), move || held, FileMutexOptions::default());
        let turn = async {
            bot.ask("hello").await;
            assert!(release.is_settled(), "the conversation was released before the write");
        };
        let unlock = async {
            while !bot.card.calls().iter().any(|call| call == "done: answer") {
                settle().await;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(bot.runtime.active_runs.get(KEY).is_some());
            release.resolve(());
        };
        let (held, _, _) = tokio::join!(lock, turn, unlock);
        held.unwrap();
        assert_eq!(bot.usage().await.request_count, 1.0);
    });
}

#[test]
fn a_card_that_cannot_be_finished_reports_the_failure() {
    local(async {
        let bot = Bot::codex();
        bot.card.finish_fails.set(true);
        bot.answer(|_| async { Ok(metered("the final engine answer", json!({ "inputTokens": 11, "outputTokens": 7, "costUsd": 0.25 }))) });
        bot.ask("hello").await;
        assert_eq!(bot.card.last(), "not delivered: the final engine answer / 结果已生成，但附件或后续内容交付失败。");
        assert_eq!(bot.obligations().await[0].state(), "delivered");
        // Its model calls were billed.
        let usage = bot.usage().await;
        assert_eq!((usage.request_count, usage.total_cost_usd), (1.0, 0.25));
    });
}

/// The files an engine published itself are not sent again, and the card names
/// them.
#[test]
fn files_the_engine_published_itself_are_not_sent_twice() {
    local(async {
        let bot = Bot::codex();
        let file = bot.dir.write("workspace/report.txt", "report");
        let sha256 = tb_js::hash::sha256_hex(b"report");
        bot.answer(move |input| {
            let publish = input.on_app_delivery.clone().unwrap();
            for _ in 0..2 {
                publish(tb_core_api::AppDeliveryReceipt { path: file.clone(), message_id: "published_1".to_owned(), sha256: sha256.clone() });
            }
            std::future::ready(Ok(said(format!("[send-file:{file}]"))))
        });
        bot.ask("send the report").await;
        assert_eq!(bot.channel.media(), []);
        assert_eq!(bot.card.last(), "done: 附件已发送。");
        assert_eq!(bot.outcomes(), [json!({ "outcome": "completed" })]);
    });
}

fn archive(bot: &Bot) -> FileWorkflowRecord {
    let user = normalize_core_message(message("om_1", ""), false).unwrap();
    FileWorkflowRecord {
        upload_id: "a0000000-0000-0000-0000-000000000001".to_owned(),
        chat_id: user.bridge_chat_id,
        user_id: user.bridge_user_id,
        kind: FileWorkflowKind::Archive,
        status: FileWorkflowStatus::AwaitingContinue,
        source_files: vec!["repo.zip".to_owned()],
        derived_files: vec![],
        summary: "archive summary one".to_owned(),
        summary_message_id: None,
        extracted_path: Some(bot.dir.path("workspace/repo")),
        created_at: "2026-12-10T00:00:00.000Z".to_owned(),
        updated_at: "2026-12-10T00:00:00.000Z".to_owned(),
    }
}

async fn workflow_status(state_dir: &str) -> FileWorkflowStatus {
    FileWorkflowStore::new(state_dir).load().await.unwrap().records[0].status
}

/// `core-service-shared-rules.test.ts`: the archive is done only when its
/// answer has fully arrived.
#[test]
fn a_continued_archive_ends_with_its_delivery() {
    use FileWorkflowStatus::{Completed, Failed, Processing};
    for (request, delivered, status) in
        [("继续分析 看看结构", true, Completed), ("/continue 看看结构", true, Completed), ("继续分析 并生成文件发给我", false, Failed)]
    {
        local(async move {
            let bot = Bot::codex();
            FileWorkflowStore::new(&bot.state_dir()).append(archive(&bot)).await.unwrap();
            let file = bot.dir.write("workspace/report.txt", "hello from workflow");
            if !delivered {
                bot.channel.refuse(is_media);
            }
            let state_dir = bot.state_dir();
            bot.answer(move |input| {
                let (state_dir, answer) = (state_dir.clone(), format!("continuation complete\n[send-file:{file}]"));
                async move {
                    assert!(input.text.contains("[Archive Analysis Context]") && input.text.contains("Extracted files live under:"), "{}", input.text);
                    assert!(input.files.is_empty());
                    assert_eq!(workflow_status(&state_dir).await, Processing);
                    Ok(said(answer))
                }
            });
            bot.ask(request).await;
            assert_eq!((bot.bridge.turns(), workflow_status(&bot.state_dir()).await), (1, status), "{request}");
            assert!(bot.logged(json!({ "type": "workflow.prepared", "metadata": { "kind": "direct" } })));
            let kind = if delivered { "workflow.completed" } else { "workflow.failed" };
            assert!(bot.logged(json!({ "type": kind, "metadata": { "workflowRecordId": "a0000000-0000-0000-0000-000000000001" } })));
            let shown = if delivered { "done: " } else { "not delivered: " };
            assert!(bot.card.last().starts_with(&format!("{shown}continuation complete")), "{}", bot.card.last());
        });
    }
}

#[test]
fn a_continued_archive_fails_with_the_engine() {
    local(async {
        let bot = Bot::codex();
        FileWorkflowStore::new(&bot.state_dir()).append(archive(&bot)).await.unwrap();
        bot.fails(JsError::new("engine failed during continuation"));
        bot.ask("继续分析 看看结构").await;
        assert_eq!(workflow_status(&bot.state_dir()).await, FileWorkflowStatus::Failed);
        assert_eq!(bot.outcomes(), [json!({ "outcome": "failed" })]);
    });
}

#[test]
fn without_an_archive_the_command_is_answered_directly() {
    local(async {
        let bot = Bot::codex();
        bot.ask("/continue").await;
        assert_eq!((bot.bridge.turns(), bot.channel.texts().len(), bot.outcomes()), (0, 1, vec![json!({ "outcome": "failed" })]));
        assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "denied" })));
    });
}

/// The queued card becomes the run card.
#[test]
fn the_queued_card_goes_to_the_run() {
    local(async {
        let bot = Bot::codex();
        bot.runtime.queue_cards.set("om_1", QueueCard { message_id: "card_queued".to_owned(), handle: None, on_cancelled: None });
        bot.says("done");
        bot.ask("hello").await;
        assert_eq!(bot.cards.borrow()[0].existing_card.as_ref().map(|card| card.message_id.as_str()), Some("card_queued"));
        assert_eq!((bot.runtime.queue_cards.get("om_1").is_none(), bot.channel.recalled.borrow().len()), (true, 0));
    });
}
