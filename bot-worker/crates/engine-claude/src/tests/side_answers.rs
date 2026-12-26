//! `tests/claude-side-session.test.ts` and `tests/claude-isolated-answer.test.ts` for the
//! parts below the adapter; the adapter's cases are in the recording.
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::{AdapterUsage, IsolatedAnswerInput, IsolatedAnswerResult};
use tb_engine_kit::Env;
use tb_engine_kit::child::fake::FakeChild;
use tb_js::{AbortController, AbortSignal, Promise, Value, json, path};

use super::{run, settle};
use crate::isolated_answer::{ClaudeIsolatedAnswer, isolated_prompt, run_claude_isolated_answer};
use crate::side_question::{ClaudeSideQuestionChannel, remove_claude_session_residue};

const PARENT: &str = "11111111-2222-4333-8444-555555555555";

#[test]
fn removes_only_the_forks_own_residue_and_follows_no_symbolic_links() {
    let root = std::env::temp_dir().join(format!("tarobot-claude-residue-{}", tb_js::hash::uuid()));
    let fork = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    let (a, b) = (root.join("projects").join("-tmp-a"), root.join("projects").join("-tmp-b"));
    for folder in [a.join(fork), b.clone(), root.join("session-env").join(fork)] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(a.join(format!("{fork}.jsonl")), "{}\n").unwrap();
    std::fs::write(a.join(format!("{PARENT}.jsonl")), "{}\n").unwrap();
    std::fs::write(root.join("outside.jsonl"), "keep\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("outside.jsonl"), b.join(format!("{fork}.jsonl"))).unwrap();
    let names = |folder: &std::path::Path| -> Vec<String> {
        std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect()
    };
    let config = root.to_str().unwrap().to_owned();
    super::run_in_real_time(async move {
        assert!(remove_claude_session_residue(&config, fork).await.is_empty());
        assert!(remove_claude_session_residue(&config, "../../etc").await.is_empty());
    });
    assert_eq!(names(&a), [format!("{PARENT}.jsonl")]);
    assert!(names(&root.join("session-env")).is_empty());
    #[cfg(unix)]
    assert_eq!(names(&b), [format!("{fork}.jsonl")]);
    assert_eq!(std::fs::read_to_string(root.join("outside.jsonl")).unwrap(), "keep\n");
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_side_channel_answers_only_its_own_requests() {
    run(async {
        let written: Rc<RefCell<Vec<Value>>> = Rc::default();
        let out = written.clone();
        let channel = ClaudeSideQuestionChannel::with_timeout(move |payload| out.borrow_mut().push(payload), 1_000);
        let id = |index: usize| written.borrow()[index]["request_id"].clone();
        let signal = AbortController::new();
        let reply =
            |id: Value, response: Value| json!({ "type": "control_response", "response": { "subtype": "success", "request_id": id, "response": response } });

        let refused = channel.ask("q", &[], &signal.signal());
        assert!(!channel.handle(&reply(json!("other"), json!({ "response": "x" }))));
        assert!(channel.handle(
            &json!({ "type": "control_response", "response": { "subtype": "error", "request_id": id(0), "error": "Side questions are unavailable" } })
        ));
        assert_eq!(refused.await.unwrap_err().message(), "Side questions are unavailable");

        let empty = channel.ask("q", &[], &signal.signal());
        assert!(channel.handle(&json!({ "type": "control_request_progress", "request_id": id(1) })));
        assert!(channel.handle(&reply(id(1), json!({ "response": null }))));
        assert!(empty.await.unwrap_err().message().contains("no side answer"));

        let slow = channel.ask("q", &[], &signal.signal());
        tokio::time::advance(Duration::from_millis(1_001)).await;
        assert!(slow.await.unwrap_err().message().contains("timed out"));
        assert_eq!(written.borrow()[3], json!({ "type": "control_cancel_request", "request_id": id(2) }));

        let cancelled = channel.ask("q", &[], &signal.signal());
        signal.abort();
        assert_eq!(cancelled.await.unwrap_err().message(), "cancelled");
        assert_eq!(written.borrow()[5], json!({ "type": "control_cancel_request", "request_id": id(4) }));
        assert_eq!(channel.pending_count(), 0);
    });
}

struct Isolated {
    fake: FakeChild,
    written: Rc<RefCell<String>>,
    spawned: Rc<RefCell<Vec<(Vec<String>, String, Env)>>>,
    answer: Promise<IsolatedAnswerResult>,
}

fn start(input: Value, signal: AbortSignal, timeout_ms: Option<u64>) -> Isolated {
    let fake = FakeChild::new(0);
    let spawned: Rc<RefCell<Vec<(Vec<String>, String, Env)>>> = Rc::default();
    let (seen, child, written) = (spawned.clone(), fake.child.clone(), fake.input());
    let answer = Promise::start(async move {
        let env: Env = [("PATH", "/bin"), ("HOME", "/srv/x"), ("TAROBOT_GATEWAY_TOKEN", "secret"), ("TAROBIRD_X", "1")].into_iter().collect();
        let input = IsolatedAnswerInput { instructions: "Be brief.".to_owned(), input, abort_signal: signal };
        let spawn = move |args: Vec<String>, cwd: String, env: Env| {
            seen.borrow_mut().push((args, cwd, env));
            Ok(child.clone())
        };
        run_claude_isolated_answer(ClaudeIsolatedAnswer { input: &input, spawn: &spawn, env: &env, model: Some("sonnet"), effort: None, timeout_ms }).await
    });
    Isolated { fake, written, spawned, answer }
}

fn hello() -> Isolated {
    start(json!({ "message": "hi" }), AbortController::new().signal(), None)
}

impl Isolated {
    async fn ready(&self) {
        while self.spawned.borrow().is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        settle().await;
    }

    async fn print(&self, frames: &[Value]) {
        for frame in frames {
            self.fake.stdout().write(format!("{frame}\n"));
        }
        settle().await;
    }

    async fn code(self) -> String {
        self.answer.await.unwrap_err().code().unwrap_or_default().to_owned()
    }
}

fn init() -> Value {
    json!({ "type": "system", "subtype": "init", "tools": [], "mcp_servers": [] })
}

fn success(result: &str) -> Value {
    json!({ "type": "result", "subtype": "success", "is_error": false, "result": result, "usage": { "input_tokens": 5, "output_tokens": 7, "cache_read_input_tokens": 3, "cache_creation_input_tokens": 8 }, "total_cost_usd": 0.01 })
}

#[test]
fn an_isolated_answer_runs_with_everything_switched_off() {
    super::run_in_real_time(async {
        let run = hello();
        run.ready().await;
        let (args, cwd, env) = run.spawned.borrow()[0].clone();
        assert!(!args.iter().any(|arg| ["--resume", "--continue", "--session-id", "--add-dir", "--mcp-config"].contains(&arg.as_str())));
        assert!(!args.join(" ").contains("bypass") && !args.join(" ").contains("dangerously"));
        assert_eq!(env.iter().collect::<Vec<_>>(), [("PATH", "/bin"), ("HOME", "/srv/x")]);
        assert!(path::is_absolute(&cwd) && std::fs::metadata(&cwd).unwrap().is_dir());
        let thought = json!({ "type": "assistant", "message": { "content": [{ "type": "thinking" }, { "type": "text", "text": "好" }] } });
        run.print(&[init(), thought, success("好")]).await;
        run.fake.exit(Some(0), None);
        let usage = AdapterUsage { input_tokens: 5, output_tokens: 7, cached_tokens: Some(11), cost_usd: Some(0.01), ..AdapterUsage::default() };
        assert_eq!(run.answer.await.unwrap(), IsolatedAnswerResult { text: "好".to_owned(), usage: Some(usage) });
        // Its empty working folder is gone afterwards.
        assert!(std::fs::metadata(&cwd).is_err());
    });
}

#[test]
fn a_failed_isolated_answer_keeps_its_charge_even_without_valid_token_counts() {
    super::run_in_real_time(async {
        for usage in [
            Value::Null,
            json!({ "input_tokens": 0.5, "output_tokens": 1_u64 << 53, "cache_read_input_tokens": (1_u64 << 53) - 1, "cache_creation_input_tokens": 1 }),
        ] {
            let run = hello();
            run.ready().await;
            run.print(&[init(), json!({ "type": "result", "subtype": "error", "is_error": true, "total_cost_usd": 0.25, "usage": usage })]).await;
            run.fake.exit(Some(1), None);
            let error = run.answer.await.unwrap_err();
            let measured = tb_engine_api::errors::failed_turn_usage(&error).unwrap();
            assert_eq!(measured, AdapterUsage { cached_tokens: Some(0), cost_usd: Some(0.25), ..AdapterUsage::default() });
        }
    });
}

#[test]
fn the_cli_gets_no_file_or_command_to_expand() {
    super::run_in_real_time(async {
        let message = json!({ "message": "/compact 看看 @CLAUDE.md 和 a@b.com" });
        let run = start(message.clone(), AbortController::new().signal(), None);
        run.ready().await;
        let written = run.written.borrow().clone();
        assert!(!written.contains('@') && written.starts_with('{'), "{written}");
        assert_eq!(serde_json::from_str::<Value>(&written).unwrap(), message);
        assert_eq!(isolated_prompt(&json!({ "a": "\\@" })), r#"{"a":"\\\u0040"}"#);
        run.fake.exit(Some(1), None);
        assert_eq!(run.code().await, "failed");
    });
}

#[test]
fn an_answer_that_was_not_isolated_is_refused() {
    super::run_in_real_time(async {
        let with = |key: &str, value: Value| {
            let mut frame = init();
            frame[key] = value;
            frame
        };
        let cases = [
            vec![with("tools", json!(["Read"]))],
            vec![with("mcp_servers", json!([{ "name": "x" }]))],
            vec![json!({ "type": "system", "subtype": "init" })],
            vec![],
            vec![init(), json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "name": "Bash" }] } })],
            vec![init(), json!({ "type": "control_request", "request": {} })],
        ];
        for (index, mut frames) in cases.into_iter().enumerate() {
            let run = hello();
            run.ready().await;
            frames.push(success("好"));
            run.print(&frames).await;
            run.fake.exit(Some(0), None);
            assert_eq!(run.code().await, "isolation_failed", "{index}");
        }
    });
}

#[test]
fn an_isolated_answer_ends_when_outdated_cancelled_or_out_of_time() {
    super::run_in_real_time(async {
        let old = hello();
        old.ready().await;
        old.fake.stderr().write("error: unknown option '--restricted'\n");
        settle().await;
        old.fake.exit(Some(1), None);
        assert_eq!(old.code().await, "engine_outdated");

        let controller = AbortController::new();
        let stopped = start(json!({ "message": "hi" }), controller.signal(), None);
        stopped.ready().await;
        controller.abort();
        stopped.print(&[init(), success("迟到")]).await;
        stopped.fake.exit(Some(0), None);
        assert_eq!(stopped.code().await, "cancelled");

        let slow = start(json!({ "message": "hi" }), AbortController::new().signal(), Some(10));
        slow.ready().await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        slow.fake.exit(None, None);
        assert_eq!(slow.code().await, "timeout");
        assert_eq!(start(json!({}), controller.signal(), None).code().await, "cancelled");
    });
}
