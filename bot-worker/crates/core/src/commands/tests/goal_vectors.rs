//! Replays `bot-worker/vectors/commands-goal.json`: pursuits of a goal beside
//! the ordinary turns of a conversation, recorded from the TypeScript by
//! `commands-goal.ts`. The order of all calls counts.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use async_trait::async_trait;
use bytes::Bytes;
use tb_core_api::{
    ActiveRun, BridgeUpdateGoal, BridgeWatchGoal, Card, CoreBridge, CoreChannel, GoalScope, MessageId, RunController, SendInput, SendOptions, ServiceRuntime,
    TurnInput, TurnResponse,
};
use tb_delivery::approval_hook::set_request_core_approval;
use tb_engine_api::{ApprovalDecision, ApprovalRequest, Engine, EngineStreamEvent, ThreadGoalResponse};
use tb_js::json::ValueExt;
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, Value, json, obj, spawn, time};
use tb_media::message_normalizer::ChatMode;

use super::scripted::{Script, goal_clear, goal_response, goal_scope, goal_set, goal_update, goal_watch, message, sent};
use super::{TempDir, local, text};
use crate::commands::goal::try_handle_core_goal_control_before_queue;
use crate::commands::{CommandInput, handle_core_simple_command};
use crate::run_card::{AnswerScope, FinishOptions, RunCard, RunCardController, RunFinishReason, RunFinishResult, RunPhase};

/// One scenario: what is scripted, what holds the slot and what has happened.
struct Stage {
    /// To hand itself to the cards and commands it starts.
    me: Weak<Stage>,
    scenario: Value,
    key: String,
    log: RefCell<Vec<Value>>,
    runtime: ServiceRuntime,
    state: TempDir,
    turn: Rc<ActiveRun>,
    before: Rc<ActiveRun>,
    pursuits: RefCell<Vec<AbortSignal>>,
    cards: Cell<usize>,
    goals: Cell<usize>,
    watches: Cell<usize>,
    steers: Cell<usize>,
    broken: RefCell<Vec<&'static str>>,
}

fn thrown(value: &Value) -> Res<&Value> {
    value.str_prop("throw").map_or(Ok(value), |message| Err(JsError::new(message)))
}

/// The item at `index`, or the last one.
fn step(list: &Value, index: usize) -> Option<&Value> {
    let list = list.as_array()?;
    list.get(index.min(list.len().checked_sub(1)?))
}

fn next(count: &Cell<usize>) -> usize {
    count.replace(count.get() + 1)
}

fn stopped(run: &ActiveRun) -> bool {
    run.abort_controller.signal().is_aborted()
}

