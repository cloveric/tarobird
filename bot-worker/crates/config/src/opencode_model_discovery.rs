//! `src/runtime/opencode-model-discovery.ts`
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use tb_engine_kit::env::{Env, Platform};
pub use tb_engine_kit::opencode_models::{OPENCODE_EFFORT_LEVELS, is_valid_opencode_model_id, parse_opencode_model_id};
use tb_engine_kit::{ChildProcess, KillOptions, SpawnOptions, Stdio, Utf8Decoder, kill_process_tree, spawn_engine};
use tb_js::hash::sha256_hex;
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::string::trim;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{Deferred, Promise, Res, Value, fs, json, path};
use tb_protocol::config_file_schema::EFFORT_LEVELS;

use crate::cli_model_discovery::model_discovery_enabled;
use crate::config_text::non_empty;
use crate::files::now_ms;
use crate::model_choice::{CatalogStatus, ModelChoice};
use crate::model_discovery_cache::ModelDiscoveryCache;
use tb_engine_kit::opencode_executable::resolve_opencode_executable;

#[derive(Clone, Debug, PartialEq)]
pub struct OpenCodeModelCatalog {
    pub status: CatalogStatus,
    pub models: Vec<ModelChoice>,
    pub default_model: Option<String>,
    /// Internal only: distinguish a skipped model from one that really has no variants.
    pub unprobed: HashSet<String>,
}

// Keep the original prefetch coverage on slower CLIs. Fast catalogs can
// continue past it without spending the entire request budget on a long tail.
const PREFETCH_MODELS: usize = 64;
const PREFETCH_MS: i64 = 1_500;
const ACP_DISCOVERY_TIMEOUT_MS: u64 = 10_000;
const MODELS_CLI_TIMEOUT_MS: u64 = 8_000;

/// Map TaroBird effort levels to OpenCode ACP `effort` config option values.
pub fn to_opencode_effort(effort: Option<&str>) -> String {
    match trim(effort.unwrap_or_default()).to_lowercase() {
        effort if effort.is_empty() => "default".to_owned(),
        effort if effort == "off" => "none".to_owned(),
        effort => effort,
    }
}

/// Map OpenCode ACP `effort` config option values to TaroBird effort levels.
pub fn from_opencode_effort(value: Option<&str>) -> Option<&'static str> {
    match &*trim(value.unwrap_or_default()).to_lowercase() {
        "" | "default" => Some(""),
        "none" => Some("off"),
        level => EFFORT_LEVELS.into_iter().find(|known| *known == level && OPENCODE_EFFORT_LEVELS.contains(known)),
    }
}

fn find_option<'a>(options: &'a [Value], id: &str, category: &str) -> Option<&'a Value> {
    options.iter().find(|option| option.str_prop("id") == Some(id) || option.str_prop("category") == Some(category))
}

pub fn parse_opencode_effort_options(config_options: &[Value]) -> Vec<&'static str> {
    let options = find_option(config_options, "effort", "thought_level").and_then(|option| option.arr_prop("options"));
    let offered: Vec<_> = options.into_iter().flatten().filter_map(|option| from_opencode_effort(option.str_prop("value"))).collect();
    // Keep canonical TaroBird ordering: "" first, then EFFORT_LEVELS order.
    std::iter::once("").chain(EFFORT_LEVELS.into_iter().filter(|level| offered.contains(level))).collect()
}

fn unavailable() -> OpenCodeModelCatalog {
    OpenCodeModelCatalog { status: CatalogStatus::Unavailable, models: Vec::new(), default_model: None, unprobed: HashSet::new() }
}

type Catalog = Rc<OpenCodeModelCatalog>;
thread_local!(static CACHE: ModelDiscoveryCache<Catalog> = ModelDiscoveryCache::default());

