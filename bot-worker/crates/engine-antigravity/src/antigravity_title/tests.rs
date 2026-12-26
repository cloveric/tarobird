//! `tests/antigravity-title.test.ts`: the test plays `agy acp` and its local
//! service, over a real loopback socket.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use tb_engine_api::errors::failed_turn_usage;
use tb_engine_api::{EngineAdapter, OpenTitleInput, SideMessage, event_sink};
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::loopback_json::fake::{Answer, Asked, LoopbackServer};
use tb_js::{AbortController, obj, re};

use super::*;
use crate::antigravity_acp_adapter::{AntigravityAcpAdapter, AntigravityAcpAdapterOptions};

const TITLE: &str = "{\"title\":\"Backup drive\"}";

fn catalog() -> Value {
    json!({
        "defaultAgentModelId": "gemini-4-neon-high",
        "models": {
            "gemini-4-neon-high": { "model": "M_NEON_HIGH" }, "gemini-4-neon-low": { "model": "M_NEON_LOW" },
            "gemini-3.1-flash-lite": { "model": "M_LITE" }, "gpt-oss-120b-medium": { "model": "M_OSS" }, "broken": {},
        },
    })
}

/// agy sends counts as strings.
fn usage() -> Value {
    json!({ "inputTokens": "60", "outputTokens": "39", "thinkingOutputTokens": "30", "cacheReadTokens": "40", "cacheWriteTokens": "0" })
}

fn spent() -> AdapterUsage {
    AdapterUsage { input_tokens: 60, output_tokens: 39, cached_tokens: Some(40), estimated_cost_usd: Some(0.000771), ..AdapterUsage::default() }
}

#[derive(Clone)]
enum Reply {
    Json(u16, Value),
    Text(u16, &'static str),
    Never,
}

struct Script {
    /// Answers to `GetAvailableModels` before the catalog.
    models: Vec<Reply>,
    answer: Reply,
    silent: bool,
}

impl Default for Script {
    fn default() -> Self {
        let answer = json!({ "response": TITLE, "stopReason": "STOP_REASON_STOP_PATTERN", "usage": usage() });
        Self { models: Vec::new(), answer: Reply::Json(200, answer), silent: false }
    }
}

struct Spawned {
    args: Vec<String>,
    options: SpawnOptions,
    stdin: Rc<RefCell<String>>,
    child: FakeChild,
}

/// The program, every process it was started as and the service they share.
#[derive(Clone)]
struct Agy {
    server: Rc<LoopbackServer>,
    spawned: Rc<RefCell<Vec<Spawned>>>,
    kills: Rc<Cell<usize>>,
    looks: Rc<Cell<usize>>,
    spawn_fn: SpawnFn,
    kill_fn: KillTreeFn,
    list_listeners: ListListenersFn,
}

fn agy(script: Script) -> Agy {
    let Script { models, answer, silent } = script;
    let models = RefCell::new(VecDeque::from(models));
    let server = Rc::new(LoopbackServer::start(move |asked: &Asked| {
        let reply = if method(asked) == "GetAvailableModels" {
            models.borrow_mut().pop_front().unwrap_or_else(|| Reply::Json(200, json!({ "response": catalog() })))
        } else {
            answer.clone()
        };
        match reply {
            Reply::Json(status, body) => Answer::json(status, &body),
            Reply::Text(status, text) => Answer::Reply(status, text.to_owned()),
            Reply::Never => Answer::Never,
        }
    }));
    let (spawned, kills, looks) = (Rc::<RefCell<Vec<Spawned>>>::default(), Rc::<Cell<usize>>::default(), Rc::<Cell<usize>>::default());
    let spawn_fn: SpawnFn = {
        let spawned = spawned.clone();
        Rc::new(move |_: &str, args: &[String], options| {
            let child = FakeChild::new(100 + spawned.borrow().len() as u32);
            let handle = child.child.clone();
            spawned.borrow_mut().push(Spawned { args: args.to_vec(), options, stdin: child.input(), child });
            Ok(handle)
        })
    };
    let kill_fn: KillTreeFn = {
        let (spawned, kills) = (spawned.clone(), kills.clone());
        Rc::new(move |pid, _| {
            kills.set(kills.get() + 1);
            spawned.borrow().iter().filter(|spawned| spawned.child.child.pid() == pid).for_each(|spawned| spawned.child.exit(Some(0), None));
            Promise::resolved(())
        })
    };
    let list_listeners: ListListenersFn = {
        let (spawned, looks, port) = (spawned.clone(), looks.clone(), server.port);
        let ready = Cell::new(0);
        Rc::new(move |pid, _| {
            looks.set(looks.get() + 1);
            let spawned = spawned.borrow();
            let own = spawned.last().filter(|last| last.child.child.pid() == Some(pid) && last.stdin.borrow().contains("session/list"));
            // The port appears a moment after agy was asked for its sessions.
            if silent || own.is_none() || ready.replace(ready.get() + 1) < 1 {
                return Promise::resolved(Vec::new());
            }
            Promise::resolved(vec![ListeningEndpoint { host: LoopbackHost::V6, port: 1 }, ListeningEndpoint { host: LoopbackHost::V4, port }])
        })
    };
    Agy { server, spawned, kills, looks, spawn_fn, kill_fn, list_listeners }
}

fn method(asked: &Asked) -> String {
    asked.path.rsplit('/').next().unwrap_or_default().to_owned()
}

fn synthetic_env() -> Env {
    let mut env = Env::new();
    env.set("PATH", "/synthetic/bin");
    env
}

impl Agy {
    async fn open_with(&self, model: Option<&str>, effort: Option<&str>, signal: Option<AbortSignal>) -> Res<AntigravityTitleServer> {
        open_antigravity_title(AntigravityTitleOptions {
            command: "agy".into(),
            args: vec!["acp".into()],
            env: synthetic_env(),
            cwd: "/synthetic/workspace".into(),
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
            signal,
            spawn_fn: self.spawn_fn.clone(),
            kill_process_tree_fn: self.kill_fn.clone(),
            list_listeners: Some(self.list_listeners.clone()),
        })
        .await
    }

