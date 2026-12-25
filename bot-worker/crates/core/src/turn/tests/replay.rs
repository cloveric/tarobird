//! Whole turns with the real run card, compared with what the original did
//! (`bot-worker/vectors/core-turn.ts`): every call of the channel and of the
//! bridge in its order, the last content of every card, the timeline, what is
//! left for a recovery, and the usage.
use tb_core_api::{AppDeliveryReceipt, ReplyContext};
use tb_engine_api::errors::{Incomplete, IncompleteReason, cancellation_unconfirmed, incomplete, native_input_unsent, turn_cancelled, with_failed_turn_usage};
use tb_js::hash::sha256_hex;
use tb_js::json::{self, ValueExt};
use tb_js::{obj, re};
use tb_media::message_normalizer::{ReplyContext as QuotedMessage, ResourceDescriptor};
use tb_state::usage_store::TurnUsage;

use super::*;

/// As in the recorder: texts with paths have to be as long.
const ROOT_CHARS: usize = 120;

/// The calls of a scenario, in their order.
type Calls = Rc<RefCell<Vec<Value>>>;

struct Scenario {
    script: Value,
    root: String,
    calls: Calls,
    cards: RefCell<Vec<(String, Value)>>,
    runtime: RefCell<Option<ServiceRuntime>>,
    sent: Cell<usize>,
    sends: Cell<i64>,
    turns: Cell<usize>,
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn typed<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap()
}

/// `card` as the App gets it.
fn card_json(card: &Card) -> Value {
    let mut body = card.body.clone();
    if let Some(run) = &card.run {
        let outcome = run.run_outcome.as_ref().map(|outcome| obj! { "reason": outcome.reason, "limitMinutes" ?: outcome.limit_minutes });
        let bundle = obj! {
            "summary": run.summary, "background" ?: run.background.then_some(true), "goalTurnEnded" ?: run.goal_turn_ended.then_some(true),
            "runOutcome" ?: outcome, "entries": run.entries.iter().map(|entry| json!(**entry)).collect::<Vec<_>>()
        };
        body.as_object_mut().unwrap().insert("appRun".to_owned(), bundle);
    }
    body
}

/// What the original's bridge received, without functions.
fn turn_json(input: &TurnInput) -> Value {
    let environment: Vec<_> = input.extra_env.iter().flatten().map(|(name, _)| name.clone()).collect();
    obj! {
        "chatId": input.chat_id, "userId": input.user_id, "chatType": input.chat_type, "messageThreadId" ?: &input.message_thread_id,
        "conversationKey" ?: &input.conversation_key, "locale" ?: &input.locale, "text": input.text, "authoredText" ?: &input.authored_text,
        "historyInputMessageId" ?: &input.history_input_message_id, "taskInputMessageId" ?: &input.task_input_message_id,
        "replyContext" ?: input.reply_context.as_ref().map(|ReplyContext { message_id, text }| obj! { "messageId": message_id, "text": text }),
        "files": input.files, "requestOutputDir" ?: &input.request_output_dir, "workspaceOverride" ?: &input.workspace_override,
        "extraWorkspaces" ?: (!input.extra_workspaces.is_empty()).then(|| input.extra_workspaces.clone()),
        "turnInstructions" ?: &input.turn_instructions, "awaitBackgroundAnswer" ?: input.await_background_answer.then_some(true),
        "reviewAdmission" ?: input.native_review_admission.then_some("native"), "suppressAppDelivery" ?: input.suppress_app_delivery.then_some(true),
        "appDeliveryReplyTo" ?: &input.app_delivery_reply_to, "appDeliveryCache" ?: input.app_delivery_cache.as_ref().map(|_| json!({})),
        "abortSignal" ?: input.abort_signal.as_ref().map(|_| json!({})), "extraEnv": environment,
        "engineOverride" ?: input.engine_override.as_ref().map(|chosen| json!(chosen)), "disableRuntimeTimeout": input.disable_runtime_timeout,
        "turnPoolWaitNotifyAfterMs" ?: input.turn_pool_wait_notify_after_ms, "turnLockWaitNotifyAfterMs" ?: input.turn_lock_wait_notify_after_ms,
        "allowPreEngineDefer" ?: input.allow_pre_engine_defer.then_some(true),
    }
}

