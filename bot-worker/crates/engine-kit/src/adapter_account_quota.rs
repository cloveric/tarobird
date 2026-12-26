//! `src/codex/adapter-account-quota.ts`: which login an engine uses, as an
//! opaque revision, and the last quota reading made with it.
//!
//! Nothing here logs or returns a credential, its hash or a path: revisions
//! are HMACs with a key that stays on this machine. The revisions are the same
//! as the original's for the same files and environment, so a saved reading
//! survives the change to the native worker.
use std::cell::RefCell;
use std::io::{ErrorKind, Read, Write};
use std::rc::{Rc, Weak};

use tb_engine_api::{Engine, QuotaOptions, QuotaResult};
use tb_js::json::ValueExt;
use tb_js::string::{compare_code_units, trim};
use tb_js::{AbortController, Deferred, Map, Res, Value, bail, hash, json, object_order, re, time};
use tb_protocol::engine_quota::ANTIGRAVITY_UNIFIED_QUOTA_REVISION_PREFIX;

use crate::account_quota::{QUOTA_TTL_MS, QuotaReason, unavailable_quota};
use crate::engine_process::executable_signature;
use crate::env::{Env, Platform};
use crate::file_times::{self, FileTimes};
use crate::paths::HOST;
use crate::toml_text::parse_toml;

const ANTIGRAVITY_SIGN_IN_RETRY_MS: i64 = 30 * 60_000;
const MAX_SCOPE_FILE_BYTES: u64 = 1024 * 1024;

/// `credential_revision` tracks the adapter's credential source and keys the
/// cache. `account_identity` changes only when the signed-in account or its
/// credential source changes; a live worker's spawn-time guard compares this
/// one, so a token refresh or an unrelated config rewrite does not disown it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterQuotaScope {
    pub revision: String,
    pub credential_revision: String,
    pub account_identity: String,
    pub verifiable: bool,
    /// One of `quotaAuthModeSchema`.
    pub auth_mode: &'static str,
    pub antigravity_unified: bool,
}

/// The scope cannot be established (`Error("scope_unverifiable")`).
struct Unverifiable;

type Known<T> = Result<T, Unverifiable>;

pub(crate) fn open_quietly(file: &str, no_follow: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A pipe in the place of a file must not block.
        options.custom_flags(libc::O_NONBLOCK | if no_follow { libc::O_NOFOLLOW } else { 0 });
    }
    #[cfg(windows)]
    let _ = no_follow;
    options.open(file)
}

/// The whole of a small file, `""` when there is none.
fn read_bounded(file: &str) -> Known<String> {
    let read = || -> std::io::Result<Option<Vec<u8>>> {
        let mut handle = open_quietly(file, false)?;
        let before = file_times::of_open(&handle)?;
        if !before.is_file || before.size > MAX_SCOPE_FILE_BYTES {
            return Ok(None);
        }
        let mut bytes = Vec::with_capacity(before.size as usize + 1);
        (&mut handle).take(before.size + 1).read_to_end(&mut bytes)?;
        let after = file_times::of_open(&handle)?;
        let unchanged = bytes.len() as u64 == before.size && (after.size, after.mtime_ns, after.ctime_ns) == (before.size, before.mtime_ns, before.ctime_ns);
        Ok(unchanged.then_some(bytes))
    };
    match read() {
        Ok(Some(bytes)) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        _ => Err(Unverifiable),
    }
}

fn json_record(text: &str) -> Known<Map<String, Value>> {
    if text.is_empty() {
        return Ok(Map::new());
    }
    match json::parse(text) {
        Ok(Value::Object(record)) => Ok(record),
        _ => Err(Unverifiable),
    }
}

/// A variable as the platform finds it; of several Windows names that differ
/// only in case, the exact one or else the first in code-unit order.
pub fn read_platform_env<'a>(env: &'a Env, key: &str, platform: Platform) -> Option<&'a str> {
    env.get(key).or_else(|| {
        let upper = key.to_uppercase();
        env.iter()
            .filter(|(name, _)| platform.is_windows() && name.to_uppercase() == upper)
            .min_by(|(a, _), (b, _)| compare_code_units(a, b))
            .map(|(_, value)| value)
    })
}

/// On Windows, Claude Code and Node's `os.homedir()` use `USERPROFILE` rather
/// than `HOME`, which Git for Windows may set to another directory.
pub fn resolve_platform_home(env: &Env, platform: Platform) -> String {
    let set = |key: &str| read_platform_env(env, key, platform).map(trim).filter(|value| !value.is_empty());
    let (first, second) = if platform.is_windows() { ("USERPROFILE", "HOME") } else { ("HOME", "USERPROFILE") };
    set(first).or_else(|| set(second)).map_or_else(tb_js::path::home, str::to_owned)
}

