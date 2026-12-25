//! From `tests/board-store.test.ts`, `board-service.test.ts` and the parts of
//! `board-phase2.test.ts` that reach operations the worker has.
mod support;

use support::{Folder, execute, query, run};
use tb_board::board_service::{BOARD_DOMAIN_ERROR, BoardService};
use tb_board::board_store::{
    BoardArtifactInput, BoardMutationOptions, BoardPlanInput, BoardPlanTaskInput, BoardReviewInput, BoardTaskActor, BoardTaskEditUpdate, BoardTaskInput,
    BoardTaskPriority, BoardTaskRecord, BoardTaskRunStatus, BoardTaskStatus, BoardTaskWorkspace, BoardTaskWorkspaceMode, BoardWipLimitsPatch, ChecklistInput,
    RecoverStaleRunsInput,
};
use tb_js::json::{Value, ValueExt};
use tb_js::{JsError, Res, json, time};

fn actor() -> BoardTaskActor {
    BoardTaskActor::new(-100123, 42, None, "chat:-100123")
}
fn new_task(title: &str) -> BoardTaskInput {
    BoardTaskInput::new(title, actor())
}
fn plain() -> BoardMutationOptions {
    BoardMutationOptions::default()
}
fn keyed(key: &str) -> BoardMutationOptions {
    BoardMutationOptions { idempotency_key: Some(key.to_owned()), ..plain() }
}
fn at(revision: i64, offset_ms: i64) -> BoardMutationOptions {
    let now = time::parse("2026-09-09T08:00:00.000Z").unwrap() + offset_ms;
    BoardMutationOptions { expected_revision: Some(revision), now: Some(now), ..plain() }
}
fn on_error<T>(result: Res<T>) -> JsError {
    result.err().expect("an error")
}
async fn get(board: &BoardService, id: &str) -> BoardTaskRecord {
    board.get_task(id).await.unwrap().expect("the task")
}
fn events(folder: &Folder, id: &str, event_type: &str) -> usize {
    query(folder, &format!("SELECT * FROM events WHERE task_id = '{id}' AND event_type = '{event_type}'")).len()
}

#[test]
fn creates_durable_tasks_with_sequential_ids() {
    let folder = Folder::new("store");
    run(async {
        let board = BoardService::new(folder.path());
        assert_eq!(board.create_task(new_task("Draft launch plan"), plain()).await.unwrap().id, "B1");
        assert_eq!(board.create_task(new_task("Review launch plan"), plain()).await.unwrap().id, "B2");
        let tasks = BoardService::new(folder.path()).list_tasks(None).await.unwrap();
        let seen: Vec<_> = tasks.iter().map(|task| (task.id.as_str(), task.title.as_str(), task.status)).collect();
        assert_eq!(seen, [("B1", "Draft launch plan", BoardTaskStatus::Todo), ("B2", "Review launch plan", BoardTaskStatus::Todo)]);
    });
}

#[test]
fn promotes_dependents_when_their_dependencies_are_done() {
    let folder = Folder::new("store");
    run(async {
        let board = BoardService::new(folder.path());
        board.create_task(new_task("Design API"), plain()).await.unwrap();
        board.create_task(new_task("Build API"), plain()).await.unwrap();
        board.add_dependency("B2", "B1", plain()).await.unwrap();
        assert!(on_error(board.start_task("B2", plain()).await).message().contains("unmet dependencies"));
        assert_eq!(get(&board, "B2").await.status, BoardTaskStatus::Todo);

        board.start_task("B1", plain()).await.unwrap();
        let result = board.complete_task("B1", Some("API design accepted"), plain()).await.unwrap();
        assert_eq!(result.promoted_task_ids, ["B2"]);
        let design = get(&board, "B1").await;
        assert_eq!((design.status, design.summary.as_deref()), (BoardTaskStatus::Done, Some("API design accepted")));
        let build = get(&board, "B2").await;
        assert_eq!((build.status, build.dependencies), (BoardTaskStatus::Ready, vec!["B1".to_owned()]));
    });
}

