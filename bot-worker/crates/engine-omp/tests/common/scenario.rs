//! Plays a scenario of `bot-worker/vectors/omp-scenarios.ts` against the
//! adapter and records what `bot-worker/vectors/omp.ts` records.
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use indexmap::IndexMap;
use tb_engine_api::*;
use tb_engine_kit::{Pipe, SpawnFn};
use tb_engine_omp::omp_bridge_host::open_omp_bridge_endpoint;
use tb_engine_omp::omp_rpc_adapter::{OmpAsideOptions, OmpRpcAdapter, OmpRpcAdapterOptions};
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortController, Deferred, JsError, Map, Promise, Res, Value, json, obj};

use crate::common::*;
use crate::compare::{error_json, list, without_times};

macro_rules! to_json {
    ($value:expr) => {
        serde_json::to_value($value).unwrap()
    };
}

const UUID: &str = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";

/// Without what differs from run to run.
struct Tidy {
    folder: String,
    secrets: Vec<(String, &'static str)>,
    known: RefCell<Vec<String>>,
}

impl Tidy {
    fn text(&self, raw: &str) -> String {
        let shown = self.secrets.iter().fold(raw.to_owned(), |shown, (secret, name)| shown.replace(secret, name));
        let text = tb_js::re!(UUID, "g").replace_all_with(&shown.replace(&self.folder, "$dir"), |found| {
            let mut known = self.known.borrow_mut();
            let index = known.iter().position(|id| id == found.at(0)).unwrap_or_else(|| {
                known.push(found.at(0).to_owned());
                known.len() - 1
            });
            format!("$uuid{index}")
        });
        without_times(&tb_js::re!(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z", "g").replace_all(&text, "$$time"))
    }

    fn walk(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => self.text(text).into(),
            Value::Number(number) if number.as_f64().unwrap() > 1e12 => 0.into(),
            Value::Array(items) => items.iter().map(|item| self.walk(item)).collect(),
            Value::Object(fields) => {
                let compaction = value.str_prop("type") == Some("context_compaction");
                let field = |(key, item): (&String, &Value)| (self.text(key), if compaction && key == "durationMs" { 0.into() } else { self.walk(item) });
                Value::Object(fields.iter().map(field).collect())
            }
            _ => value.clone(),
        }
    }
}

/// In the order of their creation.
type Named<T> = Rc<RefCell<IndexMap<String, T>>>;

/// What the scripted process is at the moment.
struct Script {
    scenario: Value,
    folder: String,
    seen: RefCell<HashMap<String, usize>>,
    prompt: RefCell<String>,
    state: RefCell<Value>,
    entries: RefCell<Value>,
    /// The session file each process has open, for a scenario with `files`.
    files: RefCell<Vec<(FakeOmp, String)>>,
}

impl Script {
    fn fill(&self, frame: &Value, id: &str) -> Value {
        let quoted = |text: &str| stringify(text);
        let filled = stringify(frame).replace("\"$id\"", &quoted(id)).replace("\"$prompt\"", &quoted(&self.prompt.borrow())).replace("$dir", &self.folder);
        json::parse(&filled).unwrap()
    }

    fn seen(&self, kind: &str) -> usize {
        self.seen.borrow().get(kind).copied().unwrap_or(0)
    }

    fn send(&self, omp: &FakeOmp, frames: &[Value], id: &str) {
        let text: String = frames.iter().map(|frame| stringify(&self.fill(frame, id)) + "\n").collect();
        if !text.is_empty() {
            omp.raw(&text);
        }
    }

    /// Like omp, moves on to a copy when another process has the file open.
    fn open_file(&self, omp: &FakeOmp, command: &Value) {
        let file = command.str_prop("sessionPath").map_or_else(|| format!("{}/new.jsonl", text(command, "sessionDir")), str::to_owned);
        let mut files = self.files.borrow_mut();
        files.retain(|(other, _)| !other.is(omp));
        let is_held = files.iter().any(|(other, held)| !other.killed() && *held == file);
        files.push((omp.clone(), if is_held { format!("{file}.copy") } else { file }));
    }

