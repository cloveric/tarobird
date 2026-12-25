//! What delivery does while a turn runs or waits: background answers of Team
//! work, questions, and answers that split the running reply card.
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use support::{TestChannel, local, paused, runtime, temp, write};
use tb_core_api::ApprovalInput;
use tb_core_api::*;
use tb_delivery::approval_hook::set_request_core_approval;
use tb_delivery::background_task_delivery::deliver_background_task_response;
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};
use tb_delivery::delivery::*;
use tb_delivery::engine_question::{EngineQuestion, deliver_engine_question};
use tb_delivery::teamwork_background_answer::{TEAMWORK_BACKGROUND_ANSWER_ERROR, await_teamwork_background_answer};
use tb_engine_api::*;
use tb_engine_kit::engine_timeouts::ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS;
use tb_js::json::ValueExt;
use tb_js::time::sleep;
use tb_js::{AbortController, JsError, Promise, Res, Value, json};

fn event(value: Value) -> EngineStreamEvent {
    serde_json::from_value(value).unwrap()
}
fn started() -> Value {
    json!({ "type": "background_task_started", "taskId": "own-task", "toolUseId": "own-call", "origin": "bound" })
}
fn review() -> Value {
    json!({ "type": "task_notification", "taskId": "own-task", "origin": "bound", "status": "completed", "text": "Verified", "reviewedAnswer": true })
}
fn with(mut value: Value, key: &str, change: impl Into<Value>) -> Value {
    value[key] = change.into();
    value
}
fn launch(id: &str) -> Value {
    json!({ "type": "tool_use", "toolName": "Bash", "toolUseId": id, "toolInput": { "run_in_background": true } })
}

struct Waiting {
    result: Promise<String>,
    observe: Rc<RefCell<Option<EventSink>>>,
    delivered: Rc<RefCell<Vec<EngineStreamEvent>>>,
    answered: Rc<Cell<usize>>,
    controller: AbortController,
}

impl Waiting {
    /// Starts a turn whose events are `events`, followed by the text `text`.
    async fn start(events: Vec<Value>, text: &'static str) -> Self {
        let (observe, delivered, answered, controller) =
            (Rc::<RefCell<Option<EventSink>>>::default(), Rc::<RefCell<Vec<_>>>::default(), Rc::<Cell<usize>>::default(), AbortController::new());
        let sink = delivered.clone();
        let input = TurnInput {
            on_engine_event: Some(Rc::new(move |event| {
                sink.borrow_mut().push(event);
                Promise::resolved(())
            })),
            abort_signal: Some(controller.signal()),
            ..Default::default()
        };
        let (seen, count) = (observe.clone(), answered.clone());
        let result = Promise::start(async move {
            let run = async move |input: TurnInput| {
                let observe = input.on_engine_event.clone().unwrap();
                *seen.borrow_mut() = Some(observe.clone());
                for value in events {
                    observe(event(value)).await?;
                }
                Ok(TurnResponse::from(AdapterResponse { text: text.into(), ..Default::default() }))
            };
            let done = await_teamwork_background_answer(input, run, move || count.set(count.get() + 1)).await?;
            Ok(done.response.text)
        });
        sleep(1).await;
        Self { result, observe, delivered, answered, controller }
    }
    async fn see(&self, value: Value) {
        let observe = self.observe.borrow().clone().unwrap();
        observe(event(value)).await.unwrap();
    }
    async fn fails(&self) {
        assert!(self.result.clone().await.unwrap_err().is(TEAMWORK_BACKGROUND_ANSWER_ERROR));
    }
}

