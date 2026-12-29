//! `tests/bridge-shared-session.test.ts`: two conversations of the App on one
//! native session ("use this session"). Their turns run one after the other,
//! and only the conversation whose turn holds the session may write into it.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_core_api::{BridgeSteer, ControlScope, ConversationScope, CoreBridge, RestartInput, RestartResult, TurnInput};
use tb_engine_api::*;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, json};
use tb_runtime::EngineBridge;

use crate::support::*;

struct Shared {
    a: ConversationScope,
    b: ConversationScope,
    stored: Rc<Stored>,
    adapter: Rc<Adapter>,
    bridge: EngineBridge,
}

impl Shared {
    fn new(adapter: Rc<Adapter>) -> Self {
        let stored = Stored::new();
        let scope = |name| ConversationScope::new(84, unique(name));
        Self { a: scope("lark:gw_A"), b: scope("lark:gw_B"), bridge: bridge(stored.clone(), &adapter), stored, adapter }
    }
    /// Both conversations are bound to the answered session.
    async fn bound(adapter: Rc<Adapter>) -> (Self, String) {
        let (f, session) = (Self::new(adapter), unique("shared"));
        f.stored.select(&f.a, &session).await;
        f.stored.select(&f.b, &session).await;
        (f, session)
    }
    fn turn(&self, scope: &ConversationScope, text: &str) -> Promise<AdapterResponse> {
        start(&self.bridge, message_in(scope, text))
    }
    async fn steers(&self, scope: &ConversationScope) -> bool {
        self.bridge.steers_in_flight_sends(84, key(scope)).await.unwrap()
    }
    async fn cancel_input(&self, scope: &ConversationScope) -> NativeInputControlResult {
        let control = ControlScope { chat_id: 84, conversation_key: key(scope).to_owned(), is_current_session: None };
        self.bridge.control_native_input(control, "input", NativeInputAction::Cancel).await.unwrap()
    }
}

fn key(scope: &ConversationScope) -> &str {
    scope.conversation_key.as_deref().unwrap()
}
fn steer(scope: &ConversationScope, text: &str) -> BridgeSteer {
    BridgeSteer {
        goal: false,
        media: Vec::new(),
        scope: scope.clone(),
        text: text.to_owned(),
        is_current_turn: None,
        throw_on_error: true,
        on_outcome: None,
        native_input: None,
    }
}

/// Turns end when `finish` is resolved for their text; the engine steers.
#[derive(Clone, Default)]
struct Turns(Rc<RefCell<Vec<(String, Deferred<()>)>>>);

impl Turns {
    fn adapter(&self) -> Rc<Adapter> {
        let turns = self.clone();
        let adapter = Adapter::new(move |session_id, input| {
            let finish = Deferred::new();
            turns.0.borrow_mut().push((input.text.clone(), finish.clone()));
            reply(async move {
                finish.promise().await?;
                Ok(answer_from(&format!("{} done", input.text), &session_id))
            })
        });
        adapter.steer.always(|_| ok(true));
        adapter
            .control_input
            .always(|_| ok(NativeInputControlResult { outcome: ControlOutcome::Accepted, result: Some("cancelled".to_owned()), reason: None }));
        adapter.steers_in_flight.set(true);
        adapter.session_steering.set(Some(true));
        adapter.capability.set(Some(NativeInputCapability { send_now: true, cancel: true, model_receipt: true }));
        adapter
    }
    fn running(&self) -> Vec<String> {
        self.0.borrow().iter().filter(|(_, finish)| !finish.is_settled()).map(|(text, _)| text.clone()).collect()
    }
    async fn started(&self, text: &str) {
        until(|| self.running() == [text]).await;
    }
    fn finish(&self) {
        for (_, finish) in self.0.borrow().iter() {
            finish.resolve(());
        }
    }
}

