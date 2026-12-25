//! Second turns for claimed or rejected attachments
//! (`core-service-compat.test.ts`).
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::Scheduler;
use tb_js::{JsError, Res, json};
use tb_state::cron_store::CronStore;

use super::*;

fn repair_failed(failure: &str) -> Value {
    json!({ "type": "engine.event.delivery_failed", "detail": "delivery_preflight_retry_rejected", "metadata": { "repairFailure": failure, "confirmedAttachments": 0 } })
}

#[test]
fn a_claim_to_have_sent_a_file_is_checked_before_the_user_reads_it() {
    local(async {
        let bot = Bot::codex();
        let image = bot.dir.write("workspace/watercolor-01.png", "image bytes");
        bot.answer(|input| async move {
            let text = "好了，图片刚发在上面，往上翻能看到。";
            stream(&input, text).await;
            report(&input, json!({ "type": "result", "text": text })).await;
            Ok(metered(text, json!({ "inputTokens": 10, "outputTokens": 5 })))
        });
        bot.answer(move |input| {
            let text = format!("P1 水彩版（本轮补发）\n[send-image:{image}]");
            async move {
                stream(&input, &text).await;
                Ok(metered(&text, json!({ "inputTokens": 7, "outputTokens": 3 })))
            }
        });
        bot.ask("好了吗").await;

        let (first, second) = (bot.bridge.input(0), bot.bridge.input(1));
        assert!(first.text.contains("好了吗"));
        assert!(first.turn_instructions.unwrap().contains("verify platform delivery, not session memory"));
        assert!(!first.instructions.unwrap().contains("verify platform delivery, not session memory"));
        assert!(second.text.contains("Delivery verification retry") && second.reply_context.is_none() && !second.allow_pre_engine_defer);
        // The claim never reached the card, only the text of the second turn did.
        let shown: Vec<_> = bot.card.events.borrow().iter().map(|event| json!(event)["text"].to_string()).collect();
        assert!(shown.len() == 1 && shown[0].contains("P1 水彩版"), "{shown:?}");
        assert_eq!(bot.card.only(&["delivering", "done"]), ["delivering: P1 水彩版（本轮补发）", "done: P1 水彩版（本轮补发）"]);
        assert_eq!(bot.channel.media(), [("image", None, "image bytes".to_owned())]);
        assert!(bot.logged(json!({ "type": "engine.event", "outcome": "retry", "detail": "delivery_followup_unverified_claim" })));
        assert!(bot.logged(json!({ "type": "engine.event", "detail": "result", "metadata": { "suppressedBy": "delivery-followup-guard" } })));
        let usage = bot.usage().await;
        assert_eq!((usage.total_input_tokens, usage.total_output_tokens, usage.request_count), (17.0, 8.0, 1.0));
    });
}

#[test]
fn a_verified_file_needs_no_second_turn() {
    local(async {
        let bot = Bot::codex();
        let file = bot.dir.write("workspace/result.txt", "verified result");
        bot.says(format!("已经发过了，本轮重新发送。[send-file:{file}]"));
        bot.ask("我没有收到文件").await;
        assert_eq!(bot.bridge.turns(), 1);
        assert_eq!(bot.channel.media(), [("file", Some("result.txt".to_owned()), "verified result".to_owned())]);
        assert_eq!(bot.outcomes(), [json!({ "outcome": "completed" })]);
    });
}

#[test]
fn a_claim_repeated_without_a_directive_is_blocked() {
    local(async {
        let bot = Bot::codex();
        bot.says("已经发过了，往上翻。");
        bot.says("刚刚已经发送了，还是往上翻。");
        bot.ask("图片呢").await;
        assert_eq!(bot.bridge.turns(), 2);
        let last = bot.card.last();
        assert!(last.starts_with("done: ") && last.contains("交付未确认") && last.contains("已被拦截") && !last.contains("往上翻"), "{last}");
    });
}

#[test]
fn an_ordinary_answer_about_something_not_seen_is_streamed() {
    local(async {
        let bot = Bot::codex();
        bot.answer(|input| async move {
            let text = "这个字段是后续版本加的，我会说明对应的配置位置。";
            stream(&input, text).await;
            Ok(said(text))
        });
        bot.ask("我没看到 config.json 里有这个字段").await;
        assert_eq!((bot.bridge.turns(), bot.bridge.input(0).turn_instructions, bot.card.events.borrow().len()), (1, None, 1));
        assert_eq!(bot.card.last(), "done: 这个字段是后续版本加的，我会说明对应的配置位置。");
        assert!(!bot.logged(json!({ "metadata": { "suppressedBy": "delivery-followup-guard" } })));
    });
}