#[test]
fn serializes_writes_of_separate_stores() {
    let folder = Folder::new("store");
    run(async {
        let stores: Vec<_> = (0..12).map(|_| BoardService::new(folder.path())).collect();
        let started: Vec<_> =
            stores.into_iter().map(|board| tb_js::Promise::start(async move { board.create_task(new_task("Task"), plain()).await })).collect();
        let mut ids = Vec::new();
        for task in started {
            ids.push(task.await.unwrap().id);
        }
        ids.sort_by_key(|id| id[1..].parse::<u32>().unwrap());
        assert_eq!(ids, (1..=12).map(|id| format!("B{id}")).collect::<Vec<_>>());
    });
}

#[test]
fn rejects_dependency_cycles_and_oversized_plans() {
    let folder = Folder::new("store");
    run(async {
        let board = BoardService::new(folder.path());
        let planned = |key: &str, after: &[&str]| BoardPlanTaskInput {
            key: key.to_owned(),
            title: format!("Do {key}"),
            depends_on: after.iter().map(|key| (*key).to_owned()).collect(),
            ..BoardPlanTaskInput::default()
        };
        let plan = |tasks| BoardPlanInput { created_by: actor(), tasks };
        let error = on_error(board.create_plan(plan(vec![planned("design", &["build"]), planned("build", &["design"])]), plain()).await);
        assert_eq!(error.message(), "board dependency cycle rejected: B1 -> B2 -> B1");
        let many = (0..51).map(|index| planned(&index.to_string(), &[])).collect();
        assert!(on_error(board.create_plan(plan(many), plain()).await).message().contains("at most 50 tasks"));
        assert!(board.list_tasks(None).await.unwrap().is_empty());

        let first = BoardPlanTaskInput {
            assignee: Some("planner".into()),
            priority: Some(BoardTaskPriority::High),
            acceptance_criteria: vec!["API shape agreed".into()],
            ..planned("design", &[])
        };
        let second = BoardPlanTaskInput { assignee: Some("writer".into()), labels: vec!["implementation".into()], ..planned("build", &["design"]) };
        let tasks = board.create_plan(plan(vec![first, second]), plain()).await.unwrap();
        assert_eq!(tasks.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), ["B1", "B2"]);
        let build = get(&board, "B2").await;
        assert_eq!((build.assignee.as_deref(), build.dependencies, build.labels), (Some("writer"), vec!["B1".to_owned()], vec!["implementation".to_owned()]));

        board.create_task(new_task("Third"), plain()).await.unwrap();
        board.add_dependency("B3", "B2", plain()).await.unwrap();
        assert!(on_error(board.add_dependency("B1", "B3", plain()).await).message().contains("dependency cycle"));
        assert!(get(&board, "B1").await.dependencies.is_empty());
    });
}

#[test]
fn keeps_task_state_apart_from_run_history() {
    let folder = Folder::new("store");
    run(async {
        let board = BoardService::new(folder.path());
        board.create_task(new_task("Build worker"), plain()).await.unwrap();
        let running = board.start_task("B1", plain()).await.unwrap();
        assert_eq!((running.status, running.active_run().unwrap().id.as_str()), (BoardTaskStatus::Running, "R1"));
        assert!(on_error(board.start_task("B1", plain()).await).message().contains("already running"));

        let failed = board.fail_task("B1", "test failed", plain()).await.unwrap();
        assert_eq!((failed.status, failed.blocked_reason.as_deref()), (BoardTaskStatus::Blocked, Some("test failed")));
        board.unblock_task("B1", plain()).await.unwrap();
        board.start_task("B1", plain()).await.unwrap();
        board.complete_task("B1", Some("worker shipped"), plain()).await.unwrap();

        let task = get(&board, "B1").await;
        assert_eq!((task.status, task.summary.as_deref()), (BoardTaskStatus::Done, Some("worker shipped")));
        let runs: Vec<_> = task.runs.iter().map(|run| (run.id.as_str(), run.status, run.error.as_deref(), run.summary.as_deref())).collect();
        assert_eq!(runs, [("R1", BoardTaskRunStatus::Failed, Some("test failed"), None), ("R2", BoardTaskRunStatus::Done, None, Some("worker shipped"))]);
    });
}