/// The variables whose names start with one of `prefixes`, sorted. On Windows
/// each entry also has the name in upper case.
fn env_material(env: &Env, prefixes: &[&str], platform: Platform) -> Value {
    let windows = platform.is_windows();
    let mut entries: Vec<(String, &str, &str)> = env
        .iter()
        .map(|(name, value)| (if windows { name.to_uppercase() } else { name.to_owned() }, name, value))
        .filter(|(key, ..)| prefixes.iter().any(|prefix| key.starts_with(prefix)))
        .collect();
    entries.sort_by(|a, b| compare_code_units(&a.0, &b.0).then_with(|| compare_code_units(a.1, b.1)));
    entries.into_iter().map(|(key, name, value)| if windows { json!([key, name, value]) } else { json!([name, value]) }).collect()
}

const KIMI_MAX_DIR_ENTRIES: usize = 256;
const KIMI_MAX_DIR_DEPTH: usize = 2;

fn format_stat(info: &FileTimes) -> String {
    let kind = if info.is_dir {
        'd'
    } else if info.is_file {
        'f'
    } else {
        'o'
    };
    format!("{kind}:{}:{}:{}:{}", info.ino, info.size, info.mtime_ns, info.ctime_ns)
}

/// `throwIfNoEntry: false`
fn existing(info: Result<FileTimes, tb_js::JsError>) -> Known<Option<FileTimes>> {
    match info {
        Ok(info) => Ok(Some(info)),
        Err(error) if error.has_code("ENOENT") || error.has_code("ENOTDIR") => Ok(None),
        Err(_) => Err(Unverifiable),
    }
}

/// Like [`existing`], but a file in the place of a folder is not accepted.
fn metadata_of(file: &str) -> Known<Option<FileTimes>> {
    match FileTimes::stat(file) {
        Ok(info) => Ok(Some(info)),
        Err(error) if error.has_code("ENOENT") => Ok(None),
        Err(_) => Err(Unverifiable),
    }
}

fn stat_metadata(file: &str) -> Known<String> {
    Ok(metadata_of(file)?.as_ref().map_or_else(|| "missing".to_owned(), format_stat))
}

/// Empty files are valid hints. Never open the token or follow a link to it.
fn linux_unified_marker(engine_home: &str) -> Known<Option<FileTimes>> {
    let path = HOST.join(&[engine_home, "antigravity-oauth-token-unified-session"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match std::fs::symlink_metadata(path) {
            Ok(info) if info.is_file() && info.nlink() == 1 => Ok(Some(file_times::of(&info))),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            _ => Err(Unverifiable),
        }
    }
    #[cfg(not(unix))]
    existing(FileTimes::lstat(&path))
}

struct KimiDir {
    meta: String,
    entries: Vec<Value>,
    file_count: usize,
}

impl KimiDir {
    fn json(self) -> Value {
        json!({ "meta": self.meta, "entries": self.entries, "fileCount": self.file_count })
    }
}

fn fingerprint_kimi_dir(dir: &str, depth: usize) -> Known<KimiDir> {
    let missing = || KimiDir { meta: "missing".to_owned(), entries: Vec::new(), file_count: 0 };
    let Some(info) = metadata_of(dir)? else { return Ok(missing()) };
    let meta = format_stat(&info);
    if info.is_file {
        return Ok(KimiDir { meta, entries: Vec::new(), file_count: 1 });
    }
    if !info.is_dir || depth >= KIMI_MAX_DIR_DEPTH {
        return Err(Unverifiable);
    }
    let mut names = Vec::new();
    match std::fs::read_dir(dir) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(missing()),
        Err(_) => return Err(Unverifiable),
        Ok(listed) => {
            for entry in listed {
                names.push(entry.map_err(|_| Unverifiable)?.file_name().to_string_lossy().into_owned());
                if names.len() > KIMI_MAX_DIR_ENTRIES {
                    return Err(Unverifiable);
                }
            }
        }
    }
    names.sort_by(|a, b| compare_code_units(a, b));
    let (mut entries, mut file_count) = (Vec::new(), 0);
    for name in names {
        let path = HOST.join(&[dir, &name]);
        let info = FileTimes::stat(&path).map_err(|_| Unverifiable)?;
        if info.is_dir {
            let nested = fingerprint_kimi_dir(&path, depth + 1)?;
            file_count += nested.file_count;
            entries.push(json!([name, nested.meta, nested.entries]));
        } else if info.is_file {
            file_count += usize::from(name != ".DS_Store");
            entries.push(json!([name, format_stat(&info)]));
        } else {
            return Err(Unverifiable);
        }
    }
    Ok(KimiDir { meta, entries, file_count })
}

/// A workspace account id can be shared by several signed-in users. The local
/// id token's subject only detects a change, it never authenticates.
fn codex_token_subject(token: Option<&Value>) -> Option<Value> {
    let parts: Vec<&str> = token?.as_str()?.split('.').collect();
    let [_, payload, _] = parts[..] else { return None };
    if !re!(r"^[A-Za-z0-9_-]+$").test(payload) {
        return None;
    }
    // An unknown token format keeps the full credential fence.
    let claims = json_record(&String::from_utf8_lossy(&hash::from_base64(payload))).ok()?;
    let claim = |key: &str| claims.get(key)?.as_str().filter(|value| !value.is_empty());
    Some(json!([claim("iss")?, claim("sub")?]))
}

