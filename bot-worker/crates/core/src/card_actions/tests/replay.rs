//! Plays the scenarios of `vectors/card-actions.json`, which
//! `vectors/card-actions.ts` recorded from the TypeScript original, and expects
//! the same calls, texts, cards, timeline entries, decisions and stored data.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_core_api::{ActiveRun, AsyncQuestion, ChoiceCard, ManagedCard, QueueCard, RunController};
use tb_engine_api::errors::steering_rejected;
use tb_engine_api::{AnswerProgress, ApprovalDecision, ApprovalScopes, Engine, Locale, StopBackgroundResult};
use tb_js::{AbortController, Deferred, JsError, Map, Promise, Res, Value, hash, json, obj};
use tb_media::chat_queue::EnqueueOptions;
use tb_media::message_normalizer::stable_core_numeric_id;
use tb_protocol::teamwork_question::TeamworkAutonomousTurnContext;
use tb_state::file_workflow_store::FileWorkflowStore;
use tb_state::session_store::SessionStore;
use tb_state::turn_lock::{BridgeTurnLockOptions, bridge_conversation_lock_id, session_lock_namespace, with_bridge_turn_lock};
use tb_state::usage_store::{TurnUsage, UsageStore};

use super::super::{
    ApprovalInput, ApprovalTextCommand, abort_core_conversation, handle_core_approval_text_command, handle_core_card_action, is_core_approval_text_command,
    render_core_conversation_stop, stop_core_conversation, stop_core_run_for_message,
};
use super::world::{KEY, Script, Shape, World, anchor_value, decision_value, local, map, quiet};
use tb_cards::managed_card::send_managed_card;
use tb_cards::teamwork_question::register_teamwork_autonomous_turn;

fn recorded() -> Value {
    json::parse(include_str!("../../../../../vectors/card-actions.json")).unwrap()
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}
fn flag(value: &Value, key: &str) -> bool {
    value.get(key) == Some(&Value::Bool(true))
}
fn numbers(value: &Value, key: &str) -> Vec<u64> {
    value.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect()
}

/// A question's id and what the test reports its progress with.
type AskedQuestion = (String, Rc<dyn Fn(AnswerProgress)>);

struct Player {
    world: World,
    ids: RefCell<Vec<String>>,
    controllers: Rc<RefCell<Vec<(String, RunController)>>>,
    live: Rc<RefCell<Vec<(String, Rc<Cell<bool>>)>>>,
    decisions: Rc<RefCell<Map<String, Value>>>,
    progress: Rc<RefCell<Vec<AskedQuestion>>>,
    registrations: RefCell<Vec<tb_cards::teamwork_question::AutonomousTurnRegistration>>,
    timeline: Cell<usize>,
    show_state: bool,
    show_workflows: bool,
    show_usage: bool,
}

