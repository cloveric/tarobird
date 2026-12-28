use std::rc::Rc;

use tb_core_api::{ActiveRun, ApprovalInput, RECEIPT_DEFERRED_ERROR, SendInput, SendOptions};
use tb_engine_api::{ApprovalDecision, ApprovalRequest, Engine, Locale};
use tb_js::promise::LocalFuture;
use tb_js::{Promise, Res, json};
use tb_media::message_normalizer::IncomingMessage;
use tb_media::platform_policy::{GroupModeRequest, PlatformPolicy, set_platform_policy};

use crate::card_actions::request_core_approval;
use crate::message_handler::testing::{Fixture, group_message, local, message, metadata, settle, with_image};

const KEY: &str = "lark:oc_chat";

fn reply_to(id: &str) -> SendOptions {
    SendOptions { reply_to: Some(id.into()), reply_in_thread: false }
}

#[test]
fn a_group_message_without_a_mention_is_not_for_the_bot() {
    local(async {
        let bot = Fixture::new();
        assert!(!bot.send(group_message("om_1", "hello", false)).await.unwrap());
        assert!(bot.timeline().is_empty() && bot.turns.borrow().is_empty());
        assert!(bot.send(group_message("om_2", "hello", true)).await.unwrap());
        assert!(bot.send(IncomingMessage { mention_all: true, ..group_message("om_3", "hello", false) }).await.unwrap());
        assert_eq!(bot.turns.borrow().len(), 2);
        assert_eq!(bot.turns.borrow()[0].chat_mode.map(|mode| mode.as_str()), Some("group"));
    });
}

#[test]
fn a_group_that_needs_no_mention_hears_everything() {
    local(async {
        let bot = Fixture { require_mention: Some(false), ..Fixture::new() };
        assert!(bot.send(group_message("om_1", "hello", false)).await.unwrap());
        assert_eq!(bot.turn_texts(), ["hello"]);
    });
}

#[test]
fn an_unknown_private_chat_gets_the_pairing_reply_and_no_queue_slot() {
    local(async {
        let bot = Fixture::new();
        bot.deny(Some("Pair this private chat"));
        let busy = bot.occupy(KEY).await;
        assert!(bot.send(message("om_1", "hello")).await.unwrap());
        assert_eq!(bot.runtime.chat_queue.pending_count(KEY), 0);
        let sent = bot.channel.sent.borrow().clone();
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].chat_id.as_str(), &sent[0].input), ("oc_chat", &SendInput::Text("Pair this private chat".into())));
        assert_eq!(sent[0].options, reply_to("om_1"));
        assert_eq!(bot.events_of("om_1"), ["input.received | accepted", "turn.completed | denied | access denied"]);
        busy.resolve(());
        settle().await;
        assert!(bot.turns.borrow().is_empty());
    });
}

#[test]
fn an_unauthorized_group_learns_how_to_be_allowed() {
    local(async {
        let bot = Fixture::new();
        bot.deny(None);
        assert!(bot.send(group_message("om_1", "帮我看一下", true)).await.unwrap());
        let texts = bot.channel.texts();
        assert!(texts[0].contains("/invite group") && texts[0].contains("/group allow"), "{texts:?}");
        // A reply that already explains it stays as it is.
        bot.deny(Some("请发送 /group allow"));
        assert!(bot.send(group_message("om_2", "帮我看一下", true)).await.unwrap());
        assert_eq!(bot.channel.texts()[1], "请发送 /group allow");
        assert!(bot.turns.borrow().is_empty());
    });
}

