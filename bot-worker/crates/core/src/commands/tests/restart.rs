//! `/restart` with a scripted Bridge: replays the `restart` part of
//! `bot-worker/vectors/commands-process.json`.
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use async_trait::async_trait;
use bytes::Bytes;
use tb_core_api::{
    ActiveRun, Card, CoreBridge, CoreChannel, MessageId, RestartInput, RestartResult, SendInput, SendOptions, ServiceRuntime, TurnInput, TurnResponse,
};
use tb_delivery::approval_hook::set_request_core_approval;
use tb_engine_api::{ApprovalDecision, EngineTask, Locale, StopBackground, StopBackgroundResult};
use tb_js::json::ValueExt;
use tb_js::{JsError, Map, Res, Value, json, obj};
use tb_locale::normalize_locale;
use tb_media::message_normalizer::ChatMode;

use super::scripted::{message, sent};
use super::{TempDir, local, same, text};
use crate::restart_command::handle_core_restart;

struct Stage {
    scenario: Value,
    key: String,
    log: RefCell<Vec<Value>>,
    runtime: ServiceRuntime,
    turn: Rc<ActiveRun>,
}

impl Stage {
    fn note(&self, name: &str, rest: impl IntoIterator<Item = Value>) {
        self.log.borrow_mut().push(std::iter::once(name.into()).chain(rest).collect());
    }

    fn paused(&self) -> bool {
        self.runtime.chat_queue.paused_until(&self.key).is_some()
    }

    fn turn_stopped(&self) -> bool {
        self.turn.abort_controller.signal().is_aborted()
    }
}

fn thrown(value: &Value) -> Res {
    value.str_prop("throw").map_or(Ok(()), |message| Err(JsError::new(message)))
}

#[async_trait(?Send)]
impl CoreBridge for Stage {
    async fn handle_authorized_message(&self, _input: TurnInput) -> Res<TurnResponse> {
        unreachable!()
    }
    fn supports_conversation_restart(&self) -> bool {
        self.scenario["supported"].truthy()
    }
    async fn stop_background_work(&self, chat_id: i64, conversation_key: &str, options: StopBackground) -> Res<StopBackgroundResult> {
        self.note(
            "stop work",
            [obj! {
                "chatId": chat_id, "conversationKey": conversation_key, "scope" ?: options.scope, "locale" ?: options.locale.map(|locale| locale.as_str()),
            }],
        );
        let stopped = &self.scenario["stopped"];
        thrown(stopped)?;
        Ok(StopBackgroundResult { stopped: stopped["stopped"].truthy(), summary: stopped.str_prop("summary").map(str::to_owned) })
    }
    async fn restart_conversation_session(&self, input: RestartInput) -> Res<RestartResult> {
        let asked = json!({
            "chatId": input.scope.chat_id, "conversationKey": input.scope.conversation_key, "signal": "<signal>", "isCurrentBinding": "<function>",
            "confirm": "<function>", "onStopping": "<function>",
        });
        self.note("restart", [asked, self.paused().into()]);
        for step in self.scenario["steps"].as_array().unwrap() {
            if step["bound"].truthy() {
                let bound = (input.is_current_binding)().await?;
                self.note("bound", [bound.into()]);
            } else if let Some(count) = step["ask"].as_u64() {
                let tasks: Vec<EngineTask> = serde_json::from_value(self.scenario["tasks"].clone()).unwrap();
                let answer = (input.confirm)(tasks.into_iter().take(count as usize).collect()).await?;
                self.note("answer", [answer.into()]);
            } else if step["stop"].truthy() {
                let stopping = (input.on_stopping)();
                // The work is told to stop before anything waits.
                self.note("stopping", [self.turn_stopped().into()]);
                stopping.await?;
                self.note("stopped", []);
            } else {
                self.runtime.chat_queue.abort_pauses(|chat| chat == self.key);
                self.note("cancelled", [input.signal.is_aborted().into()]);
            }
        }
        thrown(&self.scenario["result"])?;
        let results = [
            RestartResult::Closed,
            RestartResult::NotRunning,
            RestartResult::ExitUnconfirmed,
            RestartResult::Busy,
            RestartResult::Unsupported,
            RestartResult::NoSession,
            RestartResult::BindingChanged,
            RestartResult::SharedSession,
            RestartResult::Cancelled,
            RestartResult::Failed,
        ];
        Ok(results.into_iter().find(|result| result.as_str() == text(&self.scenario["result"])).unwrap())
    }
}

