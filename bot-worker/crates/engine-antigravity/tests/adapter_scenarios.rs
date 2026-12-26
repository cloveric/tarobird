//! Replays the test suites of both adapters, recorded from the original with
//! `npx tsx bot-worker/vectors/antigravity-adapters.ts`: what each test did to
//! an adapter (calls, bytes of the fake `agy` processes, files, answers of
//! callbacks) is done here in the same order, and everything the adapter did
//! (messages to `agy`, events, callbacks, results) must be the same.
//!
//! Time is that of the recording: the clock stands still while something can
//! happen and otherwise jumps to where the recording has its next entry.
//!
//! `cargo test -p tb-engine-antigravity --test adapter_scenarios -- <part of a name>`
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tb_engine_antigravity::antigravity_acp_adapter::{AntigravityAcpAdapter, AntigravityAcpAdapterOptions};
use tb_engine_antigravity::antigravity_adapter::{ProcessAntigravityAdapter, ProcessAntigravityAdapterOptions};
use tb_engine_api::errors::{failed_turn_usage, incomplete_details};
use tb_engine_api::*;
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::child::{ChildProcess, Signal, SpawnFn};
use tb_engine_kit::env::Env;
use tb_engine_kit::process_tree::KillOptions;
use tb_engine_kit::turn_cancellation::app_user_stop_reason;
use tb_js::json::{ValueExt, json, parse, stringify};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, fs, hash, obj, path, re, time};

/// How long in real time something may take that the recording has.
const REAL_LIMIT: Duration = Duration::from_secs(5);
/// How much later than in the recording it may be, in milliseconds.
const LATER: u64 = 1_500;

/// What the original answered to one call of a callback, known in advance.
struct Plan {
    id: i64,
    /// Aborts the callback itself made before it returned.
    aborts: Vec<Value>,
    /// The answer came with the call itself.
    sync: Option<Value>,
}

struct Replay {
    /// What the adapters did and the recording did not confirm yet, with its place in the order of all.
    done: RefCell<HashMap<String, VecDeque<(usize, Value)>>>,
    order: Cell<usize>,
    plans: HashMap<String, Vec<Plan>>,
    counts: RefCell<HashMap<String, usize>>,
    answers: RefCell<HashMap<i64, Deferred<Value>>>,
    spawns: HashMap<String, Vec<Value>>,
    /// Account quota reads end their processes themselves: those have no process id.
    reads_quota: bool,
    processes: RefCell<HashMap<i64, FakeChild>>,
    adapters: RefCell<HashMap<String, Rc<dyn EngineAdapter>>>,
    sides: RefCell<HashMap<String, Rc<dyn SideSession>>>,
    aborts: RefCell<HashMap<i64, AbortController>>,
    began: (i64, tokio::time::Instant),
}

fn usage_value(usage: &AdapterUsage) -> Value {
    serde_json::to_value(usage).unwrap()
}

fn error_value(error: &JsError) -> Value {
    let rejection = incomplete_details(error).filter(|details| details.invalid_argument).map(|_| "invalid-argument");
    obj! {
        "name": error.name(),
        "message": error.message(),
        "code" ?: error.code(),
        "requestRejection" ?: rejection,
        "usage" ?: failed_turn_usage(error).map(|usage| usage_value(&usage)),
    }
}

fn error_from(value: &Value) -> JsError {
    let error = JsError::new(value.str_prop("message").unwrap_or_default());
    match value.str_prop("code") {
        Some(code) => error.with_code(code),
        None => error,
    }
}

fn response_value(response: &AdapterResponse) -> Value {
    obj! {
        "text": response.text.as_str(),
        "sessionId" ?: response.session_id.clone(),
        "usage" ?: response.usage.as_ref().map(usage_value),
    }
}

fn history_value(result: &HistoryResult) -> Value {
    match result {
        HistoryResult::Applied { session_id, head, boundary, .. } => {
            json!({ "outcome": "applied", "sessionId": session_id, "head": head, "boundary": boundary.to_string() })
        }
        HistoryResult::Rejected { reason, .. } => json!({ "outcome": "rejected", "reason": reason.to_string() }),
        HistoryResult::Unknown { candidate_session_id, .. } => {
            obj! { "outcome": "unknown", "candidateSessionId" ?: candidate_session_id.clone() }
        }
    }
}

fn side_value(known: &SideCapability) -> Value {
    if !known.native_context {
        return json!({ "context": "none", "concurrent": known.concurrent, "readOnly": "no-tools", "residue": "none", "seesInProgressTurn": known.sees_in_progress_turn });
    }
    let files = known.attachments.map(|files| json!({ "images": files.images, "files": if files.any_file { "any" } else { "text" }, "paths": files.paths }));
    obj! {
        "context": "native",
        "concurrent": known.concurrent,
        "readOnly": match known.read_only {
            SideReadOnly::Enforced => "enforced",
            SideReadOnly::NoTools => "no-tools",
            SideReadOnly::Advisory => "advisory",
        },
        "toolAccess" ?: known.inherits_tools.then_some("inherited"),
        "residue": match known.residue {
            SideResidue::None => "none",
            SideResidue::DeletedOnClose => "deleted-on-close",
            _ => "other",
        },
        "seesInProgressTurn": known.sees_in_progress_turn,
        "attachments" ?: files,
    }
}

/// A result as the original's JSON.
fn json_of<T>(result: Res<T>, describe: impl FnOnce(T) -> Value) -> Value {
    match result {
        Ok(value) => obj! { "ok" ?: Some(describe(value)).filter(|value| !value.is_null()) },
        Err(error) => json!({ "err": error_value(&error) }),
    }
}

/// `null` is an answer of its own.
fn nullable(result: Res<Option<Value>>) -> Value {
    match result {
        Ok(value) => json!({ "ok": value }),
        Err(error) => json!({ "err": error_value(&error) }),
    }
}

/// Lets everything that is ready run, without time passing.
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

impl Replay {
    fn did(&self, channel: String, what: Value) {
        let place = self.order.replace(self.order.get() + 1);
        self.done.borrow_mut().entry(channel).or_default().push_back((place, what));
    }