#[test]
fn holds_reviewed_work_until_it_is_approved() {
    let folder = Folder::new("store");
    run(async {
        let board = BoardService::new(folder.path());
        board.create_task(new_task("Implement worker"), plain()).await.unwrap();
        board.create_task(new_task("Document worker"), plain()).await.unwrap();
        board.add_dependency("B2", "B1", plain()).await.unwrap();
        board.set_review_gate("B1", BoardReviewInput { required: true, reviewer: Some("reviewer".into()) }, plain()).await.unwrap();
        assert!(on_error(board.complete_task("B1", Some("never started"), plain()).await).message().contains("cannot be completed from todo"));
        assert!(get(&board, "B1").await.runs.is_empty());

        board.start_task("B1", plain()).await.unwrap();
        assert!(board.complete_task("B1", Some("implemented"), plain()).await.unwrap().promoted_task_ids.is_empty());
        let task = get(&board, "B1").await;
        assert_eq!((task.status, task.runs[0].status, task.completed_at), (BoardTaskStatus::Review, BoardTaskRunStatus::ReviewRequested, None));
        assert_eq!(get(&board, "B2").await.status, BoardTaskStatus::Todo);
        assert!(on_error(board.start_task("B1", plain()).await).message().contains("cannot be started from review"));
        assert!(on_error(board.mark_ready("B1", plain()).await).message().contains("cannot be marked ready from review"));

        assert_eq!(board.approve_task("B1", plain()).await.unwrap().promoted_task_ids, ["B2"]);
        let approved = get(&board, "B1").await;
        assert_eq!((approved.status, approved.runs[0].status), (BoardTaskStatus::Done, BoardTaskRunStatus::ReviewRequested));
        assert_eq!(get(&board, "B2").await.status, BoardTaskStatus::Ready);

        // Repeated commands leave the finished task and its history alone.
        let history = query(&folder, "SELECT * FROM events").len();
        assert!(on_error(board.complete_task("B1", Some("again"), plain()).await).message().contains("cannot be completed from done"));
        assert_eq!(get(&board, "B1").await, approved);
        assert_eq!(query(&folder, "SELECT * FROM events").len(), history);
    });
}

#[test]
fn replays_idempotent_calls_after_the_task_moved_on() {
    let folder = Folder::new("store");
    run(async {
        let board = BoardService::new(folder.path());
        board.create_task(new_task("Idempotent"), plain()).await.unwrap();
        board.start_task("B1", plain()).await.unwrap();
        board.block_task("B1", "waiting on API", keyed("block-B1")).await.unwrap();
        board.unblock_task("B1", plain()).await.unwrap();
        board.start_task("B1", plain()).await.unwrap();
        let first = board.complete_task("B1", Some("finished"), keyed("complete-B1")).await.unwrap();
        assert_eq!(board.complete_task("B1", Some("ignored"), keyed("complete-B1")).await.unwrap(), first);
        assert_eq!(events(&folder, "B1", "task.run_completed"), 1);

        assert_eq!(board.block_task("B1", "waiting on API", keyed("block-B1")).await.unwrap(), first.task);
        assert_eq!(events(&folder, "B1", "task.blocked"), 1);
        // A fresh request is still checked against the current state.
        assert!(on_error(board.block_task("B1", "late", keyed("late")).await).message().contains("cannot be blocked from done"));
        board.create_task(new_task("Other"), plain()).await.unwrap();
        let error = on_error(board.block_task("B2", "reuse", keyed("block-B1")).await);
        assert_eq!(error.message(), "idempotency key belongs to a different task block");
    });
}

#[test]
fn blocking_closes_the_run_so_the_task_can_start_again() {
    let folder = Folder::new("store");
    run(async {
        let board = BoardService::new(folder.path());
        board.create_task(new_task("Long worker"), plain()).await.unwrap();
        board.start_task("B1", plain()).await.unwrap();
        let blocked = board.block_task("B1", "waiting on API", plain()).await.unwrap();
        assert_eq!((blocked.runs[0].status, blocked.runs[0].error.as_deref()), (BoardTaskRunStatus::Failed, Some("waiting on API")));
        assert!(blocked.runs[0].completed_at.is_some());
        assert!(on_error(board.mark_ready("B1", plain()).await).message().contains("cannot be marked ready from blocked"));
        assert!(on_error(board.start_task("B1", plain()).await).message().contains("cannot be started from blocked"));
        board.unblock_task("B1", plain()).await.unwrap();
        let again = board.start_task("B1", plain()).await.unwrap();
        assert_eq!(again.runs.iter().map(|run| run.status).collect::<Vec<_>>(), [BoardTaskRunStatus::Failed, BoardTaskRunStatus::Running]);
    });
}