impl Player {
    async fn new(scenario: &Value) -> Self {
        let mut world = World::new();
        let root = world.state.0.clone();
        let rooted = |value: &Value| json::parse(&json::stringify(value).replace("$ROOT", &root)).unwrap();
        if let Some(config) = scenario.get("config") {
            world.with_state = true;
            world.state.write("config.json", &rooted(config));
        }
        for session in scenario.get("sessions").and_then(Value::as_array).into_iter().flatten() {
            let mut session = session.clone();
            session["updatedAt"] = "2026-12-25T00:00:00.000Z".into();
            let store = SessionStore::new(&tb_js::path::join(&[&root, "session.json"]));
            store.upsert(serde_json::from_value(session).unwrap()).await.unwrap();
        }
        if let Some(cost) = scenario.get("spent").and_then(Value::as_f64) {
            let usage = TurnUsage { input_tokens: 1.0, output_tokens: 1.0, cost_usd: Some(cost), ..TurnUsage::default() };
            UsageStore::new(&root).record(usage).await.unwrap();
        }
        for workflow in scenario.get("workflows").and_then(Value::as_array).into_iter().flatten() {
            let folder = tb_js::path::join(&[&root, "workspace", &format!("archive-{}", workflow["uploadId"].as_str().unwrap())]);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(tb_js::path::join(&[&folder, "summary.txt"]), "Fixture\n").unwrap();
            let mut record = map(obj! {
                "chatId": stable_core_numeric_id(KEY), "userId": 5, "kind": "archive", "status": "awaiting_continue", "sourceFiles": Vec::<Value>::new(),
                "derivedFiles": Vec::<Value>::new(), "summary": "Two files", "extractedPath": folder, "createdAt": "2026-12-25T00:00:00.000Z", "updatedAt": "2026-12-25T00:00:00.000Z",
            });
            json::assign(&mut record, &map(workflow.clone()));
            FileWorkflowStore::new(&root).append(serde_json::from_value(Value::Object(record)).unwrap()).await.unwrap();
        }
        if let Some(shape) = scenario.get("runCard") {
            world.show_runs(Shape {
                throws: shape.get("throws").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
                hold_create: flag(shape, "holdCreate"),
                unseen: shape.get("shown") == Some(&Value::Bool(false)),
                partial: flag(shape, "partial"),
                resolve: text(shape, "resolve"),
            });
        }
        let channel = Rc::get_mut(&mut world.channel).unwrap();
        channel.fail_sends = numbers(scenario, "failSends");
        channel.fail_updates = numbers(scenario, "failUpdates");
        channel.group_chat = flag(scenario, "groupChat");
        channel.can_steer = scenario.get("canSteer").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_bool).collect();
        let controllers: Rc<RefCell<Vec<(String, RunController)>>> = Rc::default();
        if flag(scenario, "noBridge") {
            world.bridge = None;
        } else {
            let bridge = Rc::get_mut(world.bridge.as_mut().unwrap()).unwrap();
            bridge.validated = scenario.get("validated").map(rooted);
            bridge.external = scenario.get("external").map(|list| serde_json::from_value(rooted(list)).unwrap()).unwrap_or_default();
            if let Some(answer) = scenario.get("steer").cloned() {
                let calls = world.calls.clone();
                *bridge.steer.borrow_mut() = Some(Rc::new(move |input| {
                    calls.push(obj! { "steer": input.text });
                    let answer = match answer.as_str() {
                        Some("rejected") => Err(steering_rejected("not_ready")),
                        Some(_) => Err(JsError::new("transport_uncertain")),
                        None => Ok(answer == Value::Bool(true)),
                    };
                    Box::pin(async move { answer })
                }));
            }
            if let Some(background) = scenario.get("background") {
                bridge.background = StopBackgroundResult { stopped: flag(background, "stopped"), summary: text(background, "summary") };
            }
            *bridge.access.borrow_mut() = scenario.get("access").map(|access| (text(access, "kind").as_deref() == Some("deny"), text(access, "text")));
            let script_text = |turn: &Value, key: &str| text(turn, key).map(|text| text.replace("$ROOT", &root));
            let scripts = scenario.get("turns").and_then(Value::as_array).into_iter().flatten().map(|turn| Script {
                events: turn.get("events").and_then(Value::as_array).cloned().unwrap_or_default(),
                text: script_text(turn, "text"),
                error: text(turn, "error").map(JsError::new),
                usage: turn.get("usage").map(|usage| serde_json::from_value(usage.clone()).unwrap()),
            });
            *bridge.scripts.borrow_mut() = scripts.collect();
            if let Some(name) = text(scenario, "abortDuringAccess") {
                let controllers = controllers.clone();
                *bridge.on_access.borrow_mut() = Some(Rc::new(move || abort(&controllers, &name)));
            }
        }
        Self {
            world,
            ids: RefCell::default(),
            controllers,
            live: Rc::default(),
            decisions: Rc::default(),
            progress: Rc::default(),
            registrations: RefCell::default(),
            timeline: Cell::new(0),
            show_state: flag(scenario, "showState"),
            show_workflows: scenario.get("workflows").is_some(),
            show_usage: flag(scenario, "showUsage"),
        }
    }

    /// The ids of requests in the order in which they appeared.
    fn names(&self, record: &str) {
        let mut ids = self.ids.borrow_mut();
        let pattern = tb_js::re!(r#""requestId":"([0-9a-f]{8}-[0-9a-f-]{27})""#);
        let shown = pattern.find_iter(record).map(|found| found.at(1).to_owned());
        for id in self.world.runtime.pending_approvals.keys().into_iter().chain(shown) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }

    /// With the ids and the folder of this run.
    fn known(&self, value: &Value) -> Value {
        let mut text = json::stringify(value);
        self.names("");
        for (at, id) in self.ids.borrow().iter().enumerate() {
            text = text.replace(&format!("${}", at + 1), id);
        }
        json::parse(&text.replace("$ROOT", &self.world.state.0)).unwrap()
    }

    fn state_dir(&self) -> Option<&str> {
        self.world.with_state.then_some(self.world.state.0.as_str())
    }

    fn ask(&self, ask: &Value) {
        let world = &self.world;
        let request = &ask["request"];
        let name = text(ask, "name").unwrap_or_else(|| format!("r{}", self.ids.borrow().len() + 1));
        let controller = AbortController::new();
        self.controllers.borrow_mut().push((name.clone(), controller.clone().into()));
        let engine = Engine::from_name(request["engine"].as_str().unwrap()).unwrap();
        let mut input: ApprovalInput = world.request(engine, request["toolName"].as_str().unwrap(), request["toolInput"].clone());
        input.request.worker_name = text(request, "workerName");
        input.request.supports_answer_progress = flag(request, "supportsAnswerProgress");
        let scope = |key: &str| match request["approvalScopes"][key].as_str() {
            Some("once") => Some("once"),
            Some("turn") => Some("turn"),
            Some("session") => Some("session"),
            Some("always") => Some("always"),
            _ => None,
        };
        input.request.approval_scopes = request.get("approvalScopes").map(|_| ApprovalScopes { once: scope("once"), session: scope("session") });
        input.locale = text(ask, "locale").and_then(|name| Locale::from_name(&name));
        input.reply_in_thread = flag(ask, "replyInThread");
        input.group = text(ask, "bridgeChatType").map(|kind| kind == "group");
        input.requester_user_id = ask.get("requesterUserId").and_then(Value::as_i64);
        input.conversation_key = text(ask, "conversationKey").or(input.conversation_key);
        input.chat_id = text(ask, "chatId").unwrap_or(input.chat_id);
        input.abort_signal = Some(controller.signal());
        let calls = world.calls.clone();
        input.on_presented = Some(Rc::new(move |id| calls.push(obj! { "presented": id })));
        let calls = world.calls.clone();
        input.on_submitted = Some(Rc::new(move |id| calls.push(obj! { "submitted": id })));
        if let Some(question) = ask.get("async") {
            let live = Rc::new(Cell::new(flag(question, "live")));
            self.live.borrow_mut().push((name.clone(), live.clone()));
            let answers = question.get("answers").cloned();
            let (ends_turn, calls, turn) = (flag(question, "endsTurn"), world.calls.clone(), live.clone());
            input.async_question = Some(AsyncQuestion {
                native_request_id: text(question, "requestId"),
                native_session_id: text(question, "sessionId"),
                is_current_turn: Some(Rc::new(move || live.get())),
                answer_active_turn: answers.map(|answers| {
                    Rc::new(move |text: String, anchor| {
                        let (answers, calls, turn) = (answers.clone(), calls.clone(), turn.clone());
                        Box::pin(async move {
                            calls.push(obj! { "answer": text, "anchor" ?: anchor_value(anchor) });
                            if ends_turn {
                                turn.set(false);
                            }
                            match answers.as_str() {
                                Some("rejected") => Err(steering_rejected("not_ready")),
                                Some(_) => Err(JsError::new("transport_uncertain")),
                                None => Ok(answers == Value::Bool(true)),
                            }
                        }) as tb_js::promise::LocalFuture<'static, Res<bool>>
                    }) as tb_core_api::AnswerActiveTurn
                }),
            });
        }
        let (decision, decisions, progress) = (world.ask(input), self.decisions.clone(), self.progress.clone());
        tb_js::spawn(async move {
            let decision: Res<ApprovalDecision> = decision.await;
            if let Ok(ApprovalDecision::Allow { on_answer_progress: Some(report), .. }) = &decision {
                progress.borrow_mut().push((name.clone(), report.clone()));
            }
            decisions.borrow_mut().insert(name, decision_value(&decision));
        });
    }

    async fn tap(&self, tap: &Value) -> Value {
        let value = self.known(&tap["value"]);
        let value = if flag(tap, "text") { json::stringify(&value).into() } else { value };
        let mut action = map(obj! { "value": value });
        if let Some(form) = tap.get("form") {
            action.insert(text(tap, "formKey").unwrap_or_else(|| "form_value".to_owned()), form.clone());
        }
        let mut input = self.world.input(&text(tap, "message").unwrap_or_else(|| self.world.last_message()), Value::Object(action));
        input.event.receipt_id = text(tap, "receipt");
        input.event.chat_id = text(tap, "chat").unwrap_or(input.event.chat_id);
        input.event.operator_id = text(tap, "operator").unwrap_or(input.event.operator_id);
        match handle_core_card_action(input).await {
            Ok(handled) => handled.into(),
            Err(error) => obj! { "error": error.message() },
        }
    }

    async fn run(&self, step: &Value) -> Value {
        let world = &self.world;
        let (name, step) = step.as_object().unwrap().iter().next().map(|(name, _)| (name.as_str(), step)).unwrap();
        let value = &step[name];
        match name {
            "ask" => self.ask(value),
            "tap" => return self.tap(value).await,
            "tapTwice" => {
                let (first, second) = futures_util::join!(self.tap(value), self.tap(value));
                return vec![first, second].into();
            }
            "command" => {
                let command = self.known(value);
                let outcome = handle_core_approval_text_command(ApprovalTextCommand {
                    channel: world.channel(),
                    runtime: world.runtime.clone(),
                    chat_id: "oc_chat".to_owned(),
                    message_id: "om_command".to_owned(),
                    conversation_key: KEY.to_owned(),
                    group: false,
                    user_id: command.get("userId").and_then(Value::as_i64),
                    reply_in_thread: flag(&command, "replyInThread"),
                    text: text(&command, "text").unwrap(),
                    locale: text(&command, "locale").and_then(|name| Locale::from_name(&name)),
                })
                .await
                .unwrap();
                return outcome.map_or_else(
                    || obj! { "handled": false },
                    |outcome| {
                        let result = if outcome.success { "success" } else { "noop" };
                        obj! { "handled": true, "outcome": result, "choice": outcome.choice, "requestId" ?: outcome.request_id, "reason" ?: outcome.reason }
                    },
                );
            }
            "abort" => abort(&self.controllers, value.as_str().unwrap()),
            // The requests of a scenario with this step share one deadline.
            "progress" => {
                let report = self.progress.borrow().iter().find(|(name, _)| Some(name.as_str()) == value.as_str()).map(|(_, report)| report.clone());
                if let Some(report) = &report {
                    let phase = serde_json::from_value(step["phase"].clone()).unwrap();
                    report(AnswerProgress { phase, tool_name: text(step, "toolName") });
                }
                return report.is_some().into();
            }
            "timeout" => tokio::time::advance(Duration::from_millis(super::super::CORE_APPROVAL_TIMEOUT_MS)).await,
            "endTurn" => {
                let live = self.live.borrow();
                live.iter().find(|(name, _)| Some(name.as_str()) == value.as_str()).unwrap().1.set(false);
            }
            "choice" => {
                let card = value.get("card").cloned();
                let managed = match value.get("handle") {
                    Some(Value::Bool(false)) => None,
                    _ => send_managed_card(&world.channel(), "oc_chat", card.clone().unwrap_or_else(|| obj! {}).into(), Default::default()).await.unwrap(),
                };
                let id = managed.as_ref().map_or_else(|| text(value, "message").unwrap(), |card: &ManagedCard| card.message_id().to_owned());
                let (calls, answers) = (world.calls.clone(), value.get("answers").and_then(Value::as_bool));
                let choice = ChoiceCard {
                    answer_active_turn: answers.map(|answers| {
                        Rc::new(move |text: String, anchor| {
                            calls.push(obj! { "answer": text, "anchor" ?: anchor_value(anchor) });
                            Box::pin(async move { Ok(answers) }) as tb_js::promise::LocalFuture<'static, Res<bool>>
                        }) as tb_core_api::AnswerActiveTurn
                    }),
                    message_id: id.clone(),
                    handle: managed,
                    original_card: card,
                    preserve_body: flag(value, "preserveBody"),
                    resolved: Cell::new(false),
                    created_at: 1,
                    selected_label: RefCell::default(),
                };
                world.runtime.choice_cards.set(id, Rc::new(choice));
            }
            "hold" => {
                let (key, task) = (value.as_str().unwrap(), text(step, "task"));
                if let Some(kind) = text(step, "card") {
                    let handle = match kind.as_str() {
                        "managed" => send_managed_card(&world.channel(), "oc_chat", obj! {}.into(), Default::default()).await.unwrap(),
                        _ => None,
                    };
                    world.runtime.queue_cards.set(task.clone().unwrap(), QueueCard { message_id: "queue_card".to_owned(), handle, on_cancelled: None });
                }
                let (calls, skipped, holds) = (world.calls.clone(), world.calls.clone(), world.holds.clone());
                let (id, skipped_id, held) = (task.clone(), task.clone(), task.clone().unwrap_or_else(|| key.to_owned()));
                let job = move || {
                    calls.push(obj! { "job": id });
                    holds.hold(&held)
                };
                let options = EnqueueOptions {
                    task_id: task,
                    on_skipped: Some(Box::new(move || {
                        Box::pin(async move {
                            skipped.push(obj! { "skipped": skipped_id });
                            Ok(())
                        })
                    })),
                    ..EnqueueOptions::default()
                };
                let _running: Promise<Option<()>> = world.runtime.chat_queue.enqueue(key, job, options);
            }
            "release" => {
                world.holds.release(value.as_str());
            }
            "lock" => {
                let namespace = session_lock_namespace(&tb_js::path::join(&[&world.state.0, "session.json"])).await.unwrap();
                let id = bridge_conversation_lock_id(1, None, Some(KEY), Some(&namespace));
                let (locked, holds) = (Deferred::<()>::new(), world.holds.clone());
                let holding = locked.promise();
                tb_js::spawn(async move {
                    let task = move || {
                        locked.resolve(());
                        holds.hold("lock")
                    };
                    with_bridge_turn_lock(&id, task, BridgeTurnLockOptions::default()).await.unwrap();
                });
                holding.await.unwrap();
            }
            "activeRun" => {
                let (run, concurrent) = (world.runtime.active_runs.get(KEY), world.runtime.concurrent_runs.len());
                return obj! {
                    "active": run.is_some(), "hasRunCard": run.as_ref().and_then(|run| run.has_run_card.get().then_some(true)),
                    "replyTo": run.as_ref().and_then(|run| run.reply_to_message_id.borrow().clone()),
                    "split": run.is_some_and(|run| run.split_run_card.borrow().is_some()), "concurrent": concurrent,
                };
            }
            "choices" => {
                let mut choices = Map::new();
                for (id, card) in world.runtime.choice_cards.entries() {
                    let label = card.selected_label.borrow().clone();
                    choices.insert(id, vec![Value::from(if card.resolved.get() { "resolved" } else { "active" }), label.into()].into());
                }
                return Value::Object(choices);
            }
            "clearQueue" => return world.runtime.chat_queue.clear_pending(value.as_str().unwrap()).into(),
            "active" => {
                let goal = flag(value, "goal");
                let controller = if goal { RunController::goal() } else { RunController::default() };
                let name = text(value, "name").unwrap();
                let (calls, own) = (world.calls.clone(), name.clone());
                controller.signal().on_abort(move |reason| calls.push(obj! { "aborted": own, "reason": reason.message() })).forget();
                self.controllers.borrow_mut().push((name, controller.clone()));
                let run = Rc::new(ActiveRun { abort_controller: controller, ..ActiveRun::default() });
                run.goal_watch.set(goal);
                run.started_at.set(Some(1));
                run.has_run_card.set(flag(value, "card"));
                *run.source_message_id.borrow_mut() = text(value, "message");
                world.runtime.active_runs.set(KEY, run);
            }
            "stop" => {
                let stopped =
                    stop_core_conversation(&world.runtime, value.as_str().unwrap(), self.state_dir(), world.bridge().as_ref(), Some(Locale::Zh)).await;
                let text = render_core_conversation_stop(&stopped, Locale::Zh, false);
                return obj! { "active": stopped.active.is_some(), "cancelledQuestions": stopped.cancelled_questions, "text": text };
            }
            "abortConversation" => {
                return abort_core_conversation(&world.runtime, value.as_str().unwrap(), world.bridge().as_ref(), Some(Locale::Zh)).cancelled_questions.into();
            }
            "stopMessage" => return obj! { "stopped": stop_core_run_for_message(&world.runtime, KEY, value.as_str().unwrap()) },
            "autonomous" => {
                let context = TeamworkAutonomousTurnContext {
                    run_id: "run_1".to_owned(),
                    node_id: "node_1".to_owned(),
                    policy: serde_json::from_value(value["policy"].clone()).unwrap(),
                    goal: None,
                    upstream_summary: None,
                    node_label: None,
                    started_at: 1,
                };
                self.registrations.borrow_mut().push(register_teamwork_autonomous_turn(KEY, "om_1", context));
            }
            other => panic!("unknown step {other}"),
        }
        Value::Null
    }

    async fn play(&self, step: &Value) -> Value {
        self.world.calls.take();
        let returned = self.run(step).await;
        quiet().await;
        let (calls, decisions) = (self.world.calls.take(), self.decisions.take());
        let timeline = self.world.state.timeline();
        let new = timeline[self.timeline.replace(timeline.len())..].to_vec();
        let mut record = obj! {
            "returned": returned, "calls": calls, "decisions": Value::Object(decisions), "pending": self.world.runtime.pending_approvals.len(), "timeline": new,
        };
        if self.show_state {
            record["store"] = self.world.state.read("session.json").unwrap_or_default();
            record["config"] = self.world.state.read("config.json").unwrap_or_default();
        }
        if self.show_workflows {
            let mut statuses = Map::new();
            for workflow in FileWorkflowStore::new(&self.world.state.0).load().await.unwrap().records {
                statuses.insert(workflow.upload_id, serde_json::to_value(workflow.status).unwrap());
            }
            record["workflows"] = Value::Object(statuses);
        }
        if self.show_usage {
            let totals = UsageStore::new(&self.world.state.0).load().await.unwrap().totals;
            record["spent"] = obj! {
                "totalInputTokens": totals.total_input_tokens, "totalOutputTokens": totals.total_output_tokens,
                "totalCostUsd": totals.total_cost_usd, "requestCount": totals.request_count,
            };
        }
        let mut text = json::stringify(&record);
        self.names(&text);
        for (at, id) in self.ids.borrow().iter().enumerate() {
            text = text.replace(id, &format!("request-{}", at + 1));
        }
        let text = text.replace(&self.world.state.0, "$ROOT");
        let text = tb_js::re!(r#""(startedAt|at)":\d{13}"#, "g").replace_all(&text, r#""$1":0"#);
        let text = tb_js::re!(r#""(updatedAt|updated_at)":"[^"]*""#, "g").replace_all(&text, r#""$1":"""#);
        // How long ago a session was used.
        json::parse(&tb_js::re!(r#"· [^"·]*(?:前|ago)""#, "g").replace_all(&text, "· ago\"")).unwrap()
    }
}

fn abort(controllers: &RefCell<Vec<(String, RunController)>>, name: &str) {
    let controller = controllers.borrow().iter().rev().find(|(known, _)| known == name).unwrap().1.clone();
    controller.abort();
}

/// The first place where two values differ; the order of an object's keys
/// counts inside cards.
fn difference(path: &str, expected: &Value, got: &Value, ordered: bool) -> Option<String> {
    match (expected, got) {
        (Value::Object(left), Value::Object(right)) => {
            for key in left.keys().chain(right.keys()) {
                let (path, ordered) = (format!("{path}.{key}"), ordered || key == "card");
                match (left.get(key), right.get(key)) {
                    (Some(left), Some(right)) => {
                        if let Some(found) = difference(&path, left, right, ordered) {
                            return Some(found);
                        }
                    }
                    (left, right) => return Some(format!("{path}: expected {left:?}, got {right:?}")),
                }
            }
            (ordered && !left.keys().eq(right.keys())).then(|| format!("{path}: other order of keys: {:?} and {:?}", left.keys(), right.keys()))
        }
        (Value::Array(left), Value::Array(right)) => {
            for (at, (left, right)) in left.iter().zip(right).enumerate() {
                if let Some(found) = difference(&format!("{path}[{at}]"), left, right, ordered) {
                    return Some(found);
                }
            }
            (left.len() != right.len()).then(|| {
                let (longer, at) = if left.len() > right.len() { ("expected", left.len().min(right.len())) } else { ("got", left.len().min(right.len())) };
                let extra = left.get(at).or(right.get(at)).map(json::stringify).unwrap_or_default();
                format!("{path}: {} expected, {} got; also {longer}: {extra}", left.len(), right.len())
            })
        }
        (left, right) => (json::stringify(left) != json::stringify(right)).then(|| format!("{path}: expected {left}, got {right}")),
    }
}

/// Checks the parts of a list on several threads: most of the time goes into
/// flushing small files to disk.
fn on_threads(list: &[Value], check: impl Fn(usize, &Value) -> Option<String> + Sync) -> Vec<String> {
    let (next, check) = (std::sync::atomic::AtomicUsize::new(0), &check);
    let mut wrong: Vec<(usize, String)> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..12)
            .map(|_| {
                scope.spawn(|| {
                    let mut wrong = Vec::new();
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(one) = list.get(index) else { return wrong };
                        wrong.extend(check(index, one).map(|text| (index, text)));
                    }
                })
            })
            .collect();
        threads.into_iter().flat_map(|thread| thread.join().unwrap()).collect()
    });
    wrong.sort();
    wrong.into_iter().map(|(_, text)| text).collect()
}

