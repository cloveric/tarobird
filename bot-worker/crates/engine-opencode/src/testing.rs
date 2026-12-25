//! Shared by the tests of both adapters.
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tb_engine_api::{ApprovalDecision, ApprovalHandler, ApprovalRequest, EngineStreamEvent, EventSink, UserMessageInput, event_sink};
use tb_js::json::ValueExt;
use tb_js::{Value, json};

/// Runs a test on one thread, like the worker.
pub fn run(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        tokio::time::timeout(Duration::from_secs(60), work).await.expect("the test hangs");
    });
}

/// Runs a test with a clock that jumps to the next timer when nothing else
/// happens.
pub fn run_paused(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work);
}

pub async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// Waits until `check` holds; fails the test if it does not within 10 s.
pub async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        sleep(5).await;
    }
}

/// A directory under the system's temporary one, removed at the end.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("tb-opencode-{name}-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&path).unwrap();
        Self(std::fs::canonicalize(path).unwrap())
    }
    pub fn text(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
    pub fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
    pub fn write(&self, name: &str, content: impl AsRef<[u8]>) -> String {
        let path = self.path(name);
        std::fs::write(&path, content).unwrap();
        path
    }
    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }
    /// The environment of a scripted engine: `PATH` holds `node` and nothing
    /// else, so that no real engine can ever be found.
    #[cfg(unix)]
    pub fn env(&self) -> tb_engine_kit::Env {
        let bin = self.0.join("bin");
        if !bin.exists() {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let node = std::env::split_paths(&path).map(|dir| dir.join("node")).find(|file| file.is_file()).expect("node");
            std::fs::create_dir(&bin).unwrap();
            std::os::unix::fs::symlink(node, bin.join("node")).unwrap();
        }
        let mut env = tb_engine_kit::Env::new();
        env.set("PATH", bin.to_string_lossy());
        env.set("HOME", self.text());
        env
    }

    /// A copy of a program of `tests/fixtures`, ready to run.
    #[cfg(unix)]
    pub fn program(&self, name: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let fixture = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let path = self.write(name, std::fs::read(fixture).unwrap());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn message(text: &str) -> UserMessageInput {
    UserMessageInput { text: text.to_owned(), ..UserMessageInput::default() }
}

/// What an event sink received, as JSON.
#[derive(Clone, Default)]
pub struct Events(Rc<RefCell<Vec<Value>>>);

impl Events {
    pub fn sink(&self) -> EventSink {
        let events = self.0.clone();
        event_sink(move |event: EngineStreamEvent| events.borrow_mut().push(json!(event)))
    }
    /// A message whose events are received here.
    pub fn message(&self, text: &str) -> UserMessageInput {
        UserMessageInput { on_engine_event: Some(self.sink()), ..message(text) }
    }
    pub fn all(&self) -> Vec<Value> {
        self.0.borrow().clone()
    }
    pub fn of(&self, kind: &str) -> Vec<Value> {
        self.all().into_iter().filter(|event| event.str_prop("type") == Some(kind)).collect()
    }
    /// The scoped events whose scope has this label.
    pub fn of_scope(&self, label: &str) -> Vec<Value> {
        let scoped = self.of("scoped").into_iter();
        scoped.filter(|event| event.pointer("/scope/label").and_then(Value::as_str) == Some(label)).collect()
    }
}

/// `toMatchObject`: objects may have more fields than expected.
pub fn matches(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => expected.iter().all(|(key, value)| actual.get(key).is_some_and(|actual| matches(actual, value))),
        (Value::Array(actual), Value::Array(expected)) => {
            actual.len() == expected.len() && actual.iter().zip(expected).all(|(actual, expected)| matches(actual, expected))
        }
        _ => tb_js::json::stringify(actual) == tb_js::json::stringify(expected),
    }
}

#[track_caller]
pub fn expect(actual: impl serde::Serialize, expected: Value) {
    let actual = serde_json::to_value(actual).unwrap();
    assert!(matches(&actual, &expected), "{actual}\n  does not match\n{expected}");
}

/// Answers every request with `decide` and keeps the requests.
pub fn approver(decide: impl Fn(&ApprovalRequest) -> ApprovalDecision + 'static) -> (ApprovalHandler, Rc<RefCell<Vec<ApprovalRequest>>>) {
    let requests = Rc::new(RefCell::new(Vec::new()));
    let seen = requests.clone();
    let handler: ApprovalHandler = Rc::new(move |request| {
        let decision = decide(&request);
        seen.borrow_mut().push(request);
        Box::pin(async move { Ok(decision) })
    });
    (handler, requests)
}

pub fn allow(session: bool, updated_input: Option<Value>) -> ApprovalDecision {
    ApprovalDecision::Allow { session, updated_input, on_answer_progress: None }
}

/// The order of an event's fields says nothing.
pub fn sorted(value: &Value) -> Value {
    let mut fields: Vec<_> = value.as_object().unwrap().iter().collect();
    fields.sort_by_key(|(key, _)| key.as_str());
    json!(fields)
}

/// The recorded results of the TypeScript original.
pub fn vectors(name: &str) -> Value {
    let path = format!("{}/../../vectors/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    tb_js::json::parse(&text).unwrap()
}

/// Compares with recorded values and reports every difference at the end.
#[derive(Default)]
pub struct Check {
    count: usize,
    failures: Vec<String>,
}

impl Check {
    pub fn same(&mut self, label: &str, actual: impl serde::Serialize, expected: &Value) {
        self.count += 1;
        let (actual, expected) = (tb_js::json::stringify(&actual), tb_js::json::stringify(expected));
        if actual != expected {
            self.failures.push(format!("{label}\n  rust: {actual}\n  node: {expected}"));
        }
    }
    pub fn finish(self, at_least: usize) {
        assert!(self.count >= at_least, "only {} cases were compared", self.count);
        let shown = self.failures.iter().take(20).cloned().collect::<Vec<_>>().join("\n");
        assert!(self.failures.is_empty(), "{} of {} differ:\n{shown}", self.failures.len(), self.count);
        println!("{} recorded results", self.count);
    }
}