#[test]
fn records_heartbeats_and_recovers_stale_runs() {
    let folder = Folder::new("store");
    run(async {
        let board = BoardService::new(folder.path());
        board.create_task(new_task("Long worker"), plain()).await.unwrap();
        board.start_task("B1", plain()).await.unwrap();
        board.heartbeat_task("B1", Some("still working"), time::parse("2026-06-01T00:00:00.000Z"), plain()).await.unwrap();
        let run = get(&board, "B1").await.runs.remove(0);
        assert_eq!((run.last_heartbeat_at.as_deref(), run.heartbeat_note.as_deref()), (Some("2026-06-01T00:00:00.000Z"), Some("still working")));

        let input = RecoverStaleRunsInput { older_than_ms: 900_000.0, now: time::parse("2026-06-01T00:16:00.000Z"), ..RecoverStaleRunsInput::default() };
        let recovered = board.recover_stale_runs(input).await.unwrap();
        assert_eq!(recovered.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), ["B1"]);
        let task = get(&board, "B1").await;
        let reason = "stale board run recovered after 15m without heartbeat";
        assert_eq!((task.status, task.blocked_reason.as_deref(), task.runs[0].error.as_deref()), (BoardTaskStatus::Blocked, Some(reason), Some(reason)));
        assert_eq!(task.runs[0].completed_at.as_deref(), Some("2026-06-01T00:16:00.000Z"));
    });
}

#[test]
fn stores_card_details_and_workspaces() {
    let folder = Folder::new("store");
    run(async {
        let board = BoardService::new(folder.path());
        board.create_task(new_task("Ship docs"), plain()).await.unwrap();
        let update = BoardTaskEditUpdate {
            description: Some("Document the Board workflow".into()),
            acceptance_criteria: Some(vec!["README updated".into(), "model documented".into()]),
            priority: Some(BoardTaskPriority::High),
            labels: Some(vec!["docs".into(), "board".into()]),
            checklist: Some(vec![ChecklistInput::Text("Update README".into())]),
            artifacts: Some(vec![BoardArtifactInput { kind: "summary".into(), value: "Initial note".into() }]),
            ..BoardTaskEditUpdate::default()
        };
        let updated = board.update_task_card("B1", update, plain()).await.unwrap();
        assert_eq!((updated.priority, updated.labels.len(), updated.artifacts[0].value.as_str()), (BoardTaskPriority::High, 2, "Initial note"));
        assert!(on_error(board.update_task_card("B1", BoardTaskEditUpdate::default(), plain()).await).message().contains("at least one field"));

        // Adding a step through a card update keeps what is already done.
        let checked = board.set_checklist_item_done("B1", "c1", true, plain()).await.unwrap().checklist.remove(0);
        assert!(checked.done && checked.completed_at.is_some());
        let checklist = vec![ChecklistInput::Item(checked.clone()), ChecklistInput::Text("Second".into())];
        let update = BoardTaskEditUpdate { checklist: Some(checklist), ..BoardTaskEditUpdate::default() };
        let items = board.update_task_card("B1", update, plain()).await.unwrap().checklist;
        assert_eq!(items[0], checked);
        assert_eq!((items[1].id.as_str(), items[1].text.as_str(), items[1].done), ("C2", "Second", false));

        let workspace = |mode, path: &str| BoardTaskWorkspace { mode, path: Some(path.to_owned()), branch: Some("board/B1".into()) };
        let error = on_error(board.set_task_workspace("B1", workspace(BoardTaskWorkspaceMode::Dir, "relative/project"), plain()).await);
        assert_eq!(error.message(), "board workspace path must be absolute");
        assert_eq!(get(&board, "B1").await.workspace, None);
        let wanted = workspace(BoardTaskWorkspaceMode::Worktree, "/tmp/board/B1");
        board.set_task_workspace("B1", wanted.clone(), plain()).await.unwrap();
        assert_eq!(get(&board, "B1").await.workspace, Some(wanted));
    });
}