#[test]
fn an_owned_silent_render_may_run_for_hours() {
    for with_receipt in [true, false] {
        paused(async {
            let first = if with_receipt { vec![launch("own-call"), started()] } else { vec![launch("own-call")] };
            let turn = Waiting::start(first, "Waiting").await;
            sleep(150_000).await;
            if !with_receipt {
                turn.see(started()).await;
            }
            turn.see(with(review(), "taskId", "unrelated")).await;
            turn.see(with(review(), "origin", "unattributed")).await;
            sleep(2 * 60 * 60_000).await;
            turn.see(json!({ "type": "background_task_finished", "origin": "bound", "taskId": "own-task", "status": "completed" })).await;
            assert!(!turn.result.is_settled() && turn.answered.get() == 0);
            turn.see(review()).await;
            assert_eq!(turn.result.clone().await.unwrap(), "Verified");
            assert_eq!(turn.answered.get(), 1);
        });
    }
}

#[test]
fn an_unconfirmed_launch_ends_and_a_late_report_stays_visible() {
    paused(async {
        let turn = Waiting::start(vec![launch("own-call")], "Waiting").await;
        sleep(150_000).await;
        turn.see(with(started(), "toolUseId", "unrelated")).await;
        turn.see(with(started(), "origin", "unattributed")).await;
        assert!(!turn.result.is_settled());
        sleep(ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS).await;
        turn.fails().await;
        turn.see(review()).await;
        assert_eq!((turn.answered.get(), turn.delivered.borrow().last()), (0, Some(&event(review()))));
    });
}

#[test]
fn a_missing_sibling_launch_is_noticed_after_the_confirmed_task() {
    paused(async {
        let turn = Waiting::start(vec![launch("own-call"), started()], "Waiting").await;
        turn.see(launch("missing-launch")).await;
        sleep(2 * 60 * 60_000).await;
        turn.see(review()).await;
        sleep(1000).await;
        assert!(!turn.result.is_settled() && turn.answered.get() == 0);
        sleep(ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS).await;
        turn.fails().await;
        assert_eq!(turn.answered.get(), 0);
    });
}

#[test]
fn an_engine_exit_fails_and_a_stop_keeps_a_late_answer_out() {
    paused(async {
        let turn = Waiting::start(vec![launch("own-call"), started()], "Waiting").await;
        turn.see(with(with(with(review(), "reviewedAnswer", false), "reason", "engine_exit"), "status", "failed")).await;
        turn.fails().await;

        let turn = Waiting::start(vec![launch("own-call"), started()], "Waiting").await;
        sleep(45 * 60_000).await;
        turn.controller.abort_with(JsError::new("Stopped by user"));
        assert_eq!(turn.result.clone().await.unwrap_err().message(), "Stopped by user");
        turn.see(review()).await;
        assert_eq!((turn.answered.get(), turn.delivered.borrow().last()), (0, Some(&event(review()))));
    });
}

#[test]
fn a_task_settled_inside_the_turn_counts_only_when_the_turn_answered_it() {
    paused(async {
        let settled = with(with(with(review(), "reviewedAnswer", Value::Null), "reason", "no_result"), "suppressUserDelivery", true);
        for (answered, foreground) in [(true, json!(["own-task"])), (false, Value::Null)] {
            let events = vec![
                launch("own-call"),
                started(),
                json!({ "type": "background_task_finished", "origin": "bound", "taskId": "own-task", "status": "completed" }),
                settled.clone(),
                json!({ "type": "tool_use", "toolName": "Bash", "toolUseId": "poll", "toolInput": { "command": "tail render.log" } }),
                json!({ "type": "result", "text": "Delivered", "foregroundTaskIds": foreground }),
            ];
            let turn = Waiting::start(events, "Delivered").await;
            if answered {
                assert_eq!(turn.result.clone().await.unwrap(), "Delivered");
                assert!(turn.delivered.borrow().contains(&event(settled.clone())));
            } else {
                turn.fails().await;
            }
            assert_eq!(turn.answered.get(), 0);
        }
    });
}

