//! `src/runtime/cli-model-discovery.ts`: the models the installed Claude Code
//! or Codex offers. `configuredServiceTier` of the original is left out:
//! nothing sets it.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use tb_engine_kit::{Env, Platform, Signal, SpawnOptions, Stdio, Utf8Decoder, spawn_engine};
use tb_js::hash::sha256_hex;
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::string::{head16, len16, trim};
use tb_js::{Deferred, JsError, Promise, Res, Value, json, obj, path, re, timer};
use tb_protocol::config_file_schema::EFFORT_LEVELS;

use crate::config_text::non_empty;
use crate::program::unquote;
use crate::read_cache::ReadCache;

#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredServiceTier {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiscoveredModel {
    pub id: String,
    pub label: Option<String>,
    pub efforts: Vec<&'static str>,
    /// Claude `resolvedModel` when an alias resolves to a concrete model id.
    pub resolved_model: Option<String>,
    /// Claude `initialize` per-model `supportsFastMode`. Absent on older CLIs.
    pub supports_fast_mode: Option<bool>,
    /// Codex `model/list` per-model `serviceTiers`. Absent on older CLIs.
    pub service_tiers: Option<Vec<DiscoveredServiceTier>>,
    /// Codex `model/list` per-model `defaultServiceTier`; `Some(None)` is `null`.
    pub default_service_tier: Option<Option<String>>,
}

/// `default_label` names what the CLI's own default resolves to, when it says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiscoveredModels {
    pub models: Vec<DiscoveredModel>,
    pub default_label: Option<String>,
    pub default_model: Option<String>,
    /// Claude `initialize` top-level fast mode status: whether it is `"on"`.
    pub fast_mode_state_on: Option<bool>,
    /// Claude `initialize` top-level `fast_mode_disabled_reason`.
    pub fast_mode_disabled_reason: Option<String>,
    /// Claude `initialize` default model `supportsFastMode` when advertised.
    pub default_supports_fast_mode: Option<bool>,
    /// Whether the CLI advertised native speed/service-tier metadata at all.
    pub has_speed_metadata: bool,
}

/// One deadline for initialization and every model/list page. Settings reads
/// and writes must still have time to finish within Hub's ten-second Bot RPC.
const TIMEOUT_MS: u64 = 4_000;
const OUTPUT_LIMIT: usize = 1024 * 1024;
const SUCCESS_TTL_MS: i64 = 300_000;
const FAILURE_TTL_MS: i64 = 30_000;
const CLAUDE_REQUEST_ID: &str = "tarobot-model-list";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoveryEngine {
    Claude,
    Codex,
}

/// Tests and fixtures set TAROBOT_MODEL_DISCOVERY=0 so a developer's installed CLIs never shape a result.
pub fn model_discovery_enabled(env: &Env) -> bool {
    env.lookup("TAROBOT_MODEL_DISCOVERY", Platform::current()) != Some("0")
}

fn valid_id(value: Option<&Value>) -> Option<&str> {
    value?.as_str().filter(|id| !id.is_empty() && len16(id) <= 128 && !re!(r"[\s\p{Cc}]", "u").test(id))
}

fn text(value: Option<&Value>, max: usize) -> Option<String> {
    let text = value?.as_str().filter(|text| !re!(r"\p{Cc}", "u").test(text))?;
    let text = head16(trim(text), max);
    (!text.is_empty()).then(|| text.to_owned())
}

fn efforts(offered: &HashSet<&str>) -> Vec<&'static str> {
    std::iter::once("").chain(EFFORT_LEVELS.into_iter().filter(|level| offered.contains(level))).collect()
}

