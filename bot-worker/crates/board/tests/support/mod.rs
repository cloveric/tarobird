//! Calls the stores by name with JSON arguments and reads back everything they
//! stored, as `bot-worker/vectors/board-lib.ts` does for the original.
#![allow(dead_code, reason = "every test file uses a part of it")]
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use tb_board::board_service::BoardService;
use tb_board::board_store::{
    BoardArtifactInput, BoardCompletionResult, BoardMutationOptions, BoardPlanInput, BoardPlanTaskInput, BoardReadyResult, BoardReviewInput, BoardTaskActor,
    BoardTaskEditUpdate, BoardTaskExecution, BoardTaskInput, BoardTaskPriority, BoardTaskRecord, BoardTaskStatus, BoardTaskWorkspace, BoardTaskWorkspaceMode,
    BoardWipLimitsPatch, ChecklistInput, RecoverStaleRunsInput,
};
use tb_board::crew_run_store::{CrewRunRecord, CrewRunStore};
use tb_board::mini_bus_store::{MiniBusPeerInput, MiniBusStore, normalize_mini_bus_crew_role};
use tb_js::json::{Map, Value, ValueExt, stringify};
use tb_js::{JsError, Res, json, obj, re};

/// A folder of this test's own, removed at the end.
pub struct Folder(PathBuf);

