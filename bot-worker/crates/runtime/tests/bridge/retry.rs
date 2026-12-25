//! `tests/bridge-retry.test.ts`: how a turn goes on after a passing failure of
//! the model provider.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_core_api::{ConversationScope, ReplyContext, TurnInput};
use tb_engine_api::*;
use tb_engine_kit::turn_retry::{EngineRetryReason, EngineRetryReceipt, ReconcileTools, RetryMode, engine_retryable_error};
use tb_js::{AbortController, Deferred, JsError, Promise, Res, Value, json};
use tb_media::turn_pool::{FileTurnPool, FileTurnPoolOptions};
use tb_runtime::BridgeOptions;
use tb_runtime::engine_recovery::*;

use crate::support::*;

struct Fixture {
    native: String,
    provisional: String,
    scope: ConversationScope,
    sessions: Rc<ScriptedSessions>,
    adapter: Rc<Adapter>,
    events: Rc<RefCell<Vec<EngineStreamEvent>>>,
    observe: EventSink,
    options: BridgeOptions,
    accounted: Rc<Cell<usize>>,
}

fn fixture() -> Fixture {
    let provisional = unique("provisional");
    let (events, observe) = recorder();
    let accounted = Rc::new(Cell::new(0));
    let count = accounted.clone();
    Fixture {
        native: unique("native"),
        scope: ConversationScope::new(84, unique("chat")),
        sessions: ScriptedSessions::of(&provisional),
        adapter: Rc::default(),
        provisional,
        events,
        observe,
        options: BridgeOptions {
            record_failed_attempt: Some(Rc::new(move |_| {
                count.set(count.get() + 1);
                ok(())
            })),
            ..BridgeOptions::default()
        },
        accounted,
    }
}

impl Fixture {
    fn receipt(&self, mode: RetryMode) -> EngineRetryReceipt {
        EngineRetryReceipt {
            session_id: self.native.clone(),
            mode,
            reason: EngineRetryReason::Capacity,
            unfinished_work: false,
            reconcile_tools: None,
            release_tools: None,
            retry_after_ms: None,
            usage: Some(AdapterUsage { input_tokens: 10, output_tokens: 2, cost_usd: Some(0.1), ..AdapterUsage::default() }),
        }
    }
    /// The first attempt reports these events and then fails with the receipt.
    fn fails_after(&self, events: &[Value], receipt: EngineRetryReceipt) -> JsError {
        let failure = overloaded(receipt);
        let (thrown, events) = (failure.clone(), events.to_vec());
        self.adapter.send.once(move |(_, input)| {
            let (thrown, events) = (thrown.clone(), events.clone());
            reply(async move {
                for value in events {
                    emit(&input, event(value)).await?;
                }
                Err(thrown)
            })
        });
        failure
    }
    fn fails(&self, mode: RetryMode) {
        self.fails_after(&[], self.receipt(mode));
    }
    fn answers(&self) {
        self.adapter.send.once(|_| ok(answer("done")));
    }
    fn input(&self) -> TurnInput {
        TurnInput {
            files: vec!["/input.pdf".to_owned()],
            locale: Some(Locale::Zh),
            on_engine_event: Some(self.observe.clone()),
            ..message_in(&self.scope, "Finish the project and deliver the file once")
        }
    }
    fn start(&self, input: TurnInput) -> Promise<AdapterResponse> {
        start(&bridge_with(self.sessions.clone(), &self.adapter, self.options.clone()), input)
    }
    async fn run(&self) -> Res<AdapterResponse> {
        self.start(self.input()).await
    }
    fn retries(&self) -> Vec<String> {
        let status = |event: &EngineStreamEvent| if let EngineStreamEvent::EngineRetry { status, .. } = event { Some(status.clone()) } else { None };
        self.events.borrow().iter().filter_map(status).collect()
    }
    fn texts(&self) -> Vec<String> {
        let text = |event: &EngineStreamEvent| if let EngineStreamEvent::AssistantText(text) = event { Some(text.text.clone()) } else { None };
        self.events.borrow().iter().filter_map(text).collect()
    }
    async fn waiting(&self) {
        until(|| !self.retries().is_empty()).await;
    }
    /// The turn ended with this error, and nothing follows later.
    async fn stays_unconfirmed(&self, result: Res<AdapterResponse>, reason: &str, failure: &JsError) {
        let error = result.unwrap_err();
        assert_eq!(
            (error.name(), error.get_str("reason").as_deref(), error.get_str("retryReason").as_deref()),
            (ENGINE_RECOVERY_UNCONFIRMED, Some(reason), Some("capacity"))
        );
        assert!(error.cause().unwrap().same(failure));
        sleep(600_000).await;
        assert_eq!((self.adapter.send.count(), self.accounted.get(), self.sessions.bind.count()), (1, 1, 1));
        assert!(self.retries().is_empty());
    }
}

