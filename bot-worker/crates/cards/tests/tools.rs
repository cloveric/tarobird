//! Compares the reminder tools, the stores and the small texts with
//! `bot-worker/vectors/cards-tools.ts`.
mod common;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;

use common::{Folder, digest, in_child, locale, same, sorted, text, vectors};
use tb_cards::group_mode_store::CoreGroupModeStore;
use tb_cards::id_map::verify_core_numeric_ids;
use tb_cards::known_chats::CoreKnownChatStore;
use tb_cards::question_feedback::{AsyncAnswerPhase, async_answer_feedback, question_feedback};
use tb_cards::restart_command::{restart_question, restart_reply};
use tb_cards::tools::cron_add_tool::{execute_cron_add_tool, render_cron_add_invalid_payload_message};
use tb_cards::tools::tool_executor::execute_core_tool;
use tb_cards::tools::{CoreToolContext, CoreToolResult};
use tb_cards::turn_termination::{CoreTurnTermination, classify_core_turn_termination};
use tb_core_api::{RestartResult, Scheduler};
use tb_engine_api::{AnswerPhase, AnswerProgress, EngineTask, Locale, TaskStatus, errors};
use tb_js::json::{Value, ValueExt, json, parse, stringify};
use tb_js::{AbortController, JsError, Res, time};
use tb_media::message_normalizer::{BridgeChatType, ChatMode, NormalizedBridgeMessage};
use tb_state::cron_store::CronStore;
use tb_state::cron_timezone::format_in_cron_timezone;

fn long(value: &Value) -> Value {
    let whole = |text: &str| text.replace("@4001", &"x".repeat(4001)).replace("@4000", &"x".repeat(4000)).replace("@200", &"d".repeat(200));
    parse(&whole(&stringify(value))).expect("JSON")
}

#[derive(Default)]
struct Calls(RefCell<Vec<String>>);

#[async_trait::async_trait(?Send)]
impl Scheduler for Calls {
    async fn refresh(&self) -> Res {
        self.0.borrow_mut().push("refresh".to_owned());
        Ok(())
    }
    async fn run_job_now(&self, job_id: &str) -> Res<bool> {
        self.0.borrow_mut().push(format!("run {job_id}"));
        Ok(true)
    }
}

fn result_json(result: &CoreToolResult) -> Value {
    let mut shown = json!({ "ok": result.ok, "status": result.status(), "message": result.message });
    if let Some(error) = &result.error {
        shown["error"] = json!(error);
    }
    if let Some(metadata) = &result.metadata {
        shown["metadata"] = metadata.clone();
    }
    shown
}

fn events(folder: &Path) -> Vec<Value> {
    let lines = std::fs::read_to_string(folder.join("timeline.log.jsonl")).unwrap_or_default();
    let event = |line: &str| {
        let mut event = parse(line).expect("event");
        event.as_object_mut().expect("event").shift_remove("timestamp");
        event
    };
    lines.lines().map(event).collect()
}

#[cfg(not(windows))]
#[test]
fn tools_answer_as_recorded() {
    in_child("tools_answer_as_recorded", &[("TZ", "America/New_York")], || common::run(replay_tools()));
}