fn failure(error: &Value) -> JsError {
    let message = error.str_prop("message").unwrap();
    let placeholder = Incomplete { reason: IncompleteReason::Placeholder, invalid_argument: false, native_rewind: false };
    let failed = match error.str_prop("kind") {
        Some("cancelled") => turn_cancelled(message),
        Some("unconfirmed") => cancellation_unconfirmed(None, None),
        Some("incomplete") => incomplete(message, placeholder),
        Some("not_admitted") => native_input_unsent("not_admitted"),
        Some("withdrawn") => native_input_unsent("withdrawn"),
        _ => JsError::new(message),
    };
    with_failed_turn_usage(failed, error.prop("usage").map(typed).as_ref())
}

impl Scenario {
    fn note(&self, call: Value) {
        self.calls.borrow_mut().push(call);
    }
    fn refuses(&self, kind: &str) -> bool {
        if strings(self.script.prop("refuse")).iter().any(|refused| refused == kind) {
            return true;
        }
        self.sends.set(self.sends.get() + 1);
        self.script.prop("refuseSends").and_then(Value::as_array).is_some_and(|sends| sends.iter().any(|send| send.as_i64() == Some(self.sends.get())))
    }
    async fn step(&self, input: &TurnInput, step: &Value) {
        if let Some(event) = step.prop("event") {
            let mut event = event.clone();
            // An engine that leaves it out continues the text; here its adapter says so.
            if event.str_prop("type") == Some("thinking") {
                event.as_object_mut().unwrap().entry("delta").or_insert(true.into());
            }
            report(input, event).await;
        } else if let Some(text) = step.str_prop("stream") {
            stream(input, text).await;
        } else if let Some([name, content]) = step.prop("write").and_then(Value::as_array).map(Vec::as_slice) {
            write(&self.root, name.as_str().unwrap(), content.as_str().unwrap());
        } else if let [path, message_id] = strings(step.prop("delivered")).as_slice() {
            let sha256 = sha256_hex(std::fs::read(path).unwrap());
            input.on_app_delivery.as_ref().unwrap()(AppDeliveryReceipt { path: path.clone(), message_id: message_id.clone(), sha256 });
        } else {
            let run = self.runtime.borrow().as_ref().unwrap().active_runs.get(input.conversation_key.as_deref().unwrap()).unwrap();
            run.abort_controller.abort_with(JsError::new("stopped by user"));
        }
    }
}

