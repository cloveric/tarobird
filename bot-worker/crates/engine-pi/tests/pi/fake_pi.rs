//! In-process stand-in for `pi --mode rpc`, shaped after frames recorded from
//! Pi 1.5.2. It answers the commands the adapter uses and lets a test script a
//! run. Behaviours copied from the real process are marked "observed".
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::child::{Signal, SpawnOptions};
use tb_engine_kit::{Env, SpawnFn};
use tb_js::json::ValueExt;
use tb_js::json::stringify;
use tb_js::{Deferred, Map, Value, json, re, spawn};

pub type Pi = Rc<FakePi>;
pub type OnCommand = Rc<dyn Fn(&Value, &Pi) -> bool>;
pub type OnPrompt = Rc<dyn Fn(Run)>;
type Entries = Rc<RefCell<Vec<Value>>>;

pub fn model(provider: &str, id: &str) -> Value {
    json!({
        "id": id, "name": id, "provider": provider, "api": "openai-completions", "baseUrl": "http://127.0.0.1:1/v1",
        "reasoning": true, "input": ["text", "image"], "contextWindow": 32000, "maxTokens": 4096,
        "cost": { "input": 1, "output": 2, "cacheRead": 0.1, "cacheWrite": 0 },
    })
}

/// `{ ...value, ...extra }`
pub fn with(mut value: Value, extra: Value) -> Value {
    if let (Some(target), Value::Object(extra)) = (value.as_object_mut(), extra) {
        target.extend(extra);
    }
    value
}

pub fn text_model(provider: &str, id: &str) -> Value {
    with(model(provider, id), json!({ "reasoning": false, "input": ["text"] }))
}

/// Observed: with no usable model Pi reports this object instead of omitting `model`.
pub fn placeholder_model() -> Value {
    json!({
        "id": "unknown", "name": "unknown", "api": "unknown", "provider": "unknown", "baseUrl": "", "reasoning": false, "input": [],
        "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 }, "contextWindow": 0, "maxTokens": 0,
    })
}

/// Session files that outlive one fake process, for tests where a second
/// process opens a session the first one wrote. Observed in Pi 1.6.0's source:
/// a session file is written only once the session holds an assistant message;
/// `fork` ends the new session before the chosen user message, `clone` copies
/// up to the leaf, and both move the process that ran them to the new session.
#[derive(Default)]
pub struct Disk(RefCell<HashMap<String, Entries>>);

impl Disk {
    /// How many sessions there are.
    pub fn count(&self) -> usize {
        self.0.borrow().len()
    }
}

#[derive(Clone, Default)]
pub struct Script {
    /// A real process for it.
    pub pid: Option<u32>,
    /// Opt in to sessions shared between processes through real files.
    pub disk: Option<Rc<Disk>>,
    pub models: Option<Vec<Value>>,
    pub model: Option<Value>,
    pub session_id: Option<String>,
    pub session_file: Option<String>,
    pub thinking_level: Option<String>,
    /// Called for each `prompt` that starts a run. Default: reply "ok" and finish.
    pub prompt: Option<OnPrompt>,
    /// Intercept any command before the default handling; return true when handled.
    pub command: Option<OnCommand>,
    /// Do not answer anything (startup timeout).
    pub silent: bool,
    /// Exit immediately with this code and stderr, before reading a command.
    pub exit_at_start: Option<(i64, &'static str)>,
    pub commands: Vec<Value>,
    /// Answer `switch_session` as cancelled (an extension vetoed it).
    pub cancel_switch: bool,
}

pub fn script() -> Script {
    Script::default()
}

impl Script {
    pub fn on_prompt(mut self, prompt: impl Fn(Run) + 'static) -> Self {
        self.prompt = Some(Rc::new(prompt));
        self
    }

    /// Every run waits for `gate` and then replies `text`.
    pub fn held(self, gate: &Deferred<()>, text: &'static str) -> Self {
        let gate = gate.promise();
        self.on_prompt(move |run| {
            let gate = gate.clone();
            spawn(async move {
                let _ = gate.await;
                run.answer(text);
            });
        })
    }

    pub fn on_command(mut self, command: impl Fn(&Value, &Pi) -> bool + 'static) -> Self {
        self.command = Some(Rc::new(command));
        self
    }

    pub fn models(mut self, models: impl IntoIterator<Item = Value>) -> Self {
        self.models = Some(models.into_iter().collect());
        self
    }

