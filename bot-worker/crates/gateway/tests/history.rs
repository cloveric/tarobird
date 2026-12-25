//! `tests/gateway-conversation-history.test.ts`,
//! `tests/gateway-history-app-tools.test.ts`, its review and
//! `tests/gateway-history-workspace.test.ts`. What the controller and the App
//! tools do with the results is tested with them.
mod calls_support;
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use calls_support::{Connected, direct_chat, same, settle};
use support::{message, run, until};
use tb_core_api::{ActiveRun, CoreBridge, HistoryApply, HistoryFinalize, HistoryScope, ServiceRuntime, TurnInput, TurnResponse};
use tb_gateway::conversation_history::{GatewayConversationHistory, PrioritizeHistory};
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{Deferred, JsError, Promise, Res, Value, hash, json, time};
use tb_media::chat_queue::EnqueueOptions;

const VERSION: &str = "8ef5114a6d1726e315c98b2f864bcd5fda7518204122312ae1454e722942972b";
const KEY: &str = "lark:chat";

type Get = Rc<dyn Fn(bool) -> LocalFuture<'static, Res<Value>>>;
type Apply = Rc<dyn Fn() -> LocalFuture<'static, Res<Value>>>;

struct Fake {
    get: RefCell<Get>,
    apply: RefCell<Apply>,
    /// `(workspace, whether a turn is pending)`
    read: RefCell<Vec<(Option<String>, bool)>>,
    applied: RefCell<Vec<HistoryApply>>,
    finalized: RefCell<Vec<HistoryFinalize>>,
}

fn idle() -> Value {
    json!({ "supported": true, "revision": "revision", "sourceSessionId": "source", "bindingGeneration": "generation", "capabilities": { "rewind": true, "fork": true, "anchoredFork": true } })
}

fn native() -> Value {
    json!({ "outcome": "applied", "sourceSessionId": "source", "destinationSessionId": "destination" })
}

fn ready(value: Value) -> LocalFuture<'static, Res<Value>> {
    Box::pin(async move { Ok(value) })
}

#[async_trait(?Send)]
impl CoreBridge for Fake {
    async fn handle_authorized_message(&self, _: TurnInput) -> Res<TurnResponse> {
        unreachable!()
    }
    async fn get_conversation_history(&self, input: HistoryScope, turn_pending: bool) -> Res<Value> {
        assert_eq!(input.conversation_key, KEY);
        self.read.borrow_mut().push((input.workspace_override, turn_pending));
        let get = self.get.borrow().clone();
        get(turn_pending).await
    }
    async fn apply_conversation_history(&self, input: HistoryApply) -> Res<Value> {
        self.applied.borrow_mut().push(input);
        let apply = self.apply.borrow().clone();
        apply().await
    }
    async fn finalize_conversation_history(&self, input: HistoryFinalize) -> Res<String> {
        self.finalized.borrow_mut().push(input);
        Ok("next_revision".into())
    }
}

struct Fixture {
    hub: Connected,
    bridge: Rc<Fake>,
    runtime: ServiceRuntime,
    allowed: Rc<Cell<bool>>,
    side_busy: Rc<Cell<bool>>,
    run: GatewayConversationHistory,
}

impl Fixture {
    async fn new() -> Self {
        Self::allowing(|_| true).await
    }

