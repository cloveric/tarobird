//! Repeats what the TypeScript tests did to the TypeScript adapter and compares
//! everything this one does with what that one did. The recordings come from
//! `bot-worker/vectors/deepseek-adapter-recorder.ts`, which explains them.
//!
//! What comes in is repeated in order and at the recorded time. Everything the
//! adapter does in between has to be in the recording with the same content, and
//! everything in the recording has to happen. The order of what it does is
//! compared per conversation partner: the gateway, and each receiver of events.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tb_engine_api::errors::{IncompleteReason, failed_turn_usage, incomplete_details};
use tb_engine_api::{
    AppPlatformTools, ApprovalDecision, ApprovalHandler, ApprovalRequest, ClearGoal, EngineAdapter, EventSink, GoalWatchMode, HistoryChange, HistoryResult,
    HistoryState, HistoryStateInput, QuotaOptions, SetGoal, SteerInput, UserMessageInput, WatchGoal, with_delta,
};
use tb_engine_kit::Env;
use tb_engine_kit::task_input::{bind_task_event_sink, engine_task_input};
use tb_engine_kit::turn_retry::{RetryMode, engine_retry_receipt};
use tb_js::json::ValueExt;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Map, Promise, Res, Value, hash, json, obj, re, spawn, time};
use tokio::time::Instant;

use super::super::*;
use crate::clock;
use crate::deepseek_harness_protocol::{Payload, ReconnectReason, RpcFailure, rpc_error};
use crate::testing::TempRoot;

const NOW: i64 = 1_800_000_000_000;
/// The recordings were made in Shanghai.
const RECORDED_OFFSET_SECONDS: i64 = 28_800;
/// Recordings that cannot be repeated, and why.
const LEFT_OUT: [&str; 1] = [
    // Aborts a reading at a moment that depends on how fast four files are read.
    // The `quota` scripts in deepseek-adapter-scripts.ts cover the same ends.
    "enforces timeoutMs and AbortSignal during connect/request, distinguishes timeout from cancel, and avoids destroy() races",
];

struct Entry {
    kind: String,
    value: Value,
}

impl Entry {
    fn number(&self, key: &str) -> i64 {
        self.value.i64_prop(key).unwrap_or(-1)
    }

    fn text(&self, key: &str) -> &str {
        self.value.str_prop(key).unwrap_or_default()
    }
}

/// What the adapter does.
const DONE: [&str; 8] = ["ask", "event", "progress", "approval", "captured", "return", "handled", "state"];

struct Replay {
    entries: Vec<Entry>,
    met: RefCell<Vec<bool>>,
    /// The entries met, in the order they were met.
    order: RefCell<Vec<usize>>,
    problems: RefCell<Vec<String>>,
    /// Random names: the recorded one and the one made here.
    names: RefCell<HashMap<String, String>>,
    answers: RefCell<HashMap<i64, Deferred<Value>>>,
    /// Answers given before their turn, see `twins`.
    given: RefCell<HashSet<usize>>,
    waits: RefCell<HashMap<i64, Deferred<()>>>,
    decisions: RefCell<HashMap<i64, Deferred<ApprovalDecision>>>,
    activities: RefCell<HashMap<i64, Rc<dyn Fn()>>>,
    signals: RefCell<HashMap<i64, AbortController>>,
    adapters: RefCell<HashMap<i64, DeepSeekHarnessAdapter>>,
    handlers: RefCell<HashMap<i64, ProtocolHandlers>>,
    holds: RefCell<HashMap<i64, bool>>,
    root: TempRoot,
    started: Instant,
    /// Every answer took time. What is asked in one instant is under way together
    /// then, and its order is a matter of chance in the original too.
    unhurried: bool,
}

/// Names are UUIDs of this shape, and quota revisions.
fn names_in(text: &str) -> Vec<std::ops::Range<usize>> {
    let names = re!("00000000-0000-4000-8000-[0-9]{12}|^[0-9a-f]{64}$");
    names.find_iter(text).map(|found| found.start()..found.end()).collect()
}

impl Replay {
    fn new(recording: &Value) -> Rc<Self> {
        let root = TempRoot::new("replay");
        let entries: Vec<_> = recording
            .arr_prop("entries")
            .into_iter()
            .flatten()
            .map(|entry| Entry { kind: entry.str_prop("k").unwrap_or_default().to_owned(), value: entry.clone() })
            .collect();
        Rc::new(Self {
            met: RefCell::new(vec![false; entries.len()]),
            entries,
            order: RefCell::default(),
            problems: RefCell::default(),
            names: RefCell::default(),
            answers: RefCell::default(),
            given: RefCell::default(),
            waits: RefCell::default(),
            decisions: RefCell::default(),
            activities: RefCell::default(),
            signals: RefCell::default(),
            adapters: RefCell::default(),
            handlers: RefCell::default(),
            holds: RefCell::default(),
            root,
            started: Instant::now(),
            unhurried: recording.str_prop("file") == Some("deepseek-adapter-scripts"),
        })
    }

    fn problem(&self, text: String) {
        self.problems.borrow_mut().push(text);
    }

    /// Recorded text as this run has it.
    fn here(&self, text: &str) -> String {
        let names = self.names.borrow();
        let mut out = String::new();
        let mut end = 0;
        for range in names_in(text) {
            out.push_str(&text[end..range.start]);
            out.push_str(names.get(&text[range.clone()]).map_or(&text[range.clone()], String::as_str));
            end = range.end;
        }
        out.push_str(&text[end..]);
        out.replace("<tmp>", self.root.path().to_str().unwrap())
    }