fn overloaded(receipt: EngineRetryReceipt) -> JsError {
    engine_retryable_error("Selected model is at capacity", receipt, None)
}
fn counter() -> (Rc<Cell<usize>>, Rc<dyn Fn()>) {
    let count = Rc::new(Cell::new(0));
    let counted = count.clone();
    (count, Rc::new(move || counted.set(counted.get() + 1)))
}

#[test]
fn keeps_simultaneous_fragments_and_whitespace_in_order() {
    paused(async {
        for chunks in [
            &["Op", "us", " ", "认可这个方案。"][..],
            &["回归", "也通过了", " ", "25", " ", "项。"],
            &["```ts\n", "const", " ", "name", " ", "=", " ", "'Opus';", "\n", "\t", "run(name);", "\n", "```"],
        ] {
            let f = fixture();
            f.adapter.send.once(move |(_, input)| {
                reply(async move {
                    // Native adapters publish a burst without awaiting each observer.
                    let burst: Vec<_> = chunks.iter().map(|text| emit(&input, text_event(text))).collect();
                    for sent in burst {
                        sent.await?;
                    }
                    Ok(answer("done"))
                })
            });
            f.run().await.unwrap();
            assert_eq!(f.texts(), chunks);
        }
    });
}

#[test]
fn resumed_output_does_not_wait_for_the_report_of_the_recovery() {
    paused(async {
        let (f, release, published) = (fixture(), Deferred::new(), Rc::new(Cell::new(false)));
        let chunks = ["Op", "us", " ", "认可。"];
        f.fails(RetryMode::Continue);
        let done = published.clone();
        f.adapter.send.once(move |(_, input)| {
            let burst: Vec<_> = chunks.iter().map(|text| emit(&input, text_event(text))).collect();
            done.set(true);
            reply(async move {
                for sent in burst {
                    sent.await?;
                }
                Ok(answer("done"))
            })
        });
        let (observe, held) = (f.observe.clone(), release.promise());
        let slow: EventSink = Rc::new(move |event| {
            let resumed = matches!(&event, EngineStreamEvent::EngineRetry { status, .. } if status == "resumed");
            drop(observe(event));
            if resumed { held.clone() } else { Promise::resolved(()) }
        });
        let result = f.start(TurnInput { on_engine_event: Some(slow), ..f.input() });
        until(|| published.get()).await;
        assert_eq!(f.texts(), chunks);
        assert_eq!(f.retries(), ["waiting", "retrying", "resumed"]);
        assert!(!result.is_settled());
        release.resolve(());
        result.await.unwrap();
    });
}

#[test]
fn tool_progress_and_results_follow_the_output_before_them() {
    paused(async {
        let f = fixture();
        let events: Vec<_> = [
            json!({ "type": "assistant_text", "text": "Checking…", "delta": true }),
            json!({ "type": "tool_use", "toolUseId": "cmd-1", "toolName": "Bash" }),
            json!({ "type": "tool_progress", "toolUseId": "cmd-1", "text": "running" }),
            json!({ "type": "tool_result", "toolUseId": "cmd-1", "toolName": "Bash", "output": "done" }),
            json!({ "type": "assistant_text", "text": "Finished.", "delta": true }),
            json!({ "type": "result", "text": "Finished." }),
        ]
        .map(event)
        .to_vec();
        let burst = events.clone();
        f.adapter.send.once(move |(_, input)| {
            let sent: Vec<_> = burst.iter().map(|event| emit(&input, event.clone())).collect();
            reply(async move {
                for sent in sent {
                    sent.await?;
                }
                Ok(answer("Finished."))
            })
        });
        f.run().await.unwrap();
        assert_eq!(*f.events.borrow(), events);
    });
}

