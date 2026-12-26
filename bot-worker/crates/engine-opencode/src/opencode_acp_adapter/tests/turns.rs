//! Replays the conversations of `bot-worker/vectors/opencode-turns.ts`: the
//! same steps, and after each one what the adapter told the app and the engine.
use std::collections::BTreeMap;

use tb_engine_api::errors::{IncompleteReason, failed_turn_usage, incomplete_details};
use tb_engine_kit::child::fake::FakeChild;
use tb_js::json::Map;
use tb_js::{AbortController, next_turn, re};

use super::*;
use crate::testing::{run_paused, sleep, vectors};

/// What was seen since the last step.
#[derive(Default)]
struct Seen {
    events: BTreeMap<u64, Vec<Value>>,
    wire: Vec<Value>,
    asked: Vec<Value>,
    endings: Vec<Value>,
}

struct Engine {
    setup: Value,
    /// The configuration options as they are now.
    options: RefCell<Vec<Value>>,
    children: RefCell<Vec<FakeChild>>,
    /// Requests for an answer that wait for one.
    prompts: RefCell<Vec<(FakeChild, Value)>>,
    steering: RefCell<Value>,
    /// How often the engine is still at work when the adapter looks.
    busy: Cell<i64>,
    seen: RefCell<Seen>,
    dir: String,
}

fn send(child: &FakeChild, message: &Value) {
    if !child.child.has_exited() {
        drop(child.stdout().write(format!("{}\n", tb_js::json::stringify(message))));
    }
}

impl Engine {
    /// A value with this test's folder and long texts taken out.
    fn plain(&self, value: &Value) -> Value {
        let text = tb_js::json::stringify(value).replace(&self.dir, "$DIR");
        let text = re!("(?:long ?){100,}|a{100,}").replace_all_with(&text, |found| format!("{{{} of {}}}", found.at(0).len(), &found.at(0)[..4]));
        tb_js::json::parse(&text).unwrap()
    }

    fn receive(&self, child: &FakeChild, line: &str) {
        let mut message = tb_js::json::parse(line).unwrap();
        message.as_object_mut().unwrap().shift_remove("jsonrpc");
        self.seen.borrow_mut().wire.push(self.plain(&message));
        let (Some(id), Some(method)) = (message.get("id"), message.str_prop("method")) else { return };
        let options = || json!({ "configOptions": *self.options.borrow() });
        let result = match method {
            "initialize" => self.setup.get("initialize").unwrap().clone(),
            "session/new" => json!({ "sessionId": "ses_main", "configOptions": *self.options.borrow() }),
            "session/resume" => options(),
            "session/prompt" => return self.prompts.borrow_mut().push((child.clone(), id.clone())),
            "_session/steering" if message["params"]["prompt"][0]["type"] == "image" => {
                let busy = self.busy.replace(self.busy.get() - 1) > 0;
                if busy {
                    let error = json!({ "code": -32602, "message": "Invalid params: image content has no data or uri" });
                    return send(child, &json!({ "jsonrpc": "2.0", "id": id, "error": error }));
                }
                json!({ "outcome": "promptRequired" })
            }
            "_session/steering" => {
                let mut answer = json!({ "jsonrpc": "2.0", "id": id });
                answer.as_object_mut().unwrap().extend(self.steering.borrow().as_object().unwrap().clone());
                return send(child, &answer);
            }
            "session/set_config_option" => {
                let params = message.get("params").unwrap();
                for option in self.options.borrow_mut().iter_mut().filter(|option| option.get("id") == params.get("configId")) {
                    option["currentValue"] = params["value"].clone();
                }
                if self.setup["confirms"] == true { options() } else { json!({}) }
            }
            _ => json!({}),
        };
        send(child, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
        if matches!(method, "session/new" | "session/resume") {
            send(child, &tb_js::obj! { "jsonrpc": "2.0", ..self.setup["commands"].as_object().unwrap().clone() });
        }
    }
}

/// The fields of every object sorted, as recorded.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(fields) => {
            let mut fields: Vec<_> = fields.iter().map(|(key, value)| (key.clone(), sorted(value))).collect();
            fields.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(fields.into_iter().collect())
        }
        other => other.clone(),
    }
}

/// Handles are random: named in the order they show up.
fn named(value: &Value, names: &mut Vec<String>) -> Value {
    let text = re!("oc_sub_[0-9a-f]{20}").replace_all_with(&tb_js::json::stringify(&sorted(value)), |found| {
        let id = found.at(0);
        let index = names.iter().position(|name| name == id).unwrap_or_else(|| {
            names.push(id.to_owned());
            names.len() - 1
        });
        format!("task{}", index + 1)
    });
    tb_js::json::parse(&text).unwrap()
}

