//! `tests/pi-rpc-client.test.ts`, and the decoder part of `tests/pi-rpc-protocol.test.ts`.
//! Tests with deadlines run on tokio's paused clock.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_engine_kit::child::{Signal, SpawnOptions};
use tb_engine_kit::{Env, SpawnFn};
use tb_engine_pi::pi_rpc_client::*;
use tb_engine_pi::pi_rpc_protocol::{PI_FRAME_TOO_LARGE, PiExtensionUiResponse, PiUiAnswer, pi_jsonl_decoder};
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortController, JsError, Promise, Value, json, spawn};
use tokio::time::Instant;

use crate::common::*;

fn launch() -> PiLaunchSpec {
    PiLaunchSpec { command: "pi".into(), args: vec!["cli.js".into()] }
}

struct Harness {
    spawner: Spawner,
    tree_kills: Rc<RefCell<Vec<Option<u32>>>>,
}

fn harness(script: Script) -> Harness {
    Harness { spawner: Spawner::new(move |_, _| script.clone()), tree_kills: Rc::default() }
}

impl Harness {
    /// Stands in for the process-tree killer: nothing survives it.
    fn killer(&self) -> KillProcessTreeFn {
        let (spawner, kills) = (self.spawner.clone(), self.tree_kills.clone());
        Rc::new(move |pid| {
            kills.borrow_mut().push(pid);
            spawner.all().iter().for_each(|pi| pi.exit(None, Some(Signal::SIGKILL)));
            Promise::resolved(())
        })
    }

    fn options(&self) -> PiRpcClientOptions {
        let mut env = Env::new();
        env.set("PI_MARK", "1");
        let mut options = PiRpcClientOptions::new(launch(), "/synthetic/workspace", env);
        options.spawn_fn = Some(self.spawner.spawn_fn());
        options.kill_process_tree_fn = Some(self.killer());
        options
    }

    async fn start(&self) -> PiRpcClient {
        PiRpcClient::start(self.options()).await.unwrap()
    }

    async fn fails(&self, change: impl FnOnce(&mut PiRpcClientOptions)) -> JsError {
        let mut options = self.options();
        change(&mut options);
        refused(PiRpcClient::start(options).await)
    }

    fn catalog(&self) -> PiCatalogQuery {
        let options = self.options();
        PiCatalogQuery {
            spawn_fn: options.spawn_fn,
            kill_process_tree_fn: options.kill_process_tree_fn,
            ..PiCatalogQuery::new(options.launch, options.cwd, options.env)
        }
    }

    fn pi(&self) -> Pi {
        self.spawner.last()
    }
}

/// On the paused clock: a wait costs no time, and the clock says how long it was.
fn run_paused<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

fn ask(client: &PiRpcClient, command: Value) -> Promise<Rc<Value>> {
    client.request(command, PiRequestOptions::default())
}

fn kind(name: &str) -> Value {
    json!({ "type": name })
}

/// Holds back every command after the handshake so the test decides when and how each is answered.
#[derive(Clone, Default)]
struct Held {
    commands: Rc<RefCell<Vec<Value>>>,
    released: Rc<Cell<bool>>,
}

impl Held {
    fn script(&self) -> Script {
        let (held, first) = (self.clone(), Cell::new(true));
        script().on_command(move |command, _| {
            if first.replace(false) || held.released.get() {
                return false;
            }
            held.commands.borrow_mut().push(command.clone());
            true
        })
    }

    async fn count(&self, count: usize) {
        wait_for(|| self.commands.borrow().len() == count).await;
    }

    fn at(&self, index: usize) -> Value {
        self.commands.borrow()[index].clone()
    }
}

fn reason_of(error: &JsError) -> String {
    error.get_str("reason").unwrap_or_default()
}

fn exit_of(error: &JsError) -> PiExit {
    pi_exit_of(error).expect("an exit").clone()
}

fn is_command_error(error: &JsError, command: &str, kind: &str, message: &str) {
    assert_eq!((error.name(), error.get_str("command").as_deref(), error.message()), (PI_RPC_COMMAND, Some(command), message));
    assert_eq!(error.get("kind"), Some(Value::from(kind)));
}

fn events(client: &PiRpcClient) -> Rc<RefCell<Vec<(String, Value)>>> {
    let seen: Rc<RefCell<Vec<(String, Value)>>> = Rc::default();
    let sink = seen.clone();
    client.on_event(move |event| sink.borrow_mut().push((event.kind().to_owned(), event.raw.clone())));
    seen
}

fn names(seen: &Rc<RefCell<Vec<(String, Value)>>>) -> Vec<String> {
    seen.borrow().iter().map(|(name, _)| name.clone()).collect()
}

// Startup

#[test]
fn starts_pi_in_rpc_mode_and_waits_for_its_state() {
    run(async {
        let h = harness(script());
        let seen: Rc<RefCell<Option<SpawnOptions>>> = Rc::default();
        let (inner, sink) = (h.spawner.spawn_fn(), seen.clone());
        let spawn_fn: SpawnFn = Rc::new(move |command, args, options| {
            *sink.borrow_mut() = Some(options.clone());
            inner(command, args, options)
        });
        let mut options = h.options();
        options.spawn_fn = Some(spawn_fn);
        options.args = ["--session-dir", "/synthetic/sessions", "--session-id", "abc"].map(str::to_owned).to_vec();
        let client = PiRpcClient::start(options).await.unwrap();
        let pi = h.pi();
        assert_eq!(pi.command, "pi");
        assert_eq!(pi.args, ["cli.js", "--mode", "rpc", "--session-dir", "/synthetic/sessions", "--session-id", "abc"]);
        let options = seen.take().unwrap();
        assert_eq!(options.cwd.as_deref(), Some("/synthetic/workspace"));
        assert_eq!(options.env.unwrap().get("PI_MARK"), Some("1"));
        assert!(options.windows_hide && !options.detached);
        assert_eq!(options.stdio, SpawnOptions::default().stdio);
        assert_eq!(pi.received(), [json!({ "id": "tb-1", "type": "get_state" })]);
        assert_eq!((client.pid(), client.is_alive(), client.received_frames()), (Some(1_000_004_242), true, 1));
    });
}