#[test]
fn an_open_question_does_not_hold_later_output() {
    paused(async {
        let (f, release) = (fixture(), Deferred::new());
        let (observe, held) = (f.observe.clone(), release.promise());
        let asking: EventSink = Rc::new(move |event| {
            let question = matches!(event, EngineStreamEvent::UserInputRequest { .. });
            drop(observe(event));
            if question { held.clone() } else { Promise::resolved(()) }
        });
        let events = f.events.clone();
        f.adapter.send.once(move |(_, input)| {
            let (release, events) = (release.clone(), events.clone());
            reply(async move {
                let question = emit(&input, event(json!({ "type": "user_input_request", "toolName": "request_user_input_async", "toolInput": {} })));
                for text in ["Still", " ", "working"] {
                    emit(&input, text_event(text)).await?;
                }
                assert!(!question.is_settled() && events.borrow().len() == 4);
                release.resolve(());
                question.await?;
                Ok(answer("Still working"))
            })
        });
        f.start(TurnInput { on_engine_event: Some(asking), ..f.input() }).await.unwrap();
    });
}

#[test]
fn stores_the_confirmed_session_and_continues_without_repeating_the_task() {
    paused(async {
        let (mut f, budgets) = (fixture(), Rc::<RefCell<Vec<_>>>::default());
        let seen = budgets.clone();
        f.options.before_retry = Some(Rc::new(move |locale| {
            seen.borrow_mut().push(locale);
            ok(())
        }));
        f.fails(RetryMode::Continue);
        let native = f.native.clone();
        f.adapter.send.once(move |(session_id, input)| {
            assert_eq!((&session_id, input.text.as_str(), input.files.len()), (&native, ENGINE_RECOVERY_CONTINUATION, 0));
            reply(async move {
                emit(&input, text_event("Continuing remaining work")).await?;
                Ok(AdapterResponse {
                    usage: Some(AdapterUsage { input_tokens: 20, output_tokens: 3, ..AdapterUsage::default() }),
                    ..answer_from("done", &session_id)
                })
            })
        });
        let result = f.start(f.input());
        f.waiting().await;
        assert_eq!(f.sessions.bind.calls(), [(f.scope.clone(), f.native.clone())]);
        assert_eq!(f.accounted.get(), 1);
        assert_eq!(result.await.unwrap().usage.unwrap().input_tokens, 20);
        // The caller records the usage of the success.
        assert_eq!((f.accounted.get(), budgets.borrow().clone()), (1, vec![Locale::Zh]));
        assert_eq!(f.retries(), ["waiting", "retrying", "resumed"]);
        assert_eq!(f.sessions.bind.count(), 1);
    });
}

#[test]
fn repeats_input_that_was_not_admitted_but_never_after_a_continuation() {
    paused(async {
        let f = fixture();
        for mode in [RetryMode::Input, RetryMode::Continue, RetryMode::Input] {
            f.fails(mode);
        }
        f.answers();
        let host = Rc::new(|| Ok(()));
        let input = TurnInput {
            text: "!make deploy".to_owned(),
            authored_text: Some("!make deploy".to_owned()),
            assert_before_child_spawn: Some(host.clone()),
            assert_before_input_commit: Some(host),
            on_pre_input_startup_failure: Some(Rc::new(|_| Err(JsError::class(&["ReceiptDeferredError"], "deferred")))),
            native_review_admission: true,
            ..f.input()
        };
        f.start(input).await.unwrap();
        let sent: Vec<_> = f.adapter.send.calls().into_iter().map(|(_, input)| input).collect();
        let typed = Some("!make deploy".to_owned());
        assert_eq!(f.adapter.texts(), ["!make deploy", "!make deploy", ENGINE_RECOVERY_CONTINUATION, ENGINE_RECOVERY_CONTINUATION]);
        assert_eq!(sent.iter().map(|input| input.files.len()).collect::<Vec<_>>(), [1, 1, 0, 0]);
        assert_eq!(sent.iter().map(|input| input.engine_recovery_continuation).collect::<Vec<_>>(), [false, false, true, true]);
        // A continuation is a prompt of the Host: an engine that reads commands
        // from the typed text must not run the command a second time.
        assert_eq!(sent.iter().map(|input| input.authored_text.clone()).collect::<Vec<_>>(), [typed.clone(), typed, None, None]);
        // Only the first attempt may still give the message back to the queue.
        let host_checks =
            |input: &UserMessageInput| [input.assert_before_child_spawn.is_some(), input.assert_before_input_commit.is_some(), input.native_review_admission];
        assert_eq!(sent.iter().map(host_checks).collect::<Vec<_>>(), [[true; 3], [false; 3], [false; 3], [false; 3]]);
        assert_eq!(sent[0].on_pre_input_startup_failure.as_ref().unwrap()(&JsError::new("spawn failed")).unwrap_err().name(), "ReceiptDeferredError");
        assert!(sent[1].on_pre_input_startup_failure.is_none());
    });
}

