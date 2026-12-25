//! What the adapter reads from the files of a Kimi session: the turns recorded
//! in the agents' wires, and the output and ownership of background tasks.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::io::SeekFrom;

use super::terminals::is_path_inside;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Map, Promise, Value, fs, hash, path, re, time};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use super::{
    KIMI_FOREGROUND_WIRE_RECHECK_MS, MAX_BACKGROUND_TASK_OUTPUT_BYTES, MAX_KIMI_FOREGROUND_UPDATE_BYTES, MAX_KIMI_FOREGROUND_UPDATES, MAX_KIMI_WIRE_TAIL_BYTES,
};
use crate::kimi_plan_wire::{parse_kimi_wire_record, turn_id as text_of};

#[derive(Clone, Debug, PartialEq)]
pub struct ForegroundReceipt {
    pub turn_id: String,
    pub at: f64,
}

/// ACP 2.9 forwards autonomous text without a turn ID. Confirm admission
/// through an exact local user-prompt receipt once per foreground turn.
pub struct ForegroundScope {
    pub prompt: String,
    pub sent_at: i64,
    pub workspace: String,
    pub receipt: RefCell<Option<ForegroundReceipt>>,
    pub overflowed: Cell<bool>,
    checks: Cell<u32>,
    checking: RefCell<Option<Promise<Option<ForegroundReceipt>>>>,
    next_check_at: Cell<i64>,
    quarantined: RefCell<Vec<(Value, i64)>>,
    quarantined_bytes: Cell<usize>,
}

impl ForegroundScope {
    pub fn new(prompt: String, sent_at: i64, workspace: String) -> Self {
        Self {
            prompt,
            sent_at,
            workspace,
            receipt: RefCell::new(None),
            overflowed: Cell::new(false),
            checks: Cell::new(0),
            checking: RefCell::new(None),
            next_check_at: Cell::new(0),
            quarantined: RefCell::default(),
            quarantined_bytes: Cell::new(0),
        }
    }

    /// `holdKimiForegroundUpdate`
    pub fn hold(&self, notification: Value, received_at: i64) {
        if self.overflowed.get() {
            return;
        }
        let mut updates = self.quarantined.borrow_mut();
        let bytes = self.quarantined_bytes.get() + notification.get("update").map_or(0, |update| tb_js::json::stringify(update).len());
        if updates.len() >= MAX_KIMI_FOREGROUND_UPDATES || bytes > MAX_KIMI_FOREGROUND_UPDATE_BYTES {
            self.overflowed.set(true);
            return;
        }
        self.quarantined_bytes.set(bytes);
        updates.push((notification, received_at));
    }

    /// `takeKimiForegroundUpdates`
    pub fn take(&self) -> Vec<(Value, i64)> {
        self.quarantined_bytes.set(0);
        self.quarantined.take()
    }

    /// `confirmKimiForeground`
    pub async fn confirm(&self, engine_home: Option<&str>, session_id: &str, received_at: i64) -> Option<ForegroundReceipt> {
        let known = self.receipt.borrow().is_some();
        let running = self.checking.borrow().clone();
        if !known && (running.is_some() || self.checks.get() < 2 && time::now_ms() >= self.next_check_at.get()) {
            let checking = running.unwrap_or_else(|| {
                self.checks.set(self.checks.get() + 1);
                let read = read_kimi_foreground_receipt(
                    engine_home.map(str::to_owned),
                    session_id.to_owned(),
                    self.workspace.clone(),
                    self.prompt.clone(),
                    self.sent_at,
                );
                let checking = Promise::start(async move { Ok(read.await) });
                *self.checking.borrow_mut() = Some(checking.clone());
                checking
            });
            *self.receipt.borrow_mut() = checking.await.ok().flatten();
            *self.checking.borrow_mut() = None;
            self.next_check_at.set(time::now_ms() + KIMI_FOREGROUND_WIRE_RECHECK_MS);
        }
        // An old turn can issue an ACP update just before the foreground starts,
        // while the lookup completes afterwards. Its arrival predates this receipt.
        self.receipt.borrow().clone().filter(|receipt| receipt.at <= received_at as f64)
    }
}