    fn state_of(&self, omp: &FakeOmp) -> Value {
        let state = self.state.borrow().clone();
        if self.scenario.prop("files").is_none() {
            return state;
        }
        let file = self.files.borrow().iter().find(|(other, _)| other.is(omp)).map(|(_, file)| file.clone()).unwrap_or_default();
        with(state, json!({ "sessionFile": file }))
    }

    fn on_command(&self, command: &Value, omp: &FakeOmp) {
        let (kind, id) = (kind(command), command.str_prop("id").unwrap_or_default());
        let index = self.seen(kind);
        self.seen.borrow_mut().insert(kind.to_owned(), index + 1);
        if kind == "prompt" {
            *self.prompt.borrow_mut() = id.to_owned();
        }
        if matches!(kind, "extension_ui_response" | "host_tool_result" | "host_tool_update") {
            return;
        }
        let nothing = json!({});
        let reaction = match self.scenario.prop("script").and_then(|script| script.prop(kind)) {
            Some(Value::Array(reactions)) => &reactions[index.min(reactions.len() - 1)],
            Some(reaction) => reaction,
            None => &nothing,
        };
        if matches!(kind, "switch_session" | "open_session") {
            self.open_file(omp, command);
        }
        let data = match (kind, reaction.prop("data")) {
            ("get_state", changes) => with(self.state_of(omp), changes.cloned().unwrap_or_else(|| json!({}))),
            (_, Some(data)) => data.clone(),
            ("get_available_commands", _) => json!({ "commands": [] }),
            ("get_entries", _) => self.entries.borrow().clone(),
            ("negotiate_protocol", _) => json!({ "protocolVersion": 2 }),
            _ => json!({}),
        };
        let error = reaction.arr_prop("error");
        let data = (error.is_none() && reaction.prop("empty").is_none()).then_some(data);
        let answer = obj! {
            "id": id, "type": "response", "command": kind, "success": error.is_none(),
            "error" ?: error.map(|error| error[0].clone()), "code" ?: error.and_then(|error| error.get(1)).cloned(), "data" ?: data,
        };
        let mut frames = reaction.arr_prop("before").cloned().unwrap_or_default();
        if reaction.prop("silent").is_none() {
            frames.push(answer);
        }
        frames.extend(reaction.arr_prop("after").into_iter().flatten().cloned());
        self.send(omp, &frames, id);
        if let Some(now) = reaction.prop("now") {
            if let Some(changes) = now.prop("state") {
                let state = with(self.state.borrow().clone(), changes.clone());
                *self.state.borrow_mut() = state;
            }
            if let Some(entries) = now.prop("entries") {
                *self.entries.borrow_mut() = entries.clone();
            }
        }
        if let Some(code) = reaction.f64_prop("exit") {
            let omp = omp.clone();
            tb_js::spawn(async move {
                sleep(5).await;
                omp.exit(code as i64);
            });
        }
    }
}

/// The wire of the approval bridge as the extension inside OMP sees it.
struct FakeExtension {
    pipe: Pipe,
    received: RefCell<Vec<Value>>,
    asked: RefCell<HashMap<String, String>>,
    waiting: RefCell<HashMap<String, Deferred<Value>>>,
    terminal_commands: Option<Vec<Value>>,
}

impl FakeExtension {
    async fn connect(endpoint: String, token: String, terminal_commands: Option<Vec<Value>>) -> Rc<Self> {
        let socket = tokio::net::UnixStream::connect(endpoint).await.unwrap();
        let extension = Rc::new(Self {
            pipe: Pipe::from_socket(socket),
            received: RefCell::default(),
            asked: RefCell::default(),
            waiting: RefCell::default(),
            terminal_commands,
        });
        let (me, buffer) = (extension.clone(), RefCell::new(Vec::new()));
        extension.pipe.on_data(move |chunk| {
            buffer.borrow_mut().extend_from_slice(chunk);
            loop {
                let line = {
                    let mut buffer = buffer.borrow_mut();
                    let Some(end) = buffer.iter().position(|byte| *byte == b'\n') else { break };
                    buffer.drain(..=end).collect::<Vec<u8>>()
                };
                me.receive(json::parse(std::str::from_utf8(&line).unwrap()).unwrap());
            }
        });
        let hello = extension.request("", "hello", &json!({ "token": token, "protocol": 1 }));
        let me = extension.clone();
        tb_js::spawn(async move {
            if let Ok(frame) = hello.await {
                me.received.borrow_mut().push(frame);
            }
        });
        extension
    }

