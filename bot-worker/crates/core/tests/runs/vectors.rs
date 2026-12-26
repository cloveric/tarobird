//! Replays the runs of `bot-worker/vectors/run-card.ts` and compares every
//! call to the channel, its time and its card, and every result.
//!
//! `RUN_CARD_VECTORS` names another file, for a longer comparison than the
//! recorded one; `RUN_CARD_ONLY` one seed.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use tb_core::run_card::{AnswerScope, FinishOptions, RunCard, RunCardInput, RunFinishReason, RunFinishResult, RunPhase, create_run_card_controller};
use tb_core_api::{ContinuationAnchor, ManagedCard, QueueCard, SendInput, SteerInputIdentity};
use tb_engine_api::Locale;
use tb_js::json::{Value, ValueExt, json, parse, stringify};
use tb_js::{AbortController, JsError, Promise, Res, time};
use tokio::time::Instant;

use crate::common::{Call, Card, Fake, card_text, digest, event, paused, settle, sleep};

/// The reference predates the frozen-segment marker. Validate it separately
/// before comparing every original property and the complete call sequence.
fn reference_digest(card: &Card, started: i64, wall: i64) -> String {
    if card.body.get("appRunSegment").and_then(|meta| meta.get("continued")).is_none() {
        return digest(&card_text(card, started, wall));
    }
    let mut original = card.clone();
    let meta = original.body["appRunSegment"].as_object_mut().unwrap();
    assert_eq!(meta.remove("continued"), Some(json!(true)));
    if let Some(run) = &original.run {
        assert_eq!(run.summary.phase, tb_protocol::run::RunPhase::Done);
    }
    digest(&card_text(&original, started, wall))
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.str_prop(key).map(str::to_owned)
}

fn result(result: RunFinishResult) -> Value {
    let reason = match result.reason {
        RunFinishReason::Fit => "fit",
        RunFinishReason::TooBig => "too-big",
        RunFinishReason::FreshCard => "fresh-card",
        RunFinishReason::UpdateFailed => "update-failed",
    };
    let mut value = json!({ "shown": result.shown, "reason": reason });
    let shown = [("noticeShown", result.notice_shown), ("progressShown", result.progress_shown), ("backupAttempted", result.backup_attempted.then_some(true))];
    for (key, flag) in shown {
        if let Some(flag) = flag {
            value[key] = json!(flag);
        }
    }
    if let Some(progress) = result.unpublished_progress {
        value["unpublishedProgress"] = json!(progress);
    }
    value
}

fn anchor(step: &Value) -> Option<ContinuationAnchor> {
    let anchor = step.prop("anchor")?;
    let client_msg = anchor.prop("afterClientMsg").map(|msg| (text(msg, "userId").unwrap(), text(msg, "requestId").unwrap()));
    Some(ContinuationAnchor { after_message_id: text(anchor, "afterMessageId"), after_action_id: text(anchor, "afterActionId"), after_client_msg: client_msg })
}