#[test]
fn a_file_outside_the_workspace_is_refused_after_one_repair() {
    local(async {
        let (bot, outside) = (Bot::confined(), TempDir::new());
        let secret = outside.write("secret.txt", "do not send");
        bot.says(format!("[tool:{}]", json!({ "name": "send.file", "payload": { "path": secret } })));
        bot.ask("send outside file").await;
        assert_eq!(bot.bridge.turns(), 2);
        assert_eq!(bot.channel.media(), []);
        let last = bot.card.last();
        // The final truthful failure names the exact allowed directory.
        assert!(last.contains("不在允许发送的目录内") && last.contains("/workspace"), "{last}");
        assert!(bot.logged(json!({ "type": "file.rejected", "outcome": "rejected", "metadata": { "path": secret, "reason": "outside-workspace", "kind": "file", "via": "preflight" } })));
        assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "partial", "detail": "engine completed; artifact delivery preflight failed" })));
        assert_eq!(bot.outcomes(), [json!({ "outcome": "failed" })]);
    });
}

#[test]
fn a_repaired_path_replaces_the_refused_one() {
    local(async {
        let (bot, outside) = (Bot::confined(), TempDir::new());
        let (original, copy) = (outside.write("wx-final.png", "qr image bytes"), bot.dir.path("workspace/wx-final.png"));
        bot.answer({
            let text = format!("请扫码完成验证。\n[send-image:{original}]");
            move |_| std::future::ready(Ok(metered(&text, json!({ "inputTokens": 10, "outputTokens": 5 }))))
        });
        let (from, to, workspace) = (original.clone(), copy.clone(), bot.dir.path("workspace"));
        bot.answer(move |input| {
            assert!(input.text.contains("Delivery preflight retry") && input.text.contains(&from) && input.text.contains(&workspace), "{}", input.text);
            std::fs::create_dir_all(&workspace).unwrap();
            std::fs::copy(&from, &to).unwrap();
            std::future::ready(Ok(metered(&format!("[send-image:{to}]"), json!({ "inputTokens": 7, "outputTokens": 3 }))))
        });
        bot.ask("把登录二维码发给我").await;
        assert_eq!((bot.bridge.turns(), bot.channel.media()), (2, vec![("image", None, "qr image bytes".to_owned())]));
        assert_eq!(bot.card.last(), "done: 请扫码完成验证。");
        assert!(bot.logged(json!({ "type": "engine.event", "outcome": "retry", "detail": "delivery_preflight_rejected_path", "metadata": { "phase": "delivery-preflight-guard" } })));
        assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "success" })));
        let obligations = bot.obligations().await;
        assert_eq!((obligations.len(), obligations[0].state()), (1, "delivered"));
        // What a recovery would send again is the repaired answer.
        assert!(obligations[0].content().contains(&copy) && !obligations[0].content().contains(&original), "{}", obligations[0].content());
    });
}

#[test]
fn a_file_over_the_limit_is_replaced_before_any_upload() {
    local(async {
        let bot = Bot::codex();
        let (large, small) = (bot.dir.write("workspace/full-video.mp4", ""), bot.dir.path("workspace/full-video-compressed.mp4"));
        std::fs::File::options().write(true).open(&large).unwrap().set_len(tb_protocol::index::MAX_FILE_BYTES as u64 + 1).unwrap();
        bot.says(format!("视频已生成。\n[send-file:{large}]"));
        let (path, replacement) = (large.clone(), small.clone());
        bot.answer(move |input| {
            for expected in ["Delivery preflight retry", &path, "too-large", "compressed replacement or split parts"] {
                assert!(input.text.contains(expected), "{expected} is not in {}", input.text);
            }
            std::fs::write(&replacement, "compressed video body").unwrap();
            std::future::ready(Ok(said(format!("[send-file:{replacement}]"))))
        });
        bot.ask("把视频发给我").await;
        assert_eq!(bot.channel.media(), [("video", Some("full-video-compressed.mp4".to_owned()), "compressed video body".to_owned())]);
        assert!(bot.logged(json!({ "type": "file.rejected", "outcome": "rejected", "metadata": { "path": large, "reason": "too-large" } })));
        assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "success" })));
    });
}

