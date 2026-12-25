//! `tests/bridge-goal-sessions.test.ts` and the bridge part of
//! `tests/core-goal-control-races.test.ts`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_core_api::{BridgeUpdateGoal, BridgeWatchGoal, ConversationScope, CoreBridge, GoalScope, TurnInput};
use tb_engine_api::*;
use tb_js::{AbortController, Deferred, JsError, Promise, Res};
use tb_runtime::EngineBridge;
use tb_state::turn_lock::{BridgeTurnLockOptions, bridge_conversation_lock_id, with_bridge_turn_lock};

use crate::support::*;

struct Fixture {
    scope: ConversationScope,
    stored: Rc<Stored>,
    adapter: Rc<Adapter>,
    bridge: EngineBridge,
}

fn fixture() -> Fixture {
    let (stored, adapter) = (Stored::new(), Adapter::new(|session_id, _| ok(answer_from("continued", &session_id))));
    Fixture { scope: ConversationScope::new(84, unique("goal")), bridge: bridge(stored.clone(), &adapter), stored, adapter }
}

impl Fixture {
    async fn bound(session_id: &str) -> Self {
        let f = fixture();
        f.stored.select(&f.scope, session_id).await;
        f
    }
    async fn session(&self) -> Option<String> {
        self.stored.session(&self.scope).await
    }
    fn message(&self) -> TurnInput {
        message_in(&self.scope, "continue")
    }
    fn goal(&self) -> GoalScope {
        GoalScope { chat_id: self.scope.chat_id, conversation_key: self.scope.conversation_key.clone(), ..GoalScope::default() }
    }
    fn pursuit(&self) -> BridgeWatchGoal {
        BridgeWatchGoal { scope: self.goal(), objective: "test only".to_owned(), ..BridgeWatchGoal::default() }
    }
    fn watch(&self, input: BridgeWatchGoal) -> Promise<ThreadGoalResponse> {
        let bridge = self.bridge.clone();
        Promise::start(async move { bridge.watch_thread_goal(input).await })
    }
    /// The engine announces its session, twice at once, and pursues the goal.
    fn announces(&self, finish: &Deferred<()>) {
        let finish = finish.promise();
        self.adapter.watch_goal.always(move |(session_id, input)| {
            let finish = finish.clone();
            reply(async move {
                let observe = input.on_engine_event.unwrap();
                tokio::try_join!(observe(session_event(&session_id)), observe(session_event(&session_id)))?;
                finish.await?;
                Ok(started(&session_id))
            })
        });
    }
}

fn started(session_id: &str) -> ThreadGoalResponse {
    ThreadGoalResponse { goal: None, session_id: Some(session_id.to_owned()) }
}
fn goal_of(session_id: &str) -> ThreadGoalResponse {
    let goal = ThreadGoal {
        thread_id: session_id.to_owned(),
        objective: "Synthetic objective".to_owned(),
        status: GoalStatus::Paused,
        token_budget: Some(500),
        tokens_used: 42,
        usage_scope: None,
        time_used_seconds: 2.0,
        created_at: 1.0,
        updated_at: 2.0,
    };
    ThreadGoalResponse { goal: Some(goal), session_id: Some(session_id.to_owned()) }
}
fn paused_goal(scope: GoalScope) -> BridgeUpdateGoal {
    BridgeUpdateGoal { scope, status: Some(GoalStatus::Paused), ..BridgeUpdateGoal::default() }
}
/// An engine whose turns wait for `finish`.
fn hold_turns(adapter: &Adapter, finish: &Deferred<()>) {
    let finish = finish.promise();
    adapter.send.always(move |(session_id, _)| {
        let finish = finish.clone();
        reply(async move {
            finish.await?;
            Ok(answer_from("done", &session_id))
        })
    });
}

#[test]
fn bots_with_the_same_conversation_key_do_not_wait_for_each_other() {
    local(async {
        let (a, b, finish) = (fixture(), fixture(), Deferred::new());
        hold_turns(&a.adapter, &finish);
        let running = start(&a.bridge, a.message());
        until(|| a.adapter.send.count() == 1).await;
        run(&b.bridge, a.message()).await.unwrap();
        assert!(b.stored.session(&a.scope).await.is_some());
        assert!(!running.is_settled());
        finish.resolve(());
        running.await.unwrap();
    });
}

#[test]
fn an_implicit_and_an_explicit_topic_share_one_lock() {
    let lock = |topic, key| bridge_conversation_lock_id(-84, topic, key, None);
    assert_eq!(lock(None, None), lock(None, Some("chat:-84")));
    assert_eq!(lock(Some(5), None), lock(Some(5), Some("chat:-84:topic:5")));
    assert_ne!(lock(None, None), lock(Some(5), None));
}