// On Windows the platform search for a bare name looks in the child's working directory (the
// workspace) first; a relative PATH entry does the same on every platform. Pi is launched only
// from a resolved absolute file, and a bare name that resolves to none fails without a spawn.
#[test]
fn never_runs_a_file_of_the_workspace_for_a_bare_command() {
    run(async {
        let root = TempDir::new("pi-shadow");
        let marker = root.path("ran");
        let file = root.path("workspace/pi-lab-shadow");
        write(&file, &format!("#!/bin/sh\necho ran > \"{marker}\"\n"));
        std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let mut env = Env::new();
        env.set("PATH", ".");
        let mut options = PiRpcClientOptions::new(PiLaunchSpec { command: "pi-lab-shadow".into(), args: vec![] }, root.path("workspace"), env);
        options.startup_timeout_ms = Some(2_000);
        let error = refused(PiRpcClient::start(options).await);
        assert_eq!((error.name(), reason_of(&error).as_str(), error.message()), (PI_STARTUP, "spawn", "Pi executable was not found"));
        assert!(!std::path::Path::new(&marker).exists());
    });
}

#[test]
fn reports_a_process_that_could_not_be_started() {
    run(async {
        let h = harness(script());
        let error = h.fails(|options| options.spawn_fn = Some(Rc::new(|_, _, _| Err(JsError::new("spawn EACCES"))))).await;
        assert_eq!((error.name(), reason_of(&error).as_str(), error.message()), (PI_STARTUP, "spawn", "Pi could not be started: spawn EACCES"));

        let cases = [(Some("ENOENT"), "Pi executable was not found"), (Some("EACCES"), "Pi could not be started (EACCES)"), (None, "Pi could not be started")];
        for (code, message) in cases {
            let h = harness(Script { silent: true, ..script() });
            let (inner, spawner) = (h.spawner.spawn_fn(), h.spawner.clone());
            let spawn_fn: SpawnFn = Rc::new(move |command, args, options| {
                let child = inner(command, args, options);
                let pi = spawner.last();
                // A missing executable is reported through `error`.
                spawn(async move {
                    tokio::task::yield_now().await;
                    let error = JsError::new(format!("spawn pi {}", code.unwrap_or("failed")));
                    pi.child.fail(if let Some(code) = code { error.with_code(code) } else { error });
                });
                child
            });
            let error = h.fails(|options| options.spawn_fn = Some(spawn_fn)).await;
            assert_eq!((error.name(), reason_of(&error).as_str(), error.message()), (PI_STARTUP, "spawn", message));
        }
    });
}

#[test]
fn reports_an_exit_during_startup_without_private_paths() {
    run(async {
        let stderr = "Error: Failed to load extension at /synthetic/accounts/someone/ext/index.ts\n";
        let h = harness(Script { exit_at_start: Some((1, stderr)), ..script() });
        let error = h.fails(|_| {}).await;
        assert_eq!((error.name(), reason_of(&error).as_str()), (PI_STARTUP, "exit"));
        assert_eq!(error.message(), "Pi exited during startup (code 1): Error: Failed to load extension at …/index.ts");
        let exit = exit_of(&error);
        assert_eq!((exit.code, exit.signal, exit.expected), (Some(1), None, false));
        lacks(&exit.stderr_tail, "someone");

        // Exit 0 with no record is Pi asking a question on the terminal. Observed with `--session <id>`
        // from another directory: the first command is read as the answer.
        let stderr = "Session found in different project: /synthetic/lab/proj\nFork this session into current directory? [y/N] Aborted.\n";
        let h = harness(Script { exit_at_start: Some((0, stderr)), ..script() });
        let error = h.fails(|_| {}).await;
        assert_eq!((error.name(), reason_of(&error).as_str()), (PI_STARTUP, "exit"));
        let exit = exit_of(&error);
        assert_eq!((exit.code, exit.expected), (Some(0), false));
        contains(error.message(), "code 0");
        contains(error.message(), "Fork this session into current directory? [y/N] Aborted.");
        lacks(error.message(), "/synthetic/lab");
    });
}

#[test]
fn stops_a_process_that_never_answers_or_is_no_longer_wanted() {
    run(async {
        let h = harness(Script { silent: true, ..script() });
        let started = Instant::now();
        let error = h.fails(|options| options.startup_timeout_ms = Some(40)).await;
        assert_eq!((error.name(), reason_of(&error).as_str(), error.message()), (PI_STARTUP, "timeout", "Pi did not become ready within 40 ms"));
        assert!(started.elapsed() < Duration::from_millis(1_500));
        assert_eq!(*h.tree_kills.borrow(), [Some(1_000_004_242)]);
        assert!(h.pi().child.child.stdin().is_destroyed());

        // The caller's reason when the signal aborts.
        let h = harness(Script { silent: true, ..script() });
        let (stop, reason) = (AbortController::new(), JsError::new("owner stopped the turn"));
        let (signal, why) = (stop.signal(), reason.clone());
        spawn(async move {
            pause(10).await;
            stop.abort_with(why);
        });
        let error = h.fails(|options| options.signal = Some(signal)).await;
        assert!(error.same(&reason));
        assert_eq!(*h.tree_kills.borrow(), [Some(1_000_004_242)]);

        // Already cancelled: no process.
        let h = harness(script());
        let (stop, reason) = (AbortController::new(), JsError::new("cancelled before startup"));
        stop.abort_with(reason.clone());
        assert!(h.fails(|options| options.signal = Some(stop.signal())).await.same(&reason));
        assert_eq!(h.spawner.count(), 0);

        let h = harness(script().on_command(|command, pi| {
            pi.fail(command, "boom");
            true
        }));
        let error = h.fails(|_| {}).await;
        assert_eq!((error.name(), reason_of(&error).as_str(), error.message()), (PI_STARTUP, "protocol", "Pi startup failed: boom"));
        assert_eq!(*h.tree_kills.borrow(), [Some(1_000_004_242)]);
    });
}