#[test]
fn does_not_invent_typed_text() {
    paused(async {
        let f = fixture();
        f.answers();
        let reply_context = Some(ReplyContext { message_id: "m1".to_owned(), text: "quoted".to_owned() });
        f.start(TurnInput { text: "!make deploy".to_owned(), files: vec![], reply_context, ..f.input() }).await.unwrap();
        let sent = f.adapter.sent(0);
        assert_eq!((sent.authored_text, sent.text.as_str()), (None, "!make deploy\n\n[Quoted message #m1]\nquoted"));
    });
}

#[test]
fn a_stop_during_the_wait_keeps_the_native_context() {
    paused(async {
        let (f, stop) = (fixture(), AbortController::new());
        f.fails(RetryMode::Continue);
        let result = f.start(TurnInput { abort_signal: Some(stop.signal()), ..f.input() });
        f.waiting().await;
        stop.abort();
        assert_eq!(result.await.unwrap_err().name(), "AbortError");
        sleep(600_000).await;
        assert_eq!((f.adapter.send.count(), f.sessions.bound()), (1, vec![f.native.clone()]));
        assert_eq!(f.retries(), ["waiting", "cancelled"]);
    });
}

#[test]
fn checks_the_budget_again_after_the_wait() {
    paused(async {
        let (mut f, exhausted) = (fixture(), recovery_budget("预算已用尽"));
        let refused = exhausted.clone();
        f.options.before_retry = Some(Rc::new(move |_| fail(refused.clone())));
        f.fails(RetryMode::Continue);
        assert!(f.run().await.unwrap_err().same(&exhausted));
        assert_eq!((f.adapter.send.count(), f.retries()), (1, vec!["waiting".to_owned(), "retrying".to_owned(), "failed".to_owned()]));
    });
}

#[test]
fn an_overriding_session_recovers_in_its_own_native_session() {
    paused(async {
        let (f, one_off) = (fixture(), unique("override"));
        f.fails(RetryMode::Continue);
        let native = f.native.clone();
        f.adapter.send.once(move |_| ok(answer_from("done", &native)));
        f.start(TurnInput { session_id_override: Some(one_off.clone()), ..f.input() }).await.unwrap();
        assert_eq!(f.adapter.sessions(), [one_off, f.native.clone()]);
        assert!(f.sessions.bound().is_empty());
    });
}

#[test]
fn a_waiting_turn_gives_its_worker_back() {
    paused(async {
        let root = temp("retry-pool");
        let pool = FileTurnPool::new(FileTurnPoolOptions {
            max_active: 1.0,
            pool_path: Some(root.join("pool.json")),
            poll_interval_ms: Some(5),
            ..FileTurnPoolOptions::default()
        });
        let (mut f, mut other) = (fixture(), fixture());
        f.options.turn_pool = Some(pool.clone());
        other.options.turn_pool = Some(pool);
        f.fails(RetryMode::Continue);
        f.answers();
        other.answers();
        let result = f.start(f.input());
        f.waiting().await;
        other.run().await.unwrap();
        assert_eq!((f.adapter.send.count(), result.is_settled()), (1, false));
        result.await.unwrap();
    });
}

#[test]
fn refuses_a_receipt_that_contradicts_what_was_seen() {
    paused(async {
        for conflict in ["wrong-session", "input-after-tool", "input-after-thinking"] {
            let f = fixture();
            let mut events = vec![json!({ "type": "session", "sessionId": f.native })];
            let receipt = match conflict {
                "wrong-session" => EngineRetryReceipt { session_id: unique("unrelated"), ..f.receipt(RetryMode::Continue) },
                "input-after-tool" => {
                    events.push(json!({ "type": "tool_use", "toolName": "Edit" }));
                    f.receipt(RetryMode::Input)
                }
                _ => {
                    events.push(json!({ "type": "thinking", "text": "Planning the requested changes" }));
                    f.receipt(RetryMode::Input)
                }
            };
            let failure = f.fails_after(&events, receipt);
            f.stays_unconfirmed(f.run().await, "receipt", &failure).await;
        }
    });
}