    fn value_here(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.here(text)),
            Value::Array(items) => items.iter().map(|item| self.value_here(item)).collect(),
            Value::Object(object) => Value::Object(object.iter().map(|(key, item)| (self.here(key), self.value_here(item))).collect()),
            other => other.clone(),
        }
    }

    /// Whether a value made here is the recorded one. New names go into `names`.
    fn same(&self, recorded: &Value, made: &Value, names: &mut Vec<(String, String)>) -> bool {
        match (recorded, made) {
            (Value::String(recorded), Value::String(made)) => self.same_text(recorded, made, names),
            (Value::Number(recorded), Value::Number(made)) => recorded.as_f64() == made.as_f64(),
            (Value::Array(recorded), Value::Array(made)) => {
                recorded.len() == made.len() && recorded.iter().zip(made).all(|(recorded, made)| self.same(recorded, made, names))
            }
            (Value::Object(recorded), Value::Object(made)) => {
                recorded.len() == made.len()
                    && recorded
                        .iter()
                        .all(|(key, recorded)| made.get(&self.here(key)).or_else(|| made.get(key)).is_some_and(|made| self.same(recorded, made, names)))
            }
            (recorded, made) => recorded == made,
        }
    }

    fn same_text(&self, recorded: &str, made: &str, names: &mut Vec<(String, String)>) -> bool {
        let recorded = &recorded.replace("<tmp>", self.root.path().to_str().unwrap());
        if recorded.len() != made.len() {
            return false;
        }
        let mut end = 0;
        for range in names_in(recorded) {
            let (name, own) = (&recorded[range.clone()], made.get(range.clone()));
            let Some(own) = own.filter(|_| made.get(end..range.start) == Some(&recorded[end..range.start])) else { return false };
            let known = self.names.borrow().get(name).cloned();
            let known = known.or_else(|| names.iter().find(|(recorded, _)| recorded == name).map(|(_, own)| own.clone()));
            match known {
                Some(known) if known != own => return false,
                Some(_) => {}
                None => names.push((name.to_owned(), own.to_owned())),
            }
            end = range.end;
        }
        made.get(end..) == Some(&recorded[end..])
    }

    /// Finds the entry for something the adapter does.
    fn meet(&self, kind: &str, made: Value) -> Option<usize> {
        let made_object = made.as_object().unwrap();
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.kind != kind || self.met.borrow()[index] {
                continue;
            }
            let mut names = Vec::new();
            let recorded = entry.value.as_object().unwrap();
            let same = made_object.iter().all(|(key, made)| match recorded.get(key) {
                Some(recorded) => self.same(&with_delta(recorded, true), &with_delta(made, false), &mut names),
                None => made.is_null(),
            });
            let is_error = recorded.contains_key("error") && kind != "ask" && kind != "event" && kind != "approval";
            if same && is_error == made_object.contains_key("error") {
                self.names.borrow_mut().extend(names);
                self.met.borrow_mut()[index] = true;
                self.order.borrow_mut().push(index);
                return Some(index);
            }
        }
        self.problem(format!("did what is not recorded: {kind} {}", tb_js::json::stringify(&made)));
        None
    }

    fn all_met_before(&self, end: usize) -> bool {
        let met = self.met.borrow();
        self.entries[..end].iter().zip(&*met).all(|(entry, met)| *met || !DONE.contains(&entry.kind.as_str()))
    }

    /// Lets the adapter do everything recorded before this entry.
    async fn catch_up(&self, end: usize) {
        for round in 0..400 {
            for _ in 0..20 {
                tb_js::next_turn().await;
            }
            if self.all_met_before(end) {
                break;
            }
            if round > 20 {
                // Files are read on another thread.
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        for index in 0..end {
            let entry = &self.entries[index];
            if DONE.contains(&entry.kind.as_str()) && !self.met.borrow()[index] {
                self.met.borrow_mut()[index] = true;
                let next = self.entries.get(end).map_or("the end", |entry| entry.kind.as_str());
                self.problem(format!("did not do before {next} {end}: {index} {}", tb_js::json::stringify(&entry.value)));
            }
        }
    }

    async fn run(self: &Rc<Self>) {
        let mut last_input = -1;
        for index in 0..self.entries.len() {
            let entry = &self.entries[index];
            let due = self.started + Duration::from_millis(entry.number("t").max(0) as u64);
            if due > Instant::now() {
                self.catch_up(index).await;
                tokio::time::sleep_until(due).await;
            }
            if entry.kind == "state" {
                self.catch_up(index).await;
                self.compare_state(index).await;
            } else if !DONE.contains(&entry.kind.as_str()) {
                if entry.number("m") != last_input {
                    self.catch_up(index).await;
                }
                last_input = entry.number("m");
                self.perform(index);
            }
        }
        for _ in 0..200 {
            tb_js::next_turn().await;
        }
    }

    async fn compare_state(&self, index: usize) {
        let entry = &self.entries[index];
        let wanted = String::from_utf8(hash::from_base64(entry.text("content"))).unwrap();
        let place = self.here(entry.text("path"));
        self.met.borrow_mut()[index] = true;
        for _ in 0..200 {
            if std::fs::read_to_string(&place).is_ok_and(|content| content == self.here(&wanted)) {
                return;
            }
            tb_js::next_turn().await;
            std::thread::sleep(Duration::from_millis(1));
        }
        self.problem(format!("goal state: recorded {wanted} but has {:?}", std::fs::read_to_string(&place)));
    }

    fn perform(self: &Rc<Self>, index: usize) {
        let entry = &self.entries[index];
        let value = &entry.value;
        let adapter = || entry.number("a");
        let outcome = || match value.prop("error") {
            Some(error) => Err(error_of(&self.value_here(error))),
            None => Ok(self.value_here(value.prop("value").unwrap_or(&Value::Null))),
        };
        match entry.kind.as_str() {
            "new" => self.create(value),
            "file" => self.write(value),
            "holds" => drop(self.holds.borrow_mut().insert(adapter(), value.bool_prop("held") == Some(true))),
            "abort" => {
                let signal = self.signal(entry.number("signal"));
                signal.abort_with(error_of(value.prop("reason").unwrap()));
            }
            "answer" if self.given.borrow_mut().remove(&index) => {}
            "answer" => {
                for index in self.twins(index) {
                    let answer = self.answers.borrow_mut().remove(&self.entries[index].number("id"));
                    match answer {
                        Some(answer) => drop(answer.settle(outcome())),
                        None => self.problem(format!("nobody asked for the answer {index}")),
                    }
                }
            }
            "done" => {
                let wait = self.waits.borrow_mut().remove(&entry.number("id"));
                match wait {
                    Some(wait) => drop(wait.settle(outcome().map(drop))),
                    None => self.problem(format!("no event waits at {index}")),
                }
            }
            "decision" => {
                let decision = self.decisions.borrow_mut().remove(&entry.number("id"));
                match decision {
                    Some(decision) => drop(decision.settle(outcome().map(|value| decision_of(&value)))),
                    None => self.problem(format!("no approval waits at {index}")),
                }
            }
            "activity" => {
                let active = self.activities.borrow().get(&entry.number("ask")).cloned();
                match active {
                    Some(active) => active(),
                    None => self.problem(format!("no tools installed at {index}")),
                }
            }
            "frame" => {
                let Some(handlers) = self.handlers.borrow().get(&adapter()).cloned() else { return };
                let frame = ServerRequest { rpc_id: entry.text("rpcId").into(), payload: Payload::from_value(self.value_here(value.prop("payload").unwrap())) };
                let handler = if entry.text("channel") == "mux" { handlers.on_mux_frame } else { handlers.on_host_frame };
                self.handled(entry.number("id"), handler(frame));
            }
            "disconnect" => {
                let Some(handler) = self.handlers.borrow().get(&adapter()).and_then(|handlers| handlers.on_disconnect.clone()) else { return };
                drop(handler(error_of(value.prop("error").unwrap())));
            }
            "reconnect" => {
                let Some(handler) = self.handlers.borrow().get(&adapter()).and_then(|handlers| handlers.on_reconnect.clone()) else { return };
                let restarted = value.prop("reason").and_then(|reason| reason.str_prop("reason")) == Some("host-restart");
                let reason = if restarted { ReconnectReason::HostRestart } else { ReconnectReason::Transport };
                self.handled(entry.number("id"), handler(reason));
            }
            "call" => self.call(entry),
            "end" => {}
            other => self.problem(format!("unknown entry {other}")),
        }
    }

    /// This answer, and the same answers to the same question given in the same
    /// instant: who asked which cannot be told, so all of them come at once.
    fn twins(&self, index: usize) -> Vec<usize> {
        let mut twins = vec![index];
        if !self.unhurried {
            return twins;
        }
        let question = |answer: usize| {
            let id = self.entries[answer].number("id");
            self.entries
                .iter()
                .find(|entry| entry_is(entry, "ask") && entry.number("id") == id)
                .map(|entry| (entry.text("method"), entry.value.prop("payload")))
        };
        let content = |answer: usize| (self.entries[answer].value.prop("value"), self.entries[answer].value.prop("error"));
        let now = self.entries[index].number("t");
        for other in index + 1..self.entries.len() {
            if self.entries[other].number("t") != now {
                break;
            }
            let is_twin = entry_is(&self.entries[other], "answer") && question(other) == question(index) && content(other) == content(index);
            if is_twin && self.answers.borrow().contains_key(&self.entries[other].number("id")) {
                self.given.borrow_mut().insert(other);
                twins.push(other);
            }
        }
        twins
    }

    fn handled(self: &Rc<Self>, id: i64, work: Promise<()>) {
        let this = self.clone();
        spawn(async move {
            match work.await {
                Ok(()) => this.meet("handled", json!({ "id": id })),
                Err(error) => this.meet("handled", json!({ "id": id, "error": described(&error) })),
            };
        });
    }

    fn signal(&self, id: i64) -> AbortController {
        self.signals.borrow_mut().entry(id).or_default().clone()
    }

    fn write(&self, value: &Value) {
        let place = PathBuf::from(self.here(value.str_prop("path").unwrap()));
        if value.bool_prop("gone") == Some(true) {
            let _ = std::fs::remove_file(&place);
            let _ = std::fs::remove_dir_all(&place);
        } else if value.bool_prop("directory") == Some(true) {
            std::fs::create_dir_all(&place).unwrap();
        } else {
            std::fs::create_dir_all(place.parent().unwrap()).unwrap();
            std::fs::write(&place, hash::from_base64(value.str_prop("content").unwrap())).unwrap();
        }
    }

    fn create(self: &Rc<Self>, value: &Value) {
        let a = value.i64_prop("a").unwrap();
        let options = self.value_here(value.prop("options").unwrap());
        let text = |key: &str| options.str_prop(key).map(str::to_owned);
        let limit = |key: &str, default: Option<u64>| match options.prop(key) {
            Some(value) => value.as_f64().map(|ms| ms as u64),
            None => default,
        };
        let can = |name: &str| value.arr_prop("can").unwrap().iter().any(|method| method.as_str() == Some(name));
        self.holds.borrow_mut().insert(a, value.bool_prop("holds") == Some(true));
        let gateway = Rc::new(Gateway {
            replay: self.clone(),
            a,
            office: value.f64_prop("office").map(|ms| ms as u64),
            steers: can("steerPrompt"),
            pauses: can("pauseGoalForBudget"),
            cancels: can("cancelPrompt"),
            installs: can("installAppTools"),
            tells_idle: can("desktopIsIdle"),
        });
        let mut made = DeepSeekHarnessAdapterOptions::new(gateway.clone(), text("workspacePath").unwrap());
        made.search_mcp_enabled = options.bool_prop("searchMcpEnabled") == Some(true);
        made.config_path = text("configPath");
        made.goal_state_path = text("goalStatePath");
        made.client_time_zone = text("clientTimeZone");
        if let Some(preset) = text("permissionPreset") {
            use DeepSeekHarnessPermissionPreset::{DangerFullAccess, FullAuto, ReadOnly, WorkspaceWrite};
            made.permission_preset = [ReadOnly, WorkspaceWrite, FullAuto, DangerFullAccess].into_iter().find(|known| known.as_str() == preset).unwrap();
        }
        made.model = options.prop("model").map(|model| DeepSeekHarnessModelSelection {
            provider: model.str_prop("provider").map(str::to_owned),
            model: model.str_prop("model").map(str::to_owned),
            reasoning_effort: model.str_prop("reasoningEffort").map(str::to_owned),
        });
        made.turn_timeout_ms = limit("turnTimeoutMs", made.turn_timeout_ms);
        made.inactivity_timeout_ms = limit("inactivityTimeoutMs", made.inactivity_timeout_ms);
        made.turn_settle_delay_ms = limit("turnSettleDelayMs", Some(made.turn_settle_delay_ms)).unwrap();
        made.background_review_grace_ms = limit("backgroundReviewGraceMs", Some(made.background_review_grace_ms)).unwrap();
        made.subagent_removal_fallback_ms = limit("subagentRemovalFallbackMs", Some(made.subagent_removal_fallback_ms)).unwrap();
        made.shared_home = match value.prop("sharedHome") {
            Some(Value::String(home)) => Some(SharedHome::At(self.here(home))),
            Some(_) => Some(SharedHome::Resolve(Rc::new(move || {
                let asked = gateway.ask("@sharedHome", json!({}));
                Box::pin(async move { Ok(asked.await?.as_str().unwrap().to_owned()) })
            }))),
            None => None,
        };
        made.child_env = value.obj_prop("childEnv").map(|env| {
            let mut own = Env::new();
            env.iter().for_each(|(name, value)| own.set(name.clone(), self.here(value.as_str().unwrap())));
            own
        });
        self.adapters.borrow_mut().insert(a, DeepSeekHarnessAdapter::new(made));
    }

    fn call(self: &Rc<Self>, entry: &Entry) {
        let id = entry.number("id");
        let args = self.value_here(entry.value.prop("args").unwrap());
        let args = args.as_array().cloned().unwrap();
        let input = args.last().filter(|input| input.is_object()).cloned().unwrap_or_else(|| json!({}));
        let first = args.first().and_then(Value::as_str).unwrap_or_default().to_owned();
        let text = {
            let input = input.clone();
            move |key: &str| input.str_prop(key).map(str::to_owned)
        };
        let has = |name: &str| entry.value.arr_prop("has").unwrap().iter().any(|method| method.as_str() == Some(name));
        let signal = entry.value.prop("signal").map(|signal| {
            let own = self.signal(signal.i64_prop("id").unwrap());
            if let Some(reason) = signal.prop("aborted") {
                own.abort_with(error_of(reason));
            }
            own.signal()
        });
        let on_engine_event = has("onEngineEvent").then(|| {
            let this = self.clone();
            let sink: EventSink = Rc::new(move |event| this.event(id, &event));
            bind_task_event_sink(sink, entry.value.str_prop("sinkInput"))
        });
        let on_approval_request = has("onApprovalRequest").then(|| {
            let this = self.clone();
            Rc::new(move |request: ApprovalRequest| this.approval(id, &request)) as ApprovalHandler
        });
        let budget = input.prop("tokenBudget").map(|budget| budget.as_f64().map(|budget| budget as u64));
        let own = self.adapters.borrow().get(&entry.number("a")).cloned().unwrap();
        let method = entry.text("method").to_owned();
        let this = self.clone();
        let returned = move |result: Res<Value>, bound: Option<Value>| {
            let mut made = Map::new();
            made.insert("id".to_owned(), id.into());
            match result {
                Ok(Value::Null) => {
                    let _ = made.insert("value".to_owned(), Value::Null);
                }
                Ok(value) => drop(made.insert("value".to_owned(), value)),
                Err(error) => drop(made.insert("error".to_owned(), described(&error))),
            }
            if let Some(bound) = bound {
                made.insert("bound".to_owned(), bound);
            }
            this.meet("return", Value::Object(made));
        };
        match method.as_str() {
            "supportsSessionSteering" => return returned(Ok(own.supports_session_steering(&first).unwrap().into()), None),
            "getHistoryPreview" => return returned(Ok(history_state(&own.get_history_preview(&first, None).unwrap())), None),
            _ => {}
        }
        let tools = entry.value.prop("tools").map(|_| tools_of(input.prop("appPlatformTools").unwrap()));
        let (progress, captured) = (self.clone(), self.clone());
        let on_progress = has("onProgress").then(|| {
            Rc::new(move |text: &str| {
                progress.meet("progress", json!({ "call": id, "text": text }));
            }) as Rc<dyn Fn(&str)>
        });
        let on_turn_config_captured = has("onTurnConfigCaptured").then(|| {
            Rc::new(move || {
                captured.meet("captured", json!({ "call": id }));
            }) as Rc<dyn Fn()>
        });
        spawn(async move {
            let mut bound = None;
            let result = match method.as_str() {
                "createSession" => own.create_session(0).await.map(|session_id| json!({ "sessionId": session_id })),
                "sendUserMessage" => {
                    let message = UserMessageInput {
                        text: text("text").unwrap(),
                        files: strings(&input, "files"),
                        locale: input.prop("locale").and_then(|locale| serde_json::from_value(locale.clone()).ok()),
                        instructions: text("instructions"),
                        turn_instructions: text("turnInstructions"),
                        app_platform_tools: tools,
                        on_progress,
                        on_approval_request,
                        on_engine_event,
                        workspace_override: text("workspaceOverride"),
                        abort_signal: signal,
                        disable_runtime_timeout: input.bool_prop("disableRuntimeTimeout") == Some(true),
                        engine_override: input.prop("engineOverride").map(|value| serde_json::from_value(value.clone()).unwrap()),
                        on_turn_config_captured,
                        ..UserMessageInput::default()
                    };
                    own.send_user_message(&first, message).await.map(|answer| {
                        obj! { "text": answer.text, "sessionId" ?: answer.session_id, "usage" ?: answer.usage.map(|usage| serde_json::to_value(usage).unwrap()) }
                    })
                }
                "steerActiveTurn" => {
                    let steer = SteerInput {
                        media: Vec::new(),
                        text: text("text").unwrap(),
                        throw_on_error: input.bool_prop("throwOnError") == Some(true),
                        on_outcome: None,
                        native_input: None,
                    };
                    own.steer_active_turn(&first, steer).await.map(Value::Bool)
                }
                "listTasks" => own.list_tasks(&first).await.map(|snapshot| {
                    bound = Some(snapshot.tasks.iter().map(engine_task_input).collect::<Value>());
                    serde_json::to_value(snapshot).unwrap()
                }),
                "stopTask" => {
                    let result = own.stop_task(&first, &text("taskId").unwrap(), text("sourceInputId").as_deref()).await;
                    result.map(|result| serde_json::to_value(result).unwrap())
                }
                "stopBackgroundWork" => {
                    let scope = text("scope").map(|scope| match scope.as_str() {
                        "swarm" => "swarm",
                        "conversation" => "conversation",
                        _ => "all",
                    });
                    let stopped = own.stop_background_work(&first, StopBackground { locale: None, scope }).await;
                    stopped.map(|result| obj! { "stopped": result.stopped, "summary" ?: result.summary })
                }
                "validateExternalSession" => {
                    let info = own.validate_external_session(&first, text("workspaceOverride").as_deref()).await;
                    info.map(|info| serde_json::to_value(info).unwrap())
                }
                "listExternalSessions" => {
                    let rows = own.list_external_sessions(text("cwd").as_deref(), input.f64_prop("limit").map(|limit| limit as usize)).await;
                    rows.map(|rows| serde_json::to_value(rows).unwrap())
                }
                "getContextUsage" => {
                    let usage = own.get_context_usage(&first, text("workspaceOverride").as_deref(), input.bool_prop("passive") == Some(true)).await;
                    usage.map(|usage| serde_json::to_value(usage).unwrap())
                }
                "getThreadGoal" => own.get_thread_goal(&first, None).await.map(goal_response),
                "setThreadGoal" => {
                    let goal = SetGoal { objective: text("objective").unwrap(), token_budget: budget, workspace_override: text("workspaceOverride") };
                    own.set_thread_goal(&first, goal).await.map(goal_response)
                }
                "watchThreadGoal" => {
                    let goal = WatchGoal {
                        is_current_session: None,
                        mode: text("mode").map(|mode| match mode.as_str() {
                            "replace" => GoalWatchMode::Replace,
                            "resume" => GoalWatchMode::Resume,
                            _ => GoalWatchMode::Observe,
                        }),
                        objective: text("objective").unwrap_or_default(),
                        token_budget: budget,
                        workspace_override: text("workspaceOverride"),
                        on_engine_event,
                        on_approval_request,
                        abort_signal: signal,
                    };
                    own.watch_thread_goal(&first, goal).await.map(goal_response)
                }
                "clearThreadGoal" => {
                    let cleared = own.clear_thread_goal(&first, ClearGoal::default()).await;
                    cleared.map(|(cleared, session_id)| obj! { "cleared": cleared, "sessionId" ?: session_id })
                }
                "getHistoryState" => {
                    let input = HistoryStateInput { workspace_override: text("workspaceOverride"), signal, allow_cached: false };
                    own.get_history_state(&first, input).await.map(|state| history_state(&state))
                }
                "forkHistory" => {
                    let change = HistoryChange {
                        anchor: input.prop("anchor").map(|anchor| serde_json::from_value(anchor.clone()).unwrap()),
                        expected_head: input.prop("expectedHead").map(|head| head.as_str().map(str::to_owned)),
                        workspace_override: text("workspaceOverride"),
                        signal,
                    };
                    own.fork_history(&first, change).await.map(|result| history_result(&result))
                }
                "getAccountQuota" => {
                    let options = QuotaOptions {
                        refresh: input.bool_prop("refresh") == Some(true),
                        expected_revision: text("expectedRevision"),
                        signal,
                        timeout_ms: input.f64_prop("timeoutMs").map(|ms| ms as u64),
                        account_proof_key: None,
                    };
                    let result = own.get_account_quota(options).await;
                    result.map(|quota| obj! { "revision": quota.revision, "snapshot": quota.snapshot, "proof" ?: quota.proof })
                }
                "ensureGoalStateLoaded" => own.0.ensure_goal_state_loaded().await.map(|_| Value::Null),
                "configureSession" => own.0.configure_session(&first, None, None).await.map(|confirmed| {
                    confirmed.map_or(Value::Null, |model| {
                        obj! { "provider" ?: model.provider, "model" ?: model.model, "reasoningEffort" ?: model.reasoning_effort }
                    })
                }),
                "destroy" => own.destroy().await.map(|()| Value::Null),
                other => panic!("no method {other}"),
            };
            returned(result, bound);
        });
    }

    /// How the test answered an event or an approval.
    fn reaction<T: Clone + 'static>(
        &self,
        index: Option<usize>,
        waits: &RefCell<HashMap<i64, Deferred<T>>>,
        now: impl FnOnce(&Value) -> T,
        nothing: impl FnOnce() -> Promise<T>,
    ) -> Promise<T> {
        let Some(entry) = index.map(|index| &self.entries[index]) else { return nothing() };
        match entry.text("how") {
            "wait" => {
                let wait = Deferred::new();
                waits.borrow_mut().insert(entry.number("id"), wait.clone());
                wait.promise()
            }
            "throw" => Promise::rejected(error_of(entry.value.prop("error").unwrap())),
            _ => Promise::resolved(now(entry.value.prop("value").unwrap_or(&Value::Null))),
        }
    }

    fn event(&self, call: i64, event: &tb_engine_api::EngineStreamEvent) -> Promise<()> {
        let index = self.meet("event", json!({ "call": call, "event": serde_json::to_value(event).unwrap() }));
        self.reaction(index, &self.waits, |_| (), || Promise::resolved(()))
    }

    fn approval(&self, call: i64, request: &ApprovalRequest) -> tb_js::promise::LocalFuture<'static, Res<ApprovalDecision>> {
        let scopes = request.approval_scopes.map(|scopes| obj! { "once" ?: scopes.once, "session" ?: scopes.session });
        let made = obj! {
            "engine": request.engine.as_str(),
            "toolName": request.tool_name.clone(),
            "toolInput" ?: Some(request.tool_input.clone()).filter(|input| !input.is_null()),
            "cwd" ?: request.cwd.clone(),
            "sessionId" ?: request.session_id.clone(),
            "approvalScopes" ?: scopes,
        };
        let index = self.meet("approval", json!({ "call": call, "request": made }));
        Box::pin(self.reaction(index, &self.decisions, decision_of, || Promise::resolved(ApprovalDecision::Deny)))
    }

    /// Everything that is wrong, with the order of what was met.
    fn report(&self) -> Vec<String> {
        let mut problems = self.problems.take();
        let order = self.order.borrow();
        let partner = |index: usize| {
            let entry = &self.entries[index];
            match entry.kind.as_str() {
                "ask" => (0, entry.number("a"), None),
                "event" | "approval" | "progress" => (1, entry.number("call"), scope_of(&entry.value)),
                _ => (2, index as i64, None),
            }
        };
        let mut last: HashMap<_, usize> = HashMap::new();
        for &index in &*order {
            let last = last.entry(partner(index)).or_default();
            let together = self.unhurried && entry_is(&self.entries[index], "ask") && self.entries[index].number("t") == self.entries[*last].number("t");
            if index < *last && !together {
                problems.push(format!(
                    "out of order: {} after {}",
                    tb_js::json::stringify(&self.entries[index].value),
                    tb_js::json::stringify(&self.entries[*last].value)
                ));
            }
            *last = (*last).max(index);
        }
        problems
    }
}