/// Kimi hooks echo the exact prompt text; our turns carry a private
/// instruction prefix, so equality identifies this adapter's own input.
pub fn kimi_prompt_matches(hook_prompt: Option<&str>, sent_prompt: &str) -> bool {
    hook_prompt.is_some_and(|prompt| trim(prompt) == trim(sent_prompt))
}

pub fn is_safe_kimi_path_segment(value: &str) -> bool {
    value != "." && value != ".." && re!(r"^[A-Za-z0-9._-]+$").test(value)
}

fn session_directory(session_id: &str) -> String {
    if session_id.starts_with("session_") { session_id.to_owned() } else { format!("session_{session_id}") }
}

struct AgentDirectories {
    real_sessions_root: String,
    /// `(<session>/agents, agent name)`
    agents: Vec<(String, String)>,
}

/// The directories of a session's agents, in every workspace bucket.
async fn agent_directories(engine_home: &str, session_id: &str) -> Option<AgentDirectories> {
    let sessions_root = path::join(&[engine_home, "sessions"]);
    let real_sessions_root = fs::realpath(&sessions_root).await.ok()?;
    let entries = fs::read_dir(&sessions_root).await.ok()?;
    let parents = entries.into_iter().filter(|entry| entry.is_dir && is_safe_kimi_path_segment(&entry.name));
    let parents = std::iter::once(sessions_root.clone()).chain(parents.map(|entry| path::join(&[&sessions_root, &entry.name])));
    let session = session_directory(session_id);
    let mut agents = Vec::new();
    for parent in parents {
        let directory = path::join(&[&parent, &session, "agents"]);
        let Ok(entries) = fs::read_dir(&directory).await else { continue };
        let found = entries.into_iter().filter(|entry| entry.is_dir && is_safe_kimi_path_segment(&entry.name));
        agents.extend(found.map(|entry| (directory.clone(), entry.name)));
    }
    Some(AgentDirectories { real_sessions_root, agents })
}

/// The physical path when it lies below the sessions directory.
async fn resolve_below(real_root: &str, candidate: &str) -> Option<String> {
    let resolved = fs::realpath(candidate).await.ok()?;
    (resolved != real_root && is_path_inside(real_root, &resolved)).then_some(resolved)
}

pub async fn list_kimi_session_wire_paths(engine_home: Option<&str>, session_id: &str) -> Vec<String> {
    let Some(engine_home) = engine_home.filter(|home| !home.is_empty() && is_safe_kimi_path_segment(session_id)) else { return Vec::new() };
    let Some(found) = agent_directories(engine_home, session_id).await else { return Vec::new() };
    let mut wire_paths = Vec::new();
    for (directory, agent) in &found.agents {
        // Kimi may rotate or replace a wire while a task-origin turn runs.
        wire_paths.extend(resolve_below(&found.real_sessions_root, &path::join(&[directory, agent, "wire.jsonl"])).await);
    }
    wire_paths
}

/// The last `limit` bytes of a regular file, and whether something came before.
async fn read_tail(file: &str, limit: u64) -> Option<(Vec<u8>, bool)> {
    let mut handle = tokio::fs::File::open(file).await.ok()?;
    let info = handle.metadata().await.ok()?;
    if !info.is_file() || info.len() == 0 {
        return None;
    }
    let start = info.len().saturating_sub(limit);
    handle.seek(SeekFrom::Start(start)).await.ok()?;
    let mut bytes = Vec::with_capacity((info.len() - start) as usize);
    handle.take(info.len() - start).read_to_end(&mut bytes).await.ok()?;
    Some((bytes, start > 0))
}