#[test]
fn the_runtime_limit_of_the_engine_covers_the_recovery_unless_disabled() {
    paused(async {
        for disabled in [false, true] {
            let f = fixture();
            f.adapter.runtime_limit.set(Some(1_500));
            f.fails(RetryMode::Continue);
            f.answers();
            let result = f.start(TurnInput { disable_runtime_timeout: disabled, ..f.input() }).await;
            match result {
                Ok(answer) => assert!(disabled && answer.text == "done"),
                Err(error) => assert!(!disabled && error.name() == ENGINE_RECOVERY_TIMEOUT, "{error}"),
            }
            assert_eq!(f.adapter.send.count(), if disabled { 2 } else { 1 });
        }
    });
}

#[test]
fn does_not_continue_while_seen_work_has_no_receipt() {
    paused(async {
        for unfinished in [
            json!({ "type": "subagent_activity", "id": "activity", "kind": "started", "agentId": "child-1", "label": "reviewer" }),
            json!({ "type": "background_task_started", "taskId": "job-1" }),
            json!({ "type": "tool_use", "toolUseId": "cmd-1", "toolName": "Bash" }),
        ] {
            let f = fixture();
            let failure = f.fails_after(&[unfinished], f.receipt(RetryMode::Continue));
            f.stays_unconfirmed(f.run().await, "unfinished-work", &failure).await;
        }
        // Work that only the adapter knows of.
        let f = fixture();
        let failure = f.fails_after(&[], EngineRetryReceipt { unfinished_work: true, ..f.receipt(RetryMode::Continue) });
        f.stays_unconfirmed(f.run().await, "unfinished-work", &failure).await;
        assert_eq!(f.sessions.bind.calls(), [(f.scope.clone(), f.native.clone())]);
    });
}

fn bash(kind: &str) -> Value {
    json!({ "type": kind, "toolUseId": "cmd-1", "toolName": "Bash" })
}

#[test]
fn waits_for_exact_command_receipts_and_then_continues_once() {
    paused(async {
        let (f, release, asked) = (fixture(), Deferred::new(), Rc::<RefCell<Vec<_>>>::default());
        let (released, release_tools) = counter();
        let (receipt, native, held, seen) = (f.receipt(RetryMode::Continue), f.native.clone(), release.promise(), asked.clone());
        f.adapter.send.once(move |(_, input)| {
            let (receipt, native, held, seen, release_tools) = (receipt.clone(), native.clone(), held.clone(), seen.clone(), release_tools.clone());
            reply(async move {
                emit(&input, session_event(&native)).await?;
                emit(&input, event(bash("tool_use"))).await?;
                let reconcile_tools: ReconcileTools = Rc::new(move |ids, _, locale| {
                    seen.borrow_mut().push((ids, locale));
                    let (held, input) = (held.clone(), input.clone());
                    Promise::start(async move {
                        held.await?;
                        emit(&input, event(bash("tool_result"))).await
                    })
                });
                Err(overloaded(EngineRetryReceipt { reconcile_tools: Some(reconcile_tools), release_tools: Some(release_tools), ..receipt }))
            })
        });
        f.answers();
        let result = f.start(f.input());
        until(|| !asked.borrow().is_empty()).await;
        sleep(16 * 60_000).await;
        assert_eq!((f.adapter.send.count(), f.accounted.get(), released.get()), (1, 1, 0));
        release.resolve(());
        result.await.unwrap();
        assert_eq!(*asked.borrow(), [(vec!["cmd-1".to_owned()], Some(Locale::Zh))]);
        assert_eq!((f.adapter.send.count(), released.get()), (2, 1));
        let (session_id, continued) = f.adapter.send.last();
        assert_eq!(
            (session_id, continued.text.as_str(), continued.files.len(), continued.engine_recovery_continuation),
            (f.native.clone(), ENGINE_RECOVERY_CONTINUATION, 0, true)
        );
    });
}

#[test]
fn asks_for_no_receipts_when_other_work_is_open() {
    paused(async {
        for kind in ["child", "background", "native-child", "anonymous", "wrong-session"] {
            let f = fixture();
            let ((asked, ask), (released, release_tools)) = (counter(), counter());
            let session = if kind == "wrong-session" { unique("other") } else { f.native.clone() };
            let tool = if kind == "anonymous" { json!({ "type": "tool_use", "toolName": "Bash" }) } else { bash("tool_use") };
            let mut events = vec![json!({ "type": "session", "sessionId": session }), tool];
            match kind {
                "child" => events.push(json!({ "type": "subagent_activity", "id": "a", "agentId": "child", "label": "review", "kind": "started" })),
                "background" => events.push(json!({ "type": "background_task_started", "taskId": "job" })),
                _ => {}
            }
            let reconcile_tools: ReconcileTools = Rc::new(move |_, _, _| {
                ask();
                Promise::resolved(())
            });
            let receipt = EngineRetryReceipt {
                unfinished_work: kind == "native-child",
                reconcile_tools: Some(reconcile_tools),
                release_tools: Some(release_tools),
                ..f.receipt(RetryMode::Continue)
            };
            f.fails_after(&events, receipt);
            assert_eq!(f.run().await.unwrap_err().name(), ENGINE_RECOVERY_UNCONFIRMED, "{kind}");
            assert_eq!((asked.get(), released.get(), f.adapter.send.count()), (0, 1, 1), "{kind}");
        }
    });
}

