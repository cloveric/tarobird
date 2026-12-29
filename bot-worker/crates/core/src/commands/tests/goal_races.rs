//! `core-goal-control-races.test.ts` and the goal part of
//! `core-goal-flow-fixes.test.ts`: controls of a goal that arrive while the
//! engine or a card is still busy with the last one.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use tb_bus::bus::claim_core_run_slot;
use tb_core_api::{ActiveRun, BridgeUpdateGoal, BridgeWatchGoal, CoreBridge, GoalScope, RunController, SteerInputIdentity, TurnInput, TurnResponse};
use tb_engine_api::{EngineStreamEvent, GoalStatus, GoalWatchMode, ThreadGoal, ThreadGoalResponse};
use tb_js::promise::LocalFuture;
use tb_js::{Deferred, JsError, Promise, Res, Value, json, time};

use super::scripted::{Script, message};
use super::{TempDir, local};
use crate::commands::{CommandInput, handle_core_simple_command};
use crate::run_card::{AnswerScope, FinishOptions, RunCard, RunCardController, RunFinishReason, RunFinishResult};

const KEY: &str = "gateway:conv-1";

fn goal(status: GoalStatus) -> ThreadGoalResponse {
    let goal = ThreadGoal {
        thread_id: "native-1".to_owned(),
        objective: "Synthetic objective".to_owned(),
        status,
        token_budget: Some(500),
        tokens_used: 42,
        time_used_seconds: 2.0,
        usage_scope: None,
        created_at: 1.0,
        updated_at: 2.0,
    };
    ThreadGoalResponse { goal: Some(goal), session_id: None }
}

type Handler<I, O> = RefCell<Rc<dyn Fn(I) -> LocalFuture<'static, Res<O>>>>;

/// An engine whose answers a test holds back.
struct Native {
    calls: RefCell<Vec<&'static str>>,
    get: Handler<(), ThreadGoalResponse>,
    update: Handler<BridgeUpdateGoal, ThreadGoalResponse>,
    clear: Handler<bool, bool>,
    /// Also gets the number of the call.
    watch: Handler<(usize, BridgeWatchGoal), ThreadGoalResponse>,
}

impl Native {
    fn count(&self, name: &str) -> usize {
        self.calls.borrow().iter().filter(|call| **call == name).count()
    }
}

#[async_trait(?Send)]
impl CoreBridge for Native {
    async fn handle_authorized_message(&self, _input: TurnInput) -> Res<TurnResponse> {
        unreachable!()
    }
    async fn get_thread_goal(&self, _scope: GoalScope) -> Res<ThreadGoalResponse> {
        self.calls.borrow_mut().push("get");
        let answer = self.get.borrow().clone();
        answer(()).await
    }
    async fn update_thread_goal(&self, input: BridgeUpdateGoal) -> Res<ThreadGoalResponse> {
        self.calls.borrow_mut().push("update");
        let answer = self.update.borrow().clone();
        answer(input).await
    }
    async fn clear_thread_goal(&self, _scope: GoalScope, automatic: bool) -> Res<bool> {
        self.calls.borrow_mut().push("clear");
        let answer = self.clear.borrow().clone();
        answer(automatic).await
    }
    async fn watch_thread_goal(&self, input: BridgeWatchGoal) -> Res<ThreadGoalResponse> {
        let number = self.count("watch");
        self.calls.borrow_mut().push("watch");
        let answer = self.watch.borrow().clone();
        answer((number, input)).await
    }
}

/// The engine names the session of the goal it works on.
fn announce(input: &BridgeWatchGoal) {
    let event = EngineStreamEvent::Session { session_id: Some("native-1".to_owned()) };
    drop((input.on_engine_event.as_ref().unwrap())(event));
}

/// A card whose interruption may be held back. It notes the steers it shows.
#[derive(Default)]
struct SlowCard(Option<Deferred<()>>, Deferred<()>, RefCell<Vec<SteerInputIdentity>>);

