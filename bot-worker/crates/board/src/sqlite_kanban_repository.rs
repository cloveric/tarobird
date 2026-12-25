//! `src/state/sqlite-kanban-repository.ts`
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rusqlite::params;
use tb_js::fs::{self, Flag};
use tb_js::json::{self, Map, Value, ValueExt, number_text, stringify, stringify_pretty};
use tb_js::promise::Promise;
use tb_js::{JsError, Res, bail, hash, path, re, time};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::schema_version::CURRENT_SCHEMA_VERSION;
use tb_state::state_permissions::{STATE_DIR_MODE, STATE_FILE_MODE};

use crate::board_store::{default_state, parse_board_store_state};
use crate::board_store_schema::{BoardStoreState, BoardTaskRunStatus};
use crate::sqlite::{Database, Mode, Row, job};

pub const KANBAN_SCHEMA_VERSION: i64 = 2;
const DEFAULT_BUSY_TIMEOUT_MS: u32 = 5_000;
/// `Number.MAX_SAFE_INTEGER`
const MIGRATION_SENTINEL_SCHEMA_VERSION: i64 = 9_007_199_254_740_991;

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS boards (
  id INTEGER PRIMARY KEY,
  slug TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  settings_json TEXT NOT NULL DEFAULT '{}',
  dispatcher_policy TEXT NOT NULL DEFAULT 'manual' CHECK (dispatcher_policy IN ('manual', 'automatic')),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS board_contexts (
  conversation_key TEXT PRIMARY KEY,
  board_id INTEGER NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
  updated_at TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS tasks (
  id TEXT PRIMARY KEY,
  board_id INTEGER NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
  parent_task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL,
  title TEXT NOT NULL CHECK (length(trim(title)) > 0),
  status TEXT NOT NULL CHECK (status IN ('triage', 'todo', 'scheduled', 'ready', 'running', 'review', 'blocked', 'done', 'archived')),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  completed_at TEXT,
  description TEXT,
  acceptance_criteria_json TEXT NOT NULL DEFAULT '[]',
  priority TEXT NOT NULL CHECK (priority IN ('low', 'normal', 'high', 'urgent')),
  review_required INTEGER NOT NULL DEFAULT 0 CHECK (review_required IN (0, 1)),
  reviewer TEXT,
  summary TEXT,
  blocked_reason TEXT,
  assignee TEXT,
  workspace_json TEXT,
  scheduled_at TEXT,
  timezone TEXT,
  engine TEXT,
  model TEXT,
  effort TEXT,
  timeout_ms INTEGER CHECK (timeout_ms IS NULL OR timeout_ms >= 0),
  max_retries INTEGER CHECK (max_retries IS NULL OR max_retries >= 0),
  created_by_json TEXT NOT NULL,
  revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
  position INTEGER NOT NULL,
  extensions_json TEXT NOT NULL DEFAULT '{}'
) STRICT;

CREATE TABLE IF NOT EXISTS task_dependencies (
  task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  depends_on_task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  position INTEGER NOT NULL,
  PRIMARY KEY (task_id, depends_on_task_id),
  CHECK (task_id <> depends_on_task_id)
) STRICT;

CREATE TABLE IF NOT EXISTS task_labels (
  task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  label TEXT NOT NULL,
  position INTEGER NOT NULL,
  PRIMARY KEY (task_id, label)
) STRICT;

CREATE TABLE IF NOT EXISTS checklist_items (
  task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  item_id TEXT NOT NULL,
  text TEXT NOT NULL CHECK (length(trim(text)) > 0),
  done INTEGER NOT NULL CHECK (done IN (0, 1)),
  created_at TEXT NOT NULL,
  completed_at TEXT,
  position INTEGER NOT NULL,
  extensions_json TEXT NOT NULL DEFAULT '{}',
  PRIMARY KEY (task_id, item_id)
) STRICT;

CREATE TABLE IF NOT EXISTS artifacts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  kind TEXT NOT NULL,
  value TEXT NOT NULL,
  created_at TEXT,
  position INTEGER NOT NULL,
  extensions_json TEXT NOT NULL DEFAULT '{}'
) STRICT;

CREATE TABLE IF NOT EXISTS attachments (
  id TEXT PRIMARY KEY,
  task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  content_hash TEXT NOT NULL,
  storage_path TEXT NOT NULL,
  original_name TEXT NOT NULL,
  media_type TEXT,
  size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
  created_at TEXT NOT NULL,
  actor_json TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS comments (
  id TEXT PRIMARY KEY,
  task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  body TEXT NOT NULL,
  actor_json TEXT NOT NULL,
  created_at TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS runs (
  id TEXT PRIMARY KEY,
  task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  status TEXT NOT NULL CHECK (status IN ('running', 'review_requested', 'succeeded', 'failed', 'blocked', 'cancelled', 'timed_out')),
  started_at TEXT NOT NULL,
  last_heartbeat_at TEXT,
  heartbeat_note TEXT,
  completed_at TEXT,
  summary TEXT,
  error TEXT,
  log_text TEXT,
  input_tokens INTEGER CHECK (input_tokens IS NULL OR input_tokens >= 0),
  output_tokens INTEGER CHECK (output_tokens IS NULL OR output_tokens >= 0),
  cost_usd REAL CHECK (cost_usd IS NULL OR cost_usd >= 0),
  position INTEGER NOT NULL,
  extensions_json TEXT NOT NULL DEFAULT '{}'
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS one_active_run_per_task
ON runs(task_id) WHERE status = 'running';

CREATE TABLE IF NOT EXISTS claims (
  task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
  owner TEXT NOT NULL,
  lease_token TEXT NOT NULL UNIQUE,
  expires_at TEXT NOT NULL,
  heartbeat_at TEXT NOT NULL,
  created_at TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS events (
  sequence INTEGER PRIMARY KEY AUTOINCREMENT,
  board_id INTEGER NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
  -- Immutable audit correlation survives deletion of the mutable task/run rows.
  task_id TEXT,
  run_id TEXT,
  event_type TEXT NOT NULL,
  actor_json TEXT,
  payload_json TEXT NOT NULL DEFAULT '{}',
  idempotency_key TEXT,
  created_at TEXT NOT NULL
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS unique_event_idempotency_key
ON events(idempotency_key) WHERE idempotency_key IS NOT NULL;

CREATE TABLE IF NOT EXISTS notification_subscriptions (
  id TEXT PRIMARY KEY,
  board_id INTEGER NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
  conversation_key TEXT NOT NULL,
  event_filter_json TEXT NOT NULL DEFAULT '[]',
  created_at TEXT NOT NULL,
  UNIQUE (board_id, conversation_key)
) STRICT;

CREATE TABLE IF NOT EXISTS migration_history (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  source_sha256 TEXT NOT NULL,
  backup_path TEXT NOT NULL,
  source_task_count INTEGER NOT NULL CHECK (source_task_count >= 0),
  source_run_count INTEGER NOT NULL CHECK (source_run_count >= 0),
  schema_version INTEGER NOT NULL,
  completed_at TEXT NOT NULL
) STRICT;
";

const EVENTS_V2_SQL: &str = "
      CREATE TABLE events_v2 (
        sequence INTEGER PRIMARY KEY AUTOINCREMENT,
        board_id INTEGER NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
        -- Immutable audit correlation survives deletion of the mutable task/run rows.
        task_id TEXT,
        run_id TEXT,
        event_type TEXT NOT NULL,
        actor_json TEXT,
        payload_json TEXT NOT NULL DEFAULT '{}',
        idempotency_key TEXT,
        created_at TEXT NOT NULL
      ) STRICT;

      INSERT INTO events_v2 (
        sequence, board_id, task_id, run_id, event_type,
        actor_json, payload_json, idempotency_key, created_at
      )
      SELECT
        sequence, board_id, task_id, run_id, event_type,
        actor_json, payload_json, idempotency_key, created_at
      FROM events
      ORDER BY sequence;

      DROP TABLE events;
      ALTER TABLE events_v2 RENAME TO events;

      CREATE UNIQUE INDEX unique_event_idempotency_key
      ON events(idempotency_key) WHERE idempotency_key IS NOT NULL;
    ";

const PUT_MAIN_BOARD: &str = "    INSERT INTO boards (id, slug, name, settings_json, dispatcher_policy, created_at, updated_at)
    VALUES (1, 'main', 'Main', ?, 'manual', ?, ?)
    ON CONFLICT(slug) DO UPDATE SET settings_json = excluded.settings_json, updated_at = excluded.updated_at
  ";

const PUT_TASK: &str = "      INSERT INTO tasks (
        id, board_id, parent_task_id, title, status, created_at, updated_at, completed_at, description,
        acceptance_criteria_json, priority, review_required, reviewer, summary, blocked_reason,
        assignee, workspace_json, scheduled_at, timezone, engine, model, effort, timeout_ms, max_retries,
        created_by_json, revision, position, extensions_json
      ) VALUES (?, ?, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
      ON CONFLICT(id) DO UPDATE SET
        board_id = excluded.board_id,
        title = excluded.title,
        status = excluded.status,
        created_at = excluded.created_at,
        updated_at = excluded.updated_at,
        completed_at = excluded.completed_at,
        description = excluded.description,
        acceptance_criteria_json = excluded.acceptance_criteria_json,
        priority = excluded.priority,
        review_required = excluded.review_required,
        reviewer = excluded.reviewer,
        summary = excluded.summary,
        blocked_reason = excluded.blocked_reason,
        assignee = excluded.assignee,
        workspace_json = excluded.workspace_json,
        scheduled_at = excluded.scheduled_at,
        timezone = excluded.timezone,
        engine = excluded.engine,
        model = excluded.model,
        effort = excluded.effort,
        timeout_ms = excluded.timeout_ms,
        max_retries = excluded.max_retries,
        created_by_json = excluded.created_by_json,
        revision = excluded.revision,
        position = excluded.position,
        extensions_json = excluded.extensions_json
    ";

const PUT_RUN: &str = "        INSERT INTO runs (
          id, task_id, status, started_at, last_heartbeat_at, heartbeat_note,
          completed_at, summary, error, log_text, input_tokens, output_tokens, cost_usd,
          position, extensions_json
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(id) DO UPDATE SET
          task_id = excluded.task_id,
          status = excluded.status,
          started_at = excluded.started_at,
          last_heartbeat_at = excluded.last_heartbeat_at,
          heartbeat_note = excluded.heartbeat_note,
          completed_at = excluded.completed_at,
          summary = excluded.summary,
          error = excluded.error,
          log_text = excluded.log_text,
          input_tokens = excluded.input_tokens,
          output_tokens = excluded.output_tokens,
          cost_usd = excluded.cost_usd,
          position = excluded.position,
          extensions_json = excluded.extensions_json
      ";

const LAST_MIGRATION: &str =
    "SELECT source_sha256, backup_path, source_task_count, source_run_count, schema_version, completed_at FROM migration_history ORDER BY id DESC LIMIT 1";

pub fn resolve_kanban_database_path(state_dir: &str) -> String {
    path::join(&[state_dir, "kanban.sqlite"])
}

pub fn resolve_kanban_asset_directory(state_dir: &str) -> String {
    path::join(&[state_dir, "kanban-assets"])
}

fn resolve_legacy_board_path(state_dir: &str) -> String {
    path::join(&[state_dir, "board.json"])
}

async fn path_exists(target: &str) -> Res<bool> {
    Ok(fs::optional(fs::lstat(target).await)?.is_some())
}

async fn require_regular_file(target: &str, label: &str) -> Res {
    let stats = fs::lstat(target).await?;
    if stats.is_symlink || !stats.is_file {
        bail!("{label} must be a regular file and cannot be a symbolic link: {target}");
    }
    Ok(())
}

async fn ensure_private_directory(directory: &str, label: &str) -> Res {
    if path_exists(directory).await? {
        let stats = fs::lstat(directory).await?;
        if stats.is_symlink || !stats.is_dir {
            bail!("{label} must be a directory and cannot be a symbolic link: {directory}");
        }
    } else {
        fs::mkdir_all(directory, Some(STATE_DIR_MODE)).await?;
    }
    fs::chmod(directory, STATE_DIR_MODE).await
}

fn configure_database(database: &Database, writable: bool, use_wal: bool) -> Res {
    database.exec("PRAGMA foreign_keys = ON")?;
    database.exec(&format!("PRAGMA busy_timeout = {DEFAULT_BUSY_TIMEOUT_MS}"))?;
    if writable {
        database.get(&format!("PRAGMA journal_mode = {}", if use_wal { "WAL" } else { "DELETE" }), [])?;
        database.exec("PRAGMA synchronous = FULL")?;
    }
    Ok(())
}

async fn create_private_empty_file(file: &str) -> Res {
    fs::mkdir_all(path::dirname(file), Some(STATE_DIR_MODE)).await?;
    fs::write(file, [], Some(STATE_FILE_MODE), Flag::CreateNew).await
}

async fn tighten_sqlite_permissions(database_path: &str) -> Res {
    let _ = fs::chmod(path::dirname(database_path), STATE_DIR_MODE).await;
    for suffix in ["", "-wal", "-shm"] {
        let target = format!("{database_path}{suffix}");
        // Another store that closes the last connection removes `-wal` and
        // `-shm`, at any moment between these steps.
        match fs::optional(require_regular_file(&target, "Kanban SQLite state").await)? {
            Some(()) => fs::optional(fs::chmod(&target, STATE_FILE_MODE).await)?,
            None => continue,
        };
    }
    Ok(())
}

fn parse_json(value: &str, label: &str) -> Res<Value> {
    json::parse(value).map_err(|error| JsError::new(format!("{label} contains invalid JSON: {}", error.message())))
}

/// `{ ...JSON.parse(text) }`
fn parse_object(value: &str, label: &str) -> Res<Map<String, Value>> {
    Ok(match parse_json(value, label)? {
        Value::Object(map) => map,
        _ => Map::new(),
    })
}

fn from_sql_run_status(status: &str) -> Res<BoardTaskRunStatus> {
    match BoardTaskRunStatus::from_name(status) {
        Some(BoardTaskRunStatus::Succeeded) => Ok(BoardTaskRunStatus::Done),
        Some(status) if status != BoardTaskRunStatus::Done => Ok(status),
        _ => bail!("unsupported run status in current Board compatibility layer: {status}"),
    }
}

/// `Number.parseInt(value, 10)`, or the fallback unless it is positive.
fn get_meta_number(database: &Database, key: &str, fallback: f64) -> Res<f64> {
    let row = database.get("SELECT value FROM meta WHERE key = ?", [key])?;
    let parsed = row.and_then(|row| {
        let caps = re!(r"^\s*([+-]?\d+)").exec(row.text("value"))?;
        caps.at(1).parse::<f64>().ok()
    });
    Ok(parsed.filter(|number| number.is_finite() && *number > 0.0).unwrap_or(fallback))
}

/// The number behind `B` or `R` in an id, or 0.
pub(crate) fn id_number(id: &str, prefix: char) -> f64 {
    let digits = id.strip_prefix([prefix, prefix.to_ascii_lowercase()]).unwrap_or("");
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return 0.0;
    }
    digits.parse().unwrap_or(0.0)
}

/// Sets `key` when the column is neither `NULL` nor empty.
fn fill(map: &mut Map<String, Value>, key: &str, row: &Row, column: &str) {
    if let Some(text) = row.filled(column) {
        map.insert(key.to_owned(), text.into());
    }
}

fn count(map: &mut Map<String, Value>, key: &str, row: &Row, column: &str) {
    if let Some(number) = row.number(column) {
        map.insert(key.to_owned(), number);
    }
}

fn grouped(rows: Vec<Row>, mut build: impl FnMut(&Row) -> Res<Value>) -> Res<HashMap<String, Vec<Value>>> {
    let mut groups: HashMap<String, Vec<Value>> = HashMap::new();
    for row in rows {
        groups.entry(row.string("task_id")).or_default().push(build(&row)?);
    }
    Ok(groups)
}

fn read_raw_state(database: &Database) -> Res<Value> {
    let task_rows = database.all(
        "SELECT tasks.*, boards.slug AS board_slug
      FROM tasks
      JOIN boards ON boards.id = tasks.board_id
      ORDER BY tasks.position, tasks.id",
        [],
    )?;
    let dependency_rows = database.all("SELECT task_id, depends_on_task_id, position FROM task_dependencies ORDER BY task_id, position", [])?;
    let label_rows = database.all("SELECT task_id, label, position FROM task_labels ORDER BY task_id, position", [])?;
    let checklist_rows = database.all("SELECT * FROM checklist_items ORDER BY task_id, position", [])?;
    let artifact_rows = database.all("SELECT * FROM artifacts ORDER BY task_id, position, id", [])?;
    let run_rows = database.all("SELECT * FROM runs ORDER BY task_id, position, id", [])?;
    let board_row = database.get("SELECT settings_json FROM boards WHERE slug = 'main'", [])?;

    let mut dependencies = grouped(dependency_rows, |row| Ok(row.value("depends_on_task_id")))?;
    let mut labels = grouped(label_rows, |row| Ok(row.value("label")))?;
    let mut checklist = grouped(checklist_rows, |row| {
        let mut item = parse_object(row.text("extensions_json"), &format!("checklist {}", row.text("item_id")))?;
        item.insert("id".into(), row.value("item_id"));
        item.insert("text".into(), row.value("text"));
        item.insert("done".into(), (row.int("done") == 1).into());
        item.insert("createdAt".into(), row.value("created_at"));
        fill(&mut item, "completedAt", row, "completed_at");
        Ok(Value::Object(item))
    })?;
    let mut artifacts = grouped(artifact_rows, |row| {
        let mut artifact = parse_object(row.text("extensions_json"), &format!("artifact {}", row.int("id")))?;
        artifact.insert("kind".into(), row.value("kind"));
        artifact.insert("value".into(), row.value("value"));
        fill(&mut artifact, "createdAt", row, "created_at");
        Ok(Value::Object(artifact))
    })?;
    let mut max_run_number: f64 = 0.0;
    let mut run_numbers: HashMap<String, f64> = HashMap::new();
    let mut runs = grouped(run_rows, |row| {
        let mut run = parse_object(row.text("extensions_json"), &format!("run {}", row.text("id")))?;
        run.insert("id".into(), row.value("id"));
        run.insert("status".into(), from_sql_run_status(row.text("status"))?.into());
        run.insert("startedAt".into(), row.value("started_at"));
        fill(&mut run, "lastHeartbeatAt", row, "last_heartbeat_at");
        fill(&mut run, "heartbeatNote", row, "heartbeat_note");
        fill(&mut run, "completedAt", row, "completed_at");
        fill(&mut run, "summary", row, "summary");
        fill(&mut run, "error", row, "error");
        fill(&mut run, "logText", row, "log_text");
        count(&mut run, "inputTokens", row, "input_tokens");
        count(&mut run, "outputTokens", row, "output_tokens");
        count(&mut run, "costUsd", row, "cost_usd");
        let highest = run_numbers.entry(row.string("task_id")).or_default();
        *highest = highest.max(id_number(row.text("id"), 'R'));
        Ok(Value::Object(run))
    })?;

    let mut max_task_number: f64 = 0.0;
    let mut tasks = Vec::with_capacity(task_rows.len());
    for row in &task_rows {
        let id = row.text("id");
        max_task_number = max_task_number.max(id_number(id, 'B'));
        max_run_number = max_run_number.max(run_numbers.get(id).copied().unwrap_or(0.0));
        let mut task = parse_object(row.text("extensions_json"), &format!("task {id}"))?;
        task.insert("id".into(), id.into());
        task.insert("boardSlug".into(), row.value("board_slug"));
        fill(&mut task, "parentTaskId", row, "parent_task_id");
        task.insert("title".into(), row.value("title"));
        task.insert("status".into(), row.value("status"));
        task.insert("createdAt".into(), row.value("created_at"));
        task.insert("updatedAt".into(), row.value("updated_at"));
        fill(&mut task, "completedAt", row, "completed_at");
        fill(&mut task, "description", row, "description");
        task.insert("acceptanceCriteria".into(), parse_json(row.text("acceptance_criteria_json"), &format!("task {id} acceptance criteria"))?);
        task.insert("priority".into(), row.value("priority"));
        task.insert("labels".into(), labels.remove(id).unwrap_or_default().into());
        task.insert("checklist".into(), checklist.remove(id).unwrap_or_default().into());
        task.insert("artifacts".into(), artifacts.remove(id).unwrap_or_default().into());
        let mut review = Map::new();
        review.insert("required".into(), (row.int("review_required") == 1).into());
        fill(&mut review, "reviewer", row, "reviewer");
        task.insert("review".into(), review.into());
        fill(&mut task, "summary", row, "summary");
        fill(&mut task, "blockedReason", row, "blocked_reason");
        fill(&mut task, "assignee", row, "assignee");
        task.insert("dependencies".into(), dependencies.remove(id).unwrap_or_default().into());
        task.insert("runs".into(), runs.remove(id).unwrap_or_default().into());
        if let Some(workspace) = row.filled("workspace_json") {
            task.insert("workspace".into(), parse_json(workspace, &format!("task {id} workspace"))?);
        }
        fill(&mut task, "scheduledAt", row, "scheduled_at");
        fill(&mut task, "timezone", row, "timezone");
        let mut execution = Map::new();
        fill(&mut execution, "engine", row, "engine");
        fill(&mut execution, "model", row, "model");
        fill(&mut execution, "effort", row, "effort");
        count(&mut execution, "timeoutMs", row, "timeout_ms");
        count(&mut execution, "maxRetries", row, "max_retries");
        task.insert("execution".into(), execution.into());
        task.insert("revision".into(), row.value("revision"));
        task.insert("createdBy".into(), parse_json(row.text("created_by_json"), &format!("task {id} actor"))?);
        tasks.push(Value::Object(task));
    }

    let settings = match board_row {
        Some(row) => parse_json(row.text("settings_json"), "main board settings")?,
        None => Value::Object(Map::new()),
    };
    if settings.is_null() {
        return Err(JsError::type_error("Cannot read properties of null (reading 'global')"));
    }
    let limit = |key: &str, fallback: i64| settings.prop(key).filter(|value| !value.is_null()).cloned().unwrap_or_else(|| fallback.into());
    Ok(tb_js::obj! {
        "nextTaskId": get_meta_number(database, "next_task_id", max_task_number + 1.0)?,
        "nextRunId": get_meta_number(database, "next_run_id", max_run_number + 1.0)?,
        "limits": tb_js::obj! {
            "global": limit("global", 3),
            "perAssignee": limit("perAssignee", 1),
            "perConversation": limit("perConversation", 1),
        },
        "tasks": Value::Array(tasks),
    })
}

/// `repository.readState()` on an open connection.
pub(crate) fn read_state(database: &Database) -> Res<BoardStoreState> {
    parse_board_store_state(&read_raw_state(database)?)
}

/// `repository.writeState(state)`, inside a transaction.
pub(crate) fn write_state(database: &Database, state: &BoardStoreState) -> Res {
    replace_state_in_database(database, &parse_board_store_state(&state.to_value())?)
}

fn replace_state_in_database(database: &Database, state: &BoardStoreState) -> Res {
    let timestamp = time::now_iso();
    let mut settings = match database.get("SELECT settings_json FROM boards WHERE slug = 'main'", [])? {
        Some(row) => parse_object(row.text("settings_json"), "main board settings")?,
        None => Map::new(),
    };
    let limits = state.limits.to_value();
    let limits = limits.as_object().cloned().unwrap_or_default();
    let mut nested = settings.get("limits").and_then(Value::as_object).cloned().unwrap_or_default();
    json_assign(&mut nested, &limits);
    json_assign(&mut settings, &limits);
    settings.insert("limits".into(), nested.into());
    database.run(PUT_MAIN_BOARD, params![stringify(&settings), timestamp, timestamp])?;
    const PUT_META: &str = "INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value";
    database.run(PUT_META, params!["next_task_id", number_text(state.next_task_id)])?;
    database.run(PUT_META, params!["next_run_id", number_text(state.next_run_id)])?;

    let board_ids: HashMap<String, i64> = database.all("SELECT id, slug FROM boards", [])?.iter().map(|row| (row.string("slug"), row.int("id"))).collect();
    for (position, task) in state.tasks.iter().enumerate() {
        let slug = if task.board_slug.is_empty() { "main" } else { &task.board_slug };
        let Some(board_id) = board_ids.get(slug).filter(|id| **id != 0) else {
            bail!("board not found for task {}: {}", task.id, task.board_slug);
        };
        database.run(
            PUT_TASK,
            params![
                task.id,
                board_id,
                task.title,
                task.status.as_str(),
                task.created_at,
                task.updated_at,
                task.completed_at,
                task.description,
                stringify(&task.acceptance_criteria),
                task.priority.as_str(),
                i64::from(task.review.required),
                task.review.reviewer,
                task.summary,
                task.blocked_reason,
                task.assignee,
                task.workspace.as_ref().map(|workspace| stringify(&workspace.to_value())),
                task.scheduled_at,
                task.timezone,
                task.execution.engine,
                task.execution.model,
                task.execution.effort,
                task.execution.timeout_ms,
                task.execution.max_retries,
                stringify(&task.created_by.0),
                task.revision,
                position as i64,
                stringify(&task.extra),
            ],
        )?;
    }

    let retained: HashSet<&str> = state.tasks.iter().map(|task| task.id.as_str()).collect();
    for row in database.all("SELECT id FROM tasks", [])? {
        if !retained.contains(row.text("id")) {
            database.run("DELETE FROM tasks WHERE id = ?", [row.text("id")])?;
        }
    }

    for task in &state.tasks {
        let parent = task.parent_task_id.as_deref().filter(|parent| !parent.is_empty());
        database.run("UPDATE tasks SET parent_task_id = ? WHERE id = ?", params![parent, task.id])?;
    }

    for task in &state.tasks {
        database.run("DELETE FROM task_dependencies WHERE task_id = ?", [&task.id])?;
        database.run("DELETE FROM task_labels WHERE task_id = ?", [&task.id])?;
        database.run("DELETE FROM checklist_items WHERE task_id = ?", [&task.id])?;
        database.run("DELETE FROM artifacts WHERE task_id = ?", [&task.id])?;
        for (position, dependency) in task.dependencies.iter().enumerate() {
            database
                .run("INSERT INTO task_dependencies (task_id, depends_on_task_id, position) VALUES (?, ?, ?)", params![task.id, dependency, position as i64])?;
        }
        for (position, label) in task.labels.iter().enumerate() {
            database.run("INSERT INTO task_labels (task_id, label, position) VALUES (?, ?, ?)", params![task.id, label, position as i64])?;
        }
        for (position, item) in task.checklist.iter().enumerate() {
            database.run(
                "INSERT INTO checklist_items (
          task_id, item_id, text, done, created_at, completed_at, position, extensions_json
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                params![task.id, item.id, item.text, i64::from(item.done), item.created_at, item.completed_at, position as i64, stringify(&item.extra),],
            )?;
        }
        for (position, artifact) in task.artifacts.iter().enumerate() {
            database.run(
                "INSERT INTO artifacts (task_id, kind, value, created_at, position, extensions_json)
        VALUES (?, ?, ?, ?, ?, ?)",
                params![task.id, artifact.kind, artifact.value, artifact.created_at, position as i64, stringify(&artifact.extra)],
            )?;
        }
        for (position, run) in task.runs.iter().enumerate() {
            let status = if run.status == BoardTaskRunStatus::Done { BoardTaskRunStatus::Succeeded } else { run.status };
            database.run(
                PUT_RUN,
                params![
                    run.id,
                    task.id,
                    status.as_str(),
                    run.started_at,
                    run.last_heartbeat_at,
                    run.heartbeat_note,
                    run.completed_at,
                    run.summary,
                    run.error,
                    run.log_text,
                    run.input_tokens,
                    run.output_tokens,
                    run.cost_usd,
                    position as i64,
                    stringify(&run.extra),
                ],
            )?;
        }
        let retained: HashSet<&str> = task.runs.iter().map(|run| run.id.as_str()).collect();
        for row in database.all("SELECT id FROM runs WHERE task_id = ?", [&task.id])? {
            if !retained.contains(row.text("id")) {
                database.run("DELETE FROM runs WHERE id = ?", [row.text("id")])?;
            }
        }
    }
    Ok(())
}

use tb_js::json::assign as json_assign;

fn user_version(database: &Database) -> Res<i64> {
    Ok(database.get("PRAGMA user_version", [])?.map_or(0, |row| row.int("user_version")))
}

fn newer_schema(version: i64) -> String {
    format!("schema {version} is newer than supported {KANBAN_SCHEMA_VERSION}; upgrade TaroCub")
}

fn apply_schema(database: &Database) -> Res {
    let current = user_version(database)?;
    if current > KANBAN_SCHEMA_VERSION {
        bail!("Kanban database {}", newer_schema(current));
    }
    if current < 1 {
        database.exec(SCHEMA_SQL)?;
        return database.exec(&format!("PRAGMA user_version = {KANBAN_SCHEMA_VERSION}"));
    }
    if current < 2 {
        database.exec(EVENTS_V2_SQL)?;
        database.exec(&format!("PRAGMA user_version = {KANBAN_SCHEMA_VERSION}"))?;
    }
    Ok(())
}

fn assert_database_healthy(database: &Database) -> Res {
    let version = user_version(database)?;
    if version != KANBAN_SCHEMA_VERSION {
        bail!("Kanban database schema check failed: expected {KANBAN_SCHEMA_VERSION}, got {version}");
    }
    let check = database.get("PRAGMA quick_check(1)", [])?;
    let result = check.as_ref().map_or("no result", |row| row.text("quick_check"));
    if result != "ok" {
        bail!("Kanban database quick check failed: {result}");
    }
    let violations = database.all("PRAGMA foreign_key_check", [])?.len();
    if violations > 0 {
        bail!("Kanban database foreign-key check failed with {violations} violation(s)");
    }
    Ok(())
}

fn find_dependency_cycle(rows: &[Row]) -> Option<Vec<String>> {
    let mut graph: Vec<(String, Vec<String>)> = Vec::new();
    for row in rows {
        let (task, dependency) = (row.string("task_id"), row.string("depends_on_task_id"));
        match graph.iter_mut().find(|(id, _)| *id == task) {
            Some((_, dependencies)) => dependencies.push(dependency.clone()),
            None => graph.push((task, vec![dependency.clone()])),
        }
        if !graph.iter().any(|(id, _)| *id == dependency) {
            graph.push((dependency, Vec::new()));
        }
    }
    crate::board_store::find_cycle(&graph)
}

/// `inspectDatabase`: what the check after a migration needs. `diagnostics()`
/// itself is only used by tests of the original and is not ported.
fn inspect_database(database: &Database, database_path: &str) -> Res<Value> {
    let schema_version = user_version(database)?;
    let integrity = database.get("PRAGMA integrity_check", [])?;
    let integrity = integrity.as_ref().map_or("no result", |row| row.text("integrity_check"));
    let foreign_keys = database.all("PRAGMA foreign_key_check", [])?.len();
    let mut issues = Vec::new();
    if schema_version != KANBAN_SCHEMA_VERSION {
        issues.push(format!("expected schema {KANBAN_SCHEMA_VERSION}, got {schema_version}"));
    }
    if integrity != "ok" {
        issues.push(format!("integrity check: {integrity}"));
    }
    if foreign_keys > 0 {
        issues.push(format!("{foreign_keys} foreign-key violation(s)"));
    }
    let report = |initialized: bool, tasks: i64, runs: i64, conflicts: i64, cycle: Option<Vec<String>>, issues: Vec<String>, last: Option<Value>| {
        tb_js::obj! {
            "ok": issues.is_empty(),
            "initialized": initialized,
            "pendingLegacyMigration": false,
            "databasePath": database_path,
            "schemaVersion": schema_version,
            "integrityCheck": integrity,
            "foreignKeyViolations": foreign_keys,
            "taskCount": tasks,
            "runCount": runs,
            "activeRunConflicts": conflicts,
            "dependencyCycle": cycle,
            "issues": issues,
            "lastMigration" ?: last,
        }
    };
    if schema_version != KANBAN_SCHEMA_VERSION {
        return Ok(report(false, 0, 0, 0, None, issues, None));
    }
    let total = |sql: &str| -> Res<i64> { Ok(database.get(sql, [])?.map_or(0, |row| row.int("count"))) };
    let task_count = total("SELECT count(*) AS count FROM tasks")?;
    let run_count = total("SELECT count(*) AS count FROM runs")?;
    let conflicts = total("SELECT count(*) AS count FROM (SELECT task_id FROM runs WHERE status = 'running' GROUP BY task_id HAVING count(*) > 1)")?;
    let dependencies = database.all("SELECT task_id, depends_on_task_id, position FROM task_dependencies ORDER BY task_id, position", [])?;
    let migration = database.get(LAST_MIGRATION, [])?.map(MigrationRow::from);
    let cycle = find_dependency_cycle(&dependencies);
    if conflicts > 0 {
        issues.push(format!("{conflicts} task(s) have multiple active runs"));
    }
    if let Some(cycle) = &cycle {
        issues.push(format!("dependency cycle: {}", cycle.join(" -> ")));
    }
    let last = migration.map(|row| {
        tb_js::obj! {
            "sourceSha256": row.source_sha256,
            "backupPath": row.backup_path,
            "sourceTaskCount": row.source_task_count,
            "sourceRunCount": row.source_run_count,
            "schemaVersion": row.schema_version,
            "completedAt": row.completed_at,
        }
    });
    Ok(report(true, task_count, run_count, conflicts, cycle, issues, last))
}

#[derive(Clone, Debug)]
struct MigrationRow {
    source_sha256: String,
    backup_path: String,
    source_task_count: i64,
    source_run_count: i64,
    schema_version: i64,
    completed_at: String,
}

impl From<Row> for MigrationRow {
    fn from(row: Row) -> Self {
        Self {
            source_sha256: row.string("source_sha256"),
            backup_path: row.string("backup_path"),
            source_task_count: row.int("source_task_count"),
            source_run_count: row.int("source_run_count"),
            schema_version: row.int("schema_version"),
            completed_at: row.string("completed_at"),
        }
    }
}

async fn write_migration_sentinel(legacy_path: &str, source_sha256: &str, backup_path: &str, completed_at: &str) -> Res {
    let temporary = format!("{legacy_path}.{}.tmp", hash::uuid());
    let sentinel = tb_js::obj! {
        "schemaVersion": MIGRATION_SENTINEL_SCHEMA_VERSION,
        "kind": "tarocub-kanban-migrated",
        "authoritativeStore": "kanban.sqlite",
        "sourceSha256": source_sha256,
        "backupFile": path::basename(backup_path),
        "completedAt": completed_at,
    };
    let renamed = async {
        fs::write(&temporary, format!("{}\n", stringify_pretty(&sentinel)), Some(STATE_FILE_MODE), Flag::Replace).await?;
        fs::sync_file(&temporary).await?;
        fs::rename(&temporary, legacy_path).await
    };
    if let Err(error) = renamed.await {
        let _ = fs::unlink(&temporary).await;
        return Err(error);
    }
    fs::chmod(legacy_path, STATE_FILE_MODE).await?;
    fs::sync_dir(path::dirname(legacy_path)).await
}

async fn create_legacy_backup(legacy_path: &str, completed_at: &str) -> Res<String> {
    require_regular_file(legacy_path, "Legacy Board state").await?;
    let suffix = re!("[-:.]", "g").replace_all(completed_at, "");
    let backup_path = format!("{legacy_path}.migration-{suffix}-{}.bak", hash::uuid());
    fs::copy(legacy_path, &backup_path, false).await?;
    fs::chmod(&backup_path, STATE_FILE_MODE).await?;
    fs::sync_file(&backup_path).await?;
    Ok(backup_path)
}

async fn sha256_file(file: &str, label: &str) -> Res<String> {
    require_regular_file(file, label).await?;
    Ok(hash::sha256_hex(fs::read(file).await?))
}

async fn verify_migration_backup(migration: &MigrationRow, legacy_path: &str, allow_missing: bool) -> Res {
    let backup = migration.backup_path.as_str();
    let folder = |file: &str| path::dirname(&path::resolve(&[file]));
    if folder(backup) != folder(legacy_path)
        || !path::basename(backup).starts_with(&format!("{}.migration-", path::basename(legacy_path)))
        || !backup.ends_with(".bak")
    {
        bail!("Kanban migration receipt has an invalid backup path: {backup}");
    }
    if allow_missing && !path_exists(backup).await? {
        return Ok(());
    }
    if sha256_file(backup, "Kanban migration backup").await? != migration.source_sha256 {
        bail!("Kanban migration backup hash does not match its receipt: {backup}");
    }
    Ok(())
}

async fn remove_temporary_database_files(database_path: &str) -> Res {
    for suffix in ["", "-wal", "-shm"] {
        fs::optional(fs::unlink(format!("{database_path}{suffix}")).await)?;
    }
    Ok(())
}

fn is_sentinel(raw: &Value) -> bool {
    raw.str_prop("kind") == Some("tarocub-kanban-migrated")
}

struct Inner {
    state_dir: String,
    database_path: String,
    legacy_path: String,
    ready: RefCell<Option<Promise<()>>>,
}

#[derive(Clone)]
pub struct SqliteKanbanRepository(Rc<Inner>);

impl SqliteKanbanRepository {
    pub fn new(state_dir: &str) -> Self {
        Self(Rc::new(Inner {
            state_dir: state_dir.to_owned(),
            database_path: resolve_kanban_database_path(state_dir),
            legacy_path: resolve_legacy_board_path(state_dir),
            ready: RefCell::new(None),
        }))
    }

    /// `readState`, `queryOne` and `queryAll` outside a transaction: a
    /// connection of its own that cannot write.
    pub(crate) async fn read<T: Send + 'static>(&self, work: impl FnOnce(&Database) -> Res<T> + Send + 'static) -> Res<T> {
        self.ensure_ready().await?;
        let database_path = self.0.database_path.clone();
        job(move || {
            let database = Database::open(&database_path, Mode::ReadOnly)?;
            let result = configure_database(&database, false, true).and_then(|()| work(&database));
            database.close()?;
            result
        })
        .await
    }

    pub(crate) async fn transaction<T: Send + 'static>(&self, work: impl FnOnce(&Database) -> Res<T> + Send + 'static) -> Res<T> {
        self.ensure_ready().await?;
        let database_path = self.0.database_path.clone();
        let result = job(move || {
            let database = Database::open(&database_path, Mode::ReadWrite)?;
            let result = configure_database(&database, true, true).and_then(|()| database.immediate(work));
            database.close()?;
            result
        })
        .await;
        self.after_writing(result).await
    }

    /// Restores the permissions of the files after a connection that could
    /// write, whatever it ended with; not if there never was a connection.
    async fn after_writing<T>(&self, result: Res<T>) -> Res<T> {
        if !result.as_ref().is_err_and(|error| error.has_code("SQLITE_CANTOPEN")) {
            tighten_sqlite_permissions(&self.0.database_path).await?;
        }
        result
    }

    async fn ensure_ready(&self) -> Res {
        let waiting = self.0.ready.borrow().clone();
        let ready = match waiting {
            Some(ready) => ready,
            None => {
                let this = self.clone();
                let started = Promise::start(async move {
                    let result = this.initialize().await;
                    if result.is_err() {
                        *this.0.ready.borrow_mut() = None;
                    }
                    result
                });
                // A failure without any waiting would already have cleared it.
                if !started.is_settled() {
                    *self.0.ready.borrow_mut() = Some(started.clone());
                }
                started
            }
        };
        ready.await
    }

    async fn initialize(&self) -> Res {
        ensure_private_directory(&self.0.state_dir, "State directory").await?;
        ensure_private_directory(&resolve_kanban_asset_directory(&self.0.state_dir), "Kanban asset root").await?;
        let this = self.clone();
        let mutex_path = format!("{}.migration", self.0.database_path);
        let prepare = move || async move {
            if path_exists(&this.0.database_path).await? {
                require_regular_file(&this.0.database_path, "Kanban database").await?;
                return this.prepare_existing_database().await;
            }
            if path_exists(&this.0.legacy_path).await? {
                require_regular_file(&this.0.legacy_path, "Legacy Board state").await?;
                return this.migrate_legacy_database().await;
            }
            this.create_fresh_database().await
        };
        with_file_mutex(&mutex_path, prepare, FileMutexOptions::default()).await
    }

    async fn prepare_existing_database(&self) -> Res {
        require_regular_file(&self.0.database_path, "Kanban database").await?;
        let database_path = self.0.database_path.clone();
        let result = job(move || {
            let database = Database::open(&database_path, Mode::ReadWrite)?;
            let result = prepare(&database, &database_path);
            database.close()?;
            result
        })
        .await;
        let migration = self.after_writing(result).await?;
        self.reconcile_legacy_sentinel(migration).await
    }

    /// Fills a database file beside the real one, then publishes it by rename.
    async fn build_database(&self, temporary: &str, fill: impl FnOnce(&Database) -> Res + Send + 'static) -> Res {
        create_private_empty_file(temporary).await?;
        let file = temporary.to_owned();
        job(move || {
            let database = Database::open(&file, Mode::ReadWrite)?;
            let result = configure_database(&database, true, false).and_then(|()| database.immediate(fill));
            database.close()?;
            result
        })
        .await?;
        fs::sync_file(temporary).await?;
        fs::rename(temporary, &self.0.database_path).await?;
        fs::sync_dir(&self.0.state_dir).await
    }

    async fn create_fresh_database(&self) -> Res {
        let temporary = format!("{}.{}.tmp", self.0.database_path, hash::uuid());
        let result = async {
            self.build_database(&temporary, |database| {
                apply_schema(database)?;
                replace_state_in_database(database, &default_state())?;
                assert_database_healthy(database)
            })
            .await?;
            self.prepare_existing_database().await
        }
        .await;
        if result.is_err() {
            remove_temporary_database_files(&temporary).await?;
        }
        result
    }

    async fn migrate_legacy_database(&self) -> Res {
        let legacy_path = &self.0.legacy_path;
        require_regular_file(legacy_path, "Legacy Board state").await?;
        let source = fs::read_text(legacy_path).await?;
        let raw = json::parse(&source).map_err(|error| JsError::new(format!("invalid board store state: {}", error.message())))?;
        if is_sentinel(&raw) {
            bail!("Kanban database is missing but {legacy_path} is a migration sentinel; restore kanban.sqlite from backup");
        }
        if let Some(version) = raw.f64_prop("schemaVersion")
            && version > CURRENT_SCHEMA_VERSION as f64
        {
            bail!(
                "State file board.json has schema version {}, but this bridge supports up to {CURRENT_SCHEMA_VERSION}. Upgrade the bridge.",
                number_text(version),
            );
        }
        let state = parse_board_store_state(&raw)?;
        let source_sha256 = hash::sha256_hex(&source);
        let completed_at = time::now_iso();
        let backup_path = create_legacy_backup(legacy_path, &completed_at).await?;
        let temporary = format!("{}.{}.tmp", self.0.database_path, hash::uuid());
        let result = async {
            let receipt = MigrationRow {
                source_sha256: source_sha256.clone(),
                backup_path: backup_path.clone(),
                source_task_count: state.tasks.len() as i64,
                source_run_count: state.tasks.iter().map(|task| task.runs.len() as i64).sum(),
                schema_version: KANBAN_SCHEMA_VERSION,
                completed_at: completed_at.clone(),
            };
            let file = temporary.clone();
            self.build_database(&temporary, move |database| import(database, &file, &state, &receipt)).await?;
            write_migration_sentinel(legacy_path, &source_sha256, &backup_path, &completed_at).await?;
            self.prepare_existing_database().await
        }
        .await;
        if result.is_err() {
            remove_temporary_database_files(&temporary).await?;
        }
        result
    }

    async fn reconcile_legacy_sentinel(&self, migration: Option<MigrationRow>) -> Res {
        let (legacy_path, database_path) = (&self.0.legacy_path, &self.0.database_path);
        if !path_exists(legacy_path).await? {
            return Ok(());
        }
        require_regular_file(legacy_path, "Legacy Board state").await?;
        let source = fs::read_text(legacy_path).await?;
        let conflict = || JsError::new(format!("Conflicting legacy Board state exists beside {database_path}; run board diagnostics before continuing"));
        let raw = json::parse(&source).map_err(|_| conflict())?;
        if is_sentinel(&raw) {
            let matching = migration.filter(|migration| {
                raw.str_prop("authoritativeStore") == Some("kanban.sqlite")
                    && raw.str_prop("sourceSha256") == Some(&migration.source_sha256)
                    && raw.str_prop("backupFile") == Some(path::basename(&migration.backup_path))
            });
            let Some(migration) = matching else {
                bail!("Conflicting legacy Board migration sentinel exists beside {database_path}; run board diagnostics before continuing");
            };
            return verify_migration_backup(&migration, legacy_path, true).await;
        }
        let source_sha256 = hash::sha256_hex(&source);
        let migration = migration.filter(|migration| migration.source_sha256 == source_sha256).ok_or_else(conflict)?;
        verify_migration_backup(&migration, legacy_path, false).await?;
        write_migration_sentinel(legacy_path, &source_sha256, &migration.backup_path, &migration.completed_at).await
    }
}

fn prepare(database: &Database, database_path: &str) -> Res<Option<MigrationRow>> {
    configure_database(database, false, true)?;
    let version = user_version(database)?;
    if version == 0 {
        bail!("Kanban database {database_path} is empty or uninitialized; restore it or run board diagnostics");
    }
    if version > KANBAN_SCHEMA_VERSION {
        bail!("Kanban database {}", newer_schema(version));
    }
    configure_database(database, true, true)?;
    database.immediate(|database| {
        apply_schema(database)?;
        let main = database.get("SELECT count(*) AS count FROM boards WHERE slug = 'main'", [])?;
        if main.map_or(0, |row| row.int("count")) == 0 {
            replace_state_in_database(database, &default_state())?;
        }
        assert_database_healthy(database)?;
        Ok(database.get(LAST_MIGRATION, [])?.map(MigrationRow::from))
    })
}

fn import(database: &Database, database_path: &str, state: &BoardStoreState, receipt: &MigrationRow) -> Res {
    apply_schema(database)?;
    replace_state_in_database(database, state)?;
    database.run(
        "INSERT INTO migration_history (
              source_sha256, backup_path, source_task_count, source_run_count, schema_version, completed_at
            ) VALUES (?, ?, ?, ?, ?, ?)",
        params![receipt.source_sha256, receipt.backup_path, receipt.source_task_count, receipt.source_run_count, receipt.schema_version, receipt.completed_at,],
    )?;
    let diagnostics = inspect_database(database, database_path)?;
    if diagnostics.bool_prop("ok") != Some(true)
        || diagnostics.i64_prop("taskCount") != Some(receipt.source_task_count)
        || diagnostics.i64_prop("runCount") != Some(receipt.source_run_count)
    {
        bail!("Kanban migration verification failed: {}", stringify(&diagnostics));
    }
    Ok(())
}
