//! What happens to a living `agy` between two messages: it is ended when
//! nobody needs it any more, and asked for the quota of its account. From
//! `tests/antigravity-acp-adapter.test.ts` (idle sessions) and
//! `tests/quota-deepseek-pi-antigravity.test.ts` (live workers).
mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::{Log, TempDir, advance, run, run_paused, settle, until};
use tb_engine_antigravity::antigravity_acp_adapter::{AntigravityAcpAdapter, AntigravityAcpAdapterOptions};
use tb_engine_antigravity::antigravity_adapter::{ProcessAntigravityAdapter, ProcessAntigravityAdapterOptions};
use tb_engine_antigravity::antigravity_local_server::{AntigravityLocalProbeDeps, LocalConnectReply};
use tb_engine_api::{EngineAdapter, Locale, QuotaOptions, StopBackground, UserMessageInput};
use tb_engine_kit::child::SpawnFn;
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::turn_cancellation::app_user_stop_reason;
use tb_engine_kit::{Env, Platform};
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::{AbortController, JsError, Promise, Value, json, time};

const SESSION: &str = "3dc54fa6-0000-4000-8000-00000000000a";

fn say(child: &FakeChild, message: &Value) {
    drop(child.stdout().write(format!("{}\n", stringify(message))));
}

fn update(child: &FakeChild, update: Value) {
    say(child, &json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": SESSION, "update": update } }));
}

/// Calls `heard` with every line written to the process.
fn on_line(child: &FakeChild, heard: impl Fn(Value) + 'static) {
    let rest = RefCell::new(String::new());
    child.stdin().on_data(move |chunk| {
        rest.borrow_mut().push_str(std::str::from_utf8(chunk).unwrap());
        loop {
            let end = rest.borrow().find('\n');
            let Some(end) = end else { break };
            let line: String = rest.borrow_mut().drain(..=end).collect();
            heard(parse(&line).unwrap());
        }
    });
}

/// An `agy acp` that answers every prompt; `during` runs before the answer.
fn acp_child(pid: u32, log: &Log, during: impl Fn(&FakeChild) + 'static) -> FakeChild {
    let child = FakeChild::new(pid);
    let (server, log) = (child.clone(), log.clone());
    on_line(&child, move |message| {
        let result = match message.str_prop("method").unwrap_or_default() {
            "initialize" => json!({ "protocolVersion": 1, "agentCapabilities": { "sessionCapabilities": { "close": {}, "resume": {} } } }),
            "session/new" => json!({ "sessionId": SESSION, "configOptions": [] }),
            "session/prompt" => {
                during(&server);
                update(&server, json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "a" } }));
                json!({ "stopReason": "end_turn" })
            }
            "session/close" => {
                log.add("close");
                json!({})
            }
            other => panic!("unexpected {other}"),
        };
        say(&server, &json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }));
    });
    child
}

fn idle_adapter(child: &FakeChild, log: &Log) -> AntigravityAcpAdapter {
    let (process, killed, started) = (child.clone(), log.clone(), tokio::time::Instant::now());
    let spawn: SpawnFn = Rc::new(move |_, _, _| Ok(process.child.clone()));
    let end = child.clone();
    AntigravityAcpAdapter::new(
        "agy",
        AntigravityAcpAdapterOptions {
            child_env: Some(Env::new()),
            workspace_path: "/tmp/agy-workspace".to_owned(),
            spawn_fn: Some(spawn),
            kill_process_tree_fn: Some(Rc::new(move |pid, _| {
                killed.add(format!("kill:{}", pid.unwrap()));
                end.exit(None, Some(tb_engine_kit::Signal::SIGTERM));
                Promise::resolved(())
            })),
            idle_worker_ttl_ms: Some(1_000),
            idle_sweep_interval_ms: Some(500),
            now: Some(Rc::new(move || 1_800_000_000_000.0 + started.elapsed().as_millis() as f64)),
            ..AntigravityAcpAdapterOptions::default()
        },
    )
}