    pub fn commands(mut self, commands: impl IntoIterator<Item = Value>) -> Self {
        self.commands = commands.into_iter().collect();
        self
    }

    pub fn level(mut self, level: &str) -> Self {
        self.thinking_level = Some(level.to_owned());
        self
    }
}

/// Observed: Pi takes a session's id from the header line of the file it opens, whatever the file is called.
fn session_header_id(file: Option<&str>) -> Option<String> {
    let text = std::fs::read_to_string(file?).ok()?;
    let header: Value = serde_json::from_str(text.split('\n').next()?).ok()?;
    header.str_prop("id").filter(|id| !id.is_empty() && header.str_prop("type") == Some("session")).map(str::to_owned)
}

fn file_name_id(file: &str, pattern_with_suffix: bool) -> Option<String> {
    let found = if pattern_with_suffix { re!(r"_([^_/\\]+?)(?:-\d+)?\.jsonl$").exec(file) } else { re!(r"_([^_/\\]+)\.jsonl$").exec(file) };
    Some(found?.at(1).to_owned())
}

pub struct FakePi {
    pub child: FakeChild,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: Env,
    script: Script,
    received: RefCell<Vec<Value>>,
    pub ui_responses: RefCell<Vec<Value>>,
    pub exit_code: Cell<Option<Option<i64>>>,
    /// When true, SIGTERM and stdin EOF are ignored (forces escalation to a tree kill).
    pub stubborn: Cell<bool>,
    /// How long it takes to die once it is told to.
    pub dying_ms: Cell<u64>,
    pub models: RefCell<Vec<Value>>,
    pub state: RefCell<Map<String, Value>>,
    pub steering: RefCell<Vec<String>>,
    pub follow_up: RefCell<Vec<String>>,
    pub entries: RefCell<Entries>,
    pub messages: RefCell<Vec<Value>>,
    active_run: Cell<Option<u64>>,
    runs: Cell<u64>,
    /// Set to move the current position without writing anything, as a move in Pi's tree does.
    pub leaf_override: RefCell<Option<Value>>,
    entry_sequence: Cell<usize>,
    buffer: RefCell<Vec<u8>>,
    ui_listener: RefCell<Option<Rc<dyn Fn()>>>,
}

#[derive(Clone)]
pub struct Run {
    pub id: u64,
    pub command: Value,
    pub pi: Pi,
}

fn usage() -> Value {
    json!({ "input": 80, "output": 20, "cacheRead": 40, "cacheWrite": 0, "totalTokens": 140, "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.001 } })
}

impl Run {
    /// Emit a session event record.
    pub fn emit(&self, event: Value) {
        self.pi.send(event);
    }

    pub fn text(&self) -> String {
        self.command.str_prop("message").unwrap_or_default().to_owned()
    }

    /// Emit a complete assistant reply (message_start, deltas, message_end) for `text`.
    pub fn reply(&self, text: &str) {
        self.reply_with(text, &json!({}));
    }

    /// `extra`: stopReason, errorMessage, thinking
    pub fn reply_with(&self, text: &str, extra: &Value) {
        let pi = &self.pi;
        let model = pi.current_model().unwrap_or_default();
        let reason = extra.str_prop("stopReason").unwrap_or("stop");
        let content = if text.is_empty() { json!([]) } else { json!([{ "type": "text", "text": text }]) };
        let mut message =
            json!({ "role": "assistant", "content": content, "provider": model["provider"], "model": model["id"], "usage": usage(), "stopReason": reason });
        if let Some(error) = extra.prop("errorMessage") {
            message["errorMessage"] = error.clone();
        }
        message["thinkingLevel"] = pi.state.borrow()["thinkingLevel"].clone();
        let update = |event: Value| pi.send(json!({ "type": "message_update", "usage": usage(), "assistantMessageEvent": event }));
        pi.send(json!({ "type": "message_start", "message": { "role": "assistant", "content": [], "stopReason": if reason == "error" { "error" } else { "pending" } } }));
        if let Some(thinking) = extra.str_prop("thinking") {
            update(json!({ "type": "thinking_start", "contentIndex": 0 }));
            update(json!({ "type": "thinking_delta", "contentIndex": 0, "delta": thinking }));
            update(json!({ "type": "thinking_end", "contentIndex": 0, "content": thinking }));
        }
        if !text.is_empty() && reason != "error" {
            let length = tb_js::string::len16(text);
            let half = (length / 2).max(1);
            update(json!({ "type": "text_start", "contentIndex": 0 }));
            update(json!({ "type": "text_delta", "contentIndex": 0, "delta": tb_js::string::head16(text, half) }));
            if length > half {
                update(json!({ "type": "text_delta", "contentIndex": 0, "delta": tb_js::string::tail16(text, length - half) }));
            }
            update(json!({ "type": "text_end", "contentIndex": 0, "content": text }));
        }
        pi.send(json!({ "type": "message_end", "message": message }));
        pi.messages.borrow_mut().push(message.clone());
        pi.append_entry(json!({ "type": "message", "message": message }));
        pi.send(json!({ "type": "turn_end", "message": message, "toolResults": [] }));
    }

    /// Emit a tool call with its execution and result, as one turn.
    pub fn tool(&self, id: &str, name: &str, args: Value, output: &str) {
        self.tool_with(id, name, args, output, false, None);
    }

    pub fn tool_with(&self, id: &str, name: &str, args: Value, output: &str, is_error: bool, parent: Option<&str>) {
        let mut result = json!({ "content": [{ "type": "text", "text": output }] });
        if name == "bash" {
            result["structuredContent"] = json!({ "output": output, "truncated": false, "exit_code": i32::from(is_error) });
        }
        let extra = parent.map_or_else(|| json!({}), |parent| json!({ "parentToolCallId": parent }));
        self.emit(with(json!({ "type": "tool_execution_start", "toolCallId": id, "toolName": name, "args": args }), extra.clone()));
        self.emit(with(
            json!({ "type": "tool_execution_end", "toolCallId": id, "toolName": name, "result": result, "isError": is_error, "durationMs": 5 }),
            extra,
        ));
    }

    /// Replies and finishes.
    pub fn answer(&self, text: &str) {
        self.reply(text);
        self.finish();
    }

    /// Asks with this dialog; the first answer ends the run with `text`.
    pub fn ask(&self, dialog: Value, text: &'static str) {
        let run = self.clone();
        self.pi.on_ui_response(move || run.answer(text));
        self.pi.ui(dialog);
    }

    /// agent_end + agent_settled.
    pub fn finish(&self) {
        self.finish_as(false);
    }

    pub fn finish_as(&self, aborted: bool) {
        if self.pi.active_run.get() != Some(self.id) {
            return;
        }
        self.pi.active_run.set(None);
        self.pi.set("isStreaming", false);
        self.emit(json!({ "type": "agent_end", "messages": [], "willRetry": false }));
        self.emit(json!({ "type": "agent_settled", "aborted": aborted }));
    }
}

impl FakePi {
    pub fn new(pid: u32, command: &str, args: &[String], options: SpawnOptions, script: Script) -> Pi {
        let child = FakeChild::new(pid);
        let models = script
            .models
            .clone()
            .unwrap_or_else(|| vec![model("fakeprov", "dup-model"), text_model("fakeprov", "plain-model"), model("fakeprov2", "dup-model")]);
        let argument = |name: &str| args.iter().position(|arg| arg == name).and_then(|at| args.get(at + 1)).cloned();
        let session_path = argument("--session");
        // Pi names session files `<timestamp>_<id>.jsonl`; a file that exists is identified by its header.
        let resumed = session_header_id(session_path.as_deref()).or_else(|| file_name_id(session_path.as_deref()?, false));
        let session_id = script.session_id.clone().or(resumed).or_else(|| argument("--session-id")).unwrap_or_else(|| "fake-session-1".to_owned());
        let chosen = script.model.clone().or_else(|| models.first().cloned());
        let reasoning = chosen.as_ref().and_then(|model| model.bool_prop("reasoning")) == Some(true);
        let level = script.thinking_level.clone().unwrap_or_else(|| if reasoning { "medium" } else { "off" }.to_owned());
        let mut state = json!({
            "model": chosen.unwrap_or_else(placeholder_model), "thinkingLevel": level, "isStreaming": false, "isCompacting": false,
            "steeringMode": "one-at-a-time", "followUpMode": "one-at-a-time",
        });
        let in_memory = args.iter().any(|arg| arg == "--no-session");
        if !in_memory {
            let synthetic = format!("/synthetic/sessions/2026-01-01T00-00-00-000Z_{session_id}.jsonl");
            state["sessionFile"] = script.session_file.clone().or_else(|| session_path.clone()).unwrap_or(synthetic).into();
        }
        let state = with(state, json!({ "sessionId": session_id, "autoCompactionEnabled": true, "messageCount": 0, "pendingMessageCount": 0 }));
        let pi = Rc::new(FakePi {
            child: child.clone(),
            command: command.to_owned(),
            args: args.to_vec(),
            cwd: options.cwd.unwrap_or_default(),
            env: options.env.unwrap_or_default(),
            received: RefCell::default(),
            ui_responses: RefCell::default(),
            exit_code: Cell::new(None),
            stubborn: Cell::new(false),
            dying_ms: Cell::new(0),
            models: RefCell::new(models),
            state: RefCell::new(state.as_object().unwrap().clone()),
            steering: RefCell::default(),
            follow_up: RefCell::default(),
            entries: RefCell::default(),
            messages: RefCell::default(),
            active_run: Cell::new(None),
            runs: Cell::new(0),
            leaf_override: RefCell::default(),
            entry_sequence: Cell::new(0),
            buffer: RefCell::default(),
            ui_listener: RefCell::default(),
            script,
        });
        if let Some(disk) = pi.script.disk.clone().filter(|_| !in_memory) {
            let file = session_path.unwrap_or_else(|| format!("{}/2026-01-01T00-00-00-000Z_{session_id}.jsonl", argument("--session-dir").unwrap()));
            pi.set("sessionFile", file.as_str());
            let entries = disk.0.borrow_mut().entry(file).or_default().clone();
            pi.entry_sequence.set(entries.borrow().len());
            *pi.entries.borrow_mut() = entries;
        }
        let weak = Rc::downgrade(&pi);
        child.on_kill(move |signal| {
            let Some(pi) = weak.upgrade() else { return true };
            if pi.stubborn.get() && signal != Signal::SIGKILL {
                return true;
            }
            pi.die(if signal == Signal::SIGTERM { Some(143) } else { None }, (signal == Signal::SIGKILL).then_some(signal));
            true
        });
        let owner = pi.clone();
        child.stdin().on_data(move |chunk| owner.receive(chunk));
        let owner = pi.clone();
        child.stdin().on_end(move || {
            if !owner.stubborn.get() {
                owner.exit(Some(0), None);
            }
        });
        if let Some((code, stderr)) = pi.script.exit_at_start {
            let owner = pi.clone();
            spawn(async move {
                tokio::task::yield_now().await;
                owner.child.stderr().write(stderr.to_owned());
                owner.exit(Some(code), None);
            });
        }
        pi
    }

    pub fn session_id(&self) -> String {
        self.state.borrow()["sessionId"].as_str().unwrap().to_owned()
    }

    pub fn set(&self, key: &str, value: impl Into<Value>) {
        self.state.borrow_mut().insert(key.to_owned(), value.into());
    }

    /// Whether a run is going on.
    pub fn running(&self) -> bool {
        self.active_run.get().is_some()
    }

    /// The run that is going on.
    pub fn active(self: &Rc<Self>) -> Run {
        Run { id: self.active_run.get().unwrap(), command: Value::Null, pi: self.clone() }
    }

    /// Called after every answer to a dialog.
    pub fn on_ui_response(&self, listener: impl Fn() + 'static) {
        *self.ui_listener.borrow_mut() = Some(Rc::new(listener));
    }

    pub fn streaming(&self) -> bool {
        self.state.borrow()["isStreaming"] == true
    }

    /// Whether this process has ended, however it ended.
    pub fn exited(&self) -> bool {
        self.exit_code.get().is_some()
    }

    /// Commands of this type, in the order they came.
    pub fn sent(&self, kind: &str) -> Vec<Value> {
        self.received.borrow().iter().filter(|command| command["type"] == kind).cloned().collect()
    }

    pub fn received(&self) -> Vec<Value> {
        self.received.borrow().clone()
    }

    pub fn kinds(&self) -> Vec<String> {
        self.received.borrow().iter().map(|command| command["type"].as_str().unwrap_or_default().to_owned()).collect()
    }

    pub fn has_args(&self, wanted: &[&str]) -> bool {
        self.args.windows(wanted.len()).any(|window| window == wanted)
    }

    /// Ends after `dying_ms`.
    fn die(self: Rc<Self>, code: Option<i64>, signal: Option<Signal>) {
        match self.dying_ms.get() {
            0 => self.exit(code, signal),
            ms => {
                spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                    self.exit(code, signal);
                });
            }
        }
    }

    /// End the process: streams close, then `exit` and `close` fire.
    pub fn exit(&self, code: Option<i64>, signal: Option<Signal>) {
        if self.exit_code.get().is_none() {
            self.exit_code.set(Some(code));
            // `setImmediate`
            let child = self.child.clone();
            spawn(async move {
                for _ in 0..4 {
                    tokio::task::yield_now().await;
                }
                child.exit(code, signal);
            });
        }
    }

    /// Write one stdout record.
    pub fn send(&self, record: Value) {
        self.send_raw(&format!("{}\n", stringify(&record)));
    }

    pub fn send_raw(&self, text: &str) {
        if !self.exited() {
            self.child.stdout().write(text.to_owned());
        }
    }

    pub fn respond(&self, command: &Value, data: Value) {
        self.send(response(command, data));
    }

    pub fn done(&self, command: &Value) {
        self.send(json!({ "id": command["id"], "type": "response", "command": command["type"], "success": true }));
    }

    pub fn fail(&self, command: &Value, error: &str) {
        self.send(json!({ "id": command["id"], "type": "response", "command": command["type"], "success": false, "error": error }));
    }

    /// Ask the client for an extension dialog or send a fire-and-forget UI record.
    pub fn ui(&self, request: Value) {
        self.send(with(json!({ "type": "extension_ui_request" }), request));
    }

    pub fn append_entry(&self, entry: Value) -> Value {
        let entries = self.entries.borrow().clone();
        self.entry_sequence.set(self.entry_sequence.get() + 1);
        let parent = entries.borrow().last().map_or(Value::Null, |last| last["id"].clone());
        let full = with(json!({ "id": format!("e{}", self.entry_sequence.get()), "parentId": parent, "timestamp": "2026-01-01T00:00:00.000Z" }), entry);
        entries.borrow_mut().push(full.clone());
        self.write_session_file();
        full
    }

    fn session_dir(&self) -> String {
        let at = self.args.iter().position(|arg| arg == "--session-dir").unwrap();
        self.args[at + 1].clone()
    }

    /// Disk mode: the file appears with the first assistant message, as Pi's does.
    fn write_session_file(&self) {
        let file = self.state.borrow().get("sessionFile").and_then(Value::as_str).map(str::to_owned);
        let Some(file) = file.filter(|file| self.script.disk.is_some() && !std::path::Path::new(file).exists()) else { return };
        if !self.entries.borrow().borrow().iter().any(|entry| entry["message"]["role"] == "assistant") {
            return;
        }
        std::fs::create_dir_all(std::path::Path::new(&file).parent().unwrap()).unwrap();
        let header = json!({ "type": "session", "version": 3, "id": self.session_id(), "timestamp": "2026-01-01T00:00:00.000Z", "cwd": self.cwd });
        std::fs::write(file, format!("{}\n", stringify(&header))).unwrap();
    }

    fn receive(self: &Rc<Self>, chunk: &[u8]) {
        self.buffer.borrow_mut().extend_from_slice(chunk);
        if !chunk.contains(&b'\n') {
            return;
        }
        loop {
            let line = {
                let mut buffer = self.buffer.borrow_mut();
                let Some(end) = buffer.iter().position(|byte| *byte == b'\n') else { return };
                let line: Vec<u8> = buffer.drain(..=end).collect();
                String::from_utf8(line).unwrap()
            };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(command) = serde_json::from_str::<Value>(&line) else {
                self.send(json!({ "type": "response", "command": "parse", "success": false, "error": "Failed to parse command: bad json" }));
                continue;
            };
            if command["type"] == "extension_ui_response" {
                self.ui_responses.borrow_mut().push(command);
                let listener = self.ui_listener.borrow().clone();
                if let Some(listener) = listener {
                    listener();
                }
                continue;
            }
            self.received.borrow_mut().push(command.clone());
            if self.script.silent || self.script.command.as_ref().is_some_and(|handle| handle(&command, self)) {
                continue;
            }
            self.handle(&command);
        }
    }

    pub fn current_model(&self) -> Option<Value> {
        Some(self.state.borrow()["model"].clone()).filter(|model| model["provider"] != "unknown")
    }

    fn levels(&self) -> Vec<&'static str> {
        if self.current_model().is_some_and(|model| model["reasoning"] == true) { vec!["off", "minimal", "low", "medium", "high"] } else { vec!["off"] }
    }