#[async_trait(?Send)]
impl RunCardController for SlowCard {
    fn matches_goal(&self, run_id: &str) -> bool {
        run_id == "current"
    }

    fn apply(&self, _event: EngineStreamEvent) -> Promise<()> {
        Promise::resolved(())
    }
    fn begin_answer_attempt(&self) {}
    fn resolve_final_text(&self, _text: &str, _scope: Option<AnswerScope>) -> String {
        String::new()
    }
    async fn begin_delivery(&self, _text: &str) -> Res<RunFinishResult> {
        unreachable!()
    }
    async fn finish(&self, _text: &str, _options: FinishOptions) -> Res<RunFinishResult> {
        let reason = RunFinishReason::Fit;
        Ok(RunFinishResult { shown: true, notice_shown: None, progress_shown: None, unpublished_progress: None, backup_attempted: false, reason })
    }
    async fn fail_delivery(&self, _text: &str, _error_text: &str) -> Res<RunFinishResult> {
        unreachable!()
    }
    async fn finish_partial(&self, _text: &str, _error_text: &str) -> Res<RunFinishResult> {
        unreachable!()
    }
    async fn fail(&self, _text: &str) -> Res<bool> {
        Ok(false)
    }
    async fn mark_steer(&self, input: SteerInputIdentity) -> Res {
        self.2.borrow_mut().push(input);
        Ok(())
    }
    async fn interrupt(&self, _text: Option<&str>) -> Res {
        self.1.resolve(());
        match &self.0 {
            Some(release) => release.promise().await,
            None => Ok(()),
        }
    }
    async fn idle_timeout(&self, _minutes: f64) -> Res {
        unreachable!()
    }
    async fn runtime_limit(&self, _minutes: f64) -> Res {
        unreachable!()
    }
}

struct Fixture {
    native: Rc<Native>,
    script: Rc<Script>,
    input: CommandInput,
    /// The cards of the next pursuits; then fast ones.
    cards: Rc<RefCell<Vec<Rc<SlowCard>>>>,
    _state: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let state = TempDir::new();
        std::fs::write(state.join("config.json"), r#"{"engine":"codex","locale":"en"}"#).unwrap();
        let paused: Rc<dyn Fn(()) -> LocalFuture<'static, Res<ThreadGoalResponse>>> = Rc::new(|()| Box::pin(async { Ok(goal(GoalStatus::Paused)) }));
        let native = Rc::new(Native {
            calls: RefCell::default(),
            get: RefCell::new(paused),
            update: RefCell::new(Rc::new(|_| Box::pin(async { Ok(goal(GoalStatus::Active)) }))),
            clear: RefCell::new(Rc::new(|_| Box::pin(async { Ok(true) }))),
            watch: RefCell::new(Rc::new(|_| Box::pin(async { Ok(goal(GoalStatus::Paused)) }))),
        });
        let script = Script::new(Value::Null);
        let cards: Rc<RefCell<Vec<Rc<SlowCard>>>> = Rc::default();
        let next = cards.clone();
        let input = CommandInput {
            bridge: native.clone(),
            create_run_card: Some(Rc::new(move |_| {
                let mut cards = next.borrow_mut();
                let card: RunCard = if cards.is_empty() { Rc::new(SlowCard::default()) } else { cards.remove(0) };
                Box::pin(async move { Ok(Some(card)) })
            })),
            ..script.input(state.path())
        };
        Self { native, script, input, cards, _state: state }
    }

    fn command(&self, text: &'static str) -> impl Future<Output = Res<bool>> + use<> {
        let (input, mut normalized) = (self.input.clone(), message(&Value::Null, text));
        async move { handle_core_simple_command(&input, &mut normalized, text).await }
    }

    fn active(&self) -> Option<Rc<ActiveRun>> {
        self.input.runtime.active_runs.get(KEY)
    }

    fn sent(&self) -> String {
        json::stringify(&*self.script.sends.borrow())
    }
}