impl Folder {
    pub fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("tb-board-{name}-{}", tb_js::hash::uuid()));
        fs::create_dir_all(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        Self(folder)
    }
    pub fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    pub fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        let file = self.join(name);
        let parent = file.parent().unwrap();
        fs::create_dir_all(parent).unwrap();
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&file, text).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    pub fn read(&self, name: &str) -> String {
        fs::read_to_string(self.join(name)).unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn texts(value: &Value, key: &str) -> Vec<String> {
    value.arr_prop(key).into_iter().flatten().map(|text| text.as_str().unwrap().to_owned()).collect()
}
fn text(value: &Value, key: &str) -> Option<String> {
    value.str_prop(key).map(str::to_owned)
}
fn actor(value: &Value) -> BoardTaskActor {
    BoardTaskActor(value.as_object().unwrap().clone())
}
fn review(value: &Value) -> BoardReviewInput {
    BoardReviewInput { required: value.bool_prop("required").unwrap(), reviewer: text(value, "reviewer") }
}
fn artifacts(value: &Value) -> Vec<BoardArtifactInput> {
    let items = value.arr_prop("artifacts").into_iter().flatten();
    items.map(|item| BoardArtifactInput { kind: text(item, "kind").unwrap(), value: text(item, "value").unwrap() }).collect()
}
fn execution(value: &Value) -> BoardTaskExecution {
    let Some(execution) = value.prop("execution") else { return BoardTaskExecution::default() };
    BoardTaskExecution {
        engine: text(execution, "engine"),
        model: text(execution, "model"),
        effort: text(execution, "effort"),
        timeout_ms: execution.i64_prop("timeoutMs"),
        max_retries: execution.i64_prop("maxRetries"),
    }
}
fn status(value: Option<&str>) -> Option<BoardTaskStatus> {
    value.map(|text| BoardTaskStatus::from_name(text).unwrap())
}
fn priority(value: &Value) -> Option<BoardTaskPriority> {
    value.str_prop("priority").map(|text| BoardTaskPriority::from_name(text).unwrap())
}

pub fn plan_task(value: &Value) -> BoardPlanTaskInput {
    BoardPlanTaskInput {
        key: text(value, "key").unwrap_or_default(),
        title: text(value, "title").unwrap(),
        board_slug: text(value, "boardSlug"),
        status: status(value.str_prop("status")),
        parent_task_id: text(value, "parentTaskId"),
        description: text(value, "description"),
        acceptance_criteria: texts(value, "acceptanceCriteria"),
        priority: priority(value),
        labels: texts(value, "labels"),
        checklist: texts(value, "checklist").into_iter().map(ChecklistInput::Text).collect(),
        artifacts: artifacts(value),
        assignee: text(value, "assignee"),
        depends_on: texts(value, "dependsOn"),
        review: value.prop("review").map(review),
        scheduled_at: text(value, "scheduledAt"),
        timezone: text(value, "timezone"),
        execution: execution(value),
    }
}

fn task_input(value: &Value) -> BoardTaskInput {
    let shared = plan_task(value);
    BoardTaskInput {
        board_slug: shared.board_slug,
        status: shared.status,
        parent_task_id: shared.parent_task_id,
        description: shared.description,
        acceptance_criteria: shared.acceptance_criteria,
        priority: shared.priority,
        labels: shared.labels,
        checklist: texts(value, "checklist"),
        artifacts: shared.artifacts,
        assignee: shared.assignee,
        review: shared.review,
        scheduled_at: shared.scheduled_at,
        timezone: shared.timezone,
        execution: shared.execution,
        ..BoardTaskInput::new(shared.title, actor(&value["createdBy"]))
    }
}

fn update(value: &Value) -> BoardTaskEditUpdate {
    let list = |key: &str| value.prop(key).map(|_| texts(value, key));
    BoardTaskEditUpdate {
        title: text(value, "title"),
        description: text(value, "description"),
        acceptance_criteria: list("acceptanceCriteria"),
        priority: priority(value),
        labels: list("labels"),
        checklist: list("checklist").map(|items| items.into_iter().map(ChecklistInput::Text).collect()),
        artifacts: value.prop("artifacts").map(|_| artifacts(value)),
        review: value.prop("review").map(review),
    }
}

pub fn options(value: Option<&Value>) -> BoardMutationOptions {
    let Some(value) = value else { return BoardMutationOptions::default() };
    BoardMutationOptions {
        actor: value.prop("actor").map(actor),
        expected_revision: value.i64_prop("expectedRevision"),
        idempotency_key: text(value, "idempotencyKey"),
        now: value.i64_prop("now"),
    }
}

fn task(record: BoardTaskRecord) -> Value {
    record.to_value()
}
fn tasks(records: Vec<BoardTaskRecord>) -> Value {
    records.iter().map(BoardTaskRecord::to_value).collect()
}
fn ready(result: BoardReadyResult) -> Value {
    json!({ "task": result.task.to_value(), "unmetDependencies": result.unmet_dependencies })
}
fn completion(result: BoardCompletionResult) -> Value {
    json!({ "task": result.task.to_value(), "promotedTaskIds": result.promoted_task_ids })
}

pub struct Stores {
    pub board: BoardService,
    pub mini: MiniBusStore,
    pub crew: CrewRunStore,
}

impl Stores {
    pub fn new(state_dir: &str) -> Self {
        Self { board: BoardService::new(state_dir), mini: MiniBusStore::new(state_dir), crew: CrewRunStore::new(state_dir) }
    }

    pub async fn call(&self, op: &Value) -> Value {
        match self.run(op).await {
            Ok(value) => obj! { "ok": value },
            Err(error) => obj! { "error": obj! { "name": error.name(), "code": error.code(), "message": error.message() } },
        }
    }

    async fn run(&self, op: &Value) -> Res<Value> {
        let none = Value::Null;
        let args = op.arr_prop("a").unwrap();
        let arg = |index: usize| args.get(index).unwrap_or(&none);
        let word = |index: usize| arg(index).as_str().unwrap();
        let chat = || arg(0).as_i64().unwrap();
        let options = options(op.prop("o"));
        let (board, mini, crew) = (&self.board, &self.mini, &self.crew);
        Ok(match op.str_prop("m").unwrap() {
            "board.listTasks" => tasks(board.list_tasks(status(arg(0).as_str())).await?),
            "board.getTask" => board.get_task(word(0)).await?.map(task).unwrap_or_default(),
            "board.createTask" => task(board.create_task(task_input(arg(0)), options).await?),
            "board.updateTaskCard" => task(board.update_task_card(word(0), update(arg(1)), options).await?),
            "board.appendAcceptanceCriterion" => task(board.append_acceptance_criterion(word(0), word(1), options).await?),
            "board.appendChecklistItem" => task(board.append_checklist_item(word(0), word(1), options).await?),
            "board.setChecklistItemDone" => task(board.set_checklist_item_done(word(0), word(1), arg(2) == &Value::Bool(true), options).await?),
            "board.getLimits" => board.get_limits().await?.to_value(),
            "board.setLimits" => {
                let limits = BoardWipLimitsPatch {
                    global: arg(0).f64_prop("global"),
                    per_assignee: arg(0).f64_prop("perAssignee"),
                    per_conversation: arg(0).f64_prop("perConversation"),
                };
                board.set_limits(limits, options).await?.to_value()
            }
            "board.createPlan" => {
                let tasks = arg(0).arr_prop("tasks").unwrap().iter().map(plan_task).collect();
                let input = BoardPlanInput { created_by: actor(&arg(0)["createdBy"]), tasks };
                json!({ "tasks": self::tasks(board.create_plan(input, options).await?) })
            }
            "board.setTaskWorkspace" => {
                let mode = BoardTaskWorkspaceMode::from_name(arg(1).str_prop("mode").unwrap()).unwrap();
                let workspace = BoardTaskWorkspace { mode, path: text(arg(1), "path"), branch: text(arg(1), "branch") };
                task(board.set_task_workspace(word(0), workspace, options).await?)
            }
            "board.heartbeatTask" => task(board.heartbeat_task(word(0), arg(1).as_str(), arg(2).as_i64(), options).await?),
            "board.recoverStaleRuns" => {
                let input = RecoverStaleRunsInput {
                    older_than_ms: arg(0).f64_prop("olderThanMs").unwrap(),
                    now: arg(0).i64_prop("now"),
                    reason: text(arg(0), "reason"),
                    actor: arg(0).prop("actor").map(actor),
                };
                tasks(board.recover_stale_runs(input).await?)
            }
            "board.assignTask" => task(board.assign_task(word(0), word(1), options).await?),
            "board.addDependency" => task(board.add_dependency(word(0), word(1), options).await?),
            "board.markReady" => ready(board.mark_ready(word(0), options).await?),
            "board.startTask" => task(board.start_task(word(0), options).await?),
            "board.startReadyTask" => task(board.start_ready_task(word(0), options).await?),
            "board.failTask" => task(board.fail_task(word(0), word(1), options).await?),
            "board.failRunningRun" => board.fail_running_run(word(0), word(1), word(2), options).await?.map(task).unwrap_or_default(),
            "board.blockTask" => task(board.block_task(word(0), word(1), options).await?),
            "board.unblockTask" => ready(board.unblock_task(word(0), options).await?),
            "board.completeTask" => completion(board.complete_task(word(0), arg(1).as_str(), options).await?),
            "board.completeRunningRun" => board.complete_running_run(word(0), word(1), arg(2).as_str(), options).await?.map(completion).unwrap_or_default(),
            "board.setReviewGate" => task(board.set_review_gate(word(0), review(arg(1)), options).await?),
            "board.approveTask" => completion(board.approve_task(word(0), options).await?),
            "board.rejectTask" => task(board.reject_task(word(0), word(1), options).await?),

            "mini.listPeers" => mini.list_peers(chat()).await?.into_iter().map(|peer| Value::Object(peer.0)).collect(),
            "mini.getGroup" => mini.get_group(chat()).await?.to_value(),
            "mini.getPeer" => mini.get_peer(chat(), word(1)).await?.map(|peer| Value::Object(peer.0)).unwrap_or_default(),
            "mini.upsertPeer" => {
                let input = MiniBusPeerInput {
                    name: text(arg(0), "name").unwrap(),
                    chat_id: arg(0).i64_prop("chatId").unwrap(),
                    message_thread_id: arg(0).i64_prop("messageThreadId"),
                    conversation_key: text(arg(0), "conversationKey").unwrap(),
                };
                Value::Object(mini.upsert_peer(input).await?.0)
            }
            "mini.setParallel" => mini.set_parallel(chat(), &names(arg(1))).await?.into(),
            "mini.setChain" => mini.set_chain(chat(), &names(arg(1))).await?.into(),
            "mini.setVerifier" => mini.set_verifier(chat(), arg(1).as_str()).await?.into(),
            "mini.setRole" => mini.set_role(chat(), normalize_mini_bus_crew_role(word(1)).unwrap(), word(2)).await?.into(),
            "mini.removePeer" => mini.remove_peer(chat(), word(1)).await?.into(),

            "crew.create" => {
                crew.create(&CrewRunRecord(arg(0).as_object().unwrap().clone())).await?;
                Value::Null
            }
            "crew.load" => crew.load(word(0)).await?.map(|record| Value::Object(record.0)).unwrap_or_default(),
            "crew.prune" => crew.prune_terminal_runs(chat()).await?.into(),
            "crew.update" => {
                let change = arg(1).clone();
                let updated = crew.update(word(0), move |record| change_crew_run(record, &change)).await?;
                updated.map(|record| Value::Object(record.0)).unwrap_or_default()
            }
            "json.parse" => stringify(&tb_js::json::parse(word(0))?).into(),
            other => panic!("unknown operation {other}"),
        })
    }
}

fn names(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(|name| name.as_str().unwrap().to_owned()).collect()
}

fn change_crew_run(record: &mut CrewRunRecord, change: &Value) -> Res {
    if let Some(message) = change.str_prop("fail") {
        return Err(JsError::new(message));
    }
    for (key, value) in change.obj_prop("set").into_iter().flatten() {
        record.set(key, value.clone());
    }
    for key in texts(change, "remove") {
        record.remove(&key);
    }
    for (name, value) in change.obj_prop("stages").into_iter().flatten() {
        record.set_stage(name, value.clone());
    }
    for (name, value) in change.obj_prop("merge").into_iter().flatten() {
        record.merge_stage(name, value.as_object().unwrap());
    }
    Ok(())
}

fn rows(database: &Connection, sql: &str) -> rusqlite::Result<Vec<Value>> {
    let mut statement = database.prepare(sql)?;
    let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
    let mut found = statement.query([])?;
    let mut all = Vec::new();
    while let Some(row) = found.next()? {
        let mut map = Map::new();
        for (index, name) in names.iter().enumerate() {
            let value = match row.get_ref(index)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(number) => number.into(),
                ValueRef::Real(number) => tb_js::json::parse(&tb_js::json::number_text(number)).unwrap(),
                ValueRef::Text(text) => std::str::from_utf8(text).unwrap().into(),
                ValueRef::Blob(_) => panic!("no table has blobs"),
            };
            map.insert(name.clone(), value);
        }
        all.push(map.into());
    }
    Ok(all)
}