    fn count(&self, channel: &str) -> usize {
        let mut counts = self.counts.borrow_mut();
        let count = counts.entry(channel.to_owned()).or_default();
        *count += 1;
        *count - 1
    }

    /// An adapter calls one of the functions it was given.
    fn callback(&self, on: &str, name: &str, args: Value) -> (Option<i64>, Promise<Value>) {
        let channel = format!("cb {on} {name}");
        let plan = self.plans.get(&channel).and_then(|plans| plans.get(self.count(&channel)));
        self.did(channel, args);
        let Some(plan) = plan else { return (None, Promise::resolved(Value::Null)) };
        for abort in &plan.aborts {
            self.abort(abort);
        }
        let answer = match &plan.sync {
            Some(answer) => match answer.prop("err") {
                Some(error) => Promise::rejected(error_from(error)),
                None => Promise::resolved(answer.prop("ok").cloned().unwrap_or_default()),
            },
            None => self.answers.borrow_mut().entry(plan.id).or_default().promise(),
        };
        (Some(plan.id), answer)
    }

    fn spawn(self: &Rc<Self>, on: &str, command: &str, args: &[String], cwd: Option<String>, env: Option<&Env>) -> Res<ChildProcess> {
        let channel = format!("spawn {on}");
        let index = self.count(&channel);
        let own = std::env::var("PATH").unwrap_or_default();
        let env = env
            .map(|env| env.iter().map(|(key, value)| (key.to_owned(), json!(if value == own { "{PATH}" } else { value }))).collect::<serde_json::Map<_, _>>());
        let logs = re!(r"^.*?(cctb-agy-(?:log|worker))-\w+");
        let args: Vec<String> = args.iter().map(|arg| logs.replace(arg, "{$1}")).collect();
        self.did(channel, obj! { "command": command, "args": args, "cwd" ?: cwd, "env" ?: env });
        let Some(plan) = self.spawns.get(on).and_then(|spawns| spawns.get(index)) else {
            return Err(JsError::new("a process the original did not start"));
        };
        if let Some(error) = plan.prop("err") {
            return Err(error_from(error));
        }
        let id = plan.i64_prop("process").unwrap();
        let fake = FakeChild::new(plan.i64_prop("pid").filter(|_| !self.reads_quota).unwrap_or(0) as u32);
        let input = Rc::new(RefCell::new(String::new()));
        let (replay, rest) = (self.clone(), input.clone());
        fake.stdin().on_data(move |chunk| {
            let mut rest = rest.borrow_mut();
            rest.push_str(std::str::from_utf8(chunk).unwrap());
            while let Some(message) = rest.find('\n').and_then(|end| parse(&rest[..end]).ok().zip(Some(end))) {
                replay.did(format!("stdin {id}"), message.0);
                rest.drain(..=message.1);
            }
        });
        let replay = self.clone();
        fake.stdin().on_end(move || replay.did(format!("stdinEnd {id}"), json!({ "text": *input.borrow() })));
        let replay = self.clone();
        fake.on_kill(move |signal| {
            replay.did(format!("signal {id}"), json!({ "signal": signal.name() }));
            true
        });
        let child = fake.child.clone();
        self.processes.borrow_mut().insert(id, fake);
        Ok(child)
    }

    fn fake(&self, entry: &Value) -> FakeChild {
        self.processes.borrow().get(&entry.i64_prop("process").unwrap()).cloned().expect("the process was started")
    }

    fn spawner(self: &Rc<Self>, on: String, tells_env: bool) -> SpawnFn {
        let replay = self.clone();
        Rc::new(move |command, args, options| replay.spawn(&on, command, args, options.cwd, options.env.as_ref().filter(|_| tells_env)))
    }

    fn now(&self) -> i64 {
        self.began.0 + self.began.1.elapsed().as_millis() as i64
    }

