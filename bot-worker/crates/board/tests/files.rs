//! From `tests/board-sqlite-repository.test.ts`, `crew-run-store.test.ts` and
//! `mini-bus-store.test.ts`: what the stores do with the files they find.
mod support;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use support::{Folder, execute, query, run};
use tb_board::board_service::BoardService;
use tb_board::board_store::{BoardMutationOptions, BoardTaskActor, BoardTaskInput, RecoverStaleRunsInput};
use tb_board::crew_run_store::{CREW_RUN_TERMINAL_RETENTION_MS, CrewRunStore};
use tb_board::mini_bus_store::{MiniBusPeerInput, MiniBusStore};
use tb_js::json::{Value, ValueExt, parse, stringify_pretty};
use tb_js::{json, time};

fn mode(file: impl AsRef<Path>) -> u32 {
    fs::metadata(file).unwrap().permissions().mode() & 0o777
}
fn set_mode(file: impl AsRef<Path>, mode: u32) {
    fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
}
fn names(folder: &Folder, prefix: &str) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder.path()).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.retain(|name| name.starts_with(prefix));
    names.sort();
    names
}
async fn listing(state_dir: impl AsRef<Path>) -> Result<Vec<String>, String> {
    let tasks = BoardService::new(state_dir.as_ref().to_str().unwrap()).list_tasks(None).await;
    tasks.map(|tasks| tasks.into_iter().map(|task| task.id).collect()).map_err(|error| error.message().to_owned())
}
fn legacy_board() -> Value {
    json!({
        "schemaVersion": 2, "nextTaskId": 8, "nextRunId": 5, "limits": { "global": 4, "perAssignee": 2, "perConversation": 3 },
        "tasks": [
            {
                "id": "B4", "title": "Migrated design", "status": "done", "createdAt": "2026-09-01T00:00:00.000Z", "updatedAt": "2026-09-01T00:10:00.000Z",
                "completedAt": "2026-09-01T00:10:00.000Z", "acceptanceCriteria": ["Migration verified"], "priority": "high",
                "checklist": [{ "id": "C1", "text": "Back up source", "done": true, "createdAt": "2026-09-01T00:00:00.000Z" }],
                "review": { "required": true, "reviewer": "reviewer" }, "dependencies": [],
                "runs": [{ "id": "R3", "status": "done", "startedAt": "2026-09-01T00:00:00.000Z", "summary": "done" }],
                "workspace": { "mode": "worktree", "path": "/tmp/kanban/B4", "branch": "board/B4" },
                "createdBy": { "chatId": -100123, "userId": 42, "messageThreadId": 7, "conversationKey": "chat:-100123:topic:7" },
            },
            {
                "id": "B7", "title": "Dependent task", "status": "todo", "createdAt": "2026-09-01T00:01:00.000Z", "updatedAt": "2026-09-01T00:01:00.000Z",
                "createdBy": { "chatId": -100123, "userId": 42, "conversationKey": "chat:-100123" }, "dependencies": ["B4"], "runs": [],
            },
        ],
    })
}
fn legacy_text(board: &Value) -> String {
    format!("{}\n", stringify_pretty(board))
}

