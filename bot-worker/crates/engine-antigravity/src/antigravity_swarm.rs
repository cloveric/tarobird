//! The board of an Antigravity swarm: what `agy` records in its files, what
//! ACP tells, and both together.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::rc::Rc;

use indexmap::IndexMap;
use serde::Serialize;
use tb_engine_api::{EngineTask, TaskStatus};
use tb_engine_kit::Env;
use tb_engine_kit::file_times::FileTimes;
use tb_engine_kit::paths::HOST;
use tb_js::json::{ValueExt, number_text};
use tb_js::object_order::entries;
use tb_js::string::{head16, trim};
use tb_js::{Value, hash, json, number, obj, re, time};
pub use tb_protocol::swarm_member_status::SwarmMemberOutcome;
use tb_protocol::swarm_member_status::{is_terminal_swarm_member_state, swarm_member_status_copy};

use crate::antigravity_tasks::{is_safe_segment, strip_step_timestamps};
use crate::values::{as_record, first_present, first_text, parse_timestamp, text_of};

const MAX_MEMBERS_FILE_BYTES: u64 = 1024 * 1024;
const MAX_BOARD_READ_BYTES: u64 = 2 * 1024 * 1024;
const MAX_WORKER_TRANSCRIPT_BYTES: u64 = 64 * 1024;
const MAX_SWARM_MEMBERS: usize = 64;
const MAX_SWARM_POSTS: usize = 200;

/// Words for a swarm that ended, in `members.json` and in ACP updates.
const ENDED: [&str; 7] = ["done", "completed", "stopped", "killed", "finished", "ended", "failed"];
const RUNNING: [&str; 3] = ["running", "active", "working"];

#[derive(Clone, Debug, PartialEq)]
pub struct SwarmFileSignature {
    pub mtime_ms: f64,
    pub size: u64,
    pub hash: String,
}

#[derive(Clone, Debug)]
pub struct SwarmBoardFileCache {
    /// Time and size of `members.json` and `board.jsonl`; `None` when missing.
    members: Option<(f64, u64)>,
    board: Option<(f64, u64)>,
    pub parsed: Rc<ParsedSwarmFiles>,
}

