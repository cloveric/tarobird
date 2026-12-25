//! Own cases for what can overlap in a real worker, and for what must not stay
//! behind when a turn is over.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use tb_core_api::{ConversationScope, CoreBridge, TurnInput};
use tb_engine_api::*;
use tb_js::{AbortController, AsyncLocal, Deferred, Promise};

use crate::support::*;

fn scope(name: &str) -> ConversationScope {
    ConversationScope::new(84, unique(name))
}
/// Turns whose text is `held` wait for `finish`.
fn holding(finish: &Deferred<()>) -> Rc<Adapter> {
    let finish = finish.promise();
    Adapter::new(move |session_id, input| {
        let finish = finish.clone();
        reply(async move {
            if input.text == "held" {
                finish.await?;
            }
            Ok(answer_from("done", &session_id))
        })
    })
}

#[test]
fn a_stop_during_either_lock_starts_nothing_and_keeps_the_order() {
    local(async {
        for same_conversation in [true, false] {
            let (finish, stored) = (Deferred::new(), Stored::new());
            let adapter = holding(&finish);
            let bridge = bridge(stored.clone(), &adapter);
            let (first, native) = (scope("first"), unique("native"));
            let second = if same_conversation { first.clone() } else { scope("second") };
            stored.select(&first, &native).await;
            stored.select(&second, &native).await;
            let running = start(&bridge, message_in(&first, "held"));
            until(|| adapter.send.count() == 1).await;
            let stop = AbortController::new();
            let stopped = start(&bridge, TurnInput { abort_signal: Some(stop.signal()), ..message_in(&second, "stopped") });
            // Two messages at the same instant have no order: each first asks the
            // file system for the name of its lock.
            sleep(20).await;
            let next = start(&bridge, message_in(&second, "next"));
            sleep(20).await;
            let last = start(&bridge, message_in(&second, "last"));
            sleep(20).await;
            stop.abort();
            assert_eq!(stopped.await.unwrap_err().name(), "AbortError");
            assert!(!running.is_settled() && !next.is_settled());
            assert_eq!(adapter.texts(), ["held"]);
            finish.resolve(());
            tokio::try_join!(running, next, last).unwrap();
            assert_eq!(adapter.texts(), ["held", "next", "last"]);
        }
    });
}

#[test]
fn a_message_during_a_history_change_waits_and_is_then_refused() {
    local(async {
        let (stored, release, adapter) = (Stored::new(), Deferred::new(), Adapter::answering("done"));
        let (bridge, source) = (bridge(stored.clone(), &adapter), scope("source"));
        stored.select(&source, &unique("native")).await;
        let change = change_history(&bridge, &adapter, &source, &release).await;
        let message = start(&bridge, message_in(&source, "during the change"));
        sleep(30).await;
        assert!(!message.is_settled());
        release.resolve(());
        assert_eq!(change.await.unwrap()["outcome"], "applied");
        // The App has yet to store what the engine did.
        assert_eq!(message.await.unwrap_err().message(), "history_outcome_pending");
        assert_eq!(adapter.send.count(), 0);
    });
}

/// The App may stop waiting for an answer; the native turn goes on and keeps
/// its session until it ends.
#[test]
fn a_turn_does_not_depend_on_the_one_who_waits_for_it() {
    local(async {
        let (finish, stored) = (Deferred::new(), Stored::new());
        let adapter = holding(&finish);
        let (bridge, chat) = (bridge(stored.clone(), &adapter), scope("chat"));
        tokio::select! {
            _ = run(&bridge, message_in(&chat, "held")) => unreachable!(),
            () = until(|| adapter.send.count() == 1) => {}
        }
        let next = start(&bridge, message_in(&chat, "next"));
        sleep(20).await;
        assert_eq!(adapter.texts(), ["held"]);
        finish.resolve(());
        next.await.unwrap();
        assert_eq!(adapter.sessions()[0], adapter.sessions()[1]);
        assert_eq!(stored.bound.borrow().len(), 2);
    });
}