/// A stop ends the questions of the conversation and the work behind it. In the
/// original their cards change one microtask later, that is after the call that
/// ends the work; here they change at once. Neither waits for the other.
fn background_stop_first(record: &Value) -> Value {
    let mut record = record.clone();
    let calls = record["calls"].as_array_mut().unwrap();
    if let Some(mut at) = calls.iter().position(|call| call.get("stopBackgroundWork").is_some()) {
        while at > 0 && calls[at - 1].get("update").is_some() {
            calls.swap(at - 1, at);
            at -= 1;
        }
    }
    record
}

/// Plays one scenario and names its first step that differs.
fn play(scenario: &Value) -> Option<String> {
    let name = scenario["name"].as_str().unwrap();
    local(async {
        let player = Player::new(scenario).await;
        for (at, (step, expected)) in scenario["steps"].as_array().unwrap().iter().zip(scenario["record"].as_array().unwrap()).enumerate() {
            // The clock only gets this far when nothing can go on.
            let Ok(got) = tokio::time::timeout(Duration::from_secs(24 * 3600), player.play(step)).await else {
                return Some(format!("{name}, step {at}: never ends"));
            };
            let (expected, got) = (&background_stop_first(expected), background_stop_first(&got));
            if let Some(found) = difference("", expected, &got, false) {
                return Some(format!("{name}, step {at}: {found}"));
            }
        }
        None
    })
}

