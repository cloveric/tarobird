//! Both adapters against real processes: shell scripts in place of `agy`, and
//! what the original told about each of them (`vectors/antigravity-processes.ts`).
#![cfg(unix)]
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;
use std::rc::Rc;
use std::time::Duration;

use tb_engine_antigravity::antigravity_acp_adapter::{AcpResumeProbe, AntigravityAcpAdapter, AntigravityAcpAdapterOptions, probe_antigravity_acp_resume};
use tb_engine_antigravity::antigravity_adapter::{ProcessAntigravityAdapter, ProcessAntigravityAdapterOptions};
use tb_engine_api::*;
use tb_engine_kit::acp_connection::request_error_code;
use tb_engine_kit::env::Env;
use tb_js::json::{ValueExt, json, parse, stringify};
use tb_js::{JsError, Promise, Res, Value, obj};
use tb_protocol::approval_mode::ApprovalMode;

const SESSION: &str = "3dc54fa6-0000-4000-8000-00000000000a";

fn failure(error: &JsError) -> Value {
    let mut told = json!({ "name": error.name(), "message": error.message() });
    // The codes of JSON-RPC are numbers.
    if let Some(code) = request_error_code(error).map(Value::from).or_else(|| error.code().map(Value::from)) {
        told["code"] = code;
    }
    json!({ "err": told })
}

fn answer<T>(result: Res<T>, describe: impl FnOnce(T) -> Value) -> Value {
    result.map_or_else(|error| failure(&error), |value| json!({ "ok": describe(value) }))
}

async fn turn(adapter: &dyn EngineAdapter, session: &mut String, text: &str) -> Value {
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let input = UserMessageInput {
        text: text.to_owned(),
        on_engine_event: Some(Rc::new(move |event| {
            sink.borrow_mut().push(serde_json::to_value(&event).unwrap());
            Promise::resolved(())
        })),
        ..UserMessageInput::default()
    };
    let mut told = answer(adapter.send_user_message(session, input).await, |response| {
        if let Some(id) = &response.session_id {
            session.clone_from(id);
        }
        json!({ "text": response.text, "sessionId": response.session_id })
    });
    told["events"] = json!(events.take());
    told
}

/// What a case does with the adapter, and what came of it.
async fn tell(adapter: &dyn EngineAdapter, act: &str, turns: usize, file: &str, home: &str, env: &Env) -> Value {
    let workspace = Some(home.to_owned());
    let mut told = Vec::new();
    match act {
        "quota" => {
            let quota = adapter.get_account_quota(QuotaOptions { refresh: true, ..QuotaOptions::default() }).await.unwrap();
            let known = serde_json::to_value(&quota.snapshot).unwrap();
            told.push(["state", "reason", "authMode", "capability"].into_iter().map(|key| (key.to_owned(), known[key].clone())).collect());
        }
        "probe" => told.push(answer(probe_antigravity_acp_resume(file, env, ApprovalMode::Normal, None).await, |probe| {
            json!(match probe {
                AcpResumeProbe::Supported => "supported",
                AcpResumeProbe::TimedOut => "timed_out",
                AcpResumeProbe::Unavailable => "unavailable",
                AcpResumeProbe::ResumeUnsupported => "resume_unsupported",
                AcpResumeProbe::ProtocolUnsupported => "protocol_unsupported",
                AcpResumeProbe::ExitUnconfirmed => "exit_unconfirmed",
            })
        })),
        "history" => {
            let input = HistoryStateInput { workspace_override: workspace, ..HistoryStateInput::default() };
            told.push(answer(adapter.get_history_state(SESSION, input).await, |state| {
                assert!(state.fork.is_none());
                obj! { "head": state.head, "blocked" ?: state.blocked.map(|blocked| blocked.to_string()) }
            }));
        }
        "fork" => {
            let input = HistoryChange { workspace_override: workspace, expected_head: Some(None), ..HistoryChange::default() };
            told.push(answer(adapter.fork_history(SESSION, input).await, |result| match result {
                HistoryResult::Rejected { reason, .. } => json!({ "outcome": "rejected", "reason": reason.to_string() }),
                _ => json!("another outcome"),
            }));
        }
        "side" => {
            let input = OpenSideInput { source_session_id: SESSION.to_owned(), inherit_tools: true, workspace_override: workspace, ..OpenSideInput::default() };
            told.push(answer(adapter.open_side_session(input).await, |_| json!(true)));
        }
        _ => {
            let mut session = "tarobot-1".to_owned();
            for _ in 0..turns {
                told.push(turn(adapter, &mut session, if act == "/goal" { "/goal finish it" } else { "a" }).await);
            }
        }
    }
    Value::Array(told)
}