async fn replay_tools() {
    let vectors = vectors("cards-tools");
    let (mut accepted, cases) = (0, vectors.arr_prop("tools").expect("tools"));
    for (index, case) in cases.iter().enumerate() {
        let folder = Folder::new();
        let jobs = json!({ "schemaVersion": 2, "jobs": case["jobs"] });
        std::fs::write(folder.0.join("cron-jobs.json"), stringify(&jobs)).unwrap();
        if let Some(config) = case.prop("config") {
            std::fs::write(folder.0.join("config.json"), stringify(config)).unwrap();
        }
        let (store, calls, given) = (CronStore::new(folder.path(), None), Rc::new(Calls::default()), &case["context"]);
        let string = |key: &str| given.str_prop(key).map(str::to_owned);
        let running = case.bool_prop("running") == Some(true);
        let context = CoreToolContext {
            scheduler: running.then(|| calls.clone() as Rc<dyn Scheduler>),
            state_dir: folder.path().to_owned(),
            chat_id: 100,
            user_id: 9,
            chat_type: string("chatType"),
            message_thread_id: given.i64_prop("messageThreadId"),
            conversation_key: string("conversationKey"),
            lark_chat_id: string("larkChatId"),
            lark_thread_id: string("larkThreadId"),
            lark_message_id: string("larkMessageId"),
            locale: locale(given),
            instance_name: string("instanceName"),
            update_id: given.i64_prop("updateId"),
        };
        let (name, payload, started) = (text(case, "name"), long(&case["payload"]), time::now_ms());
        let result = if case["direct"] == true { execute_cron_add_tool(&payload, &context).await } else { execute_core_tool(name, &payload, &context).await };
        accepted += usize::from(result.ok);
        let after = store.list().await.expect("jobs");
        let added = after.iter().find(|job| case["jobs"].as_array().is_some_and(|old| old.iter().all(|old| old["id"] != job.id)));
        let mut shown = json!({
            "result": result_json(&result),
            "calls": *calls.0.borrow(),
            "jobs": after.iter().map(|job| format!("{}{}", job.id, job.enabled)).collect::<Vec<_>>(),
        });
        if let Some(added) = added {
            shown["added"] = sorted(&json!(added));
        }
        shown["events"] = Value::Array(events(&folder.0));
        let mut shown = stringify(&shown);
        if let Some(added) = added {
            shown = shown.replace(&added.id, "<id>").replace(&added.created_at, "<now>").replace(&added.updated_at, "<now>");
            let target = added.target_at.as_deref().map(|at| (at, time::parse(at).expect("target")));
            if let Some((at, ms)) = target.filter(|(_, ms)| *ms < started + 367 * 86_400_000) {
                let when = stringify(&json!(format_in_cron_timezone(at, added.timezone.as_deref())));
                let delay = (ms - started + 500).div_euclid(1000);
                shown = shown.replace(&when[1..when.len() - 1], "<when>").replace(at, &format!("<+{delay}s>")).replace(&added.cron_expr, "<expr>");
                let at = time::parts_local(ms).expect("local time");
                assert_eq!(added.cron_expr, format!("{} {} {} {} *", at.minute, at.hour, at.day, at.month));
            }
        }
        same(&digest(&shown), text(case, "shown"), format!("case {index}: {}\n{shown}", stringify(case)));
    }
    assert!(accepted > cases.len() / 8, "{accepted} accepted");
}

#[test]
fn small_texts_match() {
    let vectors = vectors("cards-tools");
    for case in vectors.arr_prop("feedback").expect("feedback") {
        let locale = locale(case);
        let answers: Vec<_> = AsyncAnswerPhase::ALL.iter().map(|phase| async_answer_feedback(*phase, locale)).collect();
        assert_eq!(json!(answers), case["answers"]);
        assert_eq!(question_feedback(None, locale), text(case, "none"));
        for pair in case.arr_prop("progress").expect("progress") {
            let phase = AnswerPhase::from_name(text(&pair[0], "phase")).expect("phase");
            let progress = AnswerProgress { phase, tool_name: pair[0].str_prop("toolName").map(str::to_owned) };
            assert_eq!(question_feedback(Some(&progress), locale), pair[1], "{pair}");
        }
        for pair in case.arr_prop("invalid").expect("invalid") {
            assert_eq!(json!(render_cron_add_invalid_payload_message(pair[0].as_str().unwrap(), locale)), pair[1]);
        }
    }
    for case in vectors.arr_prop("terminations").expect("terminations") {
        let message = case[1].as_str().unwrap();
        let error = match case[0].as_str().unwrap() {
            "" => JsError::new(message),
            "cancelled" => errors::turn_cancelled(message),
            "unconfirmed" => errors::cancellation_unconfirmed(None, None),
            "late" => errors::stop_too_late(),
            _ => tb_engine_kit::engine_recovery::recovery_timeout(60_000),
        };
        let controller = AbortController::default();
        if case[2] == true {
            controller.abort();
        }
        let signal = controller.signal();
        let expected = match (text(&case[3], "kind"), case[3].f64_prop("minutes").unwrap_or_default()) {
            ("interrupted", _) => CoreTurnTermination::Interrupted,
            ("idle_timeout", minutes) => CoreTurnTermination::IdleTimeout { minutes },
            ("runtime_limit", minutes) => CoreTurnTermination::RuntimeLimit { minutes },
            _ => CoreTurnTermination::Error,
        };
        assert_eq!(classify_core_turn_termination(&error, (!case[2].is_null()).then_some(&signal)), expected, "{case}");
    }
    for case in vectors.arr_prop("asyncInputs").expect("asyncInputs") {
        let locale = Locale::from_name(case[0].as_str().unwrap()).unwrap();
        let actual = match tb_cards::async_user_input::normalize_async_user_input(&case[1], locale) {
            Ok(value) => stringify(&value),
            Err(error) => format!("! {}", error.message()),
        };
        same(&actual, case[2].as_str().unwrap(), case);
    }
    for case in vectors.arr_prop("restarts").expect("restarts") {
        let locale = Locale::from_name(case[0].as_str().unwrap()).unwrap();
        let actual = match &case[1] {
            Value::Array(labels) => restart_question(&labels.iter().map(|label| task(label.as_str().unwrap())).collect::<Vec<_>>(), locale),
            outcome => restart_reply(restart_result(outcome.as_str().unwrap()), locale, false),
        };
        same(&actual, case[2].as_str().unwrap(), case);
    }
    assert_eq!(restart_reply(RestartResult::Failed, Locale::En, true), restart_reply(RestartResult::ExitUnconfirmed, Locale::En, false));
}

