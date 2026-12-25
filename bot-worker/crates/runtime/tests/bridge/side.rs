//! `tests/bridge-side-sessions.test.ts`, and the rules between a side session,
//! a change of the native history and a restart.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::{BridgeOpenSide, ConversationScope, CoreBridge, RestartInput, RestartResult};
use tb_engine_api::*;
use tb_js::{AbortController, Deferred, Promise, Res, Value, json};
use tb_media::turn_pool::{FileTurnPool, FileTurnPoolOptions, TurnPoolRunOptions};
use tb_runtime::{BridgeOptions, EngineBridge};

use crate::support::*;

#[derive(Default)]
struct Side {
    sent: RefCell<Vec<SideMessage>>,
    disposed: Cell<usize>,
}

#[async_trait(?Send)]
impl SideSession for Side {
    fn native_id(&self) -> &str {
        "temporary"
    }
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        self.sent.borrow_mut().push(input);
        Ok(answer("answer"))
    }
    async fn dispose(&self) -> Res {
        self.disposed.set(self.disposed.get() + 1);
        Ok(())
    }
}

struct Fixture {
    scope: ConversationScope,
    native: String,
    stored: Rc<Stored>,
    adapter: Rc<Adapter>,
    side: Rc<Side>,
    bridge: EngineBridge,
}

async fn fixture(options: BridgeOptions) -> Fixture {
    let (stored, adapter, side) = (Stored::new(), Adapter::answering("done"), Rc::new(Side::default()));
    let (scope, native) = (ConversationScope::new(84, unique("app")), unique("native-parent"));
    stored.select(&scope, &native).await;
    let opened: Rc<dyn SideSession> = side.clone();
    adapter.side.always(move |_| ok(opened.clone()));
    Fixture { bridge: bridge_with(stored.clone(), &adapter, options), scope, native, stored, adapter, side }
}

impl Fixture {
    fn input(&self) -> BridgeOpenSide {
        BridgeOpenSide {
            chat_id: 84,
            user_id: 42,
            chat_type: "bus".to_owned(),
            conversation_key: self.scope.conversation_key.clone().unwrap(),
            workspace_override: Some("/workspace".to_owned()),
            ..BridgeOpenSide::default()
        }
    }
    async fn open(&self) -> Res<Rc<dyn SideSession>> {
        self.bridge.open_side_session(self.input()).await
    }
    async fn refusal(&self) -> String {
        self.open().await.err().expect("the side session must be refused").message().to_owned()
    }
    async fn history(&self) -> Value {
        self.bridge.get_conversation_history(history_scope(&self.scope), false).await.unwrap()
    }
}

fn question(text: &str, turn_instructions: Option<&str>) -> SideMessage {
    SideMessage {
        text: text.to_owned(),
        attachments: vec![],
        app_platform_tools: None,
        turn_instructions: turn_instructions.map(str::to_owned),
        on_engine_event: event_sink(|_| {}),
        abort_signal: AbortController::new().signal(),
    }
}