#[test]
fn a_finished_reconciliation_proves_nothing_about_the_tool() {
    paused(async {
        let f = fixture();
        let receipt = EngineRetryReceipt { reconcile_tools: Some(Rc::new(|_, _, _| Promise::resolved(()))), ..f.receipt(RetryMode::Continue) };
        let failure = f.fails_after(&[bash("tool_use")], receipt);
        f.stays_unconfirmed(f.run().await, "unfinished-work", &failure).await;
    });
}

#[test]
fn a_stop_and_the_limit_end_the_reconciliation() {
    paused(async {
        for limited in [false, true] {
            let (f, stop) = (fixture(), AbortController::new());
            f.adapter.runtime_limit.set(limited.then_some(1_000));
            let ((asked, ask), (released, release_tools)) = (counter(), counter());
            let reconcile_tools: ReconcileTools = Rc::new(move |_, signal, _| {
                ask();
                let signal = signal.unwrap();
                Promise::start(async move { Err(signal.cancelled().await) })
            });
            let receipt = EngineRetryReceipt { reconcile_tools: Some(reconcile_tools), release_tools: Some(release_tools), ..f.receipt(RetryMode::Continue) };
            f.fails_after(&[bash("tool_use")], receipt);
            let result = f.start(TurnInput { abort_signal: Some(stop.signal()), ..f.input() });
            until(|| asked.get() == 1).await;
            if !limited {
                stop.abort();
            }
            assert_eq!(result.await.unwrap_err().name(), if limited { ENGINE_RECOVERY_TIMEOUT } else { "AbortError" });
            assert_eq!((f.adapter.send.count(), released.get()), (1, 1));
        }
    });
}

#[test]
fn continues_when_all_seen_work_has_ended() {
    paused(async {
        let f = fixture();
        let child = |id: &str, kind: &str| json!({ "type": "subagent_activity", "id": id, "kind": kind, "agentId": "child-1", "label": "reviewer" });
        let events = [
            child("activity-1", "started"),
            child("activity-2", "completed"),
            json!({ "type": "background_task_started", "taskId": "job-1" }),
            json!({ "type": "background_task_finished", "taskId": "job-1", "status": "completed" }),
            bash("tool_use"),
            bash("tool_use"),
            bash("tool_result"),
            json!({ "type": "tool_use", "toolUseId": "plan", "toolName": "update_plan" }),
        ];
        f.fails_after(&events, f.receipt(RetryMode::Continue));
        f.answers();
        assert_eq!(f.run().await.unwrap().text, "done");
        assert_eq!(f.adapter.send.count(), 2);
    });
}

#[test]
fn an_interrupted_agent_has_ended_only_when_the_engine_says_so() {
    paused(async {
        for terminal in [false, true] {
            let f = fixture();
            let mut interrupted = json!({ "type": "subagent_activity", "id": "a2", "kind": "interrupted", "agentId": "child-1", "label": "sleeper" });
            if terminal {
                interrupted["terminal"] = json!(true);
            }
            let events = [json!({ "type": "subagent_activity", "id": "a1", "kind": "started", "agentId": "child-1", "label": "sleeper" }), interrupted];
            let failure = f.fails_after(&events, f.receipt(RetryMode::Continue));
            f.answers();
            let result = f.run().await;
            if terminal {
                assert_eq!((result.unwrap().text.as_str(), f.adapter.send.count()), ("done", 2));
            } else {
                f.stays_unconfirmed(result, "unfinished-work", &failure).await;
            }
        }
    });
}

/// The provisional session of the first attempt is the one that is announced.
#[test]
fn every_attempt_is_sent_to_the_session_of_its_receipt() {
    paused(async {
        let f = fixture();
        f.fails(RetryMode::Input);
        f.answers();
        f.run().await.unwrap();
        assert_eq!(f.adapter.sessions(), [f.provisional.clone(), f.native.clone()]);
    });
}