/// Starts the step as a call without `await`: its synchronous part runs now.
fn start(card: &RunCard, step: &Value, abort: &AbortController, resolved: &RefCell<String>) -> Promise<Value> {
    let (card, step) = (card.clone(), step.clone());
    let answer = text(&step, "text").unwrap_or_else(|| resolved.borrow().clone());
    match step.str_prop("op").unwrap() {
        "apply" => {
            let applied = card.apply(event(step.prop("event").unwrap()));
            return Promise::start(async move { applied.await.map(|()| Value::Null) });
        }
        "phase" => card.set_phase(match step.str_prop("phase").unwrap() {
            "waiting_approval" => RunPhase::WaitingApproval,
            "waiting_answer" => RunPhase::WaitingAnswer,
            _ => RunPhase::Working,
        }),
        "attempt" => card.begin_answer_attempt(),
        "goal" => card.set_goal_objective(step.str_prop("objective").unwrap()),
        "abort" => abort.abort(),
        "resolve" => {
            let scope = step.str_prop("scope").map(|scope| if scope == "turn" { AnswerScope::Turn } else { AnswerScope::Segment });
            let text = card.resolve_final_text(&answer, scope);
            if step.bool_prop("into") == Some(true) {
                resolved.replace(text.clone());
            }
            return Promise::resolved(json!(text));
        }
        _ => {
            return Promise::start(async move {
                let (error, minutes) = (text(&step, "error").unwrap_or_default(), step.f64_prop("minutes").unwrap_or(0.0));
                Ok(match step.str_prop("op").unwrap() {
                    "steer" => {
                        let input = step.prop("input").unwrap();
                        let field = |key| text(input, key).unwrap();
                        card.mark_steer(SteerInputIdentity { request_id: field("requestId"), user_id: field("userId"), target_id: field("targetId") }).await?;
                        Value::Null
                    }
                    "split" => card.split_continuation(anchor(&step)).await.map(|()| Value::Null)?,
                    "settle" => card.settle_pending_splits().await.map(|()| Value::Null)?,
                    "delivery" => result(card.begin_delivery(&answer).await?),
                    "finish" => {
                        let files = step.arr_prop("fileMessageIds").map(|files| files.iter().map(|id| id.as_str().unwrap().to_owned()).collect());
                        let options = FinishOptions { goal_turn_ended: step.bool_prop("goalTurnEnded") == Some(true), file_message_ids: files };
                        result(card.finish(&answer, options).await?)
                    }
                    "failDelivery" => result(card.fail_delivery(&answer, &error).await?),
                    "finishPartial" => result(card.finish_partial(&answer, &error).await?),
                    "fail" => json!(if card.fail(&answer).await? { "partial" } else { "error" }),
                    "interrupt" => card.interrupt(step.str_prop("text")).await.map(|()| Value::Null)?,
                    "discard" => card.discard(step.str_prop("reason") == Some("withdrawn")).await.map(|()| Value::Null)?,
                    "idle" => card.idle_timeout(minutes).await.map(|()| Value::Null)?,
                    "limit" => card.runtime_limit(minutes).await.map(|()| Value::Null)?,
                    op => panic!("unknown step {op}"),
                })
            });
        }
    }
    Promise::resolved(Value::Null)
}

struct Replay {
    calls: Vec<Value>,
    ends: Vec<Value>,
    created: String,
}

async fn replay(run: &Value, wall: i64) -> Replay {
    let (begin, started) = (Instant::now(), time::now_ms());
    let now = move || 1000 + begin.elapsed().as_millis() as u64;
    let calls: Rc<RefCell<Vec<Value>>> = Rc::default();
    let answers = |key: &str| -> RefCell<VecDeque<(u64, Option<String>)>> {
        RefCell::new(run.arr_prop(key).unwrap().iter().map(|answer| (answer.i64_prop("ms").unwrap() as u64, text(answer, "error"))).collect())
    };
    let (answers, text_answers) = (answers("answers"), answers("textAnswers"));
    let log = calls.clone();
    let channel = Fake::answering(move |_, call| {
        let entry = match call {
            Call::Send { to, input, options, .. } => {
                let options = format!("{to} {} {}", options.reply_to.as_deref().unwrap_or("-"), if options.reply_in_thread { "thread" } else { "-" });
                match input {
                    SendInput::Card(card) => json!([now(), "send", options, "card", reference_digest(card, started, wall)]),
                    SendInput::Markdown(text) => json!([now(), "send", options, "markdown", text]),
                    SendInput::Text(text) => json!([now(), "send", options, "text", text]),
                    other => panic!("unexpected {other:?}"),
                }
            }
            Call::Update { id, card, plan } => json!([now(), "update", id, if *plan { "plan" } else { "-" }, reference_digest(card, started, wall)]),
            Call::Recall(id) => json!([now(), "recall", id]),
        };
        log.borrow_mut().push(entry);
        let beside = matches!(call, Call::Send { input: SendInput::Markdown(_), .. });
        let (ms, error) = if beside { &text_answers } else { &answers }.borrow_mut().pop_front().unwrap_or((5, None));
        Box::pin(async move {
            if ms > 0 {
                sleep(ms).await;
            }
            error.map_or(Ok(()), |error| Err(JsError::new(error)))
        })
    });
    let (options, abort) = (run.prop("options").unwrap(), AbortController::new());
    let flag = |key: &str| options.bool_prop(key) == Some(true);
    if flag("abortFirst") {
        abort.abort();
    }
    let existing_card = options.str_prop("existing").map(|kind| QueueCard {
        message_id: "queued-1".to_owned(),
        handle: (kind == "managed").then(|| ManagedCard::new("queued-1")),
        on_cancelled: None,
    });
    let created = create_run_card_controller(RunCardInput {
        channel,
        chat_id: "chat-1".to_owned(),
        conversation_key: "lark:chat-1".to_owned(),
        group: flag("group"),
        group_discussion: flag("groupDiscussion"),
        teamwork_input: flag("teamworkInput"),
        reply_to: text(options, "replyTo"),
        reply_in_thread: flag("replyInThread"),
        locale: Locale::from_name(options.str_prop("locale").unwrap()).unwrap(),
        existing_card,
        goal_objective: text(options, "goalObjective"),
        element_stream: true,
        abort_signal: Some(abort.signal()),
        settled_by_delivery_ack: flag("settledByDeliveryAck"),
    })
    .await;
    // What the original does between creation and the first step takes no time,
    // but a card created during a stop already sends an update.
    let ends: Rc<RefCell<Vec<Value>>> = Rc::default();
    let created = match created {
        Ok(Some(card)) => {
            let from = run.i64_prop("start").unwrap() as u64;
            sleep(from.saturating_sub(now())).await;
            settle().await;
            let (steps, resolved) = (run.arr_prop("steps").unwrap(), RefCell::new(String::new()));
            for (index, step) in steps.iter().enumerate() {
                match step.i64_prop("wait").unwrap() {
                    0 => {}
                    wait => sleep(wait as u64).await,
                }
                let (work, ends, applies) = (start(&card, step, &abort, &resolved), ends.clone(), step.str_prop("op") == Some("apply"));
                let ended = Promise::start(async move {
                    let value = work.await.unwrap_or_else(|error| json!({ "rejected": error.message() }));
                    if !applies || !value.is_null() {
                        ends.borrow_mut().push(json!([index, now(), value]));
                    }
                    Ok(())
                });
                if step.bool_prop("wait_done") == Some(true) {
                    let _: Res = ended.await;
                }
            }
            ends.borrow_mut().push(json!([steps.len(), now(), card.is_finished()]));
            "card".to_owned()
        }
        Ok(None) => "none".to_owned(),
        Err(error) => error.message().to_owned(),
    };
    // Everything that is still to come: retries end within this time.
    sleep(120_000).await;
    let mut ends = ends.take();
    ends.sort_by_key(|end| end[0].as_u64());
    Replay { calls: calls.take(), ends, created }
}