    fn receive(&self, mut frame: Value) {
        let id = text(&frame, "id").to_owned();
        frame.as_object_mut().unwrap().shift_remove("id");
        if kind(&frame) == "response" {
            let waiting = self.waiting.borrow_mut().remove(&id);
            if let Some(waiting) = waiting {
                waiting.resolve(frame);
            }
            return;
        }
        if kind(&frame) == "request" {
            let result = match text(&frame, "method") {
                "terminal_commands" => obj! { "names" ?: self.terminal_commands.clone() },
                _ => json!({ "gate": frame["payload"]["gate"] }),
            };
            self.write(&json!({ "v": 1, "type": "response", "id": id, "result": result }));
        }
        self.received.borrow_mut().push(frame);
    }

    fn write(&self, frame: &Value) {
        drop(self.pipe.write(stringify(frame) + "\n"));
    }

    fn request(&self, name: &str, method: &str, payload: &Value) -> Promise<Value> {
        let (id, waiting) = (tb_js::hash::uuid(), Deferred::new());
        self.asked.borrow_mut().insert(name.to_owned(), id.clone());
        self.waiting.borrow_mut().insert(id.clone(), waiting.clone());
        self.write(&json!({ "v": 1, "type": "request", "id": id, "method": method, "payload": payload }));
        waiting.promise()
    }

    fn withdraw(&self, name: &str) {
        self.write(&json!({ "v": 1, "type": "cancel", "id": self.asked.borrow()[name] }));
    }
}

type Extensions = Rc<RefCell<Vec<Rc<FakeExtension>>>>;

struct Player {
    extensions: Extensions,
    dir: TempDir,
    script: Rc<Script>,
    adapter: OmpRpcAdapter,
    spawned: Spawned,
    approvals: Rc<RefCell<Vec<Value>>>,
    tool_calls: Rc<RefCell<Vec<Value>>>,
    registered: Rc<RefCell<Vec<String>>>,
    events: Named<Events>,
    outcomes: Named<Rc<RefCell<Vec<Value>>>>,
    deltas: Named<Rc<RefCell<Vec<String>>>>,
    results: Named<Value>,
    running: Named<Promise<()>>,
    stops: Named<AbortController>,
}

fn string(value: &Value, key: &str) -> Option<String> {
    value.str_prop(key).map(str::to_owned)
}

/// Absent, `null` or a number.
fn budget(value: &Value) -> Option<Option<u64>> {
    value.as_object()?.get("tokenBudget").map(Value::as_u64)
}

fn goal_json(answer: ThreadGoalResponse) -> Value {
    obj! { "goal": answer.goal.map(|goal| to_json!(goal)), "sessionId" ?: answer.session_id }
}

fn speed_json(speed: ObservedSpeed) -> Value {
    obj! {
        "live": speed.live, "model" ?: speed.model, "configured" ?: speed.configured.map(|tier| tier.as_str()), "effective" ?: speed.effective.map(|tier| tier.as_str()),
        "effectiveStatus" ?: speed.effective_status, "reason" ?: speed.reason, "reasonCode" ?: speed.reason_code, "serviceTiers" ?: speed.service_tiers,
        "fastModeSupported" ?: speed.fast_mode_supported, "fastModeEnabled" ?: speed.fast_mode_enabled, "fastModeActive" ?: speed.fast_mode_active, "busy" ?: speed.busy,
        "supportsUltrafastCommand" ?: speed.supports_ultrafast_command, "supportsFastCommand" ?: speed.supports_fast_command,
    }
}

fn history_json(result: HistoryResult) -> Value {
    match result {
        HistoryResult::Applied { session_id, head, boundary, excluded_input_ids } => {
            obj! { "outcome": "applied", "sessionId": session_id, "head": head, "boundary": boundary.as_str(), "excludedInputIds" ?: excluded_input_ids }
        }
        HistoryResult::Rejected { reason, detail } => obj! { "outcome": "rejected", "reason": reason.as_str(), "detail" ?: detail },
        HistoryResult::Unknown { detail, candidate_session_id } => {
            obj! { "outcome": "unknown", "detail" ?: detail, "candidateSessionId" ?: candidate_session_id }
        }
    }
}

impl Player {
    fn place(&self, value: &Value) -> Value {
        json::parse(&stringify(value).replace("$dir", &self.dir.text())).unwrap()
    }