    fn start_run(self: &Rc<Self>, command: &Value) {
        self.set("isStreaming", true);
        let user = json!({ "role": "user", "content": command.str_prop("message").unwrap_or_default() });
        self.messages.borrow_mut().push(user.clone());
        self.append_entry(json!({ "type": "message", "message": user }));
        self.send(json!({ "type": "agent_start" }));
        self.send(json!({ "type": "turn_start" }));
        self.send(json!({ "type": "message_start", "message": user }));
        self.send(json!({ "type": "message_end", "message": user }));
        self.runs.set(self.runs.get() + 1);
        let run = Run { id: self.runs.get(), command: command.clone(), pi: self.clone() };
        self.active_run.set(Some(run.id));
        let prompt = self.script.prompt.clone();
        spawn(async move {
            tokio::task::yield_now().await;
            match prompt {
                Some(prompt) => prompt(run),
                None => {
                    run.reply("ok");
                    run.finish();
                }
            }
        });
    }

    fn enqueue(&self, follow_up: bool, text: &str) {
        if follow_up { &self.follow_up } else { &self.steering }.borrow_mut().push(text.to_owned());
        self.send(json!({ "type": "queue_update", "steering": *self.steering.borrow(), "followUp": *self.follow_up.borrow() }));
    }

    /// The default answer to a command.
    pub fn handle(self: &Rc<Self>, command: &Value) {
        let text = |key: &str| command.str_prop(key).unwrap_or_default().to_owned();
        let kind = text("type");
        match kind.as_str() {
            "get_state" => {
                let mut state = self.state.borrow().clone();
                state.insert("messageCount".into(), self.messages.borrow().len().into());
                state.insert("pendingMessageCount".into(), (self.steering.borrow().len() + self.follow_up.borrow().len()).into());
                self.respond(command, Value::Object(state));
            }
            "get_available_models" => self.respond(command, json!({ "models": *self.models.borrow() })),
            "get_available_thinking_levels" => self.respond(command, json!({ "levels": self.levels() })),
            "set_model" => {
                let model = self.models.borrow().iter().find(|model| model["provider"] == command["provider"] && model["id"] == command["modelId"]).cloned();
                // Observed: an unknown model and a provider without credentials share this text.
                let Some(model) = model else { return self.fail(command, &format!("Model not found: {}/{}", text("provider"), text("modelId"))) };
                self.set("model", model.clone());
                self.append_entry(json!({ "type": "model_change", "provider": model["provider"], "modelId": model["id"] }));
                let known = self.levels().iter().any(|level| self.state.borrow()["thinkingLevel"] == *level);
                if !known {
                    self.set("thinkingLevel", "off");
                    self.send(json!({ "type": "thinking_level_changed", "level": "off" }));
                }
                self.respond(command, model);
            }
            "set_thinking_level" => {
                // Observed: an unsupported level is clamped silently and still answers success.
                let levels = self.levels();
                let next = if levels.contains(&text("level").as_str()) { text("level") } else { levels.last().unwrap().to_string() };
                if self.state.borrow()["thinkingLevel"] != next.as_str() {
                    self.set("thinkingLevel", next.as_str());
                    self.send(json!({ "type": "thinking_level_changed", "level": next }));
                }
                self.done(command);
            }
            "prompt" => {
                if self.current_model().is_none() {
                    return self.fail(command, "No API key found for the selected model.\n\nUse /login to log into a provider via OAuth or API key. See:\n  /synthetic/pkg/docs/providers.md\n  /synthetic/pkg/docs/models.md");
                }
                if self.streaming() {
                    let Some(behavior) = command.str_prop("streamingBehavior") else {
                        return self.fail(command, "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message.");
                    };
                    self.enqueue(behavior == "followUp", &text("message"));
                    return self.respond(command, json!({ "disposition": "queued" }));
                }
                self.respond(command, json!({ "disposition": "started" }));
                self.start_run(command);
            }
            // Observed: while idle these only park the message; no run starts.
            "steer" | "follow_up" => {
                self.enqueue(kind == "follow_up", &text("message"));
                self.respond(command, json!({ "disposition": "queued" }));
            }
            "clear_queue" => {
                let cleared = json!({ "steering": self.steering.take(), "followUp": self.follow_up.take() });
                self.send(json!({ "type": "queue_update", "steering": [], "followUp": [] }));
                self.respond(command, cleared);
            }
            "abort" => {
                if let Some(id) = self.active_run.get() {
                    self.send(json!({ "type": "message_end", "message": { "role": "assistant", "content": [], "stopReason": "aborted", "errorMessage": "Request was aborted" } }));
                    Run { id, command: Value::Null, pi: self.clone() }.finish_as(true);
                }
                self.done(command);
            }
            "get_session_stats" => self.respond(
                command,
                json!({
                    "sessionId": self.session_id(), "userMessages": 1, "assistantMessages": 1, "toolCalls": 0, "toolResults": 0, "totalMessages": self.messages.borrow().len(),
                    "tokens": { "input": 100, "output": 20, "cacheRead": 40, "cacheWrite": 0, "total": 160 }, "cost": 0.001,
                    "contextUsage": { "tokens": 266, "contextWindow": 32000, "percent": 0.83 },
                }),
            ),
            "get_commands" => {
                let source = json!({ "sourceInfo": { "path": "/synthetic/ext", "source": "local", "scope": "user", "origin": "top-level" } });
                let commands: Vec<Value> = self.script.commands.iter().map(|command| with(command.clone(), source.clone())).collect();
                self.respond(command, json!({ "commands": commands }));
            }
            "get_entries" => {
                let entries = self.entries.borrow().borrow().clone();
                let last = entries.last().map_or(Value::Null, |entry| entry["id"].clone());
                let leaf = self.leaf_override.borrow().clone().unwrap_or(last);
                self.respond(command, json!({ "entries": entries, "leafId": leaf }));
            }
            "get_tree" => {
                let entries = self.entries.borrow().borrow().clone();
                fn children(entries: &[Value], parent: &Value) -> Vec<Value> {
                    let of = entries.iter().filter(|entry| entry["parentId"] == *parent);
                    of.map(|entry| json!({ "entry": entry, "children": children(entries, &entry["id"]) })).collect()
                }
                let leaf = entries.last().map_or(Value::Null, |entry| entry["id"].clone());
                self.respond(command, json!({ "tree": children(&entries, &Value::Null), "leafId": leaf }));
            }
            "get_fork_messages" => {
                let entries = self.entries.borrow().borrow().clone();
                let points = entries.iter().filter(|entry| entry["message"]["role"] == "user");
                let points: Vec<Value> = points.map(|entry| json!({ "entryId": entry["id"], "text": entry["message"]["content"] })).collect();
                self.respond(command, json!({ "messages": points }));
            }
            "get_messages" => self.respond(command, json!({ "messages": *self.messages.borrow() })),
            // Observed: `text` is omitted, not null, when there is none.
            "get_last_assistant_text" => {
                let last = self.messages.borrow().iter().rev().find(|message| message["role"] == "assistant").map(|message| message["content"][0]["text"].clone());
                self.respond(command, last.filter(|text| !text.is_null()).map_or_else(|| json!({}), |text| json!({ "text": text })));
            }
            "set_session_name" => {
                let name = text("name").trim().to_owned();
                if name.is_empty() {
                    return self.fail(command, "Session name cannot be empty");
                }
                self.set("sessionName", name.as_str());
                self.send(json!({ "type": "session_info_changed", "name": name }));
                self.done(command);
            }
            "fork" | "clone" | "new_session" => self.replace_session(command, &kind),
            "compact" => {
                self.send(json!({ "type": "compaction_start", "reason": "manual" }));
                self.send(json!({ "type": "compaction_end", "reason": "manual", "aborted": false, "willRetry": false, "errorMessage": "Nothing to compact (session too small)" }));
                self.fail(command, "Nothing to compact (session too small)");
            }
            "bash" => {
                self.send(json!({ "type": "bash_execution_update", "id": command["id"], "delta": "out\n" }));
                self.respond(command, json!({ "output": "out\n", "exitCode": 0, "cancelled": false, "truncated": false }));
            }
            "export_html" => {
                // As Pi writes it: the whole session as base64 JSON inside the page.
                let file = command.str_prop("outputPath").unwrap_or("/synthetic/export.html");
                let session = json!({ "entries": *self.entries.borrow().borrow(), "systemPrompt": "Synthetic" });
                let page = format!("<html><script id=\"session-data\" type=\"application/json\">{}</script></html>", tb_js::hash::base64(session.to_string()));
                if command.str_prop("outputPath").is_some() {
                    std::fs::write(file, page).unwrap();
                }
                self.respond(command, json!({ "path": file }));
            }
            "set_steering_mode" => {
                self.set("steeringMode", command["mode"].clone());
                self.done(command);
            }
            "set_follow_up_mode" => {
                self.set("followUpMode", command["mode"].clone());
                self.done(command);
            }
            "set_auto_compaction" => {
                self.set("autoCompactionEnabled", command["enabled"].clone());
                self.done(command);
            }
            "set_auto_retry" | "abort_retry" | "abort_bash" => self.done(command),
            "switch_session" => {
                // Observed: Pi switches even to a path that does not exist. Only then does the id come from the file name here.
                let target = text("sessionPath");
                if self.script.cancel_switch {
                    return self.respond(command, json!({ "cancelled": true }));
                }
                if let Some(id) = session_header_id(Some(&target)).or_else(|| file_name_id(&target, true)) {
                    self.set("sessionId", id);
                    self.set("sessionFile", target);
                    *self.entries.borrow_mut() = Entries::default();
                    self.messages.borrow_mut().clear();
                }
                self.respond(command, json!({ "cancelled": false }));
            }
            "cycle_model" | "cycle_thinking_level" => self.respond(command, Value::Null),
            _ => self.fail(command, &format!("Unknown command: {kind}")),
        }
    }