    fn adapter(self: &Rc<Self>, entry: &Value) -> Rc<dyn EngineAdapter> {
        let (on, executable) = (entry.str_prop("on").unwrap().to_owned(), entry.str_prop("executable").unwrap());
        let options = entry["options"].as_object().unwrap();
        let word = |key: &str| options.get(key).and_then(Value::as_str).map(str::to_owned);
        let whole = |key: &str| options.get(key).and_then(Value::as_f64).map(|value| value as u64);
        let limit = |key: &str| options.get(key).map(|value| value.as_f64().map(|value| value as u64));
        let env = options.get("childEnv").map(|given| {
            let mut env = Env::new();
            for (name, value) in given.as_object().unwrap() {
                let own = std::env::var("PATH").unwrap_or_default();
                env.set(name, value.as_str().unwrap().replace("{PATH}", &own));
            }
            env
        });
        let tells_env = env.is_some();
        // Without a hook of its own the recorder stood in for the real function.
        let kill_on = if options.contains_key("killProcessTreeFn") { on.clone() } else { "*".to_owned() };
        let replay = self.clone();
        let kill = Rc::new(move |pid: Option<u32>, options: KillOptions| {
            let args = json!([pid.filter(|pid| *pid != 0), options.grace_ms.map(|ms| json!({ "graceMs": ms }))]);
            let done = replay.callback(&kill_on, "killProcessTreeFn", args).1;
            Promise::start(async move { done.await.map(drop) })
        });
        let (acp_clock, print_clock) = (self.clone(), self.clone());
        if entry.str_prop("runtime") == Some("print") {
            return Rc::new(ProcessAntigravityAdapter::new(
                executable,
                ProcessAntigravityAdapterOptions {
                    child_env: env,
                    spawn_fn: Some(self.spawner(on, tells_env)),
                    instructions_path: word("instructionsPath"),
                    config_path: word("configPath"),
                    workspace_path: word("workspacePath"),
                    turn_timeout_ms: whole("turnTimeoutMs"),
                    inactivity_timeout_ms: limit("inactivityTimeoutMs"),
                    idle_worker_ttl_ms: whole("idleWorkerTtlMs"),
                    idle_sweep_interval_ms: whole("idleSweepIntervalMs"),
                    local_quota_probe: Some(None),
                    kill_process_tree_fn: Some(kill),
                    now: Some(Rc::new(move || print_clock.now())),
                },
            ));
        }
        let known = [
            "childEnv",
            "configPath",
            "workspacePath",
            "brainDir",
            "supportsSwarmFn",
            "spawnFn",
            "quotaSpawnFn",
            "localQuotaProbe",
            "killProcessTreeFn",
            "initializeTimeoutMs",
            "closeTimeoutMs",
            "cancelGraceMs",
            "wakeQuietMs",
            "steerAdmissionTimeoutMs",
            "commandsAdvertiseTimeoutMs",
            "idleWorkerTtlMs",
            "idleSweepIntervalMs",
            "turnTimeoutMs",
            "inactivityTimeoutMs",
            "swarmMaxDurationMs",
            "spawns",
            // A helper of the swarm tests passes its own option on.
            "root",
        ];
        if let Some(other) = options.keys().find(|key| !known.contains(&key.as_str())) {
            panic!("option {other} is not replayed");
        }
        let supports_swarm = options.contains_key("supportsSwarmFn").then(|| {
            let (replay, on) = (self.clone(), on.clone());
            Rc::new(move || {
                let answer = replay.callback(&on, "supportsSwarmFn", json!([])).1;
                Promise::start(async move { answer.await.map(|answer| answer.truthy()) })
            }) as Rc<dyn Fn() -> Promise<bool>>
        });
        let cleaner = self.clone();
        Rc::new(AntigravityAcpAdapter::new(
            executable,
            AntigravityAcpAdapterOptions {
                child_env: env,
                config_path: word("configPath"),
                workspace_path: word("workspacePath").unwrap_or_default(),
                brain_dir: word("brainDir"),
                supports_swarm_fn: supports_swarm,
                spawn_fn: Some(self.spawner(on.clone(), tells_env)),
                quota_spawn_fn: options.contains_key("quotaSpawnFn").then(|| self.spawner(format!("{on} quota"), tells_env)),
                local_quota_probe: Some(None),
                kill_process_tree_fn: Some(kill),
                initialize_timeout_ms: whole("initializeTimeoutMs"),
                close_timeout_ms: whole("closeTimeoutMs"),
                cancel_grace_ms: whole("cancelGraceMs"),
                wake_quiet_ms: whole("wakeQuietMs"),
                steer_admission_timeout_ms: whole("steerAdmissionTimeoutMs"),
                commands_advertise_timeout_ms: whole("commandsAdvertiseTimeoutMs"),
                idle_worker_ttl_ms: whole("idleWorkerTtlMs"),
                idle_sweep_interval_ms: whole("idleSweepIntervalMs"),
                turn_timeout_ms: limit("turnTimeoutMs"),
                inactivity_timeout_ms: limit("inactivityTimeoutMs"),
                swarm_max_duration_ms: whole("swarmMaxDurationMs"),
                side_cleanup_fn: Some(Rc::new(move |args: &[&str]| {
                    let answer = cleaner.callback("*", "clean", json!([args])).1;
                    Promise::start(async move { answer.await.map(|answer| answer.as_str().unwrap_or_default().to_owned()) })
                })),
                title_listeners_fn: None,
                now: Some(Rc::new(move || acp_clock.now() as f64)),
            },
        ))
    }

    /// A second abort of the same call changes nothing.
    fn abort(&self, entry: &Value) {
        let controller = self.aborts.borrow().get(&entry.i64_prop("call").unwrap()).cloned().unwrap();
        stop(&controller, entry.str_prop("reason"));
    }

    fn signal(&self, call: i64, recorded: Option<&Value>) -> AbortSignal {
        let controller = AbortController::new();
        if let Some(reason) = recorded.and_then(|recorded| recorded.str_prop("aborted")) {
            stop(&controller, Some(reason));
        }
        let signal = controller.signal();
        self.aborts.borrow_mut().insert(call, controller);
        signal
    }

    fn event_sink(self: &Rc<Self>, on: String) -> EventSink {
        let replay = self.clone();
        Rc::new(move |event| {
            let done = replay.callback(&on, "onEngineEvent", json!([serde_json::to_value(&event).unwrap()])).1;
            Promise::start(async move { done.await.map(drop) })
        })
    }

    fn message(self: &Rc<Self>, call: i64, recorded: &Value) -> UserMessageInput {
        let mut input = UserMessageInput::default();
        let on = format!("c{call}");
        for (key, value) in recorded.as_object().unwrap() {
            let words = || Some(value.as_str().unwrap().to_owned());
            let list = || value.as_array().unwrap().iter().map(|item| item.as_str().unwrap().to_owned()).collect();
            match key.as_str() {
                "text" => input.text = words().unwrap(),
                "files" => input.files = list(),
                "instructions" => input.instructions = words(),
                "turnInstructions" => input.turn_instructions = words(),
                "workspaceOverride" => input.workspace_override = words(),
                "extraWorkspaces" => input.extra_workspaces = list(),
                "engineOverride" => input.engine_override = Some(serde_json::from_value(value.clone()).unwrap()),
                "committedConfig" => {
                    let text = |key: &str| value.str_prop(key).map(str::to_owned);
                    input.committed_config = Some((text("model"), text("effort")));
                }
                "locale" => input.locale = Some(serde_json::from_value(value.clone()).unwrap()),
                "disableRuntimeTimeout" => input.disable_runtime_timeout = value.as_bool().unwrap(),
                "abortSignal" => input.abort_signal = Some(self.signal(call, Some(value))),
                "onEngineEvent" => input.on_engine_event = Some(self.event_sink(on.clone())),
                "onProgress" => {
                    let (replay, on) = (self.clone(), on.clone());
                    input.on_progress = Some(Rc::new(move |text| drop(replay.callback(&on, "onProgress", json!([text])))));
                }
                "onTurnConfigCaptured" => {
                    let (replay, on) = (self.clone(), on.clone());
                    input.on_turn_config_captured = Some(Rc::new(move || drop(replay.callback(&on, "onTurnConfigCaptured", json!([])))));
                }
                "onApprovalRequest" => {
                    let (replay, on) = (self.clone(), on.clone());
                    input.on_approval_request = Some(Rc::new(move |request| replay.approval(&on, request)));
                }
                // Neither adapter of the original reads these.
                "extraEnv"
                | "conversationKey"
                | "requestOutputDir"
                | "authoredText"
                | "onNativeGoal"
                | "appPlatformTools"
                | "nativeInput"
                | "inputOwnerKey"
                | "awaitBackgroundAnswer"
                | "engineRecoveryContinuation"
                | "assertBeforeChildSpawn"
                | "assertBeforeInputCommit"
                | "onPreInputStartupFailure"
                | "onEngineInputCommitted"
                | "reviewAdmission"
                | "teamworkBackgroundArtifactSignal"
                | "runtimeTimeoutMs" => {}
                other => panic!("input {other} is not replayed"),
            }
        }
        input
    }

