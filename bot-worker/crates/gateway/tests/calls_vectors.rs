//! Replays the results that bot-worker/vectors/gateway-calls.ts recorded from
//! the handlers of Hub calls of the TypeScript worker.
mod calls_support;
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use calls_support::{Connected, FakeSide, Temp, answer, direct_chat, same, settle};
use support::{run, until};
use tb_core_api::{BridgeOpenSide, CoreBridge, HistoryApply, HistoryScope, ServiceRuntime, TurnInput, TurnResponse};
use tb_engine_api::errors::{kimi_prompt_busy, kimi_prompt_failure, kimi_turn_failed};
use tb_engine_api::{AdapterUsage, AppPlatformTools, EngineStreamEvent, EventSink, SideAttachment, SideAttachments, SideCapability, SideSession, TextEvent};
use tb_engine_kit::Env;
use tb_gateway::commands::{
    CommandPolicy, apply_gateway_group_mode, gateway_command_policy, gateway_commands, gateway_native_command_help, render_gateway_help,
};
use tb_gateway::config::read_gateway_config;
use tb_gateway::conversation_history::GatewayConversationHistory;
use tb_gateway::conversation_title::{GatewayTitleSummary, TitleSummaryOptions, title_prompt};
use tb_gateway::environment::load_gateway_configuration;
use tb_gateway::group_workspaces::{group_workspace_turn, require_group_main_folder};
use tb_gateway::isolated_answer::parse_isolated_result;
use tb_gateway::side_attachments::{MaterializeInput, materialize_side_attachments};
use tb_gateway::side_audio::is_side_audio;
use tb_gateway::side_sessions::{
    AskAttachments, CoreSideSessions, PublishDelivery, SideAttachmentRef, SideHost, SideScope, side_error_code, side_session_error,
};
use tb_gateway::steering::{bot_steer_text, workbench_steer_text};
use tb_js::json::ValueExt;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, hash, json, obj, re};
use tb_locale::Locale;
use tb_state::session_store::{SessionRecord, SessionStore};