    /// `allows` gets the state directory of the Bot.
    async fn allowing(allows: impl Fn(&str) -> bool + 'static) -> Self {
        let (allowed, directory) = (Rc::new(Cell::new(true)), Rc::<RefCell<String>>::default());
        let (current, state) = (allowed.clone(), directory.clone());
        let hub = Connected::new("codex", &["conversations.history.v1"], move |method, _| {
            Some(match method {
                "history.authorize" => json!({ "allowed": current.get() && allows(&state.borrow()) }),
                "conversation" => json::parse(&json::stringify(&direct_chat()).replace("gw_chat", "chat")).unwrap(),
                _ => Value::Null,
            })
        })
        .await;
        directory.replace(hub.state().to_owned());
        let bridge = Rc::new(Fake {
            get: RefCell::new(Rc::new(|_| ready(idle()))),
            apply: RefCell::new(Rc::new(|| ready(native()))),
            read: RefCell::default(),
            applied: RefCell::default(),
            finalized: RefCell::default(),
        });
        let (runtime, side_busy) = (ServiceRuntime::new(None), Rc::new(Cell::new(false)));
        let run = Self::handler(&hub, &bridge, &runtime, &side_busy, None);
        let fixture = Self { hub, bridge, runtime, allowed, side_busy, run };
        fixture.configure("{}");
        fixture
    }

    fn handler(
        hub: &Connected,
        bridge: &Rc<Fake>,
        runtime: &ServiceRuntime,
        side: &Rc<Cell<bool>>,
        prioritize: Option<PrioritizeHistory>,
    ) -> GatewayConversationHistory {
        let side = side.clone();
        GatewayConversationHistory::new(bridge.clone(), hub.channel.clone(), runtime.clone(), hub.state(), "bot", Rc::new(move |_| side.get()), prioritize)
    }

    fn restarted(&self) -> GatewayConversationHistory {
        Self::handler(&self.hub, &self.bridge, &self.runtime, &self.side_busy, None)
    }

    fn file(&self, name: &str) -> String {
        format!("{}/{name}", self.hub.state())
    }

    fn configure(&self, config: &str) {
        std::fs::write(self.file("config.json"), config).unwrap();
    }

    fn registration(&self, session: &str) -> String {
        self.file(&format!("app-tool-threads/{}.json", hash::sha256_hex(session)))
    }

    fn register(&self, session: &str, text: &str) {
        std::fs::create_dir_all(self.file("app-tool-threads")).unwrap();
        std::fs::write(self.registration(session), text).unwrap();
    }

    fn events(&self) -> Vec<Value> {
        let log = std::fs::read_to_string(self.file("timeline.log.jsonl")).unwrap_or_default();
        log.lines().map(|line| json::parse(line).unwrap()).collect()
    }

    async fn call(&self, method: &str, request: Value) -> Res<Value> {
        self.run.call(method, request).await
    }

    async fn apply(&self, request: Value) -> Value {
        self.call("history.apply", request).await.unwrap()
    }

    async fn finalize(&self, request: Value) -> Res<Value> {
        self.restarted().call("history.finalize", request).await
    }

    fn applied(&self) -> usize {
        self.bridge.applied.borrow().len()
    }

    fn finalized(&self) -> usize {
        self.bridge.finalized.borrow().len()
    }
}

fn change() -> Value {
    json!({ "userId": "owner", "botId": "bot", "conversationId": "chat", "operationId": "operation", "expectedRevision": "revision", "action": { "kind": "fork", "scope": "whole" } })
}

fn with(mut request: Value, more: Value) -> Value {
    request.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    request
}

fn finished(request: Value) -> Value {
    with(request, json!({ "result": native(), "destinationConversationId": "fork" }))
}

fn snapshot() -> Value {
    json!({ "userId": "owner", "botId": "bot", "conversationId": "chat" })
}

fn rejected(reason: &str) -> Value {
    json!({ "outcome": "rejected", "reason": reason })
}

fn unknown() -> Value {
    json!({ "outcome": "unknown", "reason": "uncertain" })
}

