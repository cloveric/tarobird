//! `tests/claude-history.test.ts`; the adapter's cases are in the recording.
//!
//! Claude's native history goes through a helper process built from Anthropic's
//! SDK. Here the helper is scripted after the real one's protocol and codes:
//! `inspect` lists the chain with a head, `fork` validates again, forks, and
//! returns the new id without reading it back; a fork gives every message a new uuid.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::{HistoryAnchor, HistoryBlocked, HistoryBoundary, HistoryRejection, HistoryResult, HistoryState};
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::engine_process::NodeRuntime;
use tb_engine_kit::{Env, SpawnFn};
use tb_js::{AbortController, AbortSignal, JsError, Promise, Value, json, spawn};

use super::{run, settle};
use crate::history::ClaudeHistoryHelperOutcome::{Lost, NotStarted, Reply};
use crate::history::*;

const SOURCE: &str = "11111111-1111-4111-8111-111111111111";
const OTHER: &str = "33333333-3333-4333-8333-333333333333";
const WORKSPACE: &str = "/srv/claude-history-fixture";
const FIRST_FORK: &str = "22222222-2222-4222-8222-000000000001";

fn env() -> Env {
    [("CLAUDE_CONFIG_DIR", "/srv/claude-config-fixture")].into_iter().collect()
}

fn message(name: &str, kind: MessageType) -> ClaudeHistoryMessage {
    ClaudeHistoryMessage { uuid: format!("00000000-0000-4000-8000-0000000000{name}"), kind }
}

fn u(turn: usize) -> ClaudeHistoryMessage {
    message(&format!("u{turn}"), MessageType::User)
}

fn a(turn: usize) -> ClaudeHistoryMessage {
    message(&format!("a{turn}"), MessageType::Assistant)
}

fn system() -> ClaudeHistoryMessage {
    message("s1", MessageType::System)
}

fn refuse(phase: &'static str, code: &str) -> ClaudeHistoryHelperOutcome {
    let message = "Native session history operation could not be confirmed.".to_owned();
    Reply(ClaudeHistoryReply::Refused { phase, code: code.to_owned(), message })
}

fn found(session_id: &str, messages: Option<Vec<ClaudeHistoryMessage>>, has: Option<bool>, head: Option<&str>) -> ClaudeHistoryHelperOutcome {
    Reply(ClaudeHistoryReply::Ok { session_id: session_id.to_owned(), messages, has_conversation_messages: has, head: head.map(str::to_owned) })
}

type Override = Box<dyn Fn(&ClaudeHistoryRequest, usize) -> Option<ClaudeHistoryHelperOutcome>>;

struct Scripted {
    sessions: RefCell<HashMap<String, Vec<ClaudeHistoryMessage>>>,
    calls: RefCell<Vec<(ClaudeHistoryRequest, Env, Option<AbortSignal>)>>,
    forks: Cell<usize>,
    replace: Override,
}

impl Scripted {
    fn new(messages: Vec<ClaudeHistoryMessage>, replace: Override) -> Rc<Self> {
        let sessions = RefCell::new(HashMap::from([(SOURCE.to_owned(), messages)]));
        Rc::new(Self { sessions, calls: RefCell::default(), forks: Cell::new(0), replace })
    }

    fn head(&self, id: &str) -> String {
        format!("head-{}-{}", &id[..8], self.sessions.borrow()[id].len())
    }

    fn answer(&self, request: &ClaudeHistoryRequest) -> ClaudeHistoryHelperOutcome {
        if let Some(outcome) = (self.replace)(request, self.calls.borrow().len()) {
            return outcome;
        }
        // The real helper cannot tell a session that is not there from one it could not read.
        let Some(messages) = self.sessions.borrow().get(&request.session_id).cloned() else { return refuse("inspect", "session_unreadable") };
        let head = self.head(&request.session_id);
        if request.operation == "inspect" {
            return found(&request.session_id, Some(messages), None, Some(&head));
        }
        if request.expected_head.as_ref().is_some_and(|expected| *expected != head) {
            return refuse("validate", "source_changed");
        }
        let end = match &request.up_to_message_id {
            Some(id) => messages.iter().position(|message| message.uuid == *id),
            None => Some(messages.len() - 1),
        };
        let Some(end) = end else { return refuse("validate", "anchor_missing") };
        self.forks.set(self.forks.get() + 1);
        let forked = format!("22222222-2222-4222-8222-00000000000{}", self.forks.get());
        // New uuids for every message; system entries are not part of what the copy must hold.
        let kept = messages[..=end].iter().filter(|message| message.kind != MessageType::System).enumerate();
        let copy = kept.map(|(index, message)| ClaudeHistoryMessage { uuid: format!("{}{index:012}", &forked[..24]), kind: message.kind }).collect();
        self.sessions.borrow_mut().insert(forked.clone(), copy);
        found(&forked, None, None, None)
    }