fn vectors(section: &str) -> Value {
    json::parse(include_str!("../../../vectors/gateway-calls.json")).unwrap()[section].clone()
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn locale(value: &Value) -> Locale {
    match text(value) {
        "zh" => Locale::Zh,
        "ja" => Locale::Ja,
        _ => Locale::En,
    }
}

/// A recorded value with the placeholders filled in for this run.
fn located(value: &Value, temp: &Temp) -> Value {
    let quoted = json::stringify(&temp.0);
    let root = &quoted[1..quoted.len() - 1];
    json::parse(&json::stringify(value).replace("$ROOT", root).replace("$NAME", tb_js::path::basename(&temp.0))).unwrap()
}

fn own_commands(value: &Value) -> Vec<(String, String)> {
    list(value).iter().map(|own| (own.str_prop("name").unwrap().to_owned(), own.str_prop("description").unwrap_or("").to_owned())).collect()
}

#[test]
fn command_lists_are_alike() {
    let recorded = vectors("commands");
    for (command, policy) in recorded["policies"].as_object().unwrap() {
        let name = gateway_command_policy(command).map(|policy| match policy {
            CommandPolicy::Shared => "shared",
            CommandPolicy::Native => "native",
            CommandPolicy::Feishu => "feishu",
        });
        assert_eq!(name, policy.as_str(), "{command}");
    }
    let names = |commands: Vec<tb_gateway::commands::AppCommand>| Value::from(commands.iter().map(|own| own.command.to_string()).collect::<Vec<_>>());
    for case in list(&recorded["full"]) {
        let commands = gateway_commands(text(&case["engine"]), "", &[], None);
        assert_eq!(json::stringify(&commands), json::stringify(&case["commands"]), "{}", case["engine"]);
    }
    for case in list(&recorded["names"]) {
        assert_eq!(names(gateway_commands(text(&case["engine"]), text(&case["query"]), &[], None)), case["names"], "{} {}", case["engine"], case["query"]);
    }
    for case in list(&recorded["restart"]) {
        assert_eq!(names(gateway_commands(text(&case["engine"]), "", &[], case["restart"].as_bool())), case["names"], "{case}");
    }
    for case in list(&recorded["advertised"]) {
        let own = own_commands(&recorded["lists"][case["index"].as_u64().unwrap() as usize]);
        let query = text(&case["query"]);
        let mut commands = gateway_commands(text(&case["engine"]), query, &own, None);
        if query.is_empty() {
            commands.retain(|command| own.iter().any(|(name, _)| *name == command.command));
        }
        assert_eq!(json::stringify(&commands), json::stringify(&case["commands"]), "{} {query} {}", case["engine"], case["index"]);
    }
    for case in list(&recorded["help"]) {
        let help = render_gateway_help(text(&case["engine"]), locale(&case["locale"]), case["restart"].as_bool());
        assert_eq!(help, text(&case["text"]), "{} {} {}", case["engine"], case["locale"], case["restart"]);
    }
    for case in list(&recorded["native"]) {
        assert_eq!(gateway_native_command_help(text(&case["command"]), locale(&case["locale"])).as_deref(), case["text"].as_str(), "{case}");
    }
}

#[test]
fn group_modes_read_alike() {
    run(async {
        let temp = Temp::new();
        for (index, case) in list(&vectors("groupModes")).iter().enumerate() {
            let (state, chat, at) = (temp.directory(&index.to_string()), case["chatId"].as_str(), locale(&case["locale"]));
            if let Some(before) = case["before"].as_str() {
                apply_gateway_group_mode(&state, chat, true, before, at, true).await.unwrap();
            }
            let listens = case["defaultRequiresMention"] == true;
            let shown = apply_gateway_group_mode(&state, chat, case["isGroup"] == true, text(&case["action"]), at, listens).await.unwrap();
            assert_eq!(shown, text(&case["text"]), "{case}");
        }
    });
}

#[test]
fn isolated_results_are_alike() {
    let recorded = vectors("isolated");
    for case in list(&recorded["cases"]) {
        for (output, result) in list(&recorded["outputs"]).iter().zip(list(&case["results"])) {
            let parsed = parse_isolated_result(text(output), &case["request"]).unwrap_or(Value::Null);
            same(&parsed, result, &format!("{} {:.80}", case["request"], text(output)));
        }
    }
}

#[test]
fn group_folders_are_described_alike() {
    run(async {
        let temp = Temp::new();
        for name in ["main", "main/nested", "other/main", "with \"quotes\" and\ttab", "项目"] {
            temp.directory(name);
        }
        temp.write("a-file", "x");
        for case in list(&vectors("groups")) {
            let case = located(case, &temp);
            let folders: Vec<String> = list(&case["folders"]).iter().map(|folder| text(folder).to_owned()).collect();
            let turn = match group_workspace_turn(&folders, case["cwd"].as_str()).await {
                Ok(turn) => json!({ "value": turn.map(|turn| obj! { "extraWorkspaces": turn.extra_workspaces, "reference": turn.reference }) }),
                Err(error) => obj! { "error": error.message(), "name": error.name() },
            };
            same(&turn, &case["turn"], &json::stringify(&case["folders"]));
            let main = match require_group_main_folder(&folders, case["cwd"].as_str()).await {
                Ok(()) => json!({ "value": null }),
                Err(error) => obj! { "error": error.message(), "name": error.name() },
            };
            same(&main, &case["main"], &json::stringify(&case["folders"]));
        }
    });
}

#[test]
fn environments_and_configs_are_read_alike() {
    run(async {
        let temp = Temp::new();
        for (index, case) in list(&vectors("environments")).iter().enumerate() {
            let place = temp.directory(&format!("env-{index}"));
            let (state, home) = (temp.directory(&format!("env-{index}/state")), format!("{place}/home"));
            for (name, content) in case["files"].as_object().unwrap() {
                temp.write(&format!("env-{index}/{name}"), text(content));
            }
            let base: Env = case["base"].as_object().unwrap().iter().map(|(key, value)| (key.clone(), text(value).replace("$HOME", &home))).collect();
            let loaded = load_gateway_configuration(&state, "bot_a", &base).await.unwrap();
            assert_eq!(loaded.default_asr_install, case["defaultAsrInstall"] == true);
            let expected = located(&case["env"], &temp);
            let env: std::collections::BTreeMap<&str, &str> = loaded.env.iter().collect();
            let expected: std::collections::BTreeMap<&str, &str> =
                expected.as_object().unwrap().iter().map(|(key, value)| (key.as_str(), text(value))).collect();
            assert_eq!(env, expected, "{index}");
        }
        for (index, case) in list(&vectors("configs")).iter().enumerate() {
            let state = temp.directory(&format!("config-{index}"));
            if let Some(content) = case["text"].as_str() {
                temp.write(&format!("config-{index}/config.json"), content);
            }
            let config = read_gateway_config(&state).await.ok().map(|config| {
                obj! { "enabled": config.enabled, "hubUrl": config.hub_url, "secretPath" ?: config.secret_path, "alertChatId" ?: config.alert_chat_id }
            });
            assert_eq!(config.unwrap_or(Value::Null), case["config"], "{case}");
        }
    });
}

struct TitleBridge(Rc<FakeSide>);

#[async_trait(?Send)]
impl CoreBridge for TitleBridge {
    async fn handle_authorized_message(&self, _: TurnInput) -> Res<TurnResponse> {
        unreachable!()
    }
    fn side_capability(&self, _: Option<&str>, _: bool) -> SideCapability {
        SideCapability { native_context: true, concurrent: true, ..SideCapability::NONE }
    }
    async fn open_side_session(&self, _: BridgeOpenSide) -> Res<Rc<dyn SideSession>> {
        Ok(self.0.clone())
    }
}

#[test]
fn titles_are_accepted_alike() {
    run(async {
        let (temp, recorded) = (Temp::new(), vectors("titles"));
        assert_eq!(title_prompt("Why does \"it\" fail?\n", "因为 <x> & 'y'"), text(&recorded["prompt"]));
        temp.write("config.json", r#"{"engine":"claude","locale":"en"}"#);
        let record = SessionRecord {
            telegram_chat_id: 1,
            conversation_key: Some("lark:gw_chat".into()),
            codex_session_id: "session-1".into(),
            updated_at: "2026-01-01T00:00:00.000Z".into(),
            ..SessionRecord::default()
        };
        SessionStore::new(&temp.path("session.json")).upsert(record).await.unwrap();
        for case in list(&recorded["cases"]) {
            let summary = GatewayTitleSummary::new(TitleSummaryOptions {
                state_dir: temp.0.clone(),
                bot_id: "bot".into(),
                bridge: Rc::new(TitleBridge(FakeSide::answering(text(&case["answer"])))),
                read_conversation: Rc::new(|_, _| Box::pin(async { Ok(direct_chat()) })),
                unavailable: None,
                turn_limited: false,
                foreground_busy: None,
            });
            let request = json!({ "conversationId": "gw_chat", "userId": "owner", "prompt": "Why does \"it\" fail?\n", "reply": "因为 <x> & 'y'" });
            same(&summary.call(request, None).await.unwrap(), &case["title"], &format!("{:.80}", text(&case["answer"])));
        }
    });
}

#[derive(Default)]
struct HistoryBridge(RefCell<Vec<Value>>);

#[async_trait(?Send)]
impl CoreBridge for HistoryBridge {
    async fn handle_authorized_message(&self, _: TurnInput) -> Res<TurnResponse> {
        unreachable!()
    }
    async fn get_conversation_history(&self, _: HistoryScope, _: bool) -> Res<Value> {
        Ok(json!({ "supported": true, "revision": "rev_1", "bindingGeneration": "gen_1", "sourceSessionId": "native-1" }))
    }
    async fn apply_conversation_history(&self, input: HistoryApply) -> Res<Value> {
        self.0.borrow_mut().push(obj! {
            "chatId": input.scope.chat_id,
            "conversationKey": input.scope.conversation_key,
            "workspaceOverride" ?: input.scope.workspace_override,
            "operationId": input.operation_id,
            "expectedRevision": input.expected_revision,
            "action": input.action,
            "nativeAnchor" ?: input.native_anchor,
        });
        Ok(json!({ "sourceSessionId": "native-1", "outcome": "applied", "destinationSessionId": "native-2" }))
    }
}

#[test]
fn history_operations_are_recorded_alike() {
    run(async {
        for case in list(&vectors("history")) {
            let hub = Connected::new("codex", &["conversations.history.v1"], |method, _| match method {
                "history.authorize" => Some(json!({ "allowed": true })),
                "conversation" => Some(direct_chat()),
                _ => Some(json!({})),
            })
            .await;
            std::fs::write(format!("{}/config.json", hub.state()), r#"{"engine":"codex","workspacePath":" /work "}"#).unwrap();
            let bridge = Rc::new(HistoryBridge::default());
            let history =
                GatewayConversationHistory::new(bridge.clone(), hub.channel.clone(), ServiceRuntime::new(None), hub.state(), "bot_a", Rc::new(|_| false), None);
            let result = history.call("history.apply", case["request"].clone()).await.unwrap();
            same(&result, &case["result"], "result");
            until("publication", || !hub.asked("history.result").is_empty()).await;
            same(&hub.asked("history.result").into(), &case["published"], "published");
            same(&bridge.0.take().into(), &case["applied"], "applied");
            let receipt = format!("{}/gateway-receipts/{}.json", hub.state(), hash::sha256_hex("history:owner:op_1:identity"));
            let receipt = json::parse(&std::fs::read_to_string(receipt).unwrap()).unwrap();
            same(&receipt["result"]["result"], &case["reservation"], "reservation");
        }
    });
}

#[test]
fn steering_texts_are_alike() {
    let recorded = vectors("steering");
    for case in list(&recorded["workbench"]) {
        assert_eq!(workbench_steer_text("gw_chat", Some("msg_1"), &case["workbench"], "do it"), text(&case["texts"][0]));
        assert_eq!(workbench_steer_text("gw_chat", None, &case["workbench"], ""), text(&case["texts"][1]));
    }
    for case in list(&recorded["bot"]) {
        let shown = bot_steer_text(&case["source"], "line one\nBOT-TEXT-x");
        assert_eq!(re!("BOT-TEXT-[0-9a-f]{24}", "").replace_all(&shown, "BOT-TEXT-*"), text(&case["text"]));
    }
}

#[test]
fn side_errors_and_audio_are_classified_alike() {
    let recorded = &vectors("side");
    for case in list(&recorded["errors"]["messages"]) {
        assert_eq!(side_error_code(&JsError::new(text(&case["message"]))), text(&case["code"]), "{case}");
    }
    let classes = [
        side_session_error("budget_exhausted"),
        kimi_prompt_busy(Some(JsError::new("x"))),
        kimi_prompt_failure("1", JsError::new("busy")),
        kimi_turn_failed(JsError::new("aborted"), Some("1")),
    ];
    for (error, case) in classes.iter().zip(list(&recorded["errors"]["classes"])) {
        assert_eq!(side_error_code(error), text(&case["code"]), "{case}");
    }
    for case in list(&recorded["audio"]) {
        let kind = if case["kind"] == "text" { "text" } else { "binary" };
        let (name, mime) = (text(&case["name"]).to_owned(), text(&case["mime"]).to_owned());
        let file =
            SideAttachment { attachment_id: "a".into(), path: "/x".into(), name: name.clone(), mime: mime.clone(), size: 1, kind, text: None, partial: false };
        let reference = SideAttachmentRef { id: "a".into(), name, mime, size: 1, sha256: String::new(), recording: case["recording"].as_bool() };
        assert_eq!(is_side_audio(&file, &reference), case["audio"] == true, "{case}");
    }
}

/// Standard base64 with padding.
fn from_base64(text: &str) -> Vec<u8> {
    let digit = |byte: u8| match byte {
        b'A'..=b'Z' => u32::from(byte - b'A'),
        b'a'..=b'z' => u32::from(byte - b'a') + 26,
        b'0'..=b'9' => u32::from(byte - b'0') + 52,
        b'+' => 62,
        _ => 63,
    };
    let mut bytes = Vec::new();
    for group in text.as_bytes().chunks(4) {
        let kept = group.iter().filter(|byte| **byte != b'=').count();
        let bits = group.iter().fold(0, |bits, byte| bits << 6 | if *byte == b'=' { 0 } else { digit(*byte) });
        bytes.extend_from_slice(&bits.to_be_bytes()[1..kept]);
    }
    bytes
}

#[test]
fn side_attachments_are_copied_alike() {
    run(async {
        let (temp, recorded) = (Temp::new(), &vectors("side")["attachments"]);
        let mut files = Vec::new();
        for (index, file) in list(&recorded["files"]).iter().enumerate() {
            let (name, mime) = (text(&file["name"]).to_owned(), text(&file["mime"]).to_owned());
            let bytes = match file["bytes"].as_str() {
                Some(encoded) => from_base64(encoded),
                None if mime == "text/csv" => format!("a,b\n{}", "x".repeat(99_990)).into_bytes(),
                None => "é".repeat(200_010).into_bytes(),
            };
            if let Some(length) = file["bytes"].prop("length") {
                assert_eq!((length.as_u64(), text(&file["bytes"]["sha256"])), (Some(bytes.len() as u64), hash::sha256_hex(&bytes).as_str()));
            }
            let reference =
                SideAttachmentRef { id: format!("att_{index}"), name, mime, size: bytes.len() as u64, sha256: hash::sha256_hex(&bytes), recording: None };
            files.push((reference, bytes));
        }
        let (refs, bytes): (Vec<_>, Vec<_>) = files.into_iter().unzip();
        let bytes = Rc::new(bytes);
        let input = MaterializeInput {
            directory: temp.path("copies"),
            refs,
            signal: AbortController::new().signal(),
            download: Rc::new(move |id, _| {
                let pieces: Vec<_> = bytes[id[4..].parse::<usize>().unwrap()].chunks(65_536).map(|piece| Ok(bytes::Bytes::copy_from_slice(piece))).collect();
                Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(pieces)) as tb_gateway::side_attachments::ByteStream) })
            }),
        };
        let copies = materialize_side_attachments(input).await.unwrap();
        for (copy, expected) in copies.iter().zip(list(&recorded["copies"])) {
            let shown = obj! {
                "attachmentId": copy.attachment_id,
                "path": copy.path.strip_prefix(&format!("{}/", temp.0)).unwrap(),
                "name": copy.name,
                "size": copy.size,
                "mime": copy.mime,
                "kind": copy.kind,
                "text" ?: copy.text.as_ref().map(|text| obj! { "length": tb_js::string::len16(text), "sha256": hash::sha256_hex(text) }),
                "partial" ?: copy.partial.then_some(true),
            };
            assert_eq!(shown, *expected);
            assert_eq!(std::fs::metadata(&copy.path).unwrap().len(), copy.size);
        }
        assert_eq!(copies.len(), list(&recorded["copies"]).len());
    });
}