#[test]
fn starts_respect_the_limits_of_their_board() {
    let folder = Folder::new("store");
    run(async {
        let board = BoardService::new(folder.path());
        board.get_limits().await.unwrap();
        execute(
            &folder,
            r#"INSERT INTO boards (slug, name, settings_json, created_at, updated_at) VALUES
               ('strict', 'Strict', '{"limits":{"global":1}}', 'c', 'u'), ('wide', 'Wide', '{"limits":{"global":4,"perConversation":4}}', 'c', 'u')"#,
        );
        for slug in ["strict", "wide"] {
            let input = || BoardTaskInput { board_slug: Some(slug.to_owned()), ..new_task("A") };
            let (first, second) = (board.create_task(input(), plain()).await.unwrap(), board.create_task(input(), plain()).await.unwrap());
            board.start_task(&first.id, plain()).await.unwrap();
            let started = board.start_task(&second.id, plain()).await;
            if slug == "strict" {
                assert_eq!(on_error(started).message(), "global WIP limit reached: 1");
            } else {
                assert_eq!(started.unwrap().status, BoardTaskStatus::Running);
            }
        }
        board.set_limits(BoardWipLimitsPatch { global: Some(2.0), per_assignee: Some(1.0), per_conversation: Some(1.0) }, plain()).await.unwrap();
        for id in ["B5", "B6"] {
            board.create_task(new_task("Main"), plain()).await.unwrap();
            board.assign_task(id, "writer", plain()).await.unwrap();
        }
        board.start_task("B5", plain()).await.unwrap();
        assert_eq!(on_error(board.start_task("B6", plain()).await).message(), "assignee WIP limit reached for writer: 1");
    });
}

#[test]
fn starting_ready_work_requires_the_ready_state() {
    let folder = Folder::new("store");
    run(async {
        let board = BoardService::new(folder.path());
        board.create_task(new_task("Task A"), plain()).await.unwrap();
        assert!(on_error(board.start_ready_task("B1", plain()).await).message().contains("must be ready"));
        assert!(get(&board, "B1").await.runs.is_empty());
        board.mark_ready("B1", plain()).await.unwrap();
        assert_eq!(board.start_ready_task("B1", plain()).await.unwrap().active_run().unwrap().id, "R1");
        // Somebody else's run id changes nothing.
        assert_eq!(board.fail_running_run("B1", "R9", "late", plain()).await.unwrap(), None);
        assert_eq!(board.complete_running_run("B1", "R9", None, plain()).await.unwrap(), None);
        assert!(board.complete_running_run("B1", "R1", None, plain()).await.unwrap().is_some());
    });
}

#[test]
fn bounds_stored_summaries() {
    let folder = Folder::new("store");
    run(async {
        let board = BoardService::new(folder.path());
        board.create_task(new_task("Summarize"), plain()).await.unwrap();
        board.start_task("B1", plain()).await.unwrap();
        board.complete_task("B1", Some(&"x".repeat(5000)), plain()).await.unwrap();
        let task = get(&board, "B1").await;
        let summary = task.summary.unwrap();
        assert!(summary.len() == 4000 && summary.ends_with("..."));
        assert_eq!(task.runs[0].summary.as_ref(), Some(&summary));
    });
}