#[test]
fn a_review_that_arrives_during_a_publication_is_published_too() {
    paused(async {
        let call = |id: &str| json!([{ "callId": id, "name": "app_send_file", "arguments": { "path": format!("/tmp/{id}.txt") } }]);
        let first = with(review(), "backgroundArtifacts", call("first"));
        let late = with(with(with(review(), "taskId", "late-task"), "text", "Late"), "backgroundArtifacts", call("late"));
        let published = Rc::<RefCell<Vec<String>>>::default();
        let seen = published.clone();
        let run = async move |input: TurnInput| {
            let observe = input.on_engine_event.clone().unwrap();
            for value in [launch("own-call"), started(), first] {
                observe(event(value)).await?;
            }
            let publish: ArtifactPublisher = Rc::new(move |report: TaskNotification| {
                let (observe, seen, late) = (observe.clone(), seen.clone(), late.clone());
                Box::pin(async move {
                    seen.borrow_mut().push(report.text.clone());
                    if seen.borrow().len() == 1 {
                        for value in [launch("late-call"), with(with(started(), "taskId", "late-task"), "toolUseId", "late-call"), late] {
                            observe(event(value)).await?;
                        }
                    }
                    Ok(TaskNotification { background_artifacts: None, ..report })
                })
            });
            let mut response = TurnResponse::from(AdapterResponse::default());
            response.publish_teamwork_background_artifacts = Some(publish);
            Ok(response)
        };
        let done = await_teamwork_background_answer(TurnInput::default(), run, || {}).await.unwrap();
        assert_eq!((done.response.text.as_str(), published.take()), ("Verified\n\nLate", vec!["Verified".to_owned(), "Late".to_owned()]));
    });
}

fn note(value: Value) -> TaskNotification {
    match event(with(value, "type", "task_notification")) {
        EngineStreamEvent::TaskNotification(note) => *note,
        _ => unreachable!(),
    }
}

#[test]
fn a_background_report_is_one_card_and_its_file_goes_out_once() {
    local(async {
        let (_root, state) = temp();
        let file = write(&format!("{state}/workspace/report.txt"), "verified");
        let report = |text: &str| note(json!({ "origin": "bound", "status": "completed", "text": text }));
        let deliver = async |fake: &Rc<TestChannel>, event: TaskNotification| {
            let input = DeliverResponse::new(fake.channel(), runtime(), "gw_chat", event.text.clone(), state.as_str());
            deliver_background_task_response(DeliverResponse { conversation_key: Some("lark:gw_chat".into()), ..input }, &event, Locale::En).await
        };
        let fake = TestChannel::new();
        deliver(&fake, report(&format!("Final report\n[send-file:{file}]"))).await.unwrap();
        let contents = fake.contents();
        assert_eq!(contents.len(), 2);
        assert_eq!(contents[0]["file"].str_prop("fileName"), Some("report.txt"));
        assert_eq!(contents[1]["card"]["appBackgroundTask"], json!({ "version": 1, "origin": "bound", "status": "done" }));

        // The report says so when the file was refused.
        let fake = TestChannel::new();
        fake.fail_sends(|_, input| matches!(input, SendInput::Media { .. }));
        deliver(&fake, report(&format!("Final report\n[send-file:{file}]"))).await.unwrap();
        assert_eq!(fake.contents().last().unwrap()["card"]["appBackgroundTask"]["delivery"], "unconfirmed");

        // A refused card becomes text, and collected results are not repeated.
        let fake = TestChannel::new();
        fake.fail_sends(|_, input| matches!(input, SendInput::Card(_)));
        deliver(&fake, report("Only words")).await.unwrap();
        assert!(fake.contents().len() == 1 && fake.all().contains("Only words"));
        let fake = TestChannel::new();
        deliver(&fake, TaskNotification { suppress_user_delivery: Some(true), ..report("HIDDEN") }).await.unwrap();
        assert_eq!(fake.calls(), 0);
    });
}