#[test]
fn changes_once_and_finalizes_only_the_exact_payload() {
    run(async {
        let fixture = Fixture::new().await;
        same(&fixture.apply(change()).await, &native(), "first");
        same(&fixture.apply(change()).await, &native(), "again");
        assert_eq!(fixture.applied(), 1);
        same(&fixture.call("history.finalize", finished(change())).await.unwrap(), &json!({ "revision": "next_revision" }), "finalize");
        let renamed = with(change(), json!({ "action": { "kind": "fork", "scope": "whole", "title": "changed" } }));
        assert_eq!(message(&fixture.call("history.finalize", finished(renamed)).await.unwrap_err()), "history_request_conflict");
        assert_eq!(fixture.finalized(), 1);
        let input = fixture.bridge.finalized.borrow()[0].clone();
        let destination = input.destination.unwrap();
        assert_eq!(
            (input.operation_id.as_str(), destination.conversation_id.as_str(), destination.conversation_key.as_str()),
            ("operation", "fork", "lark:fork")
        );
        same(&input.action, &json!({ "kind": "fork", "scope": "whole" }), "action");
        assert_eq!(message(&fixture.call("history.other", change()).await.unwrap_err()), "history_method_unsupported");
    });
}

#[test]
fn reads_a_receipt_without_touching_anything() {
    run(async {
        let fixture = Fixture::new().await;
        fixture.apply(change()).await;
        until("publication", || fixture.hub.asked("history.result").len() == 1).await;
        let receipts = || {
            let mut files: Vec<_> = std::fs::read_dir(fixture.file("gateway-receipts")).unwrap().map(|entry| entry.unwrap().path()).collect();
            files.sort();
            files.into_iter().map(|file| (std::fs::read(&file).unwrap(), std::fs::metadata(&file).unwrap().modified().unwrap(), file)).collect::<Vec<_>>()
        };
        let before = receipts();
        same(&fixture.restarted().call("history.receipt", change()).await.unwrap(), &json!({ "result": native() }), "receipt");
        assert_eq!(receipts(), before);
        assert_eq!((fixture.applied(), fixture.finalized(), fixture.hub.asked("history.result").len()), (1, 0, 1));
        let other = with(change(), json!({ "expectedRevision": "another" }));
        assert_eq!(fixture.call("history.receipt", other).await.unwrap(), json!({}));
        // An old result is not revealed after the access was revoked.
        fixture.allowed.set(false);
        assert_eq!(message(&fixture.call("history.receipt", change()).await.unwrap_err()), "history_forbidden");
        assert_eq!(fixture.applied(), 1);
    });
}

#[test]
fn records_each_change_and_never_replays_an_uncertain_one() {
    run(async {
        let fixture = Fixture::new().await;
        fixture.apply(change()).await;
        fixture.bridge.apply.replace(Rc::new(|| Box::pin(async { Err(JsError::new("native_reply_lost")) })));
        let lost = with(change(), json!({ "operationId": "lost" }));
        assert_eq!(fixture.apply(lost.clone()).await, unknown());
        let events: Vec<Value> = fixture.events().iter().map(|event| json!([event["type"], event["detail"], event["outcome"], event["metadata"]])).collect();
        let expected = json!([
            ["command.handled", "history.fork", "applied", { "source": "gateway.history", "operationId": "operation", "scope": "whole" }],
            ["command.handled", "history.fork", "unknown", { "source": "gateway.history", "operationId": "lost", "scope": "whole", "reason": "uncertain" }],
        ]);
        assert_eq!(Value::from(events), expected);
        assert_eq!(fixture.restarted().call("history.apply", lost).await.unwrap(), unknown());
        assert_eq!(fixture.applied(), 2);
    });
}

#[test]
fn refuses_busy_conversations_and_changed_sources() {
    run(async {
        let fixture = Fixture::new().await;
        let gate = Deferred::<()>::new();
        let waiting = gate.promise();
        let queued = fixture.runtime.chat_queue.enqueue(KEY, move || waiting, EnqueueOptions::default());
        settle().await;
        assert_eq!(fixture.apply(change()).await, rejected("busy"));
        gate.resolve(());
        queued.await.unwrap();
        let anchored = json!({ "operationId": "other", "anchorGeneration": "old", "anchorSessionId": "source", "nativeAnchor": { "inputId": "anchor" } });
        assert_eq!(fixture.apply(with(change(), anchored)).await, rejected("source_changed"));
        // A reply in progress still names its binding so that the Hub can list
        // anchors; that is no admission.
        fixture.bridge.get.replace(Rc::new(|_| ready(with(idle(), json!({ "blocked": "busy" })))));
        assert_eq!(fixture.apply(with(change(), json!({ "operationId": "named" }))).await, rejected("busy"));
        fixture.side_busy.set(true);
        assert_eq!(fixture.apply(with(change(), json!({ "operationId": "side" }))).await, rejected("side_session"));
        assert_eq!(fixture.applied(), 0);
    });
}

