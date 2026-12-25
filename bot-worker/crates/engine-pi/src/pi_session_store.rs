//! Where Pi sessions of one Bot live, and the small amount of per-session state
//! the adapter keeps beside them.
//!
//! Bot sessions are native Pi session files in `<stateDir>/pi/sessions`
//! (`--session-dir`). Sessions the owner started in a terminal stay in Pi's own
//! directory and are opened in place, never copied. Only the first line (the
//! session header) and `session_info` entries are read from a session file.
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::rc::Rc;

use futures_util::future::join_all;
use tb_engine_kit::env::Env;
use tb_engine_kit::pi_executable::expand_pi_path;
use tb_js::fs::{self, Flag, is_missing};
use tb_js::json::{ValueExt, parse, stringify, stringify_pretty};
use tb_js::object_order::order_map;
use tb_js::promise::Chain;
use tb_js::string::{compare_code_units, head16, trim};
use tb_js::time::{iso, now_ms};
use tb_js::{JsError, Map, Promise, Res, Value, bail, hash, json, obj, path, re, spawn};
use tb_state::logical_session::SIDE_QUESTION_SESSION_PREFIX;

use crate::pi_rpc_protocol::PiModelRef;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiSessionOrigin {
    /// Created by this Bot.
    Bot,
    /// Pi's own session directory for the workspace.
    Native,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiSessionFile {
    pub session_id: String,
    pub path: String,
    pub cwd: String,
    pub name: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: String,
    pub parent_session: Option<String>,
    pub origin: PiSessionOrigin,
}

impl PiSessionFile {
    pub fn is_native(&self) -> bool {
        self.origin == PiSessionOrigin::Native
    }
}

/// The first line of a session file.
#[derive(Clone, Debug, PartialEq)]
pub struct PiSessionHeader {
    pub id: String,
    pub cwd: String,
    pub version: Option<f64>,
    pub timestamp: Option<String>,
    pub parent_session: Option<String>,
}

/// What is remembered about one session. Fields this build does not know stay.
///
/// - `appliedBotDefault`: fingerprint of the Bot-wide model/effort this session last had applied;
/// - `appliedBotModelDefault`, `appliedBotThinkingDefault`: independent defaults; the combined
///   fingerprint is retained for older state readers;
/// - `modelSource`: ticket, session, bot-default or native;
/// - `botDefaultModel`: model put in place by the Bot default, so clearing the default can undo exactly that;
/// - `botDefaultThinking`, `thinkingBeforeBotDefault`: thinking level put in place by the Bot
///   default, and the level the session had before it;
/// - `externalPath`: absolute path of a session that lives outside the Bot's own directory;
/// - `touchedAt`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PiSessionRecord(pub Map<String, Value>);

impl PiSessionRecord {
    pub fn text(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.as_str()
    }

    pub fn bot_default_model(&self) -> Option<PiModelRef> {
        let model = self.0.get("botDefaultModel")?;
        Some(PiModelRef::new(model.str_prop("provider")?, model.str_prop("modelId")?))
    }
}

/// Changed fields; `None` removes one.
pub type PiRecordPatch = Vec<(&'static str, Option<Value>)>;

const MAX_HEADER_BYTES: u64 = 64 * 1024;
const MAX_NAME_SCAN_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SESSION_RECORDS: usize = 1000;
/// How many files that Pi did not name are opened to look for a session by its header.
const MAX_HEADER_LOOKUP_FILES: usize = 200;
const SESSION_STAT_BATCH_SIZE: usize = 16;

/// `<timestamp>_<uuid>.jsonl`: a file Pi named itself. Its name says which session it holds.
fn is_pi_own_session_file(name: &str) -> bool {
    re!(r"^\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-\d{3}Z_[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\.jsonl$", "i").test(name)
}

fn is_legacy_import_name(name: &str) -> bool {
    name.ends_with(".jsonl") && !name.contains(['/', '\\', '\0']) && !is_pi_own_session_file(name)
}

/// Ids become file-name suffixes and CLI arguments; accept only what Pi itself generates or a UUID we chose.
pub fn is_safe_pi_session_id(value: &str) -> bool {
    re!(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$").test(value) && !value.contains("..")
}

/// Physical identity for comparisons; never substitute this for a Windows process cwd.
pub fn canonical_pi_workspace_path(cwd: &str) -> String {
    let resolved = path::resolve(&[cwd]);
    match std::fs::canonicalize(&resolved) {
        Ok(physical) => path::plain(physical).to_string_lossy().into_owned(),
        Err(_) => resolved,
    }
}

/// Node's cwd resolves links on POSIX, but retains the logical junction path on Windows.
pub fn pi_workspace_cwd(cwd: &str) -> String {
    if cfg!(windows) { path::resolve(&[cwd]) } else { canonical_pi_workspace_path(cwd) }
}

/// Pi compares Windows workspace identities without case; retain case on other platforms.
pub fn same_pi_workspace(left: &str, right: &str) -> bool {
    same_path(&canonical_pi_workspace_path(left), &canonical_pi_workspace_path(right))
}

fn same_path(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.to_lowercase() == b.to_lowercase() } else { a == b }
}

/// Mirrors Pi 1.5.2 `getDefaultSessionDirPath` (session-manager.ts:590-595).
pub fn pi_native_session_dir(cwd: &str, agent_dir: &str) -> String {
    let resolved = path::resolve(&[cwd]);
    let inner = resolved.strip_prefix(['/', '\\']).unwrap_or(&resolved).replace(['/', '\\', ':'], "-");
    path::join(&[&path::resolve(&[agent_dir]), "sessions", &format!("--{inner}--")])
}

/// Pi's `getAgentDir` (config.ts:630-636): `PI_CODING_AGENT_DIR` with `~` expanded, or `~/.pi/agent`.
/// Pi resolves a relative value from its own working directory, which is the workspace it runs in, so pass
/// that as `cwd`; the Host's own directory is never the answer.
pub fn pi_agent_dir(env: &Env, home_dir: &str, cwd: Option<&str>) -> String {
    let Some(configured) = env.get("PI_CODING_AGENT_DIR").map(trim).filter(|dir| !dir.is_empty()) else {
        return path::join(&[home_dir, ".pi", "agent"]);
    };
    let expanded = expand_pi_path(configured, home_dir);
    match cwd {
        Some(cwd) => path::resolve(&[cwd, &expanded]),
        None => path::resolve(&[&expanded]),
    }
}

const SETTINGS_MAX_BYTES: u64 = 1024 * 1024;

/// One Pi settings file as Pi loads it: missing, oversized or unparsable is `{}` (settings-manager.ts:366-394). Only this file is read.
async fn read_pi_settings_file(file: String) -> Map<String, Value> {
    let read = async {
        let info = fs::stat(&file).await.ok()?;
        if !info.is_file || info.size > SETTINGS_MAX_BYTES {
            return None;
        }
        let text = fs::read_text(&file).await.ok()?;
        match parse(text.strip_prefix('\u{feff}').unwrap_or(&text)) {
            Ok(Value::Object(settings)) => Some(settings),
            _ => None,
        }
    };
    read.await.unwrap_or_default()
}

/// Where Pi itself keeps the sessions it starts in `cwd` (main.ts:739-744, session-manager.ts:1766-1769):
/// `PI_CODING_AGENT_SESSION_DIR`, else `sessionDir` from the global settings overridden by the project's
/// `.pi/settings.json` (deep merge, project wins; the startup lookup reads the project file whether or not it
/// is trusted), else the per-workspace default. A configured directory is flat and shared by every
/// workspace; `~` is expanded and a relative path is taken from `cwd`, where Pi runs. No credential file is read.
pub async fn pi_native_session_dir_for(cwd: &str, env: &Env, home_dir: &str) -> String {
    let resolved_cwd = pi_workspace_cwd(cwd);
    if let Some(from_env) = env.get("PI_CODING_AGENT_SESSION_DIR").map(trim).filter(|dir| !dir.is_empty()) {
        return path::resolve(&[&resolved_cwd, &expand_pi_path(from_env, home_dir)]);
    }
    let agent_dir = pi_agent_dir(env, home_dir, Some(&resolved_cwd));
    let (global, project) = tokio::join!(
        read_pi_settings_file(path::join(&[&agent_dir, "settings.json"])),
        read_pi_settings_file(path::join(&[&resolved_cwd, ".pi", "settings.json"])),
    );
    // deepMergeObjects skips only undefined, which JSON cannot hold: any project value, null included, wins.
    let merged = project.get("sessionDir").or_else(|| global.get("sessionDir"));
    // getSessionDir: an empty value means the default; a non-string would not start Pi at all, so it is not followed.
    match merged.and_then(Value::as_str).filter(|dir| !dir.is_empty()) {
        Some(dir) => path::resolve(&[&resolved_cwd, &expand_pi_path(dir, home_dir)]),
        None => pi_native_session_dir(&resolved_cwd, &agent_dir),
    }
}

fn short_hash(text: &str) -> String {
    let mut hash = hash::sha256_hex(text);
    hash.truncate(32);
    hash
}

pub fn pi_bot_default_fingerprint(model: Option<&str>, effort: Option<&str>) -> String {
    short_hash(&stringify(&json!([model.unwrap_or(""), effort.unwrap_or("")])))
}

/// Reads a file away from the event loop; `None` when that fails.
async fn off_loop<T: Send + 'static>(work: impl FnOnce() -> Option<T> + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok().flatten()
}

async fn read_first_line(file: String) -> Option<Vec<u8>> {
    off_loop(move || {
        let mut line = Vec::new();
        BufReader::new(std::fs::File::open(file).ok()?.take(MAX_HEADER_BYTES)).read_until(b'\n', &mut line).ok()?;
        if line.is_empty() {
            return None;
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        Some(line)
    })
    .await
}

/// Latest `session_info` name. Scans at most the last 8 MiB so a huge transcript cannot stall a listing.
async fn read_session_name(file: String, size: u64) -> Option<String> {
    if size == 0 {
        return None;
    }
    off_loop(move || {
        let start = size.saturating_sub(MAX_NAME_SCAN_BYTES);
        let mut stream = std::fs::File::open(file).ok()?;
        stream.seek(SeekFrom::Start(start)).ok()?;
        let mut reader = BufReader::with_capacity(64 * 1024, stream);
        let (mut line, mut name) = (Vec::new(), None);
        // The first line of a tail read may be cut.
        let mut first = start > 0;
        while reader.read_until(b'\n', &mut line).is_ok_and(|count| count > 0) {
            if !std::mem::take(&mut first)
                && let text = String::from_utf8_lossy(&line)
                && text.contains("\"session_info\"")
                // A partial or foreign line is not a name.
                && let Ok(entry) = parse(&text)
                && entry.str_prop("type") == Some("session_info")
            {
                name = entry.str_prop("name").map(trim).filter(|name| !name.is_empty()).map(|name| head16(name, 200).to_owned());
            }
            line.clear();
        }
        name
    })
    .await
}

fn object(value: Option<&Value>) -> Map<String, Value> {
    let mut map = value.and_then(Value::as_object).cloned().unwrap_or_default();
    order_map(&mut map);
    map
}

/// The state file: `version` 1, `sessions`, `trust` keyed by a hash of the
/// workspace path, `legacyImports` with the file names of imported sessions,
/// and `scopedModels`, this Bot's model scope in the Host's canonical model
/// form (`encodePiModel`); decoded and passed to Pi with `--models`.
type State = Rc<RefCell<Map<String, Value>>>;

fn read_state(text: Option<&str>) -> Map<String, Value> {
    // Retain recovery of readable, malformed JSON.
    let parsed = text.and_then(|text| parse(text).ok()).unwrap_or_default();
    let scope: Vec<&Value> = parsed
        .arr_prop("scopedModels")
        .into_iter()
        .flatten()
        .filter(|item| item.as_str().is_some_and(|item| !item.is_empty() && tb_js::string::len16(item) <= 512))
        .take(200)
        .collect();
    // The additive per-field fingerprints are optional. Malformed values revert to the legacy
    // pair migration; never let arbitrary JSON suppress application of a new Bot default.
    let mut sessions = object(parsed.prop("sessions"));
    for value in sessions.values_mut() {
        if !value.is_object() {
            *value = json!({});
        }
        let Some(record) = value.as_object_mut() else { continue };
        for key in ["appliedBotModelDefault", "appliedBotThinkingDefault"] {
            if !record.get(key).and_then(Value::as_str).is_some_and(|hash| re!(r"^[a-f0-9]{32}$").test(hash)) {
                record.shift_remove(key);
            }
        }
    }
    let mut imports = object(parsed.prop("legacyImports"));
    let extra = imports.len().saturating_sub(MAX_SESSION_RECORDS);
    imports = imports.into_iter().skip(extra).filter(|(id, name)| is_safe_pi_session_id(id) && name.as_str().is_some_and(is_legacy_import_name)).collect();
    let mut state = Map::new();
    state.insert("version".to_owned(), 1.into());
    state.insert("sessions".to_owned(), sessions.into());
    state.insert("trust".to_owned(), object(parsed.prop("trust")).into());
    if !imports.is_empty() {
        state.insert("legacyImports".to_owned(), imports.into());
    }
    if !scope.is_empty() {
        state.insert("scopedModels".to_owned(), json!(scope));
    }
    state
}

/// An object inside the state, created when it is missing.
fn section<'a>(state: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let entry = state.entry(key).or_insert_with(|| json!({}));
    if !entry.is_object() {
        *entry = json!({});
    }
    match entry {
        Value::Object(map) => map,
        _ => unreachable!("replaced by an object above"),
    }
}

/// The names under `legacyImports`: a lookup hint for each session id.
fn import_hint(state: &State, session_id: &str) -> Option<String> {
    state.borrow().get("legacyImports")?.str_prop(session_id).map(str::to_owned)
}

pub struct PiSessionStoreOptions {
    pub state_dir: String,
    pub child_env: Env,
    pub home_dir: Option<String>,
}

struct Inner {
    root_dir: String,
    session_dir: String,
    state_path: String,
    child_env: Env,
    home_dir: String,
    state: RefCell<Option<State>>,
    loading: RefCell<Option<Promise<State>>>,
    write_chain: Chain,
}

#[derive(Clone)]
pub struct PiSessionStore(Rc<Inner>);

impl PiSessionStore {
    pub fn new(options: PiSessionStoreOptions) -> Self {
        let root_dir = path::join(&[&options.state_dir, "pi"]);
        Self(Rc::new(Inner {
            session_dir: path::join(&[&root_dir, "sessions"]),
            state_path: path::join(&[&root_dir, "state.json"]),
            root_dir,
            child_env: options.child_env,
            home_dir: options.home_dir.unwrap_or_else(path::home),
            state: RefCell::default(),
            loading: RefCell::default(),
            write_chain: Chain::new(),
        }))
    }

    pub fn root_dir(&self) -> &str {
        &self.0.root_dir
    }

    pub fn session_dir(&self) -> &str {
        &self.0.session_dir
    }

    pub async fn ensure_dirs(&self) -> Res {
        fs::mkdir_all(&self.0.session_dir, Some(0o700)).await
    }

    /// Pi's own session directory for a workspace, resolved as Pi resolves it (see `pi_native_session_dir_for`).
    pub async fn native_session_dir(&self, cwd: &str) -> String {
        pi_native_session_dir_for(cwd, &self.0.child_env, &self.0.home_dir).await
    }

    /// A Windows junction and its target can each have native sessions. Do not scan unrelated workspaces.
    async fn native_session_dirs(&self, cwd: &str) -> Vec<String> {
        let (logical, physical) = (path::resolve(&[cwd]), canonical_pi_workspace_path(cwd));
        let (logical, physical) = tokio::join!(self.native_session_dir(&logical), self.native_session_dir(&physical));
        if same_path(&logical, &physical) { vec![logical] } else { vec![logical, physical] }
    }

    /// Read and validate a session header. `None` when the file is not a Pi session.
    pub async fn read_header(&self, file: &str) -> Option<PiSessionHeader> {
        let line = read_first_line(file.to_owned()).await?;
        let header = parse(&String::from_utf8_lossy(&line)).ok()?;
        let text = |key: &str| header.str_prop(key).map(str::to_owned);
        let required = |key: &str| text(key).filter(|value| !value.is_empty());
        if header.str_prop("type") != Some("session") {
            return None;
        }
        Some(PiSessionHeader {
            id: required("id")?,
            cwd: required("cwd")?,
            version: header.f64_prop("version"),
            timestamp: text("timestamp"),
            parent_session: text("parentSession"),
        })
    }

    async fn describe(&self, file: &str, origin: PiSessionOrigin, with_name: bool) -> Option<PiSessionFile> {
        let info = fs::stat(file).await.ok()?;
        if !info.is_file {
            return None;
        }
        let header = self.read_header(file).await?;
        let name = if with_name { read_session_name(file.to_owned(), info.size).await } else { None };
        Some(PiSessionFile {
            session_id: header.id,
            path: file.to_owned(),
            cwd: header.cwd,
            origin,
            updated_at: iso(info.mtime_ms.round() as i64),
            name,
            created_at: header.timestamp.filter(|text| !text.is_empty()),
            parent_session: header.parent_session.filter(|text| !text.is_empty()),
        })
    }

    async fn session_files_in(&self, dir: &str) -> Vec<String> {
        let entries = fs::read_dir(dir).await.unwrap_or_default();
        entries.into_iter().filter(|entry| entry.is_file && entry.name.ends_with(".jsonl")).map(|entry| path::join(&[dir, &entry.name])).collect()
    }

    async fn check(&self, file: &str, origin: PiSessionOrigin, session_id: &str) -> Option<PiSessionFile> {
        self.describe(file, origin, true).await.filter(|found| found.session_id == session_id)
    }

    /// Locate a session by id: the Bot's directory (by file name, then the few
    /// files whose name does not carry an id), a remembered external path, then
    /// Pi's own directory for `cwd`. The header id must match exactly; a file
    /// name alone is never trusted.
    pub async fn find(&self, session_id: &str, cwd: Option<&str>) -> Res<Option<PiSessionFile>> {
        use PiSessionOrigin::{Bot, Native};
        if !is_safe_pi_session_id(session_id) {
            return Ok(None);
        }
        let cwd = cwd.filter(|cwd| !cwd.is_empty());
        let suffix = format!("_{session_id}.jsonl");
        let bot_files = self.session_files_in(&self.0.session_dir).await;
        for file in bot_files.iter().filter(|name| name.ends_with(&suffix)) {
            if let Some(found) = self.check(file, Bot, session_id).await {
                return Ok(Some(found));
            }
        }
        let loaded = self.load().await;
        let hint = loaded.as_ref().ok().and_then(|state| import_hint(state, session_id)).filter(|hint| !hint.is_empty());
        let mut hint_in_other_workspace = false;
        if let Some(hint) = &hint {
            let file = path::join(&[&self.0.session_dir, hint]);
            if bot_files.contains(&file)
                && let Some(found) = self.check(&file, Bot, session_id).await
            {
                if cwd.is_none_or(|cwd| same_pi_workspace(&found.cwd, cwd)) {
                    return Ok(Some(found));
                }
                hint_in_other_workspace = true;
            }
        }
        if let Some(kept) = self.find_by_header(session_id, &bot_files, cwd.filter(|_| hint.is_some()), hint.is_some()).await {
            if hint.is_some() && !hint_in_other_workspace {
                self.remember_legacy_imports(std::slice::from_ref(&kept)).await;
            }
            return Ok(Some(kept));
        }
        if let (Ok(state), Some(hint)) = (&loaded, &hint)
            && !hint_in_other_workspace
            && import_hint(state, session_id).as_ref() == Some(hint)
        {
            section(&mut state.borrow_mut(), "legacyImports").shift_remove(session_id);
            let _ = self.save().await;
        }
        let state = loaded?;
        let remembered = state.borrow()["sessions"].prop(session_id).and_then(|record| record.str_prop("externalPath")).map(str::to_owned);
        if let Some(remembered) = remembered.filter(|path| !path.is_empty())
            && let Some(found) = self.check(&remembered, Native, session_id).await
        {
            return Ok(Some(found));
        }
        if let Some(cwd) = cwd {
            for dir in self.native_session_dirs(cwd).await {
                for file in self.session_files_in(&dir).await.iter().filter(|name| name.ends_with(&suffix)) {
                    if let Some(found) = self.check(file, Native, session_id).await {
                        return Ok(Some(found));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Old copies kept the owner's filename. Preserve the cold lookup bound
    /// for unknown IDs. A stale, previously verified locator may need a wider
    /// search to recover a renamed file.
    async fn find_by_header(&self, session_id: &str, bot_files: &[String], cwd: Option<&str>, previously_listed: bool) -> Option<PiSessionFile> {
        let suffix = format!("_{session_id}.jsonl");
        let mut files: Vec<&String> = bot_files.iter().filter(|file| is_legacy_import_name(path::basename(file)) && !file.ends_with(&suffix)).collect();
        files.sort_by(|a, b| compare_code_units(a, b));
        if !previously_listed {
            files.truncate(MAX_HEADER_LOOKUP_FILES);
        }
        let fits = |found: &PiSessionFile| found.session_id == session_id && cwd.is_none_or(|cwd| same_pi_workspace(&found.cwd, cwd));
        let mut latest: Option<PiSessionFile> = None;
        for file in files {
            if let Some(found) = self.describe(file, PiSessionOrigin::Bot, false).await.filter(fits)
                && latest.as_ref().is_none_or(|latest| found.updated_at > latest.updated_at)
            {
                latest = Some(found);
            }
        }
        // Read once more for the name; the file may have been replaced meanwhile, so the id is checked again.
        self.describe(&latest?.path, PiSessionOrigin::Bot, true).await.filter(fits)
    }

    /// Sessions that belong to `cwd`, newest first: the Bot's own and those started in Pi's terminal UI.
    pub async fn list(&self, cwd: &str, limit: Option<usize>) -> Vec<PiSessionFile> {
        let (cwd, limit) = (pi_workspace_cwd(cwd), limit.unwrap_or(50).clamp(1, 500));
        let mut directories = vec![(self.0.session_dir.clone(), PiSessionOrigin::Bot)];
        directories.extend(self.native_session_dirs(&cwd).await.into_iter().map(|dir| (dir, PiSessionOrigin::Native)));
        let mut candidates: Vec<(String, PiSessionOrigin, f64)> = Vec::new();
        for (dir, origin) in directories {
            for batch in self.session_files_in(&dir).await.chunks(SESSION_STAT_BATCH_SIZE) {
                // One removed meanwhile is left out.
                let described = join_all(batch.iter().map(|file| async move { Some((file.clone(), origin, fs::stat(file).await.ok()?.mtime_ms)) }));
                candidates.extend(described.await.into_iter().flatten());
            }
        }
        candidates.sort_by(|a, b| b.2.total_cmp(&a.2));
        let mut sessions: Vec<PiSessionFile> = Vec::new();
        for (file, origin, _) in candidates {
            if sessions.len() >= limit {
                break;
            }
            let Some(session) = self.describe(&file, origin, true).await else { continue };
            if session.session_id.starts_with(SIDE_QUESTION_SESSION_PREFIX) {
                continue;
            }
            if sessions.iter().all(|seen| seen.session_id != session.session_id) && same_pi_workspace(&session.cwd, &cwd) {
                sessions.push(session);
            }
        }
        self.remember_legacy_imports(&sessions).await;
        sessions
    }

    async fn remember_legacy_imports(&self, sessions: &[PiSessionFile]) {
        let hints: Vec<(&str, &str)> = sessions
            .iter()
            .filter(|session| session.origin == PiSessionOrigin::Bot && is_safe_pi_session_id(&session.session_id))
            .map(|session| (session.session_id.as_str(), path::basename(&session.path)))
            .filter(|(id, name)| is_legacy_import_name(name) && !name.ends_with(&format!("_{id}.jsonl")))
            .collect();
        if hints.is_empty() {
            return;
        }
        // A lookup hint is additive, so a state write failure must not hide the
        // list or prevent reading an otherwise valid session.
        let Ok(state) = self.load().await else { return };
        let mut changed = false;
        {
            let mut state = state.borrow_mut();
            let imports = section(&mut state, "legacyImports");
            for (id, name) in hints {
                if imports.get(id).and_then(Value::as_str) == Some(name) {
                    continue;
                }
                imports.shift_remove(id);
                imports.insert(id.to_owned(), name.into());
                changed = true;
            }
            if changed {
                order_map(imports);
                let extra = imports.len().saturating_sub(MAX_SESSION_RECORDS);
                if extra > 0 {
                    *imports = std::mem::take(imports).into_iter().skip(extra).collect();
                }
            }
        }
        if changed {
            // Still usable as a hint in this process if only the write failed.
            let _ = self.save().await;
        }
    }

    /// Single flight: concurrent first uses must share one in-memory state, or the later load would drop the earlier update.
    fn load(&self) -> Promise<State> {
        if let Some(state) = &*self.0.state.borrow() {
            return Promise::resolved(state.clone());
        }
        if let Some(loading) = &*self.0.loading.borrow() {
            return loading.clone();
        }
        let store = self.clone();
        let loading = Promise::start(async move {
            // A first run has no state file. A read failure is not an empty state:
            // allowing a subsequent save would erase settings we could not read.
            let text = match fs::read_text(&store.0.state_path).await {
                Ok(text) => Some(text),
                Err(error) if is_missing(&error) => None,
                Err(error) => return Err(error),
            };
            let state = Rc::new(RefCell::new(read_state(text.as_deref())));
            *store.0.state.borrow_mut() = Some(state.clone());
            Ok(state)
        });
        *self.0.loading.borrow_mut() = Some(loading.clone());
        // A temporary I/O error must not poison this store for its entire lifetime.
        let (store, watched) = (self.clone(), loading.clone());
        spawn(async move {
            if watched.clone().await.is_err() {
                let mut loading = store.0.loading.borrow_mut();
                if loading.as_ref().is_some_and(|loading| loading.same(&watched)) {
                    *loading = None;
                }
            }
        });
        loading
    }

    fn save(&self) -> Promise<()> {
        let store = self.clone();
        self.0.write_chain.push(async move {
            let state = store.load().await?;
            let text = {
                let mut state = state.borrow_mut();
                let sessions = section(&mut state, "sessions");
                order_map(sessions);
                if sessions.len() > MAX_SESSION_RECORDS {
                    let mut ids: Vec<(f64, String)> = sessions.iter().map(|(id, record)| (record.f64_prop("touchedAt").unwrap_or(0.0), id.clone())).collect();
                    ids.sort_by(|a, b| a.0.total_cmp(&b.0));
                    for (_, id) in &ids[..ids.len() - MAX_SESSION_RECORDS] {
                        sessions.shift_remove(id);
                    }
                }
                format!("{}\n", stringify_pretty(&*state))
            };
            fs::mkdir_all(&store.0.root_dir, Some(0o700)).await?;
            let temporary = format!("{}.{}.{}.tmp", store.0.state_path, std::process::id(), now_ms());
            fs::write(&temporary, text, Some(0o600), Flag::Replace).await?;
            fs::rename(&temporary, &store.0.state_path).await
        })
    }

    pub async fn record(&self, session_id: &str) -> Res<PiSessionRecord> {
        let state = self.load().await?;
        let record = state.borrow()["sessions"].obj_prop(session_id).cloned().unwrap_or_default();
        Ok(PiSessionRecord(record))
    }

    pub async fn update_record(&self, session_id: &str, patch: PiRecordPatch) -> Res<PiSessionRecord> {
        let merged = merge(&self.load().await?, session_id, patch);
        self.save().await?;
        Ok(merged)
    }

    /// `update_record` for a fact that holds only while `still_true` does. It is
    /// asked at the moment the record changes, after any wait for the file, so a
    /// caller that lost its footing during that wait records nothing. Returns
    /// whether the record was changed.
    pub async fn update_record_if(&self, session_id: &str, patch: PiRecordPatch, still_true: impl Fn() -> bool) -> Res<bool> {
        let state = self.load().await?;
        if !still_true() {
            return Ok(false);
        }
        merge(&state, session_id, patch);
        self.save().await?;
        Ok(true)
    }

    /// A fork or clone starts from its parent's applied defaults, so the next turn does not re-apply them.
    pub async fn inherit_record(&self, from_session_id: &str, to_session_id: &str) -> Res {
        let mut inherited = self.record(from_session_id).await?.0;
        inherited.shift_remove("externalPath");
        let state = self.load().await?;
        merge_fields(&state, to_session_id, inherited.into_iter().map(|(key, value)| (key, Some(value))));
        self.save().await
    }

    /// The owner's answer, given in TaroBird, about loading this workspace's project-local Pi files: yes or no.
    pub async fn trust_decision(&self, cwd: &str) -> Res<Option<String>> {
        let state = self.load().await?;
        let decision = state.borrow()["trust"].prop(&trust_key(cwd)).and_then(|entry| entry.str_prop("decision")).map(str::to_owned);
        Ok(decision)
    }

    pub async fn set_trust_decision(&self, cwd: &str, decision: &str) -> Res {
        let state = self.load().await?;
        section(&mut state.borrow_mut(), "trust").insert(trust_key(cwd), obj! { "decision": decision, "decidedAt": now_ms() });
        self.save().await
    }

    pub async fn scoped_models(&self) -> Res<Vec<String>> {
        let state = self.load().await?;
        let state = state.borrow();
        let models = state.get("scopedModels").and_then(Value::as_array);
        Ok(models.into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect())
    }

    pub async fn set_scoped_models(&self, references: &[String]) -> Res {
        let state = self.load().await?;
        let mut unique: Vec<&String> = Vec::new();
        for reference in references {
            if !unique.contains(&reference) {
                unique.push(reference);
            }
        }
        unique.truncate(200);
        if unique.is_empty() {
            state.borrow_mut().shift_remove("scopedModels");
        } else {
            state.borrow_mut().insert("scopedModels".to_owned(), json!(unique));
        }
        self.save().await
    }

    /// Where an imported session file goes: the Bot's session directory, named
    /// `<source name>_<session id>.jsonl` as Pi names its own files. `find` looks
    /// for that ending, so the copy is still found by id once the process that
    /// imported it has gone; under the owner's own name (`backup.jsonl`) it was
    /// listed but could not be bound again, and could be imported a second time
    /// beside itself. `-N` goes before the id while the name is taken.
    pub async fn import_destination(&self, source: &str, session_id: &str) -> Res<String> {
        if !is_safe_pi_session_id(session_id) {
            bail!("Invalid Pi session id");
        }
        let ending = format!("_{session_id}.jsonl");
        let base = path::basename(source);
        let mut stem = &base[..base.len() - path::extname(base).len()];
        if let Some(without_id) = stem.strip_suffix(session_id).and_then(|stem| stem.strip_suffix('_')) {
            stem = without_id;
        }
        // One path component holds 255 bytes; leave room for the ending and a counter.
        let budget = 255 - ending.len() - 4;
        let mut end = stem.len().min(budget);
        while !stem.is_char_boundary(end) {
            end -= 1;
        }
        stem = if end == 0 { "imported" } else { &stem[..end] };
        for attempt in 0..1000 {
            let counter = if attempt > 0 { format!("-{attempt}") } else { String::new() };
            let destination = path::join(&[&self.0.session_dir, &format!("{stem}{counter}{ending}")]);
            if fs::stat(&destination).await.is_err() {
                return Ok(destination);
            }
        }
        Err(JsError::new("No free file name for the imported session"))
    }
}

fn trust_key(cwd: &str) -> String {
    short_hash(&path::resolve(&[cwd]))
}

fn merge(state: &State, session_id: &str, patch: PiRecordPatch) -> PiSessionRecord {
    merge_fields(state, session_id, patch.into_iter().map(|(key, value)| (key.to_owned(), value)))
}

fn merge_fields(state: &State, session_id: &str, patch: impl Iterator<Item = (String, Option<Value>)>) -> PiSessionRecord {
    let mut state = state.borrow_mut();
    let sessions = section(&mut state, "sessions");
    let mut merged = sessions.get(session_id).and_then(Value::as_object).cloned().unwrap_or_default();
    for (key, value) in patch {
        match value {
            Some(value) => {
                merged.insert(key, value);
            }
            None => {
                merged.shift_remove(&key);
            }
        }
    }
    merged.insert("touchedAt".to_owned(), now_ms().into());
    sessions.insert(session_id.to_owned(), merged.clone().into());
    PiSessionRecord(merged)
}

/// Project-local files Pi 1.5.2 loads only from a trusted project (trust-manager.ts:30-39, 193-215).
pub const PI_TRUST_GATED_PATHS: [&str; 9] = [
    ".pi/settings.json",
    ".pi/mcp.json",
    ".pi/extensions",
    ".pi/skills",
    ".pi/prompts",
    ".pi/themes",
    ".pi/SYSTEM.md",
    ".pi/APPEND_SYSTEM.md",
    ".agents/skills",
];

pub async fn has_pi_trust_gated_files(cwd: &str) -> bool {
    for relative in PI_TRUST_GATED_PATHS {
        if fs::stat(path::join(&[cwd, relative])).await.is_ok() {
            return true;
        }
    }
    false
}