    /// Runs `work` now; its result is kept under `name`.
    fn start(&self, name: &str, work: impl Future<Output = Res<Value>> + 'static) {
        let (results, key) = (self.results.clone(), name.to_owned());
        let running = Promise::start(async move {
            let result = match work.await {
                Ok(value) => obj! { "ok": value },
                Err(error) => obj! { "error": error_json(&error) },
            };
            results.borrow_mut().insert(key, result);
            Ok(())
        });
        self.running.borrow_mut().insert(name.to_owned(), running);
    }

    async fn finished(&self, name: &str) {
        let running = self.running.borrow()[name].clone();
        if tokio::time::timeout(Duration::from_secs(3), running).await.is_err() {
            self.results.borrow_mut().insert(name.to_owned(), "never happened".into());
        }
    }

    fn listen(&self, name: &str) -> EventSink {
        let events = Events::default();
        self.events.borrow_mut().insert(name.to_owned(), events.clone());
        events.sink()
    }

    fn stop(&self, name: &str) -> tb_js::AbortSignal {
        let stop = AbortController::new();
        let signal = stop.signal();
        self.stops.borrow_mut().insert(name.to_owned(), stop);
        signal
    }

    fn decide(&self, input: &Value) -> Option<ApprovalHandler> {
        let decisions: Rc<RefCell<VecDeque<Value>>> = Rc::new(RefCell::new(input.arr_prop("decisions")?.iter().cloned().collect()));
        let approvals = self.approvals.clone();
        Some(Rc::new(move |request: ApprovalRequest| {
            approvals.borrow_mut().push(obj! {
                "engine": request.engine.as_str(), "toolName": request.tool_name, "toolInput": request.tool_input, "workerName" ?: request.worker_name, "cwd" ?: request.cwd,
                "sessionId" ?: request.session_id, "permissionSuggestions" ?: request.permission_suggestions,
                "approvalScopes" ?: request.approval_scopes.map(|scopes| obj! { "once" ?: scopes.once, "session" ?: scopes.session }),
            });
            let decision = decisions.borrow_mut().pop_front().unwrap_or_else(|| json!({ "deny": true }));
            Box::pin(async move {
                if decision.prop("fail").is_some() {
                    return Err(JsError::new("synthetic failure"));
                }
                if decision.prop("wait").is_some() {
                    request.abort_signal.unwrap().cancelled().await;
                }
                Ok(match decision.prop("allow") {
                    Some(_) => ApprovalDecision::Allow {
                        session: decision.prop("session").is_some(),
                        updated_input: decision.as_object().unwrap().get("input").cloned(),
                        on_answer_progress: None,
                    },
                    None => ApprovalDecision::Deny,
                })
            })
        }))
    }

    fn tools(&self, input: &Value) -> Option<AppPlatformTools> {
        let definitions = input.arr_prop("tools")?.iter().map(|name| {
            let name = name.as_str().unwrap();
            let input_schema = json!({ "type": "object", "properties": {} }).as_object().unwrap().clone();
            ToolDefinition { name: name.to_owned(), description: format!("Tool {name}"), input_schema }
        });
        let (calls, registered) = (self.tool_calls.clone(), self.registered.clone());
        Some(AppPlatformTools {
            background_artifact_signal: None,
            codex_background_artifacts: None,
            definitions: Rc::new(definitions.collect()),
            instructions: "Use the App's tools.".into(),
            turn_instructions: None,
            execution_instructions: None,
            is_registered: Rc::new(|_| Box::pin(async { Ok(false) })),
            for_session: None,
            register: Rc::new(move |session| {
                registered.borrow_mut().push(session);
                Box::pin(async { Ok(()) })
            }),
            call: Rc::new(move |call| {
                calls.borrow_mut().push(json!({ "name": call.name, "arguments": call.arguments, "callId": call.call_id, "sessionId": call.session_id }));
                Box::pin(async move {
                    if let Some(active) = &call.on_activity {
                        active();
                    }
                    let result = |text: String, is_error| Ok(ToolCallResult { text, is_error });
                    match call.name.as_str() {
                        "ok" => result(format!("ok {}", stringify(&call.arguments)), false),
                        "error" => result("bad".into(), true),
                        "wait" => {
                            call.abort_signal.cancelled().await;
                            result("stopped".into(), false)
                        }
                        name => Err(JsError::new(format!("{name} failed"))),
                    }
                })
            }),
        })
    }

