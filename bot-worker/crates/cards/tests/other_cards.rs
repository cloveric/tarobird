//! Compares notices, approval, queue, command, settings, account and board
//! cards with `bot-worker/vectors/cards-cards.ts`.
mod common;

use std::path::Path;
use std::rc::Rc;

use common::{Folder, digest, in_child, locale, same, text, vectors};
use tb_board::board_store::{BoardStore, BoardTaskInput};
use tb_board::board_store_schema::{BoardTaskActor, BoardTaskRecord, BoardTaskStatus};
use tb_cards::account_card::{is_lark_account_command, render_lark_account_card};
use tb_cards::approval_scopes::{ApprovalChoice, approval_scope, approval_scope_label, unsupported_approval_scope};
use tb_cards::background_task_notice::{background_task_body, background_task_context, background_task_reply_to};
use tb_cards::board_card::{BoardTaskCardInput, render_core_board_task_card};
use tb_cards::card_renderer::*;
use tb_cards::command_cards::*;
use tb_cards::config_card::*;
use tb_cards::speed_settings;
use tb_engine_api::{ApprovalScopes, Engine, EngineStreamEvent, Locale, Origin};
use tb_js::json::{Map, Value, ValueExt, json, parse, stringify};
use tb_js::promise::LocalFuture;
use tb_js::{Res, time};
use tb_locale::host_t;
use tb_media::message_normalizer::BridgeChatType;
use tb_media::platform_policy::{GroupModeRequest, PlatformPolicy, set_platform_policy};
use tb_media::session_scanner::ScannedSession;
use tb_state::usage_store::UsageTotals;

fn long(value: &Value) -> Value {
    parse(&stringify(value).replace("@long", &"长".repeat(4990)).replace("@smile", &"🙂".repeat(3000))).expect("JSON")
}

fn chat_type(input: &Value) -> Option<BridgeChatType> {
    input.str_prop("bridgeChatType").and_then(BridgeChatType::from_name)
}

fn scopes(value: Option<&Value>) -> Option<ApprovalScopes> {
    let name = |key: &str| value?.str_prop(key).and_then(|name| ["once", "turn", "session", "always"].into_iter().find(|known| *known == name));
    value.map(|_| ApprovalScopes { once: name("once"), session: name("session") })
}

fn in_thread(input: &Value) -> bool {
    input.bool_prop("replyInThread") == Some(true)
}

async fn board_task() -> BoardTaskRecord {
    let folder = Folder::new();
    let store = BoardStore::new(folder.path());
    store.create_task(BoardTaskInput::new("Task", BoardTaskActor::new(1, 2, None, "chat:1")), Default::default()).await.expect("task")
}