#[test]
fn borrows_the_parent_without_binding_and_uses_the_shared_pool() {
    local(async {
        let root = temp("side-pool");
        let pool = FileTurnPool::new(FileTurnPoolOptions {
            max_active: 1.0,
            pool_path: Some(root.join("pool.json")),
            poll_interval_ms: Some(5),
            ..FileTurnPoolOptions::default()
        });
        let f = fixture(BridgeOptions { turn_pool: Some(pool.clone()), ..BridgeOptions::default() }).await;
        let side = f.open().await.unwrap();
        let input = f.adapter.side.last();
        assert_eq!((input.source_session_id.as_str(), input.workspace_override.as_deref()), (f.native.as_str(), Some("/workspace")));
        assert_eq!(side.native_id(), "temporary");
        // The worker is busy: the question waits, and a stop ends the wait.
        let busy = Deferred::<()>::new();
        let work = busy.promise();
        let running = Promise::start(async move { pool.run(work, TurnPoolRunOptions::default()).await });
        sleep(20).await;
        let stop = AbortController::new();
        let waiting = SideMessage { abort_signal: stop.signal(), ..question("stopped", None) };
        let asking = side.clone();
        let stopped = Promise::start(async move { asking.send(waiting).await });
        sleep(20).await;
        assert!(!stopped.is_settled() && f.side.sent.borrow().is_empty());
        stop.abort();
        assert_eq!(stopped.await.unwrap_err().message(), "turn pool wait aborted");
        busy.resolve(());
        running.await.unwrap();
        assert_eq!(side.send(question("question", None)).await.unwrap().text, "answer");
        side.dispose().await.unwrap();
        assert_eq!((f.side.sent.borrow().len(), f.side.disposed.get()), (1, 1));
        assert_eq!((f.adapter.send.count(), f.stored.bound.borrow().len()), (0, 0));
        assert_eq!(f.stored.session(&f.scope).await, Some(f.native.clone()));
    });
}

#[test]
fn never_invents_a_parent() {
    local(async {
        let f = fixture(BridgeOptions::default()).await;
        f.stored.command(&f.scope, None).await.await.unwrap();
        assert_eq!(f.refusal().await, "no_main_session");
        // The id of a conversation that no engine has confirmed yet.
        f.stored.select(&f.scope, &unique("tarobot-84")).await;
        assert_eq!(f.refusal().await, "no_main_session");
        assert_eq!(f.adapter.side.count(), 0);
        let without = bridge(f.stored.clone(), &Adapter::answering("done"));
        assert_eq!(without.open_side_session(f.input()).await.err().unwrap().message(), "unsupported");
    });
}

#[test]
fn disposes_a_session_that_arrives_after_the_panel_was_closed() {
    local(async {
        let f = fixture(BridgeOptions::default()).await;
        let stop = AbortController::new();
        let (opened, closed): (Rc<dyn SideSession>, _) = (f.side.clone(), stop.clone());
        f.adapter.side.once(move |_| {
            closed.abort();
            ok(opened.clone())
        });
        let input = BridgeOpenSide { abort_signal: Some(stop.signal()), ..f.input() };
        assert_eq!(f.bridge.open_side_session(input).await.err().unwrap().name(), "AbortError");
        assert_eq!(f.side.disposed.get(), 1);
        // It no longer keeps the history as it is.
        change_history(&f.bridge, &f.adapter, &f.scope, &Deferred::new()).await;
    });
}

#[test]
fn a_side_question_knows_the_file_of_the_bot() {
    local(async {
        let file = "/bots/alpha/workspace/AGENTS.md";
        let f = fixture(BridgeOptions { bot_instructions_path: Some(file.to_owned()), ..BridgeOptions::default() }).await;
        f.open().await.unwrap().send(question("Reread your persona", Some("Read-only side question"))).await.unwrap();
        let sent = f.side.sent.borrow()[0].turn_instructions.clone().unwrap();
        assert!(sent.contains(file) && sent.ends_with("\n\nRead-only side question"), "{sent}");
    });
}

/// Own case: the history must not change under a side session, nor may one open
/// while it changes.
#[test]
fn a_side_session_and_a_history_change_exclude_each_other() {
    local(async {
        let f = fixture(BridgeOptions::default()).await;
        let release = Deferred::new();
        let change = change_history(&f.bridge, &f.adapter, &f.scope, &release).await;
        assert_eq!(f.refusal().await, "history_outcome_pending");
        release.resolve(());
        assert_eq!(change.await.unwrap()["outcome"], "applied");
        // The outcome is not final yet, so the binding is still fenced.
        assert!(f.refusal().await.contains("history"));
        assert_eq!(f.adapter.side.count(), 0);

        let f = fixture(BridgeOptions::default()).await;
        f.adapter.history.always(|_| ok(HistoryState { fork: Some((true, true)), rewind: Some(true), head: Some("head".to_owned()), blocked: None }));
        let (first, second) = (f.open().await.unwrap(), f.open().await.unwrap());
        assert_eq!(f.history().await["blocked"], "side_session");
        first.dispose().await.unwrap();
        first.dispose().await.unwrap();
        assert_eq!(f.history().await["blocked"], "side_session", "the other one still reads");
        second.dispose().await.unwrap();
        assert_eq!(f.history().await["blocked"], Value::Null);
    });
}