/// Codex config keys that choose which account or credential source a process
/// signs in with.
fn is_codex_credential_line(line: &str) -> bool {
    re!(concat!(
        r#"^\s*["']?(?:cli_auth_credentials_store|auth_command|credential_helper|include|model_provider|model_providers|chatgpt_base_url"#,
        r"|forced_login_method|forced_chatgpt_workspace_id|preferred_auth_method|base_url|env_key|experimental_bearer_token|requires_openai_auth)",
        r#"["']?\s*="#
    ))
    .test(line)
}

const CODEX_PROVIDER_CREDENTIAL_FIELDS: [&str; 9] =
    ["auth", "aws", "credential_file", "env_http_headers", "gateway_oauth", "http_headers", "query_params", "project_id", "location"];

struct CodexCredentialConfig {
    entries: Value,
    opaque: bool,
}

fn codex_credential_config(text: &str) -> CodexCredentialConfig {
    fn visit(table: &Map<String, Value>, scope: &mut Vec<String>, out: &mut (Vec<Value>, bool)) {
        let mut keys: Vec<_> = table.iter().collect();
        keys.sort_by(|a, b| compare_code_units(a.0, b.0));
        for (key, value) in keys {
            scope.push(key.clone());
            out.1 |= match key.as_str() {
                "cli_auth_credentials_store" => value != "file",
                "include" | "credential_helper" | "auth_command" => true,
                _ => false,
            };
            let provider_field = scope[0] == "model_providers" && scope.get(2).is_some_and(|field| CODEX_PROVIDER_CREDENTIAL_FIELDS.contains(&field.as_str()));
            if let Value::Object(inner) = value {
                visit(inner, scope, out);
            } else if provider_field || is_codex_credential_line(&format!("{key}=")) || key == "openai_base_url" {
                out.0.push(json!([scope, value]));
            }
            scope.pop();
        }
    }
    // The path of each key stays in the fingerprint: provider tables can be
    // reordered, renamed, or written as dotted keys or inline tables.
    let Ok(table) = parse_toml(text) else { return CodexCredentialConfig { entries: json!(text), opaque: true } };
    let mut out = (Vec::new(), false);
    visit(&table, &mut Vec::new(), &mut out);
    CodexCredentialConfig { entries: Value::Array(out.0), opaque: out.1 }
}

const QUOTA_SCOPE_KEY_BYTES: usize = 32;
const QUOTA_SCOPE_KEY_FILE: &str = "quota-scope.key";

fn read_scope_key_file(path: &str) -> Option<Vec<u8>> {
    if std::fs::symlink_metadata(path).ok()?.is_symlink() {
        return None;
    }
    let mut file = open_quietly(path, true).ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file() || !(QUOTA_SCOPE_KEY_BYTES as u64..=128).contains(&info.len()) {
        return None;
    }
    let mut raw = Vec::new();
    (&mut file).take(info.len()).read_to_end(&mut raw).ok()?;
    if raw.len() as u64 != info.len() {
        return None;
    }
    if raw.len() == QUOTA_SCOPE_KEY_BYTES {
        return Some(raw);
    }
    let text = String::from_utf8_lossy(&raw);
    hash::from_hex(trim(&text)).filter(|key| key.len() == QUOTA_SCOPE_KEY_BYTES)
}

struct ScopeKey {
    key: Vec<u8>,
    persisted: bool,
}

/// Stable HMAC key of this Bot, stored beside config.json (0600), so unchanged
/// logins give the same opaque revision after a restart without ever exposing
/// unsalted credential hashes or paths (#329).
///
/// A corrupt regular `quota-scope.key` (empty after a crash) is replaced once,
/// atomically. Symlinks and directories are never followed or overwritten; when
/// the key cannot be stored, `persisted` is false and a capture fails closed
/// instead of giving a revision that is gone after a restart.
fn load_or_create_scope_key(config_path: &str) -> ScopeKey {
    let dir = HOST.dirname(config_path);
    let key_path = HOST.join(&[&dir, QUOTA_SCOPE_KEY_FILE]);
    if let Some(key) = read_scope_key_file(&key_path) {
        return ScopeKey { key, persisted: true };
    }
    let generated = hash::random_bytes(QUOTA_SCOPE_KEY_BYTES);
    let temporary = HOST.join(&[&dir, &format!(".{QUOTA_SCOPE_KEY_FILE}.{}.tmp", hash::random_hex(8))]);
    let persist = || -> Option<Vec<u8>> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&temporary).ok()?.write_all(format!("{}\n", hash::hex(&generated)).as_bytes()).ok()?;
        match std::fs::hard_link(&temporary, &key_path) {
            Ok(()) => Some(generated.clone()),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => read_scope_key_file(&key_path).or_else(|| {
                if std::fs::symlink_metadata(&key_path).ok()?.is_file() {
                    std::fs::rename(&temporary, &key_path).ok()?;
                }
                read_scope_key_file(&key_path)
            }),
            Err(_) => None,
        }
    };
    let stored = persist();
    // Already moved, or never created.
    let _ = std::fs::remove_file(&temporary);
    ScopeKey { persisted: stored.is_some(), key: stored.unwrap_or(generated) }
}