#[test]
fn migrates_legacy_json_once_with_a_private_backup() {
    let folder = Folder::new("migrate");
    let source = legacy_text(&legacy_board());
    folder.write("board.json", &source);
    run(async {
        let board = BoardService::new(folder.path());
        let tasks = board.list_tasks(None).await.unwrap();
        assert_eq!(tasks.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), ["B4", "B7"]);
        assert_eq!(tasks[0].created_by.0["messageThreadId"], 7);
        assert_eq!(tasks[1].dependencies, ["B4"]);
        let input = BoardTaskInput::new("Next", BoardTaskActor::new(1, 2, None, "chat:1"));
        assert_eq!(board.create_task(input, BoardMutationOptions::default()).await.unwrap().id, "B8");

        let sentinel = parse(&folder.read("board.json")).unwrap();
        assert_eq!((sentinel.str_prop("kind"), sentinel.str_prop("authoritativeStore")), (Some("tarocub-kanban-migrated"), Some("kanban.sqlite")));
        assert!(sentinel.i64_prop("schemaVersion").unwrap() > 2);
        let backups = names(&folder, "board.json.migration-");
        assert_eq!(backups, [sentinel.str_prop("backupFile").unwrap()]);
        assert_eq!(folder.read(&backups[0]), source);
        assert_eq!((mode(folder.join(&backups[0])), mode(folder.join("kanban.sqlite"))), (0o600, 0o600));
        let receipt = query(&folder, "SELECT * FROM migration_history").remove(0);
        assert_eq!((receipt.i64_prop("source_task_count"), receipt.i64_prop("source_run_count")), (Some(2), Some(1)));

        // A crash between publishing the database and the marker.
        folder.write("board.json", &source);
        assert_eq!(listing(folder.path()).await.unwrap().len(), 3);
        assert_eq!(parse(&folder.read("board.json")).unwrap(), sentinel);
        assert_eq!(names(&folder, "board.json.migration-"), backups);

        // The board does without its backup, unless it still has to be checked.
        fs::remove_file(folder.join(&backups[0])).unwrap();
        assert_eq!(listing(folder.path()).await.unwrap().len(), 3);
        folder.write(&backups[0], "corrupt backup\n");
        folder.write("board.json", &source);
        assert!(listing(folder.path()).await.unwrap_err().contains("backup hash does not match"));
        assert_eq!(folder.read("board.json"), source);

        let mut other = legacy_board();
        other["nextTaskId"] = 99.into();
        folder.write("board.json", legacy_text(&other));
        assert!(listing(folder.path()).await.unwrap_err().starts_with("Conflicting legacy Board state exists beside"));
        folder.write("board.json", r#"{"kind":"tarocub-kanban-migrated"}"#);
        assert!(listing(folder.path()).await.unwrap_err().starts_with("Conflicting legacy Board migration sentinel exists beside"));
    });
}

#[test]
fn a_failed_import_leaves_the_json_in_charge() {
    let folder = Folder::new("import");
    let mut board = legacy_board();
    board["tasks"][1]["dependencies"] = json!(["B999"]);
    let source = legacy_text(&board);
    run(async {
        folder.write("board.json", "{\"tasks\":[{\"id\":\"B1\"}]}\n");
        assert!(listing(folder.path()).await.unwrap_err().starts_with("invalid board store state"));
        assert_eq!(names(&folder, "board.json"), ["board.json"]);
        assert!(names(&folder, "kanban.sqlite").is_empty());

        folder.write("board.json", &source);
        assert_eq!(listing(folder.path()).await.unwrap_err(), "SQLITE_CONSTRAINT: FOREIGN KEY constraint failed");
        assert!(names(&folder, "kanban.sqlite").is_empty());
        assert_eq!(folder.read("board.json"), source);
        assert_eq!(names(&folder, "board.json.migration-").len(), 1);

        // The same store tries again as soon as the file is right.
        let service = BoardService::new(folder.path());
        assert!(service.list_tasks(None).await.is_err());
        folder.write("board.json", legacy_text(&legacy_board()));
        assert_eq!(service.list_tasks(None).await.unwrap().len(), 2);
    });
}

#[test]
fn recovers_a_run_whose_task_says_it_is_not_running() {
    let folder = Folder::new("drifted");
    folder.write("board.json", r#"{"nextTaskId":2,"nextRunId":2,"tasks":[{"id":"B1","title":"Drifted","status":"ready","createdAt":"2026-06-01T00:00:00.000Z",
        "updatedAt":"2026-06-01T00:00:00.000Z","createdBy":{"chatId":1,"userId":2,"conversationKey":"c"},"runs":[{"id":"R1","status":"running","startedAt":"2026-06-01T00:00:00.000Z"}]}]}"#);
    run(async {
        let input = RecoverStaleRunsInput { older_than_ms: 900_000.0, now: time::parse("2026-06-01T00:16:00.000Z"), ..RecoverStaleRunsInput::default() };
        let recovered = BoardService::new(folder.path()).recover_stale_runs(input).await.unwrap();
        assert_eq!((recovered.len(), recovered[0].status.as_str(), recovered[0].runs[0].status.as_str()), (1, "blocked", "failed"));
    });
}