#[test]
fn releases_an_unconfirmed_operation_but_never_a_running_one() {
    run(async {
        let fixture = Fixture::new().await;
        let release = |operation: &str| with(change(), json!({ "operationId": operation, "result": rejected("cancelled") }));
        fixture.bridge.apply.replace(Rc::new(|| Box::pin(std::future::pending())));
        let running = fixture.run.clone();
        let _apply = Promise::start(async move { running.call("history.apply", change()).await });
        until("apply", || fixture.applied() == 1).await;
        assert_eq!(message(&fixture.call("history.finalize", release("operation")).await.unwrap_err()), "history_operation_running");
        assert_eq!(message(&fixture.finalize(finished(change())).await.unwrap_err()), "history_receipt_unconfirmed");
        assert_eq!(fixture.finalize(release("operation")).await.unwrap(), json!({ "revision": "next_revision" }));
        assert_eq!(fixture.bridge.finalized.borrow()[0].result, rejected("cancelled"));
        // Never admitted by this Gateway at all: nothing to clear, still finalized.
        assert_eq!(fixture.finalize(release("never")).await.unwrap(), json!({ "revision": "next_revision" }));
        // A recorded success is not released.
        fixture.bridge.apply.replace(Rc::new(|| ready(native())));
        fixture.restarted().call("history.apply", with(change(), json!({ "operationId": "done" }))).await.unwrap();
        assert_eq!(message(&fixture.finalize(release("done")).await.unwrap_err()), "history_receipt_unconfirmed");
    });
}

#[test]
fn a_pending_turn_is_told_to_the_reader_and_recorded() {
    run(async {
        let fixture = Fixture::new().await;
        let gate = Deferred::<()>::new();
        let waiting = gate.promise();
        let queued = fixture.runtime.chat_queue.enqueue(KEY, move || waiting, EnqueueOptions::default());
        settle().await;
        fixture.bridge.get.replace(Rc::new(|_| ready(json!({ "supported": true, "blocked": "busy" }))));
        assert_eq!(fixture.call("history.snapshot", snapshot()).await.unwrap()["blocked"], "busy");
        assert_eq!(*fixture.bridge.read.borrow(), [(None, true)]);
        gate.resolve(());
        queued.await.unwrap();
        let events = fixture.events();
        let event = &events[0];
        assert_eq!(
            (events.len(), &event["type"], &event["detail"], &event["outcome"]),
            (1, &json!("engine.event"), &json!("history.snapshot"), &json!("busy"))
        );
        assert_eq!(event["metadata"]["turnPending"], true);
    });
}

#[test]
fn records_only_slow_reads_without_their_text() {
    run(async {
        let fixture = Fixture::new().await;
        assert_eq!(fixture.call("history.snapshot", snapshot()).await.unwrap()["revision"], "revision");
        assert_eq!(*fixture.bridge.read.borrow(), [(None, false)]);
        assert!(fixture.events().is_empty());
        let slow = |result: Res<Value>| -> Get {
            Rc::new(move |_| {
                let result = result.clone();
                Box::pin(async move {
                    time::sleep(1_050).await;
                    result
                })
            })
        };
        fixture.bridge.get.replace(slow(Ok(idle())));
        fixture.call("history.snapshot", snapshot()).await.unwrap();
        fixture.bridge.get.replace(slow(Err(JsError::new("synthetic private transcript excerpt"))));
        assert_eq!(message(&fixture.call("history.snapshot", snapshot()).await.unwrap_err()), "synthetic private transcript excerpt");
        let events = fixture.events();
        assert_eq!((events.len(), &events[0]["outcome"], &events[1]["outcome"]), (2, &json!("read"), &json!("error")));
        assert_eq!(events[1]["metadata"]["failureCategory"], "snapshot_read_failed");
        assert!(events.iter().all(|event| event["metadata"]["durationMs"].as_i64().unwrap() >= 1_000));
        assert!(!json::stringify(&events).contains("private"));
    });
}

