//! What a run card shows and what remains of it: the cases of
//! `run-presentation`, `core-element-stream` (what the App reaches),
//! `core-card-goal-marker`, `scoped-run-presentation`, `codex-web-citations`,
//! `gateway-steer-ask-timeline`, `core-audit-fixes`, `core-goal-control-races`,
//! `delegated-turn-outcomes`, `kimi-acp-adapter` and `core-service-compat` that
//! concern the controller. Those that drive a whole Hub are given here as the
//! calls the controller gets in them.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_cards::card_renderer::clean_card_text;
use tb_cards::scoped_run_presentation::{ScopedRunContext, ScopedRunOptions, create_scoped_run_presentation};
use tb_core::run_card::{AnswerScope, FinishOptions, ForegroundCard, RunCard, RunCardInput, RunFinishReason, create_run_card_controller};
use tb_core_api::{ContinuationAnchor, ManagedCard, QueueCard, SendInput, SteerInputIdentity};
use tb_engine_api::Locale;
use tb_js::json::{Value, ValueExt, json, stringify};
use tb_js::{AbortController, Deferred};

use crate::common::{Call, Card, Fake, advance, body, card_text, elements, event, input, paused, phase, says, settle};

async fn create(fake: &Rc<Fake>, change: impl FnOnce(&mut RunCardInput)) -> RunCard {
    let mut input = input(fake.clone());
    change(&mut input);
    create_run_card_controller(input).await.unwrap().expect("a card")
}

async fn card(fake: &Rc<Fake>) -> RunCard {
    create(fake, |_| {}).await
}

async fn apply(card: &RunCard, value: Value) {
    card.apply(event(&value)).await.unwrap();
}

async fn say(card: &RunCard, text: &str) {
    card.apply(says(text)).await.unwrap();
}

async fn reads(card: &RunCard, id: &str) {
    apply(card, json!({ "type": "tool_use", "toolName": "Read", "toolUseId": id })).await;
}

async fn finish(card: &RunCard, text: &str) {
    card.finish(text, FinishOptions::default()).await.unwrap();
}

/// The caller resolves the text of the engine before it ends the run.
async fn finish_turn(card: &RunCard, text: &str, scope: Option<AnswerScope>) {
    card.settle_pending_splits().await.unwrap();
    finish(card, &card.resolve_final_text(text, scope)).await;
}

fn below(message_id: &str) -> Option<ContinuationAnchor> {
    Some(ContinuationAnchor { after_message_id: Some(message_id.to_owned()), ..Default::default() })
}

fn steer(request_id: &str) -> SteerInputIdentity {
    SteerInputIdentity { request_id: request_id.to_owned(), user_id: "member".to_owned(), target_id: "turn".to_owned() }
}

/// The contents of the text elements by their id.
fn texts(card: &Card) -> Vec<(String, String)> {
    let elements = card.body["body"].arr_prop("elements").expect("elements");
    let text = |element: &Value| Some((element.str_prop("element_id")?.to_owned(), element.str_prop("content")?.to_owned()));
    elements.iter().filter_map(text).filter(|(id, _)| id.starts_with("md_")).collect()
}