#[test]
fn delivers_what_arrives_before_the_first_answer() {
    run(async {
        let first = Cell::new(true);
        let h = harness(script().on_command(move |_, pi| {
            if first.replace(false) {
                pi.ui(json!({ "id": "early", "method": "select", "title": "Startup question", "options": ["a"] }));
                pi.send(json!({ "type": "queue_update", "steering": [], "followUp": [] }));
            }
            false
        }));
        let seen: Rc<RefCell<Vec<String>>> = Rc::default();
        let (ui, session) = (seen.clone(), seen.clone());
        let mut options = h.options();
        options.on_extension_ui = Some(Rc::new(move |request, peer| {
            assert_eq!(peer.pid(), Some(1_000_004_242));
            ui.borrow_mut().push(request.id.clone());
        }));
        options.on_event = Some(Rc::new(move |event, _| session.borrow_mut().push(event.kind().to_owned())));
        let client = PiRpcClient::start(options).await.unwrap();
        assert_eq!(*seen.borrow(), ["early", "queue_update"]);
        assert_eq!(client.received_frames(), 3);
    });
}

// Requests

#[test]
fn does_not_send_an_abandoned_request_that_waits_behind_a_full_pipe() {
    for abort in [true, false] {
        run(async move {
            let h = harness(script());
            let client = h.start().await;
            let pi = h.pi();
            pi.child.stdin().pause();
            let big = ask(&client, json!({ "type": "set_session_name", "name": "x".repeat(4_000_000) }));
            pause(5).await;
            let (stop, reason) = (AbortController::new(), JsError::new("cancelled while waiting to write"));
            let options = PiRequestOptions { signal: Some(stop.signal()), timeout_ms: Some(100) };
            let pending = client.request(json!({ "type": "set_thinking_level", "level": "high" }), options);
            if abort {
                stop.abort_with(reason.clone());
            }
            let error = refused(pending.await);
            if abort {
                assert!(error.same(&reason))
            } else {
                assert_eq!(error.name(), PI_RPC_TIMEOUT)
            }
            pi.child.stdin().resume();
            big.await.unwrap();
            assert_eq!(ask(&client, kind("get_state")).await.unwrap()["thinkingLevel"], "medium");
            assert_eq!(pi.kinds(), ["get_state", "set_session_name", "get_state"]);
        });
    }
}

#[test]
fn matches_answers_by_id_whatever_their_order() {
    run(async {
        let held = Held::default();
        let h = harness(held.script());
        let client = h.start().await;
        let pi = h.pi();
        let (stats, commands, models) =
            (ask(&client, kind("get_session_stats")), ask(&client, kind("get_commands")), ask(&client, kind("get_available_models")));
        held.count(3).await;
        assert_eq!([0, 1, 2].map(|at| held.at(at)["id"].clone()), ["tb-2", "tb-3", "tb-4"]);
        // Noise first: an unknown id, the id-less parse error, a record that is not JSON.
        pi.send(json!({ "id": "tb-999", "type": "response", "command": "get_state", "success": true, "data": {} }));
        pi.send(json!({ "type": "response", "command": "parse", "success": false, "error": "Failed to parse command: x" }));
        pi.send_raw("this is not a record\n");
        pi.respond(&held.at(2), json!({ "models": [{ "id": "m" }] }));
        pi.respond(&held.at(0), json!({ "sessionId": "s", "userMessages": 3 }));
        pi.respond(&held.at(1), json!({ "commands": [] }));
        assert_eq!(*models.await.unwrap(), json!({ "models": [{ "id": "m" }] }));
        assert_eq!(stats.await.unwrap()["userMessages"], 3);
        assert_eq!(*commands.await.unwrap(), json!({ "commands": [] }));

        // A success without data.
        held.released.set(true);
        assert!(ask(&client, json!({ "type": "set_thinking_level", "level": "low" })).await.unwrap().is_null());
        assert!(ask(&client, kind("abort")).await.unwrap().is_null());
    });
}

#[test]
fn names_a_refused_command_and_cleans_its_text() {
    run(async {
        let client = harness(script()).start().await;
        let unknown = refused(ask(&client, json!({ "type": "set_model", "provider": "nowhere", "modelId": "nothing" })).await);
        is_command_error(&unknown, "set_model", "model-unavailable", "Model not found: nowhere/nothing");
        let empty = refused(ask(&client, json!({ "type": "set_session_name", "name": "  " })).await);
        is_command_error(&empty, "set_session_name", "other", "Session name cannot be empty");

        // Without local paths and terminal advice.
        let client = harness(script().models([])).start().await;
        let error = refused(ask(&client, json!({ "type": "prompt", "message": "hello" })).await);
        is_command_error(&error, "prompt", "no-model", "No API key found for the selected model.");

        // No usable error text.
        let held = Held::default();
        let h = harness(held.script());
        let client = h.start().await;
        let (silent, path_only) = (ask(&client, kind("get_commands")), ask(&client, kind("get_tree")));
        held.count(2).await;
        h.pi().send(json!({ "id": held.at(0)["id"], "type": "response", "command": "get_commands", "success": false }));
        h.pi().fail(&held.at(1), "/synthetic/accounts/someone/secret/file.txt");
        is_command_error(&refused(silent.await), "get_commands", "other", "Pi rejected the command");
        is_command_error(&refused(path_only.await), "get_tree", "other", "Pi rejected the command");
    });
}

#[test]
fn gives_quick_commands_a_deadline_and_none_to_those_that_wait_for_a_model_or_a_person() {
    run_paused(async {
        let held = Held::default();
        let client = harness(held.script()).start().await;
        let started = Instant::now();
        let quick = ask(&client, kind("get_session_stats"));
        let unbounded = [
            json!({ "type": "prompt", "message": "x" }),
            json!({ "type": "steer", "message": "x" }),
            json!({ "type": "follow_up", "message": "x" }),
            kind("abort"),
            kind("compact"),
            json!({ "type": "bash", "command": "sleep 1" }),
            kind("new_session"),
            json!({ "type": "switch_session", "sessionPath": "/synthetic/s.jsonl" }),
            json!({ "type": "fork", "entryId": "e1" }),
            kind("clone"),
            kind("export_html"),
        ];
        let waiting: Vec<_> = unbounded.iter().map(|command| ask(&client, command.clone())).collect();
        let error = refused(quick.await);
        assert_eq!(
            (error.name(), error.get_str("command").as_deref(), error.get("timeoutMs")),
            (PI_RPC_TIMEOUT, Some("get_session_stats"), Some(json!(30_000)))
        );
        assert!((30_000..30_010).contains(&started.elapsed().as_millis()), "{:?}", started.elapsed());
        tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
        assert!(waiting.iter().all(|promise| !promise.is_settled()));
        let sent: Vec<Value> = held.commands.borrow().iter().skip(1).map(|command| command["type"].clone()).collect();
        assert_eq!(sent, unbounded.map(|command| command["type"].clone()));
    });
}