    fn message(&self, name: &str, input: &Value) -> UserMessageInput {
        let wanted = input.prop("override");
        UserMessageInput {
            text: string(input, "text").unwrap(),
            authored_text: string(input, "authoredText"),
            files: input.arr_prop("files").into_iter().flatten().map(|file| file.as_str().unwrap().to_owned()).collect(),
            locale: input.str_prop("locale").and_then(Locale::from_name),
            instructions: string(input, "instructions"),
            turn_instructions: string(input, "turnInstructions"),
            engine_override: wanted.map(|wanted| EngineOverride {
                model: string(wanted, "model"),
                effort: wanted.str_prop("effort").and_then(Effort::from_name),
                ..Default::default()
            }),
            app_platform_tools: self.tools(input),
            conversation_key: string(input, "conversationKey"),
            workspace_override: string(input, "workspaceOverride"),
            disable_runtime_timeout: input.prop("disableRuntimeTimeout").is_some(),
            on_approval_request: self.decide(input),
            on_engine_event: input.prop("quiet").is_none().then(|| self.listen(name)),
            abort_signal: Some(self.stop(name)),
            ..Default::default()
        }
    }

    fn call(&self, name: &str, method: &str, args: &[Value]) {
        let args: Vec<Value> = args.iter().map(|arg| self.place(arg)).collect();
        let adapter = self.adapter.clone();
        let session = args.first().and_then(Value::as_str).map(str::to_owned);
        let input = args.get(1).cloned().unwrap_or_default();
        let id = session.clone().unwrap_or_default();
        let change = || HistoryChange {
            anchor: input.prop("anchor").map(|anchor| serde_json::from_value(anchor.clone()).unwrap()),
            expected_head: input.as_object().and_then(|input| input.get("expectedHead")).map(|head| head.as_str().map(str::to_owned)),
            ..Default::default()
        };
        match method {
            "listTasks" => self.start(name, async move { adapter.list_tasks(&id).await.map(|value| to_json!(value)) }),
            "stopTask" => self.start(name, async move { adapter.stop_task(&id, text(&input, "taskId"), None).await.map(|value| to_json!(value)) }),
            "advertisedCommands" => self.start(name, async move {
                let commands = adapter.advertised_commands().unwrap();
                Ok(commands.into_iter().map(|(name, description)| json!({ "name": name, "description": description })).collect())
            }),
            "getHistoryState" => self.start(name, async move {
                let state = adapter.get_history_state(&id, HistoryStateInput::default()).await?;
                let fork = state.fork.map(|(whole, anchored)| json!({ "whole": whole, "anchored": anchored }));
                Ok(obj! { "fork" ?: fork, "rewind" ?: state.rewind, "head": state.head, "blocked" ?: state.blocked.map(|blocked| blocked.as_str()) })
            }),
            "forkHistory" => {
                let change = change();
                self.start(name, async move { adapter.fork_history(&id, change).await.map(history_json) });
            }
            "rewindHistory" => {
                let change = change();
                self.start(name, async move { adapter.rewind_history(&id, change).await.map(history_json) });
            }
            "getThreadGoal" => self.start(name, async move { adapter.get_thread_goal(&id, None).await.map(goal_json) }),
            "setThreadGoal" => self.start(name, async move {
                let goal = SetGoal { objective: string(&input, "objective").unwrap(), token_budget: budget(&input), ..Default::default() };
                adapter.set_thread_goal(&id, goal).await.map(goal_json)
            }),
            "updateThreadGoal" => self.start(name, async move {
                let status = input.str_prop("status").and_then(GoalStatus::from_name);
                let goal = UpdateGoal { status, objective: string(&input, "objective"), token_budget: budget(&input), ..Default::default() };
                adapter.update_thread_goal(&id, goal).await.map(goal_json)
            }),
            "watchThreadGoal" => {
                let watch = WatchGoal {
                    source_message_id: None,
                    is_current_session: None,
                    mode: input.str_prop("mode").map(|mode| match mode {
                        "replace" => GoalWatchMode::Replace,
                        "resume" => GoalWatchMode::Resume,
                        _ => GoalWatchMode::Observe,
                    }),
                    objective: string(&input, "objective").unwrap(),
                    token_budget: budget(&input),
                    workspace_override: None,
                    on_engine_event: Some(self.listen(name)),
                    on_approval_request: self.decide(&input),
                    abort_signal: Some(self.stop(name)),
                };
                self.start(name, async move { adapter.watch_thread_goal(&id, watch).await.map(goal_json) });
            }
            "clearThreadGoal" => self.start(name, async move {
                let (cleared, session) = adapter.clear_thread_goal(&id, ClearGoal::default()).await?;
                Ok(obj! { "cleared": cleared, "sessionId" ?: session })
            }),
            "askAside" => {
                let mut options = OmpAsideOptions::default();
                if let Some(given) = args.get(2) {
                    let deltas = Rc::<RefCell<Vec<String>>>::default();
                    self.deltas.borrow_mut().insert(name.to_owned(), deltas.clone());
                    options.record_id = string(given, "recordId");
                    options.on_delta = Some(Rc::new(move |delta| deltas.borrow_mut().push(delta.to_owned())));
                }
                self.start(name, async move { adapter.ask_aside(&id, input.as_str().unwrap(), options).await });
            }
            "steerSession" => self.start(name, async move { adapter.steer_session(&id, input.as_str().unwrap()).await.map(|()| Value::Null) }),
            "followUpSession" => self.start(name, async move { adapter.follow_up_session(&id, input.as_str().unwrap()).await.map(|()| Value::Null) }),
            "getContextUsage" => self
                .start(name, async move { adapter.get_context_usage(&id, None, input.bool_prop("passive") == Some(true)).await.map(|value| to_json!(value)) }),
            "listExternalSessions" => self.start(name, async move {
                let input = args.first().cloned().unwrap_or_default();
                adapter.list_external_sessions(input.str_prop("cwd"), input.f64_prop("limit").map(|limit| limit as usize)).await.map(|value| to_json!(value))
            }),
            "validateExternalSession" => {
                self.start(name, async move { adapter.validate_external_session(&id, input.str_prop("workspaceOverride")).await.map(|value| to_json!(value)) })
            }
            "getSpeedState" => self.start(name, async move {
                adapter.get_speed_state(session.as_deref(), input.str_prop("conversationKey")).await.map(|speed| speed.map_or(Value::Null, speed_json))
            }),
            "setSpeedState" => self.start(name, async move {
                let tier = SpeedTier::from_name(text(&input, "tier")).unwrap();
                let speed = SetSpeed { conversation_key: string(&input, "conversationKey"), tier, cancel: None, expected_model: None };
                Ok(match adapter.set_speed_state(session.as_deref(), speed).await? {
                    Ok(speed) => obj! { "ok": true, "state": speed_json(speed) },
                    Err(failure) => obj! { "ok": false, "error": failure.error, "detail" ?: failure.detail },
                })
            }),
            "getAccountQuota" => self.start(name, async move {
                let quota = adapter.get_account_quota(QuotaOptions::default()).await?;
                Ok(obj! { "revision": quota.revision, "snapshot": quota.snapshot, "proof" ?: quota.proof })
            }),
            _ => panic!("no method {method}"),
        }
    }

