//! Replays what `vectors/engine-codex/recorder.ts` recorded while the original
//! tests ran against the original adapters: the same inputs in the same order
//! and at the same times, and every output must be the same.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use futures_util::FutureExt;
use tb_engine_api::{EngineAdapter, SideSession, with_delta};
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::{Env, SpawnFn};
use tb_js::json::{ValueExt, parse};
use tb_js::{AbortController, AbortSignal, Deferred, Promise, Value, json, obj, re};

use crate::app_server::{CodexAppServerAdapter, WriteGuard};
use crate::process_adapter::ProcessCodexAdapter;

mod values;

type Output = Rc<RefCell<Value>>;

enum Adapter {
    AppServer(CodexAppServerAdapter),
    Process(ProcessCodexAdapter),
}

struct Child {
    fake: FakeChild,
    delivered: Rc<Cell<usize>>,
    sent: Cell<usize>,
}

/// What the recording says about a child beforehand.
#[derive(Clone, Default)]
struct ChildPlan {
    /// The test has replaced the function that kills process trees.
    has_pid: bool,
    /// Which writes fail (from 0), and how.
    failing_writes: HashMap<usize, Value>,
    /// Closing its input fails.
    failing_end: Option<Value>,
    /// Its input breaks while the prompt still waits to be taken.
    breaks_input: bool,
}

/// How the test answered one call of its callback.
struct Planned {
    call: u64,
    /// The type of the event, if it is one.
    kind: Option<String>,
    /// `None`: later, with an `answer` item.
    answer: Option<Value>,
}

pub struct Player {
    root: std::path::PathBuf,
    outputs: RefCell<VecDeque<Output>>,
    /// Written, but not yet read by the fake child.
    unread_writes: RefCell<VecDeque<Output>>,
    adapters: RefCell<HashMap<u64, Rc<Adapter>>>,
    sides: RefCell<HashMap<u64, Rc<dyn SideSession>>>,
    children: RefCell<Vec<Rc<Child>>>,
    controllers: RefCell<HashMap<u64, AbortController>>,
    /// Signals of the adapter, and the recorded number once known.
    own_signals: RefCell<Vec<(AbortSignal, Option<u64>)>>,
    planned: RefCell<HashMap<u64, VecDeque<Planned>>>,
    answers: RefCell<HashMap<u64, Deferred<Value>>>,
    /// Digests with a random key: the recorded one and ours.
    digests: RefCell<HashMap<String, String>>,
    /// Virtual milliseconds spent on finding out that nothing is left to do.
    ahead: Cell<u64>,
    settled: Cell<u64>,
    retries: RefCell<HashMap<u64, tb_engine_kit::turn_retry::EngineRetryReceipt>>,
    child_plans: Vec<ChildPlan>,
    writes: RefCell<HashMap<usize, usize>>,
    /// Where a call of `destroy` ends among other results means nothing.
    destroys: RefCell<std::collections::HashSet<u64>>,
    /// Came before outputs that are recorded first.
    early: RefCell<Vec<Value>>,
    /// The operation each callback was given to, where several run at once:
    /// which of two independent ones goes first within a turn of the loop is
    /// then a matter of how many promises each has, and means nothing.
    owners: Option<HashMap<u64, u64>>,
    polls: Option<Polls>,
    /// How many milliseconds late an output may be.
    patience: u64,
}

/// Some tests start a goal on the real clock and then stop it, so that the
/// polls of the original never came. Ours do, and get the last known answer.
#[derive(Default)]
struct Polls {
    answer: RefCell<Value>,
    extra: Cell<u64>,
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2).map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap()).collect()
}

fn output_bytes(item: &Value) -> Vec<u8> {
    let mut bytes = item.str_prop("hex").map_or_else(|| item.str_prop("text").unwrap_or_default().as_bytes().to_vec(), unhex);
    bytes.extend(item.str_prop("then").unwrap_or_default().as_bytes());
    bytes
}

