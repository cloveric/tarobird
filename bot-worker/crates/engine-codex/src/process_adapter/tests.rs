//! Native history around `codex exec`. The app-server behind it is the real
//! adapter; only its child is scripted.
use std::rc::Rc;

use tb_engine_api::{
    EngineAdapter, HistoryAnchor, HistoryBlocked, HistoryBoundary, HistoryChange, HistoryRejection, HistoryResult, HistoryState, HistoryStateInput, Method,
    UserMessageInput,
};
use tb_js::{AbortController, JsError, Promise, Res, json};

use super::{ProcessCodexAdapter, ProcessCodexOptions};
use crate::test_peer::{Peer, run, settle};

fn adapter(peer: &Peer) -> ProcessCodexAdapter {
    let options = ProcessCodexOptions {
        child_env: Some(Default::default()),
        spawn: Some(peer.spawn()),
        workspace_path: Some("/srv/fixture".to_owned()),
        ..Default::default()
    };
    ProcessCodexAdapter::new("codex", options)
}

/// Runs in the background, like a promise nobody awaits yet.
fn start<T: Clone + 'static, F: Future<Output = Res<T>> + 'static>(adapter: &ProcessCodexAdapter, work: impl FnOnce(ProcessCodexAdapter) -> F) -> Promise<T> {
    Promise::start(work(adapter.clone()))
}

fn state(adapter: &ProcessCodexAdapter, input: HistoryStateInput) -> Promise<HistoryState> {
    start(adapter, |adapter| async move { adapter.get_history_state("source", input).await })
}

fn fork(adapter: &ProcessCodexAdapter, input: HistoryChange) -> Promise<HistoryResult> {
    start(adapter, |adapter| async move { adapter.fork_history("source", input).await })
}

fn says(adapter: &ProcessCodexAdapter, input: UserMessageInput) -> Promise<String> {
    start(adapter, |adapter| async move { adapter.send_user_message("source", input).await.map(|response| response.text) })
}

fn text(text: &str) -> UserMessageInput {
    UserMessageInput { text: text.to_owned(), ..Default::default() }
}

fn exec_starts(peer: &Peer) -> usize {
    peer.starts_with().iter().filter(|(args, _)| args[0] == "exec").count()
}

fn blocked(blocked: HistoryBlocked) -> HistoryState {
    HistoryState { blocked: Some(blocked), ..Default::default() }
}

const WHOLE_FORK_ONLY: Option<(bool, bool)> = Some((true, false));

#[test]
fn a_preview_starts_no_helper_however_often_it_is_asked_for() {
    run(async {
        let peer = Peer::default();
        let adapter = adapter(&peer);
        assert_eq!(adapter.get_history_preview("tarobot-1", None), Some(blocked(HistoryBlocked::NotReady)));
        for _ in 0..10 {
            assert_eq!(adapter.get_history_preview("source", None), Some(HistoryState { fork: WHOLE_FORK_ONLY, ..Default::default() }));
        }
        adapter.running_turns.set(1);
        assert_eq!(adapter.get_history_preview("source", None).unwrap().blocked, Some(HistoryBlocked::Busy));
        assert_eq!(peer.starts(), 0);
        adapter.running_turns.set(0);
        assert_eq!(state(&adapter, Default::default()).await.unwrap().head.as_deref(), Some("turn-1"));
        assert_eq!(peer.starts(), 1);
    });
}

#[test]
fn only_the_whole_thread_can_be_forked_and_nothing_rewound() {
    run(async {
        let peer = Peer::default();
        let adapter = adapter(&peer);
        let input = HistoryStateInput { workspace_override: Some("/srv/ws".to_owned()), ..Default::default() };
        let expected = HistoryState { head: Some("turn-1".to_owned()), fork: WHOLE_FORK_ONLY, ..Default::default() };
        assert_eq!(state(&adapter, input).await.unwrap(), expected);
        assert!(!adapter.supports(Method::RewindHistory));
        assert_eq!(peer.starts_with()[0].1.cwd.as_deref(), Some("/srv/ws"));
        assert!(peer.all_ended() && peer.starts() == 1);
    });
}