#[test]
fn a_given_deadline_or_a_stop_ends_the_wait_and_a_late_answer_is_dropped() {
    run(async {
        let held = Held::default();
        let h = harness(held.script());
        let client = h.start().await;
        let pi = h.pi();
        let error = refused(client.request(json!({ "type": "prompt", "message": "slow" }), PiRequestOptions::timeout(25)).await);
        assert_eq!((error.name(), error.get_str("command").as_deref(), error.get("timeoutMs")), (PI_RPC_TIMEOUT, Some("prompt"), Some(json!(25))));
        pi.respond(&held.at(0), json!({ "disposition": "started" })); // nobody is waiting any more

        let (stop, reason) = (AbortController::new(), JsError::new("stop now"));
        stop.abort_with(reason.clone());
        assert!(refused(client.request(kind("get_commands"), PiRequestOptions::signal(Some(&stop.signal()))).await).same(&reason));
        assert_eq!(pi.kinds(), ["get_state", "prompt"]); // nothing was written

        let stop = AbortController::new();
        let pending = client.request(json!({ "type": "prompt", "message": "x" }), PiRequestOptions::signal(Some(&stop.signal())));
        held.count(2).await;
        stop.abort();
        is_abort(pending.await);
        pi.respond(&held.at(1), json!({ "disposition": "started" }));
        held.released.set(true);
        let levels = ask(&client, kind("get_available_thinking_levels")).await.unwrap();
        assert_eq!(*levels, json!({ "levels": ["off", "minimal", "low", "medium", "high"] }));
        assert_eq!(*ask(&client, kind("get_messages")).await.unwrap(), json!({ "messages": [] }));
    });
}

#[test]
fn keeps_the_order_of_writes_a_prompt_of_megabytes_included() {
    run(async {
        let h = harness(script().on_prompt(|run| run.answer("ok")));
        let client = h.start().await;
        let big = format!("{}{} end", "图".repeat(300_000), "x".repeat(1_000_000));
        let image = json!({ "type": "image", "data": "A".repeat(700_000), "mimeType": "image/png" });
        let prompt = ask(&client, json!({ "type": "prompt", "message": big, "images": [image] }));
        let (stats, commands) = (ask(&client, kind("get_session_stats")), ask(&client, kind("get_commands")));
        assert_eq!(*prompt.await.unwrap(), json!({ "disposition": "started" }));
        stats.await.unwrap();
        commands.await.unwrap();
        let received = h.pi().received();
        assert_eq!(h.pi().kinds(), ["get_state", "prompt", "get_session_stats", "get_commands"]);
        assert!(received[1]["message"] == big.as_str() && received[1]["images"][0] == image);
    });
}

// Events and dialogs

#[test]
fn delivers_events_and_dialogs_to_their_listeners() {
    run(async {
        let h = harness(script());
        let client = h.start().await;
        let pi = h.pi();
        let seen: Rc<RefCell<Vec<(String, Value)>>> = Rc::default();
        let sink = seen.clone();
        let listening = client.on_event(move |event| sink.borrow_mut().push((event.kind().to_owned(), event.raw.clone())));
        let ui: Rc<RefCell<Vec<_>>> = Rc::default();
        let sink = ui.clone();
        client.on_extension_ui(move |request| sink.borrow_mut().push(request.clone()));
        pi.send(kind("agent_start"));
        pi.send(json!({ "type": "brand_new_event", "value": 1 }));
        pi.ui(json!({ "id": "u1", "method": "notify", "message": "hello", "notifyType": "warning" }));
        pi.ui(json!({ "id": "u2", "method": "confirm", "title": "Sure?" }));
        pi.send(json!({ "type": "agent_settled", "aborted": false }));
        wait_for(|| seen.borrow().len() == 3 && ui.borrow().len() == 2).await;
        assert_eq!(names(&seen), ["agent_start", "unknown", "agent_settled"]);
        assert_eq!(seen.borrow()[1].1, json!({ "type": "brand_new_event", "value": 1 }));
        assert_eq!(ui.borrow().iter().map(|request| request.id.clone()).collect::<Vec<_>>(), ["u1", "u2"]);
        listening.off();
        pi.send(kind("turn_start"));
        pi.ui(json!({ "id": "u3", "method": "setTitle", "title": "t" }));
        wait_for(|| ui.borrow().len() == 3).await;
        assert_eq!(seen.borrow().len(), 3);
    });
}

#[test]
fn writes_dialog_answers_and_lets_them_out_before_it_closes() {
    run(async {
        let h = harness(script());
        let client = h.start().await;
        let pi = h.pi();
        let answers = [("d1", PiUiAnswer::Value("A B".into())), ("d2", PiUiAnswer::Confirmed(false)), ("d3", PiUiAnswer::Cancelled)];
        for (id, answer) in answers {
            client.respond_extension_ui(&PiExtensionUiResponse { id: id.into(), answer });
        }
        wait_for(|| pi.ui_responses.borrow().len() == 3).await;
        let written = json!([
            { "type": "extension_ui_response", "id": "d1", "value": "A B" },
            { "type": "extension_ui_response", "id": "d2", "confirmed": false },
            { "type": "extension_ui_response", "id": "d3", "cancelled": true },
        ]);
        assert_eq!(Value::Array(pi.ui_responses.borrow().clone()), written);
        // A dialog answer is not a command: it gets no id and no response.
        assert_eq!(pi.kinds(), ["get_state"]);

        // Records queued before `close()` are written before stdin ends.
        client.respond_extension_ui(&PiExtensionUiResponse::cancelled("a"));
        client.respond_extension_ui(&PiExtensionUiResponse::cancelled("b"));
        client.close(None).await.unwrap();
        assert_eq!(pi.ui_responses.borrow().iter().skip(3).map(|answer| answer["id"].clone()).collect::<Vec<_>>(), ["a", "b"]);
        // On an ended process this does nothing.
        client.respond_extension_ui(&PiExtensionUiResponse::cancelled("c"));
    });
}