#[test]
fn input_reaches_only_the_turn_of_its_own_conversation() {
    local(async {
        let turns = Turns::default();
        let (f, session) = Shared::bound(turns.adapter()).await;
        let turn_a = f.turn(&f.a, "A long task");
        turns.started("A long task").await;
        let turn_b = f.turn(&f.b, "B first");
        sleep(50).await;
        assert_eq!((turn_b.is_settled(), turns.running()), (false, vec!["A long task".to_owned()]));

        // B is not offered to write into the running turn; it goes to its queue.
        assert!(!f.steers(&f.b).await && !f.bridge.session_steer_ready(84, key(&f.b)).await.unwrap());
        assert_eq!(f.bridge.native_input_capability(84, key(&f.b)).await.unwrap(), None);
        let error = f.bridge.steer_active_turn(steer(&f.b, "B follow-up")).await.unwrap_err();
        assert_eq!((error.name(), error.get_str("reason").as_deref()), ("EngineSteeringRejectedError", Some("queued")));
        assert!(!f.bridge.steer_active_turn(BridgeSteer { throw_on_error: false, ..steer(&f.b, "B quiet") }).await.unwrap());
        assert_eq!(f.cancel_input(&f.b).await.reason.as_deref(), Some("stale"));
        assert_eq!((f.adapter.steer.count(), f.adapter.control_input.count()), (0, 0));

        // A still owns its turn.
        assert!(f.steers(&f.a).await && f.bridge.session_steer_ready(84, key(&f.a)).await.unwrap());
        assert!(f.bridge.native_input_capability(84, key(&f.a)).await.unwrap().is_some());
        assert!(f.bridge.steer_active_turn(steer(&f.a, "A follow-up")).await.unwrap());
        assert_eq!(f.cancel_input(&f.a).await.outcome, ControlOutcome::Accepted);
        let (steered, input) = f.adapter.steer.last();
        assert_eq!((steered, input.text.as_str(), input.throw_on_error), (session.clone(), "A follow-up", true));
        assert_eq!(f.adapter.control_input.last(), (session, "input".to_owned(), NativeInputAction::Cancel));

        // Then the roles are reversed.
        turns.finish();
        assert_eq!(turn_a.await.unwrap().text, "A long task done");
        turns.started("B first").await;
        assert_eq!((f.steers(&f.b).await, f.steers(&f.a).await), (true, false));
        assert_eq!(f.bridge.steer_active_turn(steer(&f.a, "A late")).await.unwrap_err().get_str("reason").as_deref(), Some("queued"));
        assert!(f.bridge.steer_active_turn(steer(&f.b, "B follow-up")).await.unwrap());
        turns.finish();
        assert_eq!(turn_b.await.unwrap().text, "B first done");
        // Nothing stays owned.
        assert!(f.steers(&f.a).await && f.steers(&f.b).await);
        assert_eq!(f.cancel_input(&f.b).await.outcome, ControlOutcome::Accepted);
    });
}

/// A's first turn holds the lock of its provisional ID while the engine has
/// confirmed the native ID it is bound to. B, bound to that native ID, holds a
/// different lock.
struct Provisional {
    f: Shared,
    turns: Turns,
    native: String,
    turn_a: Promise<AdapterResponse>,
}

async fn provisional_first_turn() -> Provisional {
    let (turns, native) = (Turns::default(), unique("native"));
    let f = Shared::new(turns.adapter());
    let (id, finish) = (native.clone(), Deferred::new());
    turns.0.borrow_mut().push(("A first turn".to_owned(), finish.clone()));
    f.adapter.send.once(move |(_, input)| {
        let (id, finish) = (id.clone(), finish.promise());
        reply(async move {
            emit(&input, session_event(&id)).await?;
            finish.await?;
            Ok(answer_from("A done", &id))
        })
    });
    let turn_a = f.turn(&f.a, "A first turn");
    until(|| !f.stored.bound.borrow().is_empty()).await;
    f.stored.select(&f.b, &native).await;
    Provisional { f, turns, native, turn_a }
}

#[test]
fn a_message_waits_for_a_first_turn_that_was_confirmed_as_its_session() {
    local(async {
        let Provisional { f, turns, native, turn_a } = provisional_first_turn().await;
        assert_eq!((f.steers(&f.a).await, f.steers(&f.b).await), (true, false));
        let waits: Rc<RefCell<Vec<_>>> = Rc::default();
        let noted = waits.clone();
        let input = TurnInput {
            turn_lock_wait_notify_after_ms: Some(0),
            on_turn_lock_wait: Some(Rc::new(move |event| {
                noted.borrow_mut().push(event);
                ok(())
            })),
            ..message_in(&f.b, "B first message")
        };
        // The App talks to a second surface; both share who owns the turn.
        let surface = f.bridge.authenticated();
        let turn_b = start(&surface, input);
        until(|| waits.borrow().len() == 1).await;
        let wait = waits.borrow()[0].clone();
        assert_eq!((wait.session_id.as_str(), wait.reason.as_str()), (native.as_str(), "in_process_queue"));
        assert_eq!(turns.running(), ["A first turn"]);
        assert_eq!((f.steers(&f.a).await, f.steers(&f.b).await), (true, false));
        turns.finish();
        assert_eq!(turn_a.await.unwrap().text, "A done");
        turns.started("B first message").await;
        assert!(surface.steers_in_flight_sends(84, key(&f.b)).await.unwrap());
        assert_eq!((f.steers(&f.a).await, f.steers(&f.b).await), (false, true));
        turns.finish();
        assert_eq!(turn_b.await.unwrap().text, "B first message done");
        assert_eq!(f.adapter.sessions()[1..], [native]);
        assert!(f.steers(&f.a).await);
    });
}

