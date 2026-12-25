//! `tests/bridge-history-anchors.test.ts`, and the bridge part of
//! `bridge-history-read-concurrency.test.ts` and
//! `history-bridge-roundtrip.test.ts`.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::{ConversationScope, CoreBridge, HistoryApply, HistoryDestination, HistoryFinalize, TurnInput};
use tb_engine_api::*;
use tb_engine_kit::turn_retry::{EngineRetryReason, EngineRetryReceipt, RetryMode, engine_retryable_error};
use tb_js::{Deferred, JsError, Promise, Res, Value, json};
use tb_media::telemetry::{TelemetryAdapter, TelemetryTags};
use tb_runtime::{BridgeOptions, EngineBridge};

use crate::support::*;

type Published = Rc<RefCell<Vec<Value>>>;

struct Fixture {
    scope: ConversationScope,
    native: String,
    stored: Rc<Stored>,
    adapter: Rc<Adapter>,
    bridge: EngineBridge,
    published: Published,
}

/// The engine answers for its own native session; `during` runs in the turn.
fn fixture(options: BridgeOptions, during: impl Fn(&str, UserMessageInput) -> Reply<()> + 'static) -> Fixture {
    let native = unique("native-source");
    let id = native.clone();
    let adapter = Adapter::new(move |_, input| {
        let (work, id) = (during(&id, input), id.clone());
        reply(async move {
            work.await?;
            Ok(answer_from("done", &id))
        })
    });
    let stored = Stored::new();
    Fixture {
        scope: ConversationScope::new(84, unique("lark:source")),
        native,
        bridge: bridge_with(stored.clone(), &adapter, options),
        stored,
        adapter,
        published: Rc::default(),
    }
}

fn anchor(session_id: &str) -> HistoryAnchor {
    HistoryAnchor {
        session_id: session_id.to_owned(),
        input_id: "native-input".to_owned(),
        rewind: true,
        fork: true,
        fork_boundary: Some(HistoryBoundary::AfterTurn),
        data: None,
    }
}
fn anchored(session_id: &str) -> EngineStreamEvent {
    EngineStreamEvent::HistoryAnchor { anchor: anchor(session_id) }
}

impl Fixture {
    fn input(&self) -> TurnInput {
        let published = self.published.clone();
        TurnInput {
            history_input_message_id: Some("message-1".to_owned()),
            on_history_anchor: Some(Rc::new(move |evidence| {
                published.borrow_mut().push(evidence);
                ok(())
            })),
            ..message_in(&self.scope, "An owner message")
        }
    }
    async fn nothing_was_stored(&self) {
        assert!(self.published.borrow().is_empty());
        assert!(self.stored.store.load().await.unwrap().chats.is_empty());
    }
}

#[test]
fn publishes_one_native_input_with_the_stored_generation() {
    local(async {
        let f = fixture(BridgeOptions::default(), |native, input| {
            // Some engines do not wait for their observer.
            drop((emit(&input, anchored(native)), emit(&input, anchored(native))));
            ok(())
        });
        run(&f.bridge, f.input()).await.unwrap();
        let record = f.stored.store.inspect_history(f.scope.conversation_key.as_deref().unwrap()).await.unwrap().unwrap().record;
        assert_eq!(record.codex_session_id, f.native);
        assert!(record.history_generation.is_some());
        let expected = json!({
            "messageId": "message-1",
            "sessionId": f.native,
            "bindingGeneration": record.history_generation,
            "revision": record.history_revision,
            "nativeAnchor": anchor(&f.native),
        });
        assert_eq!(*f.published.borrow(), [expected]);
    });
}

#[test]
fn the_turn_ends_after_its_anchor_was_published() {
    local(async {
        let f = fixture(BridgeOptions::default(), |native, input| {
            drop(emit(&input, anchored(native)));
            ok(())
        });
        let (release, entered) = (Deferred::new(), Rc::new(Cell::new(0)));
        let (held, entering) = (release.promise(), entered.clone());
        let on_history_anchor: Rc<dyn Fn(Value) -> Reply<()>> = Rc::new(move |_| {
            entering.set(entering.get() + 1);
            reply(held.clone())
        });
        let turn = start(&f.bridge, TurnInput { on_history_anchor: Some(on_history_anchor), ..f.input() });
        until(|| entered.get() == 1).await;
        sleep(20).await;
        assert_eq!((turn.is_settled(), f.adapter.send.count()), (false, 1));
        release.resolve(());
        turn.await.unwrap();
    });
}