#[test]
fn counts_only_valid_records_and_puts_pieces_together() {
    run(async {
        let h = harness(script());
        let client = h.start().await;
        let pi = h.pi();
        let before = client.received_frames();
        let seen = events(&client);
        pi.send_raw("garbage\n\n{\"type\":\"agent_settled\"}\n{\"type\":\"response\",\"success\":true}\r\n");
        pi.send(kind("turn_start"));
        pi.send(kind("agent_start"));
        wait_for(|| names(&seen).contains(&"agent_start".to_owned())).await;
        assert_eq!(client.received_frames() - before, 2);

        // Records end at LF only and may arrive in pieces.
        let record = json!({ "type": "bash_execution_update", "delta": "a\u{2028}b\u{85}c 汉字" });
        let bytes = format!("{}\r\n", stringify(&record)).into_bytes();
        let end = bytes.len() - 9;
        for part in [&bytes[..40], &bytes[40..end], &bytes[end..]] {
            pi.child.stdout().write(part.to_vec());
            pause(2).await;
        }
        wait_for(|| seen.borrow().len() == 3).await;
        assert_eq!(seen.borrow()[2], ("bash_execution_update".into(), record));
    });
}

// The end of the process

#[test]
fn the_death_of_the_process_ends_every_request() {
    run(async {
        let held = Held::default();
        let h = harness(held.script());
        let client = h.start().await;
        let pi = h.pi();
        let (prompt, stats) = (ask(&client, json!({ "type": "prompt", "message": "x" })), ask(&client, kind("get_session_stats")));
        held.count(2).await;
        pi.child.stderr().write("fatal: something broke in /synthetic/accounts/someone/app/main.js\n");
        pi.exit(Some(1), None);
        let error = refused(prompt.await);
        assert_eq!((error.name(), error.get_str("command").as_deref(), error.message()), (PI_RPC_CLOSED, Some("prompt"), "Pi exited before answering prompt"));
        let exit = exit_of(&error);
        assert_eq!(exit, PiExit { code: Some(1), signal: None, expected: false, stderr_tail: "fatal: something broke in …/main.js".into() });
        let other = refused(stats.await);
        assert_eq!((other.name(), other.get_str("command").as_deref()), (PI_RPC_CLOSED, Some("get_session_stats")));
        assert_eq!(client.exited().await.unwrap(), exit);
        assert!(!client.is_alive());
        assert_eq!(exit_of(&refused(ask(&client, kind("get_state")).await)), exit);
        client.respond_extension_ui(&PiExtensionUiResponse::cancelled("d"));
        // A process that had already ended keeps its real exit.
        assert_eq!(client.close(None).await.unwrap(), exit);
    });
}