#[test]
fn a_goal_cancelled_while_it_waits_never_reaches_the_engine() {
    local(async {
        let (f, release, stop) = (fixture(), Deferred::new(), AbortController::new());
        f.adapter.watch_goal.always(|_| fail("must not start"));
        let held_until = release.promise();
        let held = Promise::start(with_bridge_turn_lock(&f.stored.lock_id(&f.scope).await, move || held_until, BridgeTurnLockOptions::default()));
        let watching = f.watch(BridgeWatchGoal { abort_signal: Some(stop.signal()), ..f.pursuit() });
        sleep(20).await;
        stop.abort();
        release.resolve(());
        held.await.unwrap();
        assert_eq!(watching.await.unwrap_err().name(), "AbortError");
        assert_eq!((f.adapter.watch_goal.count(), f.session().await), (0, None));
    });
}

#[test]
fn a_reset_waits_for_the_turn_that_still_binds() {
    local(async {
        let (f, finish) = (fixture(), Deferred::new());
        hold_turns(&f.adapter, &finish);
        let message = start(&f.bridge, f.message());
        until(|| f.adapter.send.count() == 1).await;
        let reset = f.stored.command(&f.scope, None).await;
        sleep(30).await;
        assert!(!reset.is_settled());
        finish.resolve(());
        message.await.unwrap();
        reset.await.unwrap();
        assert_eq!(f.session().await, None);
    });
}

#[test]
fn a_new_goal_binds_its_session_before_the_next_message_starts() {
    local(async {
        let (f, finish, waits) = (fixture(), Deferred::new(), Rc::new(Cell::new(0)));
        let held = finish.promise();
        f.adapter.set_goal.always(move |(session_id, _)| {
            let held = held.clone();
            reply(async move {
                held.await?;
                Ok(started(&session_id))
            })
        });
        let (bridge, goal) = (f.bridge.clone(), f.goal());
        let setting = Promise::start(async move { bridge.set_thread_goal(goal, "test only", None).await });
        until(|| f.adapter.set_goal.count() == 1).await;
        let waited = waits.clone();
        let input = TurnInput {
            turn_lock_wait_notify_after_ms: Some(0),
            on_turn_lock_wait: Some(Rc::new(move |_| {
                waited.set(waited.get() + 1);
                ok(())
            })),
            ..f.message()
        };
        let message = start(&f.bridge, input);
        until(|| waits.get() == 1).await;
        assert_eq!(f.adapter.send.count(), 0);
        finish.resolve(());
        // The session is the bridge's business, not the caller's.
        assert_eq!(setting.await.unwrap(), ThreadGoalResponse::default());
        message.await.unwrap();
        let native = f.adapter.set_goal.last().0;
        assert_eq!((f.adapter.sessions(), f.session().await), (vec![native.clone()], Some(native)));
    });
}

#[test]
fn a_running_goal_publishes_its_session_and_frees_the_conversation() {
    local(async {
        let (f, finish) = (fixture(), Deferred::new());
        f.announces(&finish);
        let watching = f.watch(f.pursuit());
        until(|| !f.stored.bound.borrow().is_empty()).await;
        let native = f.adapter.watch_goal.last().0;
        run(&f.bridge, f.message()).await.unwrap();
        assert_eq!((f.adapter.sessions(), f.session().await), (vec![native.clone()], Some(native.clone())));
        // Once by the goal, once by the answer of the turn.
        assert_eq!(*f.stored.bound.borrow(), [native.clone(), native.clone()]);
        assert!(!watching.is_settled());
        finish.resolve(());
        assert_eq!(watching.await.unwrap(), started(&native));
    });
}

#[test]
fn a_goal_that_ends_does_not_undo_a_later_selection() {
    local(async {
        for selected in [None, Some(unique("replacement"))] {
            let (f, finish) = (fixture(), Deferred::new());
            f.announces(&finish);
            f.adapter.clear_goal.always(|(session_id, _)| ok((true, Some(session_id))));
            let watching = f.watch(f.pursuit());
            until(|| !f.stored.bound.borrow().is_empty()).await;
            f.stored.command(&f.scope, selected.as_deref()).await.await.unwrap();
            finish.resolve(());
            let native = watching.await.unwrap().session_id;
            assert!(native.is_some());
            assert!(f.bridge.clear_thread_goal(GoalScope { session_id: native.clone(), ..f.goal() }, false).await.unwrap());
            let (cleared, input) = f.adapter.clear_goal.last();
            assert_eq!((Some(cleared), input.is_current_session.is_none()), (native, true));
            assert_eq!(f.session().await, selected);
        }
    });
}