#[test]
fn publishes_no_anchor_without_an_owner_or_for_a_one_off_session() {
    local(async {
        for mode in ["no owner boundary", "one-off session", "no conversation"] {
            let f = fixture(BridgeOptions::default(), |native, input| Box::pin(emit(&input, anchored(native))));
            f.adapter.send.once(|(_, input)| {
                reply(async move {
                    emit(&input, anchored("native-source")).await?;
                    Ok(answer("done"))
                })
            });
            let input = match mode {
                "one-off session" => TurnInput { session_id_override: Some(unique("isolated")), ..f.input() },
                "no conversation" => TurnInput { conversation_key: Some(String::new()), ..f.input() },
                _ => TurnInput { history_input_message_id: None, ..f.input() },
            };
            run(&f.bridge, input).await.unwrap();
            f.nothing_was_stored().await;
        }
    });
}

/// Own case: the prompt of a continuation is the Host's, not the owner's.
#[test]
fn publishes_no_anchor_for_a_continuation() {
    paused(async {
        let f = fixture(BridgeOptions::default(), |native, input| {
            Box::pin(emit(&input, EngineStreamEvent::HistoryAnchor { anchor: HistoryAnchor { input_id: "continuation".to_owned(), ..anchor(native) } }))
        });
        let native = f.native.clone();
        f.adapter.send.once(move |(_, input)| {
            let native = native.clone();
            reply(async move {
                emit(&input, anchored(&native)).await?;
                let receipt = EngineRetryReceipt {
                    session_id: native,
                    mode: RetryMode::Continue,
                    reason: EngineRetryReason::Capacity,
                    unfinished_work: false,
                    reconcile_tools: None,
                    release_tools: None,
                    retry_after_ms: None,
                    usage: None,
                };
                Err(engine_retryable_error("Selected model is at capacity", receipt, None))
            })
        });
        run(&f.bridge, f.input()).await.unwrap();
        assert_eq!(f.adapter.send.count(), 2);
        let published: Vec<_> = f.published.borrow().iter().map(|evidence| evidence["nativeAnchor"]["inputId"].clone()).collect();
        assert_eq!(published, ["native-input"]);
    });
}

#[test]
fn ignores_an_anchor_from_a_turn_that_is_over() {
    local(async {
        let f = fixture(BridgeOptions::default(), |_, _| ok(()));
        run(&f.bridge, f.input()).await.unwrap();
        let another = unique("another-native-session");
        f.stored.select(&f.scope, &another).await;
        emit(&f.adapter.sent(0), anchored(&f.native)).await.unwrap();
        assert!(f.published.borrow().is_empty());
        assert_eq!(f.stored.session(&f.scope).await, Some(another));
    });
}

#[derive(Default)]
struct Broken(RefCell<Vec<(String, usize)>>);

#[async_trait(?Send)]
impl TelemetryAdapter for Broken {
    async fn record_metric(&self, _: &str, _: f64, _: TelemetryTags) -> Res {
        Ok(())
    }
    async fn record_error(&self, error: &JsError, tags: TelemetryTags) -> Res {
        self.0.borrow_mut().push((error.message().to_owned(), tags.len()));
        Err(JsError::new("telemetry unavailable"))
    }
}

#[test]
fn a_failed_publication_neither_fails_nor_repeats_the_turn() {
    local(async {
        let telemetry = Rc::new(Broken::default());
        let f =
            fixture(BridgeOptions { telemetry: Some(telemetry.clone()), ..BridgeOptions::default() }, |native, input| Box::pin(emit(&input, anchored(native))));
        let input = TurnInput { on_history_anchor: Some(Rc::new(|_| fail("outbox unavailable"))), ..f.input() };
        assert_eq!(run(&f.bridge, input).await.unwrap().text, "done");
        assert_eq!(f.adapter.send.count(), 1);
        assert_eq!(*telemetry.0.borrow(), [("history_anchor_not_recorded".to_owned(), 0)]);
    });
}

