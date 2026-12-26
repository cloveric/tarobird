//! Plays one recorded adapter: everything that went into the original goes into
//! the Rust adapter in the same order and at the same time, and everything that
//! came out must come out again.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant as RealInstant};

use tb_engine_api::*;
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::task_input::bind_task_event_sink;
use tb_engine_kit::turn_cancellation::{app_user_stop_reason, teamwork_stop_reason};
use tb_engine_kit::{Env, Platform, Signal};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, json, spawn};
use tb_media::native_search_mcp::{NativeSearchMcpPlan, NativeSearchMcpPlanner};

use super::Pace;
use super::compare::Names;
use super::convert::{self, object, plain, some};
use crate::history::{ClaudeHistoryHelperOutcome, ClaudeHistoryMessage, ClaudeHistoryReply, MessageType};
use crate::stream_adapter::testing::TestWorker;
use crate::stream_adapter::{ClaudeStreamAdapter, ClaudeStreamAdapterOptions, HistoryHelper};
use crate::{clock, kill};

/// How long a real wait (file access on a busy computer) may take.
const PATIENCE: Duration = Duration::from_secs(4);

enum Outcome {
    Value(Option<Value>),
    Throw(JsError),
    Pending(Promise<Option<Value>>),
}

pub struct Stage {
    root: String,
    fake: bool,
    pace: Pace,
    /// Inputs given to pipes and processes, and how many of them arrived.
    given: Cell<usize>,
    arrived: Rc<Cell<usize>>,
    listening: RefCell<Vec<usize>>,
    steps: Vec<Value>,
    names: Names,
    /// What each output channel must deliver: `(step, value)`.
    expected: HashMap<String, Vec<(usize, Value)>>,
    counts: RefCell<HashMap<String, usize>>,
    /// Outputs of each step that have not come yet.
    left: RefCell<Vec<usize>>,
    position: Cell<usize>,
    /// The step whose time has come.
    reached: Cell<usize>,
    destroyed: Cell<bool>,
    problems: RefCell<Vec<String>>,
    pending: RefCell<HashMap<u64, Deferred<Option<Value>>>>,
    kills: RefCell<Vec<Deferred<()>>>,
    signals: RefCell<HashMap<u64, AbortController>>,
    sinks: RefCell<HashMap<u64, EventSink>>,
    children: RefCell<Vec<FakeChild>>,
    sessions: RefCell<HashMap<u64, Rc<dyn SideSession>>>,
    workers: RefCell<HashMap<u64, TestWorker>>,
    activity: RefCell<HashMap<u64, Rc<dyn Fn()>>>,
    env: Env,
}