    fn replace_session(self: &Rc<Self>, command: &Value, kind: &str) {
        let entries = self.entries.borrow().borrow().clone();
        let at = entries.iter().position(|entry| entry["id"] == command["entryId"]);
        if kind == "fork" && at.is_none() {
            return self.fail(command, "Invalid entry ID for forking");
        }
        let next = format!("{kind}-{}-{}", self.entry_sequence.get(), u32::from_str_radix(&tb_js::hash::random_hex(3), 16).unwrap());
        let answer =
            if kind == "fork" { json!({ "text": entries[at.unwrap()]["message"]["content"], "cancelled": false }) } else { json!({ "cancelled": false }) };
        self.set("sessionId", next.as_str());
        if let Some(disk) = &self.script.disk {
            // The source's entries stay with the source's file; this process leaves with a copy of the kept part.
            let end = match kind {
                "fork" => at.unwrap(),
                "clone" => entries.len(),
                _ => 0,
            };
            let kept: Entries = Rc::new(RefCell::new(entries[..end].to_vec()));
            let file = format!("{}/2026-01-01T00-00-01-000Z_{next}.jsonl", self.session_dir());
            self.set("sessionFile", file.as_str());
            disk.0.borrow_mut().insert(file, kept.clone());
            *self.entries.borrow_mut() = kept;
            self.write_session_file();
            return self.respond(command, answer);
        }
        self.set("sessionFile", format!("/synthetic/sessions/2026-01-01T00-00-01-000Z_{next}.jsonl"));
        if kind == "new_session" {
            *self.entries.borrow_mut() = Entries::default();
            self.messages.borrow_mut().clear();
        }
        self.respond(command, answer);
    }
}