#[test]
fn refuses_malformed_evidence() {
    local(async {
        let f = fixture(BridgeOptions::default(), |_, _| ok(()));
        f.adapter.send.once(|(_, input)| {
            reply(async move {
                emit(&input, anchored("")).await?;
                Ok(answer("done"))
            })
        });
        run(&f.bridge, f.input()).await.unwrap();
        f.nothing_was_stored().await;
    });
}

fn head(name: &str) -> HistoryState {
    HistoryState { fork: Some((true, true)), rewind: Some(true), head: Some(name.to_owned()), blocked: None }
}
fn read(f: &Fixture, turn_pending: bool) -> Promise<Value> {
    let (bridge, scope) = (f.bridge.clone(), history_scope(&f.scope));
    Promise::start(async move { bridge.get_conversation_history(scope, turn_pending).await })
}

#[test]
fn a_message_ends_a_history_read_that_can_be_interrupted() {
    local(async {
        let f = fixture(BridgeOptions::default(), |_, _| ok(()));
        f.stored.select(&f.scope, &f.native).await;
        f.adapter.interruptible_history.set(true);
        // The reader closes a moment after it was told to.
        let closed = Rc::new(Cell::new(false));
        let closing = closed.clone();
        f.adapter.history.always(move |(_, input)| {
            let closing = closing.clone();
            reply(async move {
                let reason = input.signal.unwrap().cancelled().await;
                sleep(30).await;
                closing.set(true);
                Err(reason)
            })
        });
        let snapshot = read(&f, false);
        until(|| f.adapter.history.count() == 1).await;
        let (seen, native) = (closed.clone(), f.native.clone());
        f.adapter.send.once(move |_| {
            assert!(seen.get(), "the turn starts only after the reader has closed");
            ok(answer_from("answer", &native))
        });
        let waited = Rc::new(Cell::new(None));
        let acquired = waited.clone();
        let on_turn_lock_acquired: Rc<dyn Fn(i64) -> Reply<()>> = Rc::new(move |ms| {
            acquired.set(Some(ms));
            ok(())
        });
        run(&f.bridge, TurnInput { on_turn_lock_acquired: Some(on_turn_lock_acquired), ..f.input() }).await.unwrap();
        assert!(waited.get().unwrap() >= 25, "{waited:?}");
        let snapshot = snapshot.await.unwrap();
        assert_eq!((&snapshot["supported"], &snapshot["blocked"], snapshot["sourceSessionId"].as_str()), (&json!(true), &json!("busy"), Some(&*f.native)));
        // While a turn is queued, not even the first read starts.
        let pending = read(&f, true).await.unwrap();
        assert_eq!((&pending["blocked"], &pending["cachedWhilePending"]), (&json!("busy"), &json!(true)));
        assert_eq!(f.adapter.history.count(), 1);
    });
}

#[test]
fn a_message_waits_for_any_other_history_read() {
    local(async {
        let f = fixture(BridgeOptions::default(), |_, _| ok(()));
        f.stored.select(&f.scope, &f.native).await;
        let release = Deferred::new();
        let held = release.promise();
        f.adapter.history.always(move |(_, input)| {
            assert!(input.signal.is_none());
            reply(held.clone())
        });
        let snapshot = read(&f, false);
        until(|| f.adapter.history.count() == 1).await;
        let waited = Rc::new(Cell::new(false));
        let waiting = waited.clone();
        let input = TurnInput {
            turn_lock_wait_notify_after_ms: Some(0),
            on_turn_lock_wait: Some(Rc::new(move |_| {
                waiting.set(true);
                ok(())
            })),
            ..f.input()
        };
        let next = start(&f.bridge, input);
        until(|| waited.get()).await;
        assert_eq!(f.adapter.send.count(), 0);
        release.resolve(head("head"));
        assert_eq!(snapshot.await.unwrap()["capabilities"], json!({ "rewind": true, "fork": true, "anchoredFork": true }));
        next.await.unwrap();
        assert_eq!(f.adapter.send.count(), 1);
    });
}

