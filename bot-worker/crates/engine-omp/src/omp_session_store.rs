//! `src/codex/omp-session-store.ts`: which OMP session file belongs to which
//! conversation (`<stateDir>/omp/state.json`), and the sessions on disk.
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::rc::Rc;

use indexmap::IndexMap;
use tb_config::settings_write::{assert_settings_write_active, write_settings_json_atomically};
use tb_engine_api::SettingsCancellation;
use tb_engine_kit::omp_executable::omp_native_sessions_dir;
use tb_engine_kit::paths::HOST;
use tb_engine_kit::{Env, Platform};
use tb_js::json::ValueExt;
use tb_js::promise::Chain;
use tb_js::string::{head16, trim};
use tb_js::{Map, Promise, Res, Value, fs, json, re, time};

use tb_engine_pi::pi_session_store::same_pi_workspace;
use tb_state::logical_session::SIDE_QUESTION_SESSION_PREFIX;

const MAX_HEADER_BYTES: u64 = 64 * 1024;
const MAX_NAME_SCAN_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SESSION_RECORDS: usize = 1000;

/// `{ sessionFile?, cwd?, title?, external?, serviceTier?, touchedAt? }`. The
/// keys keep the order they were written in, so the file stays the same.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OmpSessionRecord(pub Map<String, Value>);

impl OmpSessionRecord {
    fn text(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(Value::as_str)
    }
    pub fn session_file(&self) -> Option<&str> {
        self.text("sessionFile")
    }
    pub fn cwd(&self) -> Option<&str> {
        self.text("cwd")
    }
    pub fn title(&self) -> Option<&str> {
        self.text("title")
    }
    /// `default`, `priority`, `ultrafast` or `flex`.
    pub fn service_tier(&self) -> Option<&str> {
        self.text("serviceTier")
    }
    fn touched_at(&self) -> f64 {
        self.0.get("touchedAt").and_then(Value::as_f64).unwrap_or(0.0)
    }
}

