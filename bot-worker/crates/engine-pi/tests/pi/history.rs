//! `pi-history.test.ts`. A fork made for a new conversation must leave its
//! source alone, and Pi's own `fork` / `clone` move the process that runs
//! them. So the fork runs in a second, short-lived Pi on the same session file.
use std::rc::Rc;
use std::time::Instant;

use tb_engine_api::{
    EngineAdapter, HistoryAnchor, HistoryBlocked, HistoryBoundary, HistoryChange, HistoryRejection, HistoryResult, HistoryState, HistoryStateInput,
};
use tb_js::{AbortController, Deferred, Promise, json};

use crate::common::*;

struct Forks {
    r: Rig,
    id: String,
    disk: Rc<Disk>,
}

/// Processes that share their sessions through files.
async fn forks(pi: impl Fn(usize) -> Script + 'static, startup_ms: u64) -> Forks {
    let disk = Rc::new(Disk::default());
    let shared = disk.clone();
    let setup = Setup { bridge: false, ..Setup::each(move |index, _| Script { disk: Some(shared.clone()), ..pi(index) }) };
    let r = setup.options(move |options| options.startup_timeout_ms = Some(startup_ms)).rig().await;
    let id = r.session().await;
    Forks { r, id, disk }
}

async fn plain() -> Forks {
    forks(|_| script(), 500).await
}

/// The second process answers as `command` says.
async fn second(command: impl Fn(&tb_js::Value, &Pi) -> bool + 'static) -> Forks {
    let command: OnCommand = Rc::new(command);
    forks(move |index| Script { command: (index > 0).then(|| command.clone()), ..script() }, 500).await
}

impl Forks {
    async fn say(&self, text: &str) -> Message {
        let input = message(text);
        assert_eq!(self.r.send(&self.id, &input).await.unwrap().session_id.as_deref(), Some(self.id.as_str()));
        input
    }

    async fn state_of(&self, id: &str) -> HistoryState {
        self.r.adapter.get_history_state(id, HistoryStateInput::default()).await.unwrap()
    }

    fn fork(&self, change: HistoryChange) -> Promise<HistoryResult> {
        let (adapter, id) = (self.r.adapter.clone(), self.id.clone());
        go(async move { adapter.fork_history(&id, change).await })
    }

    async fn whole(&self) -> HistoryResult {
        self.fork(HistoryChange::default()).await.unwrap()
    }

    /// A place the caller names itself; the adapter offers none.
    fn before(&self, input_id: &str) -> HistoryAnchor {
        let boundary = Some(HistoryBoundary::BeforeInput);
        HistoryAnchor { session_id: self.id.clone(), input_id: input_id.into(), rewind: false, fork: true, fork_boundary: boundary, data: None }
    }

    async fn at(&self, anchor: HistoryAnchor) -> HistoryResult {
        self.fork(HistoryChange { anchor: Some(anchor), ..HistoryChange::default() }).await.unwrap()
    }
}

fn ids(pi: &Pi) -> Vec<String> {
    let entries = pi.entries.borrow().clone();
    let entries = entries.borrow();
    entries.iter().map(|entry| entry["id"].as_str().unwrap().to_owned()).collect()
}

fn user_entries(pi: &Pi) -> Vec<String> {
    let entries = pi.entries.borrow().clone();
    let entries = entries.borrow();
    entries.iter().filter(|entry| entry["message"]["role"] == "user").map(|entry| entry["id"].as_str().unwrap().to_owned()).collect()
}

fn reason(result: HistoryResult) -> HistoryRejection {
    match result {
        HistoryResult::Rejected { reason, .. } => reason,
        other => panic!("{other:?}"),
    }
}

fn is_unknown(result: &HistoryResult) {
    assert!(matches!(result, HistoryResult::Unknown { .. }), "{result:?}");
}