/// What the controller answers from its cache while a turn is pending.
fn cached() -> Value {
    with(idle(), json!({ "cachedWhilePending": true }))
}

#[test]
fn reads_again_when_the_turn_ends_during_a_cached_answer() {
    run(async {
        let fixture = Fixture::new().await;
        let run = Rc::new(ActiveRun::default());
        fixture.runtime.active_runs.set(KEY, run.clone());
        let active = fixture.runtime.active_runs.clone();
        fixture.bridge.get.replace(Rc::new(move |pending| {
            active.delete(KEY);
            ready(if pending { cached() } else { with(idle(), json!({ "revision": "after" })) })
        }));
        let read = fixture.call("history.snapshot", snapshot()).await.unwrap();
        assert_eq!((&read["revision"], read.prop("blocked"), read.prop("cachedWhilePending")), (&json!("after"), None, None));
        assert_eq!(*fixture.bridge.read.borrow(), [(None, true), (None, false)]);

        // A new turn during that second read is not read a third time.
        fixture.runtime.active_runs.set(KEY, run.clone());
        fixture.bridge.read.borrow_mut().clear();
        let active = fixture.runtime.active_runs.clone();
        fixture.bridge.get.replace(Rc::new(move |pending| {
            if pending {
                active.delete(KEY);
                return ready(cached());
            }
            active.set(KEY, run.clone());
            ready(json!({ "supported": true, "blocked": "busy" }))
        }));
        same(&fixture.call("history.snapshot", snapshot()).await.unwrap(), &json!({ "supported": true, "blocked": "busy" }), "busy again");
        assert_eq!(fixture.bridge.read.borrow().len(), 2);

        // A cached answer of a turn that still runs stays blocked.
        fixture.bridge.get.replace(Rc::new(|_| ready(cached())));
        let read = fixture.call("history.snapshot", snapshot()).await.unwrap();
        assert_eq!((&read["blocked"], read.prop("cachedWhilePending")), (&json!("busy"), None));
    });
}

#[test]
fn simultaneous_idle_reads_share_one_native_read() {
    run(async {
        let fixture = Fixture::new().await;
        let gate = Deferred::<Value>::new();
        let waiting = gate.clone();
        fixture.bridge.get.replace(Rc::new(move |_| Box::pin(waiting.promise())));
        let read = |request: Value| {
            let history = fixture.run.clone();
            Promise::start(async move { history.call("history.snapshot", request).await })
        };
        let (first, second, preview) = (read(snapshot()), read(snapshot()), read(with(snapshot(), json!({ "preview": true }))));
        until("reads", || fixture.bridge.read.borrow().len() == 2).await;
        // The request that joins has a permission and a config of its own to read.
        time::sleep(200).await;
        gate.resolve(idle());
        assert_eq!(first.await.unwrap(), second.await.unwrap());
        preview.await.unwrap();
        assert_eq!(fixture.bridge.read.borrow().len(), 2);
        read(snapshot()).await.unwrap();
        assert_eq!(fixture.bridge.read.borrow().len(), 3);
    });
}