/// What saved picker results depend on; see [`codex_catalog_credential_layers`].
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogCredentialLayers {
    pub material: Vec<Value>,
    pub catalogs: Vec<String>,
    pub reusable: bool,
}

/// Scopes saved picker results to configuration and observable credentials.
/// Opaque credential sources still allow a fresh reading of this session.
pub fn codex_catalog_credential_layers(files: &[String], env: &Env) -> CatalogCredentialLayers {
    fn visit(table: &Map<String, Value>, file: &str, env: &Env, out: &mut CatalogCredentialLayers) {
        for (key, value) in object_order::entries(table) {
            let opaque = ["auth_command", "credential_helper", "include", "gateway_oauth", "credential_file", "env_http_headers", "aws", "auth", "profile"];
            if opaque.contains(&key) || (key == "cli_auth_credentials_store" && value != "file") {
                out.reusable = false;
            }
            if let (Value::String(name), "env_key") = (value, key) {
                let credential = read_platform_env(env, name, Platform::current());
                out.reusable &= credential.is_some_and(|value| !value.is_empty());
                out.material.push(json!([name, credential]));
            }
            if let (Value::String(path), "model_catalog_json") = (value, key)
                && !path.is_empty()
            {
                out.catalogs.push(HOST.resolve(&[&HOST.dirname(file), path]));
            }
            if let Value::Object(inner) = value {
                visit(inner, file, env, out);
            }
        }
    }
    let mut out = CatalogCredentialLayers { material: Vec::new(), catalogs: Vec::new(), reusable: true };
    for file in files {
        let Ok(source) = read_bounded(file) else {
            out.reusable = false;
            continue;
        };
        out.material.push(json!(source));
        match parse_toml(&source) {
            Ok(table) => visit(&table, file, env, &mut out),
            Err(_) => out.reusable = false,
        }
    }
    out
}

/// The optional parameters of [`AdapterQuotaCache::new`].
pub struct QuotaCacheOptions {
    pub cwd: Option<String>,
    /// The Bot's config.json; the scope key is stored beside it.
    pub config_path: Option<String>,
    pub platform: Platform,
    /// Key of account proofs, at least 32 bytes. Random by default.
    pub proof_key: Vec<u8>,
}

impl Default for QuotaCacheOptions {
    fn default() -> Self {
        Self { cwd: None, config_path: None, platform: Platform::current(), proof_key: hash::random_bytes(32) }
    }
}

struct Cached {
    result: QuotaResult,
    proof_key: Option<Vec<u8>>,
}

/// How long a read that owns a process may take to end after an abort.
const OWNED_READ_CLOSE_MS: u64 = 2000;

struct ReadEntry {
    abort: AbortController,
    closed: Deferred<()>,
}

/// A quota read that owns a process, known to its cache until it is dropped,
/// which must be when that process has ended.
pub struct OwnedRead {
    entry: Rc<ReadEntry>,
    reads: Weak<RefCell<Vec<Rc<ReadEntry>>>>,
}

impl OwnedRead {
    /// Aborted by [`AdapterQuotaCache::cancel_owned_reads`].
    pub fn abort(&self) -> &AbortController {
        &self.entry.abort
    }
}

impl Drop for OwnedRead {
    fn drop(&mut self) {
        if let Some(reads) = self.reads.upgrade() {
            reads.borrow_mut().retain(|read| !Rc::ptr_eq(read, &self.entry));
        }
        self.entry.closed.resolve(());
    }
}

/// Private scope guard in memory. No credential value, hash or path reaches a
/// log or a public object.
pub struct AdapterQuotaCache {
    engine: Engine,
    executable: String,
    env: Rc<Env>,
    options: QuotaCacheOptions,
    scope_key: RefCell<ScopeKey>,
    unified_generation: RefCell<String>,
    cached: RefCell<Option<Cached>>,
    owned_reads: Rc<RefCell<Vec<Rc<ReadEntry>>>>,
}

/// What a login looks like, before it is digested.
struct Login {
    material: Value,
    identity: Option<Value>,
    auth_mode: &'static str,
    verifiable: bool,
    unified: bool,
}

fn missing_as_empty(value: Option<&str>) -> &str {
    value.unwrap_or("")
}

fn set(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.is_empty())
}

fn text_of<'a>(object: Option<&'a Value>, key: &str) -> Option<&'a str> {
    object?.str_prop(key).filter(|value| !value.is_empty())
}

