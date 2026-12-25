//! Plays the scenarios of `bot-worker/vectors/bus-core.ts` again: whole team
//! commands of the App, from the message to what its channel is told to show.
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use bytes::Bytes;
use support::{Folder, run};
use tb_bus::bus::*;
use tb_bus::bus_protocol::{BusProtocolErrorInput, bus_protocol_error};
use tb_core_api::{
    ActiveRun, AgentBusRun, BridgeOpenSide, BusTalkResponse, Card, CoreBridge, CoreChannel, RunController, SendInput, SendOptions, ServiceRuntime, TurnInput,
    TurnResponse,
};
use tb_engine_api::{AdapterResponse, ApprovalDecision, ApprovalRequest, Engine, EngineStreamEvent, SideMessage, SideSession};
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortController, JsError, Res, Value, json, obj, re};
use tb_media::message_normalizer::{ChatMode, IncomingMessage, NormalizedBridgeMessage, ResourceDescriptor, normalize_core_message};
use tb_media::platform_policy::{AgentInstructionContext, AgentInstructionOptions, PlatformPolicy, set_platform_policy};

type Log = Rc<RefCell<Vec<Value>>>;

fn entry(kind: &str, rest: impl IntoIterator<Item = Value>) -> Value {
    std::iter::once(Value::from(kind)).chain(rest).collect()
}

/// The App's side of a conversation, written down.
struct Surface {
    log: Log,
    refuse: Option<String>,
    sent: Cell<usize>,
}

#[async_trait(?Send)]
impl CoreChannel for Surface {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<String> {
        let content = match input {
            SendInput::Text(text) => obj! { "text": text },
            SendInput::Markdown(text) => obj! { "markdown": text },
            SendInput::Card(card) => obj! { "card": card.body },
            SendInput::Post(post) => obj! { "post": post },
            SendInput::Widget(widget) => obj! { "widget": widget },
            SendInput::Media { kind, .. } => panic!("no file here: {}", kind.as_str()),
        };
        if self.refuse.as_ref().is_some_and(|kind| content.get(kind).is_some()) {
            let kinds: Value = content.as_object().unwrap().keys().map(String::as_str).collect();
            self.log.borrow_mut().push(entry("refused", [kinds]));
            return Err(JsError::new("refused"));
        }
        let options = obj! { "replyTo" ?: options.reply_to, "replyInThread" ?: options.reply_in_thread.then_some(true) };
        self.log.borrow_mut().push(entry("send", [to.into(), content, options]));
        self.sent.set(self.sent.get() + 1);
        Ok(format!("om_{}", self.sent.get()))
    }
    async fn update_card(&self, message_id: &str, card: Card, _run_plan_refresh: bool) -> Res {
        self.log.borrow_mut().push(entry("update", [message_id.into(), card.body]));
        Ok(())
    }
    async fn recall_message(&self, _message_id: &str) -> Res {
        Ok(())
    }
    async fn add_reaction(&self, _message_id: &str, _emoji_type: &str) -> Res<String> {
        Ok(String::new())
    }
    async fn remove_reaction(&self, _message_id: &str, _reaction_id: &str) -> Res {
        Ok(())
    }
    async fn remove_reaction_by_emoji(&self, _message_id: &str, _emoji_type: &str) -> Res<bool> {
        Ok(false)
    }
    async fn download_resource(&self, _file_key: &str) -> Res<Bytes> {
        Err(JsError::new("no files here"))
    }
    async fn get_chat_mode(&self, _chat_id: &str) -> Res<ChatMode> {
        Err(JsError::new("no modes here"))
    }
}