#[test]
fn a_failing_wait_notice_harms_neither_turn() {
    local(async {
        let Provisional { f, turns, turn_a, .. } = provisional_first_turn().await;
        let told = Rc::new(Cell::new(false));
        let telling = told.clone();
        let input = TurnInput {
            turn_lock_wait_notify_after_ms: Some(0),
            on_turn_lock_wait: Some(Rc::new(move |_| {
                telling.set(true);
                fail("notice failed")
            })),
            ..message_in(&f.b, "B first message")
        };
        let turn_b = start(&f.bridge, input);
        until(|| told.get()).await;
        sleep(10).await;
        assert_eq!(turns.running(), ["A first turn"]);
        turns.finish();
        turn_a.await.unwrap();
        turns.started("B first message").await;
        turns.finish();
        turn_b.await.unwrap();
    });
}

#[test]
fn cancelling_the_wait_leaves_the_other_turn_and_no_trace() {
    local(async {
        let Provisional { f, turns, turn_a, .. } = provisional_first_turn().await;
        let (stop, waited) = (AbortController::new(), Rc::new(Cell::new(0)));
        let counted = waited.clone();
        let input = TurnInput {
            abort_signal: Some(stop.signal()),
            turn_lock_wait_notify_after_ms: Some(40),
            on_turn_lock_wait: Some(Rc::new(move |_| {
                counted.set(counted.get() + 1);
                ok(())
            })),
            ..message_in(&f.b, "B first message")
        };
        let turn_b = start(&f.bridge, input);
        sleep(20).await;
        stop.abort_with(JsError::new("B stopped"));
        assert_eq!(turn_b.await.unwrap_err().message(), "B stopped");
        sleep(80).await;
        assert_eq!(waited.get(), 0, "no notice about a wait that is over");
        assert!(f.bridge.steer_active_turn(steer(&f.a, "A follow-up")).await.unwrap());
        assert_eq!(turns.running(), ["A first turn"]);
        turns.finish();
        turn_a.await.unwrap();
        let again = f.turn(&f.b, "B again");
        turns.started("B again").await;
        turns.finish();
        again.await.unwrap();
    });
}

#[test]
fn a_session_reported_after_the_turn_is_not_owned() {
    local(async {
        let f = Shared::new(Adapter::answering("done"));
        f.adapter.steer.always(|_| ok(true));
        let late = unique("late");
        f.stored.select(&f.a, &unique("first")).await;
        f.stored.select(&f.b, &late).await;
        run(&f.bridge, message_in(&f.a, "A")).await.unwrap();
        // A background task of A's finished turn reports a session later.
        emit(&f.adapter.sent(0), session_event(&late)).await.unwrap();
        assert!(f.bridge.steer_active_turn(steer(&f.b, "B")).await.unwrap());
        assert_eq!(f.adapter.steer.last().0, late);
    });
}

type Restarted = (Rc<RefCell<Vec<Vec<EngineTask>>>>, Rc<Cell<usize>>);

/// Answers `confirm` as told, and notes what was asked and stopped.
fn restart(scope: &ConversationScope, signal: AbortSignal, confirm: impl Fn(usize) -> Reply<bool> + 'static) -> (RestartInput, Restarted) {
    let (asked, stopping) = Restarted::default();
    let (seen, stops) = (asked.clone(), stopping.clone());
    let input = RestartInput {
        scope: scope.clone(),
        signal,
        is_current_binding: Rc::new(|| ok(true)),
        confirm: Rc::new(move |tasks| {
            seen.borrow_mut().push(tasks);
            confirm(seen.borrow().len())
        }),
        on_stopping: Rc::new(move || {
            stops.set(stops.get() + 1);
            ok(())
        }),
    };
    (input, (asked, stopping))
}
fn background(id: &str) -> EngineTask {
    serde_json::from_value(
        json!({ "id": id, "label": "Draft review", "kind": "subagent", "mode": "background", "status": "running", "canStop": true, "updatedAt": 1 }),
    )
    .unwrap()
}
/// The engine asks before it stops its worker, and then closes it.
fn closes(adapter: &Adapter) {
    adapter.restart.always(|(_, options)| {
        reply(async move {
            Ok(match options.before_stop {
                Some(before_stop) if !before_stop().await? => RestartOutcome::Busy,
                _ => RestartOutcome::Closed,
            })
        })
    });
}