#[test]
fn errors_have_their_domain_class() {
    let folder = Folder::new("service");
    run(async {
        let board = BoardService::new(folder.path());
        let is = |error: JsError, class: &str, code: &str| {
            assert!(error.is(class) && error.is(BOARD_DOMAIN_ERROR), "{error}");
            assert_eq!((error.name(), error.code()), (class, Some(code)));
            assert_eq!(error.cause().map(JsError::message), Some(error.message()));
        };
        is(on_error(board.create_task(new_task(" "), plain()).await), "BoardValidationError", "BOARD_VALIDATION");
        is(on_error(board.assign_task("B999", "worker", plain()).await), "BoardNotFoundError", "BOARD_NOT_FOUND");
        board.create_task(new_task("First"), plain()).await.unwrap();
        board.create_task(new_task("Second"), plain()).await.unwrap();
        board.add_dependency("B2", "B1", plain()).await.unwrap();
        is(on_error(board.add_dependency("B1", "B2", plain()).await), "BoardDependencyConflictError", "BOARD_DEPENDENCY_CONFLICT");
        board.block_task("B1", "waiting", plain()).await.unwrap();
        is(on_error(board.start_task("B1", plain()).await), "BoardInvalidTransitionError", "BOARD_INVALID_TRANSITION");
        let limits = BoardWipLimitsPatch { global: Some(1.0), per_assignee: Some(1.0), per_conversation: Some(1.0) };
        board.set_limits(limits, plain()).await.unwrap();
        board.unblock_task("B1", plain()).await.unwrap();
        board.start_task("B1", plain()).await.unwrap();
        let other = BoardTaskInput::new("Third", BoardTaskActor::new(1, 2, None, "chat:2"));
        board.create_task(other, plain()).await.unwrap();
        is(on_error(board.start_task("B3", plain()).await), "BoardWipLimitError", "BOARD_WIP_LIMIT");
        is(on_error(board.start_task("B3", at(9, 0)).await), "BoardStaleRevisionError", "BOARD_STALE_REVISION");
        execute(&folder, "INSERT INTO claims VALUES ('B3', 'w', 'lease', 'e', 'h', 'c')");
        is(on_error(board.assign_task("B3", "x", plain()).await), "BoardClaimConflictError", "BOARD_CLAIM_CONFLICT");
    });
}

#[test]
fn a_failing_audit_log_does_not_undo_a_commit() {
    let folder = Folder::new("audit");
    run(async {
        let board = BoardService::new(folder.path());
        board.list_tasks(None).await.unwrap();
        std::fs::create_dir(folder.join("audit.log.jsonl")).unwrap();
        let task = board.create_task(new_task("Committed task"), plain()).await.unwrap();
        assert_eq!(get(&board, &task.id).await.title, "Committed task");
        assert_eq!(events(&folder, &task.id, "task.created"), 1);
    });
}

#[test]
fn redacts_credentials_before_they_are_stored() {
    let folder = Folder::new("redact");
    let secrets = ["sk-live-task-123", "bearer-reason-456", "token-heartbeat-789", "secret-summary-012", "actor-token-678", "bearer-label-345"];
    run(async {
        let board = BoardService::new(folder.path());
        let mut created_by = actor();
        created_by.0.insert("metadata".into(), format!("api_key={}", secrets[4]).into());
        let input = BoardTaskInput {
            description: Some(format!("Never retain client_secret={}", secrets[3])),
            labels: vec![format!("Bearer {}", secrets[5])],
            ..BoardTaskInput::new(format!("Inspect api_key={}", secrets[0]), created_by)
        };
        board.create_task(input, plain()).await.unwrap();
        board.start_task("B1", plain()).await.unwrap();
        board.heartbeat_task("B1", Some(&format!("token={}", secrets[2])), None, plain()).await.unwrap();
        board.fail_task("B1", &format!("Authorization: Bearer {}", secrets[1]), plain()).await.unwrap();
        board.unblock_task("B1", plain()).await.unwrap();
        board.start_task("B1", plain()).await.unwrap();
        board.complete_task("B1", Some(&format!("client_secret={}", secrets[3])), plain()).await.unwrap();
        let stored = format!("{} {}", get(&board, "B1").await.to_value(), support::dump(folder.path()));
        for secret in secrets {
            assert!(!stored.contains(secret), "{secret}");
        }
        assert!(stored.contains("[redacted]"));
    });
}

