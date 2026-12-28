//! Cases of `tests/claude-stream-adapter.test.ts` and
//! `tests/claude-session-usage.test.ts` that the recording cannot hold: a
//! program that is not there, a store that cannot be written, a very long line.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use tb_engine_api::*;
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::engine_process::spawn_engine_fn;
use tb_engine_kit::{Env, SpawnFn};
use tb_js::{AbortController, JsError, Promise, Res, Value, json};

use super::{run, run_in_real_time, settle};
use crate::kill;
use crate::stream_adapter::{ClaudeStreamAdapter, ClaudeStreamAdapterOptions, HistoryHelper};

const SESSION: &str = "tarobot-901";

struct Engine {
    adapter: ClaudeStreamAdapter,
    children: Rc<RefCell<Vec<(FakeChild, Rc<RefCell<String>>)>>>,
}

fn options(spawn: SpawnFn) -> ClaudeStreamAdapterOptions {
    ClaudeStreamAdapterOptions { child_env: Some(Env::default()), spawn, history_helper: HistoryHelper::None, ..Default::default() }
}

fn engine(change: impl FnOnce(&mut ClaudeStreamAdapterOptions)) -> Engine {
    let children: Rc<RefCell<Vec<(FakeChild, Rc<RefCell<String>>)>>> = Rc::default();
    let started = children.clone();
    let mut options = options(Rc::new(move |_, _, _| {
        let fake = FakeChild::new(0);
        let input = fake.input();
        started.borrow_mut().push((fake.clone(), input));
        Ok(fake.child)
    }));
    change(&mut options);
    let ended = children.clone();
    kill::on_kill(move |_| {
        ended.borrow().iter().for_each(|(fake, _)| fake.exit(Some(0), None));
        Promise::resolved(())
    });
    Engine { adapter: ClaudeStreamAdapter::new("claude", options), children }
}

impl Engine {
    fn send(&self, session_id: &str, input: UserMessageInput) -> Promise<AdapterResponse> {
        let (adapter, session_id) = (self.adapter.clone(), session_id.to_owned());
        Promise::start(async move { adapter.send_user_message(&session_id, input).await })
    }