#[async_trait(?Send)]
impl CoreChannel for Stage {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<MessageId> {
        self.note("send", [to.into(), sent(input), json!(options.reply_to), options.reply_in_thread.into(), self.paused().into()]);
        Ok("sent".to_owned())
    }
    fn release_message_admission(&self) {
        self.note("release", []);
    }
    async fn can_steer_conversation(&self, _chat_id: &str) -> Res<bool> {
        Ok(self.scenario["bound"].as_bool() != Some(false))
    }
    async fn update_card(&self, _message_id: &str, _card: Card, _run_plan_refresh: bool) -> Res {
        unreachable!()
    }
    async fn recall_message(&self, _message_id: &str) -> Res {
        unreachable!()
    }
    async fn group_workspaces(&self, _conversation_id: &str) -> Res<Vec<String>> {
        unreachable!()
    }
    async fn add_reaction(&self, _message_id: &str, _emoji_type: &str) -> Res<String> {
        unreachable!()
    }
    async fn remove_reaction(&self, _message_id: &str, _reaction_id: &str) -> Res {
        unreachable!()
    }
    async fn remove_reaction_by_emoji(&self, _message_id: &str, _emoji_type: &str) -> Res<bool> {
        unreachable!()
    }
    async fn download_resource(&self, _file_key: &str) -> Res<Bytes> {
        unreachable!()
    }
    async fn get_chat_mode(&self, _chat_id: &str) -> Res<ChatMode> {
        unreachable!()
    }
}

/// What the user answers: an option of the question, or a decision as it is.
fn decide(decision: &Value, question: &Value) -> Res<ApprovalDecision> {
    thrown(decision)?;
    let allow = |updated_input| ApprovalDecision::Allow { session: false, updated_input, on_answer_progress: None };
    if let Some(option) = decision["option"].as_u64() {
        let label = question["options"][option as usize]["label"].as_str().unwrap_or("odd");
        let answers: Map<String, Value> = [(text(&question["question"]).to_owned(), label.into())].into_iter().collect();
        return Ok(allow(Some(json!({ "answers": answers }))));
    }
    Ok(if decision["behavior"] == "allow" { allow(decision.get("updatedInput").cloned()) } else { ApprovalDecision::Deny })
}

/// The log, the events and whether the queue is still paused.
async fn replay(scenario: &Value) -> Value {
    let state = TempDir::new();
    std::fs::write(state.join("config.json"), json::stringify(&json!({ "engine": scenario["engine"] }))).unwrap();
    let message = message(&scenario["message"], "/restart");
    let stage = Rc::new(Stage {
        scenario: scenario.clone(),
        key: message.conversation_key.clone(),
        log: RefCell::default(),
        runtime: ServiceRuntime::new(None),
        turn: Rc::default(),
    });
    if scenario["running"].truthy() {
        stage.runtime.active_runs.set(stage.key.as_str(), stage.turn.clone());
    }
    let _held = scenario["busy"].truthy().then(|| stage.runtime.chat_queue.pause(&stage.key));
    let asked: Weak<Stage> = Rc::downgrade(&stage);
    set_request_core_approval(Some(Rc::new(move |input| {
        let stage = asked.upgrade().unwrap();
        let request = json!({ "engine": input.request.engine.as_str(), "toolName": input.request.tool_name, "toolInput": input.request.tool_input });
        stage.note(
            "ask",
            [obj! {
                "group": input.group, "request": request, "chatId": input.chat_id, "conversationKey": input.conversation_key,
                "requesterUserId": input.requester_user_id, "replyTo": input.reply_to, "replyInThread": input.reply_in_thread,
                "locale": input.locale.unwrap().as_str(), "abortSignal" ?: input.abort_signal.map(|_| "<signal>"),
            }],
        );
        let decision = decide(&stage.scenario["decision"], &input.request.tool_input["questions"][0]);
        Box::pin(async move { decision })
    })));
    let locale = normalize_locale(scenario["locale"].as_str(), Locale::Zh);
    let (channel, bridge): (tb_core_api::Channel, tb_core_api::Bridge) = (stage.clone(), stage.clone());
    handle_core_restart(&channel, &bridge, &stage.runtime, state.path(), &message, locale).await.unwrap();
    let events = std::fs::read_to_string(state.join("timeline.log.jsonl")).unwrap_or_default();
    let event = |line: &str| {
        let mut event = json::parse(line).unwrap();
        event.as_object_mut().unwrap().remove("timestamp");
        event
    };
    let events: Vec<Value> = events.lines().filter(|line| !line.is_empty()).map(event).collect();
    json!([*stage.log.borrow(), events, stage.paused()])
}

#[test]
fn restarts_go_the_same() {
    let all: Value = json::parse(include_str!("../../../../../vectors/commands-process.json")).unwrap();
    local(async {
        let mut rows = Vec::new();
        for (index, scenario) in all["restart"].as_array().unwrap().iter().enumerate() {
            let wanted = json!([scenario["log"], scenario["events"], scenario["paused"]]);
            rows.push((format!("{index}: {} {}", scenario["steps"], scenario["result"]), replay(scenario).await, wanted));
        }
        same("/restart", rows);
    });
}