#[test]
fn an_empty_or_newer_database_is_refused_and_left_alone() {
    let folder = Folder::new("refused");
    run(async {
        folder.write("kanban.sqlite", "");
        assert!(listing(folder.path()).await.unwrap_err().contains("empty or uninitialized"));
        assert_eq!(fs::metadata(folder.join("kanban.sqlite")).unwrap().len(), 0);
        fs::remove_file(folder.join("kanban.sqlite")).unwrap();
        listing(folder.path()).await.unwrap();
        execute(&folder, "PRAGMA user_version = 3");
        assert_eq!(listing(folder.path()).await.unwrap_err(), "Kanban database schema 3 is newer than supported 2; upgrade TaroCub");
        execute(&folder, "PRAGMA user_version = 2");
        assert_eq!(listing(folder.path()).await.unwrap(), [] as [&str; 0]);
    });
}

#[test]
fn never_follows_symbolic_links() {
    let folder = Folder::new("links");
    run(async {
        let make = |name: &str, mode: u32| {
            fs::create_dir(folder.join(name)).unwrap();
            set_mode(folder.join(name), mode);
        };
        make("state", 0o700);
        folder.write("outside.sqlite", "outside data");
        set_mode(folder.join("outside.sqlite"), 0o644);
        symlink(folder.join("outside.sqlite"), folder.join("state/kanban.sqlite")).unwrap();
        assert!(listing(folder.join("state")).await.unwrap_err().starts_with("Kanban database must be a regular file and cannot be a symbolic link"));
        assert_eq!((folder.read("outside.sqlite").as_str(), mode(folder.join("outside.sqlite"))), ("outside data", 0o644));

        make("outside", 0o755);
        symlink(folder.join("outside"), folder.join("linked")).unwrap();
        assert!(listing(folder.join("linked")).await.unwrap_err().starts_with("State directory must be a directory and cannot be a symbolic link"));
        assert_eq!((mode(folder.join("outside")), folder.join("outside/kanban.sqlite").exists()), (0o755, false));

        make("second", 0o700);
        symlink(folder.join("outside"), folder.join("second/kanban-assets")).unwrap();
        assert!(listing(folder.join("second")).await.unwrap_err().starts_with("Kanban asset root must be a directory and cannot be a symbolic link"));
        assert_eq!(mode(folder.join("outside")), 0o755);
    });
}

#[test]
fn upgrades_events_of_schema_version_1() {
    let folder = Folder::new("version1");
    run(async {
        let board = BoardService::new(folder.path());
        let options = BoardMutationOptions::default;
        board.create_task(BoardTaskInput::new("History", BoardTaskActor::new(1, 2, None, "chat:1")), options()).await.unwrap();
        board.start_task("B1", options()).await.unwrap();
        board.fail_task("B1", "expected test failure", options()).await.unwrap();
        let events = "SELECT * FROM events ORDER BY sequence";
        let schema = "SELECT name, sql FROM sqlite_schema WHERE tbl_name = 'events' ORDER BY name";
        let (before, wanted) = (query(&folder, events), query(&folder, schema));
        execute(
            &folder,
            "
            PRAGMA foreign_keys = OFF;
            BEGIN IMMEDIATE;
            ALTER TABLE events RENAME TO events_v2_source;
            CREATE TABLE events (
              sequence INTEGER PRIMARY KEY AUTOINCREMENT,
              board_id INTEGER NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
              task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL,
              run_id TEXT REFERENCES runs(id) ON DELETE SET NULL,
              event_type TEXT NOT NULL, actor_json TEXT, payload_json TEXT NOT NULL DEFAULT '{}', idempotency_key TEXT, created_at TEXT NOT NULL
            ) STRICT;
            INSERT INTO events (sequence, board_id, task_id, run_id, event_type, actor_json, payload_json, idempotency_key, created_at)
              SELECT sequence, board_id, task_id, run_id, event_type, actor_json, payload_json, idempotency_key, created_at FROM events_v2_source;
            DROP TABLE events_v2_source;
            CREATE UNIQUE INDEX unique_event_idempotency_key ON events(idempotency_key) WHERE idempotency_key IS NOT NULL;
            PRAGMA user_version = 1;
            COMMIT;",
        );
        assert_eq!(listing(folder.path()).await.unwrap(), ["B1"]);
        assert_eq!(query(&folder, events), before);
        assert_eq!(query(&folder, "PRAGMA user_version")[0]["user_version"], 2);
        // Events no longer point at tasks and runs, so deleting those keeps them.
        let keys = query(&folder, "PRAGMA foreign_key_list(events)");
        assert_eq!(keys.iter().map(|key| key["table"].clone()).collect::<Vec<_>>(), ["boards"]);
        assert_eq!(query(&folder, schema).len(), wanted.len());
    });
}