fn mask(text: &str) -> String {
    let text = re!("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").replace_all(text, "<uuid>");
    let text = re!(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z").replace_all(&text, "<time>");
    let text = re!(r#"("durationMs":\s*)\d+"#).replace_all(&text, "$10");
    re!(r"-(?:90071\d{11}|2\d{9})\b").replace_all(&text, "0")
}

fn message(step: &Value, index: usize) -> NormalizedBridgeMessage {
    let file = ResourceDescriptor { kind: "file".into(), file_key: Some("f1".into()), file_name: Some("a.txt".into()), ..ResourceDescriptor::default() };
    let text = step.str_prop("text").unwrap();
    let incoming = IncomingMessage {
        message_id: format!("om_in_{index}"),
        chat_id: "chat_1".into(),
        chat_type: if step.get("group").is_some() { "group" } else { "p2p" }.into(),
        sender_id: "ou_1".into(),
        content: Some(text.into()),
        raw_content_type: Some("text".into()),
        thread_id: step.str_prop("thread").map(str::to_owned),
        agent_bus: step.get("agentBus").cloned(),
        resources: step.get("attachments").map(|_| file).into_iter().collect(),
        ..IncomingMessage::default()
    };
    let mut normalized = normalize_core_message(incoming, false).unwrap();
    normalized.text = text.to_owned();
    normalized
}

/// Which turns hold the conversation, and whether they are its current ones.
fn slot(runtime: &ServiceRuntime, key: &str) -> Value {
    let (active, others) = (runtime.active_runs.get(key), runtime.concurrent_runs.get(key).unwrap_or_default());
    let current = |run: &Rc<ActiveRun>| is_core_run_active(runtime, key, &run.abort_controller);
    let held: [Value; 3] = [active.is_some().into(), others.len().into(), active.as_ref().is_some_and(current).into()];
    held.into_iter().chain(others.iter().map(|run| Value::from(current(run)))).collect()
}

struct Script {
    left: RefCell<Vec<Value>>,
    log: Log,
    runtime: ServiceRuntime,
    key: String,
    stop_run: AbortController,
}

impl Script {
    async fn answer(&self, to: &str, prompt: &str, turn: Option<&TurnInput>) -> Res<AdapterResponse> {
        let fits = |rule: &Value| rule.str_prop("to").is_none_or(|name| name == to) && rule.str_prop("has").is_none_or(|text| prompt.contains(text));
        let found = self.left.borrow().iter().position(fits);
        let Some(rule) = found.map(|index| self.left.borrow_mut().remove(index)) else { return Err(JsError::new(format!("no answer for {to}"))) };
        for event in rule.arr_prop("events").into_iter().flatten() {
            let event: EngineStreamEvent = serde_json::from_value(event.clone()).unwrap();
            if let Some(receive) = turn.and_then(|turn| turn.on_engine_event.as_ref()) {
                receive(event).await?;
            }
        }
        if rule.get("approve").is_some() {
            let approval = ApprovalRequest {
                engine: Engine::Codex,
                tool_name: "Bash".into(),
                tool_input: obj! { "command": "ls" },
                worker_name: None,
                cwd: None,
                session_id: None,
                abort_signal: None,
                permission_suggestions: None,
                approval_scopes: None,
                supports_answer_progress: false,
            };
            let decision = match turn.and_then(|turn| turn.on_approval_request.as_ref()) {
                Some(ask) => match ask(approval).await? {
                    ApprovalDecision::Deny | ApprovalDecision::DenyWith(_) => obj! { "behavior": "deny" },
                    ApprovalDecision::Allow { .. } => obj! { "behavior": "allow" },
                },
                None => Value::Null,
            };
            self.log.borrow_mut().push(entry("approved", [decision]));
        }
        if rule.get("stop").is_some() {
            let runs = self.runtime.active_runs.get(&self.key).into_iter().chain(self.runtime.concurrent_runs.get(&self.key).unwrap_or_default());
            runs.for_each(|run| run.abort_controller.abort());
        }
        if rule.get("stopRun").is_some() {
            self.stop_run.abort();
        }
        if let Some(error) = rule.get("error") {
            let message = error.str_prop("message").unwrap().to_owned();
            return Err(match error.str_prop("code") {
                Some(code) => bus_protocol_error(BusProtocolErrorInput { code: code.into(), message, retryable: false, ..BusProtocolErrorInput::default() }),
                None => JsError::new(message),
            });
        }
        Ok(AdapterResponse { text: rule.str_prop("text").unwrap().to_owned(), ..AdapterResponse::default() })
    }
}

/// The Bot, and the side question of a conversation unless that has no session yet.
struct Bot {
    script: Rc<Script>,
    unbound: bool,
}

#[async_trait(?Send)]
impl CoreBridge for Bot {
    async fn handle_authorized_message(&self, turn: TurnInput) -> Res<TurnResponse> {
        let turns = &self.script;
        turns.log.borrow_mut().push(entry("turn", [obj! {
            "chatId": turn.chat_id, "userId": turn.user_id, "chatType": turn.chat_type, "messageThreadId": turn.message_thread_id,
            "conversationKey": turn.conversation_key, "locale": turn.locale.unwrap().as_str(), "text": turn.text,
            "workspaceOverride": turn.workspace_override, "sessionIdOverride": turn.session_id_override,
            "instructions": turn.instructions, "turnInstructions": turn.turn_instructions.is_some(), "abortSignal": turn.abort_signal.is_some(),
            "onApprovalRequest": turn.on_approval_request.is_some(), "onEngineEvent": turn.on_engine_event.is_some(), "slot": slot(&turns.runtime, &turns.key),
        }]));
        turns.answer("owner", &turn.text, Some(&turn)).await.map(Into::into)
    }
    async fn open_side_session(&self, input: BridgeOpenSide) -> Res<Rc<dyn SideSession>> {
        self.script.log.borrow_mut().push(entry(
            "side",
            [obj! {
                "chatId": input.chat_id, "userId": input.user_id, "chatType": input.chat_type, "conversationKey": input.conversation_key,
                "workspaceOverride": input.workspace_override, "locale": input.locale.unwrap().as_str(), "abortSignal": input.abort_signal.is_some(),
            }],
        ));
        if self.unbound {
            return Err(JsError::new("no_main_session"));
        }
        Ok(Rc::new(Aside(self.script.clone())))
    }
}

struct Aside(Rc<Script>);

#[async_trait(?Send)]
impl SideSession for Aside {
    fn native_id(&self) -> &str {
        "side"
    }
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        self.0.log.borrow_mut().push(entry("asked", [input.text.as_str().into()]));
        let turn = TurnInput { on_engine_event: Some(input.on_engine_event), ..TurnInput::default() };
        self.0.answer("side", &input.text, Some(&turn)).await
    }
    async fn dispose(&self) -> Res {
        self.0.log.borrow_mut().push(entry("disposed", []));
        Ok(())
    }
}

async fn step(scenario: &Value, step: &Value, index: usize, dir: &str) {
    let (name, text) = (scenario.str_prop("name").unwrap(), step.str_prop("text").unwrap());
    let label = format!("{name}: {index} {text}");
    let normalized = message(step, index);
    let key = normalized.conversation_key.clone();
    let (log, stop_run) = (Log::default(), AbortController::new());
    if step.get("aborted").is_some() {
        stop_run.abort();
    }
    let mut runtime = ServiceRuntime::new(None);
    if step.get("busy").is_some() {
        runtime.active_runs.set(&key, Rc::default());
    }
    let script = Rc::new(Script {
        left: RefCell::new(step.arr_prop("answers").cloned().unwrap_or_default()),
        log: log.clone(),
        runtime: runtime.clone(),
        key: key.clone(),
        stop_run: stop_run.clone(),
    });
    let peers = script.clone();
    runtime.bus.delegate_to_instance = Some(Rc::new(move |input| {
        let peers = peers.clone();
        Box::pin(async move {
            peers.log.borrow_mut().push(entry(
                "delegate",
                [obj! {
                    "fromInstance": input.from_instance, "targetInstance": input.target_instance, "prompt": input.prompt,
                    "agentBusMemberIndex": input.agent_bus_member_index, "slot": slot(&peers.runtime, &peers.key),
                }],
            ));
            let answer = peers.answer(&input.target_instance, &input.prompt, None).await?;
            Ok(BusTalkResponse { success: true, text: answer.text, from_instance: Some(input.target_instance), ..BusTalkResponse::default() })
        })
    }));
    if step.get("observed").is_some() {
        let (started, outcomes) = (log.clone(), log.clone());
        runtime.bus.agent_bus_run = Some(AgentBusRun {
            signal: stop_run.signal(),
            started: Rc::new(move || started.borrow_mut().push(entry("started", []))),
            outcome: Rc::new(move |outcome, detail| outcomes.borrow_mut().push(entry("outcome", [outcome.into(), detail.map_or(Value::Null, Value::from)]))),
        });
    }
    let bridge = Rc::new(Bot { script, unbound: step.get("unbound").is_some() });
    let approvals = log.clone();
    let input = BusCommandInput {
        channel: Rc::new(Surface { log: log.clone(), refuse: scenario.str_prop("refuse").map(str::to_owned), sent: Cell::new(0) }),
        bridge,
        runtime: runtime.clone(),
        state_dir: dir.to_owned(),
        instance_name: match step.get("instance") {
            Some(name) => name.as_str().map(str::to_owned),
            None => Some("owner".into()),
        },
        request_approval: Rc::new(move |approval| {
            approvals.borrow_mut().push(entry("approval", [obj! {
                "chatId": approval.chat_id, "conversationKey": approval.conversation_key, "bridgeChatType": if approval.group == Some(true) { "group" } else { "private" },
                "requesterUserId": approval.requester_user_id, "replyTo": approval.reply_to, "replyInThread": approval.reply_in_thread,
                "locale": approval.locale.unwrap().as_str(), "toolName": approval.request.tool_name, "aborted": approval.abort_signal.unwrap().is_aborted(),
            }]));
            Box::pin(async { Ok(ApprovalDecision::Deny) })
        }),
    };
    let handled = match step.str_prop("run").unwrap() {
        "board" => handle_core_board_command(input, &normalized, text).await,
        "mini" => handle_core_mini_bus_command(input, &normalized, text).await,
        "delegation" => handle_core_delegation_command(input, &normalized, text).await,
        "crew" => handle_core_crew_workflow(input, Some(stop_run.signal()), &normalized, text).await,
        _ => {
            let activated = log.clone();
            let activate = move || {
                activated.borrow_mut().push(entry("activated", []));
                RunController::default()
            };
            handle_core_agent_bus_run(input, &normalized, Rc::new(activate)).await
        }
    };
    let handled = handled.map_or_else(|error| obj! { "error": error.message() }, Value::from);
    let log = json::parse(&mask(&stringify(&Value::from(log.take())).replace(dir, "<dir>"))).unwrap();
    let (mine, original) = (log.as_array().unwrap(), step.arr_prop("log").unwrap());
    for (at, (mine, original)) in mine.iter().zip(original).enumerate() {
        assert_eq!(stringify(mine), stringify(original), "{label}, entry {at}");
    }
    assert_eq!(mine.len(), original.len(), "{label}\n{mine:#?}\n{original:#?}");
    assert_eq!(handled, step["out"], "{label}");
    assert_eq!(slot(&runtime, &key), step["after"], "{label}");
}

struct Rules;
impl PlatformPolicy for Rules {
    fn instructions(&self, options: &AgentInstructionOptions) -> String {
        let engine = options.engine.unwrap().as_str();
        let (chrome, timezone) = (options.claude_chrome.unwrap(), options.timezone.as_ref().unwrap());
        assert_eq!(options.context, Some(AgentInstructionContext::Bus));
        format!("rules {engine} {chrome} {timezone} bus")
    }
}

/// Plays the scenarios whose name starts so.
fn play(prefix: &str) {
    set_platform_policy(Rc::new(Rules));
    let all = json::parse(include_str!("../../../vectors/bus-core.json")).expect("vectors");
    let mut played = 0;
    for scenario in all.as_array().unwrap().iter().filter(|scenario| scenario.str_prop("name").unwrap().starts_with(prefix)) {
        let folder = Folder::new();
        let dir = folder.bot("bot", &stringify(&scenario["config"]));
        run(async {
            for (index, case) in scenario.arr_prop("steps").unwrap().iter().enumerate() {
                step(scenario, case, index, &dir).await;
            }
        });
        let mine = mask(&folder.read("bot/timeline.log.jsonl").replace(&dir, "<dir>"));
        let original = scenario.str_prop("timeline").unwrap();
        for (index, (mine, original)) in mine.lines().zip(original.lines()).enumerate() {
            assert_eq!(mine, original, "{prefix}: timeline line {index}");
        }
        assert_eq!(mine.lines().count(), original.lines().count(), "{prefix}: timeline");
        played += 1;
    }
    assert!(played > 0);
}

#[test]
fn commands_match() {
    play("commands");
}

#[test]
fn stopped_commands_match() {
    play("stopped");
}

#[test]
fn agent_bus_runs_match() {
    play("agent bus");
}

/// omp answers `/btw` in the conversation; the other engines answer it elsewhere.
#[test]
fn side_questions_match() {
    play("side questions");
}

/// Files, tables, refused cards and the notices of background tasks.
#[test]
fn full_delivery_matches() {
    play("full");
}