/// Own case: closing the panel can drop the request at any point.
#[test]
fn an_abandoned_opening_does_not_block_the_history() {
    local(async {
        let f = fixture(BridgeOptions::default()).await;
        f.adapter.history.always(|_| ok(HistoryState { fork: Some((true, true)), rewind: Some(true), head: Some("head".to_owned()), blocked: None }));
        f.adapter.side.once(|_| Box::pin(std::future::pending()));
        let meanwhile = async {
            until(|| f.adapter.side.count() == 1).await;
            f.history().await
        };
        tokio::select! {
            _ = f.open() => unreachable!(),
            history = meanwhile => assert_eq!(history["blocked"], "side_session"),
        }
        assert_eq!(f.history().await["blocked"], Value::Null);
        f.adapter.side.once(|_| fail("engine refused"));
        assert_eq!(f.refusal().await, "engine refused");
        assert_eq!(f.history().await["blocked"], Value::Null);
    });
}

#[test]
fn a_side_session_and_a_restart_exclude_each_other() {
    local(async {
        let f = fixture(BridgeOptions::default()).await;
        f.adapter.restart.always(|_| ok(RestartOutcome::Closed));
        f.adapter.restart_tasks.always(|_| {
            ok(vec![
                serde_json::from_value(
                    json!({ "id": "draft", "label": "Draft", "kind": "subagent", "mode": "background", "status": "running", "canStop": true, "updatedAt": 1 }),
                )
                .unwrap(),
            ])
        });
        let decision = Deferred::new();
        let (confirmed, asked) = (decision.promise(), Rc::new(Cell::new(false)));
        let asking = asked.clone();
        let input = RestartInput {
            scope: f.scope.clone(),
            signal: AbortController::new().signal(),
            is_current_binding: Rc::new(|| ok(true)),
            confirm: Rc::new(move |_| {
                asking.set(true);
                reply(confirmed.clone())
            }),
            on_stopping: Rc::new(|| ok(())),
        };
        let (bridge, first) = (f.bridge.clone(), input.clone());
        let restarting = Promise::start(async move { bridge.restart_conversation_session(first).await });
        until(|| asked.get()).await;
        assert_eq!(f.refusal().await, "engine_restart_pending");
        f.adapter.title_capability.set(true);
        assert_eq!(title_refusal(&f, f.input()).await, "engine_restart_pending");
        decision.resolve(true);
        assert_eq!(restarting.await.unwrap(), RestartResult::Closed);
        let side = f.open().await.unwrap();
        assert_eq!(f.bridge.restart_conversation_session(input.clone()).await.unwrap(), RestartResult::Busy);
        side.dispose().await.unwrap();
        assert_eq!(f.bridge.restart_conversation_session(input).await.unwrap(), RestartResult::Closed);
        assert_eq!(f.adapter.restart.count(), 2);
    });
}

/// An engine with a title call of its own, for a conversation bound to `native`.
async fn titles(options: BridgeOptions) -> Fixture {
    let f = fixture(options).await;
    f.adapter.title_capability.set(true);
    let opened: Rc<dyn SideSession> = f.side.clone();
    f.adapter.title.always(move |_| ok(opened.clone()));
    f
}

async fn title_refusal(f: &Fixture, input: BridgeOpenSide) -> String {
    f.bridge.open_title_session(input).await.err().expect("the title call must be refused").message().to_owned()
}