fn render(name: &str, input: &Value, task: &BoardTaskRecord) -> Value {
    let string = |key: &str| input.str_prop(key);
    let conversation_key = string("conversationKey").unwrap_or_default();
    let reply_in_thread = in_thread(input);
    match name {
        "notification" => {
            let background = input.prop("background").map(|background| BackgroundNotice {
                origin: if text(background, "origin") == "bound" { Origin::Bound } else { Origin::Unattributed },
                context: text(background, "context").to_owned(),
                status: background.str_prop("status").map(str::to_owned),
                command_output: background.prop("contentKind").is_some(),
                conversation_work: background.prop("conversationWork").is_some(),
            });
            render_core_notification_card(text(input, "header"), text(input, "body"), locale(input), background.as_ref()).unwrap_or(Value::Null)
        }
        "reminder" => render_core_reminder_card(text(input, "body"), locale(input)),
        "approval" => {
            let scopes = scopes(input.prop("approvalScopes"));
            render_core_approval_card(&ApprovalCardInput {
                request_id: text(input, "requestId"),
                tool_name: text(input, "toolName"),
                tool_input: input.prop("toolInput"),
                worker_name: string("workerName"),
                approval_scopes: scopes.as_ref(),
                reply_in_thread,
                locale: locale(input),
                decided_status: string("decidedStatus"),
            })
        }
        "queueWait" => render_core_queue_wait_card(&QueueWaitCardInput {
            conversation_key,
            bridge_chat_type: chat_type(input),
            task_id: string("taskId"),
            reply_in_thread,
            locale: locale(input),
        }),
        "queueLifecycle" => {
            let state = if text(input, "state") == "started" { QueueLifecycle::Started } else { QueueLifecycle::Skipped };
            render_core_queue_lifecycle_card(string("taskId"), conversation_key, state, text(input, "text"))
        }
        "queueCancelled" => render_core_queue_cancelled_card(locale(input), string("task").map(|task| (task, "k"))),
        "commandResult" => render_command_result_card(text(input, "command"), text(input, "content")),
        "usage" => {
            let usage = &input["usage"];
            let number = |key: &str| usage.f64_prop(key).unwrap_or_default();
            let totals = UsageTotals {
                estimated_cost_usd: usage.f64_prop("estimatedCostUsd"),
                estimate_rates_date: usage.str_prop("estimateRatesDate").map(str::to_owned),
                estimated_request_count: usage.f64_prop("estimatedRequestCount"),
                reported_cost_request_count: usage.f64_prop("reportedCostRequestCount"),
                unpriced_request_count: usage.f64_prop("unpricedRequestCount"),
                total_input_tokens: number("totalInputTokens"),
                total_output_tokens: number("totalOutputTokens"),
                total_cached_tokens: number("totalCachedTokens"),
                total_cost_usd: number("totalCostUsd"),
                request_count: number("requestCount"),
                unmetered_request_count: usage.f64_prop("unmeteredRequestCount"),
                last_updated_at: text(usage, "lastUpdatedAt").to_owned(),
            };
            render_command_usage_card(&totals, locale(input), text(input, "note"))
        }
        "status" => render_core_status_card(&StatusCardInput {
            markdown: text(input, "markdown"),
            locale: locale(input),
            conversation_key,
            bridge_chat_type: chat_type(input).unwrap(),
            lark_chat_id: text(input, "larkChatId"),
            bridge_chat_id: input.i64_prop("bridgeChatId").unwrap(),
            reply_in_thread,
        }),
        "resumeScan" => {
            let session = |one: &Value| ScannedSession {
                session_id: text(one, "sessionId").to_owned(),
                dir_name: text(one, "dirName").to_owned(),
                workspace_path: one.str_prop("workspacePath").map(str::to_owned),
                modified_at: time::now_ms() - one.i64_prop("minutesAgo").unwrap() * 60_000,
                display_name: text(one, "displayName").to_owned(),
            };
            let sessions: Vec<_> = input.arr_prop("sessions").unwrap().iter().map(session).collect();
            let kind = Engine::from_name(text(input, "kind")).unwrap();
            render_core_resume_scan_card(&ResumeScanCardInput {
                kind,
                sessions: &sessions,
                locale: locale(input),
                conversation_key,
                bridge_chat_type: chat_type(input).unwrap(),
                reply_in_thread,
            })
        }
        "account" => render_lark_account_card(string("instanceName"), text(input, "stateDir"), locale(input)),
        "board" => {
            let status = BoardTaskStatus::from_name(text(&input["task"], "status")).unwrap();
            let task = BoardTaskRecord { id: text(&input["task"], "id").to_owned(), status, ..task.clone() };
            render_core_board_task_card(&BoardTaskCardInput {
                task: &task,
                markdown: text(input, "markdown"),
                locale: locale(input),
                conversation_key,
                bridge_chat_type: chat_type(input).unwrap(),
                bridge_chat_id: input.i64_prop("bridgeChatId").unwrap(),
                reply_in_thread,
            })
        }
        "backgroundNotice" => {
            let EngineStreamEvent::TaskNotification(event) = serde_json::from_value(input["event"].clone()).unwrap() else { panic!("{input}") };
            json!([
                background_task_body(&event, locale(input)),
                background_task_reply_to(&event, string("replyTo")),
                background_task_context(event.origin, locale(input))
            ])
        }
        "scope" => {
            let (scopes, locale) = (scopes(input.prop("scopes")), locale(input));
            let choice = match text(input, "choice") {
                "once" => ApprovalChoice::Once,
                "session" => ApprovalChoice::Session,
                _ => ApprovalChoice::Deny,
            };
            json!([
                approval_scope(scopes.as_ref(), choice),
                approval_scope_label(scopes.as_ref(), choice, locale, input["completed"] == true),
                unsupported_approval_scope(locale)
            ])
        }
        other => panic!("{other}"),
    }
}