#[test]
fn every_method_needs_the_owners_permission() {
    run(async {
        let fixture = Fixture::new().await;
        assert_eq!(message(&fixture.call("history.snapshot", with(snapshot(), json!({ "botId": "other" }))).await.unwrap_err()), "history_forbidden");
        assert!(fixture.call("history.snapshot", with(snapshot(), json!({ "workspaceOverride": "/srv/untrusted" }))).await.unwrap_err().is("ZodError"));
        fixture.allowed.set(false);
        for method in ["history.snapshot", "history.apply", "history.receipt", "history.finalize"] {
            let request = match method {
                "history.snapshot" => snapshot(),
                "history.finalize" => finished(change()),
                _ => change(),
            };
            assert_eq!(message(&fixture.call(method, request).await.unwrap_err()), "history_forbidden");
        }
        assert!(fixture.bridge.read.borrow().is_empty() && fixture.applied() == 0 && fixture.finalized() == 0);
        // The Hub is asked with the operation, and again right before the change.
        fixture.allowed.set(true);
        fixture.apply(change()).await;
        let asked = fixture.hub.asked("history.authorize");
        let expected = json!({ "userId": "owner", "conversationId": "chat", "operationId": "operation", "purpose": "apply" });
        assert_eq!(asked.iter().filter(|params| **params == expected).count(), 1, "{asked:?}");
    });
}

#[test]
fn a_reader_that_is_taken_answers_instead() {
    run(async {
        let fixture = Fixture::new().await;
        let taken: PrioritizeHistory = Rc::new(|_, blocked, _| Box::pin(async move { blocked() }));
        let run = Fixture::handler(&fixture.hub, &fixture.bridge, &fixture.runtime, &fixture.side_busy, Some(taken));
        same(&run.call("history.snapshot", snapshot()).await.unwrap(), &json!({ "supported": true, "blocked": "side_session" }), "snapshot");
        assert_eq!(run.call("history.apply", change()).await.unwrap(), rejected("side_session"));
        assert_eq!(message(&run.call("history.finalize", finished(change())).await.unwrap_err()), "history_side_session");
        // A receipt needs no reader.
        assert_eq!(run.call("history.receipt", change()).await.unwrap(), json!({}));
        assert!(fixture.bridge.read.borrow().is_empty());
    });
}