async fn read_kimi_wire_tail(wire_path: &str) -> String {
    let Some((bytes, cut)) = read_tail(wire_path, MAX_KIMI_WIRE_TAIL_BYTES).await else { return String::new() };
    let mut tail = String::from_utf8_lossy(&bytes).into_owned();
    if cut {
        tail = tail.find('\n').map_or_else(String::new, |line| tail[line + 1..].to_owned());
    }
    tail
}

async fn kimi_foreground_wire_paths(engine_home: Option<&str>, session_id: &str, workspace: &str) -> Vec<String> {
    let Some(engine_home) = engine_home.filter(|home| !home.is_empty() && is_safe_kimi_path_segment(session_id)) else { return Vec::new() };
    let Ok(sessions) = fs::realpath(path::join(&[engine_home, "sessions"])).await else { return Vec::new() };
    let physical = fs::realpath(workspace).await.unwrap_or_else(|_| workspace.to_owned());
    let mut directories = vec![workspace.to_owned()];
    if physical != workspace {
        directories.push(physical);
    }
    let mut wires = Vec::new();
    for directory in directories {
        // Kimi's 2.9 CLI keys local workspaces by normalized path. Avoid scanning
        // all workspace buckets just to stream one owned turn.
        let normalized = directory.replace('\\', "/");
        let normalized = normalized.trim_end_matches('/');
        let name = normalized.rsplit('/').next().unwrap_or_default().to_lowercase();
        let dashed = re!(r"[^a-z0-9._-]+", "g").replace_all(&name, "-");
        let slug = tb_js::string::head16(dashed.trim_matches('-'), 40).trim_matches('-');
        let slug = if matches!(slug, "" | "." | "..") { "workspace" } else { slug };
        let bucket = format!("wd_{slug}_{}", &hash::sha256_hex(normalized)[..12]);
        let candidate = path::join(&[&sessions, &bucket, &session_directory(session_id), "agents", "main", "wire.jsonl"]);
        if let Ok(wire) = fs::realpath(candidate).await
            && is_path_inside(&sessions, &wire)
        {
            wires.push(wire);
        }
    }
    wires
}

fn is_main_agent(record: &Map<String, Value>) -> bool {
    record.get("agentId").and_then(Value::as_str).is_none_or(|agent| agent == "main")
}

fn is_type(record: &Map<String, Value>, kind: &str) -> bool {
    record.get("type").and_then(Value::as_str) == Some(kind)
}

fn time_of(record: &Map<String, Value>) -> Option<f64> {
    record.get("time").and_then(Value::as_f64)
}

/// `String(record.turnId ?? "")`
fn turn_of(value: Option<&Value>) -> String {
    text_of(value).unwrap_or_default()
}

async fn read_kimi_foreground_receipt(
    engine_home: Option<String>,
    session_id: String,
    workspace: String,
    prompt: String,
    sent_at: i64,
) -> Option<ForegroundReceipt> {
    // The worker owns this session's write lock. Match the prompt, origin and
    // timestamp rather than using the newest turn regardless of its owner.
    for wire in kimi_foreground_wire_paths(engine_home.as_deref(), &session_id, &workspace).await {
        let tail = read_kimi_wire_tail(&wire).await;
        for line in tail.rsplit('\n').filter(|line| line.contains("turn.prompt")) {
            let Some(record) = parse_kimi_wire_record(line).filter(|record| is_type(record, "turn.prompt") && is_main_agent(record)) else {
                continue;
            };
            let Some(at) = time_of(&record).filter(|at| *at >= sent_at as f64) else { continue };
            let is_user = record.get("origin").and_then(|origin| origin.str_prop("kind")) == Some("user");
            let part = record.get("input").and_then(Value::as_array).and_then(|input| input.first());
            let part = part.filter(|part| part.str_prop("type") == Some("text")).and_then(|part| part.str_prop("text"));
            let turn_id = turn_of(record.get("turnId"));
            if is_user && kimi_prompt_matches(part, &prompt) && is_safe_kimi_path_segment(&turn_id) {
                return Some(ForegroundReceipt { turn_id, at });
            }
        }
    }
    None
}