#[test]
fn revisions_and_keys_guard_every_change() {
    let folder = Folder::new("revisions");
    run(async {
        let board = BoardService::new(folder.path());
        let describe = |text: &str| BoardTaskEditUpdate { description: Some(text.to_owned()), ..BoardTaskEditUpdate::default() };
        let with_key = |options, key: &str| BoardMutationOptions { idempotency_key: Some(key.to_owned()), ..options };
        let task = board.create_task(new_task("Compatibility"), plain()).await.unwrap();
        let edited = board.update_task_card("B1", describe("eventful"), with_key(at(task.revision, 1), "edit")).await.unwrap();
        let replay = board.update_task_card("B1", describe("must not overwrite"), with_key(at(task.revision, 2), "edit")).await.unwrap();
        assert_eq!((replay.description.as_deref(), replay.revision), (Some("eventful"), edited.revision));
        let assigned = board.assign_task("B1", "worker-a", at(edited.revision, 3)).await.unwrap();
        let ready = board.mark_ready("B1", with_key(at(assigned.revision, 4), "ready")).await.unwrap();
        let running = board.start_ready_task("B1", with_key(at(ready.task.revision, 5), "start")).await.unwrap();
        board.block_task("B1", "manual pause", with_key(at(running.revision, 6), "block")).await.unwrap();
        let types: Vec<Value> = query(&folder, "SELECT event_type FROM events ORDER BY sequence").iter().map(|row| row["event_type"].clone()).collect();
        let expected = ["task.created", "task.edited", "task.reassigned", "task.marked_ready", "task.run_started", "task.blocked"];
        assert_eq!(Value::from(types), json!(expected));

        // Two services that both saw the same revision: one of them wins.
        let other = BoardService::new(folder.path());
        let revision = get(&board, "B1").await.revision;
        let options = || BoardMutationOptions { expected_revision: Some(revision), ..plain() };
        let (first, second) =
            tokio::join!(board.update_task_card("B1", describe("first"), options()), other.update_task_card("B1", describe("second"), options()));
        assert!(first.is_ok() != second.is_ok());
        assert_eq!(first.err().or(second.err()).unwrap().name(), "BoardStaleRevisionError");
    });
}

/// Another process that keeps the write lock delays the call, not the worker.
#[test]
fn waiting_for_the_database_leaves_the_event_loop_free() {
    let folder = Folder::new("busy");
    run(async {
        let board = BoardService::new(folder.path());
        board.create_task(new_task("First"), plain()).await.unwrap();
        let holder = rusqlite::Connection::open(folder.join("kanban.sqlite")).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let writer = board.clone();
        let started = time::monotonic_ms();
        let waiting = tb_js::Promise::start(async move { writer.create_task(new_task("Second"), plain()).await });
        let (mut ticks, mut longest, mut last) = (0, 0.0_f64, started);
        while ticks < 40 {
            time::sleep(5).await;
            let now = time::monotonic_ms();
            longest = longest.max(now - last);
            last = now;
            ticks += 1;
        }
        assert!(!waiting.is_settled());
        assert!(longest < 100.0, "the event loop stood still for {longest} ms");
        // Reading is not held up at all.
        assert_eq!(board.list_tasks(None).await.unwrap().len(), 1);
        holder.execute_batch("COMMIT").unwrap();
        assert_eq!(waiting.await.unwrap().id, "B2");

        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let started = time::monotonic_ms();
        let error = on_error(board.create_task(new_task("Third"), plain()).await);
        assert_eq!((error.name(), error.message()), ("BoardStorageError", "SQLITE_BUSY: database is locked"));
        assert_eq!(error.cause().and_then(JsError::code), Some("SQLITE_BUSY"));
        let waited = time::monotonic_ms() - started;
        // SQLite adds up the pauses it asked for; a busy machine makes them longer.
        assert!((4_500.0..30_000.0).contains(&waited), "{waited}");
        holder.execute_batch("ROLLBACK").unwrap();
        assert_eq!(board.create_task(new_task("Fourth"), plain()).await.unwrap().id, "B3");
    });
}

#[test]
fn a_dropped_call_still_finishes_and_keeps_the_order() {
    let folder = Folder::new("dropped");
    run(async {
        let board = BoardService::new(folder.path());
        let one = board.clone();
        let task = tokio::task::spawn_local(async move { one.create_task(new_task("First"), plain()).await });
        time::sleep(1).await;
        task.abort();
        let second = board.create_task(new_task("Second"), plain()).await.unwrap();
        assert_eq!(second.id, "B2");
        let titles: Vec<Value> = query(&folder, "SELECT title FROM tasks ORDER BY id").iter().filter_map(|row| row.prop("title").cloned()).collect();
        assert_eq!(Value::from(titles), json!(["First", "Second"]));
    });
}