async fn until(done: impl Fn() -> bool) {
    for _ in 0..2000 {
        if done() {
            return;
        }
        time::sleep(1).await;
    }
    panic!("that never happened");
}

#[test]
fn custom_acp_declines_goals_before_opening_a_card_or_contacting_the_agent() {
    local(async {
        let f = Fixture::new();
        std::fs::write(f._state.join("config.json"), r#"{"engine":"custom-acp","customAgentId":"demo","locale":"en"}"#).unwrap();
        f.cards.borrow_mut().push(Rc::new(SlowCard::default()));
        for command in ["/goal synthetic", "/goal status", "/goal clear", "/goal resume"] {
            assert!(f.command(command).await.unwrap());
        }
        assert_eq!(f.sent().matches("Custom ACP does not support /goal").count(), 4);
        assert_eq!(f.cards.borrow().len(), 1);
        assert!(f.active().is_none());
        assert!(f.native.calls.borrow().is_empty());
    });
}

#[test]
fn a_goal_resumes_while_the_card_of_the_last_one_is_still_being_written() {
    local(async {
        let f = Fixture::new();
        let (release, second) = (Deferred::<()>::new(), Deferred::<ThreadGoalResponse>::new());
        let first = Rc::new(SlowCard(Some(release.clone()), Deferred::new(), RefCell::default()));
        f.cards.borrow_mut().push(first.clone());
        let (answer, modes) = (second.clone(), Rc::new(RefCell::new(Vec::new())));
        let seen = modes.clone();
        f.native.watch.replace(Rc::new(move |(number, input)| {
            seen.borrow_mut().push((input.mode, input.objective.clone()));
            let answer = answer.promise();
            Box::pin(async move {
                if number == 0 {
                    return Ok(goal(GoalStatus::Paused));
                }
                announce(&input);
                answer.await
            })
        }));
        f.command("/goal synthetic").await.unwrap();
        first.1.promise().await.unwrap();
        assert!(f.active().is_none());
        f.command("/goal resume").await.unwrap();
        let resumed = f.active().unwrap();
        assert!(resumed.goal_watch.get());
        // The native part has ended already. A slow last card must neither delay
        // the resumed observer nor let a later pause be undone.
        assert_eq!((f.native.count("watch"), f.native.count("update"), f.native.count("clear")), (2, 0, 0));
        assert_eq!(modes.borrow()[1], (Some(GoalWatchMode::Resume), "Synthetic objective".to_owned()));
        release.resolve(());
        time::sleep(3).await;
        assert!(Rc::ptr_eq(&f.active().unwrap(), &resumed));
        second.resolve(goal(GoalStatus::Complete));
        until(|| f.active().is_none()).await;
    });
}

#[test]
fn a_goal_stop_cannot_reach_an_attached_turn_even_before_its_card_is_visible() {
    use crate::card_actions::stop_core_goal;
    local(async {
        let f = Fixture::new();
        let runtime = &f.input.runtime;
        let finish = Deferred::<ThreadGoalResponse>::new();
        let answer = finish.clone();
        f.native.watch.replace(Rc::new(move |(_, input)| {
            let answer = answer.promise();
            announce(&input);
            Box::pin(answer)
        }));
        f.command("/goal resume").await.unwrap();
        let holder = f.active().unwrap().abort_controller.clone();
        let turn = Rc::new(ActiveRun::default());
        holder.attach_concurrent_turn(&turn);
        assert!(!stop_core_goal(runtime, "another", "current"));
        assert!(!stop_core_goal(runtime, KEY, "previous"));
        assert!(!holder.signal().is_aborted());
        assert!(stop_core_goal(runtime, KEY, "current"));
        assert!(holder.signal().is_aborted());
        assert!(!stop_core_goal(runtime, KEY, "current"));
        finish.resolve(goal(GoalStatus::Paused));
        until(|| f.active().is_some_and(|active| Rc::ptr_eq(&active, &turn))).await;
        assert!(!stop_core_goal(runtime, KEY, "current"));
        assert!(!turn.abort_controller.signal().is_aborted());
    });
}

#[test]
fn a_steer_of_the_goal_belongs_to_its_input_and_its_card() {
    local(async {
        let f = Fixture::new();
        let (card, finish) = (Rc::new(SlowCard::default()), Deferred::<ThreadGoalResponse>::new());
        f.cards.borrow_mut().push(card.clone());
        let answer = finish.clone();
        f.native.watch.replace(Rc::new(move |(_, input)| {
            announce(&input);
            Box::pin(answer.promise())
        }));
        f.command("/goal synthetic").await.unwrap();
        let run = f.active().unwrap();
        assert_eq!(run.goal_message_id.borrow().as_deref(), Some(message(&Value::Null, "").message_id.as_str()));
        // Exact stops go by this one, and a goal is stopped by its card.
        assert!(run.source_message_id.borrow().is_none());
        let input = SteerInputIdentity { user_id: "owner".into(), request_id: "one".into(), target_id: "goal".into() };
        let mark = run.mark_steer.borrow().clone().unwrap();
        mark(input.clone()).await.unwrap();
        assert_eq!(*card.2.borrow(), [input]);
        finish.resolve(goal(GoalStatus::Complete));
        until(|| f.active().is_none()).await;
    });
}

#[test]
fn an_ordinary_turn_leaves_the_goal_that_adopted_it() {
    local(async {
        let f = Fixture::new();
        let runtime = &f.input.runtime;
        let ordinary = Rc::new(ActiveRun::default());
        let slot = claim_core_run_slot(runtime, KEY, ordinary.clone(), false);
        let finish = Deferred::<ThreadGoalResponse>::new();
        let answer = finish.clone();
        f.native.watch.replace(Rc::new(move |(_, input)| {
            let answer = answer.promise();
            announce(&input);
            Box::pin(answer)
        }));
        f.command("/goal resume").await.unwrap();
        let holder = f.active().unwrap().abort_controller.clone();
        assert!(Rc::ptr_eq(&holder.live_concurrent_turn().unwrap(), &ordinary));
        assert!(!ordinary.abort_controller.signal().is_aborted());
        drop(slot);
        assert!(holder.live_concurrent_turn().is_none());
        assert!(runtime.concurrent_runs.get(KEY).is_none());
        assert!(f.active().unwrap().abort_controller.same(&holder));
        finish.resolve(goal(GoalStatus::Complete));
        until(|| f.active().is_none()).await;
    });
}

#[test]
fn a_pause_waits_until_the_resume_before_it_has_begun() {
    local(async {
        let f = Fixture::new();
        let (entered, setup, finish) = (Deferred::<()>::new(), Deferred::<()>::new(), Deferred::<ThreadGoalResponse>::new());
        let calls: Rc<RefCell<Vec<&str>>> = Rc::default();
        let (watch_entered, watch_setup, watch_finish, watch_calls) = (entered.clone(), setup.clone(), finish.clone(), calls.clone());
        f.native.watch.replace(Rc::new(move |(_, input)| {
            watch_entered.resolve(());
            let (setup, finish, calls) = (watch_setup.promise(), watch_finish.promise(), watch_calls.clone());
            Box::pin(async move {
                setup.await?;
                calls.borrow_mut().push("resume");
                announce(&input);
                finish.await
            })
        }));
        let (update_calls, update_finish) = (calls.clone(), finish.clone());
        f.native.update.replace(Rc::new(move |input| {
            assert_eq!(input.status, Some(GoalStatus::Paused));
            update_calls.borrow_mut().push("pause");
            update_finish.resolve(goal(GoalStatus::Paused));
            Box::pin(async { Ok(goal(GoalStatus::Paused)) })
        }));
        let settled = Rc::new(Cell::new(false));
        let (resume, done) = (f.command("/goal resume"), settled.clone());
        let resume = Promise::start(async move {
            let handled = resume.await;
            done.set(true);
            handled
        });
        entered.promise().await.unwrap();
        // The observer is on its way but the engine has not taken the goal yet.
        // Ending the command here would free the lock of the goal.
        time::sleep(3).await;
        assert!(!settled.get());
        let pause = Promise::start(f.command("/goal pause"));
        setup.resolve(());
        resume.await.unwrap();
        pause.await.unwrap();
        assert_eq!(*calls.borrow(), ["resume", "pause"]);
        assert_eq!(f.native.count("watch"), 1);
        until(|| f.active().is_none()).await;
    });
}

/// The slot is held by a pursuit with an ordinary turn beside it.
fn pursued(f: &Fixture) -> (RunController, Rc<ActiveRun>) {
    let (controller, ordinary) = (RunController::goal(), Rc::new(ActiveRun::default()));
    controller.attach_concurrent_turn(&ordinary);
    let run = ActiveRun { abort_controller: controller.clone(), ..ActiveRun::default() };
    run.goal_watch.set(true);
    f.input.runtime.active_runs.set(KEY, Rc::new(run));
    (controller, ordinary)
}

#[test]
fn a_clear_is_confirmed_only_after_the_engine_did_it() {
    local(async {
        let f = Fixture::new();
        let (entered, finish) = (Deferred::<()>::new(), Deferred::<bool>::new());
        let (controller, ordinary) = pursued(&f);
        let (clear_entered, answer) = (entered.clone(), finish.clone());
        f.native.clear.replace(Rc::new(move |automatic| {
            assert!(!automatic);
            clear_entered.resolve(());
            Box::pin(answer.promise())
        }));
        let pending = Promise::start(f.command("/goal clear"));
        entered.promise().await.unwrap();
        assert_eq!(f.sent(), "[]");
        assert!(!ordinary.abort_controller.signal().is_aborted() && !controller.signal().is_aborted());
        finish.resolve(true);
        pending.await.unwrap();
        assert!(f.sent().contains("Current goal cleared"));
        assert!(!ordinary.abort_controller.signal().is_aborted() && !controller.signal().is_aborted());
    });
}

#[test]
fn a_clear_that_failed_is_not_confirmed() {
    local(async {
        let f = Fixture::new();
        pursued(&f);
        f.native.clear.replace(Rc::new(|_| Box::pin(async { Err(JsError::new("synthetic clear failure")) })));
        assert_eq!(f.command("/goal clear").await.unwrap_err().message(), "synthetic clear failure");
        assert_eq!(f.sent(), "[]");
        // The next command is not blocked by the failed one.
        f.native.clear.replace(Rc::new(|_| Box::pin(async { Ok(true) })));
        f.command("/goal clear").await.unwrap();
        assert!(f.sent().contains("Current goal cleared"));
    });
}

#[test]
fn stops_go_to_the_attached_turn_before_the_goal() {
    let turn = || Rc::new(ActiveRun::default());
    let stopped = |run: &ActiveRun| run.abort_controller.signal().is_aborted();
    let attached = |turn: &Rc<ActiveRun>| {
        let goal = RunController::goal();
        goal.attach_concurrent_turn(turn);
        goal
    };

    let ordinary = turn();
    let goal = attached(&ordinary);
    goal.abort();
    assert!(stopped(&ordinary) && !goal.signal().is_aborted());
    goal.abort();
    assert!(goal.signal().is_aborted());

    let ordinary = turn();
    let goal = attached(&ordinary);
    goal.abort_goal();
    assert!(!stopped(&ordinary) && goal.signal().is_aborted());

    let ordinary = turn();
    let goal = attached(&ordinary);
    goal.abort_all();
    assert!(stopped(&ordinary) && goal.signal().is_aborted());

    // Detaching an old turn leaves a newer one attached.
    let (old, new) = (turn(), turn());
    let goal = attached(&old);
    goal.attach_concurrent_turn(&new);
    goal.detach_concurrent_turn(&old);
    goal.abort();
    assert!(stopped(&new) && !stopped(&old) && !goal.signal().is_aborted());
}