/// `SwarmBoardMember` and `AcpSwarmMember` in one: the last three fields never
/// leave the adapter.
#[derive(Clone, Debug, PartialEq)]
pub struct AcpSwarmMember {
    pub name: String,
    pub role: Option<String>,
    pub helper: bool,
    pub state: SwarmMemberOutcome,
    pub model: Option<String>,
    pub latest_activity: Option<String>,
    pub updated_at: Option<f64>,
    pub started_at: Option<f64>,
    pub conversation_id: Option<String>,
    /// True when a tool call suggests activity without recording a member state.
    pub inferred_state: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmPost {
    pub id: String,
    pub author: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mentions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub created_at: f64,
}

/// `Omit<SwarmSnapshot, "members">` with members that can have failed.
#[derive(Clone, Debug, PartialEq)]
pub struct SwarmBoard {
    pub active: bool,
    pub title: Option<String>,
    pub status_text: Option<&'static str>,
    /// `acp`, `files` or `merged`.
    pub source: &'static str,
    pub format_unknown: bool,
    pub members: Vec<AcpSwarmMember>,
    pub posts: Vec<Rc<SwarmPost>>,
    pub updated_at: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AcpSwarmState {
    pub active: bool,
    pub stopped_by_user: bool,
    pub timed_out: bool,
    pub explicitly_ended: bool,
    pub title: Option<String>,
    pub started_at: f64,
    pub updated_at: f64,
    /// Snapshot of any pre-existing members.json file when this swarm started, to ignore stale files from earlier swarms.
    pub baseline_members_sig: Option<SwarmFileSignature>,
    /// By name in lower case.
    pub members: IndexMap<String, AcpSwarmMember>,
    pub posts: Vec<Rc<SwarmPost>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedSwarmFiles {
    pub found: bool,
    pub format_unknown: bool,
    pub active: bool,
    pub explicitly_stopped: bool,
    pub title: Option<String>,
    pub members: Vec<AcpSwarmMember>,
    pub posts: Vec<Rc<SwarmPost>>,
    pub updated_at: f64,
    pub file_mtime_ms: Option<f64>,
    pub members_file: Option<SwarmFileSignature>,
}

fn now() -> f64 {
    time::now_ms() as f64
}

pub fn empty_parsed_swarm_files(now: Option<f64>) -> ParsedSwarmFiles {
    ParsedSwarmFiles { updated_at: now.unwrap_or_else(self::now), ..ParsedSwarmFiles::default() }
}

/// Matches only exact Antigravity swarm management tool names (never broad /board/i tools like whiteboard/clipboard/dashboard).
pub fn is_swarm_tool_name(name: Option<&str>) -> bool {
    name.is_some_and(|name| {
        let name = trim(name).to_lowercase();
        name == "swarm" || re!(r"^swarm[_.:/-]").test(&name)
    })
}

pub fn is_swarm_helper_role(role: Option<&str>, name: Option<&str>) -> bool {
    let role = role.map(|role| trim(role).to_lowercase()).unwrap_or_default();
    let name = name.map(|name| trim(name).to_lowercase()).unwrap_or_default();
    let name = name.strip_prefix('@').unwrap_or(&name);
    matches!(role.as_str(), "monitor" | "narrator") || matches!(name, "monitor" | "narrator")
}

pub fn normalize_swarm_member_state(raw: Option<&Value>) -> SwarmMemberOutcome {
    let value = raw.and_then(Value::as_str).map(|value| trim(value).to_lowercase()).unwrap_or_default();
    match value.as_str() {
        "working" | "running" | "active" | "in_progress" | "busy" | "started" => SwarmMemberOutcome::Working,
        "waiting" | "idle" | "asleep" | "sleeping" | "sleep" | "blocked" | "pending" => SwarmMemberOutcome::Waiting,
        "killed" | "stopped" | "cancelled" | "canceled" | "terminated" | "dead" | "aborted" => SwarmMemberOutcome::Killed,
        "done" | "completed" | "finished" | "complete" | "succeeded" | "success" => SwarmMemberOutcome::Done,
        "failed" | "error" => SwarmMemberOutcome::Failed,
        "paused" | "quota_paused" | "quota_exhausted" | "rate_limited" => SwarmMemberOutcome::Paused,
        _ => SwarmMemberOutcome::Unknown,
    }
}

pub fn swarm_state_to_engine_status(state: SwarmMemberOutcome) -> TaskStatus {
    match state {
        SwarmMemberOutcome::Working | SwarmMemberOutcome::Waiting | SwarmMemberOutcome::Paused => TaskStatus::Running,
        SwarmMemberOutcome::Killed => TaskStatus::Stopped,
        SwarmMemberOutcome::Done => TaskStatus::Done,
        SwarmMemberOutcome::Failed => TaskStatus::Error,
        SwarmMemberOutcome::Unknown => TaskStatus::Unknown,
    }
}

pub fn is_swarm_member_active(state: SwarmMemberOutcome) -> bool {
    matches!(state, SwarmMemberOutcome::Working | SwarmMemberOutcome::Waiting | SwarmMemberOutcome::Paused)
}

/// True only when swarm work is genuinely executing (`working` primary workers, or freshly launched empty roster).
/// Permanently `paused` (quota-exhausted) or all-`waiting` idle swarms are NOT actively executing.
pub fn has_active_swarm_execution(snapshot: Option<&SwarmBoard>) -> bool {
    let Some(snapshot) = snapshot.filter(|snapshot| snapshot.active) else { return false };
    if snapshot.members.is_empty() {
        return true;
    }
    let working = |member: &&AcpSwarmMember| member.state == SwarmMemberOutcome::Working;
    let mut primary = snapshot.members.iter().filter(|member| !member.helper).peekable();
    if primary.peek().is_some() { primary.any(|member| working(&member)) } else { snapshot.members.iter().any(|member| working(&member)) }
}

pub fn swarm_task_id(session_id: &str, name: &str) -> String {
    format!("sw_{}", &hash::sha256_hex(format!("{session_id}\0{name}"))[..24])
}

pub fn resolve_antigravity_brain_dir(env: Option<&Env>, explicit_brain_dir: Option<&str>) -> String {
    if let Some(explicit) = explicit_brain_dir.map(trim).filter(|path| !path.is_empty()) {
        return HOST.resolve(&[explicit]);
    }
    let order = if cfg!(windows) { ["USERPROFILE", "HOME"] } else { ["HOME", "USERPROFILE"] };
    let home = order.iter().find_map(|name| env?.get(name)).map_or_else(tb_js::path::home, str::to_owned);
    HOST.join(&[&home, ".gemini", "antigravity-cli", "brain"])
}

fn resolve_swarm_dir(brain_dir: &str, session_id: &str) -> Option<String> {
    if session_id.is_empty() || session_id.contains(['/', '\\']) || matches!(session_id, "." | "..") {
        return None;
    }
    let root = HOST.resolve(&[brain_dir]);
    let target = HOST.resolve(&[&root, session_id, ".system_generated", "swarm"]);
    let relative = HOST.relative(&root, &target);
    (!relative.is_empty() && !relative.starts_with("..") && !HOST.is_absolute(&relative)).then_some(target)
}

struct BoundedFileRead {
    text: String,
    truncated: bool,
    mtime_ms: f64,
    size: u64,
    /// Empty unless asked for.
    hash: String,
}

fn read_bounded_text(file: &str, max_bytes: u64, from_tail: bool, include_hash: bool) -> Option<BoundedFileRead> {
    let info = FileTimes::read(file).filter(|info| info.is_file)?;
    let hashed = |bytes: &[u8]| if include_hash { hash::sha256_hex(bytes) } else { String::new() };
    let (mtime_ms, size) = (info.mtime_ms(), info.size);
    if size == 0 {
        return Some(BoundedFileRead { text: String::new(), truncated: false, mtime_ms, size, hash: hashed(b"") });
    }
    let mut handle = File::open(file).ok()?;
    let length = size.min(max_bytes);
    if from_tail {
        handle.seek(SeekFrom::Start(size - length)).ok()?;
    }
    let mut bytes = Vec::with_capacity(length as usize);
    handle.take(length).read_to_end(&mut bytes).ok()?;
    let hash = hashed(&bytes);
    let text = String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
    Some(BoundedFileRead { text, truncated: size > max_bytes, mtime_ms, size, hash })
}

fn read_members(swarm_dir: &str) -> Option<BoundedFileRead> {
    read_bounded_text(&HOST.join(&[swarm_dir, "members.json"]), MAX_MEMBERS_FILE_BYTES, false, true)
}

fn read_board(swarm_dir: &str) -> Option<BoundedFileRead> {
    read_bounded_text(&HOST.join(&[swarm_dir, "board.jsonl"]), MAX_BOARD_READ_BYTES, true, false)
}

fn has_member_fields(record: &Value) -> bool {
    const FIELDS: [&str; 12] = [
        "state",
        "status",
        "role",
        "model",
        "modelId",
        "latestActivity",
        "activity",
        "lastActivity",
        "statusText",
        "lastMessage",
        "conversationId",
        "sessionId",
    ];
    FIELDS.iter().any(|key| record.prop(key).is_some())
        || record.prop("phase").is_some_and(Value::is_string)
        || record.prop("killed").is_some_and(Value::is_boolean)
}

pub fn snapshot_swarm_members_file_sync(brain_dir: &str, session_id: &str) -> Option<SwarmFileSignature> {
    let raw = read_members(&resolve_swarm_dir(brain_dir, session_id)?)?;
    Some(SwarmFileSignature { mtime_ms: raw.mtime_ms, size: raw.size, hash: raw.hash })
}

fn normalize_member_name(raw: &str) -> String {
    head16(trim(raw).trim_start_matches('@'), 128).to_owned()
}

fn recorded_member_state(record: &Value, role: Option<&str>) -> SwarmMemberOutcome {
    if record.prop("killed") == Some(&Value::Bool(true)) {
        return SwarmMemberOutcome::Killed;
    }
    let phase = normalize_swarm_member_state(record.prop("phase"));
    if is_terminal_swarm_member_state(phase) {
        return phase;
    }
    let legacy = ["state", "status"].iter().map(|key| normalize_swarm_member_state(record.prop(key))).find(|state| *state != SwarmMemberOutcome::Unknown);
    if let Some(legacy) = legacy {
        return legacy;
    }
    // agy can leave the coordinator's roster phase RUNNING after the workers
    // exit and the coordinator replies. This phase does not track its turn.
    if role.is_some_and(|role| role.to_lowercase() == "coordinator") {
        return SwarmMemberOutcome::Unknown;
    }
    let wake_mode = normalize_swarm_member_state(record.prop("wake_mode"));
    if phase == SwarmMemberOutcome::Working && is_swarm_member_active(wake_mode) { wake_mode } else { phase }
}

fn normalize_member_entry(raw: Option<&Value>, fallback_name: Option<&str>, now: f64) -> Option<AcpSwarmMember> {
    let record = as_record(raw)?;
    let text = |keys: &[&str], max: usize| first_text(Some(record), keys, max).map(str::to_owned);
    let name = first_text(Some(record), &["name", "member", "worker", "agent", "id"], 128).or(fallback_name).map(normalize_member_name)?;
    if name.is_empty() {
        return None;
    }
    let role = text(&["role", "type"], 64);
    let updated_at = parse_timestamp(first_present(record, &["updatedAt", "updated_at", "lastSeenAt", "timestamp"])).unwrap_or(now);
    const STARTED: [&str; 3] = ["startedAt", "started_at", "createdAt"];
    let started_at = STARTED.iter().any(|key| record.prop(key).is_some()).then(|| parse_timestamp(first_present(record, &STARTED)).unwrap_or(updated_at));
    Some(AcpSwarmMember {
        helper: is_swarm_helper_role(role.as_deref(), Some(&name)),
        state: recorded_member_state(record, role.as_deref()),
        model: text(&["model", "modelId"], 160),
        latest_activity: text(&["latestActivity", "activity", "lastActivity", "statusText", "lastMessage", "summary", "task"], 2000),
        conversation_id: text(&["conversationId", "conversation_id", "sessionId", "session_id"], 128),
        name,
        role,
        started_at,
        updated_at: Some(updated_at),
        inferred_state: None,
    })
}

fn extract_mentions(text: &str, raw_mentions: Option<&Value>) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut push = |value: &str| {
        let clean = normalize_member_name(value);
        let key = clean.to_lowercase();
        if !clean.is_empty() && !seen.contains(&key) {
            seen.push(key);
            result.push(clean);
        }
    };
    raw_mentions.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).for_each(&mut push);
    for found in re!(r"(?:^|[\s(])@([A-Za-z0-9._-]{1,64})", "g").find_iter(text) {
        push(found.at(1));
    }
    result.truncate(32);
    result
}

fn normalize_post_entry(raw: Option<&Value>, index: usize, fallback_time: f64) -> Option<SwarmPost> {
    let record = as_record(raw)?;
    let text = |keys: &[&str], max: usize| first_text(Some(record), keys, max);
    let content = text(&["content", "body", "text", "message", "summary"], 16_000);
    let title = text(&["title", "subject"], 300);
    let body = content.or(title)?;
    let author = text(&["author", "from", "sender", "member", "worker", "name", "agent"], 128).unwrap_or("system");
    let author = Some(normalize_member_name(author)).filter(|author| !author.is_empty()).unwrap_or_else(|| "system".to_owned());
    let created_at = parse_timestamp(first_present(record, &["createdAt", "created_at", "timestamp", "ts", "time"])).unwrap_or(fallback_time + index as f64);
    let id = text(&["id", "postId"], 128).map(str::to_owned).unwrap_or_else(|| {
        let material = format!("{author}\0{}\0{}\0{}", number_text(created_at), title.unwrap_or(""), head16(content.unwrap_or(""), 200));
        format!("post_{}", &hash::sha256_hex(material)[..16])
    });
    let mentions = extract_mentions(body, first_present(record, &["mentions", "to"]));
    Some(SwarmPost {
        id,
        author,
        mentions: (!mentions.is_empty()).then_some(mentions),
        title: title.filter(|title| *title != body).map(str::to_owned),
        content: body.to_owned(),
        kind: text(&["kind", "type"], 64).map(str::to_owned),
        created_at,
    })
}

struct MembersFile {
    members: Vec<AcpSwarmMember>,
    title: Option<String>,
    status: Option<String>,
    format_unknown: bool,
}

fn parse_members(text: &str, fallback_time: f64) -> MembersFile {
    let mut file = MembersFile { members: Vec::new(), title: None, status: None, format_unknown: true };
    let of_list = |list: &[Value]| list.iter().filter_map(|item| normalize_member_entry(Some(item), None, fallback_time)).collect::<Vec<_>>();
    let of_map = |map: &tb_js::Map<String, Value>, wanted: &dyn Fn(&str, &Value) -> bool| {
        let known = entries(map).into_iter().filter(|(key, value)| value.is_object() && wanted(key, value));
        known.filter_map(|(key, value)| normalize_member_entry(Some(value), Some(key), fallback_time)).collect::<Vec<_>>()
    };
    let Ok(parsed) = tb_js::json::parse(text) else { return file };
    let count = match &parsed {
        Value::Array(list) => {
            file.members = of_list(list);
            list.len()
        }
        Value::Object(record) => {
            file.title = first_text(Some(&parsed), &["title", "goal", "topic"], 300).map(str::to_owned);
            file.status = first_text(Some(&parsed), &["status", "state"], 64).map(str::to_lowercase);
            let places = || ["members", "workers", "roster"].iter().filter_map(|key| record.get(*key));
            if let Some(list) = places().find_map(Value::as_array) {
                file.members = of_list(list);
                list.len()
            } else if let Some(map) = places().find_map(Value::as_object) {
                file.members = of_map(map, &|_, _| true);
                map.len()
            } else {
                const OWN: [&str; 9] = ["title", "goal", "topic", "status", "state", "updatedAt", "createdAt", "updated_at", "created_at"];
                file.members = of_map(record, &|key, value| !OWN.contains(&key) && has_member_fields(value));
                record.len()
            }
        }
        _ => return file,
    };
    file.format_unknown = count > 0 && file.members.is_empty();
    file
}

fn parse_swarm_board_contents(members_raw: Option<BoundedFileRead>, board_raw: Option<BoundedFileRead>, now: f64) -> ParsedSwarmFiles {
    if members_raw.is_none() && board_raw.is_none() {
        return empty_parsed_swarm_files(Some(now));
    }
    let fallback_time = |raw: &Option<BoundedFileRead>| raw.as_ref().map(|raw| raw.mtime_ms).filter(|time| *time != 0.0).map_or(now, number::round);
    let mut max_timestamp = 0.0_f64;
    let recorded = members_raw.as_ref().filter(|raw| !trim(&raw.text).is_empty()).map(|raw| parse_members(&raw.text, fallback_time(&members_raw)));
    let MembersFile { mut members, mut title, status, mut format_unknown } =
        recorded.unwrap_or(MembersFile { members: Vec::new(), title: None, status: None, format_unknown: false });

    let mut posts: Vec<Rc<SwarmPost>> = Vec::new();
    if let Some(raw) = board_raw.as_ref().filter(|raw| !trim(&raw.text).is_empty()) {
        let mut non_empty_lines = 0;
        for line in raw.text.split('\n').skip(usize::from(raw.truncated)).map(trim).filter(|line| !line.is_empty()) {
            non_empty_lines += 1;
            // Ignore individual malformed lines.
            let Ok(parsed) = tb_js::json::parse(line) else { continue };
            if title.is_none() {
                title = first_text(as_record(Some(&parsed)), &["swarmTitle", "goal"], 300).map(str::to_owned);
            }
            if let Some(post) = normalize_post_entry(Some(&parsed), posts.len(), fallback_time(&board_raw)) {
                max_timestamp = max_timestamp.max(post.created_at);
                posts.push(Rc::new(post));
            }
        }
        if non_empty_lines > 0 && posts.is_empty() {
            format_unknown = true;
        }
    }

    let mut latest_by_author: IndexMap<String, Rc<SwarmPost>> = IndexMap::new();
    for post in &posts {
        let author = post.author.to_lowercase();
        if latest_by_author.get(&author).is_none_or(|previous| post.created_at >= previous.created_at) {
            latest_by_author.insert(author, post.clone());
        }
    }
    for member in &mut members {
        let updated = member.updated_at.unwrap_or(0.0);
        max_timestamp = max_timestamp.max(updated);
        let Some(latest) = latest_by_author.get(&member.name.to_lowercase()) else { continue };
        if member.latest_activity.is_none() {
            let text = latest.title.as_ref().map_or_else(|| latest.content.clone(), |title| format!("{title}: {}", latest.content));
            member.latest_activity = Some(head16(&text, 2000).to_owned());
        }
        if latest.created_at > updated {
            member.updated_at = Some(latest.created_at);
        }
    }

    let has_live_member = members.iter().any(|member| is_swarm_member_active(member.state));
    let is_one_of = |words: &[&str]| status.as_deref().is_some_and(|status| words.contains(&status));
    let explicitly_stopped = is_one_of(&ENDED);
    let mtime = |raw: &Option<BoundedFileRead>| raw.as_ref().map_or(0.0, |raw| raw.mtime_ms);
    let file_mtime_ms = Some(mtime(&members_raw).max(mtime(&board_raw))).filter(|time| *time != 0.0);
    members.truncate(MAX_SWARM_MEMBERS);
    posts.drain(..posts.len().saturating_sub(MAX_SWARM_POSTS));
    ParsedSwarmFiles {
        found: true,
        format_unknown,
        active: !explicitly_stopped && (has_live_member || is_one_of(&RUNNING)),
        explicitly_stopped,
        title,
        members,
        posts,
        updated_at: if max_timestamp != 0.0 { max_timestamp } else { file_mtime_ms.map_or(now, number::round) },
        file_mtime_ms,
        members_file: members_raw.map(|raw| SwarmFileSignature { mtime_ms: raw.mtime_ms, size: raw.size, hash: raw.hash }),
    }
}

/// The workers the roster calls RUNNING, with their transcripts. agy leaves
/// that phase when a worker has finished and sleeps on the board until
/// somebody names it.
fn running_workers(brain_dir: &str, files: &ParsedSwarmFiles) -> Vec<(usize, Option<String>)> {
    let running = files.members.iter().enumerate().filter(|(_, member)| member.state == SwarmMemberOutcome::Working);
    let transcript = |id: &str| HOST.join(&[brain_dir, id, ".system_generated", "logs", "transcript.jsonl"]);
    running.map(|(index, member)| (index, member.conversation_id.as_deref().filter(|id| is_safe_segment(id)).map(transcript))).collect()
}

/// A worker sleeps after a finished answer, the receipt of `swarm_wait` or a
/// tool cut off by the end of its agy; whatever wakes it adds a step.
fn sleeps_on_board(transcript: &str) -> bool {
    let Ok(step) = json::parse(transcript.trim_end().rsplit('\n').next().unwrap_or_default()) else { return false };
    match step.str_prop("status") {
        Some("CANCELED") => return true,
        Some("DONE") => {}
        _ => return false,
    }
    match step.str_prop("type") {
        Some("PLANNER_RESPONSE") => step.arr_prop("tool_calls").is_none_or(Vec::is_empty),
        Some("GENERIC") => step.str_prop("content").is_some_and(|content| strip_step_timestamps(content).starts_with("Waiting for a message ")),
        _ => false,
    }
}

/// `live_since`: when the agy of this conversation was started, infinite
/// without one. A worker that wrote nothing since then worked for an earlier
/// process; agy takes its work up again only when somebody names it.
fn sleeping(workers: Vec<(usize, Option<String>)>, live_since: f64) -> Vec<usize> {
    let is_asleep = |file: Option<String>| match file.and_then(|file| read_bounded_text(&file, MAX_WORKER_TRANSCRIPT_BYTES, true, false)) {
        Some(transcript) => transcript.mtime_ms < live_since || sleeps_on_board(&transcript.text),
        None => live_since == f64::INFINITY,
    };
    workers.into_iter().filter_map(|(index, file)| is_asleep(file).then_some(index)).collect()
}

pub async fn read_swarm_board_files(brain_dir: &str, session_id: &str, live_since: f64) -> ParsedSwarmFiles {
    let now = now();
    let Some(swarm_dir) = resolve_swarm_dir(brain_dir, session_id) else { return empty_parsed_swarm_files(Some(now)) };
    let read = tokio::task::spawn_blocking(move || (read_members(&swarm_dir), read_board(&swarm_dir))).await;
    let (members, board) = read.unwrap_or_default();
    let mut files = parse_swarm_board_contents(members, board, now);
    let workers = running_workers(brain_dir, &files);
    if !workers.is_empty() {
        for index in tokio::task::spawn_blocking(move || sleeping(workers, live_since)).await.unwrap_or_default() {
            files.members[index].state = SwarmMemberOutcome::Waiting;
        }
    }
    files
}

/// Synchronous mtime/size-cached board file reader for synchronous lifecycle checks
/// (`hasPendingNativeWork`, `requestStop`, and resumed session initialization).
pub fn read_swarm_board_files_sync(
    brain_dir: &str,
    session_id: &str,
    live_since: f64,
    previous: Option<&SwarmBoardFileCache>,
) -> (Option<SwarmBoardFileCache>, Rc<ParsedSwarmFiles>) {
    let now = now();
    let nothing = || (None, Rc::new(empty_parsed_swarm_files(Some(now))));
    let Some(swarm_dir) = resolve_swarm_dir(brain_dir, session_id) else { return nothing() };
    let signature = |name: &str| FileTimes::read(&HOST.join(&[&swarm_dir, name])).filter(|info| info.is_file).map(|info| (info.mtime_ms(), info.size));
    let (members, board) = (signature("members.json"), signature("board.jsonl"));
    if members.is_none() && board.is_none() {
        return nothing();
    }
    let current = |files: &Rc<ParsedSwarmFiles>| {
        let asleep = sleeping(running_workers(brain_dir, files), live_since);
        let mut files = files.clone();
        for index in asleep {
            Rc::make_mut(&mut files).members[index].state = SwarmMemberOutcome::Waiting;
        }
        files
    };
    if let Some(previous) = previous.filter(|previous| (previous.members, previous.board) == (members, board)) {
        return (Some(previous.clone()), current(&previous.parsed));
    }
    let members_raw = members.and_then(|_| read_members(&swarm_dir));
    let board_raw = board.and_then(|_| read_board(&swarm_dir));
    let parsed = Rc::new(parse_swarm_board_contents(members_raw, board_raw, now));
    let cache = parsed.found.then(|| SwarmBoardFileCache { members, board, parsed: parsed.clone() });
    (cache, current(&parsed))
}

pub fn merge_swarm_snapshots(acp_swarm: Option<&AcpSwarmState>, file_swarm: &ParsedSwarmFiles) -> Option<SwarmBoard> {
    if acp_swarm.is_none() && !file_swarm.found {
        return None;
    }
    let terminated = acp_swarm.is_some_and(|swarm| swarm.stopped_by_user || swarm.timed_out);
    let mut by_name: IndexMap<String, AcpSwarmMember> = IndexMap::new();
    for member in &file_swarm.members {
        by_name.insert(member.name.to_lowercase(), member.clone());
    }
    for member in acp_swarm.into_iter().flat_map(|swarm| swarm.members.values()) {
        let key = member.name.to_lowercase();
        let merged = match by_name.get(&key) {
            None => member.clone(),
            Some(existing) => merge_members(existing, member),
        };
        by_name.insert(key, merged);
    }

    let has_live_member = by_name.values().any(|member| is_swarm_member_active(member.state));
    let ended = terminated || file_swarm.explicitly_stopped || acp_swarm.is_some_and(|swarm| swarm.explicitly_ended);
    let active = !ended && (has_live_member || file_swarm.active || (acp_swarm.is_some_and(|swarm| swarm.active) && by_name.is_empty()));
    let members: Vec<_> = by_name
        .into_values()
        .take(MAX_SWARM_MEMBERS)
        .map(|member| {
            let state = match member.state {
                _ if !active && member.inferred_state == Some(true) => SwarmMemberOutcome::Unknown,
                state if !active && is_swarm_member_active(state) => {
                    if terminated {
                        SwarmMemberOutcome::Killed
                    } else {
                        SwarmMemberOutcome::Unknown
                    }
                }
                state => state,
            };
            let latest_activity = member.latest_activity.map(|text| head16(&text, 2000).to_owned());
            AcpSwarmMember {
                helper: member.helper || is_swarm_helper_role(member.role.as_deref(), Some(&member.name)),
                state,
                latest_activity,
                started_at: None,
                conversation_id: None,
                inferred_state: None,
                ..member
            }
        })
        .collect();

    let mut posts: IndexMap<&str, &Rc<SwarmPost>> = IndexMap::new();
    for post in file_swarm.posts.iter().chain(acp_swarm.into_iter().flat_map(|swarm| &swarm.posts)) {
        posts.insert(&post.id, post);
    }
    let mut posts: Vec<_> = posts.into_values().cloned().collect();
    posts.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
    posts.drain(..posts.len().saturating_sub(MAX_SWARM_POSTS));

    let times = members.iter().filter_map(|member| member.updated_at).chain(posts.iter().map(|post| post.created_at));
    let updated_at = times.fold(file_swarm.updated_at.max(acp_swarm.map_or(0.0, |swarm| swarm.updated_at)), f64::max);
    let status_text = match acp_swarm {
        Some(swarm) if swarm.stopped_by_user => Some("Stopped by user"),
        Some(swarm) if swarm.timed_out => Some("Swarm timed out"),
        _ => (active && members.is_empty()).then_some("Swarm running"),
    };
    Some(SwarmBoard {
        active,
        title: file_swarm.title.clone().or_else(|| acp_swarm?.title.clone()),
        status_text,
        source: match (acp_swarm.is_some(), file_swarm.found) {
            (true, true) => "merged",
            (false, true) => "files",
            _ => "acp",
        },
        format_unknown: file_swarm.format_unknown,
        members,
        posts,
        updated_at: if updated_at == 0.0 { now() } else { updated_at },
    })
}

fn merge_members(existing: &AcpSwarmMember, member: &AcpSwarmMember) -> AcpSwarmMember {
    let (member_updated, existing_updated) = (member.updated_at.unwrap_or(0.0), existing.updated_at.unwrap_or(0.0));
    let acp_newer = member_updated > existing_updated;
    // A last activity timestamp or one tool's result cannot displace a
    // recorded member outcome.
    let member_ended = is_terminal_swarm_member_state(member.state);
    let prefer_acp_state = member.state != SwarmMemberOutcome::Unknown
        && (existing.state == SwarmMemberOutcome::Unknown
            || (member.inferred_state != Some(true) && if member_ended != is_terminal_swarm_member_state(existing.state) { member_ended } else { acp_newer }));
    let preferred = if prefer_acp_state { member } else { existing };
    let (newer, older) = if acp_newer { (member, existing) } else { (existing, member) };
    let either = |field: fn(&AcpSwarmMember) -> &Option<String>| field(newer).clone().or_else(|| field(older).clone());
    AcpSwarmMember {
        name: existing.name.clone(),
        role: either(|member| &member.role),
        helper: existing.helper || member.helper,
        state: preferred.state,
        inferred_state: preferred.inferred_state,
        model: either(|member| &member.model),
        latest_activity: either(|member| &member.latest_activity),
        started_at: existing.started_at.or(member.started_at),
        updated_at: Some(existing_updated.max(member_updated)),
        conversation_id: None,
    }
}

/// `swarmSnapshotSchema`. Swarm v1 has no failed member state. Its matching task row carries
/// status "error" and omits swarmState so older task views show the failure.
pub fn to_swarm_v1_snapshot(board: &SwarmBoard) -> Value {
    let member = |member: &AcpSwarmMember| {
        let state = if member.state == SwarmMemberOutcome::Failed { SwarmMemberOutcome::Unknown } else { member.state };
        obj! {
            "name": member.name.as_str(), "role" ?: member.role.as_deref(), "helper" ?: member.helper.then_some(true), "state": state.as_str(),
            "model" ?: member.model.as_deref(), "latestActivity" ?: member.latest_activity.as_deref(), "updatedAt" ?: member.updated_at,
        }
    };
    obj! {
        "active": board.active, "title" ?: board.title.as_deref(), "statusText" ?: board.status_text, "source": board.source,
        "formatUnknown" ?: board.format_unknown.then_some(true), "members": board.members.iter().map(member).collect::<Vec<Value>>(),
        "posts": json!(board.posts), "updatedAt": board.updated_at,
    }
}

pub fn swarm_members_to_engine_tasks(session_id: &str, snapshot: Option<&SwarmBoard>, fallback_started_at: Option<f64>) -> Vec<EngineTask> {
    let Some(snapshot) = snapshot else { return Vec::new() };
    let members = snapshot.members.iter().filter(|member| member.name.to_lowercase() != "system");
    members
        .map(|member| EngineTask {
            id: swarm_task_id(session_id, &member.name),
            label: member.name.clone(),
            kind: "subagent".to_owned(),
            mode: "background".to_owned(),
            status: swarm_state_to_engine_status(member.state),
            can_stop: false,
            started_at: fallback_started_at,
            updated_at: member.updated_at.unwrap_or(snapshot.updated_at),
            progress: member.latest_activity.clone(),
            parent_id: None,
            owner: Some("bound".to_owned()),
            role: member.role.clone(),
            swarm_state: (member.state != SwarmMemberOutcome::Failed).then(|| member.state.as_str().to_owned()),
            model: member.model.clone(),
            helper: member.helper.then_some(true),
            task_kind: None,
            phase: None,
            type_name: None,
            group_key: None,
            inspectable: None,
        })
        .collect()
}

/// The swarm worker a request or tool call names: `meta` is its `_meta`,
/// `tool_call` the tool call itself.
pub fn extract_worker_attribution(meta: Option<&Value>, tool_call: Option<&Value>, tracked_worker_name: Option<&str>) -> Option<String> {
    let tool_call = as_record(tool_call);
    let raw_input = as_record(tool_call.and_then(|call| call.prop("rawInput")));
    const IN_META: [&str; 9] = ["workerName", "memberName", "agentName", "subagentName", "worker", "member", "sender", "agent", "author"];
    const IN_CALL: [&str; 5] = ["workerName", "memberName", "agentName", "subagentName", "actor"];
    const IN_INPUT: [&str; 3] = ["workerName", "memberName", "agentName"];
    let places: [(Option<&Value>, &[&str]); 4] =
        [(as_record(meta), &IN_META), (as_record(tool_call.and_then(|call| call.prop("_meta"))), &IN_META), (tool_call, &IN_CALL), (raw_input, &IN_INPUT)];
    let named = places.iter().flat_map(|(record, keys)| keys.iter().filter_map(|key| (*record)?.str_prop(key)));
    let known = named.chain(tracked_worker_name).map(normalize_member_name).find(|name| !name.is_empty() && name.to_lowercase() != "system");
    if known.is_some() {
        return known;
    }
    let title = text_of(tool_call?.prop("title"), 200)?;
    let prefix = |pattern: tb_js::Regex| {
        let name = pattern.exec(title)?.at(1).to_owned();
        (name.to_lowercase() != "system").then_some(name)
    };
    prefix(re!(r"^@([A-Za-z0-9._-]{1,64})(?::|\s+[-–—]\s+)")).or_else(|| prefix(re!(r"^\[([A-Za-z0-9._-]{1,64})\]\s+")))
}

fn any_active(swarm: &AcpSwarmState) -> bool {
    swarm.members.values().any(|member| is_swarm_member_active(member.state))
}

/// Explicit swarm-specific ACP updates if emitted by agy.
fn apply_explicit_update(swarm: &mut AcpSwarmState, update: &Value, now: f64) {
    swarm.updated_at = now;
    let truthy = |key: &str| update.prop(key).is_some_and(ValueExt::truthy);
    if let Some(title) = first_text(Some(update), &["title", "goal"], 300) {
        swarm.title = Some(title.to_owned());
    }
    let status = if truthy("member") || truthy("name") { None } else { text_of(update.prop("status"), 64).map(str::to_lowercase) };
    if let Some(status) = status.as_deref() {
        if ENDED.contains(&status) {
            swarm.active = false;
            swarm.explicitly_ended = true;
        } else if RUNNING.contains(&status) {
            swarm.active = true;
            swarm.explicitly_ended = false;
        }
    }

    let mut updated_members = update.prop("members").is_some_and(Value::is_array);
    let listed: Vec<_> = update.arr_prop("members").into_iter().flatten().filter_map(|item| normalize_member_entry(Some(item), None, now)).collect();
    let whole = (truthy("name") && (truthy("state") || truthy("status"))).then_some(update);
    let single = normalize_member_entry(first_present(update, &["member"]).or(whole), None, now);
    updated_members |= single.is_some();
    for member in listed.into_iter().chain(single) {
        let key = member.name.to_lowercase();
        let saved = match swarm.members.get(&key) {
            Some(previous) if member.state == SwarmMemberOutcome::Unknown => AcpSwarmMember {
                name: member.name,
                role: member.role.or_else(|| previous.role.clone()),
                helper: member.helper || previous.helper,
                state: previous.state,
                model: member.model.or_else(|| previous.model.clone()),
                latest_activity: member.latest_activity.or_else(|| previous.latest_activity.clone()),
                updated_at: member.updated_at,
                started_at: member.started_at.or(previous.started_at),
                conversation_id: member.conversation_id.or_else(|| previous.conversation_id.clone()),
                inferred_state: previous.inferred_state,
            },
            _ => AcpSwarmMember { inferred_state: Some(false), ..member },
        };
        swarm.members.insert(key, saved);
    }
    if updated_members && status.is_none() && !swarm.members.is_empty() {
        swarm.active = any_active(swarm);
    }

    let whole = (truthy("content") && truthy("author")).then_some(update);
    let post = normalize_post_entry(first_present(update, &["post"]).or(whole), swarm.posts.len(), now);
    if let Some(post) = post.filter(|post| !swarm.posts.iter().any(|existing| existing.id == post.id)) {
        swarm.posts.push(Rc::new(post));
        swarm.posts.drain(..swarm.posts.len().saturating_sub(MAX_SWARM_POSTS));
    }
}

/// Explicit swarm management tool calls (never broad /board/i matches).
fn apply_management_tool(swarm: &mut AcpSwarmState, update: &Value, tool_name: &str, now: f64) {
    swarm.updated_at = now;
    let raw_input = as_record(update.prop("rawInput"));
    let input = |keys: &[&str], max: usize| first_text(raw_input, keys, max);
    let action = input(&["action"], 64).map(str::to_lowercase);
    match action.as_deref() {
        Some("title") => {
            if let Some(title) = input(&["title"], 300) {
                swarm.title = Some(title.to_owned());
            }
            return;
        }
        Some("status" | "models") => return,
        _ => {}
    }
    let Some(clean) = input(&["name", "worker", "member"], 128).map(normalize_member_name).filter(|name| !name.is_empty() && name.to_lowercase() != "system")
    else {
        return;
    };
    let key = clean.to_lowercase();
    let existing = swarm.members.get(&key).cloned();
    let known = existing.as_ref();
    let role = input(&["role"], 64).map(str::to_owned).or_else(|| known?.role.clone());
    let model = input(&["model"], 160).map(str::to_owned).or_else(|| known?.model.clone());
    let is_kill = action.as_deref() == Some("kill") || tool_name.contains("kill") || tool_name.contains("stop");
    let status = update.str_prop("status");
    let raw_output = as_record(update.prop("rawOutput"));
    let explicit_state = normalize_swarm_member_state(raw_output.and_then(|output| first_present(output, &["state"])).or_else(|| raw_input?.prop("state")));
    let known_state = if is_kill && status == Some("completed") { SwarmMemberOutcome::Killed } else { explicit_state };
    let state = if known_state != SwarmMemberOutcome::Unknown {
        known_state
    } else {
        known.map_or(if is_kill || status == Some("failed") { SwarmMemberOutcome::Unknown } else { SwarmMemberOutcome::Working }, |known| known.state)
    };
    let activity = input(&["brief", "task", "prompt"], 500).or_else(|| text_of(update.prop("title"), 500)).map(str::to_owned);
    let member = AcpSwarmMember {
        name: known.map_or_else(|| clean.clone(), |known| known.name.clone()),
        helper: is_swarm_helper_role(role.as_deref(), Some(&clean)),
        role,
        state,
        inferred_state: if known_state == SwarmMemberOutcome::Unknown { known.map_or(Some(true), |known| known.inferred_state) } else { Some(false) },
        model,
        latest_activity: activity.or_else(|| known?.latest_activity.clone()),
        started_at: Some(known.and_then(|known| known.started_at).unwrap_or(now)),
        updated_at: Some(now),
        conversation_id: None,
    };
    swarm.members.insert(key, member);
    if is_kill && !any_active(swarm) {
        swarm.active = false;
    }
}

/// `has_other_open_worker_tools`: the worker this update names still has
/// another tool running.
pub fn apply_swarm_acp_update(swarm: &mut AcpSwarmState, update: &Value, now: f64, has_other_open_worker_tools: bool) {
    if update.str_prop("sessionUpdate").is_some_and(|kind| kind.starts_with("swarm")) {
        apply_explicit_update(swarm, update, now);
        return;
    }
    let tool_name = text_of(update.prop("name"), 128).unwrap_or("").to_lowercase();
    if is_swarm_tool_name(Some(&tool_name)) {
        apply_management_tool(swarm, update, &tool_name, now);
        return;
    }

    // Tool call or metadata hints from ACP when a swarm already exists.
    let meta = as_record(update.prop("_meta"));
    let Some(worker_name) = extract_worker_attribution(meta, Some(update), None) else { return };
    let (raw_input, raw_output) = (as_record(update.prop("rawInput")), as_record(update.prop("rawOutput")));
    let tool_finished = matches!(update.str_prop("status"), Some("completed" | "failed"));
    let key = worker_name.to_lowercase();
    let existing = swarm.members.get(&key).cloned();
    let known = existing.as_ref();
    let hint = |name: &str, max: usize| text_of(meta.and_then(|meta| meta.prop(name)), max).or_else(|| text_of(raw_input?.prop(name), max)).map(str::to_owned);
    let model = hint("model", 160).or_else(|| known?.model.clone());
    let role = hint("role", 64).or_else(|| known?.role.clone());
    let inferred = known.is_none_or(|known| known.inferred_state == Some(true));
    let explicit_state = meta.and_then(|meta| first_present(meta, &["state"])).or_else(|| raw_output?.prop("state"));
    let (state, inferred_state) = match normalize_swarm_member_state(explicit_state) {
        SwarmMemberOutcome::Unknown if tool_finished => {
            if !has_other_open_worker_tools && inferred {
                (SwarmMemberOutcome::Done, true)
            } else {
                let state = known.map_or(SwarmMemberOutcome::Working, |known| known.state);
                (state, known.and_then(|known| known.inferred_state).unwrap_or(true))
            }
        }
        SwarmMemberOutcome::Unknown => (known.filter(|_| !inferred).map_or(SwarmMemberOutcome::Working, |known| known.state), inferred),
        state => (state, false),
    };
    let activity = text_of(update.prop("title"), 500).or_else(|| text_of(raw_input?.prop("CommandLine"), 500)).map(str::to_owned);
    let member = AcpSwarmMember {
        name: known.map_or_else(|| worker_name.clone(), |known| known.name.clone()),
        helper: is_swarm_helper_role(role.as_deref(), Some(&worker_name)),
        role,
        state,
        inferred_state: Some(inferred_state),
        model,
        latest_activity: activity.or_else(|| known?.latest_activity.clone()),
        started_at: Some(known.and_then(|known| known.started_at).unwrap_or(now)),
        updated_at: Some(now),
        conversation_id: None,
    };
    swarm.members.insert(key, member);
    swarm.updated_at = now;
}

pub fn render_swarm_board_summary(snapshot: Option<&SwarmBoard>, chinese: bool) -> String {
    let pick = |english: &'static str, chinese_text: &'static str| if chinese { chinese_text } else { english };
    let Some(snapshot) = snapshot else {
        return pick(
            "No swarm is active or recorded in this conversation yet. Start one with `/swarm <task>`.",
            "当前会话还没有进行中或已记录的 Swarm。可发送 `/swarm <任务>` 启动。",
        )
        .to_owned();
    };
    let title = snapshot.title.as_ref().map_or_else(|| "Swarm".to_owned(), |title| format!("Swarm · {title}"));
    let status = match snapshot.status_text {
        _ if snapshot.active => pick("Active", "进行中"),
        Some("Stopped by user") => pick("Stopped", "已停止"),
        Some("Swarm timed out") => pick("Timed out", "已超时"),
        _ => pick("Finished", "已结束"),
    };
    let mut lines = vec![format!("**{title}** ({status})")];
    if !snapshot.members.is_empty() {
        lines.extend([String::new(), pick("**Members**", "**成员状态**").to_owned()]);
        for member in &snapshot.members {
            let model = member.model.as_ref().map(|model| format!(" · `{model}`")).unwrap_or_default();
            let role = member.role.as_ref().map(|role| format!(" ({role})")).unwrap_or_default();
            let activity = member.latest_activity.as_ref().map(|text| format!(" — {}", head16(text, 120))).unwrap_or_default();
            let (english, chinese_text) = swarm_member_status_copy(member.state, snapshot.active);
            lines.push(format!("- `@{}`{role} [{}]{model}{activity}", member.name, pick(english, chinese_text)));
        }
    } else if snapshot.format_unknown {
        lines.extend([String::new(), pick("Board file format not recognized.", "看板文件格式暂无法解析。").to_owned()]);
    }
    if !snapshot.posts.is_empty() {
        lines.extend([String::new(), pick("**Recent board posts**", "**最近看板动态**").to_owned()]);
        for post in &snapshot.posts[snapshot.posts.len().saturating_sub(5)..] {
            let excerpt = re!(r"\s+", "g").replace_all(&post.content, " ");
            lines.push(format!("- **{}**: {}", post.author, head16(&excerpt, 180)));
        }
    }
    lines.join("\n")
}