#[test]
fn cards_match() {
    common::run(async {
        let (vectors, task, started) = (vectors("cards-cards"), board_task().await, time::now_ms());
        for (index, case) in vectors.arr_prop("cards").expect("cards").iter().enumerate() {
            let (name, input) = (case[0].as_str().unwrap(), long(&case[1]));
            let mut card = render(name, &input, &task);
            common::at_recorded_time(&mut card, started, 1_800_000_000_000);
            let actual = stringify(&card);
            same(
                &digest(&actual),
                case[2].as_str().unwrap(),
                format!("case {index} {name} {}\n{}", stringify(&case[1]), actual.chars().take(3000).collect::<String>()),
            );
        }
        for case in vectors.arr_prop("commands").expect("commands") {
            let command = case[0].as_str().unwrap();
            assert_eq!(json!([command, is_core_config_command(command), is_lark_account_command(command)]), *case);
        }
        for case in vectors.arr_prop("actionValues").expect("actionValues") {
            assert_eq!(is_core_config_card_action_value(case[0].as_object().unwrap()), case[1] == true, "{case}");
        }
    });
}

/// The App's part of the group settings, as the generator stands for it.
struct App;

impl PlatformPolicy for App {
    fn group_mode(&self, request: GroupModeRequest) -> LocalFuture<'static, Res<String>> {
        let chat = request.chat_id.as_deref().unwrap_or("undefined");
        let answer = format!("[{chat} {} {} {}]", request.group, request.action, request.locale.as_str());
        Box::pin(async move { Ok(answer) })
    }
    fn requires_mention(&self, _state_dir: &str, chat_id: &str, default_mention: Option<bool>) -> LocalFuture<'static, Res<bool>> {
        let requires = chat_id != "chat-all" && default_mention != Some(false);
        Box::pin(async move { Ok(requires) })
    }
}

fn read(folder: &Path, name: &str) -> Value {
    std::fs::read_to_string(folder.join(name)).map_or(Value::Null, |content| json!(digest(&content)))
}

/// In an own process, because the settings of Codex come from its environment.
#[test]
fn settings_cards_and_actions_match() {
    let home = Folder::new();
    in_child("settings_cards_and_actions_match", &[("HOME", home.path()), ("USERPROFILE", home.path()), ("CODEX_HOME", home.path()), ("PATH", "")], || {
        common::run(replay_settings())
    });
}

async fn replay_settings() {
    set_platform_policy(Rc::new(App));
    let codex_home = std::env::var("CODEX_HOME").unwrap();
    for (index, case) in vectors("cards-cards").arr_prop("configs").expect("configs").iter().enumerate() {
        let folder = Folder::new();
        std::fs::write(Path::new(&codex_home).join("config.toml"), text(case, "codex")).unwrap();
        for (name, key) in [("config.json", "config"), ("session.json", "sessions"), ("known-chats.json", "known")] {
            if let Some(content) = case.prop(key) {
                std::fs::write(folder.0.join(name), content.as_str().map_or_else(|| stringify(content), str::to_owned)).unwrap();
            }
        }
        let place = &case["where"];
        let card = async |notice: Option<&str>| {
            let context = ConfigCardContext {
                state_dir: folder.path().to_owned(),
                conversation_key: text(place, "conversationKey").to_owned(),
                bridge_chat_type: chat_type(place).unwrap(),
                lark_chat_id: text(place, "larkChatId").to_owned(),
                bridge_chat_id: place.i64_prop("bridgeChatId").unwrap(),
                reply_in_thread: in_thread(place),
                locale: locale(place),
                require_mention_in_group: place.bool_prop("requireMentionInGroup"),
                notice: notice.map(str::to_owned),
            };
            stringify(&render_core_config_card(context).await.expect("card")).replace(folder.path(), "<dir>")
        };
        let at = |step: usize| format!("case {index} step {step}: {}", stringify(case));
        let first = card(None).await;
        same(&digest(&first), text(case, "first"), format!("{}\n{first}", at(0)));
        for (step, expected) in case.arr_prop("steps").unwrap().iter().enumerate() {
            let form = expected[1].as_object().cloned().unwrap_or_default();
            let answer = apply_core_config_card_action(folder.path(), expected[0].as_object().unwrap(), locale(place), &form).await;
            let answer = answer.unwrap_or_else(|error| format!("! {}", if error.name() == "SyntaxError" { "SyntaxError" } else { error.message() }));
            same(&answer.replace(folder.path(), "<dir>"), expected[2].as_str().unwrap(), at(step + 1));
            let shown = card(Some(&answer)).await;
            same(&digest(&shown), expected[3].as_str().unwrap(), format!("{}\n{shown}", at(step + 1)));
        }
        assert_eq!(read(&folder.0, "config.json"), case["written"], "{}\n{:?}", at(99), std::fs::read_to_string(folder.0.join("config.json")));
        assert_eq!(read(&folder.0, "session.json"), case["left"], "{}", at(99));
    }
}