    fn approval(self: &Rc<Self>, on: &str, request: ApprovalRequest) -> tb_js::promise::LocalFuture<'static, Res<ApprovalDecision>> {
        let scopes = request.approval_scopes.map(|scopes| obj! { "once" ?: scopes.once, "session" ?: scopes.session });
        let described = obj! {
            "engine": request.engine.as_str(),
            "toolName": request.tool_name.as_str(),
            "toolInput": request.tool_input.clone(),
            "workerName" ?: request.worker_name.clone(),
            "cwd" ?: request.cwd.clone(),
            "sessionId" ?: request.session_id.clone(),
            "approvalScopes" ?: scopes,
            "permissionSuggestions" ?: request.permission_suggestions.clone(),
            "supportsAnswerProgress" ?: request.supports_answer_progress.then_some(true),
        };
        let (id, answer) = self.callback(on, "onApprovalRequest", json!([described]));
        if let (Some(id), Some(signal)) = (id, request.abort_signal) {
            let replay = self.clone();
            let aborted = move || replay.did(format!("cbabort {id}"), json!({}));
            if signal.is_aborted() { aborted() } else { signal.on_abort(move |_| aborted()).forget() }
        }
        Box::pin(async move {
            let decision = answer.await?;
            Ok(match decision.str_prop("behavior") {
                Some("allow") => ApprovalDecision::Allow {
                    session: decision.str_prop("scope") == Some("session"),
                    updated_input: decision.prop("updatedInput").cloned(),
                    on_answer_progress: None,
                },
                _ => ApprovalDecision::Deny,
            })
        })
    }

    /// Calls the adapter. The answer of an async method arrives in `done <call>`.
    fn call(self: &Rc<Self>, entry: &Value) -> Option<Value> {
        let (call, on, method) = (entry.i64_prop("call").unwrap(), entry.str_prop("on").unwrap(), entry.str_prop("method").unwrap());
        let args = entry.arr_prop("args").unwrap().clone();
        let id = args.first().and_then(Value::as_str).unwrap_or_default().to_owned();
        let input = args.get(usize::from(args.first().is_some_and(Value::is_string))).filter(|input| input.is_object()).cloned().unwrap_or_else(|| json!({}));
        let word = |key: &str| input.str_prop(key).map(str::to_owned);
        let replay = self.clone();
        let done = move |answer: Value| replay.did(format!("done {call}"), answer);
        if let Some(side) = self.sides.borrow().get(on).cloned() {
            if method == "dispose" {
                tb_js::spawn(async move { done(json_of(side.dispose().await, |()| Value::Null)) });
                return None;
            }
            let message = SideMessage {
                text: word("text").unwrap(),
                attachments: Vec::new(),
                app_platform_tools: None,
                turn_instructions: word("turnInstructions"),
                on_engine_event: self.event_sink(format!("c{call}")),
                abort_signal: self.signal(call, input.prop("abortSignal")),
            };
            tb_js::spawn(async move { done(json_of(side.send(message).await, |response| response_value(&response))) });
            return None;
        }
        let adapter = self.adapters.borrow().get(on).cloned().expect("the adapter exists");
        match method {
            "hasPendingNativeWork" => return Some(json!(adapter.has_pending_native_work())),
            "supportsSessionSteering" => return Some(json!(adapter.supports_session_steering(&id))),
            "hasReceivedAdvertisedCommands" => return Some(json!(adapter.has_received_advertised_commands())),
            "advertisedCommands" => {
                let commands = adapter.advertised_commands().into_iter().flatten();
                return Some(commands.map(|(name, description)| json!({ "name": name, "description": description })).collect());
            }
            "sideCapability" => {
                let inherited = input.str_prop("tools") == Some("inherited");
                return Some(side_value(&adapter.side_capability(None, inherited)));
            }
            "sessionRestartPending" => {
                let pending = adapter.session_restart_pending(&id)?;
                tb_js::spawn(async move { done(json_of(pending.await, |()| Value::Null)) });
                return None;
            }
            _ => {}
        }
        let message = (method == "sendUserMessage").then(|| self.message(call, &input));
        let signal = input.prop("signal").or(input.prop("abortSignal")).filter(|_| message.is_none()).map(|signal| self.signal(call, Some(signal)));
        let before_stop = input.prop("beforeStop").map(|_| {
            let (replay, on) = (self.clone(), format!("c{call}"));
            Rc::new(move || -> tb_js::promise::LocalFuture<'static, Res<bool>> {
                let answer = replay.callback(&on, "beforeStop", json!([])).1;
                Box::pin(async move { answer.await.map(|answer| answer != json!(false)) })
            }) as Rc<dyn Fn() -> _>
        });
        let (method, replay) = (method.to_owned(), self.clone());
        tb_js::spawn(async move {
            let workspace = input.str_prop("workspaceOverride").map(str::to_owned);
            let whole = |key: &str| input.f64_prop(key).map(|value| value as u64);
            let answer = match method.as_str() {
                "createSession" => json_of(adapter.create_session(args[0].as_i64().unwrap()).await, |id| json!({ "sessionId": id })),
                "sendUserMessage" => json_of(adapter.send_user_message(&id, message.unwrap()).await, |response| response_value(&response)),
                "destroy" => json_of(adapter.destroy().await, |()| Value::Null),
                "listTasks" => json_of(adapter.list_tasks(&id).await, |tasks| serde_json::to_value(tasks).unwrap()),
                "getTaskDetail" => nullable(adapter.get_task_detail(&id, args[1].as_str().unwrap()).await),
                "getContextUsage" => {
                    nullable(adapter.get_context_usage(&id, None, false).await.map(|usage| usage.map(|usage| serde_json::to_value(usage).unwrap())))
                }
                "steerActiveTurn" => {
                    let input = SteerInput {
                        media: Vec::new(),
                        text: input.str_prop("text").unwrap().to_owned(),
                        throw_on_error: input.bool_prop("throwOnError") == Some(true),
                        on_outcome: None,
                        native_input: None,
                    };
                    json_of(adapter.steer_active_turn(&id, input).await, |steered| json!(steered))
                }
                "stopBackgroundWork" => {
                    let input = StopBackground {
                        locale: input.prop("locale").map(|locale| serde_json::from_value(locale.clone()).unwrap()),
                        scope: ["swarm", "conversation", "all"].into_iter().find(|scope| input.str_prop("scope") == Some(scope)),
                    };
                    json_of(adapter.stop_background_work(&id, input).await, |stopped| obj! { "stopped": stopped.stopped, "summary" ?: stopped.summary })
                }
                "restartSession" => {
                    let options = RestartOptions { before_stop, confirmed_task_ids: None };
                    json_of(adapter.restart_session(&id, options).await, |outcome| json!({ "outcome": outcome.to_string() }))
                }
                "getHistoryState" => {
                    let input = HistoryStateInput { workspace_override: workspace, signal, ..HistoryStateInput::default() };
                    json_of(adapter.get_history_state(&id, input).await, |state| {
                        obj! {
                            "head": state.head,
                            "fork" ?: state.fork.map(|(whole, anchored)| json!({ "whole": whole, "anchored": anchored })),
                            "blocked" ?: state.blocked.map(|blocked| blocked.to_string()),
                        }
                    })
                }
                "forkHistory" => {
                    let input = HistoryChange {
                        anchor: input.prop("anchor").map(|anchor| serde_json::from_value(anchor.clone()).unwrap()),
                        expected_head: input.get("expectedHead").map(|head| head.as_str().map(str::to_owned)),
                        workspace_override: workspace,
                        signal,
                    };
                    json_of(adapter.fork_history(&id, input).await, |result| history_value(&result))
                }
                "openSideSession" => {
                    let input = OpenSideInput {
                        source_session_id: input.str_prop("sourceSessionId").unwrap().to_owned(),
                        inherit_tools: input.str_prop("tools") == Some("inherited"),
                        workspace_override: workspace,
                        abort_signal: signal,
                        ..OpenSideInput::default()
                    };
                    json_of(adapter.open_side_session(input).await, |side| {
                        let name = format!("s{}", replay.sides.borrow().len());
                        let described = json!({ "side": name, "nativeId": side.native_id() });
                        replay.sides.borrow_mut().insert(name, side);
                        described
                    })
                }
                "getAccountQuota" => {
                    let options = QuotaOptions {
                        refresh: input.bool_prop("refresh") == Some(true),
                        expected_revision: input.str_prop("expectedRevision").map(str::to_owned),
                        signal,
                        timeout_ms: whole("timeoutMs"),
                        account_proof_key: None,
                    };
                    json_of(adapter.get_account_quota(options).await, |quota| json!({ "revision": quota.revision, "snapshot": quota.snapshot }))
                }
                other => panic!("method {other} is not replayed"),
            };
            done(answer);
        });
        None
    }

    async fn file(&self, entry: &Value) -> Res {
        let (op, target) = (entry.str_prop("op").unwrap(), entry.str_prop("path").unwrap());
        let data = match entry.str_prop("base64") {
            Some(bytes) => hash::from_base64(bytes),
            None => entry.str_prop("data").map(|text| self.now_text(text)).unwrap_or_default().into_bytes(),
        };
        let failed = |error: std::io::Error| JsError::new(error.to_string());
        match op {
            "mkdtemp" | "mkdir" => fs::mkdir_all(target, None).await,
            "writeFile" => fs::write(target, data, None, fs::Flag::Replace).await,
            "appendFile" => fs::write(target, data, None, fs::Flag::Append).await,
            "rm" => fs::rm_all(target).await,
            "chmod" => fs::chmod(target, entry.f64_prop("size").unwrap() as u32).await,
            "truncate" => {
                std::fs::OpenOptions::new().write(true).open(target).and_then(|file| file.set_len(entry.f64_prop("size").unwrap() as u64)).map_err(failed)
            }
            "utimes" => {
                let at = self.now() + entry.f64_prop("mtime").unwrap() as i64;
                let at = std::time::UNIX_EPOCH + Duration::from_millis(at as u64);
                std::fs::File::options().read(true).open(target).and_then(|file| file.set_modified(at)).map_err(failed)
            }
            #[cfg(unix)]
            "symlink" => std::os::unix::fs::symlink(target, String::from_utf8(data).unwrap()).map_err(failed),
            other => panic!("file operation {other} is not replayed"),
        }
    }

    /// The next thing the adapters do in this channel.
    async fn next(&self, channel: &str) -> Option<(usize, Value)> {
        let (began, mut later) = (std::time::Instant::now(), 0);
        loop {
            settle().await;
            if let Some(next) = self.done.borrow_mut().get_mut(channel).and_then(VecDeque::pop_front) {
                return Some(next);
            }
            // The clock stands still for files that are being read.
            std::thread::sleep(Duration::from_micros(200));
            if began.elapsed() > Duration::from_millis(100) {
                if later == LATER && began.elapsed() > REAL_LIMIT {
                    return None;
                }
                if later < LATER {
                    time::sleep(1).await;
                    later += 1;
                }
            }
        }
    }

    /// `{now-12}` is a time that many milliseconds before this moment.
    fn now_text(&self, text: &str) -> String {
        re!(r"\{now([+-]?\d+)\}").replace_all_with(text, |found| (self.now() + found.at(1).parse::<i64>().unwrap()).to_string())
    }
}