    fn helper(self: &Rc<Self>) -> ClaudeHistoryHelper {
        let this = self.clone();
        Rc::new(move |request, env, signal| {
            this.calls.borrow_mut().push((request.clone(), env, signal));
            Promise::resolved(this.answer(&request))
        })
    }

    fn asked(&self, operation: &str) -> Vec<ClaudeHistoryRequest> {
        self.calls.borrow().iter().map(|(request, ..)| request).filter(|request| request.operation == operation).cloned().collect()
    }

    /// Whether the signal of each run has been aborted.
    fn aborted(&self) -> Vec<bool> {
        self.calls.borrow().iter().map(|(_, _, signal)| signal.as_ref().unwrap().is_aborted()).collect()
    }

    fn state_input(self: &Rc<Self>) -> ClaudeHistoryStateInput {
        ClaudeHistoryStateInput {
            helper: self.helper(),
            env: env(),
            session_id: SOURCE.to_owned(),
            workspace: WORKSPACE.to_owned(),
            blocked: Rc::new(|| None),
            signal: None,
            lifetime: None,
        }
    }

    fn fork_input(self: &Rc<Self>) -> ClaudeForkInput {
        ClaudeForkInput {
            helper: self.helper(),
            env: env(),
            session_id: SOURCE.to_owned(),
            workspace: WORKSPACE.to_owned(),
            blocked: Rc::new(|| None),
            anchor: None,
            expected_head: None,
            signal: None,
            lifetime: None,
        }
    }
}

fn conversation() -> Vec<ClaudeHistoryMessage> {
    vec![u(1), a(1), u(2), a(2), u(3), a(3)]
}

fn plain() -> Rc<Scripted> {
    Scripted::new(conversation(), Box::new(|_, _| None))
}

fn scripted(replace: impl Fn(&ClaudeHistoryRequest, usize) -> Option<ClaudeHistoryHelperOutcome> + 'static) -> Rc<Scripted> {
    Scripted::new(conversation(), Box::new(replace))
}

fn through(turn: usize) -> HistoryAnchor {
    HistoryAnchor {
        session_id: SOURCE.to_owned(),
        input_id: u(turn).uuid,
        rewind: false,
        fork: true,
        fork_boundary: Some(HistoryBoundary::AfterTurn),
        data: ends_with(&a(turn).uuid),
    }
}

fn ends_with(uuid: &str) -> Option<tb_js::json::Map<String, Value>> {
    json!({ "lastMessageId": uuid }).as_object().cloned()
}