#[test]
fn never_restarts_a_process_that_two_conversations_use() {
    local(async {
        let turns = Turns::default();
        let (f, _) = Shared::bound(turns.adapter()).await;
        closes(&f.adapter);
        let turn = f.turn(&f.a, "Keep running");
        turns.started("Keep running").await;
        let (input, (asked, stopping)) = restart(&f.b, AbortController::new().signal(), |_| ok(true));
        assert_eq!(f.bridge.authenticated().restart_conversation_session(input).await.unwrap(), RestartResult::SharedSession);
        assert_eq!((f.adapter.restart.count(), stopping.get(), asked.borrow().len()), (0, 0, 0));
        turns.finish();
        turn.await.unwrap();
    });
}

#[test]
fn a_restart_ends_when_another_session_was_selected_meanwhile() {
    local(async {
        // While the question is open …
        let f = Rc::new(Shared::new(Rc::default()));
        f.stored.select(&f.a, &unique("restart")).await;
        closes(&f.adapter);
        f.adapter.tasks.always(|_| ok(TaskSnapshot { supported: true, tasks: vec![background("draft")], ..TaskSnapshot::default() }));
        let other = f.clone();
        let (input, (asked, stopping)) = restart(&f.a, AbortController::new().signal(), move |_| {
            let f = other.clone();
            reply(async move {
                f.stored.select(&f.a, &unique("new")).await;
                Ok(true)
            })
        });
        assert_eq!(f.bridge.restart_conversation_session(input).await.unwrap(), RestartResult::BindingChanged);
        assert_eq!((asked.borrow().len(), f.adapter.restart.count(), stopping.get()), (1, 0, 0));
        // … and while the engine lists what would stop.
        let f = Rc::new(Shared::new(Rc::default()));
        f.stored.select(&f.a, &unique("restart")).await;
        closes(&f.adapter);
        let other = f.clone();
        f.adapter.restart_tasks.always(move |_| {
            let f = other.clone();
            reply(async move {
                f.stored.select(&f.a, &unique("new")).await;
                Ok(Vec::new())
            })
        });
        let (input, (_, stopping)) = restart(&f.a, AbortController::new().signal(), |_| ok(true));
        assert_eq!(f.bridge.restart_conversation_session(input).await.unwrap(), RestartResult::BindingChanged);
        assert_eq!((f.adapter.restart.count(), stopping.get()), (0, 0));
    });
}

#[test]
fn asks_about_an_active_swarm_before_a_restart() {
    local(async {
        let f = Shared::new(Rc::default());
        let session = unique("restart");
        f.stored.select(&f.a, &session).await;
        closes(&f.adapter);
        let member = EngineTask { status: TaskStatus::Unknown, can_stop: false, swarm_state: Some("waiting".to_owned()), ..background("member") };
        let swarm = json!({ "active": true, "title": "Release swarm", "source": "acp", "members": [], "posts": [], "updatedAt": 1 });
        f.adapter
            .tasks
            .always(move |_| ok(TaskSnapshot { supported: true, tasks: vec![member.clone()], swarm: Some(swarm.clone()), ..TaskSnapshot::default() }));
        let (input, (asked, stopping)) = restart(&f.a, AbortController::new().signal(), |_| ok(false));
        assert_eq!(f.bridge.restart_conversation_session(input).await.unwrap(), RestartResult::Cancelled);
        assert_eq!((f.adapter.restart.count(), stopping.get(), asked.borrow().len()), (0, 0, 1));
        let expected = EngineTask { label: "Release swarm".to_owned(), can_stop: false, ..background(&format!("swarm:{session}")) };
        assert_eq!(asked.borrow()[0], [expected]);
    });
}