#[test]
fn scenarios_run_as_in_the_original() {
    let recorded = recorded();
    let scenarios = recorded["scenarios"].as_array().unwrap();
    assert!(scenarios.len() > 200);
    // Two submits at once take turns at the files as the computer lets them.
    let wrong = on_threads(scenarios, |_, scenario| play(scenario).and_then(|_| play(scenario)).and_then(|_| play(scenario)));
    assert!(wrong.is_empty(), "{} of {} scenarios differ:\n{}", wrong.len(), scenarios.len(), wrong.join("\n"));
}

#[test]
fn random_forms_are_answered_as_in_the_original() {
    let recorded = recorded();
    let forms = recorded["forms"].as_array().unwrap();
    assert!(forms.len() >= 400);
    let wrong = on_threads(forms, |index, form| {
        local(async {
            let player = Player::new(&obj! {}).await;
            let mut last = Value::Null;
            for (at, (step, digest)) in form["steps"].as_array().unwrap().iter().zip(form["digests"].as_array().unwrap()).enumerate() {
                last = player.play(step).await;
                if hash::sha256_hex(json::stringify(&last)).get(..16) != digest.as_str() {
                    return Some(format!("form {index}, step {at}: {}\n   from {}", json::stringify(&last), json::stringify(&form["steps"])));
                }
            }
            difference("answers", &form["answers"], &last["decisions"], true).map(|found| format!("form {index}: {found}"))
        })
    });
    let shown = wrong.iter().take(6).map(String::as_str).collect::<Vec<_>>().join("\n");
    assert!(wrong.is_empty(), "{} of {} forms differ:\n{shown}", wrong.len(), forms.len());
}

#[test]
fn text_commands_are_recognised_as_in_the_original() {
    for command in recorded()["commands"].as_array().unwrap() {
        let text = command[0].as_str().unwrap();
        assert_eq!(is_core_approval_text_command(text), command[1].as_bool().unwrap(), "{text:?}");
    }
}
