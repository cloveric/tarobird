//! `tests/opencode-title.test.ts`: the text route of a private `opencode
//! serve`, over a real loopback socket.
use std::cell::Cell;
use std::collections::VecDeque;

use tb_engine_api::{EngineAdapter, OpenTitleInput, SideMessage, event_sink};
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::loopback_json::fake::{Answer, Asked, LoopbackServer};
use tb_js::{AbortController, re};

use super::*;
use crate::opencode_acp_adapter::{OpenCodeAcpAdapter, OpenCodeAcpAdapterOptions};
use crate::testing::{run, until};

type Reply = (u16, Value);

fn missing() -> Reply {
    (400, json!({ "_tag": "InvalidRequestError", "message": "Missing key\n  at [\"prompt\"]", "kind": "Payload" }))
}
fn tagged(status: u16, tag: &str) -> Reply {
    (status, json!({ "_tag": tag }))
}
fn answer(text: &str) -> Reply {
    (200, json!({ "data": { "text": text } }))
}

struct Script {
    probe: Reply,
    /// The last one is given again and again.
    answers: Vec<Reply>,
    hang: bool,
    silent: bool,
}

impl Default for Script {
    fn default() -> Self {
        Self { probe: missing(), answers: vec![answer("{\"title\":\"Backup drive\"}")], hang: false, silent: false }
    }
}

struct Spawned {
    command: String,
    args: Vec<String>,
    options: SpawnOptions,
    child: FakeChild,
}

/// The program and every server it was started as.
struct Fake {
    server: Rc<LoopbackServer>,
    spawned: Rc<RefCell<Vec<Spawned>>>,
    kills: Rc<Cell<usize>>,
    spawn_fn: SpawnFn,
    kill_fn: KillProcessTreeFn,
}

fn fake(script: Script) -> Fake {
    let Script { probe, answers, hang, silent } = script;
    let answers = RefCell::new(VecDeque::from(answers));
    let server = Rc::new(LoopbackServer::start(move |asked: &Asked| {
        if asked.body.get("prompt").is_none() {
            return Answer::json(probe.0, &probe.1);
        }
        if hang {
            return Answer::Never;
        }
        let mut answers = answers.borrow_mut();
        let next = if answers.len() > 1 { answers.pop_front() } else { answers.front().cloned() };
        let (status, body) = next.unwrap();
        Answer::json(status, &body)
    }));
    let (spawned, kills) = (Rc::<RefCell<Vec<Spawned>>>::default(), Rc::<Cell<usize>>::default());
    let spawn_fn: SpawnFn = {
        let (spawned, port) = (spawned.clone(), server.port);
        Rc::new(move |command: &str, args: &[String], options| {
            let child = FakeChild::new(4242);
            if !silent {
                child.stdout().write(format!("server listening on http://127.0.0.1:{port}"));
                child.stdout().write("\n");
            }
            let handle = child.child.clone();
            spawned.borrow_mut().push(Spawned { command: command.to_owned(), args: args.to_vec(), options, child });
            Ok(handle)
        })
    };
    let kill_fn: KillProcessTreeFn = {
        let (spawned, kills) = (spawned.clone(), kills.clone());
        Rc::new(move |_, _| {
            kills.set(kills.get() + 1);
            spawned.borrow().iter().for_each(|spawned| spawned.child.exit(Some(0), None));
            Promise::resolved(())
        })
    };
    Fake { server, spawned, kills, spawn_fn, kill_fn }
}

impl Fake {
    async fn open_with(&self, model: Option<&str>, signal: Option<AbortSignal>) -> Res<OpenCodeTitleServer> {
        let mut env = Env::new();
        env.set("PATH", "/synthetic/bin");
        env.set("OPENCODE_SERVER_USERNAME", "owner");
        open_opencode_title(OpenCodeTitleOptions {
            executable: "opencode".into(),
            cwd: "/workspace".into(),
            env,
            model: model.map(str::to_owned),
            signal,
            spawn_fn: self.spawn_fn.clone(),
            kill_process_tree_fn: self.kill_fn.clone(),
        })
        .await
    }

    async fn open(&self, model: Option<&str>) -> OpenCodeTitleServer {
        self.open_with(model, None).await.unwrap()
    }

    fn prompts(&self) -> Vec<Value> {
        self.server.asked().into_iter().map(|asked| asked.body).filter(|body| body.get("prompt").is_some()).collect()
    }

    fn exit_code(&self) -> Option<i64> {
        self.spawned.borrow()[0].child.child.exit_code()
    }

    fn adapter(&self) -> OpenCodeAcpAdapter {
        let mut env = Env::new();
        env.set("PATH", "/synthetic/bin");
        let options = OpenCodeAcpAdapterOptions {
            workspace_path: "/workspace".into(),
            child_env: Some(env),
            spawn_fn: Some(self.spawn_fn.clone()),
            kill_process_tree_fn: Some(self.kill_fn.clone()),
            ..Default::default()
        };
        OpenCodeAcpAdapter::new("opencode", options)
    }
}