    /// The user messages the first process has received.
    fn received(&self) -> usize {
        self.children.borrow().first().map_or(0, |(_, input)| input.borrow().lines().filter(|line| line.contains(r#""type":"user""#)).count())
    }

    async fn wait_for_messages(&self, count: usize) {
        for _ in 0..2_000 {
            if self.received() >= count {
                return;
            }
            settle().await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("the message did not arrive");
    }

    fn print(&self, bytes: &[u8]) {
        let child = self.children.borrow()[0].0.clone();
        child.stdout().write(bytes.to_vec());
    }

    fn emit(&self, frame: &Value) {
        self.print(format!("{frame}\n").as_bytes());
    }
}

fn text(text: &str) -> UserMessageInput {
    UserMessageInput { text: text.to_owned(), ..Default::default() }
}

fn deferred_receipt() -> JsError {
    JsError::class(&["ReceiptDeferredError"], "receipt_deferred")
}

/// Sends to a program that is not there. `answer` is what the startup report returns.
fn send_to_missing_program(answer: impl Fn() -> Res + 'static) -> (JsError, Vec<Option<String>>, bool) {
    let result = Rc::new(RefCell::new(None));
    let out = result.clone();
    run(async move {
        let missing = std::env::temp_dir().join("tarobot-no-such-folder").join("claude");
        let adapter = ClaudeStreamAdapter::new(missing.to_str().unwrap(), options(spawn_engine_fn()));
        let (reports, committed): (Rc<RefCell<Vec<Option<String>>>>, Rc<Cell<bool>>) = Default::default();
        let (seen, flag) = (reports.clone(), committed.clone());
        let input = UserMessageInput {
            on_pre_input_startup_failure: Some(Rc::new(move |error| {
                seen.borrow_mut().push(error.code().map(str::to_owned));
                answer()
            })),
            on_engine_input_committed: Some(Rc::new(move || flag.set(true))),
            ..text("hello")
        };
        let error = adapter.send_user_message(SESSION, input).await.unwrap_err();
        assert!(!adapter.has_pending_native_work());
        *out.borrow_mut() = Some((error, reports.take(), committed.get()));
        adapter.destroy().await.unwrap();
    });
    result.take().unwrap()
}

#[test]
fn a_program_that_is_not_there_is_reported_once_and_the_caller_gets_its_error() {
    let (error, reports, committed) = send_to_missing_program(|| Ok(()));
    assert_eq!(error.code(), Some("ENOENT"));
    assert!(error.message().ends_with("ENOENT"), "{error:?}");
    assert_eq!(reports, [Some("ENOENT".to_owned())]);
    assert!(!committed);
}

#[test]
fn what_the_startup_report_throws_replaces_the_error() {
    let (error, reports, committed) = send_to_missing_program(|| Err(deferred_receipt()));
    assert!(error.is("ReceiptDeferredError"), "{error:?}");
    assert_eq!(reports.len(), 1);
    assert!(!committed);
}

/// A check before the spawn or the write that defers the receipt is not a
/// failed start: it reaches the caller as it is and nothing is reported.
#[test]
fn a_deferred_receipt_reaches_the_caller_without_a_startup_report() {
    run(async {
        let engine = engine(|_| ());
        let reports: Rc<Cell<usize>> = Rc::default();
        let refusing = |before_spawn: bool| {
            let reports = reports.clone();
            let check: Rc<dyn Fn() -> Res> = Rc::new(|| Err(deferred_receipt()));
            UserMessageInput {
                assert_before_child_spawn: before_spawn.then(|| check.clone()),
                assert_before_input_commit: (!before_spawn).then_some(check),
                on_pre_input_startup_failure: Some(Rc::new(move |_| {
                    reports.set(reports.get() + 1);
                    Ok(())
                })),
                ..text("refused")
            }
        };
        let error = engine.send(SESSION, refusing(true)).await.unwrap_err();
        assert!(error.is("ReceiptDeferredError"), "{error:?}");
        assert!(engine.children.borrow().is_empty());

        let first = engine.send(SESSION, text("first"));
        engine.wait_for_messages(1).await;
        engine.emit(&json!({ "type": "result", "subtype": "success", "is_error": false, "result": "ONE", "session_id": "native-1" }));
        assert_eq!(first.await.unwrap().text, "ONE");

        let error = engine.send("native-1", refusing(false)).await.unwrap_err();
        assert!(error.is("ReceiptDeferredError"), "{error:?}");
        settle().await;
        assert_eq!((engine.received(), engine.children.borrow().len(), reports.get()), (1, 1, 0));
        engine.adapter.destroy().await.unwrap();
    });
}

#[test]
fn receives_a_fragmented_structured_result_above_the_diagnostic_limit() {
    run(async {
        let engine = engine(|_| ());
        let turn = engine.send(SESSION, text("Run"));
        engine.wait_for_messages(1).await;
        let result = "🙂".repeat(620_000);
        let frame = format!("{}\r\n", json!({ "type": "result", "result": result, "session_id": "long-frame" })).into_bytes();
        let (line, end) = frame.split_at(frame.len() - 1);
        line.chunks(4093).for_each(|chunk| engine.print(chunk));
        engine.print(end);
        let response = turn.await.unwrap();
        assert!(response.text == result);
        assert_eq!(response.session_id.as_deref(), Some("long-frame"));
        engine.adapter.destroy().await.unwrap();
    });
}

/// `publishes no cost when the baseline cannot be saved, then charges that interval once`
#[test]
fn publishes_no_cost_until_the_baseline_can_be_saved() {
    let root = std::env::temp_dir().join(format!("tarobot-claude-usage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let folder = root.join("state");
    // A file where the folder belongs: nothing can be saved below it.
    std::fs::write(&folder, "").unwrap();
    let path = folder.join("claude-session-usage.json").to_str().unwrap().to_owned();
    run_in_real_time(async move {
        let engine = engine(|options| options.usage_state_path = Some(path));
        let result = |cost: f64| {
            json!({
                "type": "result", "subtype": "success", "is_error": false, "result": "ok", "session_id": "native-1",
                "total_cost_usd": cost, "usage": { "input_tokens": 1000, "output_tokens": 100 },
            })
        };
        let first = engine.send(SESSION, text("start"));
        engine.wait_for_messages(1).await;
        engine.emit(&json!({ "type": "system", "subtype": "init" }));
        engine.emit(&result(0.004));
        let usage = first.await.unwrap().usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens, usage.cost_usd), (1000, 100, None));

        std::fs::remove_file(&folder).unwrap();
        let second = engine.send("native-1", text("next"));
        engine.wait_for_messages(2).await;
        engine.emit(&result(0.006));
        assert_eq!(second.await.unwrap().usage.unwrap().cost_usd, Some(0.006));
        engine.adapter.destroy().await.unwrap();
    });
    std::fs::remove_dir_all(&root).unwrap();
}

/// The cost of a delta must not grow with the turn. After eight megabytes of
/// answer, work on all of it for every delta would take minutes here.
#[test]
fn a_delta_late_in_a_long_turn_costs_what_an_early_one_costs() {
    run(async {
        let engine = engine(|_| ());
        let count: Rc<Cell<usize>> = Rc::default();
        let seen = count.clone();
        let input = UserMessageInput {
            on_engine_event: Some(Rc::new(move |_| {
                seen.set(seen.get() + 1);
                Promise::resolved(())
            })),
            ..text("write")
        };
        let turn = engine.send(SESSION, input);
        engine.wait_for_messages(1).await;
        let event = |event: Value| engine.emit(&json!({ "type": "stream_event", "session_id": "native-1", "event": event }));
        let delta = |text: &str| event(json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": text } }));
        event(json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }));
        for _ in 0..16 {
            delta(&"some words of <b>the answer\n".repeat(20_000));
            settle().await;
        }
        let started = Instant::now();
        for _ in 0..3_000 {
            delta("some words of the answer, and ");
            tb_js::next_turn().await;
        }
        settle().await;
        assert!(count.get() >= 3_016, "{}", count.get());
        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
        engine.emit(&json!({ "type": "result", "subtype": "success", "is_error": false, "result": "done", "session_id": "native-1" }));
        assert_eq!(turn.await.unwrap().text, "done");
        engine.adapter.destroy().await.unwrap();
    });
}

/// Two questions at once in one side session start a process each. The
/// adapter must know both until it is destroyed.
#[test]
fn destroying_the_adapter_ends_every_process_of_a_side_session() {
    let config = std::env::temp_dir().join(format!("tarobot-claude-sides-{}", tb_js::hash::uuid())).to_str().unwrap().to_owned();
    run(async move {
        let engine = engine(|options| {
            options.child_env = Some([("CLAUDE_CONFIG_DIR", config.as_str())].into_iter().collect());
            // Looking for this file lets the second question begin before the first has its process.
            options.instructions_path = Some(format!("{config}/none.md"));
        });
        let input = OpenSideInput { source_session_id: "11111111-2222-4333-8444-555555555555".to_owned(), ..Default::default() };
        let side = engine.adapter.open_side_session(input).await.unwrap();
        let ask = |question: &str| {
            let (side, text) = (side.clone(), question.to_owned());
            let message = SideMessage {
                text,
                attachments: Vec::new(),
                app_platform_tools: None,
                turn_instructions: None,
                on_engine_event: Rc::new(|_| Promise::resolved(())),
                abort_signal: AbortController::new().signal(),
            };
            Promise::start(async move { side.send(message).await })
        };
        let answers = [ask("one"), ask("two")];
        for _ in 0..2_000 {
            settle().await;
            if engine.children.borrow().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(engine.children.borrow().len(), 2);
        engine.adapter.destroy().await.unwrap();
        for answer in answers {
            assert_eq!(answer.await.unwrap_err().message(), "expired");
        }
    });
}

fn speed_change(engine: &Engine, session: &str, tier: SpeedTier) -> Promise<ObservedSpeed> {
    let (adapter, session) = (engine.adapter.clone(), session.to_owned());
    Promise::start(async move {
        Ok(adapter.set_speed_state(Some(&session), SetSpeed { conversation_key: None, tier, cancel: None, expected_model: None }).await?.unwrap())
    })
}

fn writes(engine: &Engine, child_index: usize) -> Vec<Value> {
    engine
        .children
        .borrow()
        .get(child_index)
        .map(|(_, input)| input.borrow().lines().map(|line| serde_json::from_str(line).unwrap()).collect())
        .unwrap_or_default()
}

async fn wait_for_control(engine: &Engine, child_index: usize, subtype: &str) -> Value {
    for _ in 0..200 {
        if let Some(frame) = writes(engine, child_index).into_iter().find(|frame| frame["request"]["subtype"] == subtype) {
            return frame;
        }
        settle().await;
    }
    panic!("child {child_index} did not receive {subtype}");
}

fn emit_on(engine: &Engine, child_index: usize, frame: Value) {
    let child = engine.children.borrow()[child_index].0.clone();
    child.stdout().write(format!("{frame}\n").into_bytes());
}

fn reply(engine: &Engine, child_index: usize, command: &Value, response: Value) {
    emit_on(
        engine,
        child_index,
        json!({ "type": "control_response", "response": {
            "request_id": command["request_id"], "subtype": "success", "response": response,
        } }),
    );
}

fn fast_flag(enabled: bool) -> Value {
    json!({ "effective": { "fastMode": enabled }, "sources": [{ "source": "flagSettings", "settings": { "fastMode": enabled } }] })
}

fn fast_init(engine: &Engine, child: usize, session: &str, state: &str) {
    emit_on(engine, child, json!({ "type": "system", "subtype": "init", "session_id": session, "model": "claude-opus-5-6", "fast_mode_state": state }));
}

fn fast_result(engine: &Engine, child: usize, session: &str, state: &str) {
    emit_on(engine, child, json!({ "type": "result", "subtype": "success", "session_id": session, "result": "DONE", "fast_mode_state": state }));
}

#[test]
fn live_speed_disables_fast_in_every_running_claude_session_and_reuses_each_process() {
    let folder = std::env::temp_dir().join(format!("tarobot-claude-speed-{}", tb_js::hash::uuid()));
    std::fs::create_dir(&folder).unwrap();
    let config = folder.join("config.json");
    std::fs::write(&config, r#"{"engine":"claude","claudeFastMode":true}"#).unwrap();
    run_in_real_time(async {
        let engine = engine(|options| options.config_path = Some(config.to_str().unwrap().to_owned()));
        assert!(engine.adapter.supports(Method::SetSpeedState));
        let first = engine.send(SESSION, text("first"));
        engine.wait_for_messages(1).await;
        fast_init(&engine, 0, "native-one", "on");
        let second = engine.send("tarobot-902", text("second"));
        for _ in 0..200 {
            if writes(&engine, 1).iter().any(|frame| frame["type"] == "user") {
                break;
            }
            settle().await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(writes(&engine, 1)[0]["type"], "user");
        fast_init(&engine, 1, "native-two", "on");
        settle().await;

        std::fs::write(&config, r#"{"engine":"claude","claudeFastMode":false}"#).unwrap();
        let change = speed_change(&engine, "native-one", SpeedTier::Default);
        for child in 0..2 {
            let apply = wait_for_control(&engine, child, "apply_flag_settings").await;
            assert_eq!(apply["request"]["settings"], json!({ "fastMode": false }));
            reply(&engine, child, &apply, json!({}));
            let readback = wait_for_control(&engine, child, "get_settings").await;
            reply(&engine, child, &readback, fast_flag(false));
        }

        let state = change.await.unwrap();
        assert_eq!(state.busy, Some(true));
        assert_eq!(state.configured, Some(SpeedTier::Default));
        assert_eq!(state.fast_mode_state_on, Some(false));
        assert_eq!(state.reason_code, None);
        let second_state = engine.adapter.get_speed_state(Some("native-two"), None).await.unwrap().unwrap();
        assert_eq!(second_state, state);

        fast_result(&engine, 0, "native-one", "on");
        fast_result(&engine, 1, "native-two", "on");
        assert_eq!(first.await.unwrap().text, "DONE");
        assert_eq!(second.await.unwrap().text, "DONE");
        let state = engine.adapter.get_speed_state(Some("native-one"), None).await.unwrap().unwrap();
        assert_eq!(state.fast_mode_state_on, Some(false));
        let next = engine.send("native-one", text("next"));
        engine.wait_for_messages(2).await;
        assert_eq!(engine.children.borrow().len(), 2);
        for child in 0..2 {
            let controls: Vec<_> = writes(&engine, child)
                .into_iter()
                .filter(|frame| frame["type"] == "control_request")
                .map(|frame| frame["request"]["subtype"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(controls, ["apply_flag_settings", "get_settings"]);
        }
        fast_result(&engine, 0, "native-one", "off");
        assert_eq!(next.await.unwrap().text, "DONE");
        engine.adapter.destroy().await.unwrap();
    });
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn live_speed_marks_claudes_current_state_unverified_without_matching_readback() {
    run(async {
        let engine = engine(|_| ());
        let turn = engine.send(SESSION, text("first"));
        engine.wait_for_messages(1).await;
        fast_init(&engine, 0, "native-one", "on");
        settle().await;

        let change = speed_change(&engine, "native-one", SpeedTier::Default);
        let apply = wait_for_control(&engine, 0, "apply_flag_settings").await;
        reply(&engine, 0, &apply, json!({}));
        let readback = wait_for_control(&engine, 0, "get_settings").await;
        reply(&engine, 0, &readback, json!({ "effective": { "fastMode": false } }));
        let state = change.await.unwrap();
        assert_eq!(state.fast_mode_state_on, None);
        assert_eq!(state.effective_status, Some("unverified"));
        assert_eq!(state.reason_code.as_deref(), Some("worker_deferred"));
        assert_eq!(state.busy, Some(true));

        fast_result(&engine, 0, "native-one", "on");
        assert_eq!(turn.await.unwrap().text, "DONE");
        engine.adapter.destroy().await.unwrap();
    });
}

#[test]
fn live_speed_keeps_claudes_earlier_state_when_an_old_cli_rejects_the_control() {
    run(async {
        let engine = engine(|_| ());
        let turn = engine.send(SESSION, text("first"));
        engine.wait_for_messages(1).await;
        fast_init(&engine, 0, "native-one", "on");
        settle().await;

        let change = speed_change(&engine, "native-one", SpeedTier::Default);
        let apply = wait_for_control(&engine, 0, "apply_flag_settings").await;
        emit_on(
            &engine,
            0,
            json!({ "type": "control_response", "response": {
                "request_id": apply["request_id"], "subtype": "error",
                "error": "Unsupported control request subtype: apply_flag_settings",
            } }),
        );
        let state = change.await.unwrap();
        assert_eq!(state.fast_mode_state_on, Some(true));
        assert_eq!(state.reason_code.as_deref(), Some("worker_deferred"));
        assert_eq!(state.busy, Some(true));
        assert_eq!(writes(&engine, 0).iter().filter(|frame| frame["type"] == "control_request").count(), 1);

        fast_result(&engine, 0, "native-one", "on");
        assert_eq!(turn.await.unwrap().text, "DONE");
        engine.adapter.destroy().await.unwrap();
    });
}

#[test]
fn live_speed_waits_a_bounded_time_for_claudes_lost_acknowledgement() {
    run(async {
        let engine = engine(|_| ());
        let turn = engine.send(SESSION, text("first"));
        engine.wait_for_messages(1).await;
        fast_init(&engine, 0, "native-one", "on");
        settle().await;

        let change = speed_change(&engine, "native-one", SpeedTier::Default);
        let apply = wait_for_control(&engine, 0, "apply_flag_settings").await;
        let state = change.await.unwrap();
        assert_eq!(state.fast_mode_state_on, None);
        assert_eq!(state.effective_status, Some("unverified"));
        assert_eq!(state.reason_code.as_deref(), Some("worker_deferred"));
        reply(&engine, 0, &apply, json!({}));
        settle().await;
        assert_eq!(writes(&engine, 0).iter().filter(|frame| frame["type"] == "control_request").count(), 1);

        fast_result(&engine, 0, "native-one", "on");
        assert_eq!(turn.await.unwrap().text, "DONE");
        engine.adapter.destroy().await.unwrap();
    });
}

#[test]
fn live_speed_does_not_treat_claudes_fast_opt_in_as_an_active_tier() {
    run(async {
        let engine = engine(|_| ());
        let turn = engine.send(SESSION, text("first"));
        engine.wait_for_messages(1).await;
        fast_init(&engine, 0, "native-one", "off");
        settle().await;

        let change = speed_change(&engine, "native-one", SpeedTier::Fast);
        let apply = wait_for_control(&engine, 0, "apply_flag_settings").await;
        assert_eq!(apply["request"]["settings"], json!({ "fastMode": true }));
        reply(&engine, 0, &apply, json!({}));
        let readback = wait_for_control(&engine, 0, "get_settings").await;
        reply(&engine, 0, &readback, fast_flag(true));
        let state = change.await.unwrap();
        assert_eq!(state.configured, Some(SpeedTier::Fast));
        assert_eq!(state.effective_status, Some("unverified"));
        assert_eq!(state.fast_mode_state_on, None);

        fast_result(&engine, 0, "native-one", "on");
        assert_eq!(turn.await.unwrap().text, "DONE");
        let state = engine.adapter.get_speed_state(Some("native-one"), None).await.unwrap().unwrap();
        assert_eq!(state.fast_mode_state_on, None);
        fast_init(&engine, 0, "native-one", "on");
        settle().await;
        let state = engine.adapter.get_speed_state(Some("native-one"), None).await.unwrap().unwrap();
        assert_eq!(state.fast_mode_state_on, Some(true));
        engine.adapter.destroy().await.unwrap();
    });
}