/// Claude Code's `initialize` control response: the same rows as its own /model menu.
pub fn parse_claude_models(payload: &Value) -> DiscoveredModels {
    let mut result = DiscoveredModels {
        fast_mode_state_on: match payload.str_prop("fast_mode_state") {
            Some("on") => Some(true),
            Some("off") => Some(false),
            _ => None,
        },
        fast_mode_disabled_reason: text(payload.prop("fast_mode_disabled_reason"), 160),
        ..DiscoveredModels::default()
    };
    result.has_speed_metadata = result.fast_mode_state_on.is_some() || result.fast_mode_disabled_reason.is_some();
    let Some(rows) = payload.arr_prop("models") else { return result };
    let mut named: HashMap<&str, String> = HashMap::new();
    for row in rows {
        let display = text(row.prop("displayName"), 80);
        if let (Some(value), Some(resolved), Some(display)) = (valid_id(row.prop("value")), valid_id(row.prop("resolvedModel")), display)
            && value != "default"
        {
            named.insert(resolved, display);
        }
    }
    let mut seen = HashSet::new();
    for row in rows {
        let Some(value) = valid_id(row.prop("value")) else { continue };
        let resolved = valid_id(row.prop("resolvedModel"));
        let supports_fast_mode = row.bool_prop("supportsFastMode");
        result.has_speed_metadata |= supports_fast_mode.is_some();
        if value == "default" {
            // "Default (recommended)" says nothing; name the model it resolves to.
            if let Some(resolved) = resolved {
                result.default_label = Some(named.get(resolved).cloned().unwrap_or_else(|| resolved.to_owned()));
                result.default_model = Some(resolved.to_owned());
            }
            result.default_supports_fast_mode = supports_fast_mode.or(result.default_supports_fast_mode);
            continue;
        }
        if !seen.insert(value) {
            continue;
        }
        // An alias ("fable") keeps its name visible: it follows the CLI's next release.
        let is_alias = resolved.is_some_and(|resolved| resolved != value);
        let label = text(row.prop("displayName"), 80).map(|display| if is_alias { format!("{display} ({value})") } else { display });
        let levels = row.arr_prop("supportedEffortLevels").into_iter().flatten().filter_map(Value::as_str).collect();
        result.models.push(DiscoveredModel {
            id: value.to_owned(),
            label,
            resolved_model: resolved.map(str::to_owned),
            supports_fast_mode,
            efforts: if row.bool_prop("supportsEffort") == Some(false) { vec![""] } else { efforts(&levels) },
            ..DiscoveredModel::default()
        });
    }
    result
}

fn parse_codex_service_tiers(raw: Option<&Value>, legacy: Option<&Value>) -> Option<Vec<DiscoveredServiceTier>> {
    let known = |id: &str| match id {
        "priority" => "Fast",
        "ultrafast" => "Ultrafast",
        "flex" => "Flex",
        _ => "",
    };
    let (mut tiers, mut seen) = (Vec::new(), HashSet::new());
    if let Some(raw) = raw.and_then(Value::as_array) {
        for entry in raw {
            let Some(id) = valid_id(entry.prop("id")).map(str::to_lowercase) else { continue };
            if !seen.insert(id.clone()) {
                continue;
            }
            let fallback = if known(&id).is_empty() { id.as_str() } else { known(&id) };
            let name = text(entry.prop("name"), 80).unwrap_or_else(|| fallback.to_owned());
            tiers.push(DiscoveredServiceTier { id, name, description: text(entry.prop("description"), 220) });
        }
        return Some(tiers);
    }
    for entry in legacy?.as_array()? {
        let Some(id) = valid_id(Some(entry)).map(str::to_lowercase) else { continue };
        if !seen.insert(id.clone()) {
            continue;
        }
        let id = if id == "fast" { "priority".to_owned() } else { id };
        let name = if known(&id).is_empty() { id.clone() } else { known(&id).to_owned() };
        tiers.push(DiscoveredServiceTier { id, name, description: None });
    }
    Some(tiers)
}

/// Codex app-server `model/list` rows; hidden models stay out of the picker.
pub fn parse_codex_models(rows: &[Value]) -> DiscoveredModels {
    let mut result = DiscoveredModels::default();
    let mut seen = HashSet::new();
    for row in rows {
        let Some(id) = valid_id(row.prop("model")).or_else(|| valid_id(row.prop("id"))) else { continue };
        if row.bool_prop("hidden") == Some(true) || !seen.insert(id) {
            continue;
        }
        let levels = row.arr_prop("supportedReasoningEfforts").into_iter().flatten();
        let levels = levels.filter_map(|entry| entry.as_str().or_else(|| entry.str_prop("reasoningEffort"))).collect();
        let label = text(row.prop("displayName"), 80);
        let service_tiers = parse_codex_service_tiers(row.prop("serviceTiers"), row.prop("additionalSpeedTiers"));
        let default_service_tier = match row.prop("defaultServiceTier") {
            Some(Value::Null) => Some(None),
            value => valid_id(value).map(|tier| Some(tier.to_lowercase())),
        };
        result.has_speed_metadata |= service_tiers.is_some() || default_service_tier.is_some();
        if row.bool_prop("isDefault") == Some(true) && result.default_model.is_none() {
            result.default_model = Some(id.to_owned());
            result.default_label = label.clone().or(result.default_label);
        }
        result.models.push(DiscoveredModel {
            id: id.to_owned(),
            label,
            efforts: efforts(&levels),
            service_tiers,
            default_service_tier,
            ..DiscoveredModel::default()
        });
    }
    result
}