#[test]
fn verified_siblings_are_sent_when_the_repair_fails() {
    local(async {
        let (bot, outside) = (Bot::confined(), TempDir::new());
        let (valid, refused) = (bot.dir.write("workspace/valid.txt", "valid sibling"), outside.write("outside.txt", "outside artifact"));
        bot.says(format!("报告如下。\n[send-file:{valid}]\n[send-file:{refused}]"));
        bot.says("无法修复该文件。");
        bot.ask("发送两份报告").await;
        assert_eq!(bot.bridge.turns(), 2);
        assert_eq!(bot.channel.media(), [("file", Some("valid.txt".to_owned()), "valid sibling".to_owned())]);
        let last = bot.card.last();
        assert!(last.contains("报告如下") && last.contains("自动修复没有返回可用的替代附件。"), "{last}");
    });
}

#[test]
fn an_unreadable_directive_and_a_missing_replacement_are_told_apart() {
    let texts = [
        ("zh", "自动修复没有返回可用的替代指令。", "自动修复后返回的发送指令仍然有误。", "请让 Bot 只补发缺少的附件。"),
        (
            "en",
            "Automatic repair returned no usable replacement instruction.",
            "automatic repair returned another invalid send instruction.",
            "Ask the Bot to resend only the missing attachments.",
        ),
        (
            "ja",
            "自動修復では使える代替の送信指示が返りませんでした。",
            "自動修復後に Bot が返した送信指示にも誤りがありました。",
            "届いていない添付ファイルだけ再送するよう Bot に依頼してください。",
        ),
    ];
    let fence = |value: &str| format!("```tool-call\n{value}\n```");
    for (locale, stops, invalid, help) in texts {
        for (unrecognized, expected, failure) in [(false, stops, "missing-replacement"), (true, invalid, "invalid-directive")] {
            local(async move {
                let bot = Bot::new(json!({ "locale": locale }));
                let sibling = bot.dir.write("workspace/verified-sibling.txt", "existing sibling");
                let unreadable = bot.dir.path("workspace/fixture-only-unreadable.txt");
                let mut raw = json!({ "name": "send.batch", "payload": { "files": [unreadable] } }).to_string();
                raw.pop();
                bot.says(format!("Readable answer.\n{}\n[send-file:{sibling}]", fence(&raw)));
                let again = fence(&json!({ "unrecognized": "send.batch", "payload": { "path": unreadable } }).to_string());
                bot.says(if unrecognized { again } else { "No replacement generated".to_owned() });
                bot.ask("Send an attachment").await;
                assert_eq!(bot.bridge.turns(), 2);
                assert!(!bot.bridge.input(1).text.contains(&unreadable));
                let last = bot.card.last();
                assert!(last.contains("Readable answer.") && last.contains(expected) && last.contains(help), "{locale}: {last}");
                let told = format!("{last}{:?}", bot.channel.texts());
                assert!(["fixture-only-unreadable", "invalid-directive", "send."].iter().all(|detail| !told.contains(detail)), "{told}");
                assert_eq!(bot.channel.files(), ["verified-sibling.txt"]);
                assert!(bot.logged(repair_failed(failure)));
            });
        }
    }
}

#[test]
fn siblings_survive_every_end_of_the_repair() {
    for mode in ["new", "repeated", "interrupted"] {
        local(async move {
            let bot = Bot::codex();
            let (sibling, replacement) = (bot.dir.write("workspace/sibling.txt", "accepted"), bot.dir.write("workspace/replacement.txt", "corrected"));
            bot.says(format!("Readable answer.\n```tool-call\n{{\"name\":\"send.batch\",\"payload\":{{\"files\":[]}}\n```\n[send-file:{sibling}]"));
            match mode {
                "interrupted" => bot.fails(JsError::new("Fixture-only repair error")),
                "new" => bot.says(format!("[send-file:{sibling}] [send-file:{replacement}]")),
                _ => bot.says(format!("[send-file:{sibling}]")),
            }
            bot.ask("Send two reports").await;
            assert_eq!(bot.bridge.turns(), 2, "{mode}");
            let last = bot.card.last();
            assert!(last.contains("Readable answer.") && !last.contains("Fixture-only repair error"), "{last}");
            match mode {
                "new" => {
                    assert_eq!(bot.channel.files(), ["sibling.txt", "replacement.txt"]);
                    assert!(!last.contains("有附件没发出来。"), "{last}");
                }
                _ => {
                    assert_eq!(bot.channel.files(), ["sibling.txt"]);
                    let expected =
                        if mode == "interrupted" { "自动修复中断，未能补齐附件。" } else { "自动修复没有返回可用的替代指令。" };
                    assert!(last.contains(expected), "{last}");
                }
            }
        });
    }
}