/// Fields to change; `None` removes the field.
pub type OmpRecordPatch = Vec<(&'static str, Option<Value>)>;

type Sessions = IndexMap<String, OmpSessionRecord>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OmpSessionOrigin {
    Bot,
    Native,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OmpDiscoveredSession {
    pub session_id: String,
    pub path: String,
    pub cwd: String,
    pub title: Option<String>,
    pub updated_at: String,
    pub mtime_ms: f64,
    pub origin: OmpSessionOrigin,
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Option<T> + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok().flatten()
}

async fn read_first_lines(file: &str, count: usize) -> Option<Vec<String>> {
    let file = file.to_owned();
    blocking(move || {
        let mut head = Vec::new();
        std::fs::File::open(file).ok()?.take(MAX_HEADER_BYTES).read_to_end(&mut head).ok()?;
        Some(head.split(|byte| *byte == b'\n').take(count).map(|line| String::from_utf8_lossy(line).into_owned()).collect())
    })
    .await
}

fn session_name(entry: &Value) -> Option<String> {
    let name = trim(entry.str_prop("name")?);
    (!name.is_empty()).then(|| head16(name, 200).to_owned())
}

/// The name in the last `session_info` record, from the end of the file only.
async fn read_session_name(file: &str, size: u64) -> Option<String> {
    if size == 0 {
        return None;
    }
    let file = file.to_owned();
    blocking(move || {
        let start = size.saturating_sub(MAX_NAME_SCAN_BYTES);
        let mut source = std::fs::File::open(file).ok()?;
        source.seek(SeekFrom::Start(start)).ok()?;
        let mut bytes = Vec::new();
        source.read_to_end(&mut bytes).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        let mut name = None;
        // The first line is cut unless the file was read from its beginning.
        for line in text.split('\n').skip(usize::from(start > 0)).filter(|line| line.contains("\"session_info\"")) {
            if let Ok(entry) = json::parse(line)
                && entry.str_prop("type") == Some("session_info")
            {
                name = session_name(&entry);
            }
        }
        name
    })
    .await
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OmpSessionHeader {
    pub id: String,
    pub cwd: Option<String>,
    pub timestamp: Option<String>,
    pub parent_session: Option<String>,
    /// The name in the `title` record that omp 19 keeps before the header.
    pub title: Option<String>,
}

pub async fn read_omp_session_header(file: &str) -> Option<OmpSessionHeader> {
    let lines = read_first_lines(file, 2).await?;
    let mut header = json::parse(lines.first()?).ok()?;
    let mut title = None;
    if header.str_prop("type") == Some("title") {
        title = header.str_prop("title").map(trim).filter(|title| !title.is_empty()).map(|title| head16(title, 200).to_owned());
        header = json::parse(lines.get(1)?).ok()?;
    }
    if header.str_prop("type") != Some("session") {
        return None;
    }
    let text = |key: &str| header.str_prop(key).map(str::to_owned);
    Some(OmpSessionHeader {
        id: text("id").filter(|id| !id.is_empty())?,
        cwd: header.str_prop("cwd").map(trim).filter(|cwd| !cwd.is_empty()).map(str::to_owned),
        timestamp: text("timestamp"),
        parent_session: text("parentSession"),
        title,
    })
}

pub fn sanitize_omp_dir_segment(id: &str) -> String {
    // A character outside the basic plane is two units, each replaced.
    let safe = re!("[^A-Za-z0-9_.-]", "g").replace_all_with(id, |found| "_".repeat(tb_js::string::len16(found.at(0))));
    let safe = head16(&safe, 96);
    if safe.is_empty() { "default" } else { safe }.to_owned()
}

struct Options {
    child_env: Env,
    home_dir: Option<String>,
}

struct Inner {
    root_dir: String,
    sessions_dir: String,
    state_path: String,
    options: Options,
    state: RefCell<Option<Rc<Sessions>>>,
    loading: RefCell<Option<Promise<Rc<Sessions>>>>,
    write_chain: Chain,
}

struct Candidate {
    file: String,
    parent_name: String,
    origin: OmpSessionOrigin,
    mtime_ms: f64,
    size: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ListSessionsInput {
    pub default_workspace: String,
    pub cwd: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Clone)]
pub struct OmpSessionStore(Rc<Inner>);

fn descending(a: f64, b: f64) -> Ordering {
    b.total_cmp(&a)
}

fn normalized(record: &Map<String, Value>) -> OmpSessionRecord {
    let mut kept = Map::new();
    for key in ["sessionFile", "cwd", "title"] {
        if let Some(value) = record.get(key).filter(|value| value.as_str().is_some_and(|text| !trim(text).is_empty())) {
            kept.insert(key.to_owned(), value.clone());
        }
    }
    if record.get("external") == Some(&Value::Bool(true)) {
        kept.insert("external".to_owned(), Value::Bool(true));
    }
    let tier = record.get("serviceTier").filter(|tier| matches!(tier.as_str(), Some("default" | "priority" | "ultrafast" | "flex")));
    if let Some(tier) = tier {
        kept.insert("serviceTier".to_owned(), tier.clone());
    }
    if let Some(touched) = record.get("touchedAt").filter(|touched| touched.is_number()) {
        kept.insert("touchedAt".to_owned(), touched.clone());
    }
    OmpSessionRecord(kept)
}

impl OmpSessionStore {
    pub fn new(state_dir: &str, child_env: Env, home_dir: Option<String>) -> Self {
        let root_dir = HOST.join(&[state_dir, "omp"]);
        Self(Rc::new(Inner {
            sessions_dir: HOST.join(&[&root_dir, "sessions"]),
            state_path: HOST.join(&[&root_dir, "state.json"]),
            root_dir,
            options: Options { child_env, home_dir },
            state: RefCell::default(),
            loading: RefCell::default(),
            write_chain: Chain::new(),
        }))
    }

    pub fn root_dir(&self) -> &str {
        &self.0.root_dir
    }

    pub fn sessions_dir(&self) -> &str {
        &self.0.sessions_dir
    }

    pub fn session_dir_for(&self, session_key: &str) -> String {
        HOST.join(&[&self.0.sessions_dir, &sanitize_omp_dir_segment(session_key)])
    }

    fn load(&self) -> Promise<Rc<Sessions>> {
        if let Some(state) = self.0.state.borrow().clone() {
            return Promise::resolved(state);
        }
        if let Some(loading) = self.0.loading.borrow().clone() {
            return loading;
        }
        let inner = self.0.clone();
        let loading = Promise::start(async move {
            let text = fs::optional(fs::read_text(&inner.state_path).await);
            if text.is_err() {
                inner.loading.borrow_mut().take();
            }
            // A file that cannot be read as JSON starts over.
            let parsed = text?.and_then(|text| json::parse(&text).ok());
            let mut sessions = Sessions::new();
            for (id, raw) in parsed.as_ref().and_then(|state| state.obj_prop("sessions")).into_iter().flatten() {
                if let Value::Object(record) = raw {
                    sessions.insert(id.clone(), normalized(record));
                }
            }
            let sessions = Rc::new(sessions);
            *inner.state.borrow_mut() = Some(sessions.clone());
            Ok(sessions)
        });
        if !loading.is_settled() {
            *self.0.loading.borrow_mut() = Some(loading.clone());
        }
        loading
    }

    fn update_records(&self, keys: Vec<String>, patch: OmpRecordPatch, cancel: Option<SettingsCancellation>) -> Promise<IndexMap<String, OmpSessionRecord>> {
        let store = self.clone();
        self.0.write_chain.push(async move {
            assert_settings_write_active(cancel.as_ref())?;
            let mut sessions = (*store.load().await?).clone();
            let mut updated = IndexMap::new();
            for key in keys {
                let record = sessions.entry(key.clone()).or_default();
                for (field, value) in &patch {
                    match value {
                        Some(value) => drop(record.0.insert((*field).to_owned(), value.clone())),
                        None => drop(record.0.shift_remove(*field)),
                    }
                }
                record.0.insert("touchedAt".to_owned(), Value::from(time::now_ms()));
                updated.insert(key, record.clone());
            }
            if sessions.len() > MAX_SESSION_RECORDS {
                let mut ids: Vec<(String, f64)> = sessions.iter().map(|(id, record)| (id.clone(), record.touched_at())).collect();
                ids.sort_by(|(_, left), (_, right)| descending(*right, *left));
                for (id, _) in &ids[..ids.len() - MAX_SESSION_RECORDS] {
                    sessions.shift_remove(id);
                }
            }
            fs::mkdir_all(&store.0.root_dir, Some(0o700)).await?;
            let written: Map<String, Value> = sessions.iter().map(|(id, record)| (id.clone(), Value::Object(record.0.clone()))).collect();
            let state = Map::from_iter([("version".to_owned(), 1.into()), ("sessions".to_owned(), written.into())]);
            write_settings_json_atomically(&store.0.state_path, &state, cancel.as_ref(), None).await?;
            *store.0.state.borrow_mut() = Some(Rc::new(sessions));
            Ok(updated)
        })
    }

    pub async fn get_record(&self, session_key: &str) -> Res<Option<OmpSessionRecord>> {
        Ok(self.load().await?.get(session_key).cloned())
    }

    pub async fn set_record(&self, session_key: &str, patch: OmpRecordPatch) -> Res<OmpSessionRecord> {
        let mut updated = self.update_records(vec![session_key.to_owned()], patch, None).await?;
        Ok(updated.swap_remove(session_key).unwrap_or_default())
    }

    /// `None` lets the sessions follow the Bot again.
    pub async fn set_service_tier(&self, keys: &[String], service_tier: Option<&str>, cancel: Option<SettingsCancellation>) -> Res {
        if !keys.is_empty() {
            self.update_records(keys.to_vec(), vec![("serviceTier", service_tier.map(Value::from))], cancel).await?;
        }
        Ok(())
    }

    pub async fn resolve_persisted_session_file(&self, session_key: &str) -> Res<Option<String>> {
        let record = self.get_record(session_key).await?.unwrap_or_default();
        if let Some(file) = record.session_file()
            && fs::stat(file).await.is_ok_and(|info| info.is_file)
        {
            return Ok(Some(file.to_owned()));
        }
        let dir = self.session_dir_for(session_key);
        let mut latest: Option<(String, f64)> = None;
        for name in fs::names(&dir).await.unwrap_or_default() {
            if !name.ends_with(".jsonl") {
                continue;
            }
            let full = HOST.join(&[&dir, &name]);
            let Some(info) = fs::stat(&full).await.ok().filter(|info| info.is_file) else { continue };
            if latest.as_ref().is_none_or(|(_, newest)| info.mtime_ms > *newest) {
                latest = Some((full, info.mtime_ms));
            }
        }
        Ok(latest.map(|(file, _)| file))
    }

    /// Relocate a newly forked session file out of the source conversation's directory
    /// into the fork's own directory so `open_session(sourceDir)` can never hijack
    /// the source conversation onto a newer fork file after a restart.
    pub async fn relocate_forked_file(&self, forked_file: &str, source_dir: &str, new_session_id: &str) -> Res<String> {
        let resolved_fork = HOST.resolve(&[forked_file]);
        let inside_source = HOST.dirname(&resolved_fork) == HOST.resolve(&[source_dir]);
        if !inside_source || !fs::stat(&resolved_fork).await.is_ok_and(|info| info.is_file) {
            return Ok(resolved_fork);
        }
        let target_dir = self.session_dir_for(new_session_id);
        fs::mkdir_all(&target_dir, Some(0o700)).await?;
        let target_file = HOST.join(&[&target_dir, HOST.basename(&resolved_fork)]);
        if HOST.resolve(&[&target_file]) == resolved_fork {
            return Ok(resolved_fork);
        }
        if fs::rename(&resolved_fork, &target_file).await.is_ok() {
            return Ok(target_file);
        }
        if fs::copy(&resolved_fork, &target_file, false).await.is_err() {
            return Ok(resolved_fork);
        }
        let _ = fs::unlink(&resolved_fork).await;
        Ok(target_file)
    }

    /// `(file, name of its directory)`
    async fn collect_jsonl_files(root: &str) -> Vec<(String, String)> {
        let mut found = Vec::new();
        for entry in fs::read_dir(root).await.unwrap_or_default() {
            let full = HOST.join(&[root, &entry.name]);
            if entry.is_file && entry.name.ends_with(".jsonl") {
                found.push((full, HOST.basename(root).to_owned()));
            } else if entry.is_dir {
                for child in fs::read_dir(&full).await.unwrap_or_default() {
                    if child.is_file && child.name.ends_with(".jsonl") {
                        found.push((HOST.join(&[&full, &child.name]), entry.name.clone()));
                    }
                }
            }
        }
        found
    }

    pub async fn list_sessions(&self, input: ListSessionsInput) -> Res<Vec<OmpDiscoveredSession>> {
        let limit = input.limit.unwrap_or(20).clamp(1, 500);
        let env = &self.0.options.child_env;
        let home = self.0.options.home_dir.clone().unwrap_or_else(|| {
            let names = if Platform::current() == Platform::Win32 { ["USERPROFILE", "HOME"] } else { ["HOME", "USERPROFILE"] };
            names.into_iter().find_map(|name| env.get(name)).map_or_else(tb_js::path::home, str::to_owned)
        });
        let native_dir = omp_native_sessions_dir(env, &home, Some(input.cwd.as_deref().unwrap_or(&input.default_workspace)));

        let mut candidates = Vec::new();
        let mut seen_files = HashSet::new();
        for (root, origin) in [(&self.0.sessions_dir, OmpSessionOrigin::Bot), (&native_dir, OmpSessionOrigin::Native)] {
            for (file, parent_name) in Self::collect_jsonl_files(root).await {
                let file = HOST.resolve(&[&file]);
                if !seen_files.insert(file.clone()) || origin == OmpSessionOrigin::Bot && parent_name.starts_with(SIDE_QUESTION_SESSION_PREFIX) {
                    continue;
                }
                let Some(info) = fs::stat(&file).await.ok().filter(|info| info.is_file) else { continue };
                candidates.push(Candidate { file, parent_name, origin, mtime_ms: info.mtime_ms, size: info.size });
            }
        }
        candidates.sort_by(|a, b| descending(a.mtime_ms, b.mtime_ms));

        let mut results = Vec::new();
        let mut seen_ids = HashSet::new();
        for candidate in candidates {
            if results.len() >= limit {
                break;
            }
            let header = read_omp_session_header(&candidate.file).await;
            let (id, own_cwd, header_title) = header.map_or((None, None, None), |header| (Some(header.id), header.cwd, header.title));
            let session_id = id.unwrap_or_else(|| {
                let name = HOST.basename(&candidate.file);
                name.strip_suffix(".jsonl").filter(|name| !name.is_empty()).unwrap_or(name).to_owned()
            });
            if seen_ids.contains(&session_id) {
                continue;
            }
            if let (Some(wanted), Some(own)) = (input.cwd.as_deref().filter(|cwd| !cwd.is_empty()), &own_cwd)
                && !same_pi_workspace(own, wanted)
            {
                continue;
            }
            let name = read_session_name(&candidate.file, candidate.size).await.or(header_title);
            seen_ids.insert(session_id.clone());
            results.push(OmpDiscoveredSession {
                session_id,
                cwd: own_cwd.unwrap_or_else(|| input.default_workspace.clone()),
                title: name.or_else(|| (candidate.origin == OmpSessionOrigin::Bot).then_some(candidate.parent_name)),
                updated_at: time::iso(candidate.mtime_ms as i64),
                mtime_ms: candidate.mtime_ms,
                origin: candidate.origin,
                path: candidate.file,
            });
        }
        Ok(results)
    }
}