    async fn open(&self) -> AntigravityTitleServer {
        self.open_with(None, None, None).await.unwrap()
    }

    fn methods(&self) -> Vec<String> {
        self.server.asked().iter().map(method).collect()
    }

    fn alive(&self) -> usize {
        self.spawned.borrow().iter().filter(|spawned| !spawned.child.child.has_exited()).count()
    }

    fn token(&self, index: usize) -> String {
        let spawned = self.spawned.borrow();
        spawned[index].options.env.as_ref().unwrap().get("ANTIGRAVITY_SERVER_CSRF_TOKEN").unwrap().to_owned()
    }

    fn adapter(&self) -> AntigravityAcpAdapter {
        let options = AntigravityAcpAdapterOptions {
            workspace_path: workspace(),
            child_env: Some(synthetic_env()),
            spawn_fn: Some(self.spawn_fn.clone()),
            kill_process_tree_fn: Some(self.kill_fn.clone()),
            title_listeners_fn: Some(self.list_listeners.clone()),
            ..Default::default()
        };
        AntigravityAcpAdapter::new("agy", options)
    }
}

fn workspace() -> String {
    std::env::current_dir().unwrap().to_string_lossy().into_owned()
}

fn run(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        tokio::time::timeout(std::time::Duration::from_secs(30), work).await.expect("the test hangs");
    });
}

async fn until(check: impl Fn() -> bool) {
    while !check() {
        sleep(2).await;
    }
}

fn never() -> AbortSignal {
    AbortController::new().signal()
}

fn message<T>(result: Res<T>) -> String {
    result.err().map(|error| error.message().to_owned()).unwrap_or_default()
}

fn ask(title: &Rc<AntigravityTitleServer>, signal: AbortSignal) -> Promise<()> {
    let title = title.clone();
    Promise::start(async move { title.ask("x", &signal).await.map(drop) })
}

fn source() -> OpenTitleInput {
    OpenTitleInput { source_session_id: "session_main".into(), ..OpenTitleInput::default() }
}

fn question(text: &str) -> SideMessage {
    SideMessage {
        text: text.into(),
        attachments: Vec::new(),
        app_platform_tools: None,
        turn_instructions: Some("private instructions".into()),
        on_engine_event: event_sink(|_| panic!("a title has no events")),
        abort_signal: never(),
    }
}

#[test]
fn asks_the_model_once_with_a_system_prompt_and_one_message_in_a_process_of_its_own() {
    run(async {
        let f = agy(Script::default());
        let title = f.open_with(Some("gemini-4-neon"), Some("high"), None).await.unwrap();
        // Nothing of the conversation was written, and no model was asked, before the question.
        assert_eq!(f.methods(), ["GetAvailableModels"]);
        assert_eq!(title.ask("the excerpts", &never()).await.unwrap(), (TITLE.to_owned(), Some(spent())));
        assert_eq!(message(title.ask("another", &never()).await), "failed");
        assert_eq!(f.methods(), ["GetAvailableModels", "GetModelResponse"]);
        let asked = f.server.asked();
        let messages = json!([{ "role": "GET_MODEL_RESPONSE_MESSAGE_ROLE_USER", "text": "the excerpts" }]);
        assert_eq!(asked[1].body, json!({ "model": "M_NEON_LOW", "systemPrompt": SYSTEM, "messages": messages }));
        assert!(SYSTEM.contains("no tools"));
        {
            let spawned = f.spawned.borrow();
            assert_eq!(spawned[0].options.cwd.as_deref(), Some("/synthetic/workspace"));
            let stdin = spawned[0].stdin.borrow();
            let lines: Vec<Value> = stdin.lines().map(|line| tb_js::json::parse(line).unwrap()).collect();
            assert_eq!(lines.iter().map(|line| line.str_prop("method").unwrap()).collect::<Vec<_>>(), ["initialize", "session/list"]);
        }
        // The token is new for every process and guards every request.
        let token = f.token(0);
        assert!(re!("^[0-9a-f]{48}$").test(&token));
        assert!(asked.iter().all(|asked| asked.headers.get("x-antigravity-csrf-token") == Some(&token)));
        title.dispose().await.unwrap();
        title.dispose().await.unwrap();
        assert_eq!(f.kills.get(), 1);
        f.open().await.dispose().await.unwrap();
        assert_ne!(f.token(1), token);
    });
}