#[test]
fn a_stop_during_the_repair_ends_the_turn() {
    local(async {
        let bot = Bot::codex();
        bot.says("Readable answer.\n[send.batch=/not-a-valid-directive]");
        let runs = bot.runtime.active_runs.clone();
        bot.answer(move |_| {
            runs.get(KEY).unwrap().abort_controller.abort();
            std::future::ready(Err(JsError::new("stopped by user")))
        });
        bot.ask("Send a report").await;
        assert_eq!(bot.card.last(), "interrupted");
        assert_eq!((bot.outcomes(), bot.obligations().await.len()), (vec![json!({ "outcome": "cancelled" })], 0));
    });
}

#[derive(Default)]
struct IdleScheduler;

#[async_trait(?Send)]
impl Scheduler for IdleScheduler {
    async fn refresh(&self) -> Res {
        Ok(())
    }
    async fn run_job_now(&self, _job_id: &str) -> Res<bool> {
        Ok(false)
    }
}

/// `CODEX_HOME/generated_images` of the original case is a matter of
/// `delivery_preflight`; here the first image lies in the workspace.
#[test]
#[cfg(unix)]
fn a_repair_runs_the_other_actions_of_the_first_answer_once() {
    local(async {
        let (bot, outside) = (Bot::confined(), TempDir::new());
        let scheduler: Rc<dyn Scheduler> = Rc::new(IdleScheduler);
        bot.runtime.scheduler.replace(Some(scheduler));
        let valid = bot.dir.write("workspace/call_a.png", "a");
        // A symlink planted inside the folder must NOT smuggle an outside file.
        let (smuggled, link) = (outside.write("secret.png", "secret"), bot.dir.path("workspace/link.png"));
        std::os::unix::fs::symlink(&smuggled, &link).unwrap();
        let (outside_b, outside_c) = (outside.write("b.png", "b"), outside.write("c.png", "c"));
        bot.says(
            [
                "四张图如下。",
                r#"[tool:{"name":"cron.add","payload":{"in":"1d","prompt":"review delivery"}}]"#,
                &format!("[send-image:{valid}]"),
                &format!("[send-image:{link}]"),
                &format!("[send-image:{outside_b}]"),
                &format!("[send-image:{outside_c}]"),
            ]
            .join("\n"),
        );
        let repaired: Vec<_> =
            ["link", "b", "c"].iter().map(|name| bot.dir.write(&format!("workspace/repaired/{name}.png"), format!("repaired {name}"))).collect();
        bot.says(repaired.iter().map(|path| format!("[send-image:{path}]")).collect::<Vec<_>>().join("\n"));
        bot.ask("发图").await;
        assert_eq!(bot.bridge.turns(), 2);
        let sent: Vec<_> = bot.channel.media().into_iter().map(|(_, _, content)| content).collect();
        assert_eq!(sent, ["a", "repaired link", "repaired b", "repaired c"]);
        assert!(bot.card.last().starts_with("done: 四张图如下。") && !bot.card.last().contains("交付失败"), "{}", bot.card.last());
        let jobs = CronStore::new(&bot.state_dir(), None).list().await.unwrap();
        assert_eq!(jobs.iter().map(|job| (job.run_once, job.prompt.as_str())).collect::<Vec<_>>(), [(true, "review delivery")]);
        let mut refused: Vec<_> = bot
            .timeline()
            .iter()
            .filter(|event| event["type"] == "file.rejected")
            .map(|event| event["metadata"]["path"].as_str().unwrap().to_owned())
            .collect();
        refused.sort();
        let mut expected = [link, outside_b, outside_c];
        expected.sort();
        assert_eq!(refused, expected);
    });
}
