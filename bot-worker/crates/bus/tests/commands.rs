//! Plays the scenarios of `bot-worker/vectors/bus-commands.ts` again: what every
//! team command says, starts and writes, in the order in which it does so.
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use support::{Folder, run};
use tb_board::board_service::BoardService;
use tb_board::board_store::{BoardMutationOptions, BoardTaskActor, BoardTaskInput, BoardTaskRecord, BoardTaskStatus};
use tb_bus::board_commands::handle_board_core_command;
use tb_bus::bus_config::{BusCrewConfig, BusCrewRoles};
use tb_bus::bus_protocol::{BusProtocolErrorInput, bus_protocol_error};
use tb_bus::crew_workflow::{CrewWorkflow, handle_crew_core_workflow};
use tb_bus::delegation_commands::handle_delegation_core_command;
use tb_bus::mini_bus_commands::handle_mini_bus_core_command;
use tb_bus::turn_bookkeeping::{CommandContext, CommandMessage};
use tb_cards::board_card::{BoardTaskCardInput, render_core_board_task_card};
use tb_core_api::{BusTalkResponse, TurnInput, TurnResponse};
use tb_engine_api::{AdapterResponse, ApprovalDecision, Locale};
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortController, JsError, Promise, Res, Value, json, obj, re, time};
use tb_media::chat_queue::ChatQueue;
use tb_media::message_normalizer::BridgeChatType;

fn locale(name: &str) -> Locale {
    match name {
        "en" => Locale::En,
        "ja" => Locale::Ja,
        _ => Locale::Zh,
    }
}