fn describe(error: &JsError) -> Value {
    let reason = error.get_str("reason").or_else(|| {
        incomplete_details(error).map(|details| match details.reason {
            IncompleteReason::Placeholder => "placeholder".to_owned(),
            IncompleteReason::Interrupted => "interrupted".to_owned(),
        })
    });
    tb_js::obj! { "error": error.name(), "message": error.message(), "usage" ?: failed_turn_usage(error).map(|usage| json!(usage)), "reason" ?: reason }
}

/// Lets everything run that does not wait for the clock.
async fn settle() {
    for _ in 0..60 {
        next_turn().await;
    }
    tb_js::next_turn().await;
}

struct Conversation {
    engine: Rc<Engine>,
    adapter: OpenCodeAcpAdapter,
    session_id: Rc<RefCell<String>>,
    turn: u64,
    stop: AbortController,
}

impl Conversation {
    fn new(dir: &TempDir, index: usize, setup: &Value) -> Self {
        dir.write("picture.png", [0x89, 0x50, 0x4e, 0x47]);
        dir.write("LOUD.PNG", "p");
        dir.write("notes with space é.txt", "héllo\n");
        dir.write("data.bin", [1, 0, 2]);
        dir.write("cut.txt", format!("{}é", "a".repeat(4095)));
        let mode = if setup["bypass"] == true { "bypass" } else { "normal" };
        let config = dir.write("config.json", format!(r#"{{"engine":"opencode","approvalMode":"{mode}"}}"#));
        let engine = Rc::new(Engine {
            setup: setup.clone(),
            options: RefCell::new(setup["options"].as_array().unwrap().clone()),
            children: RefCell::default(),
            prompts: RefCell::default(),
            steering: RefCell::new(Value::Null),
            busy: Cell::new(0),
            seen: RefCell::default(),
            dir: dir.text(),
        });
        let (spawning, killing) = (engine.clone(), engine.clone());
        let adapter = OpenCodeAcpAdapter::new(
            "fake-opencode",
            OpenCodeAcpAdapterOptions {
                workspace_path: dir.text(),
                config_path: Some(config),
                mcp_servers: Some(Vec::new()),
                idle_sweep_interval_ms: Some(0),
                child_env: Some(Env::default()),
                spawn_fn: Some(Rc::new(move |_, _, _| {
                    let child = FakeChild::new(900 + spawning.children.borrow().len() as u32);
                    let (engine, own, input) = (spawning.clone(), child.clone(), RefCell::new(Vec::new()));
                    child.stdin().on_data(move |chunk| {
                        input.borrow_mut().extend_from_slice(chunk);
                        loop {
                            let line: Vec<u8> = {
                                let mut input = input.borrow_mut();
                                let Some(end) = input.iter().position(|byte| *byte == b'\n') else { break };
                                input.drain(..=end).collect()
                            };
                            engine.receive(&own, std::str::from_utf8(&line).unwrap());
                        }
                    });
                    spawning.children.borrow_mut().push(child.clone());
                    Ok(child.child)
                })),
                kill_process_tree_fn: Some(Rc::new(move |pid, _| {
                    killing.seen.borrow_mut().wire.push(json!({ "kill": pid }));
                    let child = killing.children.borrow().iter().find(|child| child.child.pid() == pid).cloned();
                    if let Some(child) = child {
                        child.exit(Some(0), None);
                    }
                    Promise::resolved(())
                })),
                ..Default::default()
            },
        );
        Self { engine, adapter, session_id: Rc::new(RefCell::new(format!("tarobot-{index}-test"))), turn: 0, stop: AbortController::new() }
    }

    fn message(&mut self, step: &Value) -> UserMessageInput {
        let text = |key: &str| {
            let text = step["send"].str_prop(key)?;
            Some(text.replace("$DIR", &self.engine.dir).replace("$LONG", &"long ".repeat(3300)))
        };
        let (turn, engine) = (self.turn, self.engine.clone());
        let log = Rc::new(move |event: Value| {
            let event = engine.plain(&event);
            engine.seen.borrow_mut().events.entry(turn).or_default().push(event);
        });
        let (committed, engine) = (log.clone(), self.engine.clone());
        let decisions = RefCell::new(step["decisions"].as_array().unwrap().clone().into_iter());
        let ask: ApprovalHandler = Rc::new(move |request| {
            let scopes = request.approval_scopes.map(|scopes| tb_js::obj! { "once" ?: scopes.once, "session" ?: scopes.session });
            engine.seen.borrow_mut().asked.push(engine.plain(&tb_js::obj! {
                "engine": request.engine, "toolName": request.tool_name, "toolInput": request.tool_input, "cwd": request.cwd,
                "sessionId": request.session_id, "approvalScopes" ?: scopes,
            }));
            let decision = decisions.borrow_mut().next().unwrap_or(Value::Null);
            Box::pin(async move {
                match decision["kind"].as_str().unwrap_or("deny") {
                    "throws" => Err(JsError::new("no")),
                    "waits" => std::future::pending().await,
                    "deny" => Ok(ApprovalDecision::Deny),
                    scope => {
                        let input = decision.get("answers").map(|answers| json!({ "answers": answers }));
                        Ok(crate::testing::allow(scope == "session", input))
                    }
                }
            })
        });
        let asked = &step["send"];
        let config = asked.get("committed").map(|config| (config.str_prop("model").map(str::to_owned), config.str_prop("effort").map(str::to_owned)));
        UserMessageInput {
            text: text("text").unwrap(),
            authored_text: text("authoredText"),
            locale: text("locale").map(|locale| match locale.as_str() {
                "zh" => Locale::Zh,
                "ja" => Locale::Ja,
                _ => Locale::En,
            }),
            instructions: text("instructions"),
            turn_instructions: text("turnInstructions"),
            files: asked.arr_prop("files").into_iter().flatten().map(|file| file.as_str().unwrap().replace("$DIR", &self.engine.dir)).collect(),
            committed_config: config,
            engine_override: asked.get("override").map(|chosen| serde_json::from_value(chosen.clone()).unwrap()),
            abort_signal: Some(self.stop.signal()),
            on_engine_event: (asked["silent"] != true).then(|| event_sink(move |event| log(json!(event)))),
            on_approval_request: (asked["unattended"] != true).then_some(ask),
            on_engine_input_committed: Some(Rc::new(move || committed("committed".into()))),
            ..UserMessageInput::default()
        }
    }

    async fn act(&mut self, index: usize, step: &Value) -> Option<Value> {
        let session_id = self.session_id.borrow().clone();
        let last = self.engine.children.borrow().last().cloned();
        if step.get("send").is_some() {
            self.turn += 1;
            self.stop = AbortController::new();
            let input = self.message(step);
            let (answer, engine, turn, session) = (begin(&self.adapter, &session_id, input), self.engine.clone(), self.turn, self.session_id.clone());
            tb_js::spawn(async move {
                let ending = match answer.await {
                    Ok(answer) => {
                        if let Some(id) = &answer.session_id {
                            *session.borrow_mut() = id.clone();
                        }
                        tb_js::obj! { "text": answer.text, "sessionId" ?: answer.session_id, "usage" ?: answer.usage.map(|usage| json!(usage)) }
                    }
                    Err(error) => describe(&error),
                };
                let ending = json!([turn, engine.plain(&ending)]);
                engine.seen.borrow_mut().endings.push(ending);
            });
        } else if let Some(frame) = step.get("frame") {
            let message = frame.get("raw").cloned().unwrap_or_else(|| {
                let told = matches!(frame.str_prop("method"), Some("session/update" | "opencode/session/child_update"));
                let id = (!told).then(|| format!("ask{index}"));
                tb_js::obj! { "jsonrpc": "2.0", "id" ?: id, ..frame.as_object().unwrap().clone() }
            });
            if let Some(child) = last {
                send(&child, &message);
            }
        } else if let Some(reply) = step.get("reply") {
            let prompt = {
                let mut prompts = self.engine.prompts.borrow_mut();
                (!prompts.is_empty()).then(|| prompts.remove(0))
            };
            self.engine.busy.set(step.get("busy").and_then(Value::as_i64).unwrap_or(0));
            if let Some((child, id)) = prompt {
                send(&child, &tb_js::obj! { "jsonrpc": "2.0", "id": id, ..reply.as_object().unwrap().clone() });
            }
        } else if let Some(ms) = step.get("wait") {
            sleep(ms.as_u64().unwrap()).await;
        } else if step.get("abort").is_some() {
            self.stop.abort();
        } else if let Some(text) = step.str_prop("stderr") {
            drop(last?.stderr().write(text.to_owned()));
        } else if let Some(code) = step.get("exit") {
            self.engine.prompts.borrow_mut().clear();
            last?.exit(code.as_i64(), None);
        } else if let Some(text) = step.str_prop("steer") {
            *self.engine.steering.borrow_mut() = step["answer"].clone();
            let outcomes = Rc::new(RefCell::new(Vec::new()));
            let seen = outcomes.clone();
            let on_outcome: Rc<dyn Fn(SteeringApplication, Option<bool>)> = Rc::new(move |outcome, live| seen.borrow_mut().push(json!([outcome, live])));
            let input = SteerInput { media: Vec::new(), text: text.to_owned(), throw_on_error: true, on_outcome: Some(on_outcome), native_input: None };
            let taken = self.adapter.steer_active_turn(&session_id, input).await.map_or_else(|error| describe(&error), Value::from);
            return Some(json!({ "taken": taken, "outcomes": *outcomes.borrow() }));
        } else if let Some(child) = step.str_prop("stopTask") {
            let known = self.adapter.worker(&session_id).and_then(|worker| worker.subagent(child));
            let task_id = known.map_or("unknown".to_owned(), |child| child.task_id.clone());
            return Some(json!({ "stopped": self.adapter.stop_task(&session_id, &task_id, None).await.unwrap() }));
        } else if step.get("tasks").is_some() {
            let tasks = tasks(&self.adapter, &session_id).await;
            let label = |id: &Option<String>| tasks.iter().find(|task| Some(&task.id) == id.as_ref()).map(|task| task.label.clone());
            let lines = tasks
                .iter()
                .map(|task| json!([task.label, task.kind, task.mode, task.status, task.can_stop, task.progress, label(&task.parent_id), task.owner]));
            let mut lines: Vec<(String, Value)> = lines.map(|line| (tb_js::json::stringify(&line), line)).collect();
            lines.sort_by(|a, b| a.0.cmp(&b.0));
            return Some(json!({
                "tasks": lines.into_iter().map(|(_, line)| line).collect::<Vec<_>>(),
                "pending": self.adapter.has_pending_native_work(),
                "context": self.adapter.get_context_usage(&session_id, None, true).await.unwrap(),
                "commands": self.adapter.advertised_commands(),
            }));
        }
        None
    }

    fn take(&self, result: Option<Value>) -> Value {
        let Seen { events, wire, asked, endings } = std::mem::take(&mut *self.engine.seen.borrow_mut());
        let events: Map<String, Value> = events.into_iter().map(|(turn, events)| (turn.to_string(), events.into())).collect();
        let list = |list: Vec<Value>| (!list.is_empty()).then_some(list);
        tb_js::obj! { "result" ?: result, "events" ?: (!events.is_empty()).then_some(events), "wire" ?: list(wire), "asked" ?: list(asked), "endings" ?: list(endings) }
    }

    fn reached(&self) -> usize {
        self.engine.prompts.borrow().len() + self.engine.seen.borrow().endings.len()
    }
}

#[test]
fn tells_what_the_original_tells() {
    let recorded = vectors("opencode-turns");
    let (mut steps, mut failures) = (0, Vec::new());
    for (index, scenario) in recorded.as_array().unwrap().iter().enumerate() {
        run_paused(async {
            let dir = TempDir::new("turns");
            let mut conversation = Conversation::new(&dir, index, &scenario["setup"]);
            let mut names = Vec::new();
            for (at, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
                steps += 1;
                let result = if step.get("destroy").is_some() {
                    conversation.adapter.destroy().await.unwrap();
                    None
                } else {
                    let before = conversation.reached();
                    let result = conversation.act(at, step).await;
                    settle().await;
                    // Attached files are read from the disk, on another thread.
                    for _ in 0..2_000 {
                        if step.get("send").is_none() || conversation.reached() > before {
                            break;
                        }
                        std::thread::sleep(Duration::from_micros(100));
                        settle().await;
                    }
                    result
                };
                settle().await;
                let mut actual = conversation.take(result);
                if step.get("destroy").is_some() {
                    for key in ["events", "wire", "endings"] {
                        let empty = if key == "events" { json!({}) } else { json!([]) };
                        actual.as_object_mut().unwrap().entry(key.to_owned()).or_insert(empty);
                    }
                }
                let actual = named(&actual, &mut names);
                // The recorded adapter converted a refusal of a different command
                // into an empty goal. A failed status read must surface that error.
                let mut expected = step["then"].clone();
                if let Some(error) = step.pointer("/reply/error/message").and_then(Value::as_str)
                    && error == "Internal error: No paused goal to resume."
                    && expected.pointer("/endings/0/1/text").and_then(Value::as_str).is_some_and(|text| text.starts_with("No active OpenCode goal."))
                {
                    expected = json!({"endings":[[expected["endings"][0][0], {"error":"Error","message":error}]]});
                }
                let (actual, expected) = (tb_js::json::stringify(&actual), tb_js::json::stringify(&expected));
                if actual != expected {
                    let mut told = step.clone();
                    told.as_object_mut().unwrap().shift_remove("then");
                    failures.push(format!("conversation {index}, step {at}: {told}\n  rust: {actual}\n  node: {expected}"));
                    // What follows depends on it.
                    break;
                }
                // No two steps happen in the same millisecond.
                let now = tb_js::time::now_ms();
                while tb_js::time::now_ms() == now {
                    std::hint::spin_loop();
                }
                sleep(1).await;
            }
        });
    }
    assert!(steps > 1_000, "only {steps} steps");
    let shown = failures.iter().take(12).cloned().collect::<Vec<_>>().join("\n");
    assert!(failures.is_empty(), "{} conversations differ:\n{shown}", failures.len());
    println!("{steps} recorded steps");
}