impl AdapterQuotaCache {
    /// `engine` is Codex, Claude, Antigravity or Kimi.
    pub fn new(engine: Engine, executable: impl Into<String>, env: impl Into<Rc<Env>>, options: QuotaCacheOptions) -> Self {
        let scope_key = match options.config_path.as_deref().filter(|path| !path.is_empty()) {
            Some(path) => load_or_create_scope_key(path),
            None => ScopeKey { key: options.proof_key.clone(), persisted: true },
        };
        Self {
            engine,
            executable: executable.into(),
            env: env.into(),
            options,
            scope_key: RefCell::new(scope_key),
            unified_generation: RefCell::new(hash::random_hex(16)),
            cached: RefCell::default(),
            owned_reads: Rc::default(),
        }
    }

    pub fn engine(&self) -> Engine {
        self.engine
    }

    pub fn proof_key(&self) -> &[u8] {
        &self.options.proof_key
    }

    fn digest(&self, value: &Value) -> String {
        hash::hmac_sha256_hex(&self.scope_key.borrow().key, json::stringify(value))
    }

    fn env(&self, key: &str) -> Option<&str> {
        read_platform_env(&self.env, key, self.options.platform)
    }

    fn engine_home(&self, home: &str) -> String {
        let configured = |key: &str| self.env(key).map(trim).filter(|value| !value.is_empty());
        let (configured, own): (_, &[&str]) = match self.engine {
            Engine::Codex => (configured("CODEX_HOME"), &[".codex"]),
            Engine::Claude => (configured("CLAUDE_CONFIG_DIR"), &[".claude"]),
            Engine::Kimi => (self.env("KIMI_CODE_HOME").filter(|value| !value.is_empty()), &[".kimi-code"]),
            _ => (None, &[".gemini", "antigravity-cli"]),
        };
        configured.map_or_else(|| HOST.join(&[&[home], own].concat()), str::to_owned)
    }

    pub fn capture(&self, worker_generation: &str) -> AdapterQuotaScope {
        if !self.scope_key.borrow().persisted
            && let Some(path) = self.options.config_path.as_deref()
        {
            let retry = load_or_create_scope_key(path);
            if retry.persisted {
                *self.scope_key.borrow_mut() = retry;
            }
        }
        let home = resolve_platform_home(&self.env, self.options.platform);
        let engine_home = self.engine_home(&home);
        let mut auth_mode = "unknown";
        let login = match self.engine {
            Engine::Codex => self.codex_login(&engine_home, &mut auth_mode),
            Engine::Claude => self.claude_login(&engine_home, &mut auth_mode),
            Engine::Kimi => self.kimi_login(&home, &engine_home, &mut auth_mode),
            _ => self.antigravity_login(&home, &engine_home, &mut auth_mode),
        }
        // A failed identity read invalidates the cache; it is never the same as
        // an empty identity.
        .unwrap_or_else(|_| Login {
            material: json!([self.executable, engine_home, "unverifiable"]),
            identity: None,
            auth_mode,
            verifiable: false,
            unified: false,
        });
        let credential_revision = self.digest(&login.material);
        let revision = if login.unified {
            let generation = self.unified_generation.borrow();
            format!("{ANTIGRAVITY_UNIFIED_QUOTA_REVISION_PREFIX}{}", self.digest(&json!([credential_revision, worker_generation, *generation])))
        } else {
            self.digest(&json!([credential_revision, worker_generation]))
        };
        AdapterQuotaScope {
            account_identity: login.identity.as_ref().map_or_else(|| credential_revision.clone(), |identity| self.digest(identity)),
            credential_revision,
            revision,
            verifiable: login.verifiable && self.scope_key.borrow().persisted,
            auth_mode: login.auth_mode,
            antigravity_unified: login.unified,
        }
    }

    /// The Bot's own config.json.
    fn configured(&self) -> Known<String> {
        self.options.config_path.as_deref().filter(|path| !path.is_empty()).map_or_else(|| Ok(String::new()), read_bounded)
    }

    /// A file of the workspace.
    fn project(&self, parts: [&str; 2]) -> Known<String> {
        let cwd = self.options.cwd.as_deref().filter(|cwd| !cwd.is_empty());
        cwd.map_or_else(|| Ok(String::new()), |cwd| read_bounded(&HOST.join(&[cwd, parts[0], parts[1]])))
    }