/// The host of the recorded scenario: one text file, one delivery and an
/// engine that answers when the test says so.
struct ScenarioHost {
    side: Rc<FakeSide>,
}

#[async_trait(?Send)]
impl SideHost for ScenarioHost {
    async fn open(&self, _: Rc<SideScope>, _: AbortSignal, _: &str) -> Res<Rc<dyn SideSession>> {
        Ok(self.side.clone())
    }
    async fn before_ask(&self, _: Rc<SideScope>) -> Res {
        Ok(())
    }
    async fn record(&self, _: Rc<SideScope>, _: Option<AdapterUsage>, _: &'static str) -> Res {
        Ok(())
    }
    async fn delivery_tools(&self, _: Rc<SideScope>, _: &str, _: &str, _: AbortSignal, publish: PublishDelivery) -> Res<Option<AppPlatformTools>> {
        publish(json!({ "id": "del_1", "attachments": [{ "type": "image", "attachmentId": "att_9", "title": "p.png" }] }))?;
        Ok(None)
    }
    fn takes_attachments(&self) -> bool {
        true
    }
    async fn prepare_attachments(&self, _: Rc<SideScope>, _: &str, _: &str, _: Vec<SideAttachmentRef>, _: AbortSignal) -> Res<Vec<SideAttachment>> {
        let (name, mime) = ("a.txt".to_owned(), "text/plain".to_owned());
        Ok(vec![SideAttachment { attachment_id: "att_1".into(), path: "/x".into(), name, mime, size: 3, kind: "text", text: Some("a".into()), partial: true }])
    }
}