/// Rows of the database for a test, as JSON.
pub fn query(folder: &Folder, sql: &str) -> Vec<Value> {
    let database = Connection::open_with_flags(folder.join("kanban.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    rows(&database, sql).unwrap()
}

pub fn execute(folder: &Folder, sql: &str) {
    Connection::open(folder.join("kanban.sqlite")).unwrap().execute_batch(sql).unwrap();
}

fn dump_database(file: &Path) -> rusqlite::Result<Value> {
    let database = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let schema = rows(&database, "SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name")?;
    let mut dump = Map::new();
    dump.insert("schema".into(), schema.clone().into());
    for pragma in ["user_version", "journal_mode", "page_size", "encoding", "auto_vacuum"] {
        let row = rows(&database, &format!("PRAGMA {pragma}"))?.remove(0);
        dump.insert(pragma.into(), row.as_object().unwrap().values().next().unwrap().clone());
    }
    for entry in &schema {
        if entry["type"] != "table" {
            continue;
        }
        let name = entry.str_prop("name").unwrap();
        let volatile: &[&str] = match name {
            "boards" => &["created_at", "updated_at"],
            "migration_history" => &["backup_path", "completed_at"],
            _ => &[],
        };
        let mut found = rows(&database, &format!("SELECT * FROM \"{name}\" ORDER BY rowid"))
            .or_else(|_| rows(&database, &format!("SELECT * FROM \"{name}\" ORDER BY 1, 2")))?;
        for row in &mut found {
            for column in volatile {
                row[*column] = "*".into();
            }
        }
        dump.insert(format!("rows {name}"), found.into());
    }
    Ok(dump.into())
}

pub fn mask(text: &str) -> String {
    let text = re!(r"kanban\.sqlite\.[0-9a-f-]{36}\.tmp", "g").replace_all(text, "kanban.sqlite.*.tmp");
    let text = re!(r#""(createdAt|updatedAt|completedAt)": "20[^"]*""#, "g").replace_all(&text, "\"$1\": \"*\"");
    let text = re!(r#"(\\"completedAt\\":\\")20[^"\\]*"#, "g").replace_all(&text, "$1*");
    re!(r"board\.json\.migration-\d{8}T\d{9}Z-[0-9a-f-]{36}\.bak", "g").replace_all(&text, "board.json.migration-*.bak")
}

fn dump_files(root: &Path, folder: &Path, found: &mut Map<String, Value>) {
    let mut names: Vec<String> = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    for name in names {
        let file = folder.join(&name);
        let info = fs::metadata(&file).unwrap();
        let key = mask(file.strip_prefix(root).unwrap().to_str().unwrap());
        let mode = format!("{:o}", info.permissions().mode() & 0o777);
        if info.is_dir() {
            found.insert(format!("{key}/"), mode.into());
            dump_files(root, &file, found);
        } else if name.ends_with(".sqlite-wal") || name.ends_with(".sqlite-shm") {
        } else if name.ends_with(".sqlite") {
            found.insert(key, mode.into());
        } else {
            found.insert(key, json!({ "mode": mode, "text": mask(&fs::read_to_string(&file).unwrap()) }));
        }
    }
}

pub fn dump(state_dir: &str) -> Value {
    let root = Path::new(state_dir);
    let mut files = Map::new();
    dump_files(root, root, &mut files);
    let database = root.join("kanban.sqlite");
    json!({ "files": files, "database": if database.exists() { dump_database(&database).unwrap_or_default() } else { Value::Null } })
}

/// JSON with sorted object keys: what a caller can see of a record.
pub fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_by_key(|(key, _)| *key);
                Value::Object(entries.into_iter().map(|(key, nested)| (key.clone(), sorted(nested))).collect())
            }
            Value::Array(items) => items.iter().map(sorted).collect(),
            other => other.clone(),
        }
    }
    stringify(&sorted(value))
}

/// Runs a test the way the worker runs: one thread, `spawn_local` allowed.
pub fn run<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}