#[test]
fn reports_a_signal_a_last_record_without_newline_and_only_the_tail_of_stderr() {
    run(async {
        let h = harness(script());
        let client = h.start().await;
        h.pi().exit(None, Some(Signal::SIGKILL));
        let exit = client.exited().await.unwrap();
        assert_eq!((exit.code, exit.signal, exit.expected), (None, Some(Signal::SIGKILL), false));

        let h = harness(script());
        let client = h.start().await;
        let seen = events(&client);
        h.pi().send(kind("agent_start"));
        h.pi().send_raw(r#"{"type":"agent_settled","aborted":true}"#);
        h.pi().exit(Some(0), None);
        client.exited().await.unwrap();
        assert_eq!(names(&seen), ["agent_start", "agent_settled"]);

        let h = harness(script());
        let client = h.start().await;
        h.pi().child.stderr().write(format!("{}\n", "early noise ".repeat(2_000)));
        h.pi().child.stderr().write("the last line matters\n");
        pause(2).await;
        h.pi().exit(Some(3), None);
        let exit = client.exited().await.unwrap();
        assert!(exit.stderr_tail.encode_utf16().count() <= 1_200);
        assert_eq!(exit.code, Some(3));
    });
}

#[test]
fn a_broken_stdin_refuses_a_request_at_once() {
    run(async {
        let h = harness(script());
        let client = h.start().await;
        h.pi().child.child.stdin().destroy();
        let error = refused(ask(&client, json!({ "type": "prompt", "message": "x" })).await);
        assert_eq!((error.name(), error.get_str("command").as_deref()), (PI_RPC_CLOSED, Some("prompt")));
        assert!(pi_exit_of(&error).is_none());
    });
}

// `close` and `terminate`

#[test]
fn an_orderly_close_ends_stdin_and_nothing_else() {
    run(async {
        let h = harness(script());
        let client = h.start().await;
        let (first, second) = (client.close(None), client.close(Some(1)));
        let during = refused(ask(&client, kind("get_state")).await);
        assert_eq!(during.name(), PI_RPC_CLOSED);
        let exit = first.await.unwrap();
        assert_eq!(exit, PiExit { code: Some(0), signal: None, expected: true, stderr_tail: String::new() });
        assert_eq!((second.await.unwrap(), client.close(None).await.unwrap()), (exit.clone(), exit));
        assert!(h.pi().child.child.stdin().is_write_ended());
        assert!(h.pi().child.signals().is_empty() && h.tree_kills.borrow().is_empty() && !client.is_alive());
        assert_eq!(refused(ask(&client, kind("get_state")).await).name(), PI_RPC_CLOSED);
    });
}

/// A client whose process ignores the end of stdin and whose tree killer only does what the test says.
async fn stubborn(h: &Harness, on_tree_kill: impl Fn(&Pi) + 'static) -> (PiRpcClient, Rc<RefCell<Vec<(u128, String)>>>) {
    let order: Rc<RefCell<Vec<(u128, String)>>> = Rc::default();
    let started = Instant::now();
    let log = {
        let order = order.clone();
        Rc::new(move |step: String| order.borrow_mut().push((started.elapsed().as_millis(), step)))
    };
    let mut options = h.options();
    let (spawner, note) = (h.spawner.clone(), log.clone());
    options.kill_process_tree_fn = Some(Rc::new(move |pid| {
        let pi = spawner.last();
        note(format!("tree:{} alive:{} signals:{}", pid.unwrap(), !pi.exited(), pi.child.signals().len()));
        on_tree_kill(&pi);
        Promise::resolved(())
    }));
    let client = PiRpcClient::start(options).await.unwrap();
    let pi = h.pi();
    pi.stubborn.set(true);
    let note = log.clone();
    pi.child.stdin().on_end(move || note("stdin-eof".into()));
    let owner = pi.clone();
    pi.child.on_kill(move |signal| {
        log(signal.name().to_owned());
        if signal == Signal::SIGKILL {
            owner.exit(None, Some(signal));
        }
        true
    });
    (client, order)
}

#[test]
fn escalates_from_stdin_to_the_tree_to_sigkill_on_its_own_handle() {
    run_paused(async {
        // The tree killer reaches nothing, for example in a container without pgrep/ps.
        let h = harness(script());
        let (client, order) = stubborn(&h, |_| {}).await;
        let exit = client.close(Some(100)).await.unwrap();
        assert_eq!((exit.code, exit.signal, exit.expected), (None, Some(Signal::SIGKILL), true));
        let order = order.borrow();
        let steps: Vec<&str> = order.iter().map(|(_, step)| step.as_str()).collect();
        assert_eq!(steps, ["stdin-eof", "tree:1000004242 alive:true signals:0", "SIGKILL"]); // never a bare SIGTERM to the root
        let times: Vec<u128> = order.iter().map(|(at, _)| *at).collect();
        assert!(times[0] < 5 && (100..110).contains(&times[1]) && (2_100..2_115).contains(&times[2]), "{times:?}");
    });
}

// Windows: kill() is TerminateProcess of the root alone, Pi's SIGTERM handler never runs, and
// `taskkill /T` cannot find the children of a root that has already gone. The official managed
// launcher makes the root cmd.exe (pi.cmd -> pi-launcher.js -> Pi), so killing it first leaves Pi running.
#[test]
fn stops_the_tree_while_its_root_is_alive_and_needs_no_signal_when_that_ends_it() {
    run_paused(async {
        let h = harness(script());
        let (client, order) = stubborn(&h, |pi| pi.exit(None, Some(Signal::SIGKILL))).await;
        let exit = client.close(Some(20)).await.unwrap();
        assert_eq!((exit.signal, exit.expected), (Some(Signal::SIGKILL), true));
        let steps: Vec<String> = order.borrow().iter().map(|(_, step)| step.clone()).collect();
        assert_eq!(steps, ["stdin-eof", "tree:1000004242 alive:true signals:0"]);
        assert!(h.pi().child.signals().is_empty());
    });
}

#[test]
fn close_returns_even_when_nothing_ends_the_process() {
    run_paused(async {
        let h = harness(script());
        let (client, _) = stubborn(&h, |_| {}).await;
        h.pi().child.on_kill(|_| true); // not even SIGKILL lands
        let started = Instant::now();
        let exit = client.close(Some(50)).await.unwrap();
        assert_eq!(exit, PiExit { code: None, signal: None, expected: true, stderr_tail: String::new() });
        assert!((7_050..7_070).contains(&started.elapsed().as_millis()), "{:?}", started.elapsed());
        assert_eq!(h.pi().child.signals(), [Signal::SIGKILL]);
        assert!(client.is_alive()); // it says what it knows: the process never confirmed its end
    });
}

#[test]
fn terminate_skips_the_orderly_steps() {
    run(async {
        let h = harness(script());
        let client = h.start().await;
        client.terminate();
        let stdin = h.pi().child.child.stdin().clone();
        assert!(stdin.is_destroyed() && !stdin.is_write_ended());
        let exit = client.exited().await.unwrap();
        assert_eq!((exit.signal, exit.expected), (Some(Signal::SIGKILL), true));
        assert_eq!(refused(ask(&client, kind("get_state")).await).name(), PI_RPC_CLOSED);
        client.terminate(); // harmless on a dead process
        assert_eq!(*h.tree_kills.borrow(), [Some(1_000_004_242)]);

        // A tree killer that fails.
        let mut options = h.options();
        options.kill_process_tree_fn = Some(Rc::new(|_| Promise::rejected(JsError::new("taskkill failed"))));
        let client = PiRpcClient::start(options).await.unwrap();
        client.terminate();
        pause(5).await;
        h.pi().exit(None, Some(Signal::SIGKILL));
        assert!(client.exited().await.unwrap().expected);
    });
}

// The catalog

#[test]
fn reads_the_models_and_the_native_default_and_closes_the_process() {
    run(async {
        let h = harness(script());
        let mut query = h.catalog();
        query.extra_args = vec!["--offline".into()];
        let catalog = query_pi_catalog(query).await.unwrap();
        let pi = h.pi();
        assert_eq!(catalog.models.len(), 3);
        assert_eq!((&catalog.models[0]["provider"], &catalog.models[0]["id"]), (&json!("fakeprov"), &json!("dup-model")));
        let current = PiCatalogCurrent { provider: "fakeprov".into(), model_id: "dup-model".into(), thinking_level: "medium".into() };
        assert_eq!(catalog.current, Some(current));
        // `--no-session` and the extra arguments come after `--mode rpc`; nothing is persisted, no model is switched.
        assert_eq!(pi.args, ["cli.js", "--mode", "rpc", "--no-session", "--offline"]);
        let mut sent = pi.kinds();
        sent.sort();
        assert_eq!(sent, ["get_available_models", "get_state", "get_state"]);
        wait_for(|| pi.exit_code.get() == Some(Some(0))).await;
        assert!(pi.child.child.stdin().is_write_ended() && h.tree_kills.borrow().is_empty());

        // Pi's placeholder is no selection.
        let h = harness(script().models([]));
        assert_eq!(query_pi_catalog(h.catalog()).await.unwrap(), PiCatalogSnapshot { models: vec![], current: None });
        assert_eq!(h.pi().state.borrow()["model"], placeholder_model());

        let model = text_model("openrouter", "vendor/model:free");
        let h = harness(Script { model: Some(model.clone()), ..script().models([model_of("a", "x"), model]).level("off") });
        let current = query_pi_catalog(h.catalog()).await.unwrap().current.unwrap();
        assert_eq!((current.provider.as_str(), current.model_id.as_str(), current.thinking_level.as_str()), ("openrouter", "vendor/model:free", "off"));

        let h = harness(script().on_command(|command, pi| {
            let list = command["type"] == "get_available_models";
            if list {
                pi.respond(command, json!({ "models": "not a list" }));
            }
            list
        }));
        assert!(query_pi_catalog(h.catalog()).await.unwrap().models.is_empty());
    });
}

fn model_of(provider: &str, id: &str) -> Value {
    crate::fake_pi::model(provider, id)
}

#[test]
fn a_catalog_read_cancels_dialogs_and_answers_nothing_else() {
    run(async {
        // Before the handshake is answered: the answer comes only once the cancellation has arrived.
        let first = Cell::new(true);
        let h = harness(script().on_command(move |command, pi| {
            if !first.replace(false) {
                return false;
            }
            pi.ui(json!({ "id": "early-select", "method": "select", "title": "Trust this project?", "options": ["Yes", "No"] }));
            pi.ui(json!({ "id": "early-notify", "method": "notify", "message": "starting" }));
            let (command, owner, done) = (command.clone(), pi.clone(), Cell::new(false));
            pi.on_ui_response(move || {
                if !done.replace(true) {
                    owner.handle(&command);
                }
            });
            true
        }));
        assert_eq!(query_pi_catalog(h.catalog()).await.unwrap().models.len(), 3);
        assert_eq!(*h.pi().ui_responses.borrow(), [json!({ "type": "extension_ui_response", "id": "early-select", "cancelled": true })]);

        // Every kind of dialog during the read.
        let h = harness(script().on_command(|command, pi| {
            if command["type"] != "get_available_models" {
                return false;
            }
            for request in [
                json!({ "id": "d-confirm", "method": "confirm", "title": "Sure?", "message": "m" }),
                json!({ "id": "d-input", "method": "input", "title": "Name" }),
                json!({ "id": "d-editor", "method": "editor", "title": "Edit" }),
                json!({ "id": "d-status", "method": "setStatus", "statusKey": "k", "statusText": "t" }),
                json!({ "id": "d-widget", "method": "setWidget", "widgetKey": "k", "widgetLines": ["a"] }),
                json!({ "id": "d-title", "method": "setTitle", "title": "t" }),
                json!({ "id": "d-editor-text", "method": "set_editor_text", "text": "t" }),
            ] {
                pi.ui(request);
            }
            // The extension is blocked on its dialogs, so Pi answers the read only after they were cancelled.
            let (command, owner) = (command.clone(), pi.clone());
            pi.on_ui_response(move || {
                if owner.ui_responses.borrow().len() == 3 {
                    owner.handle(&command);
                }
            });
            true
        }));
        assert_eq!(query_pi_catalog(h.catalog()).await.unwrap().models.len(), 3);
        let answered: Vec<Value> = h.pi().ui_responses.borrow().iter().map(|answer| json!([answer["id"], answer["cancelled"]])).collect();
        assert_eq!(answered, [json!(["d-confirm", true]), json!(["d-input", true]), json!(["d-editor", true])]);
    });
}

#[test]
fn a_catalog_read_waits_for_a_pi_that_starts_slowly_because_the_computer_is_busy() {
    run(async {
        let first = Cell::new(true);
        let h = harness(script().on_command(move |command, pi| {
            let starts = first.replace(false);
            if starts {
                let (command, pi) = (command.clone(), pi.clone());
                spawn(async move {
                    pause(12_000).await;
                    pi.handle(&command);
                });
            }
            starts
        }));
        tokio::time::pause();
        assert_eq!(query_pi_catalog(h.catalog()).await.unwrap().models.len(), 3);
    });
}

#[test]
fn a_catalog_read_has_one_budget_for_everything() {
    run(async {
        let h = harness(Script { silent: true, ..script() });
        let started = Instant::now();
        let error = refused(query_pi_catalog(PiCatalogQuery { timeout_ms: Some(60), ..h.catalog() }).await);
        assert_eq!((error.name(), reason_of(&error).as_str()), (PI_STARTUP, "timeout"));
        assert!(started.elapsed() < Duration::from_millis(1_500));
        assert_eq!(*h.tree_kills.borrow(), [Some(1_000_004_242)]);

        // Pi needs 120 ms of the budget to start; the reads are never answered.
        let first = Cell::new(true);
        let h = harness(script().on_command(move |command, pi| {
            if first.replace(false) {
                let (command, pi) = (command.clone(), pi.clone());
                spawn(async move {
                    pause(120).await;
                    pi.handle(&command);
                });
            }
            true
        }));
        let started = Instant::now();
        let error = refused(query_pi_catalog(PiCatalogQuery { timeout_ms: Some(400), ..h.catalog() }).await);
        assert_eq!(error.name(), PI_RPC_TIMEOUT);
        // What was left of the budget, not a fresh one for each read.
        assert!(error.get("timeoutMs").and_then(|ms| ms.as_u64()).unwrap() <= 281);
        assert!((395..1_000).contains(&started.elapsed().as_millis()), "{:?}", started.elapsed());
        let pi = h.pi();
        wait_for(|| pi.exited()).await;
    });
}

#[test]
fn a_catalog_read_ends_with_the_reason_of_its_signal_or_the_startup_failure() {
    run(async {
        let h = harness(script());
        let stop = AbortController::new();
        stop.abort_with(JsError::new("cancelled before start"));
        let error = refused(query_pi_catalog(PiCatalogQuery { signal: Some(stop.signal()), ..h.catalog() }).await);
        assert_eq!((error.message(), h.spawner.count()), ("cancelled before start", 0));

        let (stop, reason) = (Rc::new(AbortController::new()), JsError::new("settings page closed"));
        let (signal, why) = (stop.signal(), reason.clone());
        let h = harness(script().on_command(move |command, _| {
            let list = command["type"] == "get_available_models";
            if list {
                let (stop, why) = (stop.clone(), why.clone());
                spawn(async move {
                    tokio::task::yield_now().await;
                    stop.abort_with(why);
                });
            }
            list
        }));
        assert!(refused(query_pi_catalog(PiCatalogQuery { signal: Some(signal), ..h.catalog() }).await).same(&reason));
        let pi = h.pi();
        wait_for(|| pi.exited()).await;

        let h = harness(Script { exit_at_start: Some((1, "Error: --mode requires text, json, or rpc\n")), ..script() });
        let error = refused(query_pi_catalog(h.catalog()).await);
        assert_eq!((error.name(), reason_of(&error).as_str()), (PI_STARTUP, "exit"));
        assert_eq!(error.message(), "Pi exited during startup (code 1): Error: --mode requires text, json, or rpc");
    });
}

// `PiJsonlDecoder`; the decoder itself is tested in `tb-engine-kit`.

#[test]
fn refuses_a_record_above_the_limit() {
    let mut decoder = pi_jsonl_decoder(8);
    assert_eq!(decoder.push("12345678\nab".as_bytes()).unwrap(), ["12345678"]);
    assert_eq!(decoder.push("c\r\n\n".as_bytes()).unwrap(), ["abc"]);
    assert_eq!(decoder.push("汉字".as_bytes()).unwrap().len(), 0);
    let error = refused(decoder.push("汉".as_bytes()));
    assert_eq!((error.name(), error.message(), error.get("limitBytes")), (PI_FRAME_TOO_LARGE, "Pi RPC record exceeds 8 bytes", Some(json!(8))));
    let mut decoder = pi_jsonl_decoder(8);
    decoder.push("{}".as_bytes()).unwrap();
    assert_eq!(decoder.end().unwrap(), ["{}"]);
    assert!(decoder.end().unwrap().is_empty());
}

// `tests/pi-rpc-client-exit.test.ts`: real processes, because what is tested (a child's `close` waits
// for every process that holds its stdout or stderr) does not exist in the fake. The peer is a shell
// script that speaks just enough RPC to start a client; it is not Pi.

const PEER: &str = r#"
answer() { printf '{"type":"response","id":"%s","command":"%s","success":true,"data":%s}\n' "$id" "$1" "$2"; }
while IFS= read -r line; do
  id=${line#*\"id\":\"}; id=${id%%\"*}
  case $line in
  *'"get_state"'*) answer get_state '{"sessionId":"s","thinkingLevel":"off"}' ;;
  *'"bash"'*)
    if [ "$PEER_MODE" = tail ]; then
      printf '{"type":"response","id":"%s","command":"bash","success":true,"data":{"output":"尾声 \360\237' "$id"
      /bin/sleep 0.03
      printf '\216\211 done","exitCode":0}}'
      exit 0
    fi
    # What an extension's own helper process does when it is started with inherited stdio and outlives Pi.
    (
      trap '' PIPE
      count=0
      while [ $count -lt 300 ]; do
        [ "$PEER_MODE" = chatty ] && echo 'still here' >&2
        /bin/sleep 0.04 2>/dev/null
        count=$((count + 1))
      done
    ) </dev/null >/dev/null &
    echo $! >"$KEPT_PID_FILE"
    printf '{"type":"bash_execution_update","delta":"last words"}\n'
    /bin/sleep 0.02
    exit 7 ;;
  esac