    fn codex_login(&self, engine_home: &str, auth_mode: &mut &'static str) -> Known<Login> {
        let configured = self.configured()?;
        let auth_text = read_bounded(&HOST.join(&[engine_home, "auth.json"]))?;
        let config = read_bounded(&HOST.join(&[engine_home, "config.toml"]))?;
        let project = self.project([".codex", "config.toml"])?;
        let account = json_record(&auth_text)?;
        let tokens = account.get("tokens");
        let env = env_material(&self.env, &["OPENAI_", "CODEX_", "CHATGPT_"], self.options.platform);
        *auth_mode = if text_of(tokens, "access_token").is_some() {
            "subscription"
        } else if set(self.env("OPENAI_API_KEY")) || account.get("OPENAI_API_KEY").is_some_and(ValueExt::truthy) {
            "api_key"
        } else {
            "unknown"
        };
        // Keyring/auto, includes and external auth helpers are not proven by an
        // auth.json file next to them.
        let (home_config, project_config) = (codex_credential_config(&config), codex_credential_config(&project));
        let opaque = home_config.opaque
            || project_config.opaque
            || re!(r#"cli_auth_credentials_store\s*=\s*["'](?:keyring|auto)["']|(?:auth_command|credential_helper|include)\s*="#).test(&configured);
        let verifiable = !opaque && *auth_mode != "unknown";
        // The account, not the bytes: Codex rewrites auth.json on every token
        // refresh, and other tools rewrite config.toml. The full credential
        // fence stays when a login or its source cannot be identified.
        let account = text_of(tokens, "account_id").zip(codex_token_subject(tokens.and_then(|tokens| tokens.get("id_token"))));
        let identity = account.filter(|_| verifiable && *auth_mode == "subscription").map(|(account_id, subject)| {
            let lines: Vec<&str> = re!(r"\r?\n").split(&configured).into_iter().filter(|line| is_codex_credential_line(line)).map(trim).collect();
            json!([self.executable, engine_home, *auth_mode, account_id, subject, lines, home_config.entries, project_config.entries, env])
        });
        let material = json!([self.executable, engine_home, configured, config, project, auth_text, env]);
        Ok(Login { material, identity, auth_mode, verifiable, unified: false })
    }

    fn claude_login(&self, engine_home: &str, auth_mode: &mut &'static str) -> Known<Login> {
        let configured = self.configured()?;
        let auth_text = read_bounded(&HOST.join(&[engine_home, ".credentials.json"]))?;
        let settings = read_bounded(&HOST.join(&[engine_home, "settings.json"]))?;
        let project = self.project([".claude", "settings.json"])? + &self.project([".claude", "settings.local.json"])?;
        let account = json_record(&auth_text)?;
        let env = env_material(&self.env, &["ANTHROPIC_", "CLAUDE_", "AWS_", "GOOGLE_", "AZURE_"], self.options.platform);
        let cloud = ["CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY"].iter().any(|key| self.env(key) == Some("1"));
        let api_key = set(self.env("ANTHROPIC_API_KEY")) || set(self.env("ANTHROPIC_AUTH_TOKEN"));
        let oauth_env = set(self.env("CLAUDE_CODE_OAUTH_TOKEN"));
        *auth_mode = if cloud {
            "other"
        } else if api_key {
            "api_key"
        } else if oauth_env || text_of(account.get("claudeAiOauth"), "accessToken").is_some() {
            "subscription"
        } else {
            "unknown"
        };
        let opaque = re!(r#""apiKeyHelper"\s*:|"ANTHROPIC_|"CLAUDE_CODE_OAUTH_TOKEN"\s*:"#).test(&format!("{settings}\n{project}"));
        // The macOS CLI may prefer the Keychain over the plain file. Only an
        // explicit token in the environment proves that source here.
        let proven = self.options.platform != Platform::Darwin || oauth_env || api_key || cloud;
        let material = json!([self.executable, engine_home, configured, settings, project, auth_text, env]);
        Ok(Login { material, identity: None, auth_mode, verifiable: !opaque && *auth_mode != "unknown" && proven, unified: false })
    }

    /// Never reads or copies Kimi's credential bytes; login and config changes
    /// show in file metadata only. Any error but a missing file fails closed.
    fn kimi_login(&self, home: &str, engine_home: &str, auth_mode: &mut &'static str) -> Known<Login> {
        let configured = self.configured()?;
        let legacy_home = HOST.join(&[home, ".kimi"]);
        let (mut dirs, mut files, mut has_credentials) = (Vec::new(), Vec::new(), false);
        for base in [engine_home, &legacy_home] {
            for name in ["credentials", "oauth"] {
                let dir = fingerprint_kimi_dir(&HOST.join(&[base, name]), 0)?;
                has_credentials |= dir.file_count > 0;
                dirs.push(dir.json());
            }
        }
        for base in [engine_home, &legacy_home] {
            for name in ["config.toml", "region", "credentials.json", "oauth.json"] {
                let metadata = stat_metadata(&HOST.join(&[base, name]))?;
                has_credentials |= name.ends_with(".json") && metadata != "missing";
                files.push(metadata);
            }
        }
        let has_api_key = set(self.env("KIMI_API_KEY"));
        let flag = |key: &str| missing_as_empty(self.env(key));
        let env_flags = json!([
            has_api_key,
            flag("KIMI_CODE_HOME"),
            flag("KIMI_BASE_URL"),
            flag("KIMI_CODE_BASE_URL"),
            flag("KIMI_CODE_OAUTH_HOST"),
            flag("KIMI_OAUTH_HOST"),
            flag("KIMI_CODE_REGION"),
            flag("KIMI_REGION"),
        ]);
        // Only the engine named in config.json concerns Kimi's login; editing
        // unrelated Bot settings must not drop a saved reading (#329).
        let record = json_record(&configured)?;
        let bot_engine = record.get("engine").and_then(Value::as_str);
        *auth_mode = if has_api_key && !has_credentials { "api_key" } else { "subscription" };
        let material = json!([self.executable, engine_home, missing_as_empty(bot_engine), dirs, files, env_flags]);
        Ok(Login { material, identity: None, auth_mode, verifiable: true, unified: false })
    }

    fn antigravity_login(&self, home: &str, engine_home: &str, auth_mode: &mut &'static str) -> Known<Login> {
        let configured = self.configured()?;
        let windows = self.options.platform.is_windows();
        let gemini_home = HOST.join(&[home, ".gemini"]);
        let settings = stat_metadata(&HOST.join(&[engine_home, "settings.json"]))?;
        // agy also creates empty markers. This identifies the storage scheme;
        // only the CLI can say whether the current session is signed in.
        let unified = match self.options.platform {
            Platform::Win32 => existing(FileTimes::lstat(&HOST.join(&[&gemini_home, "antigravity-unified-session"])))?,
            Platform::Linux => linux_unified_marker(engine_home)?,
            _ => None,
        };
        if unified.is_some_and(|marker| !marker.is_file) {
            return Err(Unverifiable);
        }
        let onboarding_text = if unified.is_some() { String::new() } else { read_bounded(&HOST.join(&[engine_home, "cache", "onboarding.json"]))? };
        let onboarding = json_record(&onboarding_text)?;
        // Legacy installs can lack onboarding state. File metadata serves as the
        // sign-in hint and invalidates the cache; no credential file is opened.
        let legacy = existing(FileTimes::stat(&HOST.join(&[&gemini_home, "oauth_creds.json"])))?;
        let google_accounts = stat_metadata(&HOST.join(&[&gemini_home, "google_accounts.json"]))?;
        let mut env_names: Vec<String> = self
            .env
            .iter()
            .map(|(name, _)| if windows { name.to_uppercase() } else { name.to_owned() })
            .filter(|name| ["GEMINI_", "GOOGLE_", "ANTIGRAVITY_", "AGY_", "CLOUDSDK_"].iter().any(|prefix| name.starts_with(prefix)))
            .collect();
        env_names.sort_by(|a, b| compare_code_units(a, b));
        let onboarded = ["onboardingComplete", "consumerOnboardingComplete", "enterpriseOnboardingComplete"]
            .iter()
            .any(|key| onboarding.get(*key) == Some(&Value::Bool(true)));
        let signed_in = unified.is_none() && (onboarded || legacy.is_some_and(|file| file.is_file && file.size > 0));
        let (api_key, adc) = (self.env("GEMINI_API_KEY"), self.env("GOOGLE_APPLICATION_CREDENTIALS"));
        *auth_mode = if signed_in {
            "subscription"
        } else if set(api_key) {
            "api_key"
        } else if set(adc) {
            "adc"
        } else if unified.is_some() {
            "subscription"
        } else {
            "unknown"
        };
        // The revision stays tied to the configured API key or ADC file in
        // those modes. ADC is a path; the credential file stays unopened.
        let mode_revision = match *auth_mode {
            "api_key" => Some(self.digest(&json!(api_key))),
            "adc" => adc.map(str::to_owned),
            _ => None,
        };
        let legacy = legacy.as_ref().map_or_else(|| "missing".to_owned(), format_stat);
        let mut material =
            json!([self.executable, engine_home, configured, settings, onboarding_text, legacy, google_accounts, env_names, *auth_mode, mode_revision]);
        if let Some(marker) = &unified {
            material = json!([material, format_stat(marker), executable_signature(&self.executable, &self.env)]);
        }
        Ok(Login { material, identity: None, auth_mode, verifiable: true, unified: unified.is_some() && *auth_mode == "subscription" })
    }

    pub fn invalidate_unified_antigravity(&self) {
        self.invalidate();
        *self.unified_generation.borrow_mut() = hash::random_hex(16);
    }

    /// The answer that needs no reading, or `None` when the engine should be
    /// asked.
    pub fn response(&self, scope: &AdapterQuotaScope, options: &QuotaOptions) -> Option<QuotaResult> {
        if options.signal.as_ref().is_some_and(tb_js::AbortSignal::is_aborted) {
            return Some(self.failure(scope, "cancelled"));
        }
        let without_cache = |reason: QuotaReason| {
            self.invalidate();
            Some(self.failure(scope, reason))
        };
        if options.expected_revision.as_deref().is_some_and(|expected| !expected.is_empty() && expected != scope.revision) {
            return without_cache("auth_changed");
        }
        if !scope.verifiable {
            // Codex's public account/read can still answer one explicit read: it
            // says "not signed in" itself, and the identity check before and
            // after binds that reading to one account. Antigravity is left out
            // on purpose: `agy -p /usage` opens a browser sign-in when signed
            // out. `store` never keeps such a reading.
            if self.engine == Engine::Codex && options.refresh {
                self.invalidate();
                return None;
            }
            return without_cache("scope_unverifiable");
        }
        if self.engine == Engine::Antigravity && scope.auth_mode == "unknown" {
            return without_cache("login_required");
        }
        if scope.auth_mode != "subscription" {
            return without_cache("mode_not_supported");
        }
        let mut cached = self.cached.borrow_mut();
        if cached.as_ref().is_some_and(|cached| cached.result.revision != scope.revision) {
            *cached = None;
        }
        let age_of = |snapshot: &Value, key: &str| Some(time::now_ms() - time::parse(text_of(Some(snapshot), key)?)?);
        if options.refresh && matches!(self.engine, Engine::Codex | Engine::Antigravity | Engine::Kimi) {
            // `agy` may open a browser sign-in each time it is asked while
            // signed out. Once it has said so, it is not started again for the
            // same login until this long has passed.
            let known = cached.as_ref().filter(|cached| {
                let snapshot = &cached.result.snapshot;
                self.engine == Engine::Antigravity
                    && snapshot.str_prop("state") == Some("login_required")
                    && age_of(snapshot, "lastAttemptAt").is_some_and(|age| age < ANTIGRAVITY_SIGN_IN_RETRY_MS)
            });
            return known.map(|cached| cached.result.clone());
        }
        let Some(cached) = cached.as_ref() else {
            return Some(self.failure(scope, if self.engine == Engine::Claude { "no_passive_event" } else { "not_loaded" }));
        };
        let mut result = cached.result.clone();
        if age_of(&result.snapshot, "observedAt").is_some_and(|age| age >= QUOTA_TTL_MS) {
            result.snapshot["state"] = json!("stale");
        }
        if options.account_proof_key.is_some() && cached.proof_key != options.account_proof_key {
            result.proof = None;
        }
        Some(result)
    }

    pub fn store(&self, scope: &AdapterQuotaScope, snapshot: Value, proof: Option<Value>, proof_key: Option<&[u8]>) -> QuotaResult {
        let revision = scope.revision.clone();
        // One use only: no cache and no account proof for a credential source
        // this Host cannot verify. The reply must then identify the account
        // itself, with a stable user id and the billed account id (both optional
        // upstream). Type, plan or email alone cannot separate two accounts.
        // "Not signed in", API-key and error answers carry no account values and
        // pass unchanged.
        if !scope.verifiable {
            self.invalidate();
            let filled = |key: &str| snapshot.arr_prop(key).is_some_and(|items| !items.is_empty());
            let carries_values =
                snapshot.get("observedAt").is_some() || filled("pools") || filled("constraints") || snapshot.str_prop("availability") != Some("unknown");
            return if carries_values && proof.is_none() { self.failure(scope, "scope_unverifiable") } else { QuotaResult { revision, snapshot, proof: None } };
        }
        let mut cached = self.cached.borrow_mut();
        let failed = matches!(snapshot.str_prop("state"), Some("unavailable" | "offline"));
        let same =
            cached.as_mut().filter(|cached| failed && cached.result.revision == revision && text_of(Some(&cached.result.snapshot), "observedAt").is_some());
        if let Some(same) = same {
            if let Some(kept) = same.result.snapshot.as_object_mut() {
                kept.insert("state".to_owned(), json!("stale"));
                for key in ["reason", "lastAttemptAt"] {
                    match snapshot.get(key) {
                        Some(value) => kept.insert(key.to_owned(), value.clone()),
                        None => kept.shift_remove(key),
                    };
                }
            }
            return same.result.clone();
        }
        let proof_key = proof_key.filter(|_| proof.is_some()).map(<[u8]>::to_vec);
        let result = QuotaResult { revision, snapshot, proof };
        *cached = Some(Cached { result: result.clone(), proof_key });
        result
    }

    pub fn failure(&self, scope: &AdapterQuotaScope, reason: QuotaReason) -> QuotaResult {
        QuotaResult { revision: scope.revision.clone(), snapshot: unavailable_quota(self.engine, reason, time::now_ms(), scope.auth_mode), proof: None }
    }

    pub fn invalidate(&self) {
        *self.cached.borrow_mut() = None;
    }

    /// Registers a read that starts a process of its own, or `None` while
    /// another one is not finished. In the original each of the Codex, Kimi and
    /// Antigravity readers keeps such a list per cache.
    pub fn begin_owned_read(&self) -> Option<OwnedRead> {
        let mut reads = self.owned_reads.borrow_mut();
        if !reads.is_empty() {
            return None;
        }
        let entry = Rc::new(ReadEntry { abort: AbortController::new(), closed: Deferred::new() });
        reads.push(entry.clone());
        Some(OwnedRead { entry, reads: Rc::downgrade(&self.owned_reads) })
    }

    /// Aborts them and waits until their processes have ended, at most 2 s.
    pub async fn cancel_owned_reads(&self) -> Res {
        let reads = self.owned_reads.borrow().clone();
        if reads.is_empty() {
            return Ok(());
        }
        for read in &reads {
            read.abort.abort();
        }
        let closed = async {
            for read in &reads {
                let _ = read.closed.promise().await;
            }
        };
        tokio::select! {
            biased;
            () = closed => Ok(()),
            () = time::sleep(OWNED_READ_CLOSE_MS) => bail!("quota_process_close_timeout"),
        }
    }
}