/// `selected_models` are looked at first, so that their efforts are known even
/// when the catalog is too long to ask about every model.
pub async fn discover_opencode_models(env: &Env, cwd: Option<&str>, reread: bool, selected_models: &[String]) -> Res<Catalog> {
    if !model_discovery_enabled(env) {
        return Ok(Rc::new(unavailable()));
    }
    let platform = Platform::current();
    let executable = resolve_opencode_executable(env, platform);
    let mut selected: Vec<String> = Vec::new();
    for id in selected_models.iter().filter(|id| is_valid_opencode_model_id(id)) {
        if !selected.contains(id) {
            selected.push(id.clone());
        }
    }
    let places =
        ["OPENCODE_CONFIG", "OPENCODE_CONFIG_DIR", "OPENCODE_CONFIG_CONTENT", "HOME", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "LOCALAPPDATA"];
    let places = places.map(|name| env.lookup(name, platform).unwrap_or_default());
    let key = sha256_hex(stringify(&json!([executable, places, cwd.unwrap_or_default()])));
    let launch = Launch { executable, env: env.clone(), cwd: non_empty(cwd).map(str::to_owned) };
    let cache = CACHE.with(Clone::clone);
    let mut started = false;
    let reading = cache.get(&key, reread, || {
        started = true;
        read_catalog(launch.clone(), selected.clone())
    });
    let catalog = reading.await?;
    // Another picker can already own the in-flight/cache entry. Request just the
    // uncovered selection, without replacing the shared catalog with a partial read.
    // An initiating read has already tried these IDs first. Never restart a timed-out probe.
    if started {
        return Ok(catalog);
    }
    let missing: Vec<String> = selected.into_iter().filter(|id| catalog.unprobed.contains(id)).collect();
    if missing.is_empty() {
        return Ok(catalog);
    }
    let extra_key = stringify(&json!([key, missing]));
    let wanted = missing.clone();
    let extra = cache
        .get(&extra_key, reread, || async move { Ok(Rc::new(read_catalog_via_acp(launch, wanted, true).await.unwrap_or_else(|_| unavailable()))) })
        .await?;
    let mut combined = (*catalog).clone();
    for model in &mut combined.models {
        if missing.contains(&model.id)
            && let Some(found) = extra.models.iter().find(|found| found.id == model.id)
        {
            *model = found.clone();
            if !extra.unprobed.contains(&model.id) {
                combined.unprobed.remove(&model.id);
            }
        }
    }
    Ok(Rc::new(combined))
}

/// The program and the place it looks at.
#[derive(Clone)]
struct Launch {
    executable: String,
    env: Env,
    cwd: Option<String>,
}

async fn read_catalog(launch: Launch, selected: Vec<String>) -> Res<Catalog> {
    if let Ok(catalog) = read_catalog_via_acp(launch.clone(), selected, false).await
        && catalog.status != CatalogStatus::Unavailable
    {
        return Ok(Rc::new(catalog));
    }
    Ok(Rc::new(read_catalog_via_models_cli(launch).await))
}

async fn read_catalog_via_acp(launch: Launch, selected: Vec<String>, targeted: bool) -> Res<OpenCodeModelCatalog> {
    let (work_dir, temporary) = match &launch.cwd {
        Some(cwd) => (cwd.clone(), None),
        None => {
            let directory = fs::mkdtemp(path::join(&[&path::tmp(), "tarobird-opencode-catalog-"])).await?;
            (directory.clone(), Some(directory))
        }
    };
    let catalog = Probe::run(&launch, work_dir, selected, targeted).await;
    if let Some(temporary) = temporary {
        let _ = fs::rm_all(&temporary).await;
    }
    catalog
}

/// A short ACP session that asks for each model's options.
struct Probe {
    child: ChildProcess,
    work_dir: String,
    selected: Vec<String>,
    targeted: bool,
    deadline: i64,
    done: Deferred<OpenCodeModelCatalog>,
    timers: RefCell<Vec<Timer>>,
    state: RefCell<ProbeState>,
}