#[test]
fn a_refused_card_becomes_text_without_secrets() {
    local(async {
        let fake = TestChannel::new();
        fake.on_send(|_, input| {
            let refused = matches!(input, SendInput::Card(_));
            Box::pin(async move { if refused { Err(JsError::new("failed with app_secret=sk-live and Authorization: Bearer tenant-token")) } else { Ok(()) } })
        });
        let channel = fake.channel();
        let options = SendOptions { reply_to: Some("msg_1".into()), reply_in_thread: true };
        let card = CardWithFallback {
            channel: &channel,
            chat_id: "gw_chat",
            card: json!({ "schema": "2.0" }).into(),
            fallback_text: "请选择：A / B",
            options,
            locale: Locale::Zh,
        };
        let sent = send_core_card_with_fallback(card).await.unwrap();
        assert!(sent.fallback && sent.message_id == "msg_2");
        let text = fake.contents()[0].str_prop("text").unwrap().to_owned();
        assert!(text.contains("请选择：A / B") && text.contains("app_secret=[redacted]") && text.contains("Bearer [redacted]"));
        assert!(!text.contains("sk-live") && !text.contains("tenant-token"));
        assert_eq!(fake.sent.borrow()[1]["options"], json!({ "replyTo": "msg_1", "replyInThread": true }));
    });
}

#[test]
fn an_image_is_read_only_when_it_is_its_turn() {
    local(async {
        let (_root, state) = temp();
        let first = write(&format!("{state}/workspace/p1.png"), "first image");
        let second = write(&format!("{state}/workspace/p2.png"), "second image");
        let fake = TestChannel::new();
        *fake.on_upload.borrow_mut() = Some(Rc::new({
            let second = second.clone();
            move |_| {
                std::fs::remove_file(&second).unwrap();
                Ok(Some("att".into()))
            }
        }));
        let call = tb_js::json::stringify(&json!({ "name": "send.batch", "payload": { "images": [first, second] } }));
        let input = DeliverResponse::new(fake.channel(), runtime(), "gw_chat", format!("```tool-call\n{call}\n```"), state.as_str());
        assert!(!deliver_core_response(input).await.unwrap().ok);
        let contents = fake.contents();
        assert_eq!(fake.sent.borrow()[0], json!({ "upload": "first image" }));
        assert!(contents.len() == 2 && contents[0].str_prop("text").unwrap().contains("文件不存在"));
        assert_eq!(contents[1]["card"]["body"]["elements"], json!([{ "tag": "img", "img_key": "att", "alt": { "tag": "plain_text", "content": "图片" } }]));
    });
}

#[test]
fn many_images_arrive_in_one_card() {
    local(async {
        let (_root, state) = temp();
        let tags: Vec<String> =
            (0..24).map(|index| format!("[send-image:{}]", write(&format!("{state}/workspace/p{index}.png"), format!("{index}")))).collect();
        let fake = TestChannel::new();
        let input = DeliverResponse::new(fake.channel(), runtime(), "gw_chat", tags.join("\n"), state.as_str());
        assert!(deliver_core_response(input).await.unwrap().ok);
        let sent = fake.sent.borrow();
        let uploads: Vec<&str> = sent.iter().filter_map(|sent| sent.str_prop("upload")).collect();
        assert_eq!(uploads, (0..24).map(|index| index.to_string()).collect::<Vec<_>>());
        let contents = fake.contents();
        let elements = contents[0]["card"]["body"].arr_prop("elements").unwrap();
        let keys: Vec<&str> = elements.iter().map(|element| element.str_prop("img_key").unwrap()).collect();
        assert_eq!((contents.len(), keys), (1, (1..=24).map(|index| format!("att_{index}")).collect::<Vec<_>>().iter().map(String::as_str).collect()));
    });
}

