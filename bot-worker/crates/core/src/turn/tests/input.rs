//! What the engine gets with a message (`core-service-compat.test.ts`,
//! `core-history-boundaries.test.ts`, `engine-override.test.ts`,
//! `claude-review-core.test.ts`, `core-service-shared-rules.test.ts`,
//! `group-workspaces.test.ts`, `codex-web-citations.test.ts`).
use tb_core_api::ReplyContext;
use tb_engine_api::{Effort, EngineOverride, Locale, NativeInputObserver, Origin, RunScope, ScopeKind, Scoped, ScopedEvent, TextEvent};
use tb_js::{Deferred, json};
use tb_media::message_normalizer::{ReplyContext as QuotedMessage, stable_core_numeric_id};

use super::*;
use tb_cards::teamwork_question::get_teamwork_autonomous_turn;

/// The input of the first engine call for this message.
async fn engine_input(bot: &Bot, message: IncomingMessage) -> TurnInput {
    normalized_input(bot, normalize_core_message(message, false).unwrap()).await
}

async fn normalized_input(bot: &Bot, message: NormalizedBridgeMessage) -> TurnInput {
    bot.says("done");
    assert!(bot.run_normalized(message).await.unwrap());
    bot.bridge.inputs.borrow_mut().pop().unwrap()
}

#[test]
fn a_message_reaches_the_engine_as_it_was_typed() {
    local(async {
        let bot = Bot::new(json!({ "engine": "codex", "locale": "en" }));
        let input = engine_input(&bot, message("om_1", "hello")).await;
        let id = stable_core_numeric_id;
        assert_eq!((input.chat_id, input.user_id, input.chat_type.as_str()), (id(KEY), id("user:ou_user"), "private"));
        assert_eq!((input.conversation_key.as_deref(), input.locale), (Some(KEY), Some(Locale::En)));
        assert_eq!((input.authored_text.as_deref(), input.history_input_message_id.as_deref()), (Some("hello"), Some("om_1")));
        assert_eq!((input.app_delivery_reply_to.as_deref(), input.allow_pre_engine_defer, input.disable_runtime_timeout), (Some("om_1"), true, false));
        assert!(input.engine_override.is_none() && input.reply_context.is_none() && input.files.is_empty() && input.turn_instructions.is_none());
        assert!(input.on_native_goal.is_none() && !input.await_background_answer && !input.native_review_admission);
        let output_dir = input.request_output_dir.unwrap();
        assert!(output_dir.starts_with(&bot.dir.path("workspace")) && output_dir.ends_with("/om_1"), "{output_dir}");
        let environment = input.extra_env.unwrap();
        assert!(environment.contains(&("TAROBOT_ACTIVE_TURN".to_owned(), "1".to_owned())));
        assert!(environment.contains(&("TAROBOT_ACTIVE_STATE_DIR".to_owned(), bot.state_dir())));
        let check = bot.bridge.checks.borrow()[0].clone();
        assert_eq!((check.locale, check.chat_type.as_str(), check.conversation_key.as_deref()), (Some(Locale::En), "private", Some(KEY)));
    });
}

/// Only a direct message of the owner is a point its history can return to.
#[test]
fn only_the_owners_own_message_is_a_point_in_the_history() {
    let source =
        json!({ "hostId": "host-fixture", "hostName": "Example", "botId": "bot-fixture", "botName": "Reviewer", "requestId": "request-fixture", "hops": 1 });
    let from = |text: &str| normalize_core_message(message("input-1", text), false).unwrap();
    let cases = [
        (from("Please explain this result"), true, true),
        (from("/skill:review"), true, false),
        (from("/extension argument"), true, false),
        (NormalizedBridgeMessage { history_input_merged: true, ..from("First part\nSecond part") }, true, false),
        (normalize_core_message(group_message("input-1", "hello"), false).unwrap(), true, false),
        (NormalizedBridgeMessage { bot_source: Some(source), ..from("Review this work") }, false, false),
        (NormalizedBridgeMessage { group_discussion: Some(json!({ "id": "discussion" })), ..from("Your turn") }, false, false),
    ];
    for (message, authored, point) in cases {
        local(async move {
            let bot = Bot::new(json!({ "engine": "pi", "locale": "en" }));
            let text = message.text.clone();
            let input = normalized_input(&bot, message).await;
            assert_eq!((input.authored_text.is_some(), input.history_input_message_id.is_some()), (authored, point), "{text}");
        });
    }
}