done
"#;

struct Peer {
    client: PiRpcClient,
    events: Rc<RefCell<Vec<(String, Value)>>>,
    root: TempDir,
}

impl Peer {
    async fn start(mode: &str) -> Self {
        let root = TempDir::new("pi-exit");
        write(&root.path("peer.sh"), PEER);
        let mut env = Env::new();
        env.set("PEER_MODE", mode);
        env.set("KEPT_PID_FILE", root.path("kept.pid"));
        let mut options = PiRpcClientOptions::new(PiLaunchSpec { command: "/bin/sh".into(), args: vec![root.path("peer.sh")] }, root.0.clone(), env);
        options.kill_process_tree_fn = Some(Rc::new(|_| Promise::resolved(())));
        let client = PiRpcClient::start(options).await.unwrap();
        Self { events: events(&client), client, root }
    }

    fn kept(&self) -> Option<i32> {
        std::fs::read_to_string(self.root.path("kept.pid")).ok()?.trim().parse().ok()
    }

    /// The other process was left alone: only our end of the pipe was closed.
    fn kept_alive(&self) -> bool {
        // SAFETY: signal 0 only asks whether the process exists.
        self.kept().is_some_and(|pid| unsafe { libc::kill(pid, 0) } == 0)
    }

    async fn end(&self) -> (PiExit, Duration) {
        let started = Instant::now();
        let pending = ask(&self.client, json!({ "type": "bash", "command": "anything" }));
        let exit = tokio::time::timeout(Duration::from_secs(8), self.client.exited()).await.expect("still open").unwrap();
        assert_eq!((exit.code, exit.expected), (Some(7), false));
        // What Pi wrote before it died was still read.
        assert_eq!(self.events.borrow().iter().map(|(_, raw)| raw["delta"].clone()).collect::<Vec<_>>(), ["last words"]);
        assert!(!self.client.is_alive());
        assert_eq!(refused(pending.await).name(), PI_RPC_CLOSED);
        assert_eq!(refused(ask(&self.client, kind("get_state")).await).name(), PI_RPC_CLOSED);
        assert!(self.kept_alive());
        (exit, started.elapsed())
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.client.terminate();
        if let Some(pid) = self.kept() {
            // SAFETY: a process this test started.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

#[test]
fn ends_once_pi_has_exited_and_the_pipes_are_quiet() {
    run(async {
        let (_, took) = Peer::start("quiet").await.end().await;
        assert!(took < Duration::from_millis(2_500), "{took:?}");
    });
}

#[test]
fn ends_within_a_fixed_time_while_another_process_keeps_writing() {
    run(async {
        let (_, took) = Peer::start("chatty").await.end().await;
        // Its output kept the quiet period from ever starting, so it was the limit that ended the wait.
        assert!(took > Duration::from_secs(2), "{took:?}");
    });
}

#[test]
fn delivers_a_last_answer_split_inside_a_character_and_without_a_newline() {
    run(async {
        let peer = Peer::start("tail").await;
        let answer = ask(&peer.client, json!({ "type": "bash", "command": "anything" })).await.unwrap();
        assert_eq!((answer.str_prop("output"), &answer["exitCode"]), (Some("尾声 🎉 done"), &json!(0)));
        let exit = peer.client.exited().await.unwrap();
        assert_eq!((exit.code, exit.signal, exit.expected), (Some(0), None, false));
    });
}
