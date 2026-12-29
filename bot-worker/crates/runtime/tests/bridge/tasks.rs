//! The bridge cases of `tests/gateway-engine-tasks.test.ts` and
//! `tests/gateway-steering.test.ts`: a control never reaches a session that
//! was selected while the control was being checked.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_core_api::{BridgeSteer, ControlScope, ConversationScope, CoreBridge};
use tb_engine_api::*;
use tb_js::Deferred;
use tb_runtime::EngineBridge;

use crate::support::*;

const KEY: &str = "lark:chat";

fn accepted() -> TaskControlResult {
    TaskControlResult { outcome: ControlOutcome::Accepted, reason: None }
}
fn stale() -> TaskControlResult {
    TaskControlResult { outcome: ControlOutcome::Rejected, reason: Some("stale".to_owned()) }
}
/// An engine that accepts every control.
fn willing() -> Rc<Adapter> {
    let adapter = Rc::new(Adapter::default());
    adapter.steer.always(|_| ok(true));
    adapter.control_input.always(|_| ok(NativeInputControlResult { outcome: ControlOutcome::Accepted, result: None, reason: None }));
    adapter.stop_task.always(|_| ok(accepted()));
    adapter.recover.always(|_| ok(accepted()));
    adapter
}
fn steer(text: &str) -> BridgeSteer {
    BridgeSteer { scope: ConversationScope::new(1, KEY), text: text.to_owned(), throw_on_error: true, ..BridgeSteer::default() }
}

struct Fixture {
    session: Rc<RefCell<String>>,
    sessions: Rc<ScriptedSessions>,
    adapter: Rc<Adapter>,
    bridge: EngineBridge,
}

/// Every lookup answers the session that is selected at that moment.
fn fixture() -> Fixture {
    let (session, sessions, adapter) = (Rc::new(RefCell::new(unique("source"))), ScriptedSessions::of("unused"), willing());
    let selected = session.clone();
    sessions.existing.always(move |_| ok(Some(selected.borrow().clone())));
    Fixture { session, bridge: bridge(sessions.clone(), &adapter), sessions, adapter }
}

impl Fixture {
    /// A check of the caller during which another session is selected.
    fn overtaken(&self) -> ControlScope {
        let session = self.session.clone();
        let is_current_session: IsCurrentSession = Rc::new(move || {
            *session.borrow_mut() = unique("replacement");
            ok(true)
        });
        ControlScope { is_current_session: Some(is_current_session), ..control() }
    }
    fn untouched(&self) {
        let adapter = &self.adapter;
        assert_eq!([adapter.steer.count(), adapter.control_input.count(), adapter.stop_task.count(), adapter.recover.count()], [0; 4]);
        assert_eq!(self.sessions.create.count(), 0);
    }
}
fn control() -> ControlScope {
    ControlScope { chat_id: 1, conversation_key: KEY.to_owned(), is_current_session: None }
}

#[test]
fn sends_into_a_running_turn_only_when_the_native_worker_offers_it() {
    local(async {
        let f = fixture();
        let steers = || async { f.bridge.steers_in_flight_sends(1, KEY).await.unwrap() };
        f.adapter.steers_in_flight.set(true);
        // An engine that does not say is not taken for one that agrees, but
        // an explicit request may still try.
        assert_eq!((steers().await, f.bridge.session_steer_ready(1, KEY).await.unwrap()), (false, true));
        f.adapter.session_steering.set(Some(false));
        assert_eq!((steers().await, f.bridge.session_steer_ready(1, KEY).await.unwrap()), (false, false));
        f.adapter.session_steering.set(Some(true));
        assert_eq!((steers().await, f.bridge.session_steer_ready(1, KEY).await.unwrap()), (true, true));
        f.adapter.steers_in_flight.set(false);
        assert!(!steers().await);
        assert_eq!(f.sessions.create.count(), 0);
    });
}