fn task(label: &str) -> EngineTask {
    EngineTask {
        label: label.to_owned(),
        ..serde_json::from_value(
            json!({ "id": "t", "label": "", "kind": "shell", "mode": "background", "status": TaskStatus::Running, "canStop": true, "updatedAt": 1 }),
        )
        .expect("task")
    }
}

fn restart_result(name: &str) -> RestartResult {
    use RestartResult::*;
    [Closed, NotRunning, ExitUnconfirmed, Busy, Unsupported, NoSession, BindingChanged, SharedSession, Cancelled, Failed]
        .into_iter()
        .find(|one| one.as_str() == name)
        .expect(name)
}

fn message(value: &Value) -> NormalizedBridgeMessage {
    let string = |key: &str| value.str_prop(key).map(str::to_owned);
    NormalizedBridgeMessage {
        history_input_merged: false,
        native_review_admission: false,
        native_input: None,
        teamwork_turn: None,
        teamwork_background: false,
        teamwork_controller: None,
        bot_source: None,
        agent_bus: None,
        group_discussion: None,
        group_schedule: None,
        group_task: None,
        engine_override: None,
        workspace_override: None,
        message_id: "m".to_owned(),
        chat_id: string("chatId").unwrap(),
        chat_mode: value.str_prop("chatMode").and_then(ChatMode::from_name),
        chat_name: string("chatName"),
        thread_id: string("threadId"),
        reply_to_message_id: None,
        sender_id: string("senderId").unwrap(),
        sender_name: string("senderName"),
        bridge_chat_id: value.i64_prop("bridgeChatId").unwrap(),
        bridge_access_chat_id: value.i64_prop("bridgeAccessChatId").unwrap(),
        bridge_user_id: value.i64_prop("bridgeUserId").unwrap(),
        bridge_chat_type: BridgeChatType::from_name(text(value, "bridgeChatType")).unwrap(),
        conversation_key: string("conversationKey").unwrap(),
        access_conversation_key: string("accessConversationKey").unwrap(),
        text: "hi".to_owned(),
        asr_routing_text: None,
        reply_context: None,
        mentions: Vec::new(),
        attachments: Vec::new(),
        goal_objective: None,
    }
}

#[test]
fn stores_match() {
    common::run(async {
        let vectors = vectors("cards-tools");
        for (index, case) in vectors.arr_prop("stores").expect("stores").iter().enumerate() {
            let folder = Folder::new();
            for (name, content) in case["before"].as_object().unwrap() {
                std::fs::write(folder.0.join(name), content.as_str().unwrap()).unwrap();
            }
            let (modes, chats) = (CoreGroupModeStore::new(folder.path()), CoreKnownChatStore::new(folder.path()));
            for op in case.arr_prop("ops").unwrap() {
                let (kind, chat, step) = (op[0].as_str().unwrap(), op[1].as_str().unwrap(), op[3].as_i64().unwrap());
                let sent = message(&op[2]);
                let done = |result: Res| result.map(|()| "undefined".to_owned());
                let result = match kind {
                    "set" | "unset" => done(modes.set_listen_all(chat, kind == "set").await),
                    "clear" => done(modes.clear_listen_all().await),
                    "is" => match (modes.is_listen_all(chat).await, modes.count_listen_all().await) {
                        (Ok(on), Ok(count)) => Ok(stringify(&json!([on, count]))),
                        (Err(error), _) | (_, Err(error)) => Err(error),
                    },
                    "record" => done(chats.record_at(&sent, 1_767_225_600_000 + (step * 5) % 9 * 86_400_000).await),
                    "ids" => done(verify_core_numeric_ids(folder.path(), &sent).await),
                    "get" => chats.get(&sent.conversation_key).await.map(|chat| stringify(&json!(chat))),
                    _ => chats.list(step as usize).await.map(|chats| stringify(&json!(chats))),
                };
                // The recording names a damaged file only by the class of the error.
                let shown = result.unwrap_or_else(|error| format!("! {}", if error.name() == "SyntaxError" { "SyntaxError" } else { error.message() }));
                same(&shown, op[4].as_str().unwrap(), format!("case {index}: {op}\nbefore {}", case["before"]));
            }
            let files: BTreeMap<String, String> = std::fs::read_dir(&folder.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| !name.contains(".corrupt") && !name.ends_with(".lock"))
                .map(|name| (name.clone(), std::fs::read_to_string(folder.0.join(&name)).unwrap()))
                .collect();
            same(&stringify(&json!(files)), &stringify(&case["files"]), format!("case {index} files"));
        }
    });
}