pub fn response(command: &Value, data: Value) -> Value {
    json!({ "id": command["id"], "type": "response", "command": command["type"], "success": true, "data": data })
}

/// Hands out fake processes and remembers them.
#[derive(Clone)]
pub struct Spawner {
    processes: Rc<RefCell<Vec<Pi>>>,
    script: Rc<dyn Fn(usize, &[String]) -> Script>,
}

impl Spawner {
    pub fn new(script: impl Fn(usize, &[String]) -> Script + 'static) -> Self {
        Self { processes: Rc::default(), script: Rc::new(script) }
    }

    pub fn spawn_fn(&self) -> SpawnFn {
        let spawner = self.clone();
        Rc::new(move |command, args, options| {
            let index = spawner.processes.borrow().len();
            let script = (spawner.script)(index, args);
            // Above the numbers a system gives out, so nothing done to it reaches a real process.
            let pi = FakePi::new(script.pid.unwrap_or(1_000_004_242 + index as u32), command, args, options, script);
            spawner.processes.borrow_mut().push(pi.clone());
            Ok(pi.child.child.clone())
        })
    }

    pub fn all(&self) -> Vec<Pi> {
        self.processes.borrow().clone()
    }

    pub fn count(&self) -> usize {
        self.processes.borrow().len()
    }

    pub fn at(&self, index: usize) -> Pi {
        self.processes.borrow()[index].clone()
    }

    pub fn last(&self) -> Pi {
        self.processes.borrow().last().unwrap().clone()
    }

    pub fn kill_tree(&self, pid: Option<u32>) {
        for pi in self.all().iter().filter(|pi| pi.child.child.pid() == pid) {
            pi.clone().die(None, Some(Signal::SIGKILL));
        }
    }
}