#[derive(Default)]
struct ProbeState {
    /// The answer, while OpenCode deletes the probe's session.
    closing: Option<OpenCodeModelCatalog>,
    session_id: Option<String>,
    default_model: Option<String>,
    /// `(id, label)`
    raw_models: Vec<(String, Option<String>)>,
    probe_order: Vec<String>,
    probe_index: usize,
    prefetch_until: i64,
    efforts: HashMap<String, Vec<&'static str>>,
}

impl Probe {
    fn run(launch: &Launch, work_dir: String, selected: Vec<String>, targeted: bool) -> Promise<OpenCodeModelCatalog> {
        let options = SpawnOptions {
            cwd: Some(work_dir.clone()),
            env: Some(launch.env.clone()),
            stdio: vec![Stdio::Pipe, Stdio::Pipe, Stdio::Ignore],
            windows_hide: true,
            ..SpawnOptions::default()
        };
        let Ok(child) = spawn_engine(&launch.executable, &["acp"], options) else { return Promise::resolved(unavailable()) };
        let probe = Rc::new(Probe {
            child: child.clone(),
            work_dir,
            selected,
            targeted,
            deadline: now_ms() + ACP_DISCOVERY_TIMEOUT_MS as i64,
            done: Deferred::new(),
            timers: RefCell::default(),
            state: RefCell::default(),
        });
        let what_is_known = |probe: &Rc<Probe>| {
            let probe = probe.clone();
            move || {
                let known = !probe.state.borrow().raw_models.is_empty();
                let catalog = if known { probe.build_catalog() } else { unavailable() };
                probe.finish(catalog);
            }
        };
        probe.timers.borrow_mut().push(set_timeout(ACP_DISCOVERY_TIMEOUT_MS, what_is_known(&probe)));
        let (input_failed, output_failed, closed) = (what_is_known(&probe), what_is_known(&probe), what_is_known(&probe));
        child.stdin().on_error(move |_| input_failed());
        child.stdout().on_error(move |_| output_failed());
        child.on_close(move |_| closed());
        let failed = probe.clone();
        child.on_error(move |_| failed.finish(unavailable()));
        let (reader, framing) = (probe.clone(), RefCell::new((Utf8Decoder::new(), String::new())));
        child.stdout().on_data(move |chunk| {
            if reader.done.is_settled() {
                return;
            }
            let complete = {
                let (decoder, buffer) = &mut *framing.borrow_mut();
                buffer.push_str(&decoder.write(chunk));
                let end = buffer.rfind('\n').map_or(0, |index| index + 1);
                let rest = buffer.split_off(end);
                std::mem::replace(buffer, rest)
            };
            for message in complete.split('\n').map(trim).filter(|line| !line.is_empty()).filter_map(|line| parse(line).ok()) {
                reader.receive(&message);
            }
        });
        probe.send(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": 1, "clientInfo": { "name": "tarobird-catalog", "version": "0.1.0" }, "clientCapabilities": {} },
        }));
        probe.done.promise()
    }

    fn stop(&self, catalog: OpenCodeModelCatalog) {
        if self.done.is_settled() {
            return;
        }
        self.done.resolve(catalog);
        self.timers.borrow_mut().clear();
        self.child.stdin().end();
        if !self.child.has_exited() {
            kill_process_tree(self.child.pid(), KillOptions::grace(500));
        }
    }

    /// Every exit path (done, timeout, close, error) ends here. Once a probe session exists,
    /// ask OpenCode to delete it first, best effort, so it never stays in the user's session list.
    fn finish(self: &Rc<Self>, catalog: OpenCodeModelCatalog) {
        if self.done.is_settled() {
            return;
        }
        let (closing, session_id) = {
            let mut state = self.state.borrow_mut();
            (state.closing.take(), state.session_id.clone())
        };
        let session_id = session_id.filter(|_| closing.is_none() && !self.child.has_exited() && self.child.stdin().is_writable());
        let Some(session_id) = session_id else {
            self.stop(closing.unwrap_or(catalog));
            return;
        };
        self.state.borrow_mut().closing = Some(catalog.clone());
        self.write(json!({ "jsonrpc": "2.0", "id": 3, "method": "session/delete", "params": { "sessionId": session_id } }));
        let probe = self.clone();
        self.timers.borrow_mut().push(set_timeout(350, move || probe.stop(catalog)));
    }

    fn write(&self, payload: Value) {
        drop(self.child.stdin().write(stringify(&payload) + "\n"));
    }

    fn send(&self, payload: Value) {
        if !self.done.is_settled() && self.state.borrow().closing.is_none() && !self.child.killed() {
            self.write(payload);
        }
    }

    fn build_catalog(&self) -> OpenCodeModelCatalog {
        let state = self.state.borrow();
        let models: Vec<_> =
            state.raw_models.iter().map(|(id, label)| describe(id, label.clone(), state.efforts.get(id).cloned().unwrap_or_else(|| vec![""]))).collect();
        OpenCodeModelCatalog {
            status: CatalogStatus::of(models.len()),
            unprobed: state.probe_order.iter().skip(state.probe_index).cloned().collect(),
            default_model: state.default_model.clone().filter(|default| models.iter().any(|model| model.id == *default)),
            models,
        }
    }

    fn probe_next_model(self: &Rc<Self>) {
        let (candidate, index, session_id) = {
            let state = self.state.borrow();
            let now = now_ms();
            let in_time = now + 1_200 < self.deadline && (state.probe_index < PREFETCH_MODELS || now < state.prefetch_until);
            (state.probe_order.get(state.probe_index).filter(|_| in_time).cloned(), state.probe_index, state.session_id.clone())
        };
        match candidate {
            None => self.finish(self.build_catalog()),
            Some(candidate) => self.send(json!({
                "jsonrpc": "2.0", "id": 100 + index, "method": "session/set_config_option",
                "params": { "sessionId": session_id, "configId": "model", "value": candidate },
            })),
        }
    }

    fn receive(self: &Rc<Self>, message: &Value) {
        let id = message.f64_prop("id");
        let failed = message.prop("error").is_some_and(Value::truthy);
        let (closing, probing) = {
            let state = self.state.borrow();
            let probing = state.probe_order.get(state.probe_index).filter(|_| id == Some((100 + state.probe_index) as f64)).cloned();
            (state.closing.is_some(), probing)
        };
        if closing {
            if id == Some(3.0) {
                self.finish(unavailable());
            }
        } else if id == Some(1.0) {
            if failed {
                self.finish(unavailable());
            } else {
                self.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "session/new", "params": { "cwd": self.work_dir, "mcpServers": [] } }));
            }
        } else if id == Some(2.0) {
            match message.prop("result").filter(|result| !failed && result.truthy()) {
                None => self.finish(unavailable()),
                Some(result) => self.start_probing(result),
            }
        } else if let Some(model) = probing {
            let options = message.prop("result").and_then(|result| result.arr_prop("configOptions")).filter(|_| !failed);
            let applied = options.and_then(|options| find_option(options, "model", "model")).and_then(|option| option.prop("currentValue"));
            let mut state = self.state.borrow_mut();
            state.probe_index += 1;
            // A rejected change can echo the previous model. Never copy its capabilities.
            if applied.is_none_or(|applied| applied == model.as_str()) {
                state.efforts.insert(model, parse_opencode_effort_options(options.map(Vec::as_slice).unwrap_or_default()));
            }
            drop(state);
            self.probe_next_model();
        }
    }

    fn start_probing(self: &Rc<Self>, session: &Value) {
        let options = session.arr_prop("configOptions").map(Vec::as_slice).unwrap_or_default();
        let model_option = find_option(options, "model", "model");
        let can_probe = {
            let state = &mut *self.state.borrow_mut();
            let filled = |value: Option<&str>| value.map(trim).filter(|text| !text.is_empty()).map(str::to_owned);
            state.session_id = session.str_prop("sessionId").filter(|id| !id.is_empty()).map(str::to_owned);
            state.default_model = filled(model_option.and_then(|option| option.str_prop("currentValue")));
            let mut seen = HashSet::new();
            for option in model_option.and_then(|option| option.arr_prop("options")).into_iter().flatten() {
                let Some(id) = filled(option.str_prop("value")).filter(|id| is_valid_opencode_model_id(id) && !seen.contains(id)) else { continue };
                seen.insert(id.clone());
                state.raw_models.push((id, filled(option.str_prop("name"))));
            }
            if let Some(default) = state.default_model.clone().filter(|default| seen.contains(default)) {
                state.efforts.insert(default, parse_opencode_effort_options(options));
            }
            // Prioritize the requested and saved IDs without changing the visible order.
            // Only ever send a value listed by this exact ACP session.
            let mut order: Vec<String> = self.selected.iter().filter(|id| seen.remove(*id)).cloned().collect();
            if !self.targeted {
                order.extend(state.raw_models.iter().map(|(id, _)| id).filter(|id| seen.contains(*id)).cloned());
            }
            order.retain(|id| Some(id) != state.default_model.as_ref());
            state.probe_order = order;
            state.prefetch_until = now_ms() + PREFETCH_MS;
            state.session_id.is_some() && !state.raw_models.is_empty()
        };
        if can_probe { self.probe_next_model() } else { self.finish(self.build_catalog()) }
    }
}