fn never() -> AbortSignal {
    AbortController::new().signal()
}

fn message<T>(result: Res<T>) -> String {
    result.err().map(|error| error.message().to_owned()).unwrap_or_default()
}

fn source(workspace: Option<&str>) -> OpenTitleInput {
    OpenTitleInput { source_session_id: "ses_a".into(), workspace_override: workspace.map(str::to_owned), abort_signal: None }
}

#[test]
fn proves_the_route_then_asks_once_with_only_the_text_and_the_model() {
    run(async {
        let f = fake(Script::default());
        let title = f.open(Some("prov/family/model-1")).await;
        let asked = f.server.asked();
        assert_eq!((asked.len(), asked[0].path.as_str(), &asked[0].body), (1, "/api/experimental/generate/text", &json!({})));
        assert_eq!(title.ask("the excerpts", &never()).await.unwrap(), "{\"title\":\"Backup drive\"}");
        let prompt = json!({ "prompt": "the excerpts", "model": { "providerID": "prov", "id": "family/model-1" } });
        assert_eq!(f.prompts(), std::slice::from_ref(&prompt));
        assert_eq!(message(title.ask("another", &never()).await), "failed");
        assert_eq!(f.prompts(), [prompt]);

        // A password of its own, given to the server and to nobody else.
        {
            let spawned = f.spawned.borrow();
            let Spawned { command, args, options, .. } = &spawned[0];
            assert_eq!((command.as_str(), args.as_slice()), ("opencode", OPENCODE_TITLE_ARGS.map(str::to_owned).as_slice()));
            assert!(args.contains(&"127.0.0.1".to_owned()));
            let env = options.env.as_ref().unwrap();
            let password = env.get("OPENCODE_PASSWORD").unwrap();
            assert!(re!("^[0-9a-f]{48}$").test(password));
            assert_eq!((env.get("OPENCODE_SERVER_PASSWORD"), env.get("OPENCODE_SERVER_USERNAME")), (Some(password), Some("opencode")));
            assert_eq!(env.get("PATH"), Some("/synthetic/bin"));
            let expected = format!("Basic {}", hash::base64(format!("opencode:{password}")));
            assert!(f.server.asked().iter().all(|asked| asked.headers.get("authorization") == Some(&expected)));
        }
        title.dispose().await.unwrap();
        title.dispose().await.unwrap();
        assert_eq!((f.kills.get(), f.exit_code()), (1, Some(0)));
        assert_ne!(f.open(None).await.authorization, title.authorization);
    });
}

#[test]
fn never_writes_the_excerpt_to_a_server_without_the_route() {
    run(async {
        for probe in
            [(404, json!({})), (200, json!("<html>")), (400, json!({ "error": "bad" })), tagged(401, "UnauthorizedError"), tagged(400, "InvalidRequestError")]
        {
            let f = fake(Script { probe, ..Script::default() });
            assert_eq!(message(f.open_with(None, None).await), "unsupported");
            assert_eq!((f.prompts().len(), f.exit_code()), (0, Some(0)));
        }
    });
}

#[test]
fn waits_for_the_model_catalog_and_repeats_nothing_else() {
    run(async {
        let loading = tagged(404, "ModelNotFoundError");
        let f = fake(Script { answers: vec![loading, tagged(404, "ProviderNotFoundError"), answer("ok")], ..Script::default() });
        assert_eq!(f.open(Some("p/m")).await.ask("x", &never()).await.unwrap(), "ok");
        assert_eq!(f.prompts().len(), 3);

        let unavailable = || tagged(503, "ServiceUnavailableError");
        let f = fake(Script { answers: vec![unavailable(), answer("ok")], ..Script::default() });
        assert_eq!(f.open(None).await.ask("x", &never()).await.unwrap(), "ok");
        assert_eq!(f.prompts(), [json!({ "prompt": "x" }), json!({ "prompt": "x" })]);

        // With a model named, 503 is not the empty catalog. A provider's error may already have cost something.
        for reply in [unavailable(), tagged(502, "ProviderRequestError"), tagged(404, "LocationNotFoundError"), (200, json!({ "data": {} }))] {
            let f = fake(Script { answers: vec![reply], ..Script::default() });
            assert_eq!(message(f.open(Some("p/m")).await.ask("x", &never()).await), "failed");
            assert_eq!(f.prompts().len(), 1);
        }
    });
}