#[test]
fn a_reset_waits_until_the_new_goal_has_published() {
    local(async {
        let (f, publish, finish) = (fixture(), Deferred::<()>::new(), Deferred::<()>::new());
        let (publishing, finishing) = (publish.promise(), finish.promise());
        f.adapter.watch_goal.always(move |(session_id, input)| {
            let (publishing, finishing) = (publishing.clone(), finishing.clone());
            reply(async move {
                publishing.await?;
                input.on_engine_event.unwrap()(session_event(&session_id)).await?;
                finishing.await?;
                Ok(started(&session_id))
            })
        });
        let watching = f.watch(f.pursuit());
        until(|| f.adapter.watch_goal.count() == 1).await;
        let reset = f.stored.command(&f.scope, None).await;
        publish.resolve(());
        reset.await.unwrap();
        finish.resolve(());
        watching.await.unwrap();
        assert_eq!(f.stored.bound.borrow().len(), 1);
        assert_eq!(f.session().await, None);
    });
}

/// Own case: the goal ends, or fails, before it confirmed any session.
#[test]
fn the_last_answer_confirms_the_session_and_every_end_frees_the_conversation() {
    local(async {
        let f = fixture();
        f.adapter.watch_goal.once(|_| fail("native startup failed"));
        f.adapter.watch_goal.once(|_| ok(ThreadGoalResponse::default()));
        f.adapter.watch_goal.once(|(session_id, _)| ok(started(&session_id)));
        assert_eq!(f.watch(f.pursuit()).await.unwrap_err().message(), "native startup failed");
        assert_eq!(f.session().await, None);
        assert_eq!(f.watch(f.pursuit()).await.unwrap(), ThreadGoalResponse::default());
        assert_eq!(f.session().await, None);
        run(&f.bridge, f.message()).await.unwrap();
        f.stored.command(&f.scope, None).await.await.unwrap();
        let native = f.watch(f.pursuit()).await.unwrap().session_id;
        assert_eq!(f.session().await, native);
        assert!(native.is_some());
    });
}

/// Another request begins a history change while the caller's check runs.
#[test]
fn no_goal_starts_or_changes_during_a_history_change() {
    local(async {
        let (native, release) = (unique("native"), Deferred::new());
        let f = Rc::new(Fixture::bound(&native).await);
        f.adapter.update_goal.always(|_| fail("must not be called"));
        f.adapter.watch_goal.always(|_| fail("must not be called"));
        let (other, change) = (f.clone(), release.clone());
        let is_current_session: IsCurrentSession = Rc::new(move || {
            let (f, release) = (other.clone(), change.clone());
            reply(async move {
                change_history(&f.bridge, &f.adapter, &f.scope, &release).await;
                Ok(true)
            })
        });
        let error = f.bridge.update_thread_goal(paused_goal(GoalScope { is_current_session: Some(is_current_session), ..f.goal() })).await.unwrap_err();
        assert_eq!(error.message(), "Goal session binding changed");
        release.resolve(());

        // A new goal holds its conversation, so the change comes from another
        // conversation that owns the native session by now. It is another session:
        // the first one is held until its change is stored.
        let native = unique("native");
        let f = Rc::new(Fixture::bound(&native).await);
        let release = Deferred::new();
        f.adapter.watch_goal.always(|_| fail("must not be called"));
        let (other, change) = (f.clone(), release.clone());
        let is_current_session: IsCurrentSession = Rc::new(move || {
            let (f, release, native) = (other.clone(), change.clone(), native.clone());
            reply(async move {
                f.stored.select(&f.scope, &unique("next")).await;
                let owner = ConversationScope::new(84, unique("owner"));
                f.stored.select(&owner, &native).await;
                change_history(&f.bridge, &f.adapter, &owner, &release).await;
                Ok(true)
            })
        });
        let input = BridgeWatchGoal { scope: GoalScope { is_current_session: Some(is_current_session), ..f.goal() }, ..f.pursuit() };
        assert_eq!(f.watch(input).await.unwrap_err().message(), errors::history_busy().message());
        release.resolve(());
    });
}

#[test]
fn a_stale_recovery_leaves_the_newly_bound_session_alone() {
    local(async {
        let replacement = unique("replacement");
        let f = Fixture::bound(&replacement).await;
        f.adapter.update_goal.always(|(session_id, _)| ok(goal_of(&session_id)));
        let stale = GoalScope { session_id: Some(unique("old")), ..f.goal() };
        let input = BridgeUpdateGoal { automatic: true, ..paused_goal(stale) };
        assert_eq!(f.bridge.update_thread_goal(input).await.unwrap(), ThreadGoalResponse::default());
        assert_eq!((f.adapter.update_goal.count(), f.session().await), (0, Some(replacement)));
    });
}