fn has_stop(card: &Card) -> bool {
    body(card).contains(r#""cctb_lark":"stop""#)
}

#[test]
fn a_burst_becomes_one_card_with_the_answer_and_the_folded_process() {
    paused(async {
        let fake = Fake::new();
        let card = create(&fake, |input| input.reply_to = Some("request".to_owned())).await;
        apply(&card, json!({ "type": "thinking", "text": "checking the repo" })).await;
        apply(&card, json!({ "type": "tool_use", "toolName": "Read", "toolInput": { "file_path": "README.md" }, "toolUseId": "tu1" })).await;
        apply(&card, json!({ "type": "tool_result", "toolUseId": "tu1", "output": "readme body" })).await;
        say(&card, "final answer").await;
        let result = card.finish("final answer", FinishOptions::default()).await.unwrap();
        assert_eq!((result.shown, result.reason), (true, RunFinishReason::Fit));
        assert!(matches!(&fake.calls.borrow()[0], Call::Send { to, options, .. } if to == "chat-1" && options.reply_to.as_deref() == Some("request")));
        let updates = fake.updates();
        assert!(updates.len() <= 2, "{} updates", updates.len());
        let last = body(&updates.last().unwrap().1);
        assert!(["final answer", "checking the repo", "Read"].iter().all(|text| last.contains(text)) && !last.contains("readme body"));
        assert_eq!((fake.sent_cards().len(), fake.texts().len()), (1, 0));
        assert!(card.is_finished());
    });
}

#[test]
fn a_queued_card_becomes_the_run_card_or_is_recalled() {
    let queued = |managed: bool| QueueCard { message_id: "queued".to_owned(), handle: managed.then(|| ManagedCard::new("queued")), on_cancelled: None };
    for managed in [true, false] {
        paused(async move {
            let fake = Fake::new();
            let card = create(&fake, |input| input.existing_card = Some(queued(managed))).await;
            say(&card, "answer text").await;
            finish(&card, "answer text").await;
            assert!(fake.sent_cards().is_empty() && fake.recalled().is_empty());
            assert!(fake.updates().iter().all(|(id, _)| id == "queued") && body(&fake.shown("queued")).contains("answer text"));

            // Its live buttons must not outlive the queue.
            let fake = Fake::failing(|call| matches!(call, Call::Update { id, .. } if id == "queued"));
            create(&fake, |input| input.existing_card = Some(queued(managed))).await;
            assert_eq!(fake.recalled(), ["queued"]);
            assert_eq!(fake.sent_cards().len(), 1);
        });
    }
}

#[test]
fn a_run_goes_on_without_a_card_when_only_a_text_can_be_sent() {
    paused(async {
        let fake = Fake::failing(|call| call.card().is_some());
        assert!(create_run_card_controller(input(fake.clone())).await.unwrap().is_none());
        assert!(fake.texts().iter().any(|text| text.contains("/stop")));
        let fake = Fake::failing(|_| true);
        assert!(create_run_card_controller(input(fake)).await.is_err());
    });
}

#[test]
fn a_stop_during_the_delivery_does_not_end_the_run_early() {
    paused(async {
        let (fake, abort) = (Fake::new(), AbortController::new());
        let card = create(&fake, |input| input.abort_signal = Some(abort.signal())).await;
        card.set_goal_objective("Show the report");
        card.begin_delivery("Files are being delivered").await.unwrap();
        let id = fake.last().run.unwrap().summary.id;
        assert!(card.matches_goal(&id));
        assert!(!card.matches_goal("another-run"));
        assert_eq!(phase(&fake.last()), "delivering");
        abort.abort();
        advance(200).await;
        assert_eq!(phase(&fake.last()), "stopping");
        assert!(!card.matches_goal(&id));
        assert!(fake.last().run.unwrap().summary.ended_at.is_none());
        card.interrupt(None).await.unwrap();
        assert!(!card.matches_goal(&id));
        assert_eq!(phase(&fake.last()), "stopped");
    });
}

#[test]
fn a_later_checklist_changes_a_finished_reply_but_no_stopped_one() {
    let plan = |status: &str, continuation: bool| json!({ "type": "plan_update", "continuation": continuation, "todos": [{ "content": "Check the sample", "status": status }] });
    for end in ["done", "stopped", "partial", "error"] {
        paused(async move {
            let fake = Fake::new();
            let card = card(&fake).await;
            apply(&card, plan("in_progress", false)).await;
            match end {
                "done" => finish(&card, "The sample reply is ready.").await,
                "stopped" => card.interrupt(None).await.unwrap(),
                "partial" => drop(card.finish_partial("Sample opened", "The answer is incomplete.").await.unwrap()),
                _ => drop(card.fail("The engine failed.").await.unwrap()),
            }
            let (before, count) = (fake.last().run.unwrap().summary, fake.updates().len());
            assert_eq!(phase(&fake.last()), end);
            advance(20).await;
            apply(&card, plan("completed", true)).await;
            advance(1000).await;
            if end != "done" {
                assert_eq!(fake.updates().len(), count, "{end}");
                return;
            }
            assert_eq!(fake.updates().len(), count + 1);
            assert!(matches!(fake.calls.borrow().last(), Some(Call::Update { plan: true, .. })), "only the checklist changes");
            let after = fake.last();
            let run = after.run.as_ref().unwrap();
            assert_eq!((&run.summary.id, run.summary.ended_at, phase(&after).as_str()), (&before.id, before.ended_at, "done"));
            assert!(body(&after).contains("The sample reply is ready.") && stringify(&json!(run.entries)).contains("completed"));
            assert_eq!(fake.sent_cards().len(), 1);
        });
    }
}

#[test]
fn steer_marks_move_only_with_the_visible_text_that_was_dropped() {
    paused(async {
        let fake = Fake::new();
        let card = card(&fake).await;
        say(&card, "Old visible progress.").await;
        card.mark_steer(steer("old")).await.unwrap();
        reads(&card, "old-tool").await;
        apply(&card, json!({ "type": "assistant_text", "text": "\u{e200}cite\u{e202}turn2search5\u{e201}" })).await;
        reads(&card, "next-tool").await;
        apply(&card, json!({ "type": "assistant_text", "text": "Progress immediately before the second steer." })).await;
        card.mark_steer(steer("recent")).await.unwrap();
        for index in 0..99 {
            reads(&card, &format!("tool-{index}")).await;
            apply(&card, json!({ "type": "assistant_text", "text": format!("Progress after the second steer {index}.") })).await;
        }
        advance(200).await;
        let last = fake.last();
        let mark = |request_id: &str, before_text: i64| json!({ "requestId": request_id, "userId": "member", "targetId": "turn", "beforeText": before_text });
        assert_eq!(last.body["appSteerMarks"], json!([mark("old", 0), mark("recent", 1)]));
        let texts = texts(&last);
        let expected = |id: &str, text: &str| assert!(texts.contains(&(id.to_owned(), text.to_owned())), "{id} {text}");
        expected("md_0", "Progress immediately before the second steer.");
        expected("md_1", "Progress after the second steer 0.");
        expected("md_99", "Progress after the second steer 98.");
        card.interrupt(None).await.unwrap();
    });
}

#[test]
fn the_earliest_64_inputs_keep_their_place() {
    paused(async {
        let fake = Fake::new();
        let card = card(&fake).await;
        say(&card, "Working").await;
        for index in 0..66 {
            card.mark_steer(steer(&format!("input_{index}"))).await.unwrap();
        }
        finish(&card, "Done").await;
        let last = fake.last();
        let marks: Vec<&str> = last.body.arr_prop("appSteerMarks").unwrap().iter().filter_map(|mark| mark.str_prop("requestId")).collect();
        assert_eq!(marks, (0..64).map(|index| format!("input_{index}")).collect::<Vec<_>>());
    });
}

#[test]
fn a_stopped_card_keeps_the_progress_after_a_steer() {
    paused(async {
        let fake = Fake::new();
        let card = card(&fake).await;
        say(&card, "Earlier progress.").await;
        card.mark_steer(steer("steer")).await.unwrap();
        say(&card, " Later progress.").await;
        card.interrupt(None).await.unwrap();
        let last = fake.last();
        assert_eq!(phase(&last), "stopped");
        assert_eq!(texts(&last)[..2], [("md_0".to_owned(), "Earlier progress.".to_owned()), ("md_1".to_owned(), " Later progress.".to_owned())]);
        assert_eq!((fake.sent_cards().len(), fake.texts().len()), (1, 0));
    });
}

#[test]
fn a_failure_after_usable_text_is_partial() {
    paused(async {
        let fake = Fake::new();
        let usable = create(&fake, |input| input.locale = Locale::Zh).await;
        say(&usable, "已完成的正文。").await;
        advance(20).await;
        assert!(usable.fail("模型容量不足。").await.unwrap());
        let last = body(&fake.last());
        assert!(["部分完成", "已完成的正文。", "以上内容可能不完整"].iter().all(|text| last.contains(text)), "{last}");

        // "partial" must mean part of the ANSWER arrived: a narration followed
        // by a tool call and then a crash produced none.
        let tool = json!({ "type": "tool_use", "toolName": "Bash", "toolInput": { "command": "ls" }, "toolUseId": "t1" });
        let fake = Fake::new();
        let narrated = create(&fake, |input| input.locale = Locale::Zh).await;
        say(&narrated, "我先检查一下依赖。").await;
        advance(20).await;
        apply(&narrated, tool.clone()).await;
        advance(450).await;
        assert!(!narrated.fail("引擎异常退出。").await.unwrap());
        assert!(!fake.updates().iter().any(|(_, card)| body(card).contains("部分完成")));

        let resumed = card(&Fake::new()).await;
        say(&resumed, "我先检查一下依赖。").await;
        apply(&resumed, tool).await;
        apply(&resumed, json!({ "type": "tool_result", "toolUseId": "t1", "output": "ok" })).await;
        say(&resumed, "检查完毕，答案的前半部分是……").await;
        assert!(resumed.fail("引擎异常退出。").await.unwrap());
    });
}

#[test]
fn a_new_attempt_does_not_inherit_the_text_of_the_one_before() {
    paused(async {
        let fake = Fake::new();
        let card = card(&fake).await;
        apply(&card, json!({ "type": "assistant_text", "text": "第一轮给出了很长但已被判定需要重试的内容，这一段不能冒充第二轮的最终回答。" })).await;
        advance(20).await;
        card.begin_answer_attempt();
        let current = "第二轮已经完成复查，这是本轮应当交付给用户的完整结论，不能与第一轮内容串在一起。";
        apply(&card, json!({ "type": "assistant_text", "text": current })).await;
        assert_eq!(card.resolve_final_text("在跑了。", None), current);
        finish(&card, "在跑了。").await;
        assert_eq!(fake.last().body["body"]["elements"][1].str_prop("content"), Some(current));
    });
}

/// Recorded from agy 1.5.14 on 2026-11-22: the reply of a finished native /goal
/// ends with this comment.
#[test]
fn the_goal_marker_of_agy_is_not_shown() {
    paused(async {
        let (fake, reply) = (Fake::new(), "已在当前目录创建并确认文件，内容确认为单行 `goal-ok`。 <!-- GOAL_COMPLETE -->");
        assert_eq!(clean_card_text(reply, Locale::Zh), "已在当前目录创建并确认文件，内容确认为单行 `goal-ok`。");
        let card = create(&fake, |input| input.locale = Locale::Zh).await;
        apply(&card, json!({ "type": "tool_use", "toolName": "write_file", "toolUseId": "t1", "toolInput": {} })).await;
        apply(&card, json!({ "type": "tool_result", "toolUseId": "t1", "output": "ok" })).await;
        say(&card, reply).await;
        finish(&card, reply).await;
        let last = body(&fake.last());
        assert!(!last.contains("GOAL_COMPLETE"));
        assert_eq!(last.matches("内容确认为单行").count(), 2, "the summary line and the answer, not the process");
        let text = "agy 在目标完成时会输出 `<!-- GOAL_COMPLETE -->` 这个标记，App 不显示它。";
        assert_eq!(clean_card_text(text, Locale::Zh), text);
    });
}

#[test]
fn a_recovered_attempt_keeps_the_links_of_its_sources() {
    let (marker, link) = ("\u{e200}cite\u{e202}turn2search5\u{e201}", "[example.com](<https://example.com/source>)");
    for method in ["finish", "begin_delivery", "fail_delivery"] {
        paused(async move {
            let fake = Fake::new();
            let card = card(&fake).await;
            let source = json!({ "refId": "turn2search5", "url": "https://example.com/source", "title": "Example source" });
            apply(&card, json!({ "type": "tool_result", "toolName": "WebSearch", "sources": [source] })).await;
            card.begin_answer_attempt();
            let raw = format!("Recovered evidence {marker}");
            say(&card, &raw).await;
            // A new adapter attempt cannot resolve the first attempt's ref. Final
            // delivery pre-cleans the returned result before handing it to the card.
            let answer = clean_card_text(&card.resolve_final_text(&raw, None), Locale::En);
            assert_eq!(answer, format!("Recovered evidence {link}"));
            match method {
                "finish" => finish(&card, &answer).await,
                "begin_delivery" => drop(card.begin_delivery(&answer).await.unwrap()),
                _ => drop(card.fail_delivery(&answer, "Delivery fixture failure").await.unwrap()),
            }
            let rendered = body(&fake.last());
            assert!(rendered.contains(link) && !rendered.contains("Source link unavailable") && rendered.contains(r#""element_id":"md_0""#));
            assert_eq!(elements(&fake.last()).matches("Recovered evidence").count(), 1);
        });
    }
}

#[test]
fn the_work_of_a_child_stays_out_of_the_answer_and_gets_its_own_card_later() {
    paused(async {
        let fake = Fake::new();
        let presenter = create_scoped_run_presentation(ScopedRunContext {
            channel: fake.clone(),
            chat_id: "chat-1".to_owned(),
            conversation_key: "lark:chat-1".to_owned(),
            reply_to: Some("request-a".to_owned()),
            reply_in_thread: false,
            locale: Locale::En,
        });
        let card = card(&fake).await;
        let foreground = ForegroundCard::shared(card.clone());
        let scoped = async |inner: Value| {
            let child = json!({ "id": "child-a", "kind": "subagent", "parentCallId": "agent-a" });
            let options = ScopedRunOptions { foreground: Some(foreground.clone()), foreground_inactive: false };
            presenter.apply(&event(&json!({ "type": "scoped", "scope": child, "origin": "bound", "event": inner })), options).await.unwrap();
        };
        say(&card, "Parent answer").await;
        scoped(json!({ "type": "tool_use", "toolName": "Read", "toolUseId": "child-read" })).await;
        scoped(json!({ "type": "thinking", "text": "Public child thought" })).await;
        finish(&card, "Parent answer").await;
        let records = |card: &Card, text: &str| stringify(&json!(card.run.as_ref().unwrap().entries)).contains(text);
        assert_eq!(fake.visible().len(), 1);
        let main = fake.last();
        assert!(records(&main, "Public child thought") && !body(&main).contains("Public child thought"));
        scoped(json!({ "type": "tool_result", "toolUseId": "child-read", "output": "Late child receipt" })).await;
        scoped(json!({ "type": "scope_status", "status": "done" })).await;
        advance(200).await;
        let messages = fake.visible();
        assert_eq!(messages.len(), 2);
        assert_eq!(card_text(&messages[0], 0, 0), card_text(&main, 0, 0), "the finished card does not change");
        assert!(records(&messages[1], "Public child thought") && records(&messages[1], "Late child receipt"));
        assert_eq!(phase(&messages[1]), "done");
        assert!(body(&messages[1]).contains("Subagent execution has finished"));
    });
}

#[test]
fn an_answer_goes_into_a_new_card_when_the_old_one_cannot_be_updated() {
    paused(async {
        let fake = Fake::failing(|call| matches!(call, Call::Update { .. }));
        let updated = card(&fake).await;
        say(&updated, "the final answer").await;
        let result = updated.finish("the final answer", FinishOptions::default()).await.unwrap();
        assert_eq!((result.shown, result.reason), (true, RunFinishReason::FreshCard));
        assert_eq!(fake.recalled(), ["sent-1"], "no card stays in \"running\" beside the answer");
        assert!(body(&fake.shown("sent-2")).contains("the final answer") && fake.texts().is_empty());

        // What follows goes to the new card, and the answer is not sent twice.
        let fake = Fake::failing(|call| matches!(call, Call::Update { id, .. } if id == "sent-1"));
        let replaced = card(&fake).await;
        replaced.begin_delivery("replacement answer").await.unwrap();
        finish(&replaced, "replacement answer").await;
        assert_eq!(fake.sent_cards().iter().filter(|card| body(card).contains("replacement answer")).count(), 1);
        assert_eq!(fake.recalled(), ["sent-1"]);
        assert_eq!(fake.updates().iter().filter(|(id, _)| id == "sent-2").count(), 1);
        assert_eq!(phase(&fake.shown("sent-2")), "done");
    });
}

#[test]
fn a_suspended_goal_answers_in_text_when_no_card_can() {
    paused(async {
        let cards = Cell::new(0);
        let fake = Fake::failing(move |call| {
            let sends = matches!(call, Call::Send { input: SendInput::Card(_), .. });
            cards.set(cards.get() + usize::from(sends));
            matches!(call, Call::Update { .. }) || sends && cards.get() > 1
        });
        let card = create(&fake, |input| input.goal_objective = Some("Finish the sample".to_owned())).await;
        assert!(body(&fake.sent_cards()[0]).contains("Finish the sample"));
        card.interrupt(Some("Verified partial work. Goal paused; use /goal resume.")).await.unwrap();
        assert!(fake.texts().iter().any(|text| text.contains("Verified partial work")));
    });
}

/// A scheduled run: nothing settles its card later, so progress it shows is
/// overwritten only after a copy of it exists.
#[test]
fn shown_progress_is_saved_before_a_smaller_card_replaces_it() {
    const PROGRESS: &str = "已核对非投递进展";
    for (saved, by_receipt) in [(false, false), (true, false), (true, true)] {
        paused(async move {
            let order = Rc::<RefCell<Vec<&str>>>::default();
            let log = order.clone();
            let fake = Fake::failing(move |call| match (call, call.card().map(body)) {
                (_, Some(card)) if card.contains("运行上限") && card.contains(PROGRESS) => true,
                (Call::Update { .. }, Some(card)) if card.contains("运行上限") => {
                    log.borrow_mut().push("minimal");
                    false
                }
                (_, None) => {
                    log.borrow_mut().push("copy");
                    !saved
                }
                _ => false,
            });
            let card = create(&fake, |input| {
                input.locale = Locale::Zh;
                input.settled_by_delivery_ack = by_receipt;
            })
            .await;
            say(&card, PROGRESS).await;
            advance(200).await;
            card.runtime_limit(1.0).await.unwrap();
            advance(5_000).await;
            let copies: Vec<String> = fake.texts();
            if saved && !by_receipt {
                assert_eq!(*order.borrow(), ["copy", "minimal"]);
                assert!(copies[0].contains("停止前的最后进展（非最终结果）") && copies[0].contains(PROGRESS), "{copies:?}");
            } else {
                assert!(!order.borrow().contains(&"minimal"));
                assert!(body(&fake.shown("sent-1")).contains(PROGRESS));
            }
            if by_receipt {
                // The Hub settles the card with the receipt and keeps its text;
                // only the notice goes out beside it.
                assert!(copies.iter().all(|text| !text.contains(PROGRESS)), "{copies:?}");
                assert!(copies.iter().any(|text| text.contains("运行上限")), "{copies:?}");
            }
        });
    }
}

#[test]
fn short_progress_ends_in_place_without_a_copy() {
    paused(async {
        let fake = Fake::failing(|call| call.text().is_some());
        let card = create(&fake, |input| input.locale = Locale::Zh).await;
        say(&card, "已完成前 2 步短文本核对，正在准备第 3 步。").await;
        advance(200).await;
        card.runtime_limit(1.0).await.unwrap();
        let last = body(&fake.last());
        assert!(last.contains("已完成前 2 步短文本核对，正在准备第 3 步。") && last.contains("运行上限") && !last.contains("正在输出"));
        assert_eq!((fake.updates().len(), fake.texts().len()), (2, 0));
    });
}

#[test]
fn an_answered_question_continues_below_and_leaves_no_empty_card() {
    paused(async {
        let ask = json!({ "type": "tool_use", "toolName": "AskUserQuestion", "toolUseId": "ask_1", "toolInput": {} });
        // Nothing but the question: the card in front of it goes away.
        let fake = Fake::new();
        let immediate = card(&fake).await;
        apply(&immediate, ask.clone()).await;
        advance(200).await;
        immediate.split_continuation(Some(ContinuationAnchor { after_action_id: Some("action".to_owned()), ..Default::default() })).await.unwrap();
        say(&immediate, "已直接按选择执行。").await;
        finish_turn(&immediate, "已直接按选择执行。", None).await;
        assert_eq!(fake.recalled(), ["sent-1"]);
        let cards = fake.visible();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].body["appRunSegment"], json!({ "index": 1, "afterActionId": "action" }));

        // With a preface it stays, and the answer does not repeat it.
        let fake = Fake::new();
        let prefaced = card(&fake).await;
        say(&prefaced, "先向你确认发布策略：").await;
        apply(&prefaced, ask).await;
        prefaced.split_continuation(below("ask-card")).await.unwrap();
        say(&prefaced, "已按稳妥模式完成。").await;
        finish_turn(&prefaced, "先向你确认发布策略：\n\n已按稳妥模式完成。", None).await;
        let cards = fake.visible();
        assert_eq!(cards.len(), 2);
        assert!(body(&cards[0]).contains("先向你确认发布策略：") && phase(&cards[0]) == "done" && !has_stop(&cards[0]));
        assert!(body(&cards[1]).contains("已按稳妥模式完成。") && !body(&cards[1]).contains("先向你确认发布策略：") && phase(&cards[1]) == "done");
    });
}

#[test]
fn the_text_of_a_turn_is_cut_once_at_the_part_that_is_already_shown() {
    let cases = [
        // (shown before the split, streamed after it, final text, its scope, the answer)
        ("Checkpoint", "", "Checkpointing stays enabled.", None, "Checkpointing stays enabled."),
        ("Status", "", "Status\nEverything is ready.", Some(AnswerScope::Segment), "Status\nEverything is ready."),
        ("PRE-STEER", "CONTINUATION", "PRE-STEER\n\nCONTINUATION online.", Some(AnswerScope::Turn), "CONTINUATION online."),
        ("Status", "", "Status\nStatus\nDone", Some(AnswerScope::Turn), "Status\nDone"),
        ("Status", "Status\nReady", "Status\nReady", None, "Status\nReady"),
    ];
    for (before, after, text, scope, answer) in cases {
        paused(async move {
            let fake = Fake::new();
            let card = card(&fake).await;
            say(&card, before).await;
            card.split_continuation(below("steer")).await.unwrap();
            if !after.is_empty() {
                say(&card, after).await;
            }
            assert_eq!(card.resolve_final_text(text, scope), answer);
            finish_turn(&card, text, scope).await;
            let cards = fake.visible();
            assert_eq!(cards.len(), 2);
            assert_eq!(texts(&cards[0]), [("md_0".to_owned(), before.to_owned())]);
            assert_eq!(texts(&cards[1]).last().unwrap().1, answer);
        });
    }
}

#[test]
fn a_card_in_front_of_a_split_is_sealed_again_until_it_is() {
    paused(async {
        let refused = Rc::new(Cell::new(0));
        let count = refused.clone();
        let fake = Fake::failing(move |call| {
            let refuse = matches!(call, Call::Update { id, .. } if id == "sent-1") && (1..=2).contains(&count.get());
            count.set(count.get() + usize::from(refuse));
            refuse
        });
        let card = create(&fake, |input| input.locale = Locale::Zh).await;
        say(&card, "旧卡已发布内容").await;
        advance(200).await;
        refused.set(1);
        card.split_continuation(below("steer")).await.unwrap();
        assert_eq!(refused.get(), 3, "the full and the compact card were refused");
        say(&card, "新卡续答完成").await;
        finish_turn(&card, "新卡续答完成", None).await;
        let cards = fake.visible();
        assert_eq!(cards.len(), 2);
        assert!(body(&cards[0]).contains("旧卡已发布内容") && phase(&cards[0]) == "done" && !has_stop(&cards[0]));
        assert!(body(&cards[1]).contains("新卡续答完成") && phase(&cards[1]) == "done");
    });
}

/// Two adoptions in a row while the first continuation card is on its way.
#[test]
fn the_output_between_two_splits_is_kept_and_cut_from_the_answer() {
    for scope in [AnswerScope::Turn, AnswerScope::Segment] {
        paused(async move {
            let (gate, sends) = (Deferred::<()>::new(), Cell::new(0));
            let held = gate.clone();
            let fake = Fake::answering(move |_, call| {
                sends.set(sends.get() + usize::from(matches!(call, Call::Send { .. })));
                let wait = (sends.get() == 2 && matches!(call, Call::Send { .. })).then(|| held.promise());
                Box::pin(async move {
                    if let Some(wait) = wait {
                        wait.await?;
                    }
                    Ok(())
                })
            });
            let card = card(&fake).await;
            say(&card, "BEFORE-FIRST").await;
            advance(200).await;
            let first = (card.clone(), below("steer-one"));
            let first = tokio::task::spawn_local(async move { first.0.split_continuation(first.1).await });
            settle().await;
            say(&card, "BETWEEN-STEERS").await;
            let second = (card.clone(), below("steer-two"));
            let second = tokio::task::spawn_local(async move { second.0.split_continuation(second.1).await });
            settle().await;
            let streamed = scope == AnswerScope::Segment;
            if streamed {
                say(&card, "AFTER-SECOND").await;
            }
            // The turn ends before the paused card is there.
            let ended = card.clone();
            let ended = tokio::task::spawn_local(async move {
                let text = if streamed { "AFTER-SECOND" } else { "BEFORE-FIRST\n\nBETWEEN-STEERS\n\nAFTER-SECOND" };
                finish_turn(&ended, text, Some(scope)).await;
            });
            settle().await;
            gate.resolve(());
            first.await.unwrap().unwrap();
            second.await.unwrap().unwrap();
            ended.await.unwrap();
            let shown: Vec<Vec<String>> = fake.visible().iter().map(|card| texts(card).into_iter().map(|(_, text)| text).collect()).collect();
            assert_eq!(shown, [["BEFORE-FIRST"], ["BETWEEN-STEERS"], ["AFTER-SECOND"]]);
            let anchors: Vec<Value> = fake.visible().iter().map(|card| card.body["appRunSegment"].clone()).collect();
            assert_eq!(anchors[0], json!({ "index": 0, "continued": true }));
            assert_eq!(anchors[1], json!({ "index": 1, "afterMessageId": "steer-one", "continued": true }));
            assert_eq!(anchors[2], json!({ "index": 2, "afterMessageId": "steer-two", "priorAnchors": [{ "afterMessageId": "steer-one" }] }));
        });
    }
}

#[test]
fn retiring_a_create_during_retry_keeps_the_next_segment() {
    paused(async {
        let retry = Rc::new(Cell::new(false));
        let (entered, release) = (Deferred::<()>::new(), Deferred::<()>::new());
        let (ready, held, retrying) = (entered.clone(), release.clone(), retry.clone());
        let fake = Fake::answering(move |_, call| {
            let index = match call {
                Call::Send { input: SendInput::Card(card), .. } => card.body["appRunSegment"].i64_prop("index"),
                _ => None,
            };
            let wait = match index {
                Some(1 | 2) if !retrying.get() => return Box::pin(async { Err(tb_js::JsError::new("offline")) }),
                Some(1) => {
                    ready.resolve(());
                    Some(held.promise())
                }
                _ => None,
            };
            Box::pin(async move {
                if let Some(wait) = wait {
                    wait.await?;
                }
                Ok(())
            })
        });
        let card = card(&fake).await;
        for (text, anchor) in [("ZERO", "a"), ("RETAINED", "b"), ("STILL-PENDING", "c")] {
            say(&card, text).await;
            card.split_continuation(below(anchor)).await.unwrap();
        }
        retry.set(true);
        let end = async {
            entered.promise().await.unwrap();
            card.resolve_final_text("RETAINED and final", Some(AnswerScope::Turn));
            release.resolve(());
        };
        let (result, _) = tokio::join!(card.settle_pending_splits(), end);
        result.unwrap();
        assert!(fake.visible().iter().any(|card| body(card).contains("STILL-PENDING")));
    });
}

#[test]
fn a_late_older_segment_does_not_end_the_one_that_is_streaming() {
    paused(async {
        let refuse = Rc::new(Cell::new(true));
        let refused = refuse.clone();
        let fake = Fake::failing(move |call| {
            refused.get() && matches!(call, Call::Send { input: SendInput::Card(card), .. } if card.body["appRunSegment"].i64_prop("index") == Some(1))
        });
        let card = card(&fake).await;
        say(&card, "SEG-ZERO").await;
        advance(200).await;
        card.split_continuation(below("steer-a")).await.unwrap();
        say(&card, "SEG-ONE-DELAYED").await;
        card.split_continuation(below("steer-b")).await.unwrap();
        say(&card, "SEG-TWO-LIVE").await;
        advance(200).await;
        let find = |text: &str| fake.visible().into_iter().find(|card| body(card).contains(text));
        assert!(find("SEG-TWO-LIVE").is_some() && find("SEG-ONE-DELAYED").is_none());
        refuse.set(false);
        advance(2_500).await;
        assert_eq!(phase(&find("SEG-ONE-DELAYED").expect("the retried card")), "done");
        let live = find("SEG-TWO-LIVE").unwrap();
        assert!(has_stop(&live) && phase(&live) == "answering", "{}", phase(&live));
        say(&card, "\nSEG-TWO-DONE").await;
        finish_turn(&card, "SEG-TWO-LIVE\nSEG-TWO-DONE", Some(AnswerScope::Segment)).await;
        assert_eq!(fake.visible().len(), 3);
        assert_eq!(phase(&find("SEG-TWO-DONE").unwrap()), "done");
    });
}

#[test]
fn a_continuation_that_cannot_be_updated_is_replaced() {
    paused(async {
        let fake = Fake::failing(|call| matches!(call, Call::Update { id, card, .. } if id == "sent-2" && phase(card) == "done"));
        let card = card(&fake).await;
        say(&card, "首段正文").await;
        card.split_continuation(below("steer")).await.unwrap();
        say(&card, "同段唯一终稿").await;
        advance(200).await;
        finish_turn(&card, "首段正文\n\n同段唯一终稿", Some(AnswerScope::Turn)).await;
        assert_eq!(fake.recalled(), ["sent-2"]);
        let cards = fake.visible();
        assert_eq!(cards.len(), 2);
        assert!(body(&cards[1]).contains("同段唯一终稿") && phase(&cards[1]) == "done");
        assert_eq!(cards[1].body["appRunSegment"], json!({ "index": 1, "afterMessageId": "steer" }), "the same place in the run");
    });
}