/// Installs a question card that shows after a moment and is never answered.
fn show_questions(fail_first: bool) -> Rc<RefCell<Vec<ApprovalInput>>> {
    let shown: Rc<RefCell<Vec<ApprovalInput>>> = Rc::default();
    let seen = shown.clone();
    set_request_core_approval(Some(Rc::new(move |input: ApprovalInput| {
        seen.borrow_mut().push(input.clone());
        let fails = fail_first && seen.borrow().len() == 1;
        Box::pin(async move {
            sleep(5).await;
            if fails {
                return Err(JsError::new("card refused"));
            }
            input.on_presented.unwrap()(Some("msg_q"));
            std::future::pending().await
        })
    })));
    shown
}

fn question(fake: &Rc<TestChannel>, runtime: &ServiceRuntime, id: Option<&str>) -> UserInputRequest {
    UserInputRequest {
        request_id: id.map(str::to_owned),
        session_id: Some("session".into()),
        abort_signal: None,
        is_current_turn: None,
        channel: fake.channel(),
        runtime: runtime.clone(),
        chat_id: "gw_chat".into(),
        tool_input: json!({ "questions": [{ "title": "Which one?" }] }),
        answer_active_turn: None,
        conversation_key: Some("lark:gw_chat".into()),
        group: Some(false),
        reply_to: None,
        reply_in_thread: false,
        locale: Locale::En,
    }
}

#[test]
fn a_repeated_question_is_shown_once_and_a_failed_one_again() {
    paused(async {
        let (fake, runtime) = (TestChannel::new(), runtime());
        let shown = show_questions(false);
        let ask = |id: Option<&str>| deliver_core_user_input_request(question(&fake, &runtime, id));
        let (first, second) = futures_util::join!(ask(Some("q1")), ask(Some("q1")));
        first.and(second).unwrap();
        ask(Some("q1")).await.unwrap();
        assert_eq!(shown.borrow().len(), 1);
        assert_eq!(shown.borrow()[0].request.tool_input["questions"][0]["question"], "Which one?");
        assert_eq!(shown.borrow()[0].async_question.as_ref().unwrap().native_request_id.as_deref(), Some("q1"));
        // Questions of an answer's tool have no id, and another id is another question.
        ask(None).await.unwrap();
        ask(None).await.unwrap();
        ask(Some("q2")).await.unwrap();
        assert_eq!(shown.borrow().len(), 4);
        let stopped = AbortController::new();
        stopped.abort();
        let late = UserInputRequest { abort_signal: Some(stopped.signal()), ..question(&fake, &runtime, Some("q3")) };
        deliver_core_user_input_request(late).await.unwrap();
        assert_eq!(shown.borrow().len(), 4);

        let shown = show_questions(true);
        assert_eq!(ask(Some("q4")).await.unwrap_err().message(), "card refused");
        ask(Some("q4")).await.unwrap();
        assert_eq!(shown.borrow().len(), 2);
        for index in 0..520 {
            let id = format!("many-{index}");
            ask(Some(&id)).await.unwrap();
        }
        assert_eq!(runtime.question_receipts.len(), 512);
        set_request_core_approval(None);
    });
}

#[test]
fn choice_cards_are_tracked_up_to_the_limit() {
    local(async {
        let (fake, runtime) = (TestChannel::new(), runtime());
        for index in 0..520 {
            track_core_choice_card(&runtime, &format!("msg_{index}"), None, None, false, None);
        }
        assert_eq!((runtime.choice_cards.len(), runtime.choice_cards.first_key().as_deref()), (512, Some("msg_8")));
        // A card that was refused as a card and as a message is text: nothing to press.
        let before = runtime.choice_cards.len();
        fake.fail_sends(|_, input| matches!(input, SendInput::Card(_)));
        let channel = fake.channel();
        let card = TrackedChoiceCard {
            channel: &channel,
            runtime: &runtime,
            chat_id: "gw_chat",
            card: json!({}),
            fallback_text: "words",
            options: SendOptions::default(),
            locale: Locale::En,
            preserve_body: false,
            answer_active_turn: None,
        };
        send_tracked_core_choice_card(card).await.unwrap();
        assert_eq!(runtime.choice_cards.len(), before);
        assert!(!runtime.choice_cards.has("msg_3"));
    });
}