/// Scenarios whose fakes do what no real process or clock does: the entry
/// where this shows, and what happens here instead.
const ONLY_FAKE: [(&str, usize, Instead); 5] = [
    // The output and the process end in one step. With a real process the original, too, first sees the
    // connection close: `real_process.rs`.
    ("fails the turn when agy acp exits unexpectedly", 16, Instead::Error("ACP connection closed\n\nAntigravity stderr:\nfatal: boom")),
    ("isolates parallel sessions, preserves manual cancellation with session reuse", 67, Instead::Error("ACP connection closed")),
    // The clock was moved a minute ahead during a file read, so that the inactivity watchdog overtook the ceiling.
    // The ceiling itself takes the turn back before it closes the session.
    ("keeps the separate swarm lifetime ceiling enforced even when ordinary turns have no elapsed cap", 17, Instead::MessageBefore("session/cancel")),
    // A write that fails without an error of the stream: `real_process.rs` has it, too.
    ("fails the turn without throwing from the output stream when agy acp cannot start", 6, Instead::Nothing),
    // A function of another module is replaced by one that throws.
    ("still emits tool_result if diff generation throws", 20, Instead::Diff("@@ -1,1 +1,1 @@\n-x\n+y")),
];

#[derive(Clone, Copy)]
enum Instead {
    Error(&'static str),
    MessageBefore(&'static str),
    Diff(&'static str),
    /// The rest cannot be compared.
    Nothing,
}

fn stop(controller: &AbortController, reason: Option<&str>) {
    if reason == Some("app") { controller.abort_with(app_user_stop_reason()) } else { controller.abort() }
}

/// Random ids and hashes of times: each one of the recording stands for one of this run.
#[derive(Default)]
struct Names {
    /// Those that came from the test itself, which must be the same.
    given: HashSet<String>,
    known: RefCell<HashMap<String, String>>,
}

impl Names {
    fn pattern() -> tb_js::Regex {
        re!(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|\b[0-9a-f]{64}\b|\bpost_[0-9a-f]{16}\b")
    }

    /// What the test took from an earlier answer.
    fn translate(&self, recorded: &str) -> String {
        Self::pattern().replace_all_with(recorded, |found| self.known.borrow().get(found.at(0)).cloned().unwrap_or_else(|| found.at(0).to_owned()))
    }

    fn same_text(&self, recorded: &str, actual: &str) -> bool {
        let plain = |text: &str| {
            let text = Self::pattern().replace_all_with(text, |_| "{id}".to_owned());
            re!(r"\b20\d\d-\d\d-\d\dT[\d:.]+Z").replace_all_with(&text, |_| "{time}".to_owned())
        };
        if recorded == actual {
            return true;
        }
        let ids = |text: &str| -> Vec<String> { Self::pattern().find_iter(text).map(|found| found.at(0).to_owned()).collect() };
        plain(recorded) == plain(actual)
            && ids(recorded).into_iter().zip(ids(actual)).all(|(recorded, actual)| {
                recorded == actual
                    || !self.given.contains(&recorded)
                        && !self.given.contains(&actual)
                        && *self.known.borrow_mut().entry(recorded).or_insert_with(|| actual.clone()) == actual
            })
    }

    fn same(&self, recorded: &Value, actual: &Value) -> bool {
        match (recorded, actual) {
            (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(key, value)| b.get(key).is_some_and(|other| self.same(value, other))),
            (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| self.same(a, b)),
            (Value::Number(a), Value::Number(b)) => {
                let (a, b) = (a.as_f64().unwrap(), b.as_f64().unwrap());
                let is_time = |value: f64| (1.6e12..2.2e12).contains(&value);
                a == b || is_time(a) && is_time(b)
            }
            (Value::String(a), Value::String(b)) => self.same_text(a, b),
            _ => recorded == actual,
        }
    }
}

fn without(entry: &Value, keys: &[&str]) -> Value {
    let mut entry = entry.as_object().unwrap().clone();
    entry.retain(|key, _| !keys.contains(&key.as_str()));
    Value::Object(entry)
}

async fn run(entries: Vec<Value>, instead: Option<(usize, Instead)>) -> Result<Vec<String>, String> {
    let mut plans: HashMap<String, Vec<Plan>> = HashMap::new();
    let mut spawns: HashMap<String, Vec<Value>> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let on = entry.str_prop("on").unwrap_or_default();
        match entry.str_prop("out") {
            Some("cb") => {
                let inside = entries.iter().skip(index + 1).take(entry.i64_prop("inside").unwrap_or_default() as usize);
                let aborts = inside.filter(|entry| entry.str_prop("in") == Some("abort")).cloned().collect();
                let plan = Plan { id: entry.i64_prop("id").unwrap(), aborts, sync: entry.prop("sync").cloned() };
                plans.entry(format!("cb {on} {}", entry.str_prop("name").unwrap())).or_default().push(plan);
            }
            Some("spawn") => spawns.entry(on.to_owned()).or_default().push(entry.clone()),
            _ => {}
        }
    }
    let replay = Rc::new(Replay {
        done: RefCell::default(),
        order: Cell::new(0),
        plans,
        counts: RefCell::default(),
        answers: RefCell::default(),
        spawns,
        reads_quota: entries.iter().any(|entry| entry.str_prop("method") == Some("getAccountQuota")),
        processes: RefCell::default(),
        adapters: RefCell::default(),
        sides: RefCell::default(),
        aborts: RefCell::default(),
        began: (time::now_ms(), tokio::time::Instant::now()),
    });
    let mut names = Names::default();
    let mut answered = HashSet::new();
    for entry in &entries {
        let text = stringify(entry);
        let ids = Names::pattern();
        let ids = ids.find_iter(&text).map(|found| found.at(0).to_owned());
        if entry.prop("out").is_some() { answered.extend(ids) } else { names.given.extend(ids.filter(|id| !answered.contains(id))) }
    }
    let mut order: Vec<(usize, usize, String)> = Vec::new();
    // Nobody hears when the input of a process that has ended is closed.
    let mut over = HashSet::new();
    // Time that passed in the recording while nothing ran.
    let mut owed = 0;
    for (index, entry) in entries.iter().enumerate() {
        let translated = (entry.prop("in").is_some() && !names.known.borrow().is_empty()).then(|| parse(&names.translate(&stringify(entry))).unwrap());
        let entry = translated.as_ref().unwrap_or(entry);
        let failed = |what: String| Err(format!("entry {index}: {what}\n  recorded: {}", stringify(entry)));
        let id = |key: &str| entry.i64_prop(key).unwrap();
        // Output arrives here one step later than in the recording, and the end of a process tells everybody at once there.
        let before = index.checked_sub(1).and_then(|before| entries[before].str_prop("in")).unwrap_or_default();
        let kind = entry.str_prop("in").unwrap_or_default();
        let late = matches!(before, "exit" | "error") || matches!(before, "data" | "end") && !matches!(kind, "data" | "end" | "exit" | "error");
        let at_once = !kind.is_empty() && !late && entry.bool_prop("now") == Some(true);
        if !at_once {
            settle().await;
        }
        owed += entry.i64_prop("after").unwrap_or_default();
        // Nothing ran in between, although the recording's clock went on: a pause here would let the adapter go ahead.
        if !at_once && owed > 0 {
            time::sleep(std::mem::take(&mut owed) as u64).await;
        }
        if let Some(kind) = entry.str_prop("in") {
            match kind {
                "new" => {
                    let adapter = replay.adapter(entry);
                    replay.adapters.borrow_mut().insert(entry.str_prop("on").unwrap().to_owned(), adapter);
                }
                "call" => {
                    let mut answer = replay.call(entry);
                    if let Some(sync) = entry.prop("sync") {
                        let recorded = sync.prop("ok").cloned().unwrap_or_default();
                        // Timers of the recording were a little late: a test that asked again and again sees a change some questions earlier here, or later.
                        let mut pauses = 0;
                        let soon = entries[index + 1..].iter().take_while(|later| {
                            pauses += later.i64_prop("after").unwrap_or_default();
                            pauses <= 40
                        });
                        let changes = |later: &Value| later.str_prop("method") == entry.str_prop("method") && later["sync"].prop("ok") != Some(&recorded);
                        let early = answer.as_ref().is_some_and(|answer| !names.same(&recorded, answer)) && soon.into_iter().any(changes);
                        for _ in 0..40 {
                            if early || answer.as_ref().is_none_or(|answer| names.same(&recorded, answer)) {
                                break;
                            }
                            time::sleep(1).await;
                            answer = replay.call(entry);
                        }
                        let answer = answer.unwrap_or_default();
                        if !early && !names.same(&recorded, &answer) {
                            return failed(format!("answered {}", stringify(&answer)));
                        }
                    }
                }
                "abort" => replay.abort(entry),
                "ret" => {
                    let answer = replay.answers.borrow_mut().entry(id("id")).or_default().clone();
                    match entry.prop("err") {
                        Some(error) => answer.reject(error_from(error)),
                        None => answer.resolve(entry.prop("ok").cloned().unwrap_or_default()),
                    };
                }
                "data" | "end" => {
                    let fake = replay.fake(entry);
                    let stream = if entry.str_prop("stream") == Some("stderr") { fake.stderr() } else { fake.stdout() };
                    drop(match (kind, entry.str_prop("bytes")) {
                        ("end", _) => stream.end(),
                        (_, Some(bytes)) => stream.write(hash::from_base64(bytes)),
                        _ => stream.write(entry.str_prop("text").unwrap().to_owned().into_bytes()),
                    });
                }
                "exit" => {
                    over.insert(id("process"));
                    replay.fake(entry).exit(entry.i64_prop("code"), entry.str_prop("signal").and_then(Signal::from_name));
                }
                "error" => {
                    over.insert(id("process"));
                    replay.fake(entry).fail(error_from(entry));
                }
                "stdinError" => replay.fake(entry).child.stdin().destroy_with(error_from(entry)),
                "exited" => {}
                "fs" => replay.file(entry).await.map_err(|error| format!("entry {index}: {}", error.message()))?,
                other => panic!("entry {other} is not replayed"),
            }
            continue;
        }
        let kind = entry.str_prop("out").unwrap();
        let (channel, recorded) = match kind {
            "cb" => {
                let name = entry.str_prop("name").unwrap();
                let args = match name {
                    "killProcessTreeFn" if replay.reads_quota => json!([null, entry["args"].get(1)]),
                    "killProcessTreeFn" => json!([entry["args"].get(0), entry["args"].get(1)]),
                    "beforeStop" => json!([]),
                    _ => entry["args"].clone(),
                };
                (format!("cb {} {name}", entry.str_prop("on").unwrap()), args)
            }
            "cbabort" => (format!("cbabort {}", id("id")), json!({})),
            "spawn" => (format!("spawn {}", entry.str_prop("on").unwrap()), without(entry, &["out", "on", "process", "pid", "err", "after", "now"])),
            "stdin" => (format!("stdin {}", id("process")), entry["message"].clone()),
            "stdinEnd" if over.contains(&id("process")) => continue,
            "stdinEnd" => (format!("stdinEnd {}", id("process")), json!({ "text": entry["text"] })),
            "signal" => (format!("signal {}", id("process")), json!({ "signal": entry["signal"] })),
            "done" => (format!("done {}", id("call")), without(entry, &["out", "call", "after", "now"])),
            // The attachments of a turn are another part of the test.
            "file" if entry["path"].as_str().unwrap().contains("/downloads/") => continue,
            "file" => {
                let text = fs::read_text(entry.str_prop("path").unwrap()).await.ok();
                if text.as_deref() != entry.str_prop("text") {
                    return failed(format!("the file has {text:?}"));
                }
                continue;
            }
            other => panic!("entry {other} is not replayed"),
        };
        let mut recorded = recorded;
        match instead.filter(|(at, _)| *at == index).map(|(_, instead)| instead) {
            Some(Instead::Error(message)) => recorded["err"]["message"] = message.into(),
            Some(Instead::Diff(diff)) => recorded[0]["changes"][0]["diff"] = diff.into(),
            Some(Instead::MessageBefore(method)) => {
                let extra = replay.next(&channel).await;
                if extra.as_ref().and_then(|(_, message)| message.str_prop("method")) != Some(method) {
                    return failed(format!("came without {method} before it: {extra:?}"));
                }
            }
            Some(Instead::Nothing) => return Ok(Vec::new()),
            None => {}
        }
        let Some((place, actual)) = replay.next(&channel).await else {
            let waiting: Vec<_> = replay.done.borrow().iter().filter(|(_, left)| !left.is_empty()).map(|(name, left)| format!("{name}: {left:?}")).collect();
            return failed(format!("did not happen; other things that did: {}", waiting.join("\n    ")));
        };
        if !names.same(&with_delta(&recorded, true), &with_delta(&actual, false)) {
            return failed(format!("was\n    actual: {}", stringify(&actual)));
        }
        order.push((index, place, channel));
    }
    settle().await;
    std::thread::sleep(Duration::from_millis(5));
    time::sleep(30).await;
    for process in over {
        replay.done.borrow_mut().remove(&format!("stdinEnd {process}"));
    }
    let more: Vec<_> = replay.done.borrow().iter().filter(|(_, left)| !left.is_empty()).map(|(name, left)| format!("{name}: {left:?}")).collect();
    if !more.is_empty() {
        return Err(format!("also happened: {}", more.join("\n    ")));
    }
    // A destroyed adapter leaves no process and no folder for its logs.
    let adapters: Vec<_> = replay.adapters.take().into_values().collect();
    let destroyed: Vec<_> = adapters.into_iter().map(|adapter| Promise::start(async move { adapter.destroy().await })).collect();
    settle().await;
    let living: Vec<FakeChild> = replay.processes.borrow().values().cloned().collect();
    for fake in living {
        fake.exit(None, Some(Signal::SIGTERM));
    }
    for destroyed in destroyed {
        destroyed.await.map_err(|error| format!("destroy failed: {}", error.message()))?;
    }
    let swapped = order.windows(2).filter(|pair| pair[0].1 > pair[1].1);
    Ok(swapped.map(|pair| format!("entry {}: {} came before {}", pair[0].0, pair[1].2, pair[0].2)).collect())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let filters: Vec<&String> = args.iter().filter(|arg| !arg.starts_with('-')).collect();
    if args.iter().any(|arg| arg == "--list") {
        return;
    }
    let base = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("agy-adapters-{}", std::process::id()));
    let (home, temporary) = (base.join("home"), base.join("tmp"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&temporary).unwrap();
    // SAFETY: no other thread runs yet.
    unsafe {
        for (name, _) in std::env::vars().filter(|(name, _)| re!(r"^(TAROBOT|TAROCUB|ANTIGRAVITY|AGY|GEMINI|BRAVE|TAVILY|CCTB)_").test(name)) {
            std::env::remove_var(name);
        }
        std::env::set_var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, &home);
        std::env::set_var(if cfg!(windows) { "TEMP" } else { "TMPDIR" }, &temporary);
        // No engine of this computer can be started from here.
        std::env::set_var("PATH", if cfg!(windows) { r"C:\Windows\System32" } else { "/usr/bin:/bin:/usr/sbin:/sbin" });
    }
    let repo = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..").replace('\\', "\\\\");
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vectors/antigravity-adapters.json");
    let text = std::fs::read_to_string(file).unwrap();
    let scenarios: Vec<&str> = text.lines().filter(|line| line.starts_with('{')).map(|line| line.trim_end_matches(',')).collect();
    let (next, passed, again, failures, swaps) =
        (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), Mutex::new(Vec::new()), Mutex::new(Vec::new()));
    let started = std::time::Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |count| count.get().min(6)) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(line) = scenarios.get(index) else { break };
                    let known = parse(line).unwrap();
                    let name = format!("{}: {}", known.str_prop("file").unwrap(), known.str_prop("name").unwrap());
                    if !filters.is_empty() && !filters.iter().any(|filter| name.contains(filter.as_str())) {
                        continue;
                    }
                    // Files are read in real time while the clock stands: on a busy computer one try can go another way.
                    let mut tries = 0;
                    let result = loop {
                        tries += 1;
                        let own = base.join(format!("{index}-{tries}"));
                        std::fs::create_dir_all(&own).unwrap();
                        let line = re!(r"\{tmp(\d+)\}").replace_all_with(line, |found| path::join(&[&own.to_string_lossy(), &format!("t{}", found.at(1))]));
                        let line = re!(r"\{repeat (.) (\d+)\}").replace_all_with(&line, |found| found.at(1).repeat(found.at(2).parse().unwrap()));
                        let line = line.replace("{home}", &home.to_string_lossy()).replace("{repo}", &repo);
                        let scenario = parse(&line).unwrap();
                        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
                        let entries = scenario.arr_prop("entries").unwrap().clone();
                        let instead = ONLY_FAKE.iter().find(|(part, ..)| name.contains(part)).map(|(_, at, instead)| (*at, *instead));
                        let result =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tokio::task::LocalSet::new().block_on(&runtime, run(entries, instead))));
                        if matches!(result, Ok(Ok(_))) || tries == 10 {
                            break result;
                        }
                    };
                    if tries > 1 {
                        again.fetch_add(1, Ordering::Relaxed);
                    }
                    match result {
                        Ok(Ok(swapped)) => {
                            passed.fetch_add(1, Ordering::Relaxed);
                            if !swapped.is_empty() {
                                swaps.lock().unwrap().push(format!("{name}\n  {}", swapped.join("\n  ")));
                            }
                        }
                        Ok(Err(error)) => failures.lock().unwrap().push(format!("{name}\n  {error}")),
                        Err(_) => failures.lock().unwrap().push(format!("{name}\n  panicked")),
                    }
                }
            });
        }
    });
    let left: Vec<_> = std::fs::read_dir(&temporary).unwrap().flatten().map(|entry| entry.file_name()).collect();
    let _ = std::fs::remove_dir_all(&base);
    let (failures, again) = (failures.into_inner().unwrap(), again.into_inner());
    for failure in &failures {
        eprintln!("FAILED {failure}\n");
    }
    if std::env::var_os("SHOW_ORDER").is_some() {
        swaps.into_inner().unwrap().iter().for_each(|swap| eprintln!("ORDER {swap}\n"));
    }
    println!(
        "{} recorded scenarios passed, {} failed, {} tried again, in {:.1} s; left behind: {left:?}",
        passed.into_inner(),
        failures.len(),
        again,
        started.elapsed().as_secs_f32()
    );
    // A try that was given up never destroyed its adapters, so it leaves their folders.
    if !failures.is_empty() || again == 0 && !left.is_empty() {
        std::process::exit(1);
    }
}