#[test]
fn a_fork_inherits_the_tool_contract_from_before_the_fork() {
    run(async {
        let fixture = Fixture::new().await;
        fixture.register("source", &format!(r#"{{"toolVersion":"{VERSION}"}}"#));
        fixture.apply(change()).await;
        // A later registration of the source changes nothing.
        fixture.register("source", r#"{"toolVersion":"later"}"#);
        for _ in 0..2 {
            fixture.finalize(finished(change())).await.unwrap();
        }
        let inherited = json::parse(&std::fs::read_to_string(fixture.registration("destination")).unwrap()).unwrap();
        assert_eq!(inherited["toolVersion"], VERSION);
        assert_eq!(fixture.applied(), 1);
        // A session without registration has no tools, and neither has its fork.
        let fixture = Fixture::new().await;
        fixture.apply(change()).await;
        fixture.finalize(finished(change())).await.unwrap();
        assert!(!std::fs::exists(fixture.registration("destination")).unwrap());
    });
}

#[test]
fn unreadable_or_conflicting_registrations_stop_a_fork() {
    run(async {
        let fixture = Fixture::new().await;
        fixture.register("source", "{broken");
        assert_eq!(fixture.apply(change()).await, rejected("storage_unavailable"));
        assert_eq!(fixture.applied(), 0);

        for (other, error) in [(r#"{"toolVersion":"other"}"#, Some("history_app_tools_conflict")), ("{broken", None)] {
            let fixture = Fixture::new().await;
            fixture.register("source", &format!(r#"{{"toolVersion":"{VERSION}"}}"#));
            fixture.apply(change()).await;
            fixture.register("destination", other);
            let failed = fixture.finalize(finished(change())).await.unwrap_err();
            assert!(error.is_none_or(|error| error == message(&failed)), "{failed:?}");
            assert_eq!(std::fs::read_to_string(fixture.registration("destination")).unwrap(), other);
            assert_eq!(fixture.finalized(), 0);
            same(&fixture.restarted().call("history.apply", change()).await.unwrap(), &native(), "the receipt stays");
            assert_eq!(fixture.applied(), 1);
        }

        // The receipt of the captured contract is required, but only for the end.
        let fixture = Fixture::new().await;
        fixture.apply(change()).await;
        let receipt = fixture.file(&format!("gateway-receipts/{}.json", hash::sha256_hex("history:owner:operation:app-tools")));
        std::fs::write(&receipt, "{broken").unwrap();
        assert!(fixture.finalize(finished(change())).await.is_err());
        same(&fixture.restarted().call("history.receipt", change()).await.unwrap(), &json!({ "result": native() }), "receipt");
        assert_eq!(std::fs::read_to_string(receipt).unwrap(), "{broken");
        assert_eq!(fixture.finalized(), 0);
    });
}

#[test]
fn access_revoked_while_registering_binds_no_fork() {
    run(async {
        // Revoked once the destination is registered.
        let registered = format!("app-tool-threads/{}.json", hash::sha256_hex("destination"));
        let fixture = Fixture::allowing(move |state| !std::fs::exists(format!("{state}/{registered}")).unwrap()).await;
        fixture.register("source", &format!(r#"{{"toolVersion":"{VERSION}"}}"#));
        fixture.apply(change()).await;
        assert_eq!(message(&fixture.finalize(finished(change())).await.unwrap_err()), "history_forbidden");
        assert!(std::fs::exists(fixture.registration("destination")).unwrap());
        assert_eq!((fixture.applied(), fixture.finalized()), (1, 0));
    });
}

#[test]
fn an_operation_keeps_the_workspace_it_began_in() {
    run(async {
        let fixture = Fixture::new().await;
        fixture.configure(r#"{"workspacePath":" /srv/original "}"#);
        fixture.call("history.snapshot", snapshot()).await.unwrap();
        fixture.apply(change()).await;
        fixture.configure(r#"{"workspacePath":"/srv/later"}"#);
        fixture.restarted().call("history.apply", change()).await.unwrap();
        fixture.finalize(finished(change())).await.unwrap();
        let workspace = |scope: &HistoryScope| scope.workspace_override.clone();
        assert_eq!(fixture.applied(), 1);
        assert_eq!(workspace(&fixture.bridge.applied.borrow()[0].scope).as_deref(), Some("/srv/original"));
        assert_eq!(workspace(&fixture.bridge.finalized.borrow()[0].scope).as_deref(), Some("/srv/original"));
        fixture.call("history.snapshot", snapshot()).await.unwrap();
        // The resume state of the Bot is left to the controller.
        fixture.configure(r#"{"resume":{"sessionId":"other","workspacePath":"/srv/other","dirName":"other"}}"#);
        fixture.call("history.snapshot", snapshot()).await.unwrap();
        let read: Vec<Option<String>> = fixture.bridge.read.borrow().iter().map(|(workspace, _)| workspace.clone()).collect();
        assert_eq!(read, [Some("/srv/original".into()), Some("/srv/original".into()), Some("/srv/later".into()), None]);
    });
}

#[test]
fn an_unreadable_config_is_a_definite_refusal() {
    run(async {
        let fixture = Fixture::new().await;
        fixture.configure("{broken");
        let refusal = rejected("storage_unavailable");
        assert_eq!(fixture.apply(change()).await, refusal);
        assert_eq!(fixture.applied(), 0);
        assert_eq!(fixture.call("history.receipt", change()).await.unwrap(), json!({ "result": refusal }));
        fixture.finalize(with(change(), json!({ "result": refusal }))).await.unwrap();
        assert_eq!(fixture.finalized(), 1);
    });
}