/// Own case: only work that was shown may be stopped.
#[test]
fn asks_again_about_work_that_began_during_the_question() {
    local(async {
        let f = Shared::new(Rc::default());
        let session = unique("restart");
        f.stored.select(&f.a, &session).await;
        closes(&f.adapter);
        let foreground = EngineTask { mode: "foreground".to_owned(), ..background("shown elsewhere") };
        let finished = EngineTask { status: TaskStatus::Done, ..background("finished") };
        let first = vec![background("first"), foreground, finished];
        f.adapter.restart_tasks.once(move |_| ok(first.clone()));
        f.adapter.restart_tasks.always(|_| ok(vec![background("first"), background("second")]));
        let (input, (asked, stopping)) = restart(&f.a, AbortController::new().signal(), |_| ok(true));
        assert_eq!(f.bridge.restart_conversation_session(input).await.unwrap(), RestartResult::Closed);
        assert_eq!(*asked.borrow(), [vec![background("first")], vec![background("first"), background("second")]]);
        assert_eq!((stopping.get(), f.adapter.restart.count()), (1, 1));
        let (stopped, options) = f.adapter.restart.last();
        assert_eq!((stopped, options.confirmed_task_ids), (session, Some(["first", "second"].map(str::to_owned).into())));
        // A worker that is already on its way out is only waited for.
        *f.adapter.restart_pending.borrow_mut() = Some(Promise::resolved(()));
        let (input, (_, stopping)) = restart(&f.a, AbortController::new().signal(), |_| ok(true));
        assert_eq!(f.bridge.restart_conversation_session(input).await.unwrap(), RestartResult::Closed);
        assert_eq!((stopping.get(), f.adapter.restart.last().1.before_stop.is_none()), (0, true));
    });
}

/// Own case: a restart while the next turn is already queued.
#[test]
fn a_queued_turn_starts_when_the_restart_is_over() {
    local(async {
        let f = Shared::new(Adapter::answering("done"));
        f.stored.select(&f.a, &unique("restart")).await;
        f.adapter.steer.always(|_| ok(true));
        closes(&f.adapter);
        f.adapter.restart_tasks.always(|_| ok(vec![background("draft")]));
        let decision = Deferred::new();
        let confirmed = decision.promise();
        let (input, (asked, _)) = restart(&f.a, AbortController::new().signal(), move |_| reply(confirmed.clone()));
        let bridge = f.bridge.clone();
        let restarting = Promise::start(async move { bridge.restart_conversation_session(input).await });
        until(|| !asked.borrow().is_empty()).await;
        let stop = AbortController::new();
        let stopped = start(&f.bridge, TurnInput { abort_signal: Some(stop.signal()), ..message_in(&f.a, "stopped") });
        sleep(30).await;
        assert_eq!(f.adapter.send.count(), 0);
        assert!(!f.bridge.can_start_queued_turn(84, key(&f.a)).await.unwrap());
        assert_eq!(f.bridge.steer_active_turn(steer(&f.a, "now")).await.unwrap_err().get_str("reason").as_deref(), Some("queued"));
        let (second, _) = restart(&f.a, AbortController::new().signal(), |_| ok(true));
        assert_eq!(f.bridge.restart_conversation_session(second).await.unwrap(), RestartResult::Busy);
        stop.abort();
        assert_eq!(stopped.await.unwrap_err().name(), "AbortError");
        let queued = f.turn(&f.a, "queued");
        sleep(30).await;
        assert_eq!(f.adapter.send.count(), 0);
        decision.resolve(true);
        assert_eq!(restarting.await.unwrap(), RestartResult::Closed);
        queued.await.unwrap();
        assert_eq!(f.adapter.texts(), ["queued"]);
        assert!(f.bridge.can_start_queued_turn(84, key(&f.a)).await.unwrap());
    });
}

/// Own case: a caller that stops waiting must not leave the session reserved.
#[test]
fn an_abandoned_restart_frees_the_session() {
    local(async {
        let f = Shared::new(Adapter::answering("done"));
        f.stored.select(&f.a, &unique("restart")).await;
        closes(&f.adapter);
        f.adapter.restart_tasks.always(|_| ok(vec![background("draft")]));
        let (input, (asked, _)) = restart(&f.a, AbortController::new().signal(), |_| Box::pin(std::future::pending()));
        tokio::select! {
            _ = f.bridge.restart_conversation_session(input) => unreachable!(),
            () = until(|| !asked.borrow().is_empty()) => {}
        }
        run(&f.bridge, message_in(&f.a, "next")).await.unwrap();
        assert!(f.bridge.can_start_queued_turn(84, key(&f.a)).await.unwrap());
    });
}