/// The report of a recovery leads back to its turn. Neither may keep the other,
/// with the text and files of the message, for as long as the worker runs. The
/// bridge frees its engine, too.
#[test]
fn a_finished_turn_is_freed() {
    local(async {
        for fails in [false, true] {
            let (stored, adapter) = (Stored::new(), Rc::new(Adapter::default()));
            adapter.send.once(move |(session_id, input)| {
                reply(async move {
                    emit(&input, session_event(&session_id)).await?;
                    emit(&input, text_event("working")).await?;
                    if fails { Err("engine failed".into()) } else { Ok(answer_from("done", &session_id)) }
                })
            });
            let kept = Rc::new(());
            let (freed, held): (Weak<()>, _) = (Rc::downgrade(&kept), kept);
            let input = TurnInput { on_engine_event: Some(event_sink(move |_| drop(held.clone()))), ..message_in(&scope("chat"), "hello") };
            let bridge = bridge(stored, &adapter);
            assert_eq!(run(&bridge, input).await.is_err(), fails);
            adapter.send.clear();
            until(|| freed.upgrade().is_none()).await;
            let engine = Rc::downgrade(&adapter);
            drop((bridge, adapter));
            until(|| engine.upgrade().is_none()).await;
        }
    });
}

/// An observer can cause the next event before it returns.
#[test]
fn an_observer_may_report_from_within() {
    local(async {
        let inner: Rc<RefCell<Option<UserMessageInput>>> = Rc::default();
        let (seen, sending) = (Rc::<RefCell<Vec<_>>>::default(), inner.clone());
        let adapter = Adapter::new(move |_, input| {
            *sending.borrow_mut() = Some(input.clone());
            reply(async move {
                emit(&input, text_event("first")).await?;
                Ok(answer("done"))
            })
        });
        let (texts, again) = (seen.clone(), inner.clone());
        let observe: EventSink = Rc::new(move |event| {
            let EngineStreamEvent::AssistantText(text) = event else { return Promise::resolved(()) };
            texts.borrow_mut().push(text.text.clone());
            if text.text != "first" {
                return Promise::resolved(());
            }
            let input = again.borrow().clone().unwrap();
            emit(&input, text_event("second"))
        });
        let input = TurnInput { on_engine_event: Some(observe), ..message("hello") };
        run(&bridge(ScriptedSessions::of(&unique("nested")), &adapter), input).await.unwrap();
        assert_eq!(*seen.borrow(), ["first", "second"]);
        inner.take();
    });
}

static REQUEST: AsyncLocal<&str> = AsyncLocal::new();

#[test]
fn the_report_of_the_lock_keeps_the_context_of_the_caller() {
    local(async {
        let found = Rc::new(Cell::new(None));
        let noted = found.clone();
        let input = TurnInput {
            // A report that never ends does not delay the turn.
            on_turn_lock_acquired: Some(Rc::new(move |_| {
                noted.set(REQUEST.get().map(|request| *request));
                Box::pin(std::future::pending())
            })),
            ..message("hello")
        };
        let adapter = Adapter::answering("done");
        let bridge = bridge(ScriptedSessions::of(&unique("context")), &adapter);
        REQUEST.scope("request-1", run(&bridge, input)).await.unwrap();
        assert_eq!((found.get(), adapter.send.count()), (Some("request-1"), 1));
    });
}

/// Another surface of the same Bot must see the turns of the first one.
#[test]
fn every_surface_shares_turns_and_locks() {
    local(async {
        let (finish, stored) = (Deferred::new(), Stored::new());
        let adapter = holding(&finish);
        let bridge = bridge(stored.clone(), &adapter);
        let surface = bridge.create_authenticated_surface().unwrap();
        let chat = scope("chat");
        let running = start(&bridge, message_in(&chat, "held"));
        until(|| adapter.send.count() == 1).await;
        let (other, input) = (surface.clone(), message_in(&chat, "next"));
        let next = Promise::start(async move { other.handle_authorized_message(input).await.map(|_| ()) });
        sleep(20).await;
        assert_eq!(adapter.send.count(), 1);
        finish.resolve(());
        running.await.unwrap();
        next.await.unwrap();
        assert_eq!(adapter.texts(), ["held", "next"]);
    });
}