    fn extension(&self) -> Rc<FakeExtension> {
        self.extensions.borrow().last().unwrap().clone()
    }

    async fn step(&self, step: &Value) {
        let name = step.str_prop("as").unwrap_or_default();
        let session = step.str_prop("session").unwrap_or("s").to_owned();
        let adapter = self.adapter.clone();
        match text(step, "do") {
            "send" => {
                let input = self.message(name, &self.place(&step["input"]));
                self.start(name, async move {
                    let answer = adapter.send_user_message(&session, input).await?;
                    let scope = answer.segment.then_some("segment");
                    Ok(obj! { "text": answer.text, "finalTextScope" ?: scope, "sessionId" ?: answer.session_id, "usage" ?: answer.usage.map(|value| to_json!(value)) })
                });
            }
            "until" => {
                let (wanted, count) = (text(step, "kind"), step.f64_prop("count").unwrap_or(1.0) as usize);
                until(&format!("{}: {wanted}", self.script.scenario["name"]), || self.script.seen(wanted) >= count).await;
            }
            "emit" => {
                let frames = list(step, "frames");
                if kind(&frames[0]) == "$exit" { self.spawned.last().exit(1) } else { self.script.send(&self.spawned.last(), frames, "") }
            }
            "await" => self.finished(name).await,
            "abort" => self.stops.borrow()[name].abort(),
            "steer" => {
                let outcomes = Rc::<RefCell<Vec<Value>>>::default();
                self.outcomes.borrow_mut().insert(name.to_owned(), outcomes.clone());
                let input = SteerInput {
                    media: Vec::new(),
                    text: string(step, "text").unwrap(),
                    throw_on_error: step.prop("strict").is_some(),
                    on_outcome: Some(Rc::new(move |outcome, live| outcomes.borrow_mut().push(json!([outcome, live])))),
                    native_input: None,
                };
                self.start(name, async move { adapter.steer_active_turn(&session, input).await.map(Value::from) });
                self.finished(name).await;
            }
            "call" => {
                self.call(name, text(step, "method"), list(step, "args"));
                if step.bool_prop("wait") != Some(false) {
                    self.finished(name).await;
                }
            }
            "ask" => {
                let answer = self.extension().request(name, "approve", &step["payload"]);
                self.start(name, answer);
                if step.bool_prop("wait") != Some(false) {
                    self.finished(name).await;
                }
            }
            "withdraw" => self.extension().withdraw(name),
            "hang-up" => self.extension().pipe.destroy(),
            "config" => drop(self.dir.config(step["value"].clone())),
            "file" => drop(self.dir.write(text(step, "name"), text(step, "content").replace("$dir", &self.dir.text()))),
            "pause" => sleep(step.f64_prop("ms").unwrap() as u64).await,
            other => panic!("no step {other}"),
        }
    }