fn reason(result: &HistoryResult) -> HistoryRejection {
    match result {
        HistoryResult::Rejected { reason, .. } => *reason,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_session_can_be_forked_and_is_never_offered_a_rewind() {
    run(async {
        let h = plain();
        let state = claude_history_state(h.state_input()).await;
        assert_eq!(state, HistoryState { fork: Some((true, true)), rewind: None, head: Some(h.head(SOURCE)), blocked: None });
        // The helper got the Bot's Claude environment, and only an inspection.
        let calls = h.calls.borrow();
        assert_eq!((calls.len(), calls[0].0.operation), (1, "inspect"));
        assert!(calls[0].1.iter().eq(env().iter()));
    });
}

#[test]
fn a_summary_is_enough_for_a_state_but_not_for_a_fork() {
    run(async {
        let h = scripted(|request, _| Some(found(&request.session_id, None, Some(false), Some("stable"))));
        let state = claude_history_state(h.state_input()).await;
        assert_eq!(state, HistoryState { fork: Some((false, true)), rewind: None, head: Some("stable".to_owned()), blocked: None });
        assert!(h.asked("inspect")[0].summary_only);
        assert_eq!(reason(&claude_fork_history(h.fork_input()).await), HistoryRejection::NotReady);
        assert!(!h.asked("inspect")[1].summary_only);
        assert!(h.asked("fork").is_empty());
    });
}

#[test]
fn says_why_nothing_can_be_done() {
    run(async {
        let h = plain();
        let state = claude_history_state(ClaudeHistoryStateInput { blocked: Rc::new(|| Some(HistoryBlocked::BackgroundWork)), ..h.state_input() }).await;
        assert_eq!((state.head, state.blocked), (Some(h.head(SOURCE)), Some(HistoryBlocked::BackgroundWork)));
        let blocked = |blocked| HistoryState { blocked: Some(blocked), ..HistoryState::default() };
        // Unreadable is not the same as missing; only a helper that says "missing" is believed to mean it.
        let unreadable = claude_history_state(ClaudeHistoryStateInput { session_id: OTHER.to_owned(), ..h.state_input() }).await;
        assert_eq!(unreadable, blocked(HistoryBlocked::NotReady));
        let missing = scripted(|_, _| Some(refuse("inspect", "session_missing")));
        assert_eq!(claude_history_state(missing.state_input()).await, blocked(HistoryBlocked::SourceMissing));
        for outcome in [Lost("no answer".to_owned()), NotStarted("no helper".to_owned())] {
            let h = scripted(move |_, _| Some(outcome.clone()));
            assert_eq!(claude_history_state(h.state_input()).await, blocked(HistoryBlocked::NotReady));
        }
    });
}

#[test]
fn forks_the_whole_session_and_reads_the_new_one_back() {
    run(async {
        let h = plain();
        let head = h.head(SOURCE);
        let result = claude_fork_history(ClaudeForkInput { expected_head: Some(Some(head.clone())), ..h.fork_input() }).await;
        let HistoryResult::Applied { session_id, head: new_head, boundary, .. } = result else { panic!("{result:?}") };
        assert_eq!((session_id.as_str(), boundary), (FIRST_FORK, HistoryBoundary::Whole));
        assert_eq!(new_head, Some(h.head(FIRST_FORK)));
        let order: Vec<_> = h.calls.borrow().iter().map(|(request, ..)| (request.operation, request.session_id.clone())).collect();
        assert_eq!(order, [("inspect", SOURCE.to_owned()), ("fork", SOURCE.to_owned()), ("inspect", FIRST_FORK.to_owned())]);
        // The fork is tied to the head that was inspected, and names no message.
        let request = json!({ "v": 1, "operation": "fork", "sessionId": SOURCE, "workspace": WORKSPACE, "expectedHead": head });
        assert_eq!(h.asked("fork")[0].to_value().to_string(), request.to_string());
        assert_eq!(h.sessions.borrow()[SOURCE].len(), 6);
    });
}

#[test]
fn forks_through_the_anchored_turn() {
    run(async {
        let h = Scripted::new(vec![u(1), a(1), system(), u(2), a(2), u(3), a(3)], Box::new(|_, _| None));
        let result = claude_fork_history(ClaudeForkInput { anchor: Some(through(2)), ..h.fork_input() }).await;
        assert!(matches!(&result, HistoryResult::Applied { boundary: HistoryBoundary::AfterTurn, .. }), "{result:?}");
        assert_eq!(h.asked("fork")[0].up_to_message_id, Some(a(2).uuid));
        // Two turns of conversation; the system entry between them is not counted on either side.
        let kinds: Vec<_> = h.sessions.borrow()[FIRST_FORK].iter().map(|message| message.kind).collect();
        assert_eq!(kinds, [MessageType::User, MessageType::Assistant, MessageType::User, MessageType::Assistant]);
    });
}

#[test]
fn refuses_before_the_helper_is_asked_to_fork() {
    run(async {
        let h = plain();
        let refused = async |change: &dyn Fn(&mut ClaudeForkInput)| {
            let mut input = h.fork_input();
            change(&mut input);
            reason(&claude_fork_history(input).await)
        };
        let anchored = async |change: &dyn Fn(&mut HistoryAnchor)| {
            let mut anchor = through(2);
            change(&mut anchor);
            reason(&claude_fork_history(ClaudeForkInput { anchor: Some(anchor), ..h.fork_input() }).await)
        };
        let aborted = AbortController::new();
        aborted.abort();
        assert_eq!(refused(&|input| input.signal = Some(aborted.signal())).await, HistoryRejection::Cancelled);
        assert_eq!(refused(&|input| input.blocked = Rc::new(|| Some(HistoryBlocked::Busy))).await, HistoryRejection::Busy);
        assert_eq!(refused(&|input| input.blocked = Rc::new(|| Some(HistoryBlocked::GoalActive))).await, HistoryRejection::GoalActive);
        let changes: [&dyn Fn(&mut HistoryAnchor); 8] = [
            &|anchor| anchor.session_id = "another-session".to_owned(),
            &|anchor| anchor.fork = false,
            &|anchor| anchor.fork_boundary = Some(HistoryBoundary::BeforeInput),
            &|anchor| anchor.data = json!({}).as_object().cloned(),
            // Not on the chain, in the wrong order, or not the kinds of message they must be.
            &|anchor| anchor.input_id = "00000000-0000-4000-8000-00000000dead".to_owned(),
            &|anchor| anchor.data = ends_with(&a(1).uuid),
            &|anchor| anchor.input_id = a(1).uuid,
            &|anchor| anchor.data = ends_with(&u(3).uuid),
        ];
        for (index, change) in changes.into_iter().enumerate() {
            assert_eq!(anchored(change).await, HistoryRejection::AnchorUnavailable, "{index}");
        }
        assert_eq!(refused(&|input| input.expected_head = Some(Some("an-older-head".to_owned()))).await, HistoryRejection::SourceChanged);
        assert_eq!(refused(&|input| input.session_id = OTHER.to_owned()).await, HistoryRejection::NotReady);
        // A turn that started while the session was being inspected.
        let asks: Rc<Cell<usize>> = Rc::default();
        let started = move |input: &mut ClaudeForkInput| {
            let asks = asks.clone();
            input.blocked = Rc::new(move || {
                asks.set(asks.get() + 1);
                (asks.get() > 1).then_some(HistoryBlocked::Busy)
            });
        };
        assert_eq!(refused(&started).await, HistoryRejection::Busy);
        assert!(h.asked("fork").is_empty());
    });
}

#[test]
fn ties_every_helper_run_to_its_owner_and_only_the_first_to_the_caller() {
    run(async {
        let h = plain();
        let (caller, lifetime) = (AbortController::new(), AbortController::new());
        let input = || ClaudeForkInput { signal: Some(caller.signal()), lifetime: Some(lifetime.signal()), ..h.fork_input() };
        assert!(matches!(claude_fork_history(input()).await, HistoryResult::Applied { .. }));
        assert_eq!(h.aborted(), [false, false, false]);
        // A fork that was asked for is not cancelled by its caller.
        caller.abort();
        assert_eq!(h.aborted(), [true, false, false]);
        lifetime.abort();
        assert_eq!(h.aborted(), [true, true, true]);

        // The owner reaches the first inspection by itself, with a caller that never gave up.
        h.calls.borrow_mut().clear();
        let (patient, owner) = (AbortController::new(), AbortController::new());
        claude_fork_history(ClaudeForkInput { signal: Some(patient.signal()), lifetime: Some(owner.signal()), ..h.fork_input() }).await;
        owner.abort();
        assert_eq!(h.aborted(), [true, true, true]);

        // A state read is one inspection: either of the two ends it.
        for by_caller in [true, false] {
            h.calls.borrow_mut().clear();
            let (asking, owning) = (AbortController::new(), AbortController::new());
            claude_history_state(ClaudeHistoryStateInput { signal: Some(asking.signal()), lifetime: Some(owning.signal()), ..h.state_input() }).await;
            assert_eq!(h.aborted(), [false]);
            if by_caller {
                asking.abort()
            } else {
                owning.abort()
            }
            assert_eq!(h.aborted(), [true]);
        }
    });
}

#[test]
fn takes_a_refusal_before_the_helper_wrote_as_a_refusal() {
    run(async {
        let empty = Scripted::new(vec![system()], Box::new(|_, _| None));
        assert_eq!(reason(&claude_fork_history(empty.fork_input()).await), HistoryRejection::NotReady);
        assert!(empty.asked("fork").is_empty());

        let on_fork = |outcome: ClaudeHistoryHelperOutcome| scripted(move |request, _| (request.operation == "fork").then(|| outcome.clone()));
        let changed = on_fork(refuse("validate", "source_changed"));
        assert_eq!(reason(&claude_fork_history(changed.fork_input()).await), HistoryRejection::SourceChanged);
        let gone = on_fork(refuse("validate", "anchor_missing"));
        let result = claude_fork_history(ClaudeForkInput { anchor: Some(through(2)), ..gone.fork_input() }).await;
        assert_eq!(reason(&result), HistoryRejection::AnchorUnavailable);
        let never = on_fork(NotStarted("spawn ENOENT".to_owned()));
        assert_eq!(reason(&claude_fork_history(never.fork_input()).await), HistoryRejection::NotReady);
    });
}

#[test]
fn does_not_know_the_outcome_of_a_fork_that_may_exist_and_never_asks_again() {
    fn on_fork(outcome: ClaudeHistoryHelperOutcome) -> Override {
        Box::new(move |request, _| (request.operation == "fork").then(|| outcome.clone()))
    }
    fn on_third(outcome: ClaudeHistoryHelperOutcome) -> Override {
        Box::new(move |_, call| (call == 3).then(|| outcome.clone()))
    }
    let cases: [(Override, Option<&str>); 6] = [
        (on_fork(refuse("fork", "fork_unconfirmed")), None),
        (on_fork(Lost("killed".to_owned())), None),
        (on_fork(found(SOURCE, None, None, None)), None),
        (on_third(refuse("inspect", "session_unreadable")), Some(FIRST_FORK)),
        (on_third(Lost("killed".to_owned())), Some(FIRST_FORK)),
        (on_third(found(FIRST_FORK, Some(vec![u(1), a(1)]), None, Some("h"))), Some(FIRST_FORK)),
    ];
    run(async {
        for (index, (replace, candidate)) in cases.into_iter().enumerate() {
            let h = Scripted::new(conversation(), replace);
            let result = claude_fork_history(h.fork_input()).await;
            let HistoryResult::Unknown { candidate_session_id, .. } = result else { panic!("{index}: {result:?}") };
            assert_eq!((candidate_session_id.as_deref(), h.asked("fork").len()), (candidate, 1), "{index}");
        }
    });
}

#[test]
fn reuses_only_verified_unchanged_inspections() {
    let root = std::env::temp_dir().join(format!("tarobot-claude-preview-{}", tb_js::hash::uuid()));
    std::fs::create_dir_all(root.join("work")).unwrap();
    let home = std::fs::canonicalize(&root).unwrap();
    let workspace = home.join("work").to_str().unwrap().to_owned();
    let project = home.join("projects").join(workspace.replace(|ch: char| !ch.is_ascii_alphanumeric(), "-"));
    std::fs::create_dir_all(&project).unwrap();
    let transcript = project.join(format!("{SOURCE}.jsonl"));
    std::fs::write(&transcript, "fixture").unwrap();
    super::run_in_real_time(async {
        let (h, cache) = (plain(), ClaudeHistoryReadCache::default());
        let inspect = async || cache.read(home.to_str().unwrap(), ClaudeHistoryStateInput { workspace: workspace.clone(), ..h.state_input() }).await;
        let first = inspect().await;
        assert_eq!(first.head, Some(h.head(SOURCE)));
        assert_eq!(inspect().await, first);
        assert_eq!(h.calls.borrow().len(), 1);
        std::fs::write(&transcript, "fixture changed").unwrap();
        inspect().await;
        inspect().await;
        assert_eq!(h.calls.borrow().len(), 2);
        std::fs::remove_file(&transcript).unwrap();
        inspect().await;
        inspect().await;
        assert_eq!(h.calls.borrow().len(), 4);
    });
    std::fs::remove_dir_all(&root).unwrap();
}

struct Process {
    fake: FakeChild,
    helper: ClaudeHistoryHelper,
    spawned: Rc<RefCell<Vec<(String, Vec<String>, Option<String>, Env)>>>,
}

fn process(timeout_ms: Option<u64>) -> Process {
    let fake = FakeChild::new(0);
    let spawned: Rc<RefCell<Vec<(String, Vec<String>, Option<String>, Env)>>> = Rc::default();
    let (seen, child) = (spawned.clone(), fake.child.clone());
    let spawn: SpawnFn = Rc::new(move |file, args, options| {
        seen.borrow_mut().push((file.to_owned(), args.to_vec(), options.cwd, options.env.unwrap()));
        Ok(child.clone())
    });
    let node = NodeRuntime { executable: "/built/node".to_owned(), electron: false };
    let helper = spawn_claude_history_helper("/built/helper.js", HelperOptions { timeout_ms, spawn: Some(spawn), node: Some(node) });
    Process { fake, helper, spawned }
}

fn inspection() -> ClaudeHistoryRequest {
    ClaudeHistoryRequest {
        operation: "inspect",
        session_id: SOURCE.to_owned(),
        workspace: WORKSPACE.to_owned(),
        summary_only: false,
        expected_head: None,
        up_to_message_id: None,
    }
}

/// The outcome once there is one.
fn watch(outcome: Promise<ClaudeHistoryHelperOutcome>) -> Rc<RefCell<Option<ClaudeHistoryHelperOutcome>>> {
    let settled: Rc<RefCell<Option<ClaudeHistoryHelperOutcome>>> = Rc::default();
    let out = settled.clone();
    spawn(async move { *out.borrow_mut() = Some(outcome.await.unwrap()) });
    settled
}

#[test]
fn a_helper_gets_one_request_and_its_record_is_read_at_close() {
    run(async {
        let p = process(None);
        let input = p.fake.input();
        let outcome = watch((p.helper)(inspection(), env(), None));
        settle().await;
        let record = json!({ "v": 1, "ok": true, "sessionId": SOURCE, "messages": [{ "uuid": u(1).uuid, "type": "user" }], "head": "h" });
        p.fake.stdout().write(record.to_string());
        settle().await;
        assert_eq!(*outcome.borrow(), None);
        p.fake.exit(Some(0), None);
        settle().await;
        assert_eq!(*outcome.borrow(), Some(found(SOURCE, Some(vec![u(1)]), None, Some("h"))));
        let request = json!({ "v": 1, "operation": "inspect", "sessionId": SOURCE, "workspace": WORKSPACE });
        assert_eq!(*input.borrow(), format!("{request}\n"));
        let spawned = p.spawned.borrow();
        let (file, args, cwd, given) = &spawned[0];
        assert_eq!((file.as_str(), args.as_slice(), cwd.as_deref()), ("/built/node", ["/built/helper.js".to_owned()].as_slice(), Some(WORKSPACE)));
        assert!(given.iter().eq(env().iter()));
    });
}

#[test]
fn a_helper_that_never_ran_is_not_one_that_said_nothing() {
    run(async {
        let failing: SpawnFn = Rc::new(|_, _, _| Err(JsError::new("spawn ENOENT")));
        let node = NodeRuntime { executable: "/built/node".to_owned(), electron: false };
        let helper = spawn_claude_history_helper("/built/helper.js", HelperOptions { spawn: Some(failing), node: Some(node), timeout_ms: None });
        assert_eq!(helper(inspection(), env(), None).await.unwrap(), NotStarted("spawn ENOENT".to_owned()));

        let silent = process(None);
        let outcome = watch((silent.helper)(inspection(), env(), None));
        settle().await;
        silent.fake.exit(Some(1), None);
        settle().await;
        assert_eq!(*outcome.borrow(), Some(Lost("Claude history helper ended with code 1 and no usable answer".to_owned())));
    });
}

/// A run is stopped by any of its signals, also by one made only for it.
#[test]
fn a_killed_helper_is_waited_for() {
    run(async {
        for derived in [false, true] {
            let (p, stop) = (process(None), AbortController::new());
            let signal = if derived { AbortSignal::any([AbortController::new().signal(), stop.signal()]) } else { stop.signal() };
            let outcome = watch((p.helper)(inspection(), env(), Some(signal)));
            settle().await;
            // A complete record is already out when the helper is killed: whether it had finished is no longer known.
            p.fake.stdout().write(json!({ "v": 1, "ok": true, "sessionId": SOURCE }).to_string());
            settle().await;
            stop.abort();
            settle().await;
            assert_eq!((p.fake.signals().len(), outcome.borrow().clone()), (1, None), "derived: {derived}");
            p.fake.exit(None, None);
            settle().await;
            assert_eq!(*outcome.borrow(), Some(Lost("cancelled while the helper was running".to_owned())));
        }
    });
}

#[test]
fn a_helper_that_takes_too_long_is_killed_and_waited_for() {
    run(async {
        let p = process(Some(20_000));
        let outcome = watch((p.helper)(inspection(), env(), None));
        settle().await;
        tokio::time::advance(Duration::from_millis(20_001)).await;
        settle().await;
        assert_eq!((p.fake.signals().len(), outcome.borrow().clone()), (1, None));
        p.fake.exit(None, None);
        settle().await;
        assert_eq!(*outcome.borrow(), Some(Lost("Claude history helper gave no answer within 20 seconds".to_owned())));
    });
}