#[test]
fn a_turn_offers_no_place_in_history_because_pi_does_not_say_which_entry_a_prompt_became() {
    run(async {
        // What an input hook or an extension's own sendUserMessage does between the prompt and its entry.
        let extension = |run: Run| {
            run.pi.append_entry(json!({ "type": "message", "message": { "role": "user", "content": "extension input before the owner's" } }));
            run.answer("ok");
        };
        let f = forks(move |_| script().on_prompt(extension), 500).await;
        for text in ["first question", "second question"] {
            assert!(f.say(text).await.of("history_anchor").is_empty());
        }
        // And nothing is asked of Pi for it.
        assert!(f.r.pi().sent("get_fork_messages").is_empty() && f.r.pi().sent("get_entries").is_empty());
    });
}

#[test]
fn a_session_can_be_forked_whole_but_not_from_a_message_or_rewound() {
    run(async {
        let f = plain().await;
        f.say("first question").await;
        let head = ids(&f.r.pi()).pop();
        assert_eq!(f.state_of(&f.id).await, HistoryState { fork: Some((true, false)), rewind: None, head, blocked: None });
        assert!(!f.r.adapter.supports(tb_engine_api::Method::RewindHistory));
    });
}

#[test]
fn a_session_whose_position_in_the_tree_is_not_written_cannot_be_forked_whole() {
    run(async {
        let f = plain().await;
        f.say("first question").await;
        f.say("second question").await;
        let source = f.r.pi();
        let moved = ids(&source)[1].clone();
        *source.leaf_override.borrow_mut() = Some(moved.as_str().into());
        assert_eq!(f.state_of(&f.id).await, HistoryState { fork: Some((false, false)), rewind: None, head: Some(moved), blocked: None });
        assert_eq!(reason(f.whole().await), HistoryRejection::NotReady);
        assert_eq!(f.r.spawner.count(), 1);
    });
}

#[test]
fn does_not_start_pi_for_a_session_it_has_no_file_for_which_would_create_that_session() {
    run(async {
        let f = plain().await;
        let missing = "0199a1b2-0000-7000-8000-00000000dead";
        assert_eq!(f.state_of(missing).await, HistoryState { blocked: Some(HistoryBlocked::SourceMissing), ..HistoryState::default() });
        assert_eq!(reason(f.r.adapter.fork_history(missing, HistoryChange::default()).await.unwrap()), HistoryRejection::SourceMissing);
        assert_eq!(f.r.spawner.count(), 0);
    });
}

#[test]
fn forks_the_whole_session_with_pis_clone_in_a_second_pi() {
    run(async {
        let f = plain().await;
        f.say("first question").await;
        f.say("second question").await;
        let source = f.r.pi();
        let head = ids(&source).pop();
        let result = f.fork(HistoryChange { expected_head: Some(head.clone()), ..HistoryChange::default() }).await.unwrap();
        let HistoryResult::Applied { session_id: forked, head: new_head, boundary, .. } = result else { panic!("{result:?}") };
        assert_eq!((boundary, &new_head), (HistoryBoundary::Whole, &head));
        assert_ne!(forked, f.id);
        // A second process, on the source's own file, without the owner's extensions; gone when the call returns.
        assert_eq!(f.r.spawner.count(), 2);
        let helper = f.r.pi();
        let file = source.state.borrow()["sessionFile"].as_str().unwrap().to_owned();
        assert!(helper.has_args(&["--session", &file]) && helper.has_args(&["--no-extensions"]), "{:?}", helper.args);
        assert_eq!(helper.sent("clone").len(), 1);
        assert!(helper.exited());
        assert!(!f.r.adapter.has_pending_native_work());
        // The source: same process, same session, never told to fork, still answering.
        assert!(source.sent("fork").is_empty() && source.sent("clone").is_empty());
        assert_eq!(source.session_id(), f.id);
        assert!(!source.exited());
        assert_eq!(f.state_of(&f.id).await.head, head);
        f.say("third question").await;
        // The new session can be opened as any other.
        assert_eq!(f.state_of(&forked).await.head, head);
        assert_eq!(f.r.say(&forked, "on the fork").await.session_id, Some(forked));
    });
}