#[test]
fn a_steer_for_the_goal_reaches_only_the_turn_of_the_goal() {
    local(async {
        let f = fixture();
        f.adapter.steer_goal.always(|_| ok(true));
        f.adapter.steers_in_flight.set(true);
        f.adapter.session_steering.set(Some(false));
        assert!(!f.bridge.goal_steer_ready(1, KEY).await.unwrap());
        f.adapter.goal_steering.set(true);
        assert!(f.bridge.goal_steer_ready(1, KEY).await.unwrap());
        assert!(!f.bridge.session_steer_ready(1, KEY).await.unwrap());
        assert!(f.bridge.steers_in_flight_sends(1, KEY).await.unwrap());
        assert!(f.bridge.steer_active_turn(BridgeSteer { goal: true, ..steer("new direction") }).await.unwrap());
        assert_eq!((f.adapter.steer.count(), f.adapter.steer_goal.last().1.text), (0, "new direction".to_owned()));
        assert!(f.bridge.steer_active_turn(steer("for the message")).await.unwrap());
        assert_eq!((f.adapter.steer.count(), f.adapter.steer_goal.count()), (1, 1));
        let ended = BridgeSteer { goal: true, is_current_turn: Some(Rc::new(|| false)), ..steer("late") };
        assert_eq!(f.bridge.steer_active_turn(ended).await.unwrap_err().get_str("reason").as_deref(), Some("stale"));
        f.sessions.existing.always(|_| ok(None));
        assert!(!f.bridge.goal_steer_ready(1, KEY).await.unwrap());
        assert_eq!(f.adapter.steer_goal.count(), 1);
    });
}

#[test]
fn a_queued_message_waits_for_the_stop_of_its_exact_session() {
    local(async {
        let f = fixture();
        f.adapter.input_blocked.set(true);
        assert!(!f.bridge.can_start_queued_turn(1, KEY).await.unwrap());
        f.adapter.input_blocked.set(false);
        assert!(f.bridge.can_start_queued_turn(1, KEY).await.unwrap());
        let reads = Cell::new(0);
        f.sessions.existing.always(move |_| {
            reads.set(reads.get() + 1);
            ok(Some(if reads.get() > 1 { "next" } else { "current" }.to_owned()))
        });
        assert!(!f.bridge.can_start_queued_turn(1, KEY).await.unwrap());
        f.sessions.existing.always(|_| ok(None));
        assert!(f.bridge.can_start_queued_turn(1, KEY).await.unwrap(), "nothing can block a conversation without a session");
        assert_eq!(f.sessions.create.count(), 0);
    });
}

#[test]
fn a_selection_during_the_history_check_is_not_controlled() {
    local(async {
        for action in ["queue", "input", "recover", "steer"] {
            let f = fixture();
            let session = f.session.clone();
            f.sessions.available.always(move |_| {
                *session.borrow_mut() = unique("replacement");
                ok(())
            });
            match action {
                "queue" => assert!(!f.bridge.can_start_queued_turn(1, KEY).await.unwrap()),
                "input" => {
                    let result = f.bridge.control_native_input(control(), "native-input", NativeInputAction::SendNow).await.unwrap();
                    assert_eq!((result.outcome, result.reason.as_deref()), (ControlOutcome::Rejected, Some("binding_changed")));
                }
                "recover" => assert_eq!(f.bridge.recover_session(control(), "recovery-fence").await.unwrap(), stale()),
                _ => assert!(!f.bridge.steer_active_turn(BridgeSteer { throw_on_error: false, ..steer("follow-up") }).await.unwrap()),
            }
            f.untouched();
        }
    });
}

#[test]
fn a_selection_during_the_callers_check_is_not_controlled() {
    local(async {
        let f = fixture();
        assert_eq!(f.bridge.stop_task(f.overtaken(), "task", None).await.unwrap(), stale());
        assert_eq!(f.bridge.recover_session(f.overtaken(), "fence").await.unwrap(), stale());
        let input = f.bridge.control_native_input(f.overtaken(), "input", NativeInputAction::Cancel).await.unwrap();
        assert_eq!(input.reason.as_deref(), Some("binding_changed"));
        f.untouched();
        // Without a change every control reaches the session.
        let session = f.session.borrow().clone();
        assert_eq!(f.bridge.stop_task(control(), "task", None).await.unwrap(), accepted());
        assert_eq!(f.bridge.recover_session(control(), "fence").await.unwrap(), accepted());
        assert_eq!(f.adapter.stop_task.calls(), [(session.clone(), "task".to_owned())]);
        assert_eq!(f.adapter.recover.calls(), [(session, "fence".to_owned())]);
    });
}