#[test]
fn a_side_session_looks_alike_through_its_whole_life() {
    run(async {
        let pending: Rc<RefCell<Option<(EventSink, Deferred<String>)>>> = Rc::default();
        let waiting = pending.clone();
        let side = FakeSide::new(move |input| {
            let reply = Deferred::new();
            waiting.replace(Some((input.on_engine_event.clone(), reply.clone())));
            Box::pin(async move { Ok(answer(reply.promise().await?)) })
        });
        let (now, sessions) = {
            let now = Rc::new(Cell::new(1_000_000));
            let clock = now.clone();
            (now, CoreSideSessions::with_clock(Rc::new(ScenarioHost { side }), Rc::new(move || clock.get())))
        };
        let recorded = vectors("side")["scenario"].clone();
        let steps = RefCell::new(list(&recorded).iter());
        let scope = SideScope { conversation_id: "gw_chat".into(), user_id: "owner".into(), device_id: "device".into() };
        let id = RefCell::new("side_none".to_owned());
        let step = async |name: &str, result: Res<Value>| {
            let shown = json::stringify(&result.unwrap_or_else(|error| obj! { "thrown": error.message() }));
            let expected = steps.borrow_mut().next().unwrap();
            assert_eq!(name, expected["step"]);
            assert_eq!(shown.replace(id.borrow().as_str(), "side_1"), text(&expected["reply"]), "{name}");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            settle().await;
        };
        let read = |revision| sessions.read(&scope, &id.borrow(), revision).map(Value::Object);
        let ask = |request: &str, question: &str, attachments| sessions.ask(&scope, &id.borrow(), request, question, attachments);
        let file = |index: u32, name: &str, mime: &str, size| SideAttachmentRef {
            id: format!("att_{index}"),
            name: name.into(),
            mime: mime.into(),
            size,
            sha256: (index - 1).to_string().repeat(64),
            recording: None,
        };
        let emit = |words: &str, delta| {
            let sink = pending.borrow().as_ref().unwrap().0.clone();
            let _: Promise<()> = sink(EngineStreamEvent::AssistantText(TextEvent { text: words.into(), delta, session_id: None }));
        };
        let finish = async |result: Res<String>| {
            let reply = pending.take().unwrap().1;
            match result {
                Ok(words) => reply.resolve(words),
                Err(error) => reply.reject(error),
            };
            settle().await;
        };

        let capability = json!({ "supported": true, "concurrent": true, "liveContext": false, "tools": "inherited", "delivery": true });
        let opened = sessions.open(&scope, "req_open", capability).unwrap();
        id.replace(text(&opened["view"]["id"]).to_owned());
        step("open", Ok(opened)).await;
        step("read", read(None)).await;
        step("ask", ask("q1", "first?", AskAttachments::default())).await;
        emit("Hel", true);
        emit("lo", true);
        emit("next block", false);
        step("read streaming", read(Some(1))).await;
        step("ask while busy", ask("q2", "second?", AskAttachments::default())).await;
        step("ask again", ask("q1", "first?", AskAttachments::default())).await;
        step("ask changed", ask("q1", "other", AskAttachments::default())).await;
        finish(Ok("Final answer".into())).await;
        step("read complete", read(None)).await;
        let files = vec![file(1, "a.txt", "text/plain", 3), file(2, "b.png", "image/png", 4)];
        let support = Some(SideAttachments { images: true, any_file: true, paths: false });
        step("ask with files", ask("q3", "", AskAttachments { refs: files, support })).await;
        finish(Err(JsError::new("engine is busy"))).await;
        step("read failed", read(None)).await;
        step("ask long", ask("q4", "long?", AskAttachments::default())).await;
        let own = id.borrow().clone();
        step("stop", sessions.stop(&scope, &own)).await;
        finish(Err(JsError::new("aborted"))).await;
        step("read stopped", read(None)).await;
        step("ask unsupported file", ask("q5", "x", AskAttachments { refs: vec![file(2, "b.png", "image/png", 4)], support: None })).await;
        step("read unchanged", read(Some(999))).await;
        let other = SideScope { device_id: "other".into(), ..scope.clone() };
        step("wrong owner", sessions.read(&other, &own, None).map(Value::Object)).await;
        now.set(now.get() + 90_001);
        step("read expired", read(None)).await;
        let closed = sessions.close(&scope, &own).await;
        step("close", closed).await;
        step("close unknown", sessions.close(&scope, "side_none").await).await;
        assert!(steps.borrow_mut().next().is_none());
        sessions.close_all().await;
    });
}