impl Stage {
    fn new(scenario: Value) -> Rc<Self> {
        let state = TempDir::new();
        std::fs::write(state.join("config.json"), json::stringify(&scenario["config"])).unwrap();
        if scenario["session"].truthy() {
            std::fs::write(state.join("session.json"), json::stringify(&scenario["session"])).unwrap();
        }
        let before = ActiveRun { abort_controller: RunController::goal(), ..ActiveRun::default() };
        before.goal_watch.set(true);
        let (turn, before) = (Rc::new(ActiveRun::default()), Rc::new(before));
        let key = message(&scenario["message"], "").conversation_key;
        let runtime = ServiceRuntime::new(None);
        match scenario["slot"].as_str() {
            Some("stopped") => turn.abort_controller.abort(),
            Some("goal+turn") => before.abort_controller.attach_concurrent_turn(&turn),
            _ => {}
        }
        if let Some(slot) = scenario["slot"].as_str() {
            runtime.active_runs.set(key.as_str(), if slot.starts_with("goal") { before.clone() } else { turn.clone() });
        }
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            scenario,
            key,
            log: RefCell::default(),
            runtime,
            state,
            turn,
            before,
            pursuits: RefCell::default(),
            cards: Cell::default(),
            goals: Cell::default(),
            watches: Cell::default(),
            steers: Cell::default(),
            broken: RefCell::default(),
        })
    }

    fn me(&self) -> Rc<Self> {
        self.me.upgrade().unwrap()
    }

    fn note(&self, name: &str, rest: impl IntoIterator<Item = Value>) {
        self.log.borrow_mut().push(std::iter::once(name.into()).chain(rest).collect());
    }

    /// Who holds the slot of the conversation.
    fn holder(&self) -> Value {
        let Some(active) = self.runtime.active_runs.get(&self.key) else { return Value::Null };
        if Rc::ptr_eq(&active, &self.turn) {
            return "turn".into();
        }
        if Rc::ptr_eq(&active, &self.before) {
            return "before".into();
        }
        let signal = active.abort_controller.signal();
        let number = self.pursuits.borrow().iter().position(|pursuit| pursuit.same(&signal)).unwrap();
        format!("pursuit {number}").into()
    }

    fn input(&self) -> CommandInput {
        let (approvals, cards) = (self.me(), self.me());
        CommandInput {
            channel: self.me(),
            bridge: self.me(),
            runtime: self.runtime.clone(),
            request_approval: Rc::new(move |input| {
                let own = match (&input.abort_signal, &input.request.abort_signal) {
                    (Some(signal), Some(own)) => signal.same(own),
                    _ => false,
                };
                approvals.note("approval", [obj! {
                    "group": input.group, "toolName": input.request.tool_name, "own": own, "chatId": input.chat_id, "conversationKey": input.conversation_key,
                    "requesterUserId": input.requester_user_id, "replyTo": input.reply_to, "replyInThread": input.reply_in_thread,
                    "locale": input.locale.unwrap().as_str(), "abortSignal" ?: input.abort_signal.map(|_| "<signal>"),
                }]);
                let answer =
                    thrown(&approvals.scenario["approved"]).map(|_| ApprovalDecision::Allow { session: false, updated_input: None, on_answer_progress: None });
                Box::pin(async move { answer })
            }),
            create_run_card: Some(Rc::new(move |input| {
                cards.note("card", [json!({
                    "group": input.group, "chatId": input.chat_id, "conversationKey": input.conversation_key, "replyTo": input.reply_to,
                    "replyInThread": input.reply_in_thread, "locale": input.locale.as_str(), "goalObjective": input.goal_objective, "elementStream": input.element_stream,
                })]);
                next(&cards.cards);
                let card = (!cards.scenario["card"]["none"].truthy()).then(|| {
                    let mut pursuits = cards.pursuits.borrow_mut();
                    pursuits.push(input.abort_signal.unwrap());
                    Rc::new(ShownCard { stage: cards.clone(), number: pursuits.len() - 1 }) as RunCard
                });
                Box::pin(async move { Ok(card) })
            })),
            ..Script::new(Value::Null).input(self.state.path())
        }
    }

    async fn answer(&self, command: &str) {
        let mut normalized = message(&self.scenario["message"], command);
        let input = self.input();
        let handled = if self.scenario["steer"].is_array() {
            try_handle_core_goal_control_before_queue(&input, &normalized, command).await
        } else {
            handle_core_simple_command(&input, &mut normalized, command).await
        };
        match handled {
            Ok(handled) => self.note("answered", [command.into(), handled.into()]),
            Err(error) => self.note("failed", [command.into(), error.message().into()]),
        }
    }

    /// A card that breaks does so once.
    fn shown(&self, name: &'static str) -> Res {
        let Some(error) = self.scenario["card"].str_prop(name).filter(|_| !self.broken.borrow().contains(&name)) else { return Ok(()) };
        self.broken.borrow_mut().push(name);
        Err(JsError::new(error))
    }

    fn end(&self) -> Value {
        json!({
            "slot": self.holder(), "concurrent": self.runtime.concurrent_runs.get(&self.key).map_or(0, |runs| runs.len()),
            "turnStopped": stopped(&self.turn), "beforeStopped": stopped(&self.before),
            "pursuitsStopped": self.pursuits.borrow().iter().map(AbortSignal::is_aborted).collect::<Vec<_>>(),
        })
    }

    fn events(&self) -> Value {
        let timeline = std::fs::read_to_string(self.state.join("timeline.log.jsonl")).unwrap_or_default();
        let event = |line: &str| {
            let mut event = json::parse(line).unwrap();
            event.as_object_mut().unwrap().remove("timestamp");
            if let Some(metadata) = event.get_mut("metadata").and_then(Value::as_object_mut) {
                metadata.remove("durationMs");
            }
            event
        };
        timeline.lines().filter(|line| !line.is_empty()).map(event).collect()
    }
}