/// Threads of an engine that forks and rewinds, by their native session.
type Threads = Rc<RefCell<HashMap<String, Vec<String>>>>;

/// Only the native engine is scripted.
fn scripted_native() -> (Rc<Adapter>, Threads) {
    let threads = Threads::default();
    let (sending, state, forking, rewinding) = (threads.clone(), threads.clone(), threads.clone(), threads.clone());
    let last = |turns: &[String]| turns.last().cloned().unwrap_or_else(|| "empty".to_owned());
    let adapter = Adapter::new(move |id, input| {
        let session_id = if id.starts_with("tarobot-") { unique("native-source") } else { id };
        let input_id = unique("native-input");
        sending.borrow_mut().entry(session_id.clone()).or_default().push(input_id.clone());
        reply(async move {
            emit(&input, EngineStreamEvent::HistoryAnchor { anchor: HistoryAnchor { input_id, ..anchor(&session_id) } }).await?;
            Ok(answer_from("reply", &session_id))
        })
    });
    adapter.history.always(move |(id, _)| ok(head(&last(&state.borrow()[&id]))));
    adapter.fork.always(move |(id, change)| {
        let turns = forking.borrow()[&id].clone();
        if change.expected_head != Some(Some(last(&turns))) {
            return ok(HistoryResult::rejected(HistoryRejection::SourceChanged));
        }
        let kept = match &change.anchor {
            Some(anchor) => turns.iter().take_while(|turn| **turn != anchor.input_id).chain([&anchor.input_id]).cloned().collect(),
            None => turns,
        };
        let boundary = if change.anchor.is_some() { HistoryBoundary::AfterTurn } else { HistoryBoundary::Whole };
        let (session_id, head) = (unique("native-fork"), Some(last(&kept)));
        forking.borrow_mut().insert(session_id.clone(), kept);
        ok(HistoryResult::Applied { session_id, head, boundary, excluded_input_ids: None })
    });
    adapter.rewind.always(move |(id, change)| {
        let mut threads = rewinding.borrow_mut();
        let turns = threads.get_mut(&id).unwrap();
        let from = turns.iter().position(|turn| *turn == change.anchor.as_ref().unwrap().input_id).unwrap();
        let excluded_input_ids = Some(turns.split_off(from));
        ok(HistoryResult::Applied { session_id: id, head: Some(last(turns)), boundary: HistoryBoundary::BeforeInput, excluded_input_ids })
    });
    (adapter, threads)
}

struct Roundtrip {
    f: Fixture,
    threads: Threads,
}

fn roundtrip() -> Roundtrip {
    let (adapter, threads) = scripted_native();
    let stored = Stored::new();
    let bridge = bridge(stored.clone(), &adapter);
    Roundtrip {
        f: Fixture { scope: ConversationScope::new(84, unique("lark:gw_source")), native: String::new(), stored, adapter, bridge, published: Rc::default() },
        threads,
    }
}

impl Roundtrip {
    async fn revision(&self) -> String {
        read(&self.f, false).await.unwrap()["revision"].as_str().unwrap().to_owned()
    }
    /// Applies an action to the source; answers it with its request.
    async fn apply(&self, action: Value, native_anchor: Option<Value>) -> (HistoryApply, Value) {
        let change = HistoryApply {
            scope: history_scope(&self.f.scope),
            operation_id: unique("operation"),
            expected_revision: self.revision().await,
            action,
            native_anchor,
        };
        let result = self.f.bridge.apply_conversation_history(change.clone()).await.unwrap();
        (change, result)
    }
    async fn finalize(&self, change: HistoryApply, result: Value, destination: Option<&ConversationScope>) -> Res<String> {
        let destination = destination.map(|scope| HistoryDestination {
            conversation_id: "gw_fork".to_owned(),
            chat_id: scope.chat_id,
            conversation_key: scope.conversation_key.clone().unwrap(),
        });
        let HistoryApply { scope, operation_id, expected_revision, action, .. } = change;
        self.f.bridge.finalize_conversation_history(HistoryFinalize { scope, operation_id, expected_revision, action, result, destination }).await
    }
}