fn write(root: &str, name: &str, content: &str) {
    let path = std::path::Path::new(root).join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[async_trait(?Send)]
impl CoreChannel for Scenario {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<MessageId> {
        let (kind, what) = match &input {
            SendInput::Text(text) => ("text", obj! { "text": text }),
            SendInput::Markdown(text) => ("markdown", obj! { "markdown": text }),
            SendInput::Card(_) => ("card", json!("card")),
            SendInput::Post(post) => ("post", obj! { "post": post }),
            SendInput::Widget(widget) => ("widget", obj! { "widget": widget }),
            SendInput::Media { kind, source, file_name, caption } => {
                let content = String::from_utf8_lossy(source);
                ("media", obj! { "media": kind.as_str(), "name": file_name, "content": content, "caption" ?: caption })
            }
        };
        let failed = self.refuses(kind);
        let id = (!failed).then(|| {
            self.sent.set(self.sent.get() + 1);
            format!("m{}", self.sent.get())
        });
        self.note(obj! { "send": to, "input": what, "options": obj! { "replyTo": options.reply_to, "replyInThread": options.reply_in_thread }, "id": id });
        let Some(id) = id else { bail!("fixture send failure") };
        if let SendInput::Card(card) = &input {
            self.cards.borrow_mut().push((id.clone(), card_json(card)));
        }
        Ok(id)
    }
    async fn update_card(&self, message_id: &str, card: Card, _run_plan_refresh: bool) -> Res {
        if self.script.prop("failUpdates").is_some() {
            bail!("fixture update failure");
        }
        let mut cards = self.cards.borrow_mut();
        cards.iter_mut().find(|(id, _)| id == message_id).unwrap().1 = card_json(&card);
        Ok(())
    }
    async fn recall_message(&self, message_id: &str) -> Res {
        self.note(obj! { "recall": message_id });
        Ok(())
    }
    fn record_turn_outcome(&self, outcome: Value) {
        self.note(obj! { "outcome": outcome });
    }
    async fn group_workspaces(&self, _conversation_id: &str) -> Res<Vec<String>> {
        Ok(strings(self.script.prop("groupWorkspaces")))
    }
    async fn add_reaction(&self, _message_id: &str, _emoji_type: &str) -> Res<String> {
        bail!("the App has no reactions")
    }
    async fn remove_reaction(&self, _message_id: &str, _reaction_id: &str) -> Res {
        Ok(())
    }
    async fn remove_reaction_by_emoji(&self, _message_id: &str, _emoji_type: &str) -> Res<bool> {
        Ok(false)
    }
    async fn download_resource(&self, file_key: &str) -> Res<Bytes> {
        match self.script.str_prop("downloadFails") {
            Some(message) => bail!("{message}"),
            None => Ok(Bytes::from(format!("content of {file_key}"))),
        }
    }
    async fn get_chat_mode(&self, _chat_id: &str) -> Res<ChatMode> {
        Ok(ChatMode::Group)
    }
}

#[async_trait(?Send)]
impl CoreBridge for Scenario {
    async fn check_access(&self, input: AccessInput) -> Res<AccessDecision> {
        self.note(obj! { "checkAccess": obj! {
            "chatId": input.chat_id, "conversationChatId" ?: input.conversation_chat_id, "userId": input.user_id, "chatType": input.chat_type,
            "messageThreadId" ?: input.message_thread_id, "conversationKey" ?: input.conversation_key, "locale" ?: input.locale
        } });
        Ok(match self.script.prop("denied") {
            Some(denied) => AccessDecision::Reply { text: denied.str_prop("text").map(str::to_owned), single_chat_locked: false },
            None => AccessDecision::Allow,
        })
    }
    async fn handle_authorized_message(&self, input: TurnInput) -> Res<TurnResponse> {
        self.note(obj! { "turn": turn_json(&input), "instructions": input.instructions.is_some() });
        let turns = self.script.prop("turns").and_then(Value::as_array).unwrap();
        let turn = &turns[self.turns.replace(self.turns.get() + 1).min(turns.len() - 1)];
        for step in turn.prop("steps").and_then(Value::as_array).into_iter().flatten() {
            self.step(&input, step).await;
        }
        if let Some(error) = turn.prop("error") {
            return Err(failure(error));
        }
        let usage = turn.prop("usage").map(typed);
        Ok(AdapterResponse { text: turn.str_prop("text").unwrap_or_default().to_owned(), usage, ..AdapterResponse::default() }.into())
    }
    async fn get_thread_goal(&self, _scope: GoalScope) -> Res<ThreadGoalResponse> {
        bail!("unsupported goal API")
    }
    async fn update_thread_goal(&self, _input: BridgeUpdateGoal) -> Res<ThreadGoalResponse> {
        bail!("unsupported goal API")
    }
    async fn clear_thread_goal(&self, _scope: GoalScope, _automatic: bool) -> Res<bool> {
        self.note(obj! { "clearGoal": true });
        Ok(true)
    }
}

fn incoming(message: &Value) -> NormalizedBridgeMessage {
    let text = message.str_prop("text").unwrap();
    let mut incoming = if message.prop("group").is_some() { group_message("om_1", text) } else { message_of(text) };
    incoming.thread_id = message.str_prop("thread").map(str::to_owned);
    for resource in message.prop("resources").and_then(Value::as_array).into_iter().flatten() {
        let part = |index: usize| resource.get(index).and_then(Value::as_str).map(str::to_owned);
        incoming.resources.push(ResourceDescriptor {
            kind: part(0).unwrap(),
            file_key: part(1),
            file_name: part(2),
            recording: resource.get(3).and_then(Value::as_bool),
            ..ResourceDescriptor::default()
        });
    }
    let mut normalized = normalize_core_message(incoming, false).unwrap();
    for (name, value) in message.prop("extra").and_then(Value::as_object).into_iter().flatten() {
        let (value, text) = (value.clone(), value.as_str().map(str::to_owned));
        match name.as_str() {
            "goalObjective" => normalized.goal_objective = text,
            "workspaceOverride" => normalized.workspace_override = text,
            "groupSchedule" => normalized.group_schedule = Some(value),
            "groupDiscussion" => normalized.group_discussion = Some(value),
            "botSource" => normalized.bot_source = Some(value),
            "engineOverride" => normalized.engine_override = Some(typed(&value)),
            "replyContext" => {
                normalized.reply_context =
                    Some(QuotedMessage { message_id: value.str_prop("messageId").unwrap().to_owned(), text: value.str_prop("text").unwrap().to_owned() })
            }
            other => panic!("unknown field {other}"),
        }
    }
    normalized
}

fn message_of(text: &str) -> IncomingMessage {
    message("om_1", text)
}

/// Runs the scenario and returns what the recorder of the original returns.
async fn play(script: &Value) -> Value {
    let base = TempDir::new();
    let dir = base.within(ROOT_CHARS);
    let root = dir.folder();
    let script = json::parse(&script.to_string().replace("$ROOT", &root)).unwrap();
    std::fs::create_dir_all(dir.path("workspace")).unwrap();
    dir.write("config.json", script.prop("config").cloned().unwrap_or_else(|| json!({ "engine": "codex" })).to_string());
    for (name, content) in script.prop("files").and_then(Value::as_object).into_iter().flatten() {
        dir.write(name, content.as_str().unwrap());
    }
    if let Some(spent) = script.f64_prop("spent") {
        UsageStore::new(&root).record(TurnUsage { input_tokens: 1.0, output_tokens: 1.0, cost_usd: Some(spent), ..TurnUsage::default() }).await.unwrap();
    }
    let transcript = script.str_prop("transcript").map(str::to_owned);
    let runtime = ServiceRuntime::new(
        transcript.map(|transcript| -> tb_core_api::TranscribeMedia { Rc::new(move |_, _| Box::pin(std::future::ready(Ok(transcript.clone())))) }),
    );
    let message = incoming(script.prop("message").unwrap());
    let scenario = Rc::new(Scenario {
        script,
        root: root.clone(),
        calls: Rc::default(),
        cards: RefCell::default(),
        runtime: RefCell::new(Some(runtime.clone())),
        sent: Cell::new(0),
        sends: Cell::new(0),
        turns: Cell::new(0),
    });
    let input = TurnContext {
        channel: scenario.clone(),
        bridge: scenario.clone(),
        runtime: runtime.clone(),
        state_dir: root.clone(),
        instance_name: None,
        require_mention_in_group: None,
        workspace_override: None,
    };
    let result = match super::super::run_normalized_core_message(&input, &message).await {
        Ok(returned) => obj! { "returned": returned },
        Err(error) => obj! { "thrown": error.message() },
    };
    tokio::time::sleep(Duration::from_secs(5)).await;
    scenario.runtime.take();
    let log = std::fs::read_to_string(resolve_timeline_log_path(&root)).unwrap_or_default();
    let mut timeline: Vec<Value> = log.lines().map(|line| json::parse(line).unwrap()).collect();
    for event in &mut timeline {
        event.as_object_mut().unwrap().shift_remove("timestamp");
    }
    let left: Vec<Value> = read_delivery_obligations(&root)
        .await
        .iter()
        .map(|row| obj! { "state": row.state(), "content": row.content(), "replyTo" ?: row.reply_to(), "replyInThread": row.reply_in_thread() == Some(true) })
        .collect();
    let usage = UsageStore::new(&root).load().await.unwrap().totals;
    let cards: tb_js::Map<String, Value> = scenario.cards.take().into_iter().collect();
    let record = obj! {
        "result": result, "calls": scenario.calls.take(), "cards": cards, "timeline": timeline, "left": left,
        "usage": obj! {
            "totalInputTokens": usage.total_input_tokens, "totalOutputTokens": usage.total_output_tokens, "totalCachedTokens": usage.total_cached_tokens,
            "totalCostUsd": usage.total_cost_usd, "requestCount": usage.request_count
        },
        "active": runtime.active_runs.len(),
    };
    // A summary may end in the middle of the path.
    let ends = (8..root.len()).rev().map(|end| format!("{}\"", &root[..end]));
    let text = ends.fold(record.to_string().replace(&root, "$ROOT"), |text, end| text.replace(&end, "$ROOT\""));
    let text = re!(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", "g").replace_all(&text, "<uuid>");
    let text = re!(r"\b20\d\d-\d\d-\d\dT[\d:.]+Z", "g").replace_all(&text, "<iso>");
    json::parse(&re!(r"\b1[7-9]\d{11}\b", "g").replace_all(&text, "0")).unwrap()
}

/// The first differences, with their place.
fn compare(place: &str, expected: &Value, actual: &Value, found: &mut Vec<String>) {
    match (expected, actual) {
        (Value::Object(expected), Value::Object(actual)) => {
            for (key, expected) in expected {
                compare(&format!("{place}.{key}"), expected, actual.get(key).unwrap_or(&Value::Null), found);
            }
            for (key, actual) in actual.iter().filter(|(key, _)| !expected.contains_key(*key)) {
                found.push(format!("{place}.{key}: only here, {actual}"));
            }
        }
        (Value::Array(expected), Value::Array(actual)) => {
            for (index, expected) in expected.iter().enumerate() {
                compare(&format!("{place}[{index}]"), expected, actual.get(index).unwrap_or(&Value::Null), found);
            }
            for (index, actual) in actual.iter().enumerate().skip(expected.len()) {
                found.push(format!("{place}[{index}]: only here, {actual}"));
            }
        }
        (Value::Number(expected), Value::Number(actual)) if (expected.as_f64().unwrap() - actual.as_f64().unwrap()).abs() < 1e-9 => {}
        _ if expected == actual => {}
        _ => found.push(format!("{place}: expected {expected}, got {actual}")),
    }
}

#[test]
fn whole_turns_run_as_in_the_original() {
    let scenarios: Vec<Value> = serde_json::from_str(include_str!("../../../../../vectors/core-turn.json")).unwrap();
    let next = AtomicUsize::new(0);
    let differing: Vec<String> = std::thread::scope(|scope| {
        let work = || {
            let mut differing = Vec::new();
            while let Some(scenario) = scenarios.get(next.fetch_add(1, Ordering::Relaxed)) {
                let mut found = Vec::new();
                local(async {
                    let actual = play(scenario).await;
                    compare("", scenario.prop("expected").unwrap(), &actual, &mut found);
                });
                if !found.is_empty() {
                    let shown: Vec<_> = found.iter().take(4).map(|difference| difference.chars().take(400).collect::<String>()).collect();
                    differing.push(format!("{} ({})\n  {}", scenario.str_prop("name").unwrap(), found.len(), shown.join("\n  ")));
                }
            }
            differing
        };
        let threads: Vec<_> = (0..4).map(|_| scope.spawn(work)).collect();
        threads.into_iter().flat_map(|thread| thread.join().unwrap()).collect()
    });
    assert!(differing.is_empty(), "{} of {} scenarios differ:\n{}", differing.len(), scenarios.len(), differing.join("\n"));
}