fn describe(id: &str, label: Option<String>, efforts: Vec<&'static str>) -> ModelChoice {
    let parsed = parse_opencode_model_id(id);
    ModelChoice {
        id: id.to_owned(),
        label,
        provider: parsed.map(|(provider, _)| provider.to_owned()),
        model_id: Some(parsed.map_or(id, |(_, model)| model).to_owned()),
        efforts,
    }
}

async fn read_catalog_via_models_cli(launch: Launch) -> OpenCodeModelCatalog {
    let options = SpawnOptions {
        cwd: launch.cwd,
        env: Some(launch.env),
        stdio: vec![Stdio::Ignore, Stdio::Pipe, Stdio::Ignore],
        windows_hide: true,
        ..SpawnOptions::default()
    };
    let Ok(child) = spawn_engine(&launch.executable, &["models"], options) else { return unavailable() };
    let done: Deferred<Option<String>> = Deferred::new();
    let output = Rc::new(RefCell::new((Utf8Decoder::new(), String::new())));
    let (expired, unreadable, failed, closed, printed) = (done.clone(), done.clone(), done.clone(), done.clone(), output.clone());
    let _timer = set_timeout(MODELS_CLI_TIMEOUT_MS, move || _ = expired.resolve(None));
    child.stdout().on_data(move |chunk| {
        let (decoder, text) = &mut *output.borrow_mut();
        if text.len() < 512 * 1024 {
            text.push_str(&decoder.write(chunk));
        }
    });
    child.stdout().on_error(move |_| _ = unreadable.resolve(None));
    child.on_error(move |_| _ = failed.resolve(None));
    child.on_close(move |exit| _ = closed.resolve((exit.code == Some(0)).then(|| printed.borrow().1.clone())));
    let printed = done.promise().await.ok().flatten();
    if !child.has_exited() {
        kill_process_tree(child.pid(), KillOptions::grace(500));
    }
    let Some(printed) = printed else { return unavailable() };
    let mut seen = HashSet::new();
    let ids = printed.split('\n').map(trim).filter(|id| is_valid_opencode_model_id(id) && seen.insert(*id));
    let models: Vec<_> = ids.map(|id| describe(id, None, vec![""])).collect();
    OpenCodeModelCatalog { status: CatalogStatus::of(models.len()), models, default_model: None, unprobed: HashSet::new() }
}