#[test]
fn forks_from_before_a_message_the_caller_names() {
    run(async {
        let f = plain().await;
        f.say("first question").await;
        f.say("second question").await;
        let source = f.r.pi();
        let second = user_entries(&source)[1].clone();
        let all = ids(&source);
        let previous = all[all.iter().position(|id| *id == second).unwrap() - 1].clone();
        let result = f.at(f.before(&second)).await;
        let HistoryResult::Applied { head, boundary, .. } = result else { panic!("{result:?}") };
        assert_eq!((boundary, head), (HistoryBoundary::BeforeInput, Some(previous)));
        assert_eq!(field(&f.r.pi(), "fork", "entryId"), [second]);
        assert!(source.sent("fork").is_empty());
    });
}

#[test]
fn refuses_before_a_second_pi_is_started() {
    run(async {
        let f = plain().await;
        f.say("first question").await;
        f.say("second question").await;
        let source = f.r.pi();
        let [first, second] = user_entries(&source).try_into().unwrap();
        let aborted = AbortController::new();
        aborted.abort();
        let stopped = HistoryChange { signal: Some(aborted.signal()), ..HistoryChange::default() };
        assert_eq!(reason(f.fork(stopped).await.unwrap()), HistoryRejection::Cancelled);
        let refused = [
            HistoryAnchor { session_id: "another-session".into(), ..f.before(&second) },
            HistoryAnchor { fork_boundary: Some(HistoryBoundary::AfterTurn), ..f.before(&second) },
            HistoryAnchor { fork: false, ..f.before(&second) },
            f.before("no-such-entry"),
            // Before the first message there is nothing Pi would write to disk.
            f.before(&first),
        ];
        for anchor in refused {
            assert_eq!(reason(f.at(anchor.clone()).await), HistoryRejection::AnchorUnavailable, "{anchor:?}");
        }
        let older = HistoryChange { expected_head: Some(Some("some-older-entry".into())), ..HistoryChange::default() };
        assert_eq!(reason(f.fork(older).await.unwrap()), HistoryRejection::SourceChanged);
        // In the file, but no longer on the branch the owner is on.
        *source.leaf_override.borrow_mut() = Some(ids(&source)[1].as_str().into());
        assert_eq!(reason(f.at(f.before(&second)).await), HistoryRejection::AnchorUnavailable);
        assert_eq!(f.r.spawner.count(), 1);
    });
}

#[test]
fn a_fork_is_busy_while_a_turn_runs_on_the_source() {
    run(async {
        let gate = Deferred::new();
        let held = gate.promise();
        let prompt = move |run: Run| {
            let held = held.clone();
            tb_js::spawn(async move {
                if ids(&run.pi).len() > 2 {
                    let _ = held.await;
                }
                run.answer("ok");
            });
        };
        let prompt: OnPrompt = Rc::new(prompt);
        let f = forks(move |_| Script { prompt: Some(prompt.clone()), ..script() }, 500).await;
        f.say("first question").await;
        let running = f.r.send(&f.id, &message("second question"));
        wait_for(|| f.r.pi().sent("prompt").len() == 2).await;
        assert_eq!(f.whole().await, HistoryResult::rejected(HistoryRejection::Busy));
        assert_eq!(f.state_of(&f.id).await.blocked, Some(HistoryBlocked::Busy));
        assert_eq!(f.r.spawner.count(), 1);
        gate.resolve(());
        assert_eq!(running.await.unwrap().text, "ok");
    });
}

#[test]
fn reports_pis_own_refusal_of_the_fork_as_a_refusal() {
    run(async {
        let refuses = |command: &tb_js::Value, pi: &Pi| {
            if command["type"] == "fork" {
                pi.fail(command, "Invalid entry ID for forking");
            }
            command["type"] == "fork"
        };
        let f = second(refuses).await;
        f.say("first question").await;
        f.say("second question").await;
        let anchor = f.before(&user_entries(&f.r.pi())[1]);
        let detail = Some("Invalid entry ID for forking".to_owned());
        assert_eq!(f.at(anchor).await, HistoryResult::Rejected { reason: HistoryRejection::AnchorUnavailable, detail });
    });
}

