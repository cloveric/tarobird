//! Replays the adapter's own test suite, recorded from the original with
//! `npx tsx bot-worker/vectors/kimi-acp.ts`: what each test did to the adapter
//! (calls, bytes of the fake Kimi processes, hooks over HTTP, files, answers of
//! callbacks) is done here in the same order, and everything the adapter did
//! (messages to Kimi, events, callbacks, results) must be the same.
//!
//! `cargo test -p tb-engine-kimi --test acp_scenarios -- <part of a name>`
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tb_engine_api::errors::failed_turn_usage;
use tb_engine_api::*;
use tb_engine_kimi::kimi_acp_adapter::{KimiAcpAdapter, KimiAcpAdapterOptions};
use tb_engine_kit::child::Signal;
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::env::Env;
use tb_js::json::{ValueExt, json, parse, stringify};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, fs, hash, obj, path, re, time};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

const OUTPUT_TIMEOUT: Duration = Duration::from_secs(20);

/// What the original answered to one call of a callback, known in advance.
struct Plan {
    id: i64,
    /// Aborts the callback itself made before it returned: the call and the reason.
    aborts: Vec<(i64, Value)>,
    /// The answer came with the call itself.
    sync: Option<Value>,
}

#[derive(Default)]
struct Process {
    fake: Option<FakeChild>,
    hook_url: String,
    hook_token: String,
}

struct Replay {
    /// What the adapter did and the recording did not confirm yet.
    done: RefCell<HashMap<String, VecDeque<Value>>>,
    changed: Notify,
    plans: HashMap<String, Vec<Plan>>,
    counts: RefCell<HashMap<String, usize>>,
    answers: RefCell<HashMap<i64, Deferred<Value>>>,
    spawns: HashMap<String, Vec<Value>>,
    processes: RefCell<HashMap<i64, Process>>,
    adapters: RefCell<HashMap<String, Rc<KimiAcpAdapter>>>,
    sides: RefCell<HashMap<String, Rc<dyn SideSession>>>,
    aborts: RefCell<HashMap<i64, AbortController>>,
    /// Random ids of the recording and what they are now.
    ids: RefCell<Vec<(String, String)>>,
}

fn error_value(error: &JsError) -> Value {
    let usage = failed_turn_usage(error).map(|usage| usage_value(&usage));
    obj! { "name": error.name(), "message": error.message(), "usage" ?: usage }
}

fn error_from(value: &Value) -> JsError {
    match value.str_prop("name").unwrap_or("Error") {
        "Error" => JsError::new(value.str_prop("message").unwrap_or_default()),
        name => JsError::class(vec![&*name.to_owned().leak()].leak(), value.str_prop("message").unwrap_or_default()),
    }
}

fn usage_value(usage: &AdapterUsage) -> Value {
    obj! {
        "inputTokens": usage.input_tokens,
        "outputTokens": usage.output_tokens,
        "cachedTokens" ?: usage.cached_tokens,
        "costUsd" ?: usage.cost_usd,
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
            assert_eq!(*boundary, HistoryBoundary::Whole);
            json!({ "outcome": "applied", "sessionId": session_id, "head": head, "boundary": "whole" })
        }
        HistoryResult::Rejected { reason, .. } => json!({ "outcome": "rejected", "reason": reason.to_string() }),
        HistoryResult::Unknown { candidate_session_id, .. } => {
            obj! { "outcome": "unknown", "candidateSessionId" ?: candidate_session_id.clone() }
        }
    }
}

/// A result as the original's JSON.
fn json_of<T>(result: Res<T>, describe: impl FnOnce(T) -> Value) -> Value {
    match result {
        Ok(value) => obj! { "ok" ?: Some(describe(value)).filter(|value| !value.is_null()) },
        Err(error) => json!({ "err": error_value(&error) }),
    }
}

impl Replay {
    fn did(&self, channel: String, what: Value) {
        self.done.borrow_mut().entry(channel).or_default().push_back(what);
        self.changed.notify_waiters();
    }