/// Only a complete, bounded model/list answer can grant an extra level.
#[derive(Default)]
pub struct CodexModelPages {
    rows: Vec<Value>,
    cursors: HashSet<String>,
    cursor: Option<String>,
}

impl CodexModelPages {
    pub fn params(&self) -> Value {
        obj! { "cursor" ?: self.cursor.as_ref() }
    }

    pub fn accept(&mut self, page: &Value) -> Res<Option<DiscoveredModels>> {
        let failed = || JsError::new("model_list_failed");
        let data = page.arr_prop("data").ok_or_else(failed)?;
        let next_cursor = page.prop("nextCursor").filter(|cursor| !cursor.is_null());
        let is_row = |row: &Value| valid_id(row.prop("model").filter(|model| !model.is_null()).or_else(|| row.prop("id"))).is_some();
        if !data.iter().all(is_row) || next_cursor.is_some_and(|cursor| cursor.as_str().is_none_or(str::is_empty)) {
            return Err(failed());
        }
        if self.rows.len() + data.len() > 512 {
            return Err(JsError::new("model_list_incomplete"));
        }
        self.rows.extend(data.iter().cloned());
        let Some(next_cursor) = next_cursor.and_then(Value::as_str) else { return Ok(Some(parse_codex_models(&self.rows))) };
        if self.cursors.len() >= 10 || !self.cursors.insert(next_cursor.to_owned()) {
            return Err(JsError::new("model_list_incomplete"));
        }
        self.cursor = Some(next_cursor.to_owned());
        Ok(None)
    }
}

/// One bounded JSON-lines exchange with a CLI. Never starts a model turn; the
/// child is killed as soon as the answer (or a failure) arrives.
fn exchange<T: Clone + 'static>(
    executable: &str,
    args: &[&str],
    env: &Env,
    cwd: Option<&str>,
    first: Value,
    receive: impl Fn(&Value, &dyn Fn(Value)) -> Res<Option<T>> + 'static,
) -> Promise<T> {
    let options = SpawnOptions {
        env: Some(env.clone()),
        cwd: Some(cwd.map_or_else(path::tmp, str::to_owned)),
        stdio: vec![Stdio::Pipe, Stdio::Pipe, Stdio::Ignore],
        windows_hide: true,
        ..SpawnOptions::default()
    };
    let child = match spawn_engine(executable, args, options) {
        Ok(child) => child,
        Err(error) => return Promise::rejected(error),
    };
    let done: Deferred<T> = Deferred::new();
    let timer = Rc::new(RefCell::new(None));
    let finish: Rc<dyn Fn(Res<T>)> = {
        let (child, done, timer) = (child.clone(), done.clone(), timer.clone());
        Rc::new(move |result| {
            if done.settle(result) {
                timer.borrow_mut().take();
                child.stdin().end();
                child.kill(Signal::SIGKILL);
            }
        })
    };
    let expired = finish.clone();
    *timer.borrow_mut() = Some(timer::set_timeout(TIMEOUT_MS, move || expired(Err(JsError::new("model_list_timeout")))));
    let failed = finish.clone();
    child.on_error(move |error| failed(Err(error.clone())));
    let closed = finish.clone();
    child.on_close(move |_| closed(Err(JsError::new("model_list_failed"))));
    let write = {
        let (stdin, done) = (child.stdin().clone(), done.clone());
        move |message: Value| {
            if !done.is_settled() {
                drop(stdin.write(stringify(&message) + "\n"));
            }
        }
    };
    write(first);
    let framing = RefCell::new((Utf8Decoder::new(), String::new()));
    let (length, waiting) = (Cell::new(0), done.clone());
    child.stdout().on_data(move |chunk| {
        if waiting.is_settled() {
            return;
        }
        length.set(length.get() + chunk.len());
        if length.get() > OUTPUT_LIMIT {
            finish(Err(JsError::new("model_output_limit")));
            return;
        }
        let complete = {
            let (decoder, buffer) = &mut *framing.borrow_mut();
            buffer.push_str(&decoder.write(chunk));
            let end = buffer.rfind('\n').map_or(0, |index| index + 1);
            let rest = buffer.split_off(end);
            std::mem::replace(buffer, rest)
        };
        for line in complete.lines().map(trim).filter(|line| line.starts_with('{')) {
            if waiting.is_settled() {
                return;
            }
            let Ok(message) = parse(line) else { continue };
            if let Some(result) = receive(&message, &write).transpose() {
                finish(result);
            }
        }
    });
    done.promise()
}