/// The task whose review turn started last, among the candidates.
pub async fn resolve_kimi_task_origin_from_wire(engine_home: Option<&str>, session_id: &str, candidate_task_ids: &[String]) -> Option<String> {
    let candidates: HashSet<&str> = candidate_task_ids.iter().map(String::as_str).filter(|id| is_safe_kimi_path_segment(id)).collect();
    if candidates.is_empty() {
        return None;
    }
    let mut latest: Option<(String, f64)> = None;
    for wire_path in list_kimi_session_wire_paths(engine_home, session_id).await {
        let tail = read_kimi_wire_tail(&wire_path).await;
        for line in tail.rsplit('\n').map(trim).filter(|line| !line.is_empty()) {
            let Some(record) = parse_kimi_wire_record(line).filter(|record| is_type(record, "turn.prompt")) else { continue };
            let origin = record.get("origin").filter(|origin| origin.str_prop("kind") == Some("task"));
            let Some(task_id) = origin.and_then(|origin| origin.str_prop("taskId")).filter(|id| candidates.contains(id)) else { continue };
            let time = time_of(&record).unwrap_or(0.0);
            if latest.as_ref().is_none_or(|(_, known)| time >= *known) {
                latest = Some((task_id.to_owned(), time));
            }
            break;
        }
    }
    latest.map(|(task_id, _)| task_id)
}

pub async fn read_kimi_task_review_text_from_wire(engine_home: Option<&str>, session_id: &str, task_id: &str, turn_id: &str) -> Option<String> {
    if !is_safe_kimi_path_segment(task_id) {
        return None;
    }
    read_kimi_turn_text_from_wire(engine_home, session_id, turn_id, TurnText { task_id: Some(task_id), ..TurnText::default() }).await
}

#[derive(Clone, Copy, Default)]
pub struct TurnText<'a> {
    pub task_id: Option<&'a str>,
    pub main_agent_only: bool,
    pub earlier_text: bool,
}

/// The final text of one ended Kimi turn. A task id restricts it to that
/// task-origin review; without one only a non-task turn of the main agent
/// matches (a queued user prompt has no ACP driver, so the wire holds its reply).
pub async fn read_kimi_turn_text_from_wire(engine_home: Option<&str>, session_id: &str, turn_id: &str, options: TurnText<'_>) -> Option<String> {
    if !is_safe_kimi_path_segment(turn_id) {
        return None;
    }
    let mut latest: Option<(String, f64)> = None;
    for wire_path in list_kimi_session_wire_paths(engine_home, session_id).await {
        let tail = read_kimi_wire_tail(&wire_path).await;
        let mut turn = TurnReader::default();
        for line in tail.split('\n').map(trim).filter(|line| !line.is_empty()) {
            if let Some(record) = parse_kimi_wire_record(line).filter(|record| !options.main_agent_only || is_main_agent(record)) {
                turn.read(&record, turn_id, options.task_id);
            }
        }
        let own = trim(&turn.text);
        let text = if own.is_empty() && options.earlier_text { &turn.earlier_text } else { own };
        // An empty completed turn is still a useful lifecycle signal. Callers can
        // fall back to the captured task result while using `None` to mean the
        // wire has not proved that this review ended yet.
        let newest = latest.as_ref().is_none_or(|(_, time)| turn.latest_time >= *time);
        if turn.saw_target && turn.completed && !text.contains('\0') && newest {
            latest = Some((text.to_owned(), turn.latest_time));
        }
    }
    latest.map(|(text, _)| text)
}

struct TurnReader {
    pending_origin_task_id: Option<String>,
    origin_compatible: bool,
    saw_target: bool,
    completed: bool,
    latest_time: f64,
    text: String,
    /// What the turn last wrote before a tool step. A turn can end right after
    /// a tool step (more input was steered in), leaving no text of its own.
    earlier_text: String,
}