    /// The adapter calls one of the functions it was given.
    fn callback(&self, on: &str, name: &str, args: Value) -> (Option<i64>, Promise<Value>) {
        let channel = format!("cb {on} {name}");
        let index = {
            let mut counts = self.counts.borrow_mut();
            let count = counts.entry(channel.clone()).or_default();
            *count += 1;
            *count - 1
        };
        let plan = self.plans.get(&channel).and_then(|plans| plans.get(index));
        self.did(channel, args);
        let Some(plan) = plan else { return (None, Promise::resolved(Value::Null)) };
        for (call, reason) in &plan.aborts {
            self.abort(*call, reason);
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

    fn spawn(self: &Rc<Self>, on: &str, command: &str, args: &[String], cwd: Option<String>, env: &Env) -> Res<tb_engine_kit::ChildProcess> {
        let channel = format!("spawn {on}");
        let index = {
            let mut counts = self.counts.borrow_mut();
            let count = counts.entry(channel.clone()).or_default();
            *count += 1;
            *count - 1
        };
        let hooks: serde_json::Map<_, _> = env.iter().filter(|(key, _)| key.contains("KIMI_HOOK")).map(|(key, _)| (key.to_owned(), json!("set"))).collect();
        self.did(channel, obj! { "command": command, "args": args, "cwd" ?: cwd, "env": hooks });
        let Some(plan) = self.spawns.get(on).and_then(|spawns| spawns.get(index)) else {
            return Err(JsError::new("a process the original did not start"));
        };
        if let Some(error) = plan.prop("err") {
            return Err(error_from(error));
        }
        let id = plan.i64_prop("process").unwrap();
        let fake = FakeChild::new(plan.i64_prop("pid").unwrap_or(1) as u32);
        let (replay, rest) = (self.clone(), RefCell::new(Vec::new()));
        fake.stdin().on_data(move |chunk| {
            let mut rest = rest.borrow_mut();
            rest.extend_from_slice(chunk);
            while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = rest.drain(..=end).collect();
                replay.did(format!("stdin {id}"), parse(&String::from_utf8(line).unwrap()).unwrap());
            }
        });
        let replay = self.clone();
        fake.on_kill(move |signal| {
            replay.did(format!("signal {id}"), json!({ "signal": signal.name() }));
            true
        });
        let child = fake.child.clone();
        self.processes.borrow_mut().insert(
            id,
            Process {
                fake: Some(fake),
                hook_url: env.get("TAROCUB_KIMI_HOOK_URL").unwrap_or_default().to_owned(),
                hook_token: env.get("TAROCUB_KIMI_HOOK_TOKEN").unwrap_or_default().to_owned(),
            },
        );
        Ok(child)
    }

    fn fake(&self, entry: &Value) -> FakeChild {
        let id = entry.i64_prop("process").unwrap();
        self.processes.borrow().get(&id).and_then(|process| process.fake.clone()).expect("the process was started")
    }

    fn options(self: &Rc<Self>, on: &str, recorded: &Value) -> KimiAcpAdapterOptions {
        let mut options = KimiAcpAdapterOptions::default();
        let (replay, name) = (self.clone(), on.to_owned());
        options.spawn = Some(Rc::new(move |command, args, options| replay.spawn(&name, command, args, options.cwd, &options.env.unwrap_or_default())));
        macro_rules! ask {
            ($name:literal, $answer:expr, $($arg:ident),*) => {{
                let (replay, on) = (self.clone(), on.to_owned());
                Some(Rc::new(move |$($arg),*| {
                    let answer = replay.callback(&on, $name, json!([$($arg),*])).1;
                    Box::pin(async move { answer.await.map($answer) })
                }))
            }};
        }
        let text = |value: Value| value.as_str().map(str::to_owned);
        for (key, value) in recorded.as_object().unwrap() {
            let whole = || value.as_i64().unwrap() as u64;
            let words = || Some(value.as_str().unwrap().to_owned());
            match key.as_str() {
                "childEnv" => {
                    let mut env = if value.bool_prop("inherits") == Some(true) { Env::current() } else { Env::new() };
                    for (name, value) in value.prop("set").and_then(Value::as_object).unwrap() {
                        env.set(name, value.as_str().unwrap());
                    }
                    options.child_env = Some(env);
                }
                "workspacePath" => options.workspace_path = words(),
                "instructionsPath" => options.instructions_path = words(),
                "configPath" => options.config_path = words(),
                "engineHomePath" => options.engine_home_path = words(),
                "turnTimeoutMs" => options.turn_timeout_ms = Some(value.as_u64()),
                "inactivityTimeoutMs" => options.inactivity_timeout_ms = Some(value.as_u64()),
                "initializeTimeoutMs" => options.initialize_timeout_ms = Some(whole()),
                "cancelGraceMs" => options.cancel_grace_ms = Some(whole()),
                "idleWorkerTtlMs" => options.idle_worker_ttl_ms = value.as_i64(),
                "idleSweepIntervalMs" => options.idle_sweep_interval_ms = Some(whole()),
                "backgroundTaskMaxAgeMs" => options.background_task_max_age_ms = value.as_i64(),
                "backgroundContinuationGraceMs" => options.background_continuation_grace_ms = Some(whole()),
                "hookTerminalGraceMs" => options.hook_terminal_grace_ms = Some(whole()),
                "taskTurnHoldSafetyMs" => options.task_turn_hold_safety_ms = value.as_i64(),
                "queuedPromptReceiptGraceMs" => options.queued_prompt_receipt_grace_ms = Some(whole()),
                "mcpServers" => options.mcp_servers = value.as_array().cloned(),
                "hookRelayEnabled" => options.hook_relay_enabled = value.as_bool(),
                "killProcessTreeFn" => {
                    let (replay, on) = (self.clone(), on.to_owned());
                    options.kill_process_tree = Some(Rc::new(move |pid| {
                        let done = replay.callback(&on, "killProcessTreeFn", obj! { "pid" ?: pid }).1;
                        Promise::start(async move { done.await.map(drop) })
                    }));
                }
                "syncWorkspaceInstructionsFn" => {
                    options.sync_workspace_instructions =
                        ask!("syncWorkspaceInstructionsFn", move |value| text(value).unwrap_or_default(), workspace, instructions);
                }
                "readBackgroundTaskOutputFn" => options.read_background_task_output = ask!("readBackgroundTaskOutputFn", text, home, session, task),
                "resolveTaskOriginFn" => options.resolve_task_origin = ask!("resolveTaskOriginFn", text, home, session, tasks),
                "readTaskReviewTextFn" => options.read_task_review_text = ask!("readTaskReviewTextFn", text, home, session, task, turn),
                other => panic!("option {other} is not replayed"),
            }
        }
        options
    }

    /// A second abort of the same call changes nothing.
    fn abort(&self, call: i64, reason: &Value) {
        let controller = self.aborts.borrow().get(&call).cloned().unwrap();
        controller.abort_with(error_from(reason));
    }

    fn signal(&self, call: i64, recorded: &Value) -> AbortSignal {
        let controller = AbortController::new();
        if let Some(reason) = recorded.prop("aborted") {
            controller.abort_with(error_from(reason));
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
                "locale" => input.locale = Some(serde_json::from_value(value.clone()).unwrap()),
                "disableRuntimeTimeout" => input.disable_runtime_timeout = value.as_bool().unwrap(),
                "abortSignal" => input.abort_signal = Some(self.signal(call, value)),
                "onEngineEvent" => input.on_engine_event = Some(self.event_sink(on.clone())),
                "onProgress" => {
                    let (replay, on) = (self.clone(), on.clone());
                    input.on_progress = Some(Rc::new(move |text| drop(replay.callback(&on, "onProgress", json!([text])))));
                }
                "onApprovalRequest" => {
                    let (replay, on) = (self.clone(), on.clone());
                    input.on_approval_request = Some(Rc::new(move |request| replay.approval(&on, request)));
                }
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
            let aborted = move |reason: &JsError| replay.did(format!("cbabort {id}"), json!({ "message": reason.message() }));
            match signal.reason().filter(|_| signal.is_aborted()) {
                Some(reason) => aborted(&reason),
                None => signal.on_abort(aborted).forget(),
            }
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
            let files = input.arr_prop("attachments").into_iter().flatten().map(|file| SideAttachment {
                attachment_id: file.str_prop("attachmentId").unwrap_or_default().to_owned(),
                path: file.str_prop("path").unwrap_or_default().to_owned(),
                name: file.str_prop("name").unwrap_or_default().to_owned(),
                mime: file.str_prop("mime").unwrap_or_default().to_owned(),
                size: file.i64_prop("size").unwrap_or_default() as u64,
                kind: match file.str_prop("kind") {
                    Some("image") => "image",
                    Some("text") => "text",
                    _ => "binary",
                },
                text: file.str_prop("text").map(str::to_owned),
                partial: file.bool_prop("partial").unwrap_or_default(),
            });
            let message = SideMessage {
                text: word("text").unwrap(),
                attachments: files.collect(),
                app_platform_tools: None,
                turn_instructions: word("turnInstructions"),
                on_engine_event: self.event_sink(format!("c{call}")),
                abort_signal: self.signal(call, input.prop("abortSignal").unwrap_or(&Value::Null)),
            };
            tb_js::spawn(async move { done(json_of(side.send(message).await, |response| response_value(&response))) });
            return None;
        }
        let adapter = self.adapters.borrow().get(on).cloned().expect("the adapter exists");
        match method {
            "isSessionInputBlocked" => return Some(json!(adapter.is_session_input_blocked(&id))),
            "hasPendingNativeWork" => return Some(json!(adapter.has_pending_native_work())),
            "sideCapability" => {
                let known = adapter.side_capability(None, false);
                let files = known
                    .attachments
                    .map(|files| json!({ "images": files.images, "files": if files.any_file { "any" } else { "text" }, "paths": files.paths }));
                assert!(known.native_context && known.read_only == SideReadOnly::Enforced && known.residue == SideResidue::DeletedOnClose);
                return Some(obj! {
                    "context": "native", "concurrent": known.concurrent, "readOnly": "enforced", "residue": "deleted-on-close",
                    "seesInProgressTurn": known.sees_in_progress_turn, "attachments" ?: files,
                });
            }
            "sessionRestartPending" => {
                let pending = adapter.session_restart_pending(&id)?;
                tb_js::spawn(async move { done(json_of(pending.await, |()| Value::Null)) });
                return None;
            }
            _ => {}
        }
        let message = (method == "sendUserMessage").then(|| self.message(call, &input));
        let before_stop = input.prop("beforeStop").map(|_| {
            let (replay, on) = (self.clone(), format!("c{call}"));
            Rc::new(move || -> tb_js::promise::LocalFuture<'static, Res<bool>> {
                let answer = replay.callback(&on, "beforeStop", json!([])).1;
                Box::pin(async move { answer.await.map(|answer| answer != json!(false)) })
            }) as Rc<dyn Fn() -> _>
        });
        let (method, replay) = (method.to_owned(), self.clone());
        tb_js::spawn(async move {
            let workspace = input.str_prop("workspaceOverride");
            let value = |value| serde_json::to_value(value).unwrap();
            let answer = match method.as_str() {
                "createSession" => json_of(adapter.create_session(args[0].as_i64().unwrap()).await, |id| json!({ "sessionId": id })),
                "sendUserMessage" => json_of(adapter.send_user_message(&id, message.unwrap()).await, |response| response_value(&response)),
                "destroy" => json_of(adapter.destroy().await, |()| Value::Null),
                "syncDefaultWorkspaceInstructions" => {
                    json_of(adapter.sync_default_workspace_instructions(args.first().and_then(Value::as_str)).await, |()| Value::Null)
                }
                "listTasks" => json_of(adapter.list_tasks(&id).await, |tasks| serde_json::to_value(tasks).unwrap()),
                "listRestartTasks" => json_of(adapter.list_restart_tasks(&id).await, |tasks| serde_json::to_value(tasks).unwrap()),
                "validateExternalSession" => json_of(adapter.validate_external_session(&id, workspace).await, value),
                "listExternalSessions" => {
                    let limit = input.i64_prop("limit").map(|limit| limit.max(0) as usize);
                    json_of(adapter.list_external_sessions(input.str_prop("cwd"), limit).await, |found| serde_json::to_value(found).unwrap())
                }
                "restartSession" => {
                    let confirmed = input.arr_prop("confirmedTaskIds").map(|ids| ids.iter().map(|id| id.as_str().unwrap().to_owned()).collect());
                    let options = RestartOptions { before_stop, confirmed_task_ids: confirmed };
                    json_of(adapter.restart_session(&id, options).await, |outcome| json!({ "outcome": outcome.to_string() }))
                }
                "getHistoryState" => {
                    let input = HistoryStateInput { workspace_override: workspace.map(str::to_owned), ..HistoryStateInput::default() };
                    json_of(adapter.get_history_state(&id, input).await, |state| {
                        obj! {
                            "head": state.head.clone(),
                            "fork" ?: state.fork.map(|(whole, anchored)| json!({ "whole": whole, "anchored": anchored })),
                            "blocked" ?: state.blocked.map(|blocked| blocked.to_string()),
                        }
                    })
                }
                "forkHistory" => {
                    let input = HistoryChange {
                        anchor: input.prop("anchor").map(|anchor| serde_json::from_value(anchor.clone()).unwrap()),
                        expected_head: input.get("expectedHead").map(|head| head.as_str().map(str::to_owned)),
                        workspace_override: workspace.map(str::to_owned),
                        signal: None,
                    };
                    json_of(adapter.fork_history(&id, input).await, |result| history_value(&result))
                }
                "openSideSession" => {
                    let input = OpenSideInput {
                        source_session_id: input.str_prop("sourceSessionId").unwrap().to_owned(),
                        workspace_override: workspace.map(str::to_owned),
                        ..OpenSideInput::default()
                    };
                    json_of(adapter.open_side_session(input).await, |side| {
                        let name = format!("s{}", replay.sides.borrow().len());
                        let described = json!({ "side": name, "nativeId": side.native_id() });
                        replay.sides.borrow_mut().insert(name, side);
                        described
                    })
                }
                other => panic!("method {other} is not replayed"),
            };
            done(answer);
        });
        None
    }