    fn files(&self) -> Vec<String> {
        fn walk(root: &std::path::Path, at: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                found.push(tb_js::re!(UUID, "g").replace_all(&name, "$$UUID"));
                if path.is_dir() {
                    walk(root, &path, found);
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.dir.0, &self.dir.0, &mut found);
        found.sort();
        found
    }
}

fn named<T>(map: &Named<T>, value: impl Fn(&T) -> Value) -> Value {
    Value::Object(map.borrow().iter().map(|(name, item)| (name.clone(), value(item))).collect::<Map<_, _>>())
}

/// Every process connects to the bridge named in its environment.
fn with_extension(spawn: SpawnFn, terminal_commands: Option<Vec<Value>>, extensions: Extensions, secrets: Rc<RefCell<Vec<(String, &'static str)>>>) -> SpawnFn {
    Rc::new(move |command, args, options| {
        let variable = |name: &str| options.env.as_ref().and_then(|env| env.get(name)).unwrap().to_owned();
        let (endpoint, token) = (variable("TAROBIRD_OMP_BRIDGE_ENDPOINT"), variable("TAROBIRD_OMP_BRIDGE_TOKEN"));
        secrets.borrow_mut().extend([(endpoint.clone(), "$endpoint"), (token.clone(), "$token")]);
        let (extensions, terminal_commands) = (extensions.clone(), terminal_commands.clone());
        tb_js::spawn(async move {
            let extension = FakeExtension::connect(endpoint, token, terminal_commands).await;
            extensions.borrow_mut().push(extension);
        });
        spawn(command, args, options)
    })
}

pub async fn play(scenario: &Value) -> Value {
    let dir = TempDir::new();
    let script = Rc::new(Script {
        scenario: scenario.clone(),
        folder: dir.text(),
        seen: RefCell::default(),
        prompt: RefCell::default(),
        state: RefCell::new(with(default_state(), scenario.prop("state").cloned().unwrap_or_else(|| json!({})))),
        entries: RefCell::new(scenario.prop("entries").cloned().unwrap_or_else(|| json!({ "entries": [], "leafId": null }))),
        files: RefCell::default(),
    });
    let process = script.clone();
    let (spawn, kill, spawned) = spawner(move |_| {
        let process = process.clone();
        let omp = FakeOmp::new(move |command, omp| process.on_command(command, omp));
        omp.ready();
        omp
    });
    let (extensions, secrets) = (Extensions::default(), Rc::<RefCell<Vec<(String, &'static str)>>>::default());
    let bridge = scenario.prop("bridge").is_some();
    let spawn: SpawnFn = if bridge { with_extension(spawn, scenario.arr_prop("bridge").cloned(), extensions.clone(), secrets.clone()) } else { spawn };
    let config = dir.config(scenario.prop("config").cloned().unwrap_or_else(|| json!({ "engine": "omp", "approvalMode": "bypass" })));
    let wanted = scenario.prop("options").cloned().unwrap_or_default();
    let directive = string(&wanted, "carriesHostDirectives");
    let mut settings = OmpRpcAdapterOptions {
        config_path: Some(config),
        child_env: [("OMP_CONFIG_DIR", dir.path("home/.omp"))].into_iter().collect(),
        spawn_fn: Some(spawn),
        kill_process_tree_fn: Some(kill),
        cancel_grace_ms: wanted.f64_prop("cancelGraceMs").map(|ms| ms as u64),
        inactivity_timeout_ms: wanted.f64_prop("inactivityTimeoutMs").map(|ms| Some(ms as u64)),
        ..options(&dir)
    };
    if bridge {
        settings.bridge_extension_path = Some(Some("/synthetic/omp-bridge-extension.js".into()));
        settings.open_bridge_fn = Some(Rc::new(|input| Box::pin(open_omp_bridge_endpoint(input))));
    }
    if let Some(directive) = directive {
        settings.carries_host_directives = Some(Rc::new(move |text| text.contains(&directive)));
    }
    let player = Player {
        extensions,
        script,
        adapter: OmpRpcAdapter::new(settings),
        spawned,
        approvals: Rc::default(),
        tool_calls: Rc::default(),
        registered: Rc::default(),
        events: Rc::default(),
        outcomes: Rc::default(),
        deltas: Rc::default(),
        results: Rc::default(),
        running: Rc::default(),
        stops: Rc::default(),
        dir,
    };
    for step in list(scenario, "steps") {
        player.step(step).await;
    }
    let pending = json!({ "native": player.adapter.has_pending_native_work(), "steering": player.adapter.supports_session_steering("s") });
    player.adapter.destroy().await.unwrap();
    sleep(5).await;

    let env = |env: &Vec<(String, String)>| Value::Object(env.iter().map(|(name, value)| (name.clone(), Value::from(value.as_str()))).collect());
    let started = &player.spawned;
    let starts: Vec<Value> = (0..started.count())
        .map(|index| json!({ "args": started.args.borrow()[index], "cwd": started.cwds.borrow()[index], "env": env(&started.envs.borrow()[index]) }))
        .collect();
    let without_id = |mut command: Value| {
        if !matches!(kind(&command), "extension_ui_response" | "host_tool_result") {
            command.as_object_mut().unwrap().shift_remove("id");
        }
        command
    };
    let commands: Vec<Value> = started.processes.borrow().iter().map(|omp| omp.received().into_iter().map(without_id).collect()).collect();
    // In the order of the recording, so that the same new ids get the same numbers.
    let out = json!({
        "starts": starts,
        "commands": commands,
        "bridges": player.extensions.borrow().iter().map(|extension| extension.received.borrow().clone().into()).collect::<Vec<Value>>(),
        "events": named(&player.events, |events| events.all().into()),
        "approvals": *player.approvals.borrow(),
        "toolCalls": *player.tool_calls.borrow(),
        "registered": *player.registered.borrow(),
        "outcomes": named(&player.outcomes, |outcomes| outcomes.borrow().clone().into()),
        "deltas": named(&player.deltas, |deltas| deltas.borrow().clone().into()),
        "results": named(&player.results, Value::clone),
        "pending": pending,
        "state": std::fs::read_to_string(player.dir.path("omp/state.json")).ok(),
        "files": player.files(),
    });
    let secrets = secrets.borrow().clone();
    Tidy { folder: player.dir.text(), secrets, known: RefCell::default() }.walk(&out)
}