#[test]
fn every_call_and_result_matches_the_original() {
    let file = std::env::var("RUN_CARD_VECTORS").unwrap_or_else(|_| format!("{}/../../vectors/run-card.json", env!("CARGO_MANIFEST_DIR")));
    let only = std::env::var("RUN_CARD_ONLY").ok();
    let vectors = parse(&std::fs::read_to_string(file).expect("recorded results")).expect("JSON");
    let (wall, mut calls, mut failed) = (vectors.i64_prop("wall").unwrap(), 0, Vec::new());
    let short = |value: Option<&Value>| {
        value.map_or("nothing".to_owned(), |value| stringify(value).chars().take(if std::env::var("RUN_CARD_FULL").is_ok() { 20_000 } else { 400 }).collect())
    };
    for run in vectors.arr_prop("runs").unwrap() {
        let seed = run.i64_prop("seed").unwrap();
        if only.as_ref().is_some_and(|only| *only != seed.to_string()) {
            continue;
        }
        paused(async {
            let replay = tokio::time::timeout(Duration::from_secs(100_000), replay(run, wall)).await.expect("the run ends");
            let compare = |what: &str, actual: &[Value], expected: &[Value]| {
                let first = (0..actual.len().max(expected.len())).find(|index| actual.get(*index) != expected.get(*index))?;
                Some(format!("run {seed}, {what} {first}\n  actual   {}\n  expected {}", short(actual.get(first)), short(expected.get(first))))
            };
            // A text goes out beside the chain of card updates: which of the two
            // comes first within one millisecond means nothing.
            let ordered = |calls: &[Value]| {
                let mut calls = calls.to_vec();
                calls.sort_by_key(|call| (call[0].as_u64(), call[3] != "markdown"));
                calls
            };
            let expected = ordered(run.arr_prop("calls").unwrap());
            let difference = compare("call", &ordered(&replay.calls), &expected).or_else(|| compare("end", &replay.ends, run.arr_prop("ends").unwrap()));
            calls += expected.len();
            failed.extend(difference);
            assert_eq!(Some(replay.created.as_str()), run.str_prop("created"), "run {seed}");
        });
    }
    assert!(failed.is_empty(), "{} runs differ\n{}", failed.len(), failed[..failed.len().min(5)].join("\n"));
    println!("{calls} calls");
    assert!(calls > 0);
}