fn id(value: &Value) -> Option<u64> {
    value.get("$fn")?.as_u64()
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn is_true(value: &Value, key: &str) -> bool {
    value.get(key) == Some(&Value::Bool(true))
}

fn channel(step: &Value) -> Option<String> {
    let number = |key: &str| step[key].as_u64().unwrap();
    Some(match step.get("o")?.as_str()? {
        "cb" => format!("cb:{}", number("id")),
        "in" => format!("in:{}", number("c")),
        "end" => format!("end:{}", number("c")),
        "ret" => format!("ret:{}", number("n")),
        "sig" => format!("sig:{}", number("n")),
        other => other.to_owned(),
    })
}

fn outputs(step: &Value) -> Vec<Value> {
    let pick = |keys: &[&str]| Value::Object(keys.iter().filter_map(|key| Some(((*key).to_owned(), step.get(*key)?.clone()))).collect());
    match step["o"].as_str().unwrap() {
        "cb" => vec![step["a"].clone()],
        "in" => step["s"].as_str().unwrap().split_inclusive('\n').map(|line| json!(line)).collect(),
        "ret" => vec![pick(&["v", "x"])],
        "spawn" => vec![pick(&["command", "args", "cwd", "env"])],
        "kill" => vec![step["grace"].clone()],
        _ => vec![Value::Null],
    }
}

impl Stage {
    pub fn new(case: &Value, root: String, pace: Pace) -> Rc<Self> {
        let steps = case["steps"].as_array().unwrap().clone();
        let mut expected: HashMap<String, Vec<(usize, Value)>> = HashMap::new();
        let mut left = vec![0; steps.len()];
        for (index, step) in steps.iter().enumerate() {
            if let Some(channel) = channel(step) {
                let values = outputs(step);
                left[index] = values.len();
                expected.entry(channel).or_default().extend(values.into_iter().map(|value| (index, value)));
            }
        }
        let fake = is_true(case, "fake");
        let mut stage = Self {
            root,
            fake,
            pace,
            given: Cell::new(0),
            arrived: Rc::default(),
            listening: RefCell::default(),
            steps,
            names: Names::new(if fake { 2 } else { 2_000 }),
            expected,
            counts: RefCell::default(),
            left: RefCell::new(left),
            position: Cell::new(0),
            reached: Cell::new(0),
            destroyed: Cell::new(false),
            problems: RefCell::default(),
            pending: RefCell::default(),
            kills: RefCell::default(),
            signals: RefCell::default(),
            sinks: RefCell::default(),
            children: RefCell::default(),
            sessions: RefCell::default(),
            workers: RefCell::default(),
            activity: RefCell::default(),
            env: Env::new(),
        };
        let options = &case["options"];
        let mut env = Env::new();
        if options.get("childEnv").is_none() || is_true(options, "inherits") {
            env.set("PATH", "/usr/bin:/bin");
            env.set("HOME", stage.text("$HOME"));
        }
        for (name, value) in options.get("childEnv").and_then(Value::as_object).into_iter().flatten() {
            env.set(name, stage.text(value.as_str().unwrap()));
        }
        stage.env = env;
        Rc::new(stage)
    }

    pub fn problems(&self) -> Vec<String> {
        self.problems.borrow().clone()
    }

    fn problem(&self, text: String) {
        let step = self.position.get();
        self.problems.borrow_mut().push(format!("at step {step}: {text}"));
    }

    // Text between the recording and this run.

    fn text(&self, recorded: &str) -> String {
        let text = self.names.input(recorded).replace("$TMP/", &format!("{}/", self.root)).replace("$HOME", &format!("{}/owner", self.root));
        text.replace("$REPO", &std::env::current_dir().unwrap().to_string_lossy())
    }

    fn value(&self, recorded: &Value) -> Value {
        match recorded {
            Value::String(text) => Value::String(self.text(text)),
            Value::Array(items) => Value::Array(items.iter().map(|item| self.value(item)).collect()),
            Value::Object(entries) => Value::Object(entries.iter().map(|(key, value)| (key.clone(), self.value(value))).collect()),
            other => other.clone(),
        }
    }

    fn clean(&self, value: Value) -> Value {
        match value {
            Value::String(text) => {
                let temp = std::env::temp_dir();
                let temp = temp.to_string_lossy();
                let text = text.replace(&format!("{}/owner", self.root), "$HOME").replace(&format!("{}/", self.root), "$TMP/");
                let text = text.replace(&format!("{}/", temp.trim_end_matches('/')), "$TMP/");
                // The isolated answer follows Node's temp directory. When
                // TMPDIR is unset on macOS, only that generated path uses
                // /tmp; literal /tmp paths in the chat must stay unchanged.
                let text = if text.contains("tarobird-answer-") {
                    text.replace(&format!("{}/tarobird-answer-", tb_js::path::tmp()), "$TMP/tarobird-answer-")
                } else {
                    text
                };
                Value::String(text.replace(&*std::env::current_dir().unwrap().to_string_lossy(), "$REPO"))
            }
            Value::Array(items) => Value::Array(items.into_iter().map(|item| self.clean(item)).collect()),
            Value::Object(entries) => Value::Object(entries.into_iter().map(|(key, value)| (key, self.clean(value))).collect()),
            other => other,
        }
    }

    // Outputs.

    fn seen(&self, channel: &str, actual: Value) -> Option<&Value> {
        let index = {
            let mut counts = self.counts.borrow_mut();
            let count = counts.entry(channel.to_owned()).or_default();
            *count += 1;
            *count - 1
        };
        let actual = self.clean(actual);
        let Some((step, recorded)) = self.expected.get(channel).and_then(|expected| expected.get(index)) else {
            // Some of the original's tests end before the adapter does.
            if self.steps[self.position.get()..].iter().any(|step| step.get("i").is_some_and(|kind| kind != "killed")) || self.destroyed.get() {
                self.problem(format!("unexpected {channel}: {actual}"));
            }
            return None;
        };
        if let Some(difference) = self.names.difference(channel, recorded, &actual) {
            self.problem(format!("step {step}: {difference}"));
        }
        // An answer that comes before the input it answered in the recording. Inputs of
        // one turn of the event loop can overtake answers that only wait for microtasks.
        let now = self.reached.get();
        let kinds = ["call", "stdout", "stderr", "abort", "ret"];
        let later = (now + 1..*step).find(|index| {
            let input = &self.steps[*index];
            let kind = input["i"].as_str();
            (kinds.iter().any(|name| kind == Some(name)) || kind == Some("child") && input["ev"] != "spawn")
                && (now + 1..=*index).any(|index| self.steps[index].get("q").is_none())
        });
        if let Some(input) = later {
            self.problem(format!("{channel} of step {step} came before input {input}: {actual}"));
        }
        self.left.borrow_mut()[*step] -= 1;
        self.steps.get(*step)
    }

    /// The number of the recorded call that comes next on a channel.
    fn upcoming(&self, channel: &str) -> Option<u64> {
        let index = self.counts.borrow().get(channel).copied().unwrap_or(0);
        let (step, _) = self.expected.get(channel)?.get(index)?;
        self.steps[*step]["n"].as_u64()
    }

    fn missing(&self, end: usize) -> Option<usize> {
        self.left.borrow()[..end].iter().position(|left| *left > 0)
    }

    fn invoke(self: &Rc<Self>, id: u64, args: Value, signal: Option<&AbortSignal>) -> Outcome {
        let Some(step) = self.seen(&format!("cb:{id}"), args) else { return Outcome::Value(None) };
        let n = step["n"].as_u64().unwrap();
        if let Some(signal) = signal.filter(|signal| !signal.is_aborted()) {
            let stage = self.clone();
            let aborted = move |_: &JsError| {
                stage.seen(&format!("sig:{n}"), Value::Null);
            };
            signal.on_abort(aborted).forget();
        }
        if let Some(error) = step.get("x") {
            return Outcome::Throw(self.error(error));
        }
        if is_true(step, "p") {
            return Outcome::Pending(self.pending.borrow_mut().entry(n).or_default().promise());
        }
        Outcome::Value(step.get("r").map(|value| self.value(value)))
    }

    fn error(&self, recorded: &Value) -> JsError {
        let recorded = &recorded["$error"];
        let message = self.text(recorded["message"].as_str().unwrap());
        let error = match recorded["name"].as_str().unwrap() {
            "Error" => JsError::new(message),
            name => JsError::class(Box::leak(Box::new([&*Box::leak(name.to_owned().into_boxed_str())])), message),
        };
        match text_of(recorded, "code") {
            Some(code) => error.with_code(code),
            None => error,
        }
    }

    // What the adapter is given.

    fn signal(&self, recorded: Option<&Value>) -> Option<AbortSignal> {
        let recorded = recorded?;
        let id = recorded.get("$signal")?.as_u64()?;
        let mut signals = self.signals.borrow_mut();
        let known = signals.contains_key(&id);
        let controller = signals.entry(id).or_default();
        if let Some(reason) = text_of(recorded, "aborted").filter(|_| !known) {
            abort(controller, reason);
        }
        Some(controller.signal())
    }

    fn sink(self: &Rc<Self>, recorded: Option<&Value>) -> Option<EventSink> {
        let recorded = recorded?;
        let id = id(recorded)?;
        if let Some(known) = self.sinks.borrow().get(&id) {
            return Some(known.clone());
        }
        let stage = self.clone();
        let sink: EventSink = Rc::new(move |event| match stage.invoke(id, json!([plain(&event)]), None) {
            Outcome::Value(_) => Promise::resolved(()),
            Outcome::Throw(error) => Promise::rejected(error),
            Outcome::Pending(result) => Promise::start(async move { result.await.map(drop) }),
        });
        let sink = match text_of(recorded, "source") {
            Some(source) => bind_task_event_sink(sink, Some(source)),
            None => sink,
        };
        self.sinks.borrow_mut().insert(id, sink.clone());
        Some(sink)
    }

    /// `() => void` that may throw.
    fn check(self: &Rc<Self>, recorded: Option<&Value>) -> Option<Rc<dyn Fn() -> Res>> {
        let (id, stage) = (id(recorded?)?, self.clone());
        Some(Rc::new(move || match stage.invoke(id, json!([]), None) {
            Outcome::Throw(error) => Err(error),
            _ => Ok(()),
        }))
    }

    fn notice(self: &Rc<Self>, recorded: Option<&Value>) -> Option<Rc<dyn Fn()>> {
        let (id, stage) = (id(recorded?)?, self.clone());
        Some(Rc::new(move || drop(stage.invoke(id, json!([]), None))))
    }

    fn native_input(self: &Rc<Self>, recorded: Option<&Value>) -> Option<NativeInputObserver> {
        let recorded = recorded?;
        let (id, stage) = (id(&recorded["onProgress"])?, self.clone());
        Some(NativeInputObserver {
            id: self.text(text_of(recorded, "id")?),
            on_progress: Rc::new(move |progress| drop(stage.invoke(id, json!([plain(&progress)]), None))),
        })
    }

    fn approvals(self: &Rc<Self>, recorded: Option<&Value>) -> Option<ApprovalHandler> {
        let (id, stage) = (id(recorded?)?, self.clone());
        Some(Rc::new(move |request| {
            let args = json!([object([
                ("engine", Some(plain(&request.engine))),
                ("toolName", Some(json!(request.tool_name))),
                ("toolInput", Some(request.tool_input.clone())),
                ("workerName", some(&request.worker_name)),
                ("cwd", some(&request.cwd)),
                ("sessionId", some(&request.session_id)),
                ("permissionSuggestions", some(&request.permission_suggestions)),
                ("approvalScopes", request.approval_scopes.map(|scopes| object([("once", some(&scopes.once)), ("session", some(&scopes.session))]))),
                ("supportsAnswerProgress", convert::flag(request.supports_answer_progress)),
                ("abortSignal", request.abort_signal.as_ref().map(|signal| json!({ "$signal": signal.is_aborted() }))),
            ])]);
            let outcome = stage.invoke(id, args, request.abort_signal.as_ref());
            let stage = stage.clone();
            Box::pin(async move {
                let decision = match outcome {
                    Outcome::Value(value) => value,
                    Outcome::Throw(error) => return Err(error),
                    Outcome::Pending(result) => result.await?,
                };
                let decision = decision.unwrap_or_default();
                if text_of(&decision, "behavior") != Some("allow") {
                    return Ok(text_of(&decision, "message").map_or(ApprovalDecision::Deny, |words| ApprovalDecision::DenyWith(words.to_owned())));
                }
                let progress = decision.get("onAnswerProgress").and_then(self::id).map(|id| {
                    let report: Rc<dyn Fn(AnswerProgress)> = Rc::new(move |progress: AnswerProgress| {
                        drop(stage.invoke(id, json!([object([("phase", Some(plain(&progress.phase))), ("toolName", some(&progress.tool_name))])]), None));
                    });
                    report
                });
                Ok(ApprovalDecision::Allow {
                    session: text_of(&decision, "scope") == Some("session"),
                    updated_input: decision.get("updatedInput").cloned(),
                    on_answer_progress: progress,
                })
            })
        }))
    }

    fn tools(self: &Rc<Self>, recorded: Option<&Value>) -> Option<AppPlatformTools> {
        let recorded = recorded?;
        let (call, stage) = (id(&recorded["call"])?, self.clone());
        let string = |key: &str| text_of(recorded, key).map(|text| self.text(text));
        Some(AppPlatformTools {
            background_artifact_signal: self.signal(recorded.get("backgroundArtifactSignal")),
            codex_background_artifacts: None,
            definitions: Rc::new(serde_json::from_value(recorded["definitions"].clone()).unwrap()),
            instructions: string("instructions").unwrap_or_default(),
            turn_instructions: string("turnInstructions"),
            execution_instructions: string("executionInstructions"),
            is_registered: Rc::new(|_| panic!("Claude never asks for a registration")),
            for_session: None,
            register: Rc::new(|_| panic!("Claude never registers")),
            call: Rc::new(move |request| {
                let args = json!([object([
                    ("name", Some(json!(request.name))),
                    ("arguments", Some(request.arguments.clone())),
                    ("callId", Some(json!(request.call_id))),
                    ("sessionId", Some(json!(request.session_id))),
                    ("abortSignal", Some(json!({ "$signal": request.abort_signal.is_aborted() }))),
                    ("onActivity", request.on_activity.as_ref().map(|_| json!({ "$fn": 0 }))),
                ])]);
                let n = stage.upcoming(&format!("cb:{call}"));
                if let Some((n, report)) = n.zip(request.on_activity.clone()) {
                    stage.activity.borrow_mut().insert(n, report);
                }
                let outcome = stage.invoke(call, args, Some(&request.abort_signal));
                Box::pin(async move {
                    let result = match outcome {
                        Outcome::Value(value) => value,
                        Outcome::Throw(error) => return Err(error),
                        Outcome::Pending(result) => result.await?,
                    };
                    let result = result.unwrap_or_default();
                    Ok(ToolCallResult { text: text_of(&result, "text").unwrap_or_default().to_owned(), is_error: is_true(&result, "isError") })
                })
            }),
        })
    }

    fn message(self: &Rc<Self>, recorded: &Value) -> UserMessageInput {
        let string = |key: &str| text_of(recorded, key).map(|text| self.text(text));
        let strings = |key: &str| recorded.get(key).and_then(Value::as_array).into_iter().flatten().map(|item| self.text(item.as_str().unwrap())).collect();
        let progress = recorded.get("onProgress").and_then(id).map(|id| {
            let stage = self.clone();
            let report: Rc<dyn Fn(&str)> = Rc::new(move |text| drop(stage.invoke(id, json!([text]), None)));
            report
        });
        let goal = recorded.get("onNativeGoal").and_then(id).map(|id| {
            let stage = self.clone();
            let report: Rc<dyn Fn(Value)> = Rc::new(move |update| drop(stage.invoke(id, json!([update]), None)));
            report
        });
        let failure = recorded.get("onPreInputStartupFailure").and_then(id).map(|id| {
            let stage = self.clone();
            let report: Rc<dyn Fn(&JsError) -> Res> = Rc::new(move |error| match stage.invoke(id, json!([convert::error(error)]), None) {
                Outcome::Throw(error) => Err(error),
                _ => Ok(()),
            });
            report
        });
        UserMessageInput {
            input_owner_key: string("inputOwnerKey"),
            native_review_admission: text_of(recorded, "reviewAdmission") == Some("native"),
            native_input: self.native_input(recorded.get("nativeInput")),
            text: string("text").unwrap_or_default(),
            authored_text: string("authoredText"),
            files: strings("files"),
            locale: text_of(recorded, "locale").and_then(Locale::from_name),
            instructions: string("instructions"),
            turn_instructions: string("turnInstructions"),
            await_background_answer: is_true(recorded, "awaitBackgroundAnswer"),
            app_platform_tools: self.tools(recorded.get("appPlatformTools")),
            on_progress: progress,
            on_approval_request: self.approvals(recorded.get("onApprovalRequest")),
            on_engine_event: self.sink(recorded.get("onEngineEvent")),
            on_native_goal: goal,
            request_output_dir: string("requestOutputDir"),
            workspace_override: string("workspaceOverride"),
            extra_workspaces: strings("extraWorkspaces"),
            extra_env: recorded
                .get("extraEnv")
                .and_then(Value::as_object)
                .map(|env| env.iter().map(|(name, value)| (name.clone(), self.text(value.as_str().unwrap()))).collect()),
            abort_signal: self.signal(recorded.get("abortSignal")),
            disable_runtime_timeout: is_true(recorded, "disableRuntimeTimeout"),
            engine_recovery_continuation: is_true(recorded, "engineRecoveryContinuation"),
            assert_before_child_spawn: self.check(recorded.get("assertBeforeChildSpawn")),
            assert_before_input_commit: self.check(recorded.get("assertBeforeInputCommit")),
            on_pre_input_startup_failure: failure,
            on_engine_input_committed: self.notice(recorded.get("onEngineInputCommitted")),
            engine_override: recorded.get("engineOverride").map(|value| serde_json::from_value(value.clone()).unwrap()),
            on_turn_config_captured: self.notice(recorded.get("onTurnConfigCaptured")),
            conversation_key: string("conversationKey"),
            ..UserMessageInput::default()
        }
    }

    pub fn adapter(self: &Rc<Self>, options: &Value) -> ClaudeStreamAdapter {
        let string = |key: &str| text_of(options, key).map(|text| self.text(text));
        let number = |key: &str| options.get(key).and_then(Value::as_i64);
        let defaults = ClaudeStreamAdapterOptions::default();
        let spawned = self.clone();
        let search = options.get("nativeSearchMcp").and_then(id).map(|id| {
            let stage = self.clone();
            let plan: NativeSearchMcpPlanner = Rc::new(move || {
                let Outcome::Value(Some(plan)) = stage.invoke(id, json!([]), None) else { return None };
                let strings = |key: &str| plan[key].as_array().unwrap().iter().map(|item| item.as_str().unwrap().to_owned()).collect();
                Some(NativeSearchMcpPlan {
                    name: plan["name"].as_str()?.to_owned(),
                    command: plan["command"].as_str()?.to_owned(),
                    args: strings("args"),
                    env_keys: strings("envKeys"),
                    process_env: plan["processEnv"].as_object()?.iter().map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned())).collect(),
                })
            });
            plan
        });
        let usage_late_ms = self.steps.iter().rev().find_map(|step| step.get("late")?.as_u64()).unwrap_or(defaults.usage_late_ms);
        ClaudeStreamAdapter::new(
            string("executable").unwrap(),
            ClaudeStreamAdapterOptions {
                child_env: Some(self.env.clone()),
                spawn: Rc::new(move |command, args, options| spawned.spawn(command, args, options.cwd, options.env.unwrap_or_default())),
                instructions_path: string("instructionsPath"),
                config_path: string("configPath"),
                recovery_state_path: string("recoveryStatePath"),
                usage_state_path: string("usageStatePath"),
                workspace_path: string("workspacePath"),
                engine_home_path: string("engineHomePath"),
                idle_worker_ttl_ms: number("idleWorkerTtlMs").unwrap_or(defaults.idle_worker_ttl_ms),
                idle_sweep_interval_ms: number("idleSweepIntervalMs").map_or(defaults.idle_sweep_interval_ms, |ms| ms as u64),
                turn_inactivity_timeout_ms: match options.get("turnInactivityTimeoutMs") {
                    Some(Value::Null) => None,
                    Some(ms) => ms.as_u64().filter(|ms| *ms > 0),
                    None => defaults.turn_inactivity_timeout_ms,
                },
                background_task_max_age_ms: number("backgroundTaskMaxAgeMs").unwrap_or(defaults.background_task_max_age_ms),
                background_task_silent_suppress_ms: number("backgroundTaskSilentSuppressMs").unwrap_or(defaults.background_task_silent_suppress_ms),
                task_notification_start_grace_ms: number("taskNotificationStartGraceMs").unwrap_or(defaults.task_notification_start_grace_ms),
                disallowed_tools: options.get("disallowedTools").map(|tools| serde_json::from_value(tools.clone()).unwrap()).unwrap_or_default(),
                enable_chrome_integration: is_true(options, "enableChromeIntegration"),
                native_search_mcp: search,
                history_helper: self.history_helper(options.get("historyHelper")),
                platform: if text_of(options, "platform") == Some("win32") { Platform::Win32 } else { defaults.platform },
                usage_late_ms,
            },
        )
    }

    fn history_helper(self: &Rc<Self>, recorded: Option<&Value>) -> HistoryHelper {
        let Some(id) = recorded.and_then(id) else { return HistoryHelper::None };
        let stage = self.clone();
        HistoryHelper::Custom(Rc::new(move |request, env, signal| {
            let args = json!([
                request.to_value(),
                object([("env", Some(stage.env_delta(&env))), ("signal", signal.as_ref().map(|signal| json!({ "$signal": signal.is_aborted() })))]),
            ]);
            let outcome = stage.invoke(id, args, signal.as_ref());
            Promise::start(async move {
                let answer = match outcome {
                    Outcome::Value(value) => value,
                    Outcome::Throw(error) => return Err(error),
                    Outcome::Pending(result) => result.await?,
                };
                let answer = answer.unwrap_or_default();
                let detail = text_of(&answer, "detail").unwrap_or_default().to_owned();
                let reply = &answer["reply"];
                Ok(match text_of(&answer, "kind") {
                    Some("reply") if is_true(reply, "ok") => ClaudeHistoryHelperOutcome::Reply(ClaudeHistoryReply::Ok {
                        session_id: text_of(reply, "sessionId").unwrap().to_owned(),
                        messages: reply.get("messages").and_then(Value::as_array).map(|messages| {
                            let kind = |name: &str| match name {
                                "user" => MessageType::User,
                                "assistant" => MessageType::Assistant,
                                _ => MessageType::System,
                            };
                            messages
                                .iter()
                                .map(|item| ClaudeHistoryMessage {
                                    uuid: text_of(item, "uuid").unwrap().to_owned(),
                                    kind: kind(text_of(item, "type").unwrap()),
                                })
                                .collect()
                        }),
                        has_conversation_messages: reply.get("hasConversationMessages").and_then(Value::as_bool),
                        head: text_of(reply, "head").map(str::to_owned),
                    }),
                    Some("reply") => ClaudeHistoryHelperOutcome::Reply(ClaudeHistoryReply::Refused {
                        phase: match text_of(reply, "phase") {
                            Some("validate") => "validate",
                            Some("inspect") => "inspect",
                            _ => "fork",
                        },
                        code: text_of(reply, "code").unwrap_or_default().to_owned(),
                        message: text_of(reply, "message").unwrap_or_default().to_owned(),
                    }),
                    Some("lost") => ClaudeHistoryHelperOutcome::Lost(detail),
                    _ => ClaudeHistoryHelperOutcome::NotStarted(detail),
                })
            })
        }))
    }

    fn env_delta(&self, env: &Env) -> Value {
        let mut delta = serde_json::Map::new();
        for (name, value) in env.iter().filter(|(name, value)| self.env.get(name) != Some(value)) {
            delta.insert(name.to_owned(), json!(value));
        }
        for (name, _) in self.env.iter().filter(|(name, _)| !env.has(name)) {
            delta.insert(name.to_owned(), Value::Null);
        }
        Value::Object(delta)
    }

    fn spawn(self: &Rc<Self>, command: &str, args: &[String], cwd: Option<String>, env: Env) -> Res<tb_engine_kit::ChildProcess> {
        let shown: Vec<Value> = args
            .iter()
            .enumerate()
            .map(|(index, arg)| match index.checked_sub(1).map(|before| args[before].as_str()) {
                Some("--append-system-prompt-file" | "--mcp-config") => {
                    json!({ "$file": std::fs::read_to_string(arg).unwrap_or_else(|error| error.to_string()) })
                }
                _ => json!(arg),
            })
            .collect();
        let step = self
            .seen("spawn", object([("command", Some(json!(command))), ("args", Some(json!(shown))), ("cwd", some(&cwd)), ("env", Some(self.env_delta(&env)))]));
        if let Some(error) = step.and_then(|step| step.get("x")) {
            return Err(self.error(error));
        }
        // No process of this computer has the number 0.
        let fake = FakeChild::new(0);
        let number = self.children.borrow().len() + 1;
        let rest: Rc<RefCell<Vec<u8>>> = Rc::default();
        let (stage, unfinished) = (self.clone(), rest.clone());
        fake.stdin().on_data(move |chunk| {
            let mut lines: Vec<Vec<u8>> = Vec::new();
            {
                let mut rest = rest.borrow_mut();
                for byte in chunk.iter() {
                    rest.push(*byte);
                    if *byte == b'\n' {
                        lines.push(std::mem::take(&mut *rest));
                    }
                }
            }
            for line in lines {
                stage.seen(&format!("in:{number}"), json!(String::from_utf8_lossy(&line)));
            }
        });
        let stage = self.clone();
        fake.stdin().on_end(move || {
            let last = std::mem::take(&mut *unfinished.borrow_mut());
            if !last.is_empty() {
                stage.seen(&format!("in:{number}"), json!(String::from_utf8_lossy(&last)));
            }
            if stage.expected.contains_key(&format!("end:{number}")) {
                stage.seen(&format!("end:{number}"), Value::Null);
            }
        });
        self.children.borrow_mut().push(fake.clone());
        Ok(fake.child)
    }

    // Playing.

    fn answer<T: 'static>(self: &Rc<Self>, n: u64, work: impl Future<Output = Res<T>> + 'static, convert: impl Fn(&T) -> Value + 'static) {
        let (stage, late) = (self.clone(), self.pace == Pace::LateCalls);
        spawn(async move {
            for _ in 0..if late { 8 } else { 0 } {
                tb_js::next_turn().await;
            }
            let shown = match work.await {
                Ok(value) => json!({ "v": convert(&value) }),
                Err(error) => json!({ "x": convert::error(&error) }),
            };
            stage.seen(&format!("ret:{n}"), shown);
        });
    }

    fn call(self: &Rc<Self>, adapter: &ClaudeStreamAdapter, step: &Value) {
        let n = step["n"].as_u64().unwrap();
        let empty = Value::Null;
        let args = step["a"].as_array().unwrap();
        let arg = |index: usize| args.get(index).unwrap_or(&empty);
        let text = |value: &Value, key: &str| text_of(value, key).map(|text| self.text(text));
        let session = arg(0).as_str().map(|text| self.text(text)).unwrap_or_default();
        let this = adapter.clone();
        let sync = |actual: Value| {
            // A test that polls until a value changes. Its next look comes after nothing but time.
            let next = self.steps[self.position.get() + 1..].iter().find(|step| step.get("i").is_some());
            if next.is_some_and(|next| next["m"] == step["m"] && next["a"] == step["a"] && next.get("r") == Some(&actual)) {
                return;
            }
            if let Some(difference) = self.names.difference("returned", &step["r"], &self.clean(actual)) {
                self.problem(difference);
            }
        };
        match step["m"].as_str().unwrap() {
            "createSession" => {
                let chat = arg(0).as_i64().unwrap();
                self.answer(n, async move { this.create_session(chat).await }, |id| json!(id));
            }
            "sendUserMessage" => {
                let input = self.message(arg(1));
                self.answer(n, async move { this.send_user_message(&session, input).await }, convert::response);
            }
            "steerActiveTurn" => {
                let recorded = arg(1);
                let outcome = recorded.get("onOutcome").and_then(id).map(|id| {
                    let stage = self.clone();
                    let report: Rc<dyn Fn(SteeringApplication, Option<bool>)> = Rc::new(move |application, live| {
                        let mut args = vec![plain(&application)];
                        args.extend(live.map(Value::Bool));
                        stage.invoke(id, Value::Array(args), None);
                    });
                    report
                });
                let input = SteerInput {
                    media: Vec::new(),
                    text: text(recorded, "text").unwrap_or_default(),
                    throw_on_error: is_true(recorded, "throwOnError"),
                    on_outcome: outcome,
                    native_input: self.native_input(recorded.get("nativeInput")),
                };
                self.answer(n, async move { this.steer_active_turn(&session, input).await }, |taken| json!(taken));
            }
            "nativeInputCapability" => sync(adapter.native_input_capability(&session).map_or(Value::Null, |capability| plain(&capability))),
            "backgroundInputTarget" => sync(json!(adapter.background_input_target(&session, &self.text(arg(1).as_str().unwrap())))),
            "hasPendingNativeWork" => sync(json!(adapter.has_pending_native_work())),
            "supportsSessionSteering" => sync(json!(adapter.supports_session_steering(&session))),
            "isSessionInputBlocked" => sync(json!(adapter.is_session_input_blocked(&session))),
            "getHistoryPreview" => sync(adapter.get_history_preview(&session, None).map_or(Value::Null, |state| convert::history_state(&state))),
            "controlNativeInput" => {
                let (input, action) = (text(arg(1), "inputId").unwrap(), NativeInputAction::from_name(text_of(arg(1), "action").unwrap()).unwrap());
                self.answer(n, async move { this.control_native_input(&session, &input, action).await }, plain);
            }
            "listTasks" => self.answer(n, async move { this.list_tasks(&session).await }, plain),
            "stopTask" => {
                let (task, source) = (text(arg(1), "taskId").unwrap(), text(arg(1), "sourceInputId"));
                self.answer(n, async move { this.stop_task(&session, &task, source.as_deref()).await }, plain);
            }
            "recoverSession" => {
                let token = text(arg(1), "token").unwrap();
                self.answer(n, async move { this.recover_session(&session, &token).await }, plain);
            }
            "getContextUsage" => self.answer(n, async move { this.get_context_usage(&session, None, false).await }, plain),
            "getAccountQuota" => {
                let options = arg(0);
                let options = QuotaOptions {
                    refresh: is_true(options, "refresh"),
                    expected_revision: text(options, "expectedRevision"),
                    signal: self.signal(options.get("signal")),
                    timeout_ms: options.get("timeoutMs").and_then(Value::as_u64),
                    account_proof_key: None,
                };
                self.answer(n, async move { this.get_account_quota(options).await }, convert::quota);
            }
            "getHistoryState" => {
                let input = HistoryStateInput {
                    workspace_override: text(arg(1), "workspaceOverride"),
                    signal: self.signal(arg(1).get("signal")),
                    allow_cached: is_true(arg(1), "allowCached"),
                };
                self.answer(n, async move { this.get_history_state(&session, input).await }, convert::history_state);
            }
            "forkHistory" => {
                let input = HistoryChange {
                    anchor: arg(1).get("anchor").map(|anchor| serde_json::from_value(self.value(anchor)).unwrap()),
                    expected_head: arg(1).get("expectedHead").map(|head| head.as_str().map(|head| self.text(head))),
                    workspace_override: text(arg(1), "workspaceOverride"),
                    signal: self.signal(arg(1).get("signal")),
                };
                self.answer(n, async move { this.fork_history(&session, input).await }, convert::history_result);
            }
            "openSideSession" => {
                let input = OpenSideInput {
                    source_session_id: text(arg(0), "sourceSessionId").unwrap_or_default(),
                    inherit_tools: is_true(arg(0), "inheritTools"),
                    workspace_override: text(arg(0), "workspaceOverride"),
                    locale: text_of(arg(0), "locale").and_then(Locale::from_name),
                    abort_signal: self.signal(arg(0).get("abortSignal")),
                };
                let stage = self.clone();
                self.answer(
                    n,
                    async move {
                        let session = this.open_side_session(input).await?;
                        stage.sessions.borrow_mut().insert(n, session.clone());
                        Ok(session)
                    },
                    |session| json!({ "nativeId": session.native_id(), "send": { "$fn": 0 }, "dispose": { "$fn": 0 } }),
                );
            }
            "send" | "dispose" => {
                let session = self.sessions.borrow()[&step["on"].as_u64().unwrap()].clone();
                if step["m"] == "dispose" {
                    return self.answer(n, async move { session.dispose().await }, |()| Value::Null);
                }
                let input = arg(0);
                let attachments = input.get("attachments").and_then(Value::as_array).into_iter().flatten().map(|item| SideAttachment {
                    attachment_id: text(item, "attachmentId").unwrap(),
                    path: text(item, "path").unwrap(),
                    name: text(item, "name").unwrap(),
                    mime: text(item, "mime").unwrap(),
                    size: item["size"].as_u64().unwrap(),
                    kind: ["image", "text", "binary"].into_iter().find(|kind| text_of(item, "kind") == Some(kind)).unwrap(),
                    text: text(item, "text"),
                    partial: is_true(item, "partial"),
                });
                let message = SideMessage {
                    text: text(input, "text").unwrap_or_default(),
                    attachments: attachments.collect(),
                    app_platform_tools: self.tools(input.get("appPlatformTools")),
                    turn_instructions: text(input, "turnInstructions"),
                    on_engine_event: self.sink(input.get("onEngineEvent")).unwrap_or_else(|| event_sink(|_| {})),
                    abort_signal: self.signal(input.get("abortSignal")).unwrap_or_else(|| AbortController::new().signal()),
                };
                self.answer(n, async move { session.send(message).await }, convert::response);
            }
            "answerIsolated" => {
                let input = IsolatedAnswerInput {
                    instructions: text(arg(0), "instructions").unwrap(),
                    input: self.value(&arg(0)["input"]),
                    abort_signal: self.signal(arg(0).get("abortSignal")).unwrap(),
                };
                self.answer(n, async move { this.answer_isolated(input).await }, |result| {
                    object([("text", Some(json!(result.text))), ("usage", some(&result.usage))])
                });
            }
            "restartSession" => {
                assert!(arg(1).is_null() || arg(1).as_object().is_some_and(|options| options.is_empty()), "restart options are not played: {}", arg(1));
                self.answer(n, async move { this.restart_session(&session, RestartOptions::default()).await }, |outcome| convert::restart(*outcome));
            }
            "sessionRestartPending" => match adapter.session_restart_pending(&session) {
                None => sync(Value::Null),
                Some(exiting) => self.answer(n, exiting, |()| Value::Null),
            },
            "listRestartTasks" => self.answer(n, async move { this.list_restart_tasks(&session).await }, plain),
            "getSpeedState" => {
                let session = arg(0).as_str().map(|text| self.text(text));
                self.answer(n, async move { this.get_speed_state(session.as_deref(), None).await }, |state| state.as_ref().map_or(Value::Null, convert::speed));
            }
            "forceStopSession" => {
                let stopped = adapter.force_stop_session(&session);
                self.answer(n, async move { Ok(stopped) }, |stopped| json!(stopped));
            }
            "getOrCreateWorker" => {
                assert!(arg(1).is_null() && arg(2).is_null() && arg(3) == "normal" && args.len() <= 5, "worker options are not played");
                let (workspace, stage) = (arg(4).as_str().map(|text| self.text(text)), self.clone());
                let started = async move {
                    let worker = this.start_worker(&session, workspace.as_deref()).await?;
                    stage.workers.borrow_mut().insert(n, worker);
                    Ok(())
                };
                self.answer(n, started, |()| Value::Null);
            }
            "historyBlock" => sync(some(&adapter.test_history_block(&session)).unwrap_or_default()),
            "pruneExpiredBackgroundTasks" => adapter.test_prune(&session, arg(1).as_i64().unwrap()),
            "destroy" if is_true(step, "same") => spawn(async move { drop(this.destroy().await) }),
            "destroy" => {
                self.destroyed.set(true);
                self.answer(n, async move { this.destroy().await }, |()| Value::Null);
            }
            other => panic!("{other} is not played"),
        }
    }

    fn files(&self, step: &Value) {
        for file in step.get("gone").and_then(Value::as_array).into_iter().flatten() {
            let file = self.text(file.as_str().unwrap());
            let _ = std::fs::remove_file(&file).or_else(|_| std::fs::remove_dir_all(&file));
        }
        for entry in step["set"].as_array().unwrap() {
            let (file, content) = (self.text(entry[0].as_str().unwrap()), entry[1].as_str().unwrap());
            let file = Path::new(&file);
            if content == "dir" {
                std::fs::create_dir_all(file).unwrap();
                continue;
            }
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let _ = std::fs::remove_file(file);
            if let Some(target) = content.strip_prefix("link ") {
                #[cfg(unix)]
                std::os::unix::fs::symlink(self.text(target), file).unwrap();
                #[cfg(windows)]
                std::os::windows::fs::symlink_file(self.text(target), file).unwrap();
            } else {
                std::fs::write(file, self.text(content.strip_prefix("file ").unwrap_or_default())).unwrap();
            }
        }
    }

    /// Counts what reaches the adapter's listeners, after they have run.
    fn listen(&self, number: usize, child: &FakeChild) {
        if self.listening.borrow().contains(&number) {
            return;
        }
        self.listening.borrow_mut().push(number);
        for pipe in [child.child.stdout(), child.child.stderr()] {
            let arrived = self.arrived.clone();
            pipe.on_data(move |chunk| arrived.set(arrived.get() + chunk.len()));
        }
        let arrived = self.arrived.clone();
        child.child.on_close(move |_| arrived.set(arrived.get() + 1));
    }

    fn give(&self, amount: usize) {
        self.given.set(self.given.get() + amount);
    }

    fn perform(self: &Rc<Self>, adapter: &ClaudeStreamAdapter, step: &Value) {
        let child = || {
            let number = step["c"].as_u64().unwrap() as usize;
            let child = self.children.borrow().get(number - 1).cloned()?;
            self.listen(number, &child);
            Some(child)
        };
        let first = || step["a"].get(0).cloned().unwrap_or_default();
        match step["i"].as_str().unwrap() {
            "fs" => self.files(step),
            "call" => self.call(adapter, step),
            "killed" => {
                let ended = self.kills.borrow().get(step["k"].as_u64().unwrap() as usize - 1).cloned();
                match ended {
                    Some(ended) => drop(ended.resolve(())),
                    None => self.problem("a process tree ended that nobody stopped".into()),
                }
            }
            "ret" => {
                let answer = self.pending.borrow_mut().entry(step["n"].as_u64().unwrap()).or_default().clone();
                match step.get("x") {
                    Some(error) => answer.reject(self.error(error)),
                    None => answer.resolve(step.get("v").map(|value| self.value(value))),
                };
            }
            "abort" => {
                let controller = self.signals.borrow_mut().entry(step["id"].as_u64().unwrap()).or_default().clone();
                abort(&controller, step["reason"].as_str().unwrap());
            }
            "act" => match self.activity.borrow().get(&step["n"].as_u64().unwrap()).cloned() {
                Some(report) => report(),
                None => self.problem("activity of a call that was not made".into()),
            },
            "set" => self.workers.borrow()[&step["on"].as_u64().unwrap()].set(step["key"].as_str().unwrap(), &step["v"]),
            "broken" => child().unwrap().child.stdin().destroy_with(self.error(&step["x"])),
            output @ ("stdout" | "stderr") => {
                let Some(child) = child() else { return self.problem("output of a process that was not started".into()) };
                let pipe = if output == "stdout" { child.stdout() } else { child.stderr() };
                match (step["ev"].as_str().unwrap(), first()) {
                    ("data", Value::String(text)) => {
                        let text = self.text(&text);
                        self.give(text.len());
                        drop(pipe.write(text.into_bytes()));
                    }
                    ("data", bytes) => {
                        let bytes = tb_js::hash::from_base64(bytes["$bytes"].as_str().unwrap());
                        // Bytes may hold names of this run, which are as long as the recorded ones.
                        let bytes = match String::from_utf8(bytes) {
                            Ok(text) => self.text(&text).into_bytes(),
                            Err(error) => error.into_bytes(),
                        };
                        self.give(bytes.len());
                        drop(pipe.write(bytes));
                    }
                    _ => drop(pipe.end()),
                }
            }
            "child" => {
                let Some(child) = child() else { return self.problem("end of a process that was not started".into()) };
                match step["ev"].as_str().unwrap() {
                    "spawn" => {}
                    "error" => child.fail(self.error(&first())),
                    _ if child.child.has_exited() => {}
                    _ => {
                        self.give(1);
                        child.exit(first().as_i64(), step["a"].get(1).and_then(Value::as_str).and_then(Signal::from_name));
                    }
                }
            }
            other => panic!("{other} is not played"),
        }
    }

    /// Waits for everything the recording shows before `end`.
    async fn wait(&self, end: usize) -> bool {
        let started = RealInstant::now();
        let mut slack = if self.fake { 0 } else { 400 };
        while let Some(step) = self.missing(end) {
            let waited = started.elapsed();
            if waited > PATIENCE {
                self.problem(format!("missing {}", self.steps[step]));
                return false;
            }
            if waited > Duration::from_millis(40) && slack > 0 {
                slack -= 1;
                tokio::time::advance(Duration::from_millis(1)).await;
            }
            if self.pace != Pace::Settled && waited < Duration::from_millis(2) {
                tb_js::next_turn().await;
                continue;
            }
            super::super::settle().await;
            if waited > Duration::from_millis(2) {
                std::thread::sleep(Duration::from_micros(200));
            }
        }
        true
    }

    pub async fn play(self: &Rc<Self>, options: &Value) {
        let stage = self.clone();
        kill::on_kill(move |grace| {
            stage.seen("kill", json!(grace));
            let ended = Deferred::new();
            stage.kills.borrow_mut().push(ended.clone());
            ended.promise()
        });
        std::fs::create_dir_all(&self.root).unwrap();
        let begin = tokio::time::Instant::now();
        let start = self.steps[0]["t"].as_u64().unwrap();
        // The files the adapter finds when it is built.
        let ready = usize::from(self.steps[0]["i"] == "fs");
        if ready == 1 {
            self.files(&self.steps[0]);
        }
        let mut adapter = None;
        for (index, step) in self.steps.iter().enumerate() {
            let at = step["t"].as_u64().unwrap() - start;
            let now = begin.elapsed().as_millis() as u64;
            if let Some(date) = step["d"].as_i64() {
                clock::set_now(date - at.saturating_sub(now) as i64);
            }
            let adapter = adapter.get_or_insert_with(|| self.adapter(options));
            let mut wait = at.saturating_sub(now);
            if wait == 0 || step.get("o").is_some() {
                self.reached.set(index);
            }
            while wait > 0 {
                let part = if wait > 2_000 { 100 } else { wait.min(5) };
                tokio::time::advance(Duration::from_millis(part)).await;
                if self.pace == Pace::Settled || step["q"] != 1 {
                    super::super::settle().await;
                }
                wait -= part;
            }
            if !self.wait(index).await {
                return;
            }
            self.position.set(index);
            self.reached.set(index);
            if step.get("i").is_some() && !(index == 0 && ready == 1) {
                self.perform(adapter, step);
            }
            if self.pace == Pace::Burst && step.get("i").is_some() && self.steps.get(index + 1).is_some_and(|next| next["q"] == 1 && next.get("i").is_some()) {
                continue;
            }
            if self.pace != Pace::Settled && self.steps.get(index + 1).is_some_and(|next| next["q"] == 1) {
                for _ in 0..200 {
                    if self.arrived.get() >= self.given.get() {
                        break;
                    }
                    tb_js::next_turn().await;
                }
                continue;
            }
            super::super::settle().await;
        }
        self.wait(self.steps.len()).await;
    }
}

fn abort(controller: &AbortController, reason: &str) {
    match reason {
        "app" => controller.abort_with(app_user_stop_reason()),
        "teamwork" => controller.abort_with(teamwork_stop_reason()),
        _ => controller.abort(),
    }
}