fn hello() -> UserMessageInput {
    UserMessageInput { text: "a".to_owned(), ..UserMessageInput::default() }
}

#[test]
fn recycles_an_idle_session_by_closing_it_before_the_kill() {
    run_paused(async {
        let log = Log::new();
        let child = acp_child(900, &log, |_| {});
        let adapter = idle_adapter(&child, &log);
        assert_eq!(adapter.send_user_message("tarobot-1", hello()).await.unwrap().text, "a");
        advance(900).await;
        assert_eq!(log.all(), Vec::<String>::new());
        advance(700).await;
        assert_eq!(log.all(), ["close", "kill:900"]);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn keeps_an_idle_session_whose_background_command_still_runs() {
    run_paused(async {
        let log = Log::new();
        let child = acp_child(900, &log, |server| {
            update(server, json!({ "sessionUpdate": "usage_update", "used": 90, "size": 1000 }));
            update(
                server,
                json!({ "sessionUpdate": "tool_call", "toolCallId": "call_bg", "name": "run_command", "kind": "execute", "title": "sleep 10",
                "status": "in_progress", "rawInput": { "CommandLine": "sleep 10", "WaitMsBeforeAsync": 500 } }),
            );
        });
        let adapter = idle_adapter(&child, &log);
        adapter.send_user_message("tarobot-1", hello()).await.unwrap();
        advance(5_000).await;
        assert_eq!(log.all(), Vec::<String>::new());
        update(&child, json!({ "sessionUpdate": "tool_call_update", "toolCallId": "call_bg", "status": "completed" }));
        advance(5_000).await;
        assert_eq!(log.all(), ["close", "kill:900"]);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn remembers_over_a_restart_of_the_bot_that_a_swarm_was_stopped() {
    run(async {
        let root = TempDir::new("ended-swarm");
        let members = json!({ "members": { "reader": { "role": "worker", "phase": "RUNNING" } } });
        root.write(&format!("brain/{SESSION}/.system_generated/swarm/members.json"), members.to_string());
        let start = || {
            let options = AntigravityAcpAdapterOptions {
                child_env: Some(Env::new()),
                workspace_path: root.text(),
                config_path: Some(root.path("config.json")),
                brain_dir: Some(root.path("brain")),
                spawn_fn: Some(Rc::new(|_, _, _| panic!("no agy is needed"))),
                ..AntigravityAcpAdapterOptions::default()
            };
            AntigravityAcpAdapter::new("agy", options)
        };
        let swarm = async |adapter: &AntigravityAcpAdapter| {
            let swarm = serde_json::to_value(adapter.list_tasks(SESSION).await.unwrap()).unwrap()["swarm"].clone();
            json!([swarm["active"], swarm["statusText"], swarm["members"][0]["state"]])
        };
        let first = start();
        assert_eq!(swarm(&first).await, json!([true, null, "waiting"]));
        let stop = async |scope: &'static str| {
            let input = StopBackground { scope: Some(scope), locale: Some(Locale::En), ..StopBackground::default() };
            first.stop_background_work(SESSION, input).await.unwrap().summary
        };
        assert_eq!(stop("conversation").await, None);
        assert_eq!(stop("swarm").await.as_deref(), Some("Stopped the active swarm and ended all running workers."));
        assert_eq!(stop("swarm").await, None);
        first.destroy().await.unwrap();
        assert_eq!(swarm(&start()).await, json!([false, "Stopped by user", "killed"]));
    });
}

#[test]
fn keeps_the_end_of_a_swarm_for_later_only_when_the_person_stopped_it() {
    for (reason, later) in [(Some(app_user_stop_reason()), json!([false, "killed"])), (None, json!([true, "waiting"]))] {
        run(async {
            let root = TempDir::new("stopped-swarm");
            root.write("config.json", r#"{"engine":"antigravity","approvalMode":"bypass"}"#);
            let members = json!({ "members": { "reader": { "role": "worker", "phase": "RUNNING" } } });
            root.write(&format!("brain/{SESSION}/.system_generated/swarm/members.json"), members.to_string());
            let (child, prompted) = (FakeChild::new(0), Log::new());
            let (server, prompts) = (child.clone(), prompted.clone());
            on_line(&child, move |message| {
                let result = match message.str_prop("method").unwrap_or_default() {
                    "initialize" => json!({ "protocolVersion": 1, "agentCapabilities": { "sessionCapabilities": { "close": {}, "resume": {} } } }),
                    "session/new" => json!({ "sessionId": SESSION, "configOptions": [] }),
                    "session/prompt" => return prompts.add("prompt"),
                    "session/close" => json!({}),
                    _ => return,
                };
                say(&server, &json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }));
            });
            let start = || {
                let (process, end) = (child.clone(), child.clone());
                let options = AntigravityAcpAdapterOptions {
                    child_env: Some(Env::new()),
                    workspace_path: root.text(),
                    config_path: Some(root.path("config.json")),
                    brain_dir: Some(root.path("brain")),
                    spawn_fn: Some(Rc::new(move |_, _, _| Ok(process.child.clone()))),
                    kill_process_tree_fn: Some(Rc::new(move |_, _| {
                        end.exit(None, Some(tb_engine_kit::Signal::SIGTERM));
                        Promise::resolved(())
                    })),
                    ..AntigravityAcpAdapterOptions::default()
                };
                Rc::new(AntigravityAcpAdapter::new("agy", options))
            };
            let swarm = async |adapter: &AntigravityAcpAdapter| {
                let swarm = serde_json::to_value(adapter.list_tasks(SESSION).await.unwrap()).unwrap()["swarm"].clone();
                json!([swarm["active"], swarm["members"][0]["state"]])
            };
            let (first, stop) = (start(), AbortController::new());
            let input = UserMessageInput { text: "/swarm read a file".to_owned(), abort_signal: Some(stop.signal()), ..UserMessageInput::default() };
            let sender = first.clone();
            let turn = Promise::start(async move { sender.send_user_message("tarobot-1", input).await.map(drop) });
            assert!(until(|| !prompted.all().is_empty(), 5_000).await);
            match reason {
                Some(reason) => stop.abort_with(reason),
                None => stop.abort(),
            }
            assert_eq!(turn.await.unwrap_err().message(), "Task was stopped by user");
            assert_eq!(swarm(&first).await, json!([false, "killed"]));
            first.destroy().await.unwrap();
            assert_eq!(swarm(&start()).await, later);
        });
    }
}

/// A machine on which the `agy` with the process id listens and tells the quota.
fn local_probe(probed: &Log) -> AntigravityLocalProbeDeps {
    let probed = probed.clone();
    AntigravityLocalProbeDeps {
        platform: Some(Platform::Darwin),
        exec_file: Some(Rc::new(move |file: &str, args: Vec<String>, _| {
            let output = if file == "lsof" {
                let pid = args.last().unwrap();
                probed.add(pid.clone());
                format!("agy {pid} user 13u IPv4 0x2 0t0 TCP 127.0.0.1:63645 (LISTEN)\n")
            } else {
                String::new()
            };
            Promise::resolved(output)
        })),
        request: Some(Rc::new(|request| {
            let known = request.endpoint.port == 63_645 && !request.tls && request.path.ends_with("RetrieveUserQuotaSummary");
            let reset = time::iso(time::now_ms() + 3_600_000);
            let text = stringify(&json!({ "response": { "groups": [{ "displayName": "Gemini Models", "description": "Models within this group: Gemini 4 Neon",
                "buckets": [{ "bucketId": "gemini-5h", "displayName": "Five Hour Limit Remaining", "remainingFraction": 0.75, "resetTime": reset }] }] } }));
            Promise::resolved(known.then_some(LocalConnectReply { status: 200, text }))
        })),
    }
}

fn refresh() -> QuotaOptions {
    QuotaOptions { refresh: true, ..QuotaOptions::default() }
}

/// Both adapters ask the process they started, until somebody else signs in.
async fn probes_its_worker(adapter: &dyn EngineAdapter, home: &TempDir, probed: &Log, quota_calls: &Log, pid: &str) {
    home.write(".gemini/antigravity-cli/cache/onboarding.json", r#"{"onboardingComplete":true}"#);
    adapter.send_user_message("tarobot-1", hello()).await.unwrap();
    let ready = adapter.get_account_quota(refresh()).await.unwrap().snapshot;
    assert_eq!(ready["state"], "ready", "{ready}");
    assert_eq!(ready["pools"][0]["windows"][0].f64_prop("usedPercent"), Some(25.0));
    assert_eq!((probed.all(), quota_calls.all()), (vec![pid.to_owned()], vec![]));

    home.write(".gemini/antigravity-cli/cache/onboarding.json", r#"{"onboardingComplete":true,"consumerOnboardingComplete":true}"#);
    let switched = adapter.get_account_quota(refresh()).await.unwrap().snapshot;
    assert_eq!(switched["reason"], "native_unverified");
    assert_eq!((probed.all(), quota_calls.all()), (vec![pid.to_owned()], vec!["--version".to_owned()]));
}

#[test]
fn asks_live_workers_for_the_quota_and_stops_after_an_account_switch() {
    run_paused(async {
        let home = TempDir::new("agy-local-quota");
        let env = || Some([("HOME", home.text()), ("PATH", "/usr/bin:/bin".to_owned())].into_iter().collect::<Env>());
        let refuse = |log: &Log, args: &[String]| {
            log.add(args.join(" "));
            Err(JsError::new("no quota command"))
        };

        let (log, probed, quota_calls) = (Log::new(), Log::new(), Log::new());
        let (child, asked) = (acp_child(6_441, &log, |_| {}), quota_calls.clone());
        let adapter = AntigravityAcpAdapter::new(
            "agy",
            AntigravityAcpAdapterOptions {
                child_env: env(),
                workspace_path: home.text(),
                spawn_fn: Some(Rc::new(move |_, _, _| Ok(child.child.clone()))),
                quota_spawn_fn: Some(Rc::new(move |_, args, _| refuse(&asked, args))),
                kill_process_tree_fn: Some(Rc::new(|_, _| Promise::resolved(()))),
                local_quota_probe: Some(Some(local_probe(&probed))),
                idle_sweep_interval_ms: Some(0),
                ..AntigravityAcpAdapterOptions::default()
            },
        );
        probes_its_worker(&adapter, &home, &probed, &quota_calls, "6441").await;
        adapter.destroy().await.unwrap();

        let (probed, quota_calls) = (Log::new(), Log::new());
        let (child, asked) = (FakeChild::new(7_552), quota_calls.clone());
        let server = child.clone();
        on_line(&child, move |_| {
            say(&server, &json!({ "event": "init", "conversation_id": SESSION, "init": {} }));
            say(&server, &json!({ "event": "result", "result": { "conversation_id": SESSION, "status": "SUCCESS", "response": "a" } }));
        });
        let process = child.clone();
        let adapter = ProcessAntigravityAdapter::new(
            "agy",
            ProcessAntigravityAdapterOptions {
                child_env: env(),
                workspace_path: Some(home.text()),
                spawn_fn: Some(Rc::new(move |_, args, _| if args.len() == 1 { refuse(&asked, args) } else { Ok(process.child.clone()) })),
                kill_process_tree_fn: Some(Rc::new(|_, _| Promise::resolved(()))),
                local_quota_probe: Some(Some(local_probe(&probed))),
                ..ProcessAntigravityAdapterOptions::default()
            },
        );
        probes_its_worker(&adapter, &home, &probed, &quota_calls, "7552").await;
        child.exit(Some(0), None);
        adapter.destroy().await.unwrap();
        settle().await;
    });
}