impl Default for TurnReader {
    fn default() -> Self {
        Self {
            pending_origin_task_id: None,
            origin_compatible: true,
            saw_target: false,
            completed: false,
            latest_time: 0.0,
            text: String::new(),
            earlier_text: String::new(),
        }
    }
}

impl TurnReader {
    fn start_next_step(&mut self) {
        let written = trim(&self.text);
        if !written.is_empty() {
            self.earlier_text = written.to_owned();
        }
        self.text.clear();
    }

    fn read(&mut self, record: &Map<String, Value>, turn_id: &str, task_id: Option<&str>) {
        match record.get("type").and_then(Value::as_str) {
            Some("turn.prompt") => {
                let origin = record.get("origin").filter(|origin| origin.str_prop("kind") == Some("task"));
                self.pending_origin_task_id = origin.and_then(|origin| origin.str_prop("taskId")).map(str::to_owned);
            }
            Some("turn.ended") => {
                if turn_of(record.get("turnId")) == turn_id && self.origin_compatible {
                    self.saw_target = true;
                    self.completed = true;
                    self.latest_time = time_of(record).unwrap_or(self.latest_time);
                }
            }
            Some("context.append_loop_event") => {
                let Some(event) = record.get("event").and_then(Value::as_object).filter(|event| turn_of(event.get("turnId")) == turn_id) else {
                    return;
                };
                if !self.saw_target {
                    self.origin_compatible = self.pending_origin_task_id.is_none() || self.pending_origin_task_id.as_deref() == task_id;
                }
                self.saw_target = true;
                if !self.origin_compatible {
                    return;
                }
                self.latest_time = time_of(record).unwrap_or(self.latest_time);
                match event.get("type").and_then(Value::as_str) {
                    Some("tool.call") => {
                        self.start_next_step();
                        self.completed = false;
                    }
                    Some("content.part") => {
                        let part = event.get("part").filter(|part| part.str_prop("type") == Some("text"));
                        self.text.push_str(part.and_then(|part| part.str_prop("text")).unwrap_or_default());
                    }
                    Some("step.end") => {
                        self.completed = event.get("finishReason").and_then(Value::as_str) == Some("end_turn");
                        if !self.completed {
                            self.start_next_step();
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// The turn Kimi started for a queued prompt, from the `turn.prompt` record that names the prompt id.
pub async fn read_kimi_turn_id_for_prompt_from_wire(engine_home: Option<&str>, session_id: &str, prompt_id: &str) -> Option<String> {
    if prompt_id.is_empty() {
        return None;
    }
    for wire_path in list_kimi_session_wire_paths(engine_home, session_id).await {
        let tail = read_kimi_wire_tail(&wire_path).await;
        for line in tail.rsplit('\n').map(trim).filter(|line| line.contains("turn.prompt")) {
            let record = parse_kimi_wire_record(line)
                .filter(|record| is_type(record, "turn.prompt") && record.get("promptId").and_then(Value::as_str) == Some(prompt_id) && is_main_agent(record));
            let turn_id = record.and_then(|record| text_of(record.get("turnId"))).filter(|id| is_safe_kimi_path_segment(id));
            if turn_id.is_some() {
                return turn_id;
            }
        }
    }
    None
}

/// Kimi records every turn's end in its wire, including prompt_only turns and
/// turns that end while more input is queued, neither of which runs a Stop hook.
/// The inner value is the recorded reason.
pub async fn read_kimi_turn_end_from_wire(engine_home: Option<&str>, session_id: &str, turn_id: &str) -> Option<Option<String>> {
    if !is_safe_kimi_path_segment(turn_id) {
        return None;
    }
    for wire_path in list_kimi_session_wire_paths(engine_home, session_id).await {
        let tail = read_kimi_wire_tail(&wire_path).await;
        for line in tail.rsplit('\n').map(trim).filter(|line| line.contains("turn.ended")) {
            let record = parse_kimi_wire_record(line)
                .filter(|record| is_type(record, "turn.ended") && turn_of(record.get("turnId")) == turn_id && is_main_agent(record));
            if let Some(record) = record {
                return Some(record.get("reason").and_then(Value::as_str).map(str::to_owned));
            }
        }
    }
    None
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskOwnership {
    pub owner_agent_id: Option<String>,
    pub subagent_id: Option<String>,
}

pub async fn read_kimi_background_task_ownership(engine_home: Option<&str>, session_id: Option<&str>, task_id: &str) -> Option<TaskOwnership> {
    let (engine_home, session_id) = (engine_home.filter(|home| !home.is_empty())?, session_id?);
    if !is_safe_kimi_path_segment(session_id) || !is_safe_kimi_path_segment(task_id) {
        return None;
    }
    let found = agent_directories(engine_home, session_id).await?;
    for (directory, agent) in &found.agents {
        let tasks = path::join(&[directory, agent, "tasks"]);
        let metadata_path = path::join(&[&tasks, &format!("{task_id}.json")]);
        // The task may belong to a different agent directory.
        let owned = resolve_below(&found.real_sessions_root, &metadata_path).await.is_some()
            || resolve_below(&found.real_sessions_root, &path::join(&[&tasks, task_id])).await.is_some();
        if !owned {
            continue;
        }
        // Without metadata the task directory alone still proves which Kimi agent owns it.
        let metadata = fs::read_text(&metadata_path).await.and_then(|text| tb_js::json::parse(&text)).ok();
        let subagent_id = metadata.as_ref().and_then(|metadata| metadata.str_prop("agentId")).filter(|id| is_safe_kimi_path_segment(id));
        return Some(TaskOwnership { owner_agent_id: Some(agent.clone()), subagent_id: subagent_id.map(str::to_owned) });
    }
    None
}

pub async fn read_kimi_background_task_output(engine_home: Option<&str>, session_id: Option<&str>, task_id: &str) -> Option<String> {
    let engine_home = engine_home.filter(|home| !home.is_empty())?;
    let session_id = session_id.filter(|id| is_safe_kimi_path_segment(id) && is_safe_kimi_path_segment(task_id))?;
    let found = agent_directories(engine_home, session_id).await?;
    for (directory, agent) in &found.agents {
        let candidate = path::join(&[directory, agent, "tasks", task_id, "output.log"]);
        // The task may belong to a different agent directory.
        let Some(output_path) = resolve_below(&found.real_sessions_root, &candidate).await else { continue };
        let (bytes, cut) = read_tail(&output_path, MAX_BACKGROUND_TASK_OUTPUT_BYTES).await?;
        let decoded = String::from_utf8_lossy(&bytes);
        let text = trim(decoded.strip_prefix('\u{fffd}').unwrap_or(&decoded));
        if text.is_empty() || text.contains('\0') {
            return None;
        }
        return Some(if cut {
            format!("[Earlier output omitted; showing the last {MAX_BACKGROUND_TASK_OUTPUT_BYTES} bytes.]\n{text}")
        } else {
            text.to_owned()
        });
    }
    None
}

/// What a notice shows of a command's output: the end, where a failing build or test run says why.
const BACKGROUND_TASK_NOTICE_OUTPUT_CHARS: usize = 4_000;

pub fn kimi_output_tail(output: Option<&str>) -> String {
    let text = trim(output.unwrap_or_default());
    if tb_js::string::len16(text) <= BACKGROUND_TASK_NOTICE_OUTPUT_CHARS {
        return text.to_owned();
    }
    let tail = tb_js::string::tail16(text, BACKGROUND_TASK_NOTICE_OUTPUT_CHARS);
    let line = tail.find('\n').filter(|line| tb_js::string::index16(tail, *line) < 400);
    format!("…\n{}", tb_js::string::trim_start(line.map_or(tail, |line| &tail[line + 1..])))
}