fn discover_claude(env: &Env) -> Promise<DiscoveredModels> {
    // --safe-mode skips the owner's hooks, plugins and MCP servers but still reads
    // their account and default model, so the list matches their own /model menu.
    let args = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--no-chrome", "--safe-mode"];
    let first = json!({ "type": "control_request", "request_id": CLAUDE_REQUEST_ID, "request": { "subtype": "initialize" } });
    exchange(&executable(DiscoveryEngine::Claude, env), &args, env, None, first, |message, _| {
        let response = message.prop("response").filter(|_| message.str_prop("type") == Some("control_response"));
        let Some(response) = response.filter(|response| response.str_prop("request_id") == Some(CLAUDE_REQUEST_ID)) else { return Ok(None) };
        if response.str_prop("subtype") != Some("success") {
            return Err(JsError::new("model_list_failed"));
        }
        Ok(Some(parse_claude_models(response.prop("response").unwrap_or(&Value::Null))))
    })
}

pub fn discover_codex(env: &Env, cwd: Option<&str>) -> Promise<DiscoveredModels> {
    let state = RefCell::new((CodexModelPages::default(), 1_i64));
    let first = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "clientInfo": { "name": "tarocub", "title": "TaroCub", "version": "0.1.0" }, "capabilities": { "experimentalApi": true },
    } });
    exchange(&executable(DiscoveryEngine::Codex, env), &["app-server"], env, cwd, first, move |message, write| {
        let (pages, expected) = &mut *state.borrow_mut();
        if message.f64_prop("id") != Some(*expected as f64) {
            return Ok(None);
        }
        let result = message.prop("result").filter(|result| result.is_object() || result.is_array());
        let Some(result) = result.filter(|_| !message.prop("error").is_some_and(Value::truthy)) else {
            return Err(JsError::new("model_list_failed"));
        };
        let found = if *expected == 1 {
            write(json!({ "jsonrpc": "2.0", "method": "initialized" }));
            None
        } else {
            pages.accept(result)?
        };
        if found.is_none() {
            *expected += 1;
            write(json!({ "jsonrpc": "2.0", "id": *expected, "method": "model/list", "params": pages.params() }));
        }
        Ok(found)
    })
}

fn executable(engine: DiscoveryEngine, env: &Env) -> String {
    let (name, default) = match engine {
        DiscoveryEngine::Claude => ("CLAUDE_EXECUTABLE", "claude"),
        DiscoveryEngine::Codex => ("CODEX_EXECUTABLE", "codex"),
    };
    unquote(non_empty(env.lookup(name, Platform::current())).unwrap_or(default))
}

type Found = Option<Rc<DiscoveredModels>>;
thread_local!(static CACHE: ReadCache<Found> = const { ReadCache::new(SUCCESS_TTL_MS, FAILURE_TTL_MS) });

/// The models the installed Claude Code or Codex CLI offers right now, or
/// `None` when it cannot say (missing, too old, signed out, timed out).
/// `reread` skips a settled answer but still joins a read in progress.
pub fn discover_cli_models(engine: DiscoveryEngine, env: &Env, reread: bool, cwd: Option<&str>) -> Promise<Found> {
    if !model_discovery_enabled(env) {
        return Promise::resolved(None);
    }
    let variables: Vec<_> = env.iter().collect();
    let key = sha256_hex(stringify(&json!([executable(engine, env), engine == DiscoveryEngine::Codex, variables, cwd])));
    CACHE.with(|cache| {
        cache.get(key, reread, Option::is_none, || {
            let reading = match engine {
                DiscoveryEngine::Claude => discover_claude(env),
                DiscoveryEngine::Codex => discover_codex(env, cwd),
            };
            async move { reading.await.ok().filter(|found| !found.models.is_empty()).map(Rc::new) }
        })
    })
}