#[test]
fn custom_acp_rejects_full_auto_on_old_config_cards() {
    common::run(async {
        let folder = Folder::new();
        let file = folder.0.join("config.json");
        let initial = r#"{"engine":"custom-acp","approvalMode":"normal"}"#;
        std::fs::write(&file, initial).unwrap();
        for action in ["yolo", "submit"] {
            let choice = json!({ "cctb_lark": "config", "action": action, "value": "on", "conversationKey": "k" });
            let form = json!({ "yolo": "on" });
            let notice = apply_core_config_card_action(folder.path(), choice.as_object().unwrap(), Locale::En, form.as_object().unwrap()).await.unwrap();
            assert!(notice.contains("no sandboxed full-auto"), "{notice}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), initial);
        }
    });
}

/// `/config` never turns the paid mode of Claude on: it only says whether and
/// where that can be done.
#[test]
fn claude_fast_mode_is_only_explained() {
    common::run(async {
        let folder = Folder::new();
        std::fs::write(folder.0.join("config.json"), r#"{"engine":"claude"}"#).unwrap();
        let locale = Locale::En;
        let action: Map<String, Value> =
            serde_json::from_value(json!({ "cctb_lark": "config", "action": "fast", "value": "on", "conversationKey": "k" })).unwrap();
        let refused = |reason: &str| host_t!(locale, "当前模型或账号暂不支持开启 Claude Fast Mode：{0}", reason);
        let unchecked = host_t!(locale, "未通过原生能力检查");
        for (settings, expected) in [
            (json!({ "ok": false, "error": "x" }), host_t!(locale, "当前引擎或 CLI 版本暂不支持开启 Claude Fast Mode。")),
            (json!({ "ok": true, "settings": { "supported": false, "reason": "old", "tiers": [] } }), refused("old")),
            (json!({ "ok": true, "settings": { "supported": true, "tiers": [] } }), refused(&unchecked)),
            (
                json!({ "ok": true, "settings": { "supported": true, "reason": "b", "tiers": [{ "id": "fast", "eligible": false, "reason": "a" }] } }),
                refused("a"),
            ),
            (
                json!({ "ok": true, "settings": { "supported": true, "tiers": [{ "id": "standard", "eligible": true }, { "id": "fast", "eligible": true }] } }),
                host_t!(
                    locale,
                    "启用 Claude Fast Mode 会按更高单价消耗额度并使用独立 prompt cache（仅对支持的模型生效），本次尚未修改设置。请在聊天内打开「速度模式」确认，或发送 `/fast on confirm` 确认启用。"
                ),
            ),
        ] {
            let answer = settings.clone();
            speed_settings::connect(Rc::new(move |_, engine| {
                assert_eq!(engine, Engine::Claude);
                let answer = answer.clone();
                Box::pin(async move { Ok(answer) })
            }));
            assert_eq!(apply_core_config_card_action(folder.path(), &action, locale, &Map::new()).await.unwrap(), expected, "{settings}");
            assert_eq!(std::fs::read_to_string(folder.0.join("config.json")).unwrap(), r#"{"engine":"claude"}"#);
        }
    });
}