#[test]
fn uses_the_conversations_model_at_its_lowest_listed_level_and_never_another() {
    for (model, effort, expected) in [
        (None, None, Some("M_NEON_LOW")),
        (Some("gemini-4-neon-high"), None, Some("M_NEON_LOW")),
        (Some("gemini-4-neon"), Some("high"), Some("M_NEON_LOW")),
        (Some("gemini-3.1-flash-lite"), None, Some("M_LITE")),
        (Some("gpt-oss-120b-medium"), None, Some("M_OSS")),
        (Some("gpt-oss-120b"), Some("medium"), Some("M_OSS")),
        (Some("retired-model-high"), None, None),
        (Some("broken"), None, None),
        (Some("toString"), None, None),
    ] {
        assert_eq!(antigravity_title_model(&catalog(), model, effort).as_deref(), expected, "{model:?}");
    }
    for value in [Value::Null, json!({}), json!({ "models": [] }), json!({ "models": catalog()["models"] })] {
        assert_eq!(antigravity_title_model(&value, None, None), None);
    }
}

#[test]
fn repeats_only_the_model_list_while_agy_signs_in() {
    run(async {
        let signing_in = json!({ "code": "unauthenticated", "message": "not signed in" });
        let f = agy(Script { models: vec![Reply::Json(500, json!({ "code": "unknown" })), Reply::Json(401, signing_in)], ..Script::default() });
        let title = f.open().await;
        title.ask("x", &never()).await.unwrap();
        assert_eq!(f.methods(), ["GetAvailableModels", "GetAvailableModels", "GetAvailableModels", "GetModelResponse"]);
        title.dispose().await.unwrap();
    });
}

#[test]
fn says_unsupported_without_the_call_or_the_token_and_failed_for_an_unknown_model() {
    run(async {
        let missing = Reply::Text(404, "404 page not found");
        let refused = Reply::Json(401, json!({ "message": "unauthenticated: invalid CSRF token" }));
        for (models, model, expected) in
            [(vec![missing.clone()], None, "unsupported"), (vec![refused], None, "unsupported"), (Vec::new(), Some("retired-model"), "failed")]
        {
            let f = agy(Script { models, ..Script::default() });
            assert_eq!(message(f.open_with(model, None, None).await), expected);
            assert_eq!((f.methods().len(), f.alive()), (1, 0));
        }
        let f = agy(Script { answer: missing, ..Script::default() });
        let title = f.open().await;
        assert_eq!(message(title.ask("x", &never()).await), "unsupported");
        title.dispose().await.unwrap();
    });
}

#[test]
fn does_not_repeat_a_failed_question_and_keeps_what_it_cost() {
    run(async {
        let answered = |extra: Value| obj! { "usage": usage(), ..extra.as_object().unwrap().clone() };
        for (answer, cost) in [
            (Reply::Json(500, json!({ "code": "unknown", "message": "Error 429" })), None),
            (Reply::Json(200, answered(json!({ "stopReason": "STOP_REASON_STOP_PATTERN" }))), Some(spent())),
            (Reply::Json(200, answered(json!({ "response": TITLE, "toolCalls": [{ "id": "1" }] }))), Some(spent())),
            (Reply::Text(200, "not json"), None),
        ] {
            let f = agy(Script { answer, ..Script::default() });
            let title = f.open().await;
            let error = title.ask("x", &never()).await.unwrap_err();
            assert_eq!((error.message(), failed_turn_usage(&error)), ("failed", cost));
            assert_eq!(f.methods(), ["GetAvailableModels", "GetModelResponse"]);
            title.dispose().await.unwrap();
        }
    });
}