#[test]
fn does_not_know_the_outcome_when_the_second_pi_goes_away_after_being_asked_and_does_not_ask_again() {
    run(async {
        let f = second(|command, pi| {
            if command["type"] == "clone" {
                pi.exit(Some(1), None);
            }
            command["type"] == "clone"
        })
        .await;
        f.say("first question").await;
        is_unknown(&f.whole().await);
        assert_eq!(f.r.spawner.count(), 2);
        assert!(!f.r.spawner.at(0).exited());
    });
}

#[test]
fn does_not_call_a_fork_refused_when_pi_made_it_and_then_failed_to_say_what_it_made() {
    run(async {
        // Only the state lookup that comes after Pi has forked fails.
        let f = second(|command, pi| {
            let fails = command["type"] == "get_state" && !pi.sent("clone").is_empty();
            if fails {
                pi.fail(command, "synthetic state lookup failed after successful clone");
            }
            fails
        })
        .await;
        f.say("first question").await;
        let before = f.disk.count();
        is_unknown(&f.whole().await);
        assert_eq!(f.r.pi().sent("clone").len(), 1);
        // Pi did create the new session.
        assert_eq!(f.disk.count(), before + 1);
    });
}

/// The second process never answers its first `get_state`; only the long startup limit would end the wait.
async fn starting() -> (Forks, Promise<HistoryResult>, Pi) {
    let f = forks(|index| Script { silent: index > 0, ..script() }, 30_000).await;
    f.say("first question").await;
    let forking = f.fork(HistoryChange::default());
    wait_for(|| f.r.spawner.count() == 2).await;
    let helper = f.r.pi();
    (f, forking, helper)
}

#[test]
fn knows_of_the_second_pi_from_the_moment_it_is_spawned_and_ends_one_that_is_still_starting() {
    run(async {
        let (f, forking, helper) = starting().await;
        assert!(f.r.adapter.has_pending_native_work());
        assert!(!helper.exited());
        let started = Instant::now();
        f.r.adapter.destroy().await.unwrap();
        assert!(started.elapsed().as_millis() < 5_000);
        assert!(helper.exited());
        // It was never asked to fork: nothing happened, and that is known.
        assert_eq!(reason(forking.await.unwrap()), HistoryRejection::NotReady);
        assert!(helper.sent("clone").is_empty());
    });
}

#[test]
fn does_not_return_from_destroy_while_a_second_pi_that_was_cancelled_at_startup_is_still_dying() {
    run(async {
        let (f, forking, helper) = starting().await;
        // It ignores the closed pipe and the first signal, and takes a while to die once killed.
        helper.stubborn.set(true);
        helper.dying_ms.set(200);
        let started = Instant::now();
        f.r.adapter.destroy().await.unwrap();
        // Cancelled at once, not after the grace period an orderly close would give it.
        assert!(started.elapsed().as_millis() < 2_000);
        assert!(helper.exited());
        assert!(!f.r.adapter.has_pending_native_work());
        reason(forking.await.unwrap());
    });
}

#[test]
fn ends_the_second_pi_when_the_adapter_is_destroyed_and_reports_the_fork_as_unknown() {
    run(async {
        let f = second(|command, _| command["type"] == "clone").await;
        f.say("first question").await;
        let forking = f.fork(HistoryChange::default());
        wait_for(|| f.r.spawner.count() == 2 && !f.r.pi().sent("clone").is_empty()).await;
        assert!(f.r.adapter.has_pending_native_work());
        let helper = f.r.pi();
        assert!(!helper.exited());
        f.r.adapter.destroy().await.unwrap();
        assert!(helper.exited() && f.r.spawner.at(0).exited());
        is_unknown(&forking.await.unwrap());
    });
}