/// `<RUN "part" n>` stands for `n` times `part`.
fn unfold(text: &str) -> String {
    let runs = re!(r#"<RUN ("(?:[^"\\]|\\.)*") (\d+)>"#, "");
    let (mut out, mut rest) = (String::new(), text);
    while let Some(found) = runs.exec(rest) {
        let whole = found.get(0).unwrap();
        let start = rest.find(whole).unwrap();
        out.push_str(&rest[..start]);
        out.push_str(&parse(found.get(1).unwrap()).unwrap().as_str().unwrap().repeat(found.get(2).unwrap().parse().unwrap()));
        rest = &rest[start + whole.len()..];
    }
    out + rest
}

fn kind_of(args: &[Value]) -> Option<String> {
    args.first()?.str_prop("type").map(str::to_owned)
}

fn is_digest(text: &str) -> bool {
    re!("^[0-9a-f]{64}$", "").test(text)
}

/// In the original some promises more lie between these and their cause.
fn is_loose(output: &Value) -> bool {
    output.str_prop("out") == Some("result") || output.arr_prop("args").is_some_and(|args| kind_of(args).as_deref() == Some("history_anchor"))
}

/// The callbacks in the arguments of a call.
fn each_function(value: &Value, found: &mut dyn FnMut(u64)) {
    match value {
        Value::Object(fields) => {
            if let Some(id) = value.prop("$fn").and_then(Value::as_u64) {
                found(id);
            }
            fields.values().for_each(|field| each_function(field, found));
        }
        Value::Array(entries) => entries.iter().for_each(|entry| each_function(entry, found)),
        _ => {}
    }
}

/// Values that differ from run to run.
fn steady(text: &str) -> String {
    let text = re!(r"attachment-(\d+)-[0-9a-f]{12}", "g").replace_all(text, "attachment-$1-<ID>");
    let text = re!(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z", "g").replace_all(&text, "<TIME>");
    let text = re!(r"ageMs=\d+", "g").replace_all(&text, "ageMs=<N>");
    re!(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", "g").replace_all(&text, "<UUID>")
}

fn each_text(value: &mut Value, change: &dyn Fn(&str) -> String) {
    match value {
        Value::String(text) => *text = change(text),
        Value::Array(items) => items.iter_mut().for_each(|item| each_text(item, change)),
        Value::Object(fields) => fields.values_mut().for_each(|field| each_text(field, change)),
        _ => {}
    }
}

impl Player {
    fn path(&self, name: &str) -> String {
        self.root.join(name).to_string_lossy().into_owned()
    }

    /// Recorded text with this machine's paths.
    fn local(&self, text: &str) -> String {
        unfold(&text.replace("<TMP>", &self.path("tmp")).replace("<CWD>", &self.path("cwd")).replace("<HOME>", &self.path("home")))
    }

    fn recorded(&self, text: &str) -> String {
        text.replace(&self.path("tmp"), "<TMP>").replace(&self.path("cwd"), "<CWD>").replace(&self.path("home"), "<HOME>")
    }

    fn output(&self, value: Value) {
        self.outputs.borrow_mut().push_back(Rc::new(RefCell::new(value)));
    }

    fn child_env(&self, item: &Value) -> Env {
        let mut env = values::env(item.prop("env"));
        // Without one the home directory of whoever runs the tests would count.
        if env.get("CODEX_HOME").is_none() {
            env.set("CODEX_HOME", self.path("home/.codex"));
        }
        env
    }

    /// Runs when the adapter writes, before the child can read it.
    fn write_order(self: &Rc<Self>) -> WriteGuard {
        let this = self.clone();
        Rc::new(move |method| {
            let child = this.children.borrow().len();
            let write: Output = Rc::new(RefCell::new(json!({ "out": "write", "child": child })));
            this.outputs.borrow_mut().push_back(write.clone());
            let index = *this.writes.borrow_mut().entry(child).and_modify(|count| *count += 1).or_insert(0);
            if let Some(failure) = this.child_plans.get(child - 1).and_then(|plan| plan.failing_writes.get(&index)) {
                write.borrow_mut()["method"] = method.into();
                return Err(values::error(Some(failure)));
            }
            this.unread_writes.borrow_mut().push_back(write);
            Ok(())
        })
    }

    fn spawner(self: &Rc<Self>) -> SpawnFn {
        let this = self.clone();
        Rc::new(move |command, args, options| {
            let id = this.children.borrow().len() + 1;
            let env: Value = options.env.as_ref().map_or(Value::Null, |env| env.iter().map(|(key, value)| (key.to_owned(), Value::from(value))).collect());
            this.output(obj! { "out": "spawn", "command": command, "args": args, "cwd" ?: options.cwd, "env": env, "child": id });
            let child = Rc::new(Child { fake: FakeChild::new(0), delivered: Rc::default(), sent: Cell::new(0) });
            this.children.borrow_mut().push(child.clone());
            if let Some(failure) = this.child_plans.get(id - 1).and_then(|plan| plan.failing_end.as_ref()) {
                child.fake.child.stdin().destroy_with(values::error(Some(failure)));
            }
            let breaks_input = this.child_plans.get(id - 1).is_some_and(|plan| plan.breaks_input);
            if breaks_input {
                // More than fits, so that the prompt has to wait behind it.
                drop(child.fake.child.stdin().write(vec![b' '; 1 << 20]));
            }
            let player = this.clone();
            this.watch(id, &child.fake, args.iter().any(|arg| arg == "exec"));
            // After the adapter's own listeners, which it adds right away.
            tb_js::spawn(async move {
                tb_js::next_turn().await;
                if breaks_input {
                    assert!(child.fake.child.stdin().is_write_ended() && child.fake.child.stdin().pending_write_bytes() > 0);
                    player.output(json!({ "out": "end", "child": id }));
                }
                for stream in [child.fake.child.stdout(), child.fake.child.stderr()] {
                    let delivered = child.delivered.clone();
                    stream.on_data(move |chunk| delivered.set(delivered.get() + chunk.len()));
                }
            });
            Ok(this.children.borrow()[id - 1].fake.child.clone())
        })
    }

    fn watch(self: &Rc<Self>, id: usize, fake: &FakeChild, is_exec: bool) {
        let this = self.clone();
        let is_silent = self.child_plans.get(id - 1).is_some_and(|plan| plan.has_pid);
        fake.on_kill(move |signal| {
            if is_silent {
                return true;
            }
            this.output(json!({ "out": "kill", "child": id, "signal": format!("{signal:?}") }));
            true
        });
        if self.child_plans.get(id - 1).is_some_and(|plan| plan.breaks_input) {
            return;
        }
        let (input, this) = (Rc::new(RefCell::new(Vec::new())), self.clone());
        let received = input.clone();
        fake.stdin().on_data(move |chunk| {
            received.borrow_mut().extend_from_slice(chunk);
            if is_exec {
                return;
            }
            loop {
                let end = received.borrow().iter().position(|byte| *byte == b'\n');
                let Some(end) = end else { break };
                let line: Vec<u8> = received.borrow_mut().drain(..=end).collect();
                let write = this.unread_writes.borrow_mut().pop_front().unwrap_or_else(|| {
                    this.output(json!({ "out": "write", "child": id }));
                    this.outputs.borrow().back().unwrap().clone()
                });
                write.borrow_mut()["text"] = String::from_utf8(line).unwrap().into();
            }
        });
        let this = self.clone();
        fake.stdin().on_end(move || {
            if is_exec {
                this.output(json!({ "out": "end", "child": id, "text": String::from_utf8(input.take()).unwrap() }));
            }
        });
    }

    fn call_back(&self, function: u64, args: Vec<Value>) -> Promise<Value> {
        let kind = kind_of(&args);
        let planned = self.planned.borrow_mut().get_mut(&function).and_then(|planned| {
            let index = planned.iter().position(|planned| planned.kind == kind).unwrap_or(0);
            planned.remove(index)
        });
        self.output(obj! { "out": "call", "fn": function, "call" ?: planned.as_ref().map(|planned| planned.call), "args": args });
        match planned {
            Some(Planned { answer: Some(answer), .. }) => match answer.prop("error") {
                Some(error) => Promise::rejected(values::error(Some(error))),
                None => Promise::resolved(answer.prop("value").cloned().unwrap_or_default()),
            },
            Some(Planned { call, .. }) => self.answers.borrow_mut().entry(call).or_default().promise(),
            None => Promise::resolved(Value::Null),
        }
    }

    fn signal(&self, value: Option<&Value>) -> Option<AbortSignal> {
        let value = value?;
        let id = value.prop("$signal")?.as_u64()?;
        let controller = self.controllers.borrow_mut().entry(id).or_default().clone();
        if let Some(reason) = value.prop("reason") {
            controller.abort_with(values::error(Some(reason)));
        }
        Some(controller.signal())
    }

    fn show_signal(self: &Rc<Self>, signal: &AbortSignal) -> Value {
        let given = self.controllers.borrow().iter().find(|(_, controller)| controller.signal().same(signal)).map(|(id, _)| *id);
        if let Some(id) = given {
            return json!({ "$signal": id });
        }
        let known = self.own_signals.borrow().iter().position(|(own, _)| own.same(signal));
        let index = known.unwrap_or_else(|| {
            let index = self.own_signals.borrow().len();
            self.own_signals.borrow_mut().push((signal.clone(), None));
            let this = self.clone();
            signal.on_abort(move |reason| this.output(json!({ "out": "abort", "own": index, "reason": values::error_json(reason) }))).forget();
            index
        });
        if signal.is_aborted() { json!({ "own": index, "reason": values::error_json(&signal.reason().unwrap()) }) } else { json!({ "own": index }) }
    }

    /// Everything that can run without more input or time has run after this:
    /// a stopped clock only moves on when the runtime has nothing else to do.
    async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(1)).await;
        self.ahead.set(self.ahead.get() + 1);
        self.settled.set(self.settled.get() + 1);
    }

    async fn elapse(&self, ms: u64) {
        let ahead = self.ahead.get();
        self.ahead.set(ahead.saturating_sub(ms));
        if ms > ahead {
            // Not `advance`, which would skip what is due in between.
            tokio::time::sleep(Duration::from_millis(ms - ahead)).await;
        }
    }

    async fn next_output(&self) -> Option<Value> {
        // A timer set `n` settlements ago is up to `n` milliseconds late.
        for _ in 0..self.settled.get() + self.patience {
            let is_ready = self.outputs.borrow().front().is_some_and(|output| {
                let output = output.borrow();
                output.str_prop("out") != Some("write") || output.prop("text").is_some() || output.prop("method").is_some()
            });
            if is_ready {
                let output = self.outputs.borrow_mut().pop_front()?;
                return Some(output.take());
            }
            self.settle().await;
        }
        None
    }

    fn child(&self, item: &Value) -> Rc<Child> {
        self.children.borrow()[item.prop("child").and_then(Value::as_u64).unwrap() as usize - 1].clone()
    }

    async fn input(self: &Rc<Self>, item: &Value) {
        match item.str_prop("in").unwrap() {
            "file" => {
                let path = std::path::PathBuf::from(item.str_prop("path").unwrap());
                match item.str_prop("text") {
                    Some(text) => {
                        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                        std::fs::write(path, text).unwrap();
                    }
                    None => drop(std::fs::remove_file(path)),
                }
            }
            "new" => {
                let adapter = match item.str_prop("kind") {
                    Some("process") => Adapter::Process(self.process(item)),
                    _ => Adapter::AppServer(self.app_server(item)),
                };
                self.adapters.borrow_mut().insert(item.prop("adapter").and_then(Value::as_u64).unwrap(), Rc::new(adapter));
            }
            "done" | "write-error" | "end-error" => {}
            "goal" => {
                let adapter = self.adapters.borrow()[&item.prop("adapter").and_then(Value::as_u64).unwrap()].clone();
                let Adapter::AppServer(adapter) = &*adapter else { panic!("goal") };
                adapter.pretend_goal(item.str_prop("thread").unwrap());
            }
            "call" => self.call(item),
            "invoke" => self.invoke(item),
            "answer" => {
                let call = item.prop("call").and_then(Value::as_u64).unwrap();
                let waiting = self.answers.borrow_mut().entry(call).or_default().clone();
                match item.prop("error") {
                    Some(error) => waiting.reject(values::error(Some(error))),
                    None => waiting.resolve(item.prop("value").cloned().unwrap_or_default()),
                };
            }
            "abort" => {
                let controller = self.controllers.borrow_mut().entry(item.prop("signal").and_then(Value::as_u64).unwrap()).or_default().clone();
                controller.abort_with(values::error(item.prop("reason")));
            }
            stream @ ("stdout" | "stderr") => {
                let child = self.child(item);
                let bytes = output_bytes(item);
                child.sent.set(child.sent.get() + bytes.len());
                let pipe = if stream == "stdout" { child.fake.stdout() } else { child.fake.stderr() };
                drop(pipe.write(bytes));
                for _ in 0..1000 {
                    if child.delivered.get() >= child.sent.get() {
                        break;
                    }
                    tb_js::next_turn().await;
                }
            }
            "close" => {
                let child = self.child(item);
                child.fake.exit(item.prop("code").and_then(Value::as_i64), None);
                for _ in 0..1000 {
                    if child.fake.child.closed().is_settled() {
                        break;
                    }
                    tb_js::next_turn().await;
                }
            }
            "stdin-error" => {
                self.child(item).fake.child.stdin().destroy_with(values::error(item.prop("error")));
                tb_js::next_turn().await;
            }
            "child-error" => {
                self.child(item).fake.fail(values::error(item.prop("error")));
                tb_js::next_turn().await;
            }
            other => panic!("the player does not know the input {other}"),
        }
    }

    fn finish(self: &Rc<Self>, op: u64, result: tb_js::Res<Option<Value>>) {
        if let Some(receipt) = result.as_ref().err().and_then(tb_engine_kit::turn_retry::engine_retry_receipt) {
            self.retries.borrow_mut().insert(op, receipt.clone());
        }
        self.output(match result {
            Ok(value) => obj! { "out": "result", "op": op, "value" ?: value },
            Err(error) => json!({ "out": "result", "op": op, "error": values::error_json(&error) }),
        });
    }

    fn call(self: &Rc<Self>, item: &Value) {
        let (op, method) = (item.prop("op").and_then(Value::as_u64).unwrap(), item.str_prop("method").unwrap().to_owned());
        let args = item.arr_prop("args").cloned().unwrap_or_default();
        if method == "destroy" {
            self.destroys.borrow_mut().insert(op);
        }
        let adapter = self.adapters.borrow()[&item.prop("adapter").and_then(Value::as_u64).unwrap()].clone();
        let engine: Rc<dyn EngineAdapter> = match &*adapter {
            Adapter::AppServer(adapter) => Rc::new(adapter.clone()),
            Adapter::Process(adapter) => Rc::new(adapter.clone()),
        };
        let this = self.clone();
        if let Adapter::AppServer(adapter) = &*adapter {
            // Synchronous calls have their result at once.
            let mut inside = Box::pin({
                let (adapter, method, args) = (adapter.clone(), method.clone(), args.clone());
                async move { adapter.call_inside(&method, &args).await }
            });
            match inside.as_mut().now_or_never() {
                Some(Some(result)) => return self.finish(op, result),
                Some(None) => {}
                None => {
                    tb_js::spawn(async move { this.finish(op, inside.await.unwrap()) });
                    return;
                }
            }
        }
        tb_js::spawn(async move {
            if method != "openSideSession" {
                let result = this.clone().perform(engine, method, args).await;
                return this.finish(op, result);
            }
            let opened = engine.open_side_session(this.open_side_input(&args[0])).await;
            let result = opened.map(|side| {
                let shown = json!({ "nativeId": side.native_id() });
                this.sides.borrow_mut().insert(op, side);
                Some(shown)
            });
            this.finish(op, result);
        });
    }

    /// `side.send(...)`, `side.dispose()` or a function of a retry receipt.
    fn invoke(self: &Rc<Self>, item: &Value) {
        let (op, opened) = (item.prop("op").and_then(Value::as_u64).unwrap(), item.prop("opened").and_then(Value::as_u64).unwrap());
        if let Some(receipt) = self.retries.borrow().get(&opened).cloned() {
            if item.str_prop("name") == Some("retry.releaseTools") {
                receipt.release_tools.expect("releaseTools")();
                return self.finish(op, Ok(None));
            }
            let args = item.arr_prop("args").unwrap();
            let ids = args[0].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
            let locale = args.get(2).and_then(Value::as_str).and_then(tb_engine_api::Locale::from_name);
            let (this, done) = (self.clone(), receipt.reconcile_tools.expect("reconcileTools")(ids, self.signal(args.get(1)), locale));
            return tb_js::spawn(async move { this.finish(op, done.await.map(|()| None)) });
        }
        let (op, opened) = (item.prop("op").and_then(Value::as_u64).unwrap(), item.prop("opened").and_then(Value::as_u64).unwrap());
        let (this, side, name) = (self.clone(), self.sides.borrow()[&opened].clone(), item.str_prop("name").unwrap().to_owned());
        let input = item.arr_prop("args").and_then(|args| args.first()).cloned().unwrap_or_default();
        tb_js::spawn(async move {
            let result = if name == "dispose" {
                side.dispose().await.map(|()| None)
            } else {
                side.send(this.side_message(&input)).await.map(|sent| Some(values::response(sent)))
            };
            this.finish(op, result);
        });
    }

    fn fails_writes(&self) -> bool {
        self.child_plans.iter().any(|plan| !plan.failing_writes.is_empty())
    }

    /// The next output that says something about the order of things.
    async fn next_telling_output(self: &Rc<Self>, expected: &Value) -> Option<Value> {
        let is_wanted = |output: &Value| ["out", "op", "fn", "call"].iter().all(|key| output.prop(key) == expected.prop(key));
        let early = self.early.borrow().iter().position(is_wanted);
        if let Some(index) = early {
            return Some(self.early.borrow_mut().remove(index));
        }
        loop {
            let output = self.next_output().await?;
            let op = output.prop("op").and_then(Value::as_u64);
            if op.is_some_and(|op| output.str_prop("out") == Some("result") && self.destroys.borrow().contains(&op)) {
                continue;
            }
            if !is_wanted(&output) && (is_loose(&output) || self.are_independent(expected, &output)) {
                self.early.borrow_mut().push(output);
                continue;
            }
            if expected.str_prop("text").is_some_and(|text| text.contains("thread/goal/get")) || !self.answers_poll(&output).await {
                return Some(output);
            }
        }
    }

    fn are_independent(&self, one: &Value, other: &Value) -> bool {
        let Some(owners) = &self.owners else { return false };
        // `None`: what goes to the child; which operation it is for is not recorded.
        let owner = |output: &Value| {
            let id = |key: &str| output.prop(key).and_then(Value::as_u64);
            id("op").or_else(|| owners.get(&id("fn")?).copied())
        };
        owner(one) != owner(other)
    }

    /// The recorded frame with the ids that our own polls have moved on.
    fn past_polls(&self, item: &Value) -> Value {
        let mut item = item.clone();
        let Some(polls) = &self.polls else { return item };
        let Some(mut frame) = item.str_prop("text").and_then(|text| parse(text).ok()) else { return item };
        if let Some(id) = frame.prop("id").and_then(Value::as_u64) {
            frame["id"] = (id + polls.extra.get()).into();
        }
        if let Some(result) = frame.prop("result").filter(|result| result.prop("goal").is_some()) {
            *polls.answer.borrow_mut() = result.clone();
        }
        item["text"] = (frame.to_string() + "\n").into();
        item
    }

    /// Our own polls, see `Polls`.
    async fn answers_poll(self: &Rc<Self>, output: &Value) -> bool {
        let Some(polls) = &self.polls else { return false };
        let frame = output.str_prop("text").filter(|_| output.str_prop("out") == Some("write")).and_then(|text| parse(text).ok());
        let Some(frame) = frame.filter(|frame| frame.str_prop("method") == Some("thread/goal/get")) else { return false };
        if polls.answer.borrow().is_null() {
            return false;
        }
        polls.extra.set(polls.extra.get() + 1);
        let answer = json!({ "id": frame.prop("id"), "result": *polls.answer.borrow() }).to_string() + "\n";
        self.input(&json!({ "in": "stdout", "child": output.prop("child"), "text": answer })).await;
        true
    }

    /// Whether an output is the recorded one. Signals of the adapter get their
    /// recorded number when they are first seen.
    fn same(&self, expected: &Value, actual: &Value) -> bool {
        match (expected, actual) {
            (Value::Object(_), Value::Object(_)) if expected.prop("$signal").is_some() && actual.prop("own").is_some() => {
                let id = expected.prop("$signal").and_then(Value::as_u64);
                let index = actual.prop("own").and_then(Value::as_u64).unwrap() as usize;
                let mut signals = self.own_signals.borrow_mut();
                let known = signals[index].1.or(id);
                signals[index].1 = known;
                known == id
            }
            (Value::Object(left), Value::Object(right)) => {
                left.iter().all(|(key, value)| right.get(key).is_some_and(|other| self.same(value, other))) && left.len() == right.len()
            }
            (Value::Array(left), Value::Array(right)) => left.len() == right.len() && left.iter().zip(right).all(|(left, right)| self.same(left, right)),
            (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
            (Value::String(left), Value::String(right)) if is_digest(left) && is_digest(right) => {
                self.digests.borrow_mut().entry(left.clone()).or_insert_with(|| right.clone()) == right
            }
            _ => expected == actual,
        }
    }

    /// Without what the port cannot or need not have.
    fn comparable(&self, value: &Value) -> Value {
        let mut value = value.clone();
        each_text(&mut value, &|text| steady(&self.recorded(text)));
        if let Some(method) =
            value.str_prop("text").and_then(|text| parse(text).ok()).as_ref().and_then(|frame| frame.str_prop("method")).filter(|_| self.fails_writes())
        {
            value["method"] = method.into();
            value.as_object_mut().unwrap().shift_remove("text");
        }
        if value.str_prop("out") == Some("end") && self.child_plans.iter().any(|plan| plan.failing_end.is_some() || plan.breaks_input) {
            value.as_object_mut().unwrap().shift_remove("text");
        }
        let kind = value.str_prop("out").unwrap_or_default().to_owned();
        let fields = value.as_object_mut().unwrap();
        for key in ["ms", "turn", "tick", "pending", "name", "pid"] {
            fields.shift_remove(key);
        }
        if let ("abort", Some(index)) = (kind.as_str(), fields.get("own").and_then(Value::as_u64)) {
            let id = self.own_signals.borrow()[index as usize].1;
            fields.shift_remove("own");
            fields.insert("signal".to_owned(), id.into());
        }
        if kind == "spawn" {
            let env = fields.get_mut("env").and_then(Value::as_object_mut);
            if let Some(env) = env.filter(|env| env.get("CODEX_HOME") == Some(&json!("<HOME>/.codex"))) {
                env.shift_remove("CODEX_HOME");
            }
        }
        let failure = if fields.contains_key("error") { "error" } else { "reason" };
        if let Some(error) = fields.get_mut(failure).and_then(Value::as_object_mut) {
            if error.get("code").is_some_and(Value::is_number) {
                error.shift_remove("code");
            }
            if let Some(details) = error.get_mut("details").and_then(Value::as_object_mut) {
                details.retain(|key, _| matches!(key.as_str(), "reason" | "requestRejection" | "nativeRewind" | "setting"));
                if details.is_empty() {
                    error.shift_remove("details");
                }
            }
            for key in ["reconcileTools", "releaseTools"] {
                if let Some(function) = error.get_mut("retry").and_then(|retry| retry.get_mut(key)) {
                    *function = "<function>".into();
                }
            }
        }
        if kind == "call" {
            for event in fields.get_mut("args").and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut) {
                for key in ["delta", "truncated"] {
                    if event.get(key) == Some(&Value::Bool(false)) {
                        event.shift_remove(key);
                    }
                }
                if event.contains_key("onActivity") {
                    event.insert("onActivity".to_owned(), "<function>".into());
                }
            }
        }
        if let Some(opened) = fields.get_mut("value").and_then(Value::as_object_mut).filter(|value| value.contains_key("nativeId")) {
            opened.shift_remove("send");
            opened.shift_remove("dispose");
        }
        value
    }
}

/// The port starts the helper before anyone else gets a turn. It ends with
/// `destroy` all the same, see `process_adapter::tests::a_helper_ends_with_its_adapter`.
const NOT_PLAYED: [&str; 1] = ["prevents a late helper spawn when destroy occurs during asynchronous startup"];

/// Tests that stop the clock under a running goal, see `Polls`.
const FROZEN_POLLS: [&str; 2] =
    ["keeps a final answer streaming beyond one minute", "retains a completed goal's final native turn, with bounded failure (missing end: true)"];

/// `Err` names the first difference.
async fn play(recording: &Value, root: std::path::PathBuf) -> Result<(), String> {
    let mut child_plans: Vec<ChildPlan> = Vec::new();
    let mut writes: HashMap<u64, usize> = HashMap::new();
    for item in recording.arr_prop("items").unwrap() {
        let child = item.prop("child").and_then(Value::as_u64).unwrap_or(0);
        match (item.str_prop("out").or(item.str_prop("in")), child) {
            (Some("spawn"), 1..) => child_plans.push(ChildPlan { has_pid: item.prop("pid").is_some(), ..ChildPlan::default() }),
            (Some("write"), _) => *writes.entry(child).or_default() += 1,
            (Some("write-error"), _) => {
                child_plans[child as usize - 1].failing_writes.insert(writes[&child] - 1, item.prop("error").cloned().unwrap());
            }
            (Some("end-error"), _) => child_plans[child as usize - 1].failing_end = item.prop("error").cloned(),
            (Some("stdin-error"), _) => child_plans[child as usize - 1].breaks_input = true,
            _ => {}
        }
    }
    let name = recording.str_prop("name").unwrap();
    let mut items = recording.arr_prop("items").cloned().unwrap();
    // With limits of a few milliseconds the time of the test itself matters.
    let limits = ["turnTimeoutMs", "turnInactivityTimeoutMs", "threadReadTimeoutMs"];
    let is_hasty = items.iter().any(|item| limits.iter().any(|limit| item.prop(limit).and_then(Value::as_u64).is_some_and(|ms| ms <= 5)));
    let player = Rc::new(Player {
        root,
        outputs: RefCell::default(),
        unread_writes: RefCell::default(),
        adapters: RefCell::default(),
        sides: RefCell::default(),
        children: RefCell::default(),
        controllers: RefCell::default(),
        own_signals: RefCell::default(),
        planned: RefCell::default(),
        answers: RefCell::default(),
        digests: RefCell::default(),
        ahead: Cell::new(0),
        settled: Cell::new(0),
        retries: RefCell::default(),
        child_plans,
        writes: RefCell::default(),
        destroys: RefCell::default(),
        early: RefCell::default(),
        owners: name.contains("several conversations").then(|| {
            let mut owners = HashMap::new();
            for call in items.iter().filter(|item| item.str_prop("in") == Some("call")) {
                let op = call.prop("op").and_then(Value::as_u64).unwrap();
                each_function(call.prop("args").unwrap(), &mut |id| {
                    owners.insert(id, op);
                });
            }
            owners
        }),
        polls: FROZEN_POLLS.iter().any(|part| name.contains(part)).then(Polls::default),
        patience: if is_hasty { 5 * HASTE } else { 5 },
    });
    for name in ["tmp", "cwd/tests", "home"] {
        std::fs::create_dir_all(player.root.join(name)).unwrap();
    }
    // A file of the repository that a test uses as an existing one.
    std::fs::write(player.root.join("cwd/tests/native-search-mcp.test.ts"), "").unwrap();
    items.iter_mut().for_each(|item| each_text(item, &|text| player.local(text)));
    let mut opened = HashMap::new();
    for index in 0..items.len() {
        let item = items[index].clone();
        let (Some(kind), id) = (item.str_prop("out").or(item.str_prop("in")), |key: &str| item.prop(key).and_then(Value::as_u64)) else { continue };
        if kind == "call" && item.prop("out").is_some() {
            let call = id("call").unwrap();
            let answer = items.iter().find(|answer| answer.str_prop("in") == Some("answer") && answer.prop("call").and_then(Value::as_u64) == Some(call));
            let answer = answer.filter(|_| item.prop("pending").is_none()).cloned();
            player.planned.borrow_mut().entry(id("fn").unwrap()).or_default().push_back(Planned {
                call,
                answer,
                kind: kind_of(item.arr_prop("args").unwrap()),
            });
        }
        if kind == "result"
            && let Some(value) = item.prop("value").filter(|value| value.prop("nativeId").is_some())
        {
            for name in ["send", "dispose"] {
                opened.insert(value.prop(name).and_then(|function| function.prop("$fn")).and_then(Value::as_u64), id("op"));
            }
        }
        if kind == "result"
            && let Some(retry) = item.prop("error").and_then(|error| error.prop("retry"))
        {
            for name in ["reconcileTools", "releaseTools"] {
                opened.insert(retry.prop(name).and_then(|function| function.prop("$fn")).and_then(Value::as_u64), id("op"));
            }
        }
        if kind == "invoke" {
            items[index]["opened"] = opened[&id("fn")].into();
        }
    }
    // Output that came before the original could go on arrives together here, too.
    for index in 0..items.len() {
        if items[index].str_prop("in") != Some("stdout") || items[index].prop("hex").is_some() {
            continue;
        }
        let mut more = String::new();
        for later in index + 1..items.len() {
            let item = &items[later];
            if !is_same_run(item) {
                break;
            }
            match item.str_prop("in") {
                None | Some("answer") => {}
                Some("stdout")
                    if !items[later - 1].str_prop("text").is_some_and(|text| items[later - 1].str_prop("in") == Some("stdout") && !text.ends_with('\n'))
                        && item.prop("child") == items[index].prop("child")
                        && item.prop("hex").is_none() =>
                {
                    more += item.str_prop("text").unwrap_or_default();
                    items[later]["in"] = "done".into();
                }
                _ => break,
            }
        }
        items[index]["then"] = more.into();
    }
    for item in items.iter_mut().filter(|_| is_hasty) {
        for limit in limits {
            if let Some(ms) = item.prop(limit).and_then(Value::as_u64) {
                item[limit] = (ms * HASTE).into();
            }
        }
    }
    for (index, item) in items.iter().enumerate() {
        let ms = item.prop("ms").and_then(Value::as_u64).unwrap_or(0)
            * if !is_hasty {
                1
            } else if item.prop("in").is_some() {
                0
            } else {
                HASTE
            };
        if item.prop("in").is_none() || !is_same_run(item) {
            if item.prop("turn").is_some() || ms > 0 {
                player.settle().await;
            }
            player.elapse(ms).await;
        }
        if item.prop("in").is_some() {
            if let Some(output) = player.early.borrow().iter().find(|output| (item.prop("turn").is_some() || ms > 0) && !is_loose(output)) {
                return Err(format!("item {index}\n  not recorded before it: {output}"));
            }
            let mut item = player.past_polls(item);
            each_text(&mut item, &|text| player.digests.borrow().get(text).cloned().unwrap_or_else(|| text.to_owned()));
            player.input(&item).await;
            continue;
        }
        if item.prop("op").and_then(Value::as_u64).is_some_and(|op| item.str_prop("out") == Some("result") && player.destroys.borrow().contains(&op)) {
            continue;
        }
        let actual = player.next_telling_output(item).await;
        let expected = player.comparable(&with_delta(&player.past_polls(item), true));
        let shown = actual.as_ref().map(|actual| player.comparable(&with_delta(actual, false)));
        if !shown.as_ref().is_some_and(|shown| player.same(&expected, shown)) {
            let show = |value: Option<&Value>| value.map_or_else(|| "nothing".to_owned(), |value| value.to_string().chars().take(3000).collect());
            let after: Vec<String> = player.outputs.borrow().iter().take(4).map(|output| show(Some(&player.comparable(&output.borrow())))).collect();
            return Err(format!(
                "item {index}\n  expected {}\n  actual   {}\n  then     {}\n  early    {:?}",
                show(Some(&expected)),
                show(shown.as_ref()),
                after.join("\n           "),
                player.early.borrow()
            ));
        }
    }
    let early = player.early.borrow();
    if early.is_empty() { Ok(()) } else { Err(format!("more than recorded: {early:?}")) }
}

/// The original did not even get a turn of the microtask queue before this input.
fn is_same_run(item: &Value) -> bool {
    item.prop("tick").is_none() && item.prop("turn").is_none() && item.prop("ms").is_none()
}

/// How much slower tests with such limits are played.
const HASTE: u64 = 100;

fn replay(recording: &Value) -> Result<(), String> {
    let root = std::env::temp_dir().canonicalize().unwrap().join(format!("tb-replay-{}", tb_js::hash::uuid()));
    std::fs::create_dir_all(&root).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    let result = tokio::task::LocalSet::new().block_on(&runtime, play(recording, root.clone()));
    let _ = std::fs::remove_dir_all(root);
    result
}

/// `TB_REPLAY=<part of file or name>` plays only some, from `TB_REPLAY_DIR`
/// (the runs before they are packed) if set, else from the kept recordings.
#[test]
fn the_port_does_what_the_original_did() {
    let wanted = std::env::var("TB_REPLAY").unwrap_or_default();
    let recordings: Vec<String> = match std::env::var("TB_REPLAY_DIR") {
        Ok(directory) => {
            let files = |directory: std::path::PathBuf| std::fs::read_dir(directory).unwrap().flatten().map(|file| file.path());
            files(directory.into()).flat_map(files).map(|file| std::fs::read_to_string(file).unwrap()).collect()
        }
        Err(_) => include_str!("../../../../vectors/engine-codex.jsonl").lines().map(str::to_owned).collect(),
    };
    let recordings = recordings.iter().map(|line| parse(line).unwrap()).filter(|recording| {
        let name = format!("{} {}", recording.str_prop("file").unwrap(), recording.str_prop("name").unwrap());
        let reaches_inside = recording.arr_prop("items").unwrap().iter().any(|item| item.str_prop("in") == Some("private"));
        name.contains(&wanted) && !reaches_inside && !NOT_PLAYED.iter().any(|part| name.contains(part))
    });
    let recordings: Vec<Value> = recordings.collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let play_some = || {
        let mut failures = Vec::new();
        while let Some(recording) = recordings.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
            let result = std::panic::catch_unwind(|| replay(recording)).unwrap_or_else(|panic| {
                Err(panic.downcast_ref::<String>().cloned().or(panic.downcast_ref::<&str>().map(|text| (*text).to_owned())).unwrap_or_default())
            });
            if let Err(difference) = result {
                failures.push(format!("DIFF {} {}\n  {difference}\n", recording.str_prop("file").unwrap(), recording.str_prop("name").unwrap()));
            }
        }
        failures
    };
    let failures: Vec<String> = std::thread::scope(|scope| {
        let players: Vec<_> = (0..4).map(|_| scope.spawn(play_some)).collect();
        players.into_iter().flat_map(|player| player.join().unwrap()).collect()
    });
    eprintln!("played {} recordings", recordings.len());
    assert!(failures.is_empty(), "{} of {} recordings differ\n{}", failures.len(), recordings.len(), failures.join("\n"));
}