#[test]
fn ends_with_the_callers_signal_with_the_server_and_when_start_up_is_abandoned() {
    run(async {
        let ask = |title: OpenCodeTitleServer, signal: AbortSignal| Promise::start(async move { title.ask("x", &signal).await });
        let (hung, stop) = (fake(Script { hang: true, ..Script::default() }), AbortController::new());
        let waiting = ask(hung.open(None).await, stop.signal());
        until("the question", || hung.prompts().len() == 1).await;
        stop.abort_with(JsError::new("stopped"));
        assert_eq!(message(waiting.await), "stopped");

        let lost = fake(Script { hang: true, ..Script::default() });
        let cut = ask(lost.open(None).await, never());
        until("the question", || lost.prompts().len() == 1).await;
        lost.spawned.borrow()[0].child.exit(Some(1), None);
        assert_eq!(message(cut.await), "failed");

        let (silent, leave) = (Rc::new(fake(Script { silent: true, ..Script::default() })), AbortController::new());
        let opening = Promise::start({
            let (silent, signal) = (silent.clone(), leave.signal());
            async move { silent.open_with(None, Some(signal)).await.map(drop) }
        });
        assert_eq!(silent.spawned.borrow().len(), 1);
        leave.abort_with(JsError::new("left"));
        assert_eq!(message(opening.await), "left");
        assert_eq!(silent.exit_code(), Some(0));
        assert_eq!(message(silent.open_with(None, Some(leave.signal())).await), "left");
        assert_eq!(silent.spawned.borrow().len(), 1);
    });
}

#[test]
fn says_failed_when_the_program_cannot_be_started_or_ends_at_once() {
    run(async {
        for start in [|child: &FakeChild| child.exit(Some(1), None), |child: &FakeChild| child.fail(JsError::new("spawn opencode ENOENT"))] {
            let f = Rc::new(fake(Script { silent: true, ..Script::default() }));
            let opening = Promise::start({
                let f = f.clone();
                async move { f.open_with(None, None).await.map(drop) }
            });
            start(&f.spawned.borrow()[0].child);
            assert_eq!(message(opening.await), "failed");
        }
    });
}

#[test]
fn reads_the_port_only_from_a_complete_line() {
    for (output, port) in [
        ("server listening on http://127.0.0.1:5123\n", Some(5123)),
        ("warning\nhttp://127.0.0.1:80 ready\r", None),
        ("warning: server listening on http://127.0.0.1:8080\n", None),
        ("opencode server listening on http://127.0.0.1:8080/path\n", None),
        ("opencode server listening on http://127.0.0.1:70000\nserver listening on http://127.0.0.1:1234\r", Some(1234)),
        ("server listening on http://127.0.0.1:51", None),
        ("http://127.0.0.1:0\n", None),
        ("http://127.0.0.1:70000\n", None),
        ("http://localhost:5123\n", None),
    ] {
        assert_eq!(ListeningLines::default().push(output.as_bytes()), port, "{output}");
    }
    let mut lines = ListeningLines::default();
    assert_eq!(lines.push(&[b'x'; 20_000]), None);
    assert_eq!(lines.push(b"server listening on http://127.0.0.1:80\nopencode server lis"), None);
    assert_eq!(lines.push(b"tening on http://127.0.0.1:51"), None);
    assert_eq!(lines.push(b"23\r\n"), Some(5123));
}

#[test]
fn serves_the_bot_with_text_only_in_its_workspace_and_does_not_outlive_the_adapter() {
    run(async {
        let f = fake(Script::default());
        let adapter = f.adapter();
        assert!(adapter.title_capability() && f.spawned.borrow().is_empty());
        let title = adapter.open_title_session(source(Some("/project"))).await.unwrap();
        assert!(title.native_id().starts_with("opencode-title-"));
        let question = SideMessage {
            text: "the excerpts".into(),
            attachments: Vec::new(),
            app_platform_tools: None,
            turn_instructions: Some("private instructions".into()),
            on_engine_event: event_sink(|_| panic!("a title has no events")),
            abort_signal: never(),
        };
        let answered = title.send(question).await.unwrap();
        assert_eq!((answered.text.as_str(), answered.usage.is_none()), ("{\"title\":\"Backup drive\"}", true));
        assert_eq!(f.prompts(), [json!({ "prompt": "the excerpts" })]);
        assert_eq!(f.spawned.borrow().len(), 1);
        assert_eq!(f.spawned.borrow()[0].options.cwd.as_deref(), Some("/project"));
        adapter.destroy().await.unwrap();
        assert_eq!(f.exit_code(), Some(0));
        assert_eq!(message(adapter.open_title_session(source(None)).await), "expired");
        title.dispose().await.unwrap();
        assert_eq!((f.kills.get(), f.spawned.borrow().len()), (1, 1));
    });
}

#[test]
fn stops_a_title_server_that_is_still_starting_when_the_adapter_goes_away() {
    run(async {
        let mut f = fake(Script { silent: true, ..Script::default() });
        let kill = f.kill_fn.clone();
        f.kill_fn = Rc::new(move |pid, grace| {
            let kill = kill.clone();
            Promise::start(async move {
                tb_js::time::sleep(25).await;
                kill(pid, grace).await
            })
        });
        let adapter = f.adapter();
        let opening = Promise::start({
            let adapter = adapter.clone();
            async move { adapter.open_title_session(source(None)).await.map(drop) }
        });
        until("the process", || f.spawned.borrow().len() == 1).await;
        adapter.destroy().await.unwrap();
        assert_eq!(f.exit_code(), Some(0));
        opening.await.unwrap_err();
    });
}