#[test]
fn settings_of_the_message_and_the_bot_reach_the_engine() {
    local(async {
        let bot = Bot::new(json!({ "engine": "claude", "disableRuntimeTimeout": true }));
        let chosen = EngineOverride { model: Some("sonnet".to_owned()), effort: Some(Effort::Low), ..EngineOverride::default() };
        let input = engine_input(&bot, IncomingMessage { engine_override: Some(chosen.clone()), ..message("om_1", "hello") }).await;
        assert_eq!((input.engine_override, input.disable_runtime_timeout), (Some(chosen), true));
        assert!(engine_input(&bot, message("om_2", "hello")).await.engine_override.is_none());
    });
}

#[test]
fn the_quoted_message_comes_along_but_not_into_a_repair() {
    local(async {
        let bot = Bot::codex();
        let mut quoting = normalize_core_message(message("om_1", "好了吗"), false).unwrap();
        quoting.reply_context = Some(QuotedMessage { message_id: "om_parent".to_owned(), text: "上一条结论：采用方案 B".to_owned() });
        bot.says("已经发过了，往上翻。");
        bot.says("还没有生成。");
        assert!(bot.run_normalized(quoting).await.unwrap());
        assert_eq!(bot.bridge.input(0).reply_context, Some(ReplyContext { message_id: "om_parent".to_owned(), text: "上一条结论：采用方案 B".to_owned() }));
        let repair = bot.bridge.input(1);
        assert!(repair.reply_context.is_none() && repair.authored_text.is_none() && repair.history_input_message_id.is_none());
    });
}

/// Claude may review only what its owner wrote here, without any addition.
#[test]
fn native_review_is_for_a_plain_message_of_the_owner() {
    let plain = || {
        let observer = NativeInputObserver { id: "native-input".to_owned(), on_progress: Rc::new(|_| {}) };
        let mut message = normalize_core_message(message("om_1", "hello"), false).unwrap();
        (message.native_review_admission, message.native_input) = (true, Some(observer));
        message
    };
    let quoted = QuotedMessage { message_id: "om_parent".to_owned(), text: "earlier".to_owned() };
    let cases = [
        ("claude", plain(), true),
        ("codex", plain(), false),
        ("claude", NormalizedBridgeMessage { text: "/skill:review".to_owned(), ..plain() }, false),
        ("claude", NormalizedBridgeMessage { bot_source: Some(json!({})), ..plain() }, false),
        ("claude", NormalizedBridgeMessage { group_discussion: Some(json!({})), ..plain() }, false),
        ("claude", NormalizedBridgeMessage { reply_context: Some(quoted), ..plain() }, false),
    ];
    for (index, (engine, message, admitted)) in cases.into_iter().enumerate() {
        local(async move {
            let bot = Bot::new(json!({ "engine": engine }));
            let input = normalized_input(&bot, message).await;
            assert_eq!((input.native_review_admission, input.native_input.is_some()), (admitted, admitted), "case {index}");
        });
    }
}

/// All folders of a group may hold files to deliver, but no other folder.
#[test]
fn files_of_every_folder_of_a_group_can_be_delivered() {
    local(async {
        let bot = Bot::confined();
        let (web, api, sibling) = (TempDir::new(), TempDir::new(), TempDir::new());
        bot.channel.group_workspaces.replace(vec![web.folder(), api.folder()]);
        let (ours, other) = (api.write("README.md", "api readme"), sibling.write("README.md", "not of this group"));
        bot.says(format!("done [send-file:{ours}]"));
        let mut input = group_message("om_1", "Compare both README.md files");
        input.workspace_override = Some(web.folder());
        assert!(bot.run(input.clone()).await.unwrap());
        assert_eq!(bot.bridge.input(0).workspace_override, Some(web.folder()));
        assert_eq!((bot.bridge.turns(), bot.channel.media()), (1, vec![("file", Some("README.md".to_owned()), "api readme".to_owned())]));
        bot.bridge.answers.borrow_mut().clear();
        bot.says(format!("done [send-file:{other}]"));
        assert!(bot.run(input).await.unwrap());
        assert_eq!((bot.bridge.turns(), bot.channel.media().len()), (3, 1));
    });
}