#[test]
fn tells_about_processes_what_the_original_told() {
    let recorded = parse(include_str!("../../../vectors/antigravity-processes.json")).unwrap();
    let dir = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("agy-real-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let home = dir.to_str().unwrap().to_owned();
    // Quota is only asked for where somebody has signed in.
    let signed_in = dir.join(".gemini/antigravity-cli/cache");
    std::fs::create_dir_all(&signed_in).unwrap();
    std::fs::write(signed_in.join("onboarding.json"), r#"{"onboardingComplete":true}"#).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let failures = tokio::task::LocalSet::new().block_on(&runtime, async {
        let mut failures = Vec::new();
        for (index, case) in recorded.as_array().unwrap().iter().enumerate() {
            let (name, kind, act) = (case.str_prop("name").unwrap(), case.str_prop("runtime").unwrap(), case.str_prop("act").unwrap());
            let file = dir.join(format!("agy-{index}")).to_str().unwrap().to_owned();
            if let Some(script) = case.str_prop("script") {
                std::fs::write(&file, format!("#!/bin/sh\necho $$ > \"$0.pid\"\n{script}\n")).unwrap();
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            for _ in 0..3 {
                let mut env = Env::new();
                for (name, value) in [("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"), ("HOME", &home), ("TMPDIR", &home)] {
                    env.set(name, value.to_owned());
                }
                let adapter: Rc<dyn EngineAdapter> = if kind == "acp" {
                    Rc::new(AntigravityAcpAdapter::new(
                        &file,
                        AntigravityAcpAdapterOptions {
                            child_env: Some(env.clone()),
                            workspace_path: home.clone(),
                            brain_dir: Some(format!("{home}/brain")),
                            idle_sweep_interval_ms: Some(0),
                            ..AntigravityAcpAdapterOptions::default()
                        },
                    ))
                } else {
                    Rc::new(ProcessAntigravityAdapter::new(
                        &file,
                        ProcessAntigravityAdapterOptions {
                            child_env: Some(env.clone()),
                            workspace_path: Some(home.clone()),
                            ..ProcessAntigravityAdapterOptions::default()
                        },
                    ))
                };
                let known = case.arr_prop("turns").unwrap();
                let told = tokio::time::timeout(Duration::from_secs(20), tell(&*adapter, act, known[0].as_array().unwrap().len(), &file, &home, &env))
                    .await
                    .expect(name);
                let told = parse(&stringify(&told).replace(&file, "{agy}")).unwrap();
                if !known.contains(&told) {
                    failures.push(format!("{kind}, {act}, {name}:\n    {}\n  recorded:\n    {}", stringify(&told), stringify(&known[0])));
                }
                adapter.destroy().await.unwrap();
                if case.prop("script").is_some() {
                    let pid = std::fs::read_to_string(format!("{file}.pid")).unwrap().trim().to_owned();
                    let mut waited = 0;
                    // SAFETY: signal 0 only asks whether the process exists.
                    while unsafe { libc::kill(pid.parse().unwrap(), 0) } == 0 {
                        assert!(waited < 500, "{kind}, {act}, {name}: still running");
                        waited += 1;
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
            }
        }
        failures
    });
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