#[test]
fn forks_and_rewinds_at_the_anchors_of_real_turns() {
    local(async {
        let r = roundtrip();
        for _ in 0..3 {
            run(&r.f.bridge, r.f.input()).await.unwrap();
        }
        let source = r.f.stored.session(&r.f.scope).await.unwrap();
        let turns = r.threads.borrow()[&source].clone();
        let second = r.f.published.borrow()[1]["nativeAnchor"].clone();
        assert_eq!(second["inputId"], turns[1]);

        let (change, whole) = r.apply(json!({ "kind": "fork", "scope": "whole" }), None).await;
        assert_eq!(whole["outcome"], "applied");
        let fenced = read(&r.f, false).await.unwrap();
        assert_eq!((&fenced["blocked"], &fenced["pendingOperation"]), (&json!("outcome_unknown"), &json!(change.operation_id)));
        r.finalize(change, whole, Some(&ConversationScope::new(85, unique("lark:whole")))).await.unwrap();

        let (change, branch) = r.apply(json!({ "kind": "fork", "scope": "anchor", "anchorId": "second" }), Some(second.clone())).await;
        assert_eq!((branch["outcome"].as_str(), branch["forkBoundary"].as_str()), (Some("applied"), Some("after-turn")));
        let destination = ConversationScope::new(84, unique("lark:gw_branch"));
        r.finalize(change, branch, Some(&destination)).await.unwrap();
        let fork = r.f.stored.session(&destination).await.unwrap();
        assert_ne!(fork, source);
        assert_eq!(r.threads.borrow()[&fork], turns[..2]);
        run(&r.f.bridge, message_in(&destination, "new branch input")).await.unwrap();
        assert_eq!(r.f.adapter.send.last().0, fork);
        assert_eq!(r.threads.borrow()[&source], turns);

        let before = r.revision().await;
        let (change, rewound) = r.apply(json!({ "kind": "rewind", "anchorId": "second" }), Some(second)).await;
        assert_eq!((rewound["outcome"].as_str(), &rewound["excludedNativeInputIds"]), (Some("applied"), &json!(turns[1..])));
        r.finalize(change, rewound, None).await.unwrap();
        assert_eq!(r.threads.borrow()[&source], turns[..1]);
        assert_ne!(r.revision().await, before);
        run(&r.f.bridge, r.f.input()).await.unwrap();
        assert_eq!((r.f.adapter.send.last().0, r.f.adapter.rewind.count()), (source, 1));
    });
}

#[test]
fn an_uncertain_change_stays_fenced_after_a_restart_of_the_worker() {
    local(async {
        let r = roundtrip();
        run(&r.f.bridge, r.f.input()).await.unwrap();
        r.f.adapter.fork.once(|_| ok(HistoryResult::Unknown { detail: None, candidate_session_id: None }));
        let (change, unknown) = r.apply(json!({ "kind": "fork", "scope": "whole" }), None).await;
        assert_eq!(unknown["outcome"], "unknown");
        let restarted = bridge(r.f.stored.clone(), &r.f.adapter);
        let snapshot = restarted.get_conversation_history(history_scope(&r.f.scope), false).await.unwrap();
        assert_eq!((&snapshot["blocked"], &snapshot["pendingOperation"]), (&json!("outcome_unknown"), &json!(change.operation_id)));
        assert_eq!(r.finalize(change.clone(), unknown, None).await.unwrap_err().message(), "history_outcome_pending");
        assert_eq!(restarted.apply_conversation_history(change).await.unwrap()["reason"], "outcome_unknown");
        assert_eq!(r.f.adapter.fork.count(), 1);
        assert_eq!(run(&restarted, r.f.input()).await.unwrap_err().message(), "history_outcome_pending");
        assert_eq!(r.f.stored.manager.clear_session(&r.f.scope).await.unwrap_err().message(), "history_outcome_pending");
    });
}