fn crew_run(run_id: &str, status: &str, updated_at: &str) -> String {
    json!({
        "runId": run_id, "workflow": "research-report", "status": status, "currentStage": if status == "running" { "analysis" } else { "completed" }, "coordinator": "alpha",
        "chatId": 1, "userId": 2, "locale": "en", "originalPrompt": run_id, "createdAt": updated_at, "updatedAt": updated_at, "stages": {},
    })
    .to_string()
}

#[test]
fn prunes_only_stale_finished_crew_runs() {
    let folder = Folder::new("crew");
    let now = time::parse("2026-08-03T08:00:00.000Z").unwrap();
    let (stale, recent) = (time::iso(now - CREW_RUN_TERMINAL_RETENTION_MS - 1), time::iso(now - 60_000));
    folder.write("crew-runs/stale.json", crew_run("stale", "completed", &stale));
    folder.write("crew-runs/recent.json", crew_run("recent", "completed", &recent));
    folder.write("crew-runs/active.json", crew_run("active", "running", &stale));
    folder.write("crew-runs/unreadable.json", "{broken");
    let left = || {
        let mut names: Vec<String> = fs::read_dir(folder.join("crew-runs")).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    };
    run(async {
        let store = CrewRunStore::new(folder.path());
        assert_eq!(store.prune_terminal_runs(now).await.unwrap(), 1);
        assert_eq!(left(), ["active.json", "recent.json", "unreadable.json"]);

        // Beyond 500 finished runs the oldest go.
        for index in 0..502 {
            folder.write(&format!("crew-runs/n{index:03}.json"), crew_run("n", "failed", &time::iso(now - 1000 + index)));
        }
        assert_eq!(store.prune_terminal_runs(now).await.unwrap(), 3);
        let names = left();
        assert_eq!(names.len(), 502);
        assert!(!names.contains(&"recent.json".to_owned()) && !names.contains(&"n001.json".to_owned()) && names.contains(&"n002.json".to_owned()));
    });
}

#[test]
fn serializes_mini_bus_writes_of_separate_stores() {
    let folder = Folder::new("mini");
    run(async {
        let peer = |name: &str, thread| MiniBusPeerInput {
            name: name.to_owned(),
            chat_id: -100123,
            message_thread_id: Some(thread),
            conversation_key: format!("chat:-100123:topic:{thread}"),
        };
        let (first, second) = (MiniBusStore::new(folder.path()), MiniBusStore::new(folder.path()));
        let (one, two) = tokio::join!(first.upsert_peer(peer("planner", 11)), second.upsert_peer(peer("writer", 12)));
        assert_eq!((one.unwrap().message_thread_id(), two.unwrap().message_thread_id()), (Some(11), Some(12)));
        let peers = MiniBusStore::new(folder.path()).list_peers(-100123).await.unwrap();
        assert_eq!(peers.iter().map(|peer| peer.name()).collect::<Vec<_>>(), ["planner", "writer"]);
        assert_eq!(mode(folder.join("mini-bus.json")), 0o600);
    });
}