#[test]
fn ends_the_process_on_cancellation_a_crash_and_a_start_that_never_listens() {
    run(async {
        let hanging = || agy(Script { answer: Reply::Never, ..Script::default() });
        let (slow, stop) = (hanging(), AbortController::new());
        let title = Rc::new(slow.open().await);
        let asking = ask(&title, stop.signal());
        until(|| slow.methods().len() == 2).await;
        stop.abort_with(JsError::new("stopped"));
        assert_eq!(message(asking.await), "stopped");
        title.dispose().await.unwrap();
        assert_eq!(slow.alive(), 0);

        let crashed = hanging();
        let title = Rc::new(crashed.open().await);
        let waiting = ask(&title, never());
        until(|| crashed.methods().len() == 2).await;
        crashed.spawned.borrow()[0].child.exit(Some(0), None);
        assert_eq!(message(waiting.await), "failed");
        title.dispose().await.unwrap();

        let (silent, quit) = (agy(Script { silent: true, ..Script::default() }), AbortController::new());
        let opening = Promise::start({
            let (silent, signal) = (silent.clone(), quit.signal());
            async move { silent.open_with(None, None, Some(signal)).await.map(drop) }
        });
        until(|| silent.looks.get() > 1).await;
        quit.abort_with(JsError::new("gone"));
        assert_eq!(message(opening.await), "gone");
        assert_eq!(silent.alive(), 0);
        assert_eq!(message(silent.open_with(None, None, Some(quit.signal())).await), "gone");
        assert_eq!((silent.spawned.borrow().len(), silent.methods().len()), (1, 0));
    });
}

#[test]
fn serves_the_bot_with_only_the_text_in_the_conversations_workspace() {
    run(async {
        let f = agy(Script::default());
        let adapter = f.adapter();
        assert!(adapter.title_capability() && f.spawned.borrow().is_empty());
        let title = adapter.open_title_session(source()).await.unwrap();
        assert!(title.native_id().starts_with("agy-title-"));
        let answered = title.send(question("the excerpts")).await.unwrap();
        assert_eq!((answered.text.as_str(), answered.usage), (TITLE, Some(spent())));
        assert!(f.server.asked().iter().all(|asked| !tb_js::json::stringify(&asked.body).contains("private instructions")));
        {
            let spawned = f.spawned.borrow();
            assert_eq!(spawned[0].args, ["acp".to_owned(), "--add-dir".to_owned(), workspace()]);
            assert_eq!(spawned[0].options.cwd, Some(workspace()));
        }
        title.dispose().await.unwrap();
        assert_eq!(f.alive(), 0);
        adapter.destroy().await.unwrap();
        assert_eq!(message(adapter.open_title_session(source()).await), "expired");
        assert_eq!(f.spawned.borrow().len(), 1);
    });
}

#[test]
fn ends_a_title_that_is_starting_or_running_when_the_bot_stops() {
    run(async {
        let starting = agy(Script { silent: true, ..Script::default() });
        let adapter = starting.adapter();
        let opening = Promise::start({
            let adapter = adapter.clone();
            async move { adapter.open_title_session(source()).await.map(drop) }
        });
        until(|| starting.spawned.borrow().len() == 1).await;
        adapter.destroy().await.unwrap();
        opening.await.unwrap_err();
        assert_eq!(starting.alive(), 0);

        let running = agy(Script { answer: Reply::Never, ..Script::default() });
        let adapter = running.adapter();
        let title = adapter.open_title_session(source()).await.unwrap();
        let sending = Promise::start(async move { title.send(question("x")).await.map(drop) });
        until(|| running.methods().len() == 2).await;
        adapter.destroy().await.unwrap();
        sending.await.unwrap_err();
        assert_eq!(running.alive(), 0);
    });
}

/// The conversation's process is started by the same adapter, with the same
/// environment it was given.
#[test]
fn never_gives_the_token_to_the_conversations_process() {
    run(async {
        let f = agy(Script::default());
        let adapter = f.adapter();
        let title = adapter.open_title_session(source()).await.unwrap();
        let sending = Promise::start({
            let adapter = adapter.clone();
            async move {
                let input = tb_engine_api::UserMessageInput { text: "hello".into(), ..Default::default() };
                adapter.send_user_message("tarobot-1", input).await.map(drop)
            }
        });
        until(|| f.spawned.borrow().len() == 2).await;
        {
            let (token, spawned) = (f.token(0), f.spawned.borrow());
            let env = spawned[1].options.env.as_ref().unwrap();
            assert_eq!(env.get("ANTIGRAVITY_SERVER_CSRF_TOKEN"), None);
            assert!(env.iter().all(|(_, value)| !value.contains(&token)));
            assert!(spawned[1].args.iter().all(|arg| !arg.contains(&token)));
        }
        title.dispose().await.unwrap();
        assert_eq!(f.alive(), 1);
        adapter.destroy().await.unwrap();
        sending.await.unwrap_err();
        assert_eq!(f.alive(), 0);
    });
}