#[test]
fn a_late_answer_about_a_goal_does_not_bind_its_session() {
    local(async {
        let (old, replacement) = (unique("old"), unique("replacement"));
        let f = Rc::new(Fixture::bound(&old).await);
        let (other, next) = (f.clone(), replacement.clone());
        f.adapter.get_goal.always(move |session_id| {
            let (f, next) = (other.clone(), next.clone());
            reply(async move {
                f.stored.select(&f.scope, &next).await;
                Ok(goal_of(&session_id))
            })
        });
        let read = f.bridge.get_thread_goal(f.goal()).await.unwrap();
        assert_eq!((read.goal.unwrap().thread_id, read.session_id), (old, None));
        assert_eq!(f.session().await, Some(replacement));
        assert!(f.stored.bound.borrow().is_empty());
    });
}

#[test]
fn the_engine_can_check_the_binding_right_before_it_changes_a_goal() {
    local(async {
        for operation in ["update", "resume", "clear"] {
            let replacement = unique("replacement");
            let f = Rc::new(Fixture::bound(&unique("old")).await);
            let checks: Rc<RefCell<Vec<bool>>> = Rc::default();
            // The adapter finished its own start; meanwhile another request
            // selected a different session and applied it completely.
            let (other, next, seen) = (f.clone(), replacement.clone(), checks.clone());
            let at_mutation = Rc::new(move |check: Option<IsCurrentSession>| {
                let (f, next, seen) = (other.clone(), next.clone(), seen.clone());
                reply(async move {
                    f.stored.select(&f.scope, &next).await;
                    let current = check.unwrap()().await?;
                    seen.borrow_mut().push(current);
                    Ok(())
                })
            });
            let caller: IsCurrentSession = Rc::new(|| ok(true));
            let scope = GoalScope { is_current_session: Some(caller), ..f.goal() };
            let fence = at_mutation.clone();
            f.adapter.update_goal.always(move |(_, input)| Box::pin(finish_with(fence(input.is_current_session), ThreadGoalResponse::default())));
            let fence = at_mutation.clone();
            f.adapter.watch_goal.always(move |(_, input)| Box::pin(finish_with(fence(input.is_current_session), ThreadGoalResponse::default())));
            f.adapter.clear_goal.always(move |(_, input)| Box::pin(finish_with(at_mutation(input.is_current_session), (false, None))));
            match operation {
                "update" => drop(f.bridge.update_thread_goal(paused_goal(scope)).await.unwrap()),
                "resume" => drop(f.watch(BridgeWatchGoal { scope, mode: Some(GoalWatchMode::Resume), ..f.pursuit() }).await.unwrap()),
                _ => assert!(!f.bridge.clear_thread_goal(scope, false).await.unwrap()),
            }
            assert_eq!(*checks.borrow(), [false], "{operation}");
            assert_eq!(f.session().await, Some(replacement));
        }
    });
}

async fn finish_with<T>(work: Reply<()>, value: T) -> Res<T> {
    work.await.map(|()| value)
}

#[test]
fn an_existing_goal_goes_on_beside_an_ordinary_turn() {
    local(async {
        for mode in [GoalWatchMode::Resume, GoalWatchMode::Observe] {
            let native = unique("native");
            let (f, finish_turn, finish_goal) = (Fixture::bound(&native).await, Deferred::new(), Deferred::new());
            hold_turns(&f.adapter, &finish_turn);
            f.announces(&finish_goal);
            let turn = start(&f.bridge, f.message());
            until(|| f.adapter.send.count() == 1).await;
            let watching = f.watch(BridgeWatchGoal { mode: Some(mode), ..f.pursuit() });
            until(|| f.adapter.watch_goal.count() == 1).await;
            assert!(!turn.is_settled());
            let (session_id, input) = f.adapter.watch_goal.last();
            assert_eq!((&session_id, input.mode), (&native, Some(mode)));
            assert!(f.stored.bound.borrow().is_empty());
            finish_goal.resolve(());
            watching.await.unwrap();
            assert_eq!(f.session().await, Some(native));
            finish_turn.resolve(());
            turn.await.unwrap();
        }
    });
}

#[test]
fn goals_need_an_engine_that_has_them() {
    local(async {
        let f = fixture();
        let missing = "Structured goal API is not available for this runtime";
        let message = |error: JsError| error.message().to_owned();
        assert_eq!(message(f.bridge.get_thread_goal(f.goal()).await.unwrap_err()), missing);
        assert_eq!(message(f.bridge.set_thread_goal(f.goal(), "test only", None).await.unwrap_err()), missing);
        assert_eq!(message(f.watch(f.pursuit()).await.unwrap_err()), missing);
        assert_eq!(message(f.bridge.clear_thread_goal(f.goal(), false).await.unwrap_err()), missing);
        assert_eq!(message(f.bridge.update_thread_goal(paused_goal(f.goal())).await.unwrap_err()), "Native goal controls are not available for this runtime");
    });
}