#[test]
fn what_blocks_the_app_server_is_passed_on() {
    run(async {
        let peer = Peer::default();
        peer.refuses("thread/resume", "no rollout found for thread id source");
        assert_eq!(state(&adapter(&peer), Default::default()).await.unwrap(), blocked(HistoryBlocked::SourceMissing));

        let peer = Peer::default();
        peer.answers(
            "thread/goal/get",
            json!({ "goal": { "threadId": "source", "objective": "fixture", "status": "active", "tokensUsed": 0, "timeUsedSeconds": 0 } }),
        );
        assert_eq!(state(&adapter(&peer), Default::default()).await.unwrap().blocked, Some(HistoryBlocked::GoalActive));
    });
}

#[test]
fn a_fork_goes_through_an_app_server_that_ends_with_it() {
    run(async {
        let peer = Peer::default();
        peer.answers("thread/turns/list", json!({ "data": [{ "id": "turn-3", "status": "completed" }], "nextCursor": null }));
        let result = fork(&adapter(&peer), HistoryChange { expected_head: Some(Some("turn-3".to_owned())), ..Default::default() }).await.unwrap();
        let expected = HistoryResult::Applied {
            session_id: "fork-1".to_owned(),
            head: Some("turn-3".to_owned()),
            boundary: HistoryBoundary::Whole,
            excluded_input_ids: None,
        };
        assert_eq!(result, expected);
        assert_eq!(peer.requests("thread/fork").len(), 1);
        assert!(peer.all_ended() && peer.starts() == 1);

        // The thread moved on since the user looked at it.
        let result = fork(&adapter(&peer), HistoryChange { expected_head: Some(Some("turn-2".to_owned())), ..Default::default() }).await.unwrap();
        assert!(matches!(result, HistoryResult::Rejected { reason: HistoryRejection::SourceChanged, .. }), "{result:?}");
        assert_eq!(peer.requests("thread/fork").len(), 1);
    });
}

#[test]
fn a_fork_at_a_turn_is_refused_without_an_app_server() {
    run(async {
        let peer = Peer::default();
        let anchor = HistoryAnchor {
            session_id: "source".to_owned(),
            input_id: "turn-2".to_owned(),
            rewind: true,
            fork: true,
            fork_boundary: Some(HistoryBoundary::AfterTurn),
            data: None,
        };
        let result = fork(&adapter(&peer), HistoryChange { anchor: Some(anchor), ..Default::default() }).await.unwrap();
        assert_eq!(result, HistoryResult::rejected(HistoryRejection::Unsupported));
        assert_eq!(peer.starts(), 0);
    });
}

/// The app-server could not see such a turn.
#[test]
fn its_own_running_turn_keeps_history_busy() {
    run(async {
        let peer = Peer::default();
        let adapter = adapter(&peer);
        adapter.running_turns.set(1);
        assert_eq!(state(&adapter, Default::default()).await.unwrap(), blocked(HistoryBlocked::Busy));
        assert_eq!(fork(&adapter, Default::default()).await.unwrap(), HistoryResult::rejected(HistoryRejection::Busy));
        assert_eq!(peer.starts(), 0);
    });
}

#[test]
fn a_turn_counts_as_running_until_it_has_ended_however_that_was() {
    run(async {
        let adapter: Rc<std::cell::OnceCell<ProcessCodexAdapter>> = Rc::default();
        let running = adapter.clone();
        let fails = Rc::new(move |_: &str, _: &[String], _| {
            assert_eq!(running.get().unwrap().running_turns.get(), 1);
            Err(JsError::new("exec failed"))
        });
        let options = ProcessCodexOptions { child_env: Some(Default::default()), spawn: Some(fails), ..Default::default() };
        let adapter = adapter.get_or_init(|| ProcessCodexAdapter::new("codex", options));
        let error = says(adapter, text("hello")).await.unwrap_err();
        assert!(error.message().contains("exec failed"), "{}", error.message());
        assert_eq!(adapter.running_turns.get(), 0);
    });
}