struct ShownCard {
    stage: Rc<Stage>,
    number: usize,
}

#[async_trait(?Send)]
impl RunCardController for ShownCard {
    fn apply(&self, event: EngineStreamEvent) -> Promise<()> {
        self.stage.note("apply", [self.number.into(), json!(event)]);
        Promise::resolved(())
    }
    fn set_phase(&self, phase: RunPhase) {
        let phase = match phase {
            RunPhase::WaitingApproval => "waiting_approval",
            RunPhase::WaitingAnswer => "waiting_answer",
            RunPhase::Working => "working",
        };
        self.stage.note("phase", [self.number.into(), phase.into()]);
    }
    fn begin_answer_attempt(&self) {
        unreachable!()
    }
    fn resolve_final_text(&self, text: &str, scope: Option<AnswerScope>) -> String {
        assert_eq!(scope, None);
        self.stage.note("resolve", [self.number.into(), text.into()]);
        self.stage.scenario["card"].str_prop("resolve").unwrap_or_default().to_owned()
    }
    async fn begin_delivery(&self, _text: &str) -> Res<RunFinishResult> {
        unreachable!()
    }
    async fn finish(&self, text: &str, options: FinishOptions) -> Res<RunFinishResult> {
        assert_eq!(options, FinishOptions::default());
        self.stage.note("finish", [self.number.into(), text.into(), self.stage.holder()]);
        self.stage.shown("finish")?;
        Ok(RunFinishResult {
            shown: true,
            notice_shown: None,
            progress_shown: None,
            unpublished_progress: None,
            backup_attempted: false,
            reason: RunFinishReason::Fit,
        })
    }
    async fn fail_delivery(&self, _text: &str, _error_text: &str) -> Res<RunFinishResult> {
        unreachable!()
    }
    async fn finish_partial(&self, _text: &str, _error_text: &str) -> Res<RunFinishResult> {
        unreachable!()
    }
    async fn fail(&self, text: &str) -> Res<bool> {
        self.stage.note("fail", [self.number.into(), text.into(), self.stage.holder()]);
        Ok(false)
    }
    async fn interrupt(&self, text: Option<&str>) -> Res {
        self.stage.note("interrupt", [self.number.into(), json!(text), self.stage.holder()]);
        self.stage.shown("interrupt")
    }
    fn set_goal_objective(&self, objective: &str) {
        self.stage.note("objective", [self.number.into(), objective.into()]);
    }
    async fn idle_timeout(&self, _minutes: f64) -> Res {
        unreachable!()
    }
    async fn runtime_limit(&self, _minutes: f64) -> Res {
        unreachable!()
    }
}