#[test]
fn a_task_list_belongs_to_the_session_that_was_asked() {
    local(async {
        let f = fixture();
        assert_eq!(f.bridge.list_tasks(1, KEY).await.unwrap(), TaskSnapshot::default());
        let listed = TaskSnapshot { supported: true, foreground_stop_scope: Some("all".to_owned()), ..TaskSnapshot::default() };
        let answered = listed.clone();
        f.adapter.tasks.always(move |_| ok(answered.clone()));
        assert_eq!(f.bridge.list_tasks(1, KEY).await.unwrap(), listed);
        let session = f.session.clone();
        f.adapter.tasks.always(move |_| {
            *session.borrow_mut() = unique("replacement");
            ok(listed.clone())
        });
        assert_eq!(f.bridge.list_tasks(1, KEY).await.unwrap(), TaskSnapshot { supported: true, ..TaskSnapshot::default() });
    });
}

#[test]
fn steering_follows_the_engine_and_the_run_that_was_meant() {
    local(async {
        let f = fixture();
        assert!(f.bridge.supports_steering());
        let current = Rc::new(Cell::new(true));
        let ended = current.clone();
        f.sessions.existing.always(move |_| {
            ended.set(false);
            ok(Some("native".to_owned()))
        });
        let error = f.bridge.steer_active_turn(BridgeSteer { is_current_turn: Some(Rc::new(move || current.get())), ..steer("stop") }).await.unwrap_err();
        assert_eq!(error.get_str("reason").as_deref(), Some("stale"));
        f.sessions.existing.always(|_| ok(None));
        assert_eq!(f.bridge.steer_active_turn(steer("no session")).await.unwrap_err().get_str("reason").as_deref(), Some("stale"));
        f.untouched();

        let without = bridge(ScriptedSessions::of("native"), &Rc::default());
        assert!(!without.supports_steering());
        assert_eq!(without.steer_active_turn(steer("not sent")).await.unwrap_err().get_str("reason").as_deref(), Some("unsupported"));
        assert!(!without.steer_active_turn(BridgeSteer { throw_on_error: false, ..steer("automatic fallback") }).await.unwrap());
        assert_eq!(without.stop_task(control(), "task", None).await.unwrap().reason.as_deref(), Some("unsupported"));
        assert_eq!(without.recover_session(control(), "fence").await.unwrap().reason.as_deref(), Some("unsupported"));
    });
}

/// Own case: nothing may be written into a session whose history changes.
#[test]
fn no_control_reaches_a_session_during_a_history_change() {
    local(async {
        let (stored, adapter, release) = (Stored::new(), willing(), Deferred::new());
        let (scope, bridge) = (ConversationScope::new(1, KEY), bridge(stored.clone(), &adapter));
        stored.select(&scope, &unique("native")).await;
        let change = change_history(&bridge, &adapter, &scope, &release).await;
        assert!(!bridge.can_start_queued_turn(1, KEY).await.unwrap());
        adapter.goal_steering.set(true);
        assert!(!bridge.session_steer_ready(1, KEY).await.unwrap() && !bridge.goal_steer_ready(1, KEY).await.unwrap());
        assert_eq!(bridge.steer_active_turn(steer("now")).await.unwrap_err().get_str("reason").as_deref(), Some("stale"));
        assert_eq!(bridge.recover_session(control(), "fence").await.unwrap(), stale());
        assert_eq!(bridge.control_native_input(control(), "input", NativeInputAction::Cancel).await.unwrap().reason.as_deref(), Some("stale"));
        assert_eq!([adapter.steer.count(), adapter.recover.count(), adapter.control_input.count()], [0; 3]);
        release.resolve(());
        change.await.unwrap();
    });
}