    /// Posts a hook the way the hook script does.
    fn hook(self: &Rc<Self>, entry: &Value) {
        let id = entry.i64_prop("process").unwrap();
        let (url, token) = {
            let processes = self.processes.borrow();
            let process = processes.get(&id).expect("the process was started");
            (process.hook_url.clone(), process.hook_token.clone())
        };
        let token = if entry.bool_prop("authorized") == Some(true) { token } else { "wrong".to_owned() };
        let body = now_text(entry.str_prop("body").unwrap());
        let replay = self.clone();
        tb_js::spawn(async move {
            // `fetch` has to connect first: what the test does right after it comes first.
            time::sleep(2).await;
            let (host, route) = url.strip_prefix("http://").and_then(|rest| rest.split_once('/')).expect("a hook address");
            let mut socket = tokio::net::TcpStream::connect(host).await.unwrap();
            let head = format!(
                "POST /{route} HTTP/1.1\r\nhost: {host}\r\ncontent-type: application/json\r\nx-tarocub-kimi-hook-token: {token}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(body.as_bytes()).await.unwrap();
            let mut answer = String::new();
            socket.read_to_string(&mut answer).await.unwrap();
            let status = answer.split(' ').nth(1).and_then(|status| status.parse::<i64>().ok());
            replay.did(format!("hook {id}"), json!({ "status": status }));
        });
    }

    async fn file(&self, entry: &Value) -> Res {
        let (op, target) = (entry.str_prop("op").unwrap(), entry.str_prop("path").unwrap());
        let data = match entry.str_prop("base64") {
            Some(bytes) => hash::from_base64(bytes),
            None => entry.str_prop("data").map(now_text).unwrap_or_default().into_bytes(),
        };
        match op {
            "mkdtemp" => fs::mkdir_all(target, None).await,
            "mkdir" => fs::mkdir_all(target, None).await,
            "writeFile" => fs::write(target, data, None, fs::Flag::Replace).await,
            "appendFile" => fs::write(target, data, None, fs::Flag::Append).await,
            "rm" => fs::rm_all(target).await,
            #[cfg(unix)]
            "symlink" => std::os::unix::fs::symlink(target, String::from_utf8(data).unwrap()).map_err(|error| JsError::new(error.to_string())),
            other => panic!("file operation {other} is not replayed"),
        }
    }

    /// The next thing the adapter does in this channel.
    async fn next(&self, channel: &str) -> Option<Value> {
        let wait = async {
            loop {
                let changed = self.changed.notified();
                if let Some(next) = self.done.borrow_mut().get_mut(channel).and_then(VecDeque::pop_front) {
                    return next;
                }
                changed.await;
            }
        };
        tokio::time::timeout(OUTPUT_TIMEOUT, wait).await.ok()
    }

    fn same(&self, recorded: &Value, actual: &Value) -> bool {
        match (recorded, actual) {
            // `error.name` is not always the class of the error.
            (Value::Object(a), Value::Object(b)) if a.contains_key("called") => {
                let with = |name: &str| {
                    let mut named = a.clone();
                    named.shift_remove("called");
                    named.insert("name".to_owned(), a[name].clone());
                    self.same(&Value::Object(named), actual)
                };
                assert!(b.contains_key("name"));
                with("name") || with("called")
            }
            (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(key, value)| b.get(key).is_some_and(|other| self.same(value, other))),
            (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| self.same(a, b)),
            (Value::Number(a), Value::Number(b)) => {
                let (a, b) = (a.as_f64().unwrap(), b.as_f64().unwrap());
                let is_time = |value: f64| (1.6e12..2.2e12).contains(&value);
                a == b || is_time(a) && is_time(b)
            }
            (Value::String(a), Value::String(b)) => {
                let uuid = re!(r"^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[0-9a-f]{4}-[0-9a-f]{12}$");
                if a != b && uuid.test(a) && uuid.test(b) {
                    let mut ids = self.ids.borrow_mut();
                    return match ids.iter().find(|(known, _)| known == a) {
                        Some((_, now)) => now == b,
                        None => {
                            ids.push((a.clone(), b.clone()));
                            true
                        }
                    };
                }
                // The mark around the text of an attachment is random too.
                let marks = re!(r"\battachment-(\d+)-[0-9a-f]{12}\b", "g");
                a == b || marks.replace_all(a, "attachment-$1") == marks.replace_all(b, "attachment-$1")
            }
            _ => recorded == actual,
        }
    }

    fn with_ids(&self, text: &str) -> String {
        self.ids.borrow().iter().fold(text.to_owned(), |text, (recorded, now)| text.replace(recorded, now))
    }
}

/// `{now-12}` is a time that many milliseconds before this moment, `{repeat x 9}` nine letters.
fn now_text(text: &str) -> String {
    let now = time::now_ms();
    let text = &re!(r"\{repeat (.) (\d+)\}").replace_all_with(text, |found| found.at(1).repeat(found.at(2).parse().unwrap()));
    re!(r"\{now([+-]?\d+)\}").replace_all_with(text, |found| (now + found.at(1).parse::<i64>().unwrap()).to_string())
}

fn without(entry: &Value, keys: &[&str]) -> Value {
    let mut entry = entry.as_object().unwrap().clone();
    entry.retain(|key, _| !keys.contains(&key.as_str()));
    Value::Object(entry)
}

async fn run(entries: Vec<Value>) -> Result<(), String> {
    let mut plans: HashMap<String, Vec<Plan>> = HashMap::new();
    let mut spawns: HashMap<String, Vec<Value>> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let on = entry.str_prop("on").unwrap_or_default();
        match entry.str_prop("out") {
            Some("cb") => {
                let inside = entries.iter().skip(index + 1).take(entry.i64_prop("inside").unwrap_or_default() as usize);
                let aborts = inside.filter(|entry| entry.str_prop("in") == Some("abort"));
                let aborts = aborts.map(|entry| (entry.i64_prop("call").unwrap(), entry["reason"].clone())).collect();
                let plan = Plan { id: entry.i64_prop("id").unwrap(), aborts, sync: entry.prop("sync").cloned() };
                plans.entry(format!("cb {on} {}", entry.str_prop("name").unwrap())).or_default().push(plan);
            }
            Some("spawn") => spawns.entry(on.to_owned()).or_default().push(entry.clone()),
            _ => {}
        }
    }
    let replay = Rc::new(Replay {
        done: RefCell::default(),
        changed: Notify::new(),
        plans,
        counts: RefCell::default(),
        answers: RefCell::default(),
        spawns,
        processes: RefCell::default(),
        adapters: RefCell::default(),
        sides: RefCell::default(),
        aborts: RefCell::default(),
        ids: RefCell::default(),
    });
    let mut failed_pids = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let failed = |what: String| Err(format!("entry {index}: {what}\n  recorded: {}", stringify(entry)));
        let id = |key: &str| entry.i64_prop(key).unwrap();
        if let Some(kind) = entry.str_prop("in") {
            if let Some(pause) = entry.i64_prop("after") {
                time::sleep(pause as u64).await;
            }
            if matches!(kind, "exit" | "error") {
                // What the process wrote before is handled first, but not the files that this asks for.
                for _ in 0..8 {
                    tokio::task::yield_now().await;
                }
            }
            match kind {
                "new" => {
                    let on = entry.str_prop("on").unwrap();
                    let adapter = KimiAcpAdapter::new(entry.str_prop("executable").unwrap(), replay.options(on, &entry["options"]));
                    replay.adapters.borrow_mut().insert(on.to_owned(), Rc::new(adapter));
                }
                "call" => {
                    let answer = replay.call(entry);
                    if let Some(sync) = entry.prop("sync") {
                        let recorded = sync.prop("ok").cloned().unwrap_or_default();
                        let answer = answer.unwrap_or_default();
                        if !replay.same(&recorded, &answer) {
                            return failed(format!("answered {}", stringify(&answer)));
                        }
                    }
                }
                "abort" => replay.abort(id("call"), &entry["reason"]),
                "ret" => {
                    let answer = replay.answers.borrow_mut().entry(id("id")).or_default().clone();
                    match entry.prop("err") {
                        Some(error) => answer.reject(error_from(error)),
                        None => answer.resolve(entry.prop("ok").cloned().unwrap_or_default()),
                    };
                }
                "data" => {
                    let fake = replay.fake(entry);
                    let bytes = match entry.str_prop("bytes") {
                        Some(bytes) => hash::from_base64(bytes),
                        None => replay.with_ids(entry.str_prop("text").unwrap()).into_bytes(),
                    };
                    drop(if entry.str_prop("stream") == Some("stderr") { fake.stderr() } else { fake.stdout() }.write(bytes));
                }
                "end" => {
                    let fake = replay.fake(entry);
                    drop(if entry.str_prop("stream") == Some("stderr") { fake.stderr() } else { fake.stdout() }.end());
                }
                "exit" => replay.fake(entry).exit(entry.i64_prop("code"), entry.str_prop("signal").and_then(Signal::from_name)),
                "error" => {
                    let fake = replay.fake(entry);
                    failed_pids.push(fake.child.pid().map(i64::from));
                    fake.fail(JsError::new(entry.str_prop("message").unwrap()));
                }
                "hook" => replay.hook(entry),
                "fs" => replay.file(entry).await.map_err(|error| format!("entry {index}: {}", error.message()))?,
                other => panic!("entry {other} is not replayed"),
            }
            if matches!(kind, "exit" | "error" | "end") {
                // Recorded when the listeners ran; here they still have to.
                time::sleep(1).await;
            }
            continue;
        }
        let kind = entry.str_prop("out").unwrap();
        let (channel, recorded) = match kind {
            "cb" if entry.str_prop("name") == Some("killProcessTreeFn") => (
                format!("cb {} killProcessTreeFn", entry.str_prop("on").unwrap()),
                obj! { "pid" ?: entry["args"].get(0).filter(|pid| !pid.is_null()).cloned() },
            ),
            "cb" => {
                let name = entry.str_prop("name").unwrap();
                let args = if name == "beforeStop" { json!([]) } else { entry["args"].clone() };
                (format!("cb {} {name}", entry.str_prop("on").unwrap()), args)
            }
            "cbabort" => (format!("cbabort {}", id("id")), without(entry, &["out", "id", "after"])),
            "spawn" => (format!("spawn {}", entry.str_prop("on").unwrap()), without(entry, &["out", "on", "process", "pid", "err", "after"])),
            "stdin" => (format!("stdin {}", id("process")), entry["message"].clone()),
            "signal" => (format!("signal {}", id("process")), json!({ "signal": entry["signal"] })),
            "done" => (format!("done {}", id("call")), without(entry, &["out", "call", "after"])),
            "hook" => (format!("hook {}", id("process")), json!({ "status": entry["status"] })),
            "file" => {
                let deadline = tokio::time::Instant::now() + OUTPUT_TIMEOUT;
                loop {
                    let text = fs::read_text(entry.str_prop("path").unwrap()).await.ok();
                    if text.as_deref() == entry.str_prop("text") {
                        break;
                    }
                    if tokio::time::Instant::now() > deadline {
                        return failed(format!("the file has {text:?}"));
                    }
                    time::sleep(5).await;
                }
                continue;
            }
            other => panic!("entry {other} is not replayed"),
        };
        let Some(actual) = replay.next(&channel).await else {
            let waiting: Vec<_> = replay.done.borrow().iter().filter(|(_, left)| !left.is_empty()).map(|(name, left)| format!("{name}: {left:?}")).collect();
            return failed(format!("did not happen; other things that did: {}", waiting.join("\n    ")));
        };
        // A program that did not start has no process id; the tests' processes keep theirs.
        let never_started = channel.ends_with("killProcessTreeFn") && failed_pids.contains(&recorded.i64_prop("pid")) && actual == obj! {};
        if !never_started && !replay.same(&with_delta(&recorded, true), &with_delta(&actual, false)) {
            return failed(format!("was\n    actual: {}", stringify(&actual)));
        }
        // The TS harness normally records a successful kill without emitting
        // close. Let that fake process exit, unless the scenario itself drives
        // its lifetime (including delayed and unconfirmed exits).
        if channel.ends_with("killProcessTreeFn")
            && let Some(pid) = actual.i64_prop("pid")
            && let Some(child) = entries[..index]
                .iter()
                .rev()
                .find(|prior| prior.str_prop("out") == Some("spawn") && prior.prop("on") == entry.prop("on") && prior.i64_prop("pid") == Some(pid))
            && !entries.iter().any(|event| matches!(event.str_prop("in"), Some("exit" | "error")) && event.prop("process") == child.prop("process"))
        {
            replay.fake(child).exit(None, None);
        }
    }
    time::sleep(30).await;
    let more: Vec<_> = replay.done.borrow().iter().filter(|(_, left)| !left.is_empty()).map(|(name, left)| format!("{name}: {left:?}")).collect();
    if more.is_empty() { Ok(()) } else { Err(format!("also happened: {}", more.join("\n    "))) }
}