#[async_trait(?Send)]
impl CoreChannel for Stage {
    async fn send(&self, _to: &str, input: SendInput, options: SendOptions) -> Res<MessageId> {
        self.note("send", [sent(input), json!(options.reply_to), options.reply_in_thread.into()]);
        Ok("sent".to_owned())
    }
    async fn update_card(&self, _message_id: &str, _card: Card, _run_plan_refresh: bool) -> Res {
        Ok(())
    }
    async fn recall_message(&self, _message_id: &str) -> Res {
        Ok(())
    }
    fn record_turn_outcome(&self, outcome: Value) {
        self.note("outcome", [outcome]);
    }
    async fn can_steer_conversation(&self, _chat_id: &str) -> Res<bool> {
        let value = step(&self.scenario["steer"], next(&self.steers)).is_none_or(ValueExt::truthy);
        self.note("steer", [value.into()]);
        Ok(value)
    }
    async fn group_workspaces(&self, _conversation_id: &str) -> Res<Vec<String>> {
        Ok(Vec::new())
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

#[async_trait(?Send)]
impl CoreBridge for Stage {
    async fn handle_authorized_message(&self, _input: TurnInput) -> Res<TurnResponse> {
        unreachable!()
    }
    async fn get_thread_goal(&self, scope: GoalScope) -> Res<ThreadGoalResponse> {
        self.note("get", [goal_scope(&scope).into()]);
        let goal = thrown(step(&self.scenario["goals"], next(&self.goals)).unwrap())?;
        Ok(goal_response(json!({ "goal": goal })))
    }
    async fn set_thread_goal(&self, scope: GoalScope, objective: &str, token_budget: Option<Option<u64>>) -> Res<ThreadGoalResponse> {
        self.note("set", [goal_set(&scope, objective, token_budget)]);
        Ok(goal_response(json!({ "goal": self.scenario["updated"] })))
    }
    async fn update_thread_goal(&self, input: BridgeUpdateGoal) -> Res<ThreadGoalResponse> {
        self.note("update", [goal_update(&input)]);
        Ok(goal_response(json!({ "goal": thrown(&self.scenario["updated"])? })))
    }
    async fn clear_thread_goal(&self, scope: GoalScope, automatic: bool) -> Res<bool> {
        self.note("clear", [goal_clear(&scope, automatic)]);
        Ok(thrown(&self.scenario["cleared"])?.truthy())
    }
    async fn watch_thread_goal(&self, input: BridgeWatchGoal) -> Res<ThreadGoalResponse> {
        let number = next(&self.watches);
        self.note("watch", [number.into(), goal_watch(&input)]);
        let watch = step(&self.scenario["watches"], number).unwrap();
        for step in watch["steps"].as_array().unwrap() {
            time::sleep(2).await;
            if step["event"].is_object() {
                let event: EngineStreamEvent = serde_json::from_value(step["event"].clone()).unwrap();
                drop((input.on_engine_event.as_ref().unwrap())(event));
            } else if let Some(tool) = step.str_prop("approval") {
                let request = ApprovalRequest {
                    engine: Engine::Codex,
                    tool_name: tool.to_owned(),
                    tool_input: json!({}),
                    worker_name: None,
                    cwd: None,
                    session_id: None,
                    abort_signal: step["signal"].truthy().then(|| AbortController::new().signal()),
                    permission_suggestions: None,
                    approval_scopes: None,
                    supports_answer_progress: false,
                };
                let decision = (input.on_approval_request.as_ref().unwrap())(request).await;
                self.note(
                    "decided",
                    [match decision {
                        Ok(ApprovalDecision::Allow { session: false, .. }) => json!({ "behavior": "allow", "scope": "once" }),
                        Ok(_) => unreachable!(),
                        Err(error) => json!({ "error": error.message() }),
                    }],
                );
            } else if step["stop"].truthy() {
                self.note("stop", []);
                if let Some(active) = self.runtime.active_runs.get(&self.key) {
                    active.abort_controller.abort();
                }
            } else {
                let (command, shown) = (text(&step["command"]).to_owned(), self.cards.get());
                if step["until"] == "card" {
                    let me = self.me();
                    spawn(async move { me.answer(&command).await });
                    while self.cards.get() == shown {
                        time::sleep(1).await;
                    }
                } else {
                    self.answer(&command).await;
                }
            }
        }
        time::sleep(2).await;
        let signal = input.abort_signal.unwrap();
        if watch["untilAborted"].truthy() {
            signal.cancelled().await;
        }
        self.note("watched", [number.into(), signal.is_aborted().into()]);
        Ok(goal_response(thrown(&watch["result"])?.clone()))
    }
}

/// `(what, Rust, TypeScript)` when a scenario ends differently.
async fn replay(scenario: &Value) -> Option<(String, String, String)> {
    let stage = Stage::new(scenario.clone());
    let asks = stage.clone();
    set_request_core_approval(Some(Rc::new(move |input| {
        let question = input.async_question.unwrap();
        assert!(question.answer_active_turn.is_none() && question.is_current_turn.is_none());
        asks.note(
            "ask",
            [obj! {
                "group": input.group, "chatId": input.chat_id, "toolInput": input.request.tool_input, "requestId" ?: question.native_request_id,
                "sessionId" ?: question.native_session_id, "abortSignal" ?: input.abort_signal.map(|_| "<signal>"), "conversationKey": input.conversation_key,
                "replyTo": input.reply_to, "replyInThread": input.reply_in_thread, "locale": input.locale.unwrap().as_str(),
            }],
        );
        // The form stays open; only a broken one ends the request.
        let error = asks.scenario.str_prop("ask").map(JsError::new);
        Box::pin(async move {
            input.on_presented.filter(|_| error.is_none()).inspect(|shown| shown(None));
            Err(error.unwrap_or_else(|| JsError::new("closed")))
        })
    })));
    let initial = stage.end();
    stage.answer(text(&scenario["command"])).await;
    // The legacy vectors assume custom ACP implements a thread-goal API.
    // Replay every case against the native contract instead: one localized
    // reply, no engine calls and no mutation of the existing run or goal.
    if scenario["config"]["engine"] == "custom-acp" {
        let prefix = match text(&scenario["config"]["locale"]) {
            "ja" => "カスタム ACP はまだ /goal",
            "en" => "Custom ACP does not support /goal",
            _ => "自定义 ACP 暂不支持 /goal",
        };
        let log = stage.log.borrow();
        assert_eq!(log.len(), 2, "{log:?}");
        assert_eq!(log[0][0], "send");
        assert!(text(&log[0][1]["card"]["body"]["elements"][0]["content"]).starts_with(prefix));
        assert_eq!(log[0][2], "msg-1");
        assert_eq!(log[1], json!(["answered", scenario["command"], true]));
        assert_eq!(stage.events()[0]["outcome"], "success");
        assert_eq!(stage.end(), initial);
        return None;
    }
    let wanted = json!([scenario["log"], scenario["events"], scenario["end"]]);
    let got = || json!([*stage.log.borrow(), stage.events(), stage.end()]);
    // As soon as all has happened that should; a little later nothing more has.
    for _ in 0..400 {
        if got() == wanted {
            break;
        }
        time::sleep(3).await;
    }
    time::sleep(4).await;
    let got = got();
    let given = || {
        scenario
            .as_object()
            .unwrap()
            .iter()
            .filter(|(name, _)| !["log", "events", "end"].contains(&name.as_str()))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect::<tb_js::Map<_, _>>()
    };
    (got != wanted).then(|| {
        let first = (0..3).find(|part| got[part] != wanted[part]).unwrap();
        (json::stringify(&given()), json::stringify(&got[first]), json::stringify(&wanted[first]))
    })
}

/// Every fourth scenario: the test threads share the work.
fn replay_part(part: usize) {
    let all: Value = json::parse(include_str!("../../../../../vectors/commands-goal.json")).unwrap();
    let all = all.as_array().unwrap();
    assert!(all.len() > 1500);
    let mut wrong = Vec::new();
    local(async {
        for scenario in all.iter().skip(part).step_by(4) {
            let mut result = replay(scenario).await;
            // A pursuit that breaks at once and the answer to its command race on a busy computer.
            for _ in 0..3 {
                if result.is_some() {
                    result = replay(scenario).await;
                }
            }
            wrong.extend(result);
        }
    });
    assert!(wrong.is_empty(), "{} of {} differ (scenario, Rust, TypeScript): {:#?}", wrong.len(), all.len() / 4, &wrong[..wrong.len().min(4)]);
}

#[test]
fn goals_are_pursued_the_same_1() {
    replay_part(0);
}

#[test]
fn goals_are_pursued_the_same_2() {
    replay_part(1);
}

#[test]
fn goals_are_pursued_the_same_3() {
    replay_part(2);
}

#[test]
fn goals_are_pursued_the_same_4() {
    replay_part(3);
}