#[test]
fn an_engines_own_title_call_reads_nothing_of_the_conversation_and_uses_the_pool() {
    local(async {
        let root = temp("title-pool");
        let pool = FileTurnPool::new(FileTurnPoolOptions {
            max_active: 1.0,
            pool_path: Some(root.join("pool.json")),
            poll_interval_ms: Some(5),
            ..FileTurnPoolOptions::default()
        });
        let f = titles(BridgeOptions { turn_pool: Some(pool.clone()), ..BridgeOptions::default() }).await;
        f.adapter.history.always(|_| ok(HistoryState { fork: Some((true, true)), rewind: Some(true), head: Some("head".to_owned()), blocked: None }));
        assert!(f.bridge.title_session_supported());
        let title = f.bridge.open_title_session(f.input()).await.unwrap();
        let input = f.adapter.title.last();
        assert_eq!((input.source_session_id.as_str(), input.workspace_override.as_deref()), (f.native.as_str(), Some("/workspace")));
        assert_eq!(title.native_id(), "temporary");
        // Unlike a side session it holds no reader of the conversation.
        assert_eq!(f.history().await["blocked"], Value::Null);
        let busy = Deferred::<()>::new();
        let work = busy.promise();
        let running = Promise::start(async move { pool.run(work, TurnPoolRunOptions::default()).await });
        sleep(20).await;
        let stop = AbortController::new();
        let (asking, waiting) = (title.clone(), SideMessage { abort_signal: stop.signal(), ..question("stopped", None) });
        let stopped = Promise::start(async move { asking.send(waiting).await });
        sleep(20).await;
        assert!(!stopped.is_settled() && f.side.sent.borrow().is_empty());
        stop.abort();
        assert_eq!(stopped.await.unwrap_err().message(), "turn pool wait aborted");
        busy.resolve(());
        running.await.unwrap();
        assert_eq!(title.send(question("question", None)).await.unwrap().text, "answer");
        title.dispose().await.unwrap();
        // The question arrives as it was asked: no persona, no tools, no turn.
        let sent = f.side.sent.borrow();
        assert_eq!((sent.len(), sent[0].text.as_str(), f.side.disposed.get()), (1, "question", 1));
        assert!(sent[0].turn_instructions.is_none() && sent[0].app_platform_tools.is_none());
        assert_eq!((f.adapter.send.count(), f.adapter.side.count(), f.stored.bound.borrow().len()), (0, 0, 0));
    });
}

#[test]
fn an_engines_own_title_call_needs_its_word_a_session_and_no_restart() {
    local(async {
        let f = titles(BridgeOptions::default()).await;
        f.adapter.title_capability.set(false);
        assert!(!f.bridge.title_session_supported());
        assert_eq!(title_refusal(&f, f.input()).await, "unsupported");
        f.adapter.title_capability.set(true);
        let stop = AbortController::new();
        stop.abort();
        title_refusal(&f, BridgeOpenSide { abort_signal: Some(stop.signal()), ..f.input() }).await;
        f.stored.command(&f.scope, None).await.await.unwrap();
        assert_eq!(title_refusal(&f, f.input()).await, "no_main_session");
        assert_eq!(f.adapter.title.count(), 0);
    });
}

#[test]
fn a_title_call_opened_too_late_is_closed() {
    local(async {
        let f = titles(BridgeOptions::default()).await;
        let (stop, side) = (AbortController::new(), f.side.clone());
        let stopping = stop.clone();
        f.adapter.title.always(move |_| {
            stopping.abort();
            ok(side.clone() as Rc<dyn SideSession>)
        });
        title_refusal(&f, BridgeOpenSide { abort_signal: Some(stop.signal()), ..f.input() }).await;
        assert_eq!((f.side.sent.borrow().len(), f.side.disposed.get()), (0, 1));
    });
}