/// Moves each report of a background task before the plan updates recorded right before it.
fn reports_first(entries: &mut [Value]) {
    let event = |entry: &Value, kind: &str| entry.str_prop("name") == Some("onEngineEvent") && entry["args"][0].str_prop("type") == Some(kind);
    for at in 0..entries.len() {
        // Every event is followed by the return from it.
        let mut from = at;
        while from >= 2 && event(&entries[from - 2], "plan_update") {
            from -= 2;
        }
        if event(&entries[at], "task_notification") && from < at && at + 2 <= entries.len() {
            entries[from..at + 2].rotate_right(2);
        }
    }
}

/// The other order: a slow disk recorded the plan updates of a turn during the
/// next one. Here they follow the report of their own turn.
fn plans_first(entries: &mut [Value]) {
    let event = |entry: &Value, kind: &str| entry.str_prop("name") == Some("onEngineEvent") && entry["args"][0].str_prop("type") == Some(kind);
    let mut reported = None;
    for at in 0..entries.len() {
        if event(&entries[at], "task_notification") {
            reported = Some(at + 2);
        } else if let Some(to) = reported.filter(|to| *to <= at && at + 2 <= entries.len() && event(&entries[at], "plan_update")) {
            entries[to..at + 2].rotate_right(2);
            reported = Some(to + 2);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let filters: Vec<&String> = args.iter().filter(|arg| !arg.starts_with('-')).collect();
    if args.iter().any(|arg| arg == "--list") {
        return;
    }
    let base = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("kimi-acp-{}", std::process::id()));
    let home = base.join("home");
    std::fs::create_dir_all(&home).unwrap();
    // The terminal tests start real commands with Node.
    let node = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join(if cfg!(windows) { "node.exe" } else { "node" }))
        .find(|file| file.is_file())
        .expect("Node.js on the PATH");
    // SAFETY: no other thread runs yet.
    unsafe {
        for (name, _) in std::env::vars().filter(|(name, _)| re!(r"^(TAROBOT|TAROCUB|KIMI|BRAVE|TAVILY|CODEX|CCTB)_").test(name)) {
            std::env::remove_var(name);
        }
        std::env::set_var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, &home);
        std::env::set_var("TAROBOT_NODE_EXECUTABLE", &node);
        // No engine of this computer can be started from here.
        std::env::set_var("PATH", if cfg!(windows) { r"C:\Windows\System32" } else { "/usr/bin:/bin:/usr/sbin:/sbin" });
    }
    let node = node.to_string_lossy().replace('\\', "\\\\");
    let repo = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..").replace('\\', "\\\\");
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vectors/kimi-acp.json");
    let text = std::fs::read_to_string(file).unwrap();
    let scenarios: Vec<&str> = text.lines().filter(|line| line.starts_with('{')).map(|line| line.trim_end_matches(',')).collect();
    let (next, passed, repeated, failures) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), Mutex::new(Vec::new()));
    let started = std::time::Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |count| count.get().min(8)) {
            scope.spawn(|| {
                while let Some(line) = scenarios.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let index = line.as_ptr() as usize;
                    let name = parse(line).unwrap().str_prop("name").unwrap().to_owned();
                    if !filters.is_empty() && !filters.iter().any(|filter| name.contains(filter.as_str())) {
                        continue;
                    }
                    let attempt = |number: usize| {
                        let own = base.join(format!("{index:x}-{number}"));
                        std::fs::create_dir_all(&own).unwrap();
                        let line = re!(r"\{tmp(\d+)\}").replace_all_with(line, |found| path::join(&[&own.to_string_lossy(), &format!("t{}", found.at(1))]));
                        let line = line.replace("{home}", &home.to_string_lossy()).replace("{node}", &node).replace("{repo}", &repo);
                        let line = re!(r"\{hash12 ([^{}]+)\}").replace_all_with(&line, |found| hash::sha256_hex(found.at(1))[..12].to_owned());
                        // The scenarios run at the same time, and the adapter locks a workspace while Kimi starts there.
                        let line = line.replace("/tmp/kimi-workspace", &path::join(&[&own.to_string_lossy(), "kimi-workspace"]));
                        let scenario = parse(&line).unwrap();
                        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                        let mut entries = scenario.arr_prop("entries").unwrap().clone();
                        match number % 3 {
                            1 => reports_first(&mut entries),
                            2 => plans_first(&mut entries),
                            _ => {}
                        }
                        let work = std::panic::AssertUnwindSafe(|| tokio::task::LocalSet::new().block_on(&runtime, run(entries)));
                        std::panic::catch_unwind(work).unwrap_or_else(|_| Err("panicked".to_owned()))
                    };
                    // Plan updates are read from Kimi's files beside the report they belong to, and timers of
                    // 25 ms run beside other reads, in the original too: on a busy machine such a race can end
                    // another way than recorded. The recorded one has to be among ten attempts, some of
                    // which expect the plan updates right before or right after the report of their turn.
                    let mut result = attempt(0);
                    if result.is_err() {
                        repeated.fetch_add(1, Ordering::Relaxed);
                    }
                    for number in 1..10 {
                        if result.is_err() {
                            result = attempt(number);
                        }
                    }
                    match result {
                        Ok(()) => drop(passed.fetch_add(1, Ordering::Relaxed)),
                        Err(error) => failures.lock().unwrap().push(format!("{name}\n  {error}")),
                    }
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&base);
    let failures = failures.into_inner().unwrap();
    for failure in &failures {
        eprintln!("FAILED {failure}\n");
    }
    let (passed, repeated, seconds) = (passed.into_inner(), repeated.into_inner(), started.elapsed().as_secs_f32());
    println!("{passed} recorded scenarios passed ({repeated} needed another attempt), {} failed in {seconds:.1} s", failures.len());
    if !failures.is_empty() {
        std::process::exit(1);
    }
}
