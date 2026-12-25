//! A scripted Codex for the tests that are written by hand: `codex app-server`
//! answers every request with something ordinary unless told otherwise, and
//! `codex exec` says one sentence.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::{SpawnFn, SpawnOptions};
use tb_js::json::{ValueExt, parse};
use tb_js::{Value, json};

/// One thread, and a clock that jumps to the next timer when nothing else happens.
pub fn run(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work);
}

/// Waits until it is so, or fails.
#[track_caller]
pub fn until(is_so: impl Fn() -> bool) -> impl Future<Output = ()> {
    let caller = std::panic::Location::caller();
    async move {
        for _ in 0..2000 {
            if is_so() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("never happened: {caller}");
    }
}

/// Everything that is already due runs.
pub async fn settle() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

#[derive(Default)]
struct State {
    children: RefCell<Vec<(FakeChild, Vec<String>, SpawnOptions)>>,
    requests: RefCell<Vec<Value>>,
    /// Requests of these methods wait for `release`.
    holds: RefCell<HashSet<String>>,
    held: RefCell<Vec<(FakeChild, Value)>>,
    results: RefCell<HashMap<String, Value>>,
    errors: RefCell<HashMap<String, String>>,
    exits_late: Cell<bool>,
    kills: Cell<usize>,
    turns: Cell<usize>,
}

#[derive(Clone, Default)]
pub struct Peer(Rc<State>);

impl Peer {
    pub fn spawn(&self) -> SpawnFn {
        let this = self.clone();
        Rc::new(move |_, args, options| {
            let fake = FakeChild::new(0);
            this.0.children.borrow_mut().push((fake.clone(), args.to_vec(), options));
            let is_exec = args.iter().any(|arg| arg == "exec");
            let (peer, child, text) = (this.clone(), fake.clone(), RefCell::new(String::new()));
            fake.stdin().on_data(move |chunk| {
                text.borrow_mut().push_str(std::str::from_utf8(chunk).unwrap());
                loop {
                    let end = text.borrow().find('\n');
                    let Some(end) = end.filter(|_| !is_exec) else { break };
                    let line: String = text.borrow_mut().drain(..=end).collect();
                    peer.receive(&child, parse(&line).unwrap());
                }
            });
            if is_exec {
                let child = fake.clone();
                fake.stdin().on_end(move || {
                    let said = [
                        json!({ "type": "thread.started", "thread_id": "exec-thread" }),
                        json!({ "type": "item.completed", "item": { "type": "agent_message", "text": "said by exec" } }),
                        json!({ "type": "turn.completed" }),
                    ];
                    said.iter().for_each(|line| say(&child, line));
                    child.exit(Some(0), None);
                });
            }
            let (state, child) = (Rc::downgrade(&this.0), fake.child.clone());
            fake.on_kill(move |_| {
                let Some(state) = state.upgrade() else { return true };
                state.kills.set(state.kills.get() + 1);
                if !state.exits_late.get() {
                    let killed = state.children.borrow().iter().find(|(fake, ..)| fake.child.same(&child)).map(|(fake, ..)| fake.clone());
                    tb_js::spawn(async move { killed.unwrap().exit(Some(0), None) });
                }
                true
            });
            Ok(fake.child)
        })
    }

    fn receive(&self, child: &FakeChild, message: Value) {
        self.0.requests.borrow_mut().push(message.clone());
        if message.prop("id").is_none() || message.prop("method").is_none() {
            return;
        }
        if self.0.holds.borrow().contains(message.str_prop("method").unwrap()) {
            self.0.held.borrow_mut().push((child.clone(), message));
            return;
        }
        let (this, child) = (self.clone(), child.clone());
        tb_js::spawn(async move { this.reply(&child, &message) });
    }

    fn reply(&self, child: &FakeChild, message: &Value) {
        if child.child.has_exited() {
            return;
        }
        let (id, method) = (message["id"].clone(), message.str_prop("method").unwrap());
        if let Some(error) = self.0.errors.borrow().get(method) {
            return say(child, &json!({ "id": id, "error": { "code": -32603, "message": error } }));
        }
        let given = self.0.results.borrow().get(method).cloned();
        let result = given.unwrap_or_else(|| match method {
            "thread/start" => json!({ "thread": { "id": "thread-1" } }),
            "thread/resume" => json!({ "thread": { "id": message["params"]["threadId"] } }),
            "thread/turns/list" => json!({ "data": [{ "id": "turn-1", "status": "completed" }], "nextCursor": null }),
            "thread/goal/get" => json!({ "goal": null }),
            "thread/fork" => json!({ "thread": { "id": "fork-1", "ephemeral": false } }),
            "turn/start" => {
                self.0.turns.set(self.0.turns.get() + 1);
                json!({ "turn": { "id": format!("turn-{}", self.0.turns.get()) } })
            }
            _ => json!({}),
        });
        say(child, &json!({ "id": id, "result": result }));
    }

    pub fn answers(&self, method: &str, result: Value) {
        self.0.results.borrow_mut().insert(method.to_owned(), result);
    }

    pub fn refuses(&self, method: &str, message: &str) {
        self.0.errors.borrow_mut().insert(method.to_owned(), message.to_owned());
    }

    /// Undoes `refuses`.
    pub fn accepts(&self, method: &str) {
        self.0.errors.borrow_mut().remove(method);
    }

    pub fn holds(&self, method: &str) {
        self.0.holds.borrow_mut().insert(method.to_owned());
    }

    /// Answers what waits, and holds nothing any more.
    pub fn release(&self) {
        self.0.holds.borrow_mut().clear();
        for (child, message) in self.0.held.take() {
            self.reply(&child, &message);
        }
    }

    /// A kill ends no child until `release_exits`.
    pub fn delays_exits(&self) {
        self.0.exits_late.set(true);
    }

    pub fn release_exits(&self) {
        self.0.exits_late.set(false);
        let children = self.0.children.borrow().clone();
        children.iter().for_each(|(child, ..)| child.exit(Some(0), None));
    }

    /// A notification or request of the newest child.
    pub fn says(&self, message: Value) {
        let child = self.0.children.borrow().last().unwrap().0.clone();
        say(&child, &message);
    }

    pub fn notifies(&self, method: &str, params: Value) {
        self.says(json!({ "method": method, "params": params }));
    }

    pub fn child(&self) -> FakeChild {
        self.0.children.borrow().last().unwrap().0.clone()
    }

    pub fn starts(&self) -> usize {
        self.0.children.borrow().len()
    }

    /// The arguments and the options of every start.
    pub fn starts_with(&self) -> Vec<(Vec<String>, SpawnOptions)> {
        self.0.children.borrow().iter().map(|(_, args, options)| (args.clone(), options.clone())).collect()
    }

    pub fn all_ended(&self) -> bool {
        self.0.children.borrow().iter().all(|(child, ..)| child.child.has_exited())
    }

    pub fn kills(&self) -> usize {
        self.0.kills.get()
    }

    /// What was asked with this method.
    pub fn requests(&self, method: &str) -> Vec<Value> {
        self.0.requests.borrow().iter().filter(|request| request.str_prop("method") == Some(method)).cloned().collect()
    }

    /// Messages without a method: the adapter's answers.
    pub fn answered(&self) -> Vec<Value> {
        self.0.requests.borrow().iter().filter(|request| request.prop("method").is_none()).cloned().collect()
    }

    pub async fn asked(&self, method: &str, times: usize) {
        until(|| self.requests(method).len() >= times).await;
    }
}

fn say(child: &FakeChild, message: &Value) {
    drop(child.stdout().write(format!("{message}\n")));
}