#[test]
fn access_checks_know_the_conversation_and_the_locale() {
    local(async {
        let bot = Fixture::new();
        bot.state.write("config.json", r#"{ "locale": "en" }"#);
        assert!(bot.send(message("om_1", "hello")).await.unwrap());
        let check = bot.bridge.checks.borrow()[0].clone();
        assert_eq!((check.locale, check.chat_type.as_str(), check.conversation_key.as_deref()), (Some(Locale::En), "private", Some(KEY)));
        let turn = bot.turns.borrow()[0].clone();
        assert_eq!((check.chat_id, check.conversation_chat_id, check.user_id), (turn.bridge_access_chat_id, Some(turn.bridge_chat_id), turn.bridge_user_id));
        bot.deny(None);
        assert!(bot.send(message("om_2", "hello")).await.unwrap());
        assert_eq!(bot.channel.texts(), ["Current chat is not authorized."]);
    });
}

#[test]
fn a_reply_carries_the_text_it_quotes() {
    local(async {
        let bot = Fixture::new();
        let quote = |id: &str| IncomingMessage { reply_to_message_id: Some(id.into()), ..message(&format!("om_re_{id}"), "这段什么意思") };
        let long = "长".repeat(2100);
        for (id, content) in [
            ("text", r#"{"text":" 被引用的内容  \n\n 第二行 "}"#.to_owned()),
            ("plain", "没有 JSON 的内容".to_owned()),
            ("empty", r#"{"text":""}"#.to_owned()),
            ("blank", "  ".to_owned()),
            ("long", json!({ "text": long }).to_string()),
            ("broken", "unreadable".to_owned()),
        ] {
            bot.channel.messages.borrow_mut().insert(id.into(), content);
        }
        for id in ["text", "plain", "empty", "blank", "long", "broken", "unknown"] {
            assert!(bot.send(quote(id)).await.unwrap());
        }
        let quoted: Vec<Option<String>> = bot.turns.borrow().iter().map(|turn| turn.reply_context.clone().map(|quote| quote.text)).collect();
        assert_eq!(quoted[0].as_deref(), Some("被引用的内容\n 第二行"));
        assert_eq!(quoted[1].as_deref(), Some("没有 JSON 的内容"));
        // The original falls back to the raw content here.
        assert_eq!(quoted[2].as_deref(), Some(r#"{"text":""}"#));
        assert_eq!(quoted[3], None);
        assert_eq!(quoted[4].as_ref().map(|text| text.chars().count()), Some(2000));
        assert_eq!(quoted[5..], [None, None]);
        assert_eq!(bot.turns.borrow()[0].reply_context.as_ref().unwrap().message_id, "text");
    });
}

#[test]
fn every_accepted_message_is_recorded_first() {
    local(async {
        let bot = Fixture::new();
        bot.channel.queue.replace(Some((bot.runtime.clone(), KEY.into())));
        let named = IncomingMessage { chat_name: Some("Room".into()), ..message("om_1", "hello") };
        assert!(bot.send(named).await.unwrap());
        let received = bot.event("input.received | accepted");
        assert_eq!((metadata(&received, "messageId"), metadata(&received, "attachments")), (json!("om_1"), json!(0)));
        assert_eq!((metadata(&received, "sourceChatId"), metadata(&received, "bridgeChatType")), (json!("oc_chat"), json!("private")));
        assert_eq!(bot.state.read("known-chats.json")["chats"][0]["label"], json!("Room"));
        assert!(bot.state.read("user-id-map.json").as_object().unwrap().values().any(|name| *name == json!("ou_user")));
        // Ingress opens again as soon as the message has its slot.
        assert_eq!(*bot.channel.admission.borrow(), [("release", 1)]);
    });
}

#[test]
fn two_conversations_with_one_number_are_an_error() {
    local(async {
        let bot = Fixture::new();
        assert!(bot.send(message("om_1", "hello")).await.unwrap());
        let number = bot.turns.borrow()[0].bridge_chat_id;
        bot.state.write("chat-id-map.json", &json!({ number.to_string(): "lark:another" }).to_string());
        let error = bot.send(message("om_2", "hello")).await.unwrap_err();
        assert!(error.message().contains("numeric ID collision"), "{error:?}");
        assert_eq!(bot.turns.borrow().len(), 1);
    });
}

#[test]
fn stop_ends_what_runs_and_keeps_the_queue() {
    local(async {
        let bot = Fixture::new();
        assert!(bot.send(message("om_idle", "/stop")).await.unwrap());
        assert_eq!(bot.channel.texts(), ["当前没有正在运行的任务。"]);
        assert_eq!(bot.events_of("om_idle").last().unwrap(), "command.handled | noop | /stop");

        let run = Rc::new(ActiveRun::default());
        bot.runtime.active_runs.set(KEY, run.clone());
        let busy = bot.occupy(KEY).await;
        let queued = bot.send(message("om_next", "next"));
        settle().await;
        assert!(bot.send(message("om_stop", "/stop@tarocub_bot")).await.unwrap());
        assert!(run.abort_controller.signal().is_aborted());
        assert_eq!(bot.channel.sent.borrow()[1].options, reply_to("om_stop"));
        assert_eq!(bot.events_of("om_stop").last().unwrap(), "command.handled | success | /stop");
        assert!(bot.runtime.chat_queue.is_pending(KEY, "om_next"));
        busy.resolve(());
        assert!(queued.await.unwrap());

        // A live run card shows the stop itself.
        let run = Rc::new(ActiveRun::default());
        run.has_run_card.set(true);
        bot.runtime.active_runs.set(KEY, run);
        assert!(bot.send(message("om_card", "/stop")).await.unwrap());
        assert_eq!(bot.channel.texts().len(), 2);
    });
}

#[test]
fn stop_also_ends_the_tasks_of_a_group() {
    local(async {
        let bot = Fixture::new();
        bot.channel.stops_group_tasks.set(true);
        assert!(bot.send(group_message("om_1", "/stop", false)).await.unwrap());
        assert_eq!(bot.channel.texts(), ["已停止。"]);
        assert_eq!(bot.events_of("om_1").last().unwrap(), "command.handled | success | /stop");
    });
}

#[test]
fn stop_drops_a_parked_burst() {
    local(async {
        let bot = Fixture::new();
        let burst = [bot.send(with_image(message("om_a", ""), "k1")), bot.send(with_image(message("om_b", ""), "k2"))];
        settle().await;
        assert_eq!(bot.runtime.pending_batches.len(), 1);
        assert!(bot.send(message("om_stop", "/stop")).await.unwrap());
        assert!(bot.runtime.pending_batches.is_empty());
        for waiting in burst {
            assert!(waiting.await.unwrap());
        }
        let stopped = bot.event("command.handled | success | /stop");
        assert_eq!(metadata(&stopped, "cancelledPendingBurst"), json!(2));
        assert!(bot.turns.borrow().is_empty());
    });
}

#[test]
fn a_stranger_cannot_stop_anything() {
    local(async {
        let bot = Fixture::new();
        bot.deny(Some("denied"));
        let run = Rc::new(ActiveRun::default());
        bot.runtime.active_runs.set(KEY, run.clone());
        assert!(bot.send(message("om_1", "/stop")).await.unwrap());
        assert!(!run.abort_controller.signal().is_aborted());
        assert_eq!(bot.channel.texts(), ["denied"]);
        assert_eq!(metadata(&bot.event("command.handled | denied | /stop"), "rejected"), json!("unauthorized-user"));
    });
}

#[test]
fn process_commands_run_beside_a_busy_queue() {
    local(async {
        let bot = Fixture::new();
        bot.state.write("config.json", r#"{ "engine": "codex" }"#);
        let _busy = bot.occupy(KEY).await;
        // This Bridge has no processes of its own to restart, which is an answer too.
        for (id, text, handled) in [("om_1", "/restart", "noop | /restart"), ("om_2", "/bg help", "success | /bg"), ("om_3", "/goal clear", "success | /goal")]
        {
            assert!(bot.send(message(id, text)).await.unwrap(), "{text}");
            assert_eq!(*bot.events_of(id).last().unwrap(), format!("command.handled | {handled}"));
        }
        assert!(matches!(&bot.channel.sent.borrow()[1].input, SendInput::Markdown(usage) if usage.contains("/bg kill")));
        assert_eq!(*bot.bridge.cleared_goals.borrow(), [KEY]);
        assert_eq!(bot.runtime.chat_queue.pending_count(KEY), 0);

        let _busy = bot.occupy("lark:oc_group").await;
        assert!(bot.send(group_message("om_4", "/invite", true)).await.unwrap());
        assert_eq!(bot.events_of("om_4").last().unwrap(), "command.handled | success | /invite");
        assert!(bot.turns.borrow().is_empty());
    });
}

#[test]
fn a_goal_command_queues_when_it_cannot_run_beside_the_turn() {
    local(async {
        // Another engine, a conversation of its own, or one that is left meanwhile.
        for (engine, text, steerable) in [("claude", "/goal clear", None), ("omp", "/goal clear", Some(0)), ("codex", "/goal pause", Some(1))] {
            let bot = Fixture::new();
            bot.state.write("config.json", &json!({ "engine": engine }).to_string());
            bot.channel.steerable.set(steerable);
            assert!(bot.send(message("om_1", text)).await.unwrap());
            assert_eq!(bot.turn_texts(), [text], "{engine}");
        }
    });
}

#[test]
fn commands_before_the_queue_check_access() {
    local(async {
        for (text, detail) in
            [("/restart", "/restart"), ("/bg", "/bg"), ("/goal clear", "/goal"), ("/meeting join 1", "/meeting"), ("/approve", "approval"), ("/q", "message")]
        {
            let bot = Fixture::new();
            bot.state.write("config.json", r#"{ "engine": "codex" }"#);
            bot.deny(Some("denied"));
            assert!(bot.send(message("om_1", text)).await.unwrap());
            assert_eq!(bot.channel.texts(), ["denied"], "{text}");
            let expected = if detail == "message" { "turn.completed | denied | access denied".into() } else { format!("command.handled | denied | {detail}") };
            assert_eq!(*bot.events_of("om_1").last().unwrap(), expected);
            assert!(bot.turns.borrow().is_empty());
        }
    });
}

struct AppPolicy;
impl PlatformPolicy for AppPolicy {
    fn native_command_help(&self, command: &str, _locale: Locale) -> Option<String> {
        ["group", "meeting"].contains(&command).then(|| format!("the App has its own {command}"))
    }
    fn group_mode(&self, request: GroupModeRequest) -> LocalFuture<'static, Res<String>> {
        Box::pin(async move { Ok(format!("{:?} {} {:?} {:?}", request.chat_id, request.group, request.action, request.default_mention)) })
    }
}

#[test]
fn the_app_answers_its_own_commands_first() {
    local(async {
        set_platform_policy(Rc::new(AppPolicy));
        let bot = Fixture { require_mention: Some(false), ..Fixture::new() };
        assert!(bot.send(message("om_1", "/Meeting join 1")).await.unwrap());
        assert!(bot.send(group_message("om_2", "/group  Mention  ON", false)).await.unwrap());
        assert_eq!(bot.channel.texts(), ["the App has its own meeting", r#"Some("oc_group") true "mention on" Some(false)"#]);
        let handled = bot.event("command.handled | success | /group");
        assert_eq!((metadata(&handled, "surface"), metadata(&handled, "alternative")), (json!("gateway"), json!("native")));
        bot.deny(Some("denied"));
        assert!(bot.send(message("om_3", "/meeting")).await.unwrap());
        assert_eq!(bot.events_of("om_3").last().unwrap(), "command.handled | denied | /meeting");
    });
}

#[test]
fn a_meeting_command_the_app_does_not_know_explains_itself() {
    local(async {
        let bot = Fixture::new();
        assert!(bot.send(message("om_1", "/meeting，帮我入会")).await.unwrap());
        assert!(bot.channel.texts()[0].starts_with("VC 入会功能未启用。"));
        bot.state.write("config.json", r#"{ "locale": "en" }"#);
        assert!(bot.send(message("om_2", "/meeting")).await.unwrap());
        assert!(bot.channel.texts()[1].starts_with("VC meeting support is disabled."));
        assert_eq!(bot.events_of("om_2").last().unwrap(), "command.handled | success | /meeting");
    });
}

/// What the engine asks before it runs a command.
fn may_it_run(bot: &Fixture) -> ApprovalInput {
    ApprovalInput {
        channel: bot.channel.clone(),
        runtime: bot.runtime.clone(),
        chat_id: "oc_chat".into(),
        conversation_key: Some(KEY.into()),
        group: Some(false),
        requester_user_id: None,
        reply_to: None,
        reply_in_thread: false,
        locale: Some(Locale::Zh),
        request: ApprovalRequest {
            engine: Engine::Codex,
            tool_name: "Bash".into(),
            tool_input: json!({ "command": "ls" }),
            worker_name: None,
            cwd: None,
            session_id: None,
            abort_signal: None,
            permission_suggestions: None,
            approval_scopes: None,
            supports_answer_progress: false,
        },
        async_question: None,
        on_presented: None,
        on_submitted: None,
        abort_signal: None,
    }
}

#[test]
fn an_approval_by_text_answers_the_waiting_request() {
    local(async {
        let bot = Fixture::new();
        let decision = Promise::start(request_core_approval(may_it_run(&bot)));
        settle().await;
        let id = bot.runtime.pending_approvals.values()[0].request_id.clone();
        assert!(bot.send(message("om_1", "/approve")).await.unwrap());
        assert!(matches!(decision.await.unwrap(), ApprovalDecision::Allow { session: false, updated_input: None, .. }));
        let handled = bot.event("command.handled | success | approval");
        assert_eq!((metadata(&handled, "choice"), metadata(&handled, "requestId"), metadata(&handled, "reason")), (json!("once"), json!(id), json!(null)));
        assert!(bot.send(message("om_2", "/approve unknown")).await.unwrap());
        assert_eq!(metadata(&bot.event("command.handled | noop | approval"), "reason"), json!("no-pending"));
        // An approval command never reaches the model, whether or not anything waits.
        for (id, text) in [("om_3", "/deny this one"), ("om_4", "/approve-session"), ("om_5", "/approve-session please")] {
            assert!(bot.send(message(id, text)).await.unwrap());
        }
        assert!(bot.turn_texts().is_empty());
    });
}

#[test]
fn inputs_of_the_hub_are_always_a_task_of_their_own() {
    local(async {
        let bot = Fixture::new();
        let source = || Some(json!({ "id": "source" }));
        // Their text is never a command, whatever it looks like.
        assert!(bot.send(IncomingMessage { agent_bus: source(), ..message("om_1", "/stop") }).await.unwrap());
        assert!(bot.send(IncomingMessage { group_discussion: source(), ..message("om_2", "/restart") }).await.unwrap());
        assert!(bot.send(IncomingMessage { bot_source: source(), ..message("om_3", "我发你个图") }).await.unwrap());
        assert_eq!(bot.turn_texts(), ["/stop", "/restart", "我发你个图"]);
        assert!(bot.channel.texts().is_empty() && bot.bridge.checks.borrow().is_empty());
        let error = bot.send(IncomingMessage { bot_source: source(), ..message("om_4", "/stop") }).await.unwrap_err();
        assert_eq!(error.message(), "bot_message_control_forbidden");
    });
}

#[test]
fn an_input_of_the_hub_goes_behind_a_parked_burst() {
    local(async {
        let bot = Fixture::new();
        let burst = bot.send(with_image(message("om_a", "先看图"), "k1"));
        settle().await;
        let task = bot.send(IncomingMessage { bot_source: Some(json!({ "id": "source" })), ..message("om_b", "然后做这个") });
        assert!(burst.await.unwrap() && task.await.unwrap());
        assert_eq!(bot.turn_texts(), ["先看图\n\n[image:k1]", "然后做这个"]);
    });
}

#[test]
fn a_retiring_worker_leaves_new_input_to_the_next_one() {
    local(async {
        let bot = Fixture::new();
        bot.channel.defers.set(true);
        let error = bot.send(message("om_1", "hello")).await.unwrap_err();
        assert!(error.is(RECEIPT_DEFERRED_ERROR));
        assert!(bot.timeline().is_empty());
        // Stopping still works.
        assert!(bot.send(message("om_2", "/stop")).await.unwrap());
        assert_eq!(bot.channel.texts().len(), 1);
    });
}

#[test]
fn a_worker_that_retires_during_the_access_check_defers_too() {
    local(async {
        for allowed in [true, false] {
            let bot = Fixture::new();
            let channel = bot.channel.clone();
            *bot.bridge.access.borrow_mut() = Some(Rc::new(move |_| {
                channel.defers.set(true);
                Box::pin(async move { Ok(if allowed { tb_core_api::AccessDecision::Allow } else { crate::message_handler::testing::denied(None) }) })
            }));
            let error = bot.send(message("om_1", "hello")).await.unwrap_err();
            assert!(error.is(RECEIPT_DEFERRED_ERROR));
            assert_eq!(metadata(&bot.event("turn.completed | skipped | deferred pending worker restart"), "phase"), json!("restart-defer"));
            assert!(bot.channel.sent.borrow().is_empty() && bot.turns.borrow().is_empty());
        }
    });
}

#[test]
fn live_opencode_goal_controls_run_beside_a_busy_queue_only_for_the_authorized_conversation() {
    use tb_engine_api::LiveGoalAction;
    local(async {
        let bot = Fixture::new();
        bot.state.write("config.json", r#"{ "engine": "opencode" }"#);
        let _busy = bot.occupy(KEY).await;
        let run = Rc::new(ActiveRun::default());
        run.live_goal.replace(Some(Rc::new(|control| {
            let text = match control {
                LiveGoalAction::Status => "observe",
                LiveGoalAction::Pause => "pause",
                LiveGoalAction::Clear => "clear",
            };
            Some(Promise::resolved(text.to_owned()))
        })));
        bot.runtime.active_runs.set(KEY, run);
        for (id, text, response) in
            [("om_1", "/goal status", "observe"), ("om_2", "/goal pause", "pause"), ("om_3", "/goal clear", "clear"), ("om_4", "/goal cancel", "clear")]
        {
            assert!(bot.send(message(id, text)).await.unwrap());
            assert_eq!(bot.channel.cards().last().unwrap()["body"]["elements"][0]["content"], response);
        }
        bot.deny(Some("denied"));
        assert!(bot.send(message("om_5", "/goal pause")).await.unwrap());
        assert_eq!(bot.channel.texts().last().unwrap(), "denied");
        assert_eq!(bot.runtime.chat_queue.pending_count(KEY), 0);
        assert!(bot.turns.borrow().is_empty());
    });
}