struct SteerBridge {
    outcome: bool,
    accepts: Cell<bool>,
    /// What the engine reports before the call returns.
    report: RefCell<Option<(SteeringApplication, Option<bool>)>>,
    texts: RefCell<Vec<String>>,
}

#[async_trait(?Send)]
impl CoreBridge for SteerBridge {
    async fn handle_authorized_message(&self, _: TurnInput) -> Res<TurnResponse> {
        Err(JsError::new("unused"))
    }
    fn supports_steering(&self) -> bool {
        true
    }
    fn supports_steer_outcome(&self) -> bool {
        self.outcome
    }
    async fn steer_active_turn(&self, input: BridgeSteer) -> Res<bool> {
        assert!(input.throw_on_error);
        self.texts.borrow_mut().push(input.text);
        if let Some((application, live)) = self.report.take() {
            input.on_outcome.unwrap()(application, live);
        }
        Ok(self.accepts.get())
    }
}

#[test]
fn an_answer_splits_the_running_card_exactly_when_it_was_adopted() {
    paused(async {
        let applied = || SteeringApplication::Absorbed;
        // (reports outcomes, report before the return, accepted) to splits
        let cases = [
            (false, None, true, 1),
            (false, None, false, 0),
            (true, None, true, 0),
            (true, Some((applied(), None)), true, 1),
            (true, Some((applied(), Some(false))), true, 0),
            (false, Some((applied(), Some(false))), true, 0),
        ];
        for (outcome, report, accepted, splits) in cases {
            let steer = Rc::new(SteerBridge { outcome, accepts: Cell::new(accepted), report: RefCell::new(report), texts: RefCell::default() });
            let (fake, runtime, count) = (TestChannel::new(), runtime(), Rc::<Cell<usize>>::default());
            let split: SplitRunCard = {
                let count = count.clone();
                Rc::new(move |anchor| {
                    assert_eq!(anchor, Some(ContinuationAnchor { after_action_id: Some("a1".into()), ..Default::default() }));
                    count.set(count.get() + 1);
                    Box::pin(async { Ok(()) })
                })
            };
            let run = ActiveRun::default();
            run.split_run_card.replace(Some(split));
            runtime.active_runs.set("lark:gw_chat", Rc::new(run));
            let shown = show_questions(false);
            let current = Rc::new(Cell::new(true));
            let still = current.clone();
            let input = EngineQuestion {
                bridge: steer.clone(),
                channel: fake.channel(),
                runtime,
                chat_id: "gw_chat".into(),
                conversation_key: "lark:gw_chat".into(),
                group: None,
                reply_to: None,
                reply_in_thread: false,
                locale: Locale::En,
                is_current_turn: Rc::new(move || still.get()),
                abort_signal: None,
            };
            let asked = event(
                json!({ "type": "user_input_request", "toolName": "request_user_input_async", "toolInput": { "questions": [{ "title": "Q" }] }, "requestId": "q" }),
            );
            assert!(!deliver_engine_question(&event(started()), input.clone()).await.unwrap());
            assert!(deliver_engine_question(&asked, input).await.unwrap());
            let answer = shown.borrow()[0].async_question.as_ref().unwrap().answer_active_turn.clone().unwrap();
            let anchor = ContinuationAnchor { after_action_id: Some("a1".into()), ..Default::default() };
            assert_eq!(answer("Take the first".into(), Some(anchor.clone())).await.unwrap(), accepted);
            assert_eq!((count.get(), steer.texts.borrow().len()), (splits, 1));
            // Once the turn is over the answer starts a new one instead.
            current.set(false);
            assert!(!answer("Late".into(), Some(anchor)).await.unwrap());
            assert_eq!(steer.texts.borrow().len(), 1);
        }
        set_request_core_approval(None);
    });
}