fn mask(text: &str) -> String {
    let text = re!("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").replace_all(text, "<uuid>");
    let text = re!(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z").replace_all(&text, "<time>");
    let text = re!(r#"("durationMs":\s*)\d+"#).replace_all(&text, "$10");
    re!(r"-(?:90071\d{11}|2\d{9})\b").replace_all(&text, "0")
}

/// The answers of a step, used up in turn.
struct Script {
    left: RefCell<Vec<Value>>,
    log: Rc<RefCell<Vec<Value>>>,
}

impl Script {
    fn answer(&self, to: &str, prompt: &str) -> Res<AdapterResponse> {
        let mut left = self.left.borrow_mut();
        let fits = |rule: &Value| rule.str_prop("to").is_none_or(|name| name == to) && rule.str_prop("has").is_none_or(|text| prompt.contains(text));
        let Some(index) = left.iter().position(fits) else { return Err(JsError::new(format!("no answer for {to}"))) };
        let rule = if left[index].get("always").is_some() { left[index].clone() } else { left.remove(index) };
        if let Some(error) = rule.get("error") {
            let message = error.str_prop("message").unwrap();
            return Err(match error.str_prop("code") {
                Some(code) => bus_protocol_error(BusProtocolErrorInput {
                    code: code.to_owned(),
                    message: message.to_owned(),
                    retryable: error.get("retryable") == Some(&Value::Bool(true)),
                    ..BusProtocolErrorInput::default()
                }),
                None => JsError::new(message),
            });
        }
        let usage = rule.get("usage").map(|usage| serde_json::from_value(usage.clone()).unwrap());
        Ok(AdapterResponse { text: rule.str_prop("text").unwrap().to_owned(), usage, ..AdapterResponse::default() })
    }

    fn turn(&self, by_thread: bool, turn: &TurnInput) -> Res<TurnResponse> {
        self.log.borrow_mut().push(Value::from_iter([
            Value::from("turn"),
            obj! {
                "chatId": turn.chat_id, "userId": turn.user_id, "chatType": turn.chat_type, "messageThreadId": turn.message_thread_id,
                "conversationKey": turn.conversation_key, "locale": turn.locale.unwrap().as_str(), "text": turn.text, "files": turn.files,
                "workspaceOverride": turn.workspace_override, "disableRuntimeTimeout": turn.disable_runtime_timeout, "sessionIdOverride": turn.session_id_override,
                "abortSignal": turn.abort_signal.is_some(), "onApprovalRequest": turn.on_approval_request.is_some(), "onEngineEvent": turn.on_engine_event.is_some(),
            },
        ]));
        let to = turn.message_thread_id.filter(|_| by_thread).map_or_else(|| "owner".to_owned(), |thread| thread.to_string());
        self.answer(&to, &turn.text).map(TurnResponse::from)
    }
}

fn context(step: &Value, state_dir: &str, queue: &ChatQueue, script: &Rc<Script>) -> CommandContext {
    let kind = step.str_prop("run").unwrap();
    let controller = AbortController::new();
    if step.get("aborted").is_some() {
        controller.abort();
    }
    let cfg = step.get("cfg").cloned().unwrap_or(Value::Null);
    let chat_id = step.get("chatId").and_then(Value::as_i64).unwrap_or(123);
    let thread = step.get("thread").and_then(Value::as_i64);
    let (say, turns, delegates, outcomes) = (script.clone(), script.clone(), script.clone(), script.clone());
    let by_thread = matches!(kind, "mini" | "board");
    CommandContext {
        state_dir: state_dir.to_owned(),
        instance_name: step.str_prop("instance").unwrap_or("owner").to_owned(),
        started_at: time::now_ms(),
        locale: locale(step.str_prop("locale").unwrap_or("zh")),
        budget_usd: cfg.get("budgetUsd").and_then(Value::as_f64),
        disable_runtime_timeout: cfg.get("disableRuntimeTimeout").is_some(),
        resume_workspace_path: cfg.str_prop("resume").map(str::to_owned),
        message: CommandMessage {
            chat_id,
            user_id: 456,
            chat_type: step.str_prop("chatType").unwrap_or("private").to_owned(),
            message_thread_id: thread,
            conversation_key: format!("conversation:{chat_id}{}", thread.map(|thread| format!(":{thread}")).unwrap_or_default()),
            text: step.str_prop("text").unwrap().to_owned(),
        },
        send_message: Rc::new(move |text| {
            say.log.borrow_mut().push(Value::from_iter(["say", &text]));
            Box::pin(async { Ok(()) })
        }),
        handle_authorized_message: Rc::new(move |turn| {
            let answer = turns.turn(by_thread, &turn);
            Box::pin(async move { answer })
        }),
        ask_aside: None,
        chat_queue: queue.clone(),
        abort_signal: Some(controller.signal()),
        on_approval_request: (kind != "delegation").then(|| -> tb_engine_api::ApprovalHandler { Rc::new(|_| Box::pin(async { Ok(ApprovalDecision::Deny) })) }),
        on_engine_event: Some(Rc::new(|_| Promise::start(async { Ok(()) }))),
        on_handle_outcome: Some(Rc::new(move |outcome, detail| {
            outcomes.log.borrow_mut().push(Value::from_iter([Value::from("outcome"), outcome.into(), detail.map_or(Value::Null, Value::from)]));
        })),
        delegate_to_instance: Some(Rc::new(move |input| {
            delegates.log.borrow_mut().push(Value::from_iter([
                Value::from("delegate"),
                obj! {
                    "fromInstance": input.from_instance, "targetInstance": input.target_instance, "prompt": input.prompt, "depth": input.depth, "stateDir": input.state_dir,
                    "timeoutMs": input.timeout_ms, "agentBusMemberIndex": input.agent_bus_member_index, "abortSignal": input.abort_signal.is_some(),
                },
            ]));
            let answer = delegates.answer(&input.target_instance, &input.prompt);
            Box::pin(async move {
                Ok(BusTalkResponse { success: true, text: answer?.text, from_instance: Some(input.target_instance), ..BusTalkResponse::default() })
            })
        })),
    }
}

fn crew_config(raw: &Value) -> BusCrewConfig {
    let role = |name: &str| raw["roles"][name].as_str().unwrap().to_owned();
    BusCrewConfig {
        coordinator: raw.str_prop("coordinator").unwrap().to_owned(),
        roles: BusCrewRoles { researcher: role("researcher"), analyst: role("analyst"), writer: role("writer"), reviewer: role("reviewer") },
        max_research_questions: raw["maxResearchQuestions"].as_i64().unwrap(),
        max_revision_rounds: raw["maxRevisionRounds"].as_i64().unwrap(),
    }
}

/// The original logs which conversation a turn waits for; the queue here
/// belongs to the context, so those lines are left out of the comparison.
fn without_queue(log: &Value) -> Vec<Value> {
    log.as_array().unwrap().iter().filter(|entry| entry[0] != "queue").cloned().collect()
}

fn play(scenario: &Value) {
    let (name, folder) = (scenario.str_prop("name").unwrap(), Folder::new());
    let dir = folder.path();
    if let Some(bus) = scenario.get("bus").filter(|bus| !bus.is_null()) {
        folder.write("config.json", &stringify(&obj! { "bus": bus.clone() }));
    }
    run(async {
        let queue = ChatQueue::default();
        for step in scenario.arr_prop("steps").unwrap() {
            let log = Rc::new(RefCell::new(Vec::new()));
            let script = Rc::new(Script { left: RefCell::new(step.arr_prop("answers").cloned().unwrap_or_default()), log: log.clone() });
            let context = context(step, &dir, &queue, &script);
            let handled = match step.str_prop("run").unwrap() {
                "delegation" => {
                    let members: Option<Vec<String>> =
                        step.arr_prop("members").map(|names| names.iter().map(|name| name.as_str().unwrap().to_owned()).collect());
                    handle_delegation_core_command(&context, members.as_deref()).await
                }
                "mini" => handle_mini_bus_core_command(&context).await,
                "crew" => {
                    let options =
                        CrewWorkflow { crew_config: step.get("crew").map(crew_config), agent_bus: step.get("agentBus").is_some(), ..CrewWorkflow::default() };
                    handle_crew_core_workflow(&context, options).await
                }
                _ => handle_board_core_command(&context).await,
            };
            let handled = handled.map_or_else(|error| obj! { "error": error.message() }, Value::from);
            let text = step.str_prop("text").unwrap();
            assert_eq!(handled, step["out"], "{name}: {text}");
            let log = json::parse(&mask(&stringify(&Value::from(log.take())).replace(&dir, "<dir>"))).unwrap();
            let (mine, original) = (without_queue(&log), without_queue(&step["log"]));
            for (index, (mine, original)) in mine.iter().zip(&original).enumerate() {
                assert_eq!(mine, original, "{name}: {text}, entry {index}");
            }
            assert_eq!(mine.len(), original.len(), "{name}: {text}\n{mine:#?}\n{original:#?}");
        }
    });

    for log in ["audit", "timeline"] {
        let mine = mask(&folder.read(&format!("{log}.log.jsonl")).replace(&dir, "<dir>"));
        let original = scenario.str_prop(log).unwrap();
        for (index, (mine, original)) in mine.lines().zip(original.lines()).enumerate() {
            assert_eq!(mine, original, "{name}: {log} line {index}");
        }
        assert_eq!(mine.lines().count(), original.lines().count(), "{name}: {log}");
    }
    let mut files: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    files.retain(|name| !["audit", "timeline", "config", "board", "kanban"].iter().any(|other| name.starts_with(other)));
    files.sort();
    assert_eq!(Value::from_iter(files), scenario["files"], "{name}");
    let mut runs: Vec<String> = std::fs::read_dir(format!("{dir}/crew-runs"))
        .map(|entries| entries.map(|entry| mask(&std::fs::read_to_string(entry.unwrap().path()).unwrap().replace(&dir, "<dir>"))).collect())
        .unwrap_or_default();
    // UTF-16 order, as `Array.prototype.sort`.
    runs.sort_by_cached_key(|text| text.encode_utf16().collect::<Vec<_>>());
    for (mine, original) in runs.iter().zip(scenario.arr_prop("crewRuns").unwrap()) {
        assert_eq!(mine, original.as_str().unwrap(), "{name}: crew run");
    }
    assert_eq!(runs.len(), scenario.arr_prop("crewRuns").unwrap().len(), "{name}");
}

fn vectors() -> Value {
    json::parse(include_str!("../../../vectors/bus-commands.json")).expect("vectors")
}

/// Plays the scenarios whose name starts so.
fn play_all(prefix: &str) {
    let (all, played) = (vectors(), Cell::new(0));
    for scenario in all.arr_prop("scenarios").unwrap() {
        if scenario.str_prop("name").unwrap().starts_with(prefix) {
            play(scenario);
            played.set(played.get() + 1);
        }
    }
    assert!(played.get() > 0);
}

#[test]
fn incomplete_commands_match() {
    play_all("incomplete");
}

#[test]
fn delegations_match() {
    play_all("delegation");
}

#[test]
fn own_and_open_targets_match() {
    play_all("only itself");
    play_all("everybody");
}

#[test]
fn budgets_match() {
    play_all("budget");
}

#[test]
fn agent_bus_runs_match() {
    play_all("agent bus");
}

#[test]
fn crews_match() {
    play_all("crew");
}

#[test]
fn mini_commands_match() {
    play_all("mini");
}

#[test]
fn board_commands_match() {
    play_all("board");
}

#[test]
fn board_cards_match() {
    let all = vectors();
    let cases = all.arr_prop("card").unwrap();
    assert_eq!(cases.len(), 54);
    let folder = Folder::new();
    let input = BoardTaskInput::new("Card", BoardTaskActor::new(1, 2, None, "c"));
    let created = run(async { BoardService::new(&folder.path()).create_task(input, BoardMutationOptions::default()).await }).unwrap();
    for case in cases {
        let task = BoardTaskRecord { id: "B1".to_owned(), status: BoardTaskStatus::from_name(case.str_prop("status").unwrap()).unwrap(), ..created.clone() };
        let card = render_core_board_task_card(&BoardTaskCardInput {
            task: &task,
            markdown: case.str_prop("markdown").unwrap(),
            locale: locale(case.str_prop("locale").unwrap()),
            conversation_key: "c",
            bridge_chat_type: case.str_prop("bridgeChatType").and_then(BridgeChatType::from_name).unwrap(),
            bridge_chat_id: 7,
            reply_in_thread: case["replyInThread"] == true,
        });
        assert_eq!(stringify(&card), case.str_prop("out").unwrap());
    }
}