#[test]
fn no_turn_starts_beside_a_fork() {
    run(async {
        let peer = Peer::default();
        peer.holds("thread/goal/get");
        let adapter = adapter(&peer);
        let forking = fork(&adapter, Default::default());
        peer.asked("thread/goal/get", 1).await;
        assert!(says(&adapter, text("racing")).await.is_err());
        peer.release();
        assert!(matches!(forking.await.unwrap(), HistoryResult::Applied { .. }));
        assert_eq!(exec_starts(&peer), 0);
    });
}

#[test]
fn a_turn_waits_for_a_read_and_its_sender_can_give_that_up() {
    run(async {
        let (peer, stop) = (Peer::default(), AbortController::new());
        peer.holds("thread/turns/list");
        let adapter = adapter(&peer);
        let reading = state(&adapter, Default::default());
        peer.asked("thread/turns/list", 1).await;

        let given_up = says(&adapter, UserMessageInput { abort_signal: Some(stop.signal()), ..text("cancelled") });
        settle().await;
        stop.abort_with(JsError::new("caller stopped"));
        assert_eq!(given_up.await.unwrap_err().message(), "caller stopped");

        let queued = says(&adapter, text("queued"));
        settle().await;
        assert_eq!(exec_starts(&peer), 0);
        peer.release();
        reading.await.unwrap();
        assert_eq!(queued.await.unwrap(), "said by exec");
        assert_eq!(exec_starts(&peer), 1);
    });
}

#[test]
fn a_turn_that_waits_is_not_let_go_by_the_end_of_the_adapter() {
    run(async {
        let peer = Peer::default();
        peer.holds("thread/turns/list");
        let adapter = adapter(&peer);
        let reading = state(&adapter, Default::default());
        peer.asked("thread/turns/list", 1).await;
        let queued = says(&adapter, text("never send"));
        settle().await;
        adapter.destroy().await.unwrap();
        reading.await.unwrap();
        assert_eq!(queued.await.unwrap_err().message(), "Codex history operation cancelled");
        assert_eq!(exec_starts(&peer), 0);
    });
}

/// `destroy` right after the call: whether or not the helper was started
/// already, it has ended afterwards and nothing was submitted.
#[test]
fn a_helper_ends_with_its_adapter() {
    run(async {
        let peer = Peer::default();
        let adapter = adapter(&peer);
        let forking = fork(&adapter, Default::default());
        assert!(adapter.has_pending_native_work());
        adapter.destroy().await.unwrap();
        assert_eq!(forking.await.unwrap(), HistoryResult::rejected(HistoryRejection::NotReady));
        assert!(peer.all_ended());
        assert_eq!(peer.kills(), peer.starts());
        assert!(peer.requests("thread/fork").is_empty());
        assert!(!adapter.has_pending_native_work());
    });
}

/// A helper that does not go away stays visible as work, and `destroy` says so.
#[test]
fn a_helper_that_does_not_exit_stays_pending_work() {
    run(async {
        let peer = Peer::default();
        peer.delays_exits();
        let adapter = adapter(&peer);
        let reading = state(&adapter, Default::default());
        peer.asked("thread/goal/get", 1).await;
        let error = adapter.destroy().await.unwrap_err();
        assert_eq!(error.message(), "Codex history helper did not exit");
        assert_eq!(reading.await.unwrap(), blocked(HistoryBlocked::NotReady));
        assert!(adapter.has_pending_native_work());
        peer.release_exits();
        settle().await;
        assert!(!adapter.has_pending_native_work());
    });
}