fn entry_is(entry: &Entry, kind: &str) -> bool {
    entry.kind == kind
}

/// The sub-agent an event is about. Two of them do not wait for each other.
fn scope_of(entry: &Value) -> Option<String> {
    let event = entry.prop("event")?;
    event.str_prop("taskId").or_else(|| event.str_prop("agentId")).map(str::to_owned)
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    value.arr_prop(key).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn goal_response(response: ThreadGoalResponse) -> Value {
    obj! { "goal": response.goal.map(|goal| serde_json::to_value(goal).unwrap()), "sessionId" ?: response.session_id }
}

fn history_state(state: &HistoryState) -> Value {
    obj! {
        "head": state.head.clone(),
        "fork" ?: state.fork.map(|(whole, anchored)| json!({ "whole": whole, "anchored": anchored })),
        "rewind" ?: state.rewind,
        "blocked" ?: state.blocked.map(|blocked| blocked.as_str()),
    }
}

fn history_result(result: &HistoryResult) -> Value {
    match result {
        HistoryResult::Applied { session_id, head, boundary, excluded_input_ids } => obj! {
            "outcome": "applied", "sessionId": session_id.clone(), "head": head.clone(), "boundary": boundary.as_str(),
            "excludedInputIds" ?: excluded_input_ids.clone(),
        },
        HistoryResult::Rejected { reason, detail } => obj! { "outcome": "rejected", "reason": reason.as_str(), "detail" ?: detail.clone() },
        HistoryResult::Unknown { detail, candidate_session_id } => {
            obj! { "outcome": "unknown", "detail" ?: detail.clone(), "candidateSessionId" ?: candidate_session_id.clone() }
        }
    }
}

fn decision_of(value: &Value) -> ApprovalDecision {
    if value.str_prop("behavior") != Some("allow") {
        return ApprovalDecision::Deny;
    }
    ApprovalDecision::Allow {
        session: value.str_prop("scope") == Some("session"),
        updated_input: value.prop("updatedInput").cloned(),
        on_answer_progress: None,
    }
}

fn error_of(value: &Value) -> JsError {
    let message = value.str_prop("message").unwrap_or_default();
    match value.str_prop("name").unwrap_or_default() {
        "DeepSeekHarnessRpcError" => rpc_error(value.str_prop("code").unwrap_or_default(), message, value.prop("details").cloned(), value.str_prop("method")),
        name => {
            let error = JsError::class(vec![&*name.to_owned().leak()].leak(), message);
            match value.str_prop("code") {
                Some(code) => error.with_code(code),
                None => error,
            }
        }
    }
}

fn described(error: &JsError) -> Value {
    let receipt = engine_retry_receipt(error).map(|receipt| {
        obj! {
            "sessionId": receipt.session_id.clone(), "mode": if receipt.mode == RetryMode::Continue { "continue" } else { "input" }, "reason": receipt.reason.as_str(),
            "retryAfterMs" ?: receipt.retry_after_ms, "usage" ?: receipt.usage.clone().map(|usage| serde_json::to_value(usage).unwrap()),
        }
    });
    let incomplete = incomplete_details(error).map(|details| match details.reason {
        IncompleteReason::Placeholder => "placeholder",
        IncompleteReason::Interrupted => "interrupted",
    });
    obj! {
        "name": error.name(),
        "message": error.message(),
        "code" ?: error.code(),
        "reason" ?: error.get("reason").or_else(|| incomplete.map(Value::from)),
        "method" ?: error.get("method"),
        "details" ?: error.data::<RpcFailure>().and_then(|failure| failure.details.clone()),
        "receipt" ?: receipt,
        "usage" ?: failed_turn_usage(error).map(|usage| serde_json::to_value(usage).unwrap()),
    }
}

fn tools_of(value: &Value) -> AppPlatformTools {
    AppPlatformTools {
        background_artifact_signal: None,
        codex_background_artifacts: None,
        definitions: Rc::new(value.arr_prop("definitions").into_iter().flatten().map(|tool| serde_json::from_value(tool.clone()).unwrap()).collect()),
        instructions: value.str_prop("instructions").unwrap_or_default().to_owned(),
        turn_instructions: value.str_prop("turnInstructions").map(str::to_owned),
        execution_instructions: None,
        is_registered: Rc::new(|_| Box::pin(async { Ok(false) })),
        for_session: None,
        register: Rc::new(|_| Box::pin(async { Ok(()) })),
        call: Rc::new(|_| Box::pin(async { Err(JsError::new("a recording calls no tools")) })),
    }
}

struct Gateway {
    replay: Rc<Replay>,
    a: i64,
    office: Option<u64>,
    steers: bool,
    pauses: bool,
    cancels: bool,
    installs: bool,
    tells_idle: bool,
}

impl Gateway {
    fn ask(&self, method: &str, payload: Value) -> Promise<Value> {
        self.ask_with(method, payload, None, |_| ())
    }

    fn ask_with(&self, method: &str, payload: Value, signal: Option<&AbortSignal>, asked: impl FnOnce(i64)) -> Promise<Value> {
        // Whose signal stops the request: the caller's or the adapter's own.
        let by = signal.map(|signal| {
            let signals = self.replay.signals.borrow();
            let caller = signals.iter().find(|(_, caller)| caller.signal().same(signal));
            caller.map_or_else(|| json!("own"), |(id, _)| json!(id))
        });
        let index = self.replay.meet("ask", json!({ "a": self.a, "method": method, "payload": payload, "by": by }));
        if let Some(index) = index {
            asked(self.replay.entries[index].number("id"));
        }
        let nobody = || Promise::rejected(JsError::new("this is not in the recording"));
        self.replay.reaction(index, &self.replay.answers, |value| self.replay.value_here(value), nobody)
    }

    async fn receipt(&self, asked: Promise<Value>) -> Res<Receipt> {
        let answer = asked.await?;
        Ok(Receipt { accepted: answer.bool_prop("accepted") == Some(true), reason: answer.str_prop("reason").map(str::to_owned) })
    }
}

#[async_trait(?Send)]
impl DeepSeekHarnessGateway for Gateway {
    fn holds_desktop_installation(&self) -> bool {
        self.replay.holds.borrow().get(&self.a) == Some(&true)
    }
    async fn desktop_is_idle(&self) -> Res<bool> {
        if !self.tells_idle {
            return Ok(false);
        }
        Ok(self.ask("@desktopIsIdle", json!({})).await?.as_bool() == Some(true))
    }
    fn office_tool_timeout_ms(&self) -> Option<u64> {
        self.office
    }
    async fn install_app_tools(&self, input: DeepSeekAppToolBinding) -> Res<bool> {
        if !self.installs {
            return Ok(false);
        }
        let payload = json!({ "sessionId": input.session_id, "sourceRpcId": input.source_rpc_id });
        let answer = self.ask_with("@installAppTools", payload, None, |id| {
            if let Some(active) = input.on_activity {
                self.replay.activities.borrow_mut().insert(id, active);
            }
        });
        Ok(answer.await?.as_bool() == Some(true))
    }
    async fn cancel_prompt(&self, session_id: &str, source_rpc_id: &str, keep_goal: bool) -> Res<DeepSeekPromptStop> {
        if !self.cancels {
            return Ok(DeepSeekPromptStop::Unsupported);
        }
        let payload = json!({ "sessionId": session_id, "sourceRpcId": source_rpc_id, "keepGoal": keep_goal });
        let answer = self.ask("@cancelPrompt", payload).await?;
        DeepSeekPromptStop::of(Some(&answer))
    }
    fn steers_prompts(&self) -> bool {
        self.steers
    }
    async fn steer_prompt(&self, input: DeepSeekSteerInput) -> Res<DeepSeekPromptSteer> {
        let payload = json!({
            "sessionId": input.session_id, "sourceRpcId": input.source_rpc_id, "expectedTurn": input.expected_turn,
            "requestId": input.request_id, "text": input.text, "clientTimeZone": input.client_time_zone,
        });
        let answer = self.ask("@steerPrompt", payload).await?;
        DeepSeekPromptSteer::of(Some(&answer))
    }
    fn pauses_goals_for_budget(&self) -> bool {
        self.pauses
    }
    async fn pause_goal_for_budget(&self, session_id: &str, goal: &GoalRef) -> Res<DeepSeekBudgetPause> {
        let answer = self.ask("@pauseGoalForBudget", json!({ "sessionId": session_id, "ref": goal.to_value() })).await?;
        DeepSeekBudgetPause::of(Some(&answer))
    }
    async fn connect(&self, handlers: ProtocolHandlers) -> Res {
        self.replay.handlers.borrow_mut().insert(self.a, handlers);
        self.ask("@connect", json!({})).await.map(drop)
    }
    async fn request(&self, method: &str, mut payload: Value, signal: Option<&AbortSignal>) -> Res<Value> {
        if method == "account.getBalance" {
            let here = time::parts_local(clock::now_ms()).unwrap().offset_minutes * 60;
            let offset = std::mem::replace(&mut payload["client"]["timezoneOffsetSeconds"], RECORDED_OFFSET_SECONDS.into());
            assert_eq!(offset.as_i64(), Some(here.into()));
        }
        self.ask_with(method, payload, signal, |_| ()).await
    }
    async fn respond(&self, rpc_id: &str, value: Value) -> Res<Receipt> {
        self.receipt(self.ask("@respond", json!({ "rpcId": rpc_id, "value": value }))).await
    }
    async fn respond_error(&self, rpc_id: &str, error: &ReplyError) -> Res<Receipt> {
        let error = obj! { "code": error.code.clone(), "message": error.message.clone(), "details" ?: error.details.clone() };
        self.receipt(self.ask("@respondError", json!({ "rpcId": rpc_id, "error": error }))).await
    }
    async fn close(&self) -> Res {
        self.ask("@close", json!({})).await.map(drop)
    }
}

fn replay(recording: &Value) -> Vec<String> {
    let (mut problems, adapters) = crate::testing::run_paused(async {
        clock::start(NOW);
        let replay = Replay::new(recording);
        replay.run().await;
        // The gateways point back at the replay.
        let adapters: Vec<_> = replay.adapters.take().into_values().map(|adapter| Rc::downgrade(&adapter.0)).collect();
        drop((replay.handlers.take(), replay.activities.take()));
        (replay.report(), adapters)
    });
    let kept = adapters.iter().filter(|adapter| adapter.strong_count() > 0).count();
    if kept > 0 {
        problems.push(format!("{kept} adapters stay in memory"));
    }
    problems
}

/// `TB_DEEPSEEK_ONLY=<part of a name>` repeats some of them, and
/// `TB_DEEPSEEK_FILE=<path>` those of another file.
#[test]
fn does_what_the_original_did() {
    let kept = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vectors/deepseek-adapter.jsonl");
    let file = std::env::var("TB_DEEPSEEK_FILE").unwrap_or_else(|_| kept.to_owned());
    let only = std::env::var("TB_DEEPSEEK_ONLY").unwrap_or_default();
    let text = std::fs::read_to_string(file).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let next = AtomicUsize::new(0);
    let work = || {
        let (mut count, mut wrong) = (0, 0);
        while let Some(line) = lines.get(next.fetch_add(1, Ordering::Relaxed)) {
            let recording = tb_js::json::parse(line).unwrap();
            let name = format!("{}: {}", recording.str_prop("file").unwrap(), recording.str_prop("name").unwrap());
            // Such a test changed private state of the original.
            let pokes = recording.arr_prop("entries").unwrap().iter().any(|entry| entry.str_prop("k") == Some("poke"));
            let failed = recording.bool_prop("failed") == Some(true);
            if pokes || failed || !name.contains(&only) || LEFT_OUT.iter().any(|left_out| name.ends_with(left_out)) {
                continue;
            }
            count += 1;
            let problems = replay(&recording);
            if !problems.is_empty() {
                wrong += 1;
                let problems: Vec<_> = problems.iter().map(|problem| format!("\n    {}", tb_js::string::head16(problem, 700))).collect();
                eprintln!("--- {name}{}", problems.concat());
            }
        }
        (count, wrong)
    };
    let threads = std::thread::available_parallelism().map_or(1, usize::from).min(6);
    let results: Vec<(usize, usize)> = std::thread::scope(|scope| {
        let running: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        running.into_iter().map(|thread| thread.join().unwrap()).collect()
    });
    let (count, wrong) = results.into_iter().fold((0, 0), |sum, more| (sum.0 + more.0, sum.1 + more.1));
    eprintln!("{count} recordings, {wrong} differ");
    assert!(count > 0 && wrong == 0);
}