/// A step of a team run answers questions on its own while its engine works.
#[test]
fn a_teamwork_step_is_registered_for_its_engine_call_only() {
    local(async {
        let bot = Bot::claude();
        bot.answer(|input| {
            let turn = get_teamwork_autonomous_turn(input.conversation_key.as_deref(), Some("om_1")).unwrap();
            assert_eq!((turn.run_id.as_str(), turn.node_id.as_str(), turn.goal.as_deref()), ("twr_1", "node_1", Some("Write the script")));
            // Claude's background tasks belong to the step.
            assert!(input.teamwork_background_artifact_signal.is_some());
            std::future::ready(Ok(said("done")))
        });
        let input =
            IncomingMessage { teamwork_turn: Some(json!({ "runId": "twr_1", "nodeId": "node_1", "goal": "Write the script" })), ..message("om_1", "Start") };
        assert!(bot.run(input).await.unwrap());
        assert!(get_teamwork_autonomous_turn(Some(KEY), Some("om_1")).is_none());
        assert!(bot.cards.borrow()[0].teamwork_input);
        assert_eq!(bot.card.last(), "done: done");
    });
}

/// The card gets every event in order; the work of a sub-agent does not mix
/// with the answer of the run.
#[test]
fn events_go_to_the_card_and_scoped_ones_to_their_own_presentation() {
    local(async {
        let bot = Bot::codex();
        bot.answer(|input| async move {
            report(&input, json!({ "type": "thinking", "text": "Kimi reasoning" })).await;
            report(&input, json!({ "type": "tool_use", "toolName": "Read", "toolInput": { "path": "README.md" }, "toolUseId": "read-1" })).await;
            report(&input, json!({ "type": "tool_result", "toolName": "Read", "toolUseId": "read-1", "output": "read ok" })).await;
            let scope = RunScope { id: "agent-1".to_owned(), kind: ScopeKind::Subagent, parent_id: None, parent_call_id: None, label: None };
            let scoped = Scoped {
                scope,
                root_scope: None,
                origin: Origin::Bound,
                event: ScopedEvent::AssistantText(TextEvent { text: "sub-agent text".to_owned(), ..TextEvent::default() }),
                task_id: None,
                detached: false,
                conversation_work: false,
            };
            input.on_engine_event.as_ref().unwrap()(EngineStreamEvent::Scoped(Box::new(scoped))).await.unwrap();
            stream(&input, "The answer").await;
            Ok(said(""))
        });
        bot.ask("make a report").await;
        let foreground: Vec<_> =
            bot.card.events.borrow().iter().map(|event| json!(event)["type"].as_str().unwrap().to_owned()).filter(|kind| kind != "scoped").collect();
        assert_eq!(foreground, ["thinking", "tool_use", "tool_result", "assistant_text"]);
        // An empty result keeps what was streamed.
        assert_eq!(bot.card.last(), "done: The answer");
        assert!(bot.logged(json!({ "type": "engine.event", "detail": "tool_use", "metadata": { "toolName": "Read" } })));
    });
}

/// While the engine works the App can stop the run or continue it below a
/// steered message.
#[test]
fn the_active_run_offers_its_card() {
    local(async {
        let bot = Bot::codex();
        let (started, finish) = (Deferred::<()>::new(), Deferred::<()>::new());
        let (entered, gate) = (started.clone(), finish.promise());
        bot.answer(move |_| {
            entered.resolve(());
            let gate = gate.clone();
            async move {
                gate.await?;
                Ok(said("done"))
            }
        });
        let turn = async { bot.ask("hello").await };
        let app = async {
            started.promise().await.unwrap();
            let run = bot.runtime.active_runs.get(KEY).unwrap();
            assert!(run.has_run_card.get() && run.mark_steer.borrow().is_some() && run.started_at.get().is_some());
            let split = run.split_run_card.borrow().clone().unwrap();
            split(None).await.unwrap();
            finish.resolve(());
        };
        tokio::join!(turn, app);
        assert_eq!(bot.card.calls(), ["attempt", "split", "done: done"]);
    });
}
