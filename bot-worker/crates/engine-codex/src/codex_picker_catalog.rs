//! The model list of the settings page, as the user's own Codex CLI reports it
//! for the account it is signed in with.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::rc::Rc;

use indexmap::IndexMap;
use tb_engine_api::Engine;
use tb_engine_kit::engine_process::resolve_engine_executable;
use tb_engine_kit::{Env, Platform};
use tb_js::json::{ValueExt, stringify};
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{Promise, Res, Value, fs, hash, json, path, schema, time, z};
use tb_protocol::model::model_choice_schema;
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::json_store::JsonStore;

use crate::name_watch::{NameWatch, Targets, file_version};
use crate::read_config_for_execution;
use tb_config::cli_model_discovery::{DiscoveryEngine, discover_codex, model_discovery_enabled};
use tb_config::config::resolve_default_codex_executable;
use tb_config::model_catalog::discovered_choices_for_models;
use tb_config::model_choice::ModelChoice;
use tb_config::model_settings::CodexPickerCatalogRead;
use tb_engine_kit::adapter_account_quota::{AdapterQuotaCache, QuotaCacheOptions, codex_catalog_credential_layers, read_platform_env, resolve_platform_home};

const FRESH_MS: i64 = 5 * 60_000;
const MAX_AGE_MS: i64 = 24 * 60 * 60_000;
const RETRY_MS: i64 = 15_000;
const SESSION_FRESH_MS: i64 = 5_000;
const CHECK_DELAY_MS: u64 = 75;
const SESSION_CATALOGS_MAX: usize = 8;

schema! {
    fn saved_schema() = z::object([
        ("scope", z::string().regex("^[a-f0-9]{64}$", "")),
        ("revision", z::uuid()),
        ("readAt", z::number().int().nonnegative()),
        ("choices", z::array(model_choice_schema()).min(2).max(513)),
    ]);
}

struct SavedCatalog {
    scope: String,
    revision: String,
    read_at: i64,
    choices: Vec<Value>,
}

impl SavedCatalog {
    fn read(value: &Value) -> Option<Rc<Self>> {
        Some(Rc::new(Self {
            scope: value.str_prop("scope")?.to_owned(),
            revision: value.str_prop("revision")?.to_owned(),
            read_at: value.f64_prop("readAt")? as i64,
            choices: value.arr_prop("choices")?.clone(),
        }))
    }

    fn is_same(&self, other: &Self) -> bool {
        self.revision == other.revision && self.read_at == other.read_at
    }

    fn age(&self) -> i64 {
        time::now_ms() - self.read_at
    }
}

#[derive(Clone, Debug, Default)]
pub struct CatalogRequest {
    pub refresh: bool,
    pub write: bool,
    pub view: Option<String>,
}

struct CatalogContext {
    scope: String,
    cwd: String,
    files: Vec<String>,
    env: Env,
    reusable: bool,
    max_age: i64,
    fresh: i64,
}

/// Whose catalog it is, and under which circumstances it was asked for.
struct Subject {
    owner: String,
    view: Option<String>,
    context: CatalogContext,
}

struct Watched {
    owner: String,
    view: Option<String>,
    catalog: Rc<SavedCatalog>,
    max_age: i64,
    rebind: Cell<bool>,
}

struct Inner {
    state_dir: String,
    file: String,
    store: JsonStore<Value>,
    key: Vec<u8>,
    env: Box<dyn Fn() -> Env>,
    invalidate: Box<dyn Fn()>,
    pending: RefCell<HashMap<String, Promise<Option<Rc<SavedCatalog>>>>>,
    session_catalogs: RefCell<IndexMap<String, Rc<SavedCatalog>>>,
    /// `(scope, until)`
    failed: RefCell<Option<(String, i64)>>,
    watched: RefCell<Option<Rc<Watched>>>,
    watch: RefCell<Option<NameWatch>>,
    expiry: RefCell<Option<Timer>>,
    check: RefCell<Option<Timer>>,
    stopped: Cell<bool>,
}

/// Clones are the same catalog.
#[derive(Clone)]
pub struct CodexPickerCatalog(Rc<Inner>);

/// The nearest existing directory above `file`, and the name in it that leads
/// to the file.
fn watch_target(file: &str) -> Option<(String, String)> {
    let mut file = file.to_owned();
    loop {
        let directory = path::dirname(&file);
        if directory == file {
            return None;
        }
        match std::fs::metadata(&directory) {
            Ok(info) if info.is_dir() => return Some((directory, path::basename(&file).to_owned())),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        file = directory;
    }
}

fn watch_targets(files: &[String]) -> Targets {
    let mut targets = Targets::new();
    let mut add = |file: &str| {
        if let Some((directory, name)) = watch_target(file) {
            targets.entry(directory).or_default().insert(name);
        }
    };
    for file in files {
        add(file);
        // A missing file is seen by the watch on its directory.
        if let Some(target) = std::fs::canonicalize(file).ok().map(path::plain).and_then(|target| target.into_os_string().into_string().ok())
            && target != *file
        {
            add(&target);
        }
    }
    targets
}

impl CodexPickerCatalog {
    pub fn new(state_dir: &str, secret: &str, env: impl Fn() -> Env + 'static, invalidate: impl Fn() + 'static) -> Self {
        let file = path::join(&[state_dir, "codex-picker-catalog.json"]);
        Self(Rc::new(Inner {
            state_dir: state_dir.to_owned(),
            store: JsonStore::new(file.clone(), |value| saved_schema().parse(&value)),
            file,
            key: hash::hmac_sha256(secret.as_bytes(), "codex-picker-catalog.v3"),
            env: Box::new(env),
            invalidate: Box::new(invalidate),
            pending: RefCell::default(),
            session_catalogs: RefCell::default(),
            failed: RefCell::default(),
            watched: RefCell::default(),
            watch: RefCell::default(),
            expiry: RefCell::default(),
            check: RefCell::default(),
            stopped: Cell::new(false),
        }))
    }

    async fn context(&self, owner: &str, view: Option<&str>) -> Option<CatalogContext> {
        if self.0.stopped.get() {
            return None;
        }
        let view = view.filter(|view| !view.is_empty());
        let bot_config = path::join(&[&self.0.state_dir, "config.json"]);
        let config = read_config_for_execution(&bot_config, None).await.ok()?;
        if config.str_prop("engine").is_some_and(|engine| engine != "codex") {
            return None;
        }
        let workspace = config.str_prop("workspacePath").or_else(|| config.prop("resume")?.str_prop("workspacePath"));
        let cwd = workspace.map_or_else(|| path::resolve(&[&self.0.state_dir, "workspace"]), |workspace| path::resolve(&[workspace]));
        let env = (self.0.env)();
        let executable = resolve_engine_executable(&resolve_default_codex_executable(&env), &env, Platform::current())?;
        let options = QuotaCacheOptions { cwd: Some(cwd.clone()), proof_key: self.0.key.clone(), ..QuotaCacheOptions::default() };
        let authority = AdapterQuotaCache::new(Engine::Codex, &*executable, env.clone(), options).capture("catalog");
        let configured_home = read_platform_env(&env, "CODEX_HOME", Platform::current()).map(trim).filter(|home| !home.is_empty());
        let home = configured_home.map_or_else(|| path::resolve(&[&resolve_platform_home(&env, Platform::current()), ".codex"]), |home| path::resolve(&[home]));
        let mut layers = vec![path::join(&[&home, "config.toml"]), path::join(&[&home, "requirements.toml"])];
        let mut directory = cwd.clone();
        loop {
            layers.push(path::join(&[&directory, ".codex", "config.toml"]));
            let parent = path::dirname(&directory);
            if parent == directory {
                break;
            }
            directory = parent;
        }
        let credentials = codex_catalog_credential_layers(&layers, &env);
        let reusable = authority.verifiable && credentials.reusable;
        if !reusable && view.is_none() {
            return None;
        }
        let versions: Vec<Value> =
            credentials.catalogs.iter().map(|file| json!([file, file_version(file).unwrap_or_else(|_| "unreadable".to_owned())])).collect();
        let mut identity = vec![
            json!(owner),
            json!(cwd),
            json!(home),
            json!(authority.credential_revision),
            json!(executable),
            json!(file_version(&executable).ok()?),
            json!(credentials.material),
            json!(versions),
        ];
        if !reusable {
            identity.push(json!(view));
        }
        let mut files = vec![bot_config, path::join(&[&home, "auth.json"]), executable.clone()];
        files.extend(layers);
        files.extend(credentials.catalogs);
        let mut env = env;
        env.set("CODEX_EXECUTABLE", &executable);
        Some(CatalogContext {
            scope: hash::hmac_sha256_hex(&self.0.key, stringify(&Value::Array(identity))),
            cwd,
            files,
            env,
            reusable,
            max_age: if reusable { MAX_AGE_MS } else { FRESH_MS },
            fresh: if reusable { FRESH_MS } else { SESSION_FRESH_MS },
        })
    }

    async fn is_same_scope(&self, subject: &Subject) -> bool {
        self.context(&subject.owner, subject.view.as_deref()).await.is_some_and(|context| context.scope == subject.context.scope)
    }

    fn is_watched(&self, observed: &Rc<Watched>) -> bool {
        self.0.watched.borrow().as_ref().is_some_and(|watched| Rc::ptr_eq(watched, observed))
    }

    fn watch_scope(&self, owner: &str, view: Option<&str>, catalog: &Rc<SavedCatalog>, context: &CatalogContext) {
        let is_known = |watched: &Rc<Watched>| watched.owner == owner && watched.view.as_deref() == view && watched.catalog.is_same(catalog);
        if self.0.watched.borrow().as_ref().is_some_and(is_known) {
            return;
        }
        self.clear_watch();
        let observed = Rc::new(Watched {
            owner: owner.to_owned(),
            view: view.map(str::to_owned),
            catalog: catalog.clone(),
            max_age: context.max_age,
            rebind: Cell::new(false),
        });
        *self.0.watched.borrow_mut() = Some(observed.clone());
        let check = {
            let (this, observed) = (Rc::downgrade(&self.0), observed.clone());
            move |renamed| {
                if let Some(this) = this.upgrade() {
                    Self(this).queue_check(&observed, renamed);
                }
            }
        };
        *self.0.watch.borrow_mut() = Some(NameWatch::start(&watch_targets(&context.files), check.clone()));
        let left = (catalog.read_at + context.max_age - time::now_ms()).max(0);
        *self.0.expiry.borrow_mut() = Some(set_timeout(left as u64, move || check(false)));
        // Changes between the verified read and watch registration must still be seen.
        self.queue_check(&observed, false);
    }

    fn queue_check(&self, observed: &Rc<Watched>, renamed: bool) {
        if !self.is_watched(observed) {
            return;
        }
        observed.rebind.set(observed.rebind.get() || renamed);
        if self.0.check.borrow().is_some() {
            return;
        }
        let (this, observed) = (self.clone(), observed.clone());
        let timer = set_timeout(CHECK_DELAY_MS, move || {
            let own_timer = this.0.check.borrow_mut().take();
            let (update_watch, checking) = (observed.rebind.replace(false), this.clone());
            tb_js::spawn(async move { checking.check(&observed, update_watch).await });
            drop(own_timer);
        });
        *self.0.check.borrow_mut() = Some(timer);
    }

    async fn check(&self, observed: &Rc<Watched>, update_watch: bool) {
        let context = self.context(&observed.owner, observed.view.as_deref()).await;
        if !self.is_watched(observed) {
            return;
        }
        if let Some(context) = context.filter(|context| context.scope == observed.catalog.scope && observed.catalog.age() < observed.max_age) {
            if update_watch {
                self.clear_watch();
                self.watch_scope(&observed.owner, observed.view.as_deref(), &observed.catalog, &context);
            }
            return;
        }
        self.clear_watch();
        (self.0.invalidate)();
    }

    fn clear_watch(&self) {
        let inner = &self.0;
        let timers = (inner.check.borrow_mut().take(), inner.expiry.borrow_mut().take());
        let watch = inner.watch.borrow_mut().take();
        inner.watched.borrow_mut().take();
        drop((timers, watch));
    }

    pub fn dispose(&self) {
        self.0.stopped.set(true);
        self.clear_watch();
        self.0.session_catalogs.borrow_mut().clear();
    }

    async fn read(&self, context: &CatalogContext) -> Option<Rc<SavedCatalog>> {
        let saved = if context.reusable {
            SavedCatalog::read(&self.0.store.read(Value::Null).await.ok()?)
        } else {
            self.0.session_catalogs.borrow().get(&context.scope).cloned()
        };
        saved.filter(|saved| saved.scope == context.scope && saved.age() < context.max_age)
    }

    async fn remove(&self, context: &CatalogContext, catalog: &Rc<SavedCatalog>) {
        if !context.reusable {
            let mut sessions = self.0.session_catalogs.borrow_mut();
            if sessions.get(&context.scope).is_some_and(|saved| Rc::ptr_eq(saved, catalog)) {
                sessions.shift_remove(&context.scope);
            }
            return;
        }
        let (store, file, catalog) = (self.0.store.clone(), self.0.file.clone(), catalog.clone());
        let work = move || async move {
            let stored = store.read(Value::Null).await.ok().as_ref().and_then(SavedCatalog::read);
            if stored.is_some_and(|stored| stored.is_same(&catalog)) { fs::unlink(&file).await } else { Ok(()) }
        };
        let _ = with_file_mutex(&self.0.file, work, FileMutexOptions::default()).await;
    }

    pub async fn get(&self, owner: &str, request: CatalogRequest) -> Option<CodexPickerCatalogRead> {
        let context = self.context(owner, request.view.as_deref()).await?;
        let subject = Rc::new(Subject { owner: owner.to_owned(), view: request.view, context });
        let context = &subject.context;
        let mut catalog = self.read(context).await;
        // A session-local receipt can never authorize a write by a different view.
        // Recheck opaque credentials natively before using a receipt to save.
        if request.write && catalog.is_none() {
            return None;
        }
        let is_stale = catalog.as_ref().is_none_or(|catalog| catalog.age() >= context.fresh);
        if (request.write && !context.reusable) || (request.refresh && is_stale) {
            catalog = self.refresh(&subject, catalog).await.ok().flatten();
        }
        let catalog = catalog?;
        if !self.is_same_scope(&subject).await {
            return None;
        }
        self.watch_scope(owner, subject.view.as_deref().filter(|_| !context.reusable), &catalog, context);
        let needs_refresh = catalog.age() >= context.fresh;
        let (this, checked, revision) = (self.clone(), subject.clone(), catalog.revision.clone());
        let current = Rc::new(move || -> LocalFuture<'static, Res<bool>> {
            let (this, subject, revision) = (this.clone(), checked.clone(), revision.clone());
            Box::pin(async move {
                let saved = this.read(&subject.context).await;
                Ok(saved.is_some_and(|saved| saved.revision == revision) && this.is_same_scope(&subject).await)
            })
        });
        Some(CodexPickerCatalogRead {
            choices: catalog.choices.iter().map(ModelChoice::from_value).collect(),
            revision: catalog.revision.clone(),
            needs_refresh,
            current,
        })
    }

    fn refresh(&self, subject: &Rc<Subject>, previous: Option<Rc<SavedCatalog>>) -> Promise<Option<Rc<SavedCatalog>>> {
        let scope = subject.context.scope.clone();
        let pending = self.0.pending.borrow().get(&scope).cloned();
        if let Some(pending) = pending {
            return pending;
        }
        if self.0.failed.borrow().as_ref().is_some_and(|(failed, until)| *failed == scope && time::now_ms() < *until) {
            return Promise::resolved(None);
        }
        let (this, subject, own_scope) = (self.clone(), subject.clone(), scope.clone());
        let result = Promise::start(async move {
            let snapshot = this.list(&subject, previous).await.ok().flatten();
            this.0.pending.borrow_mut().remove(&own_scope);
            *this.0.failed.borrow_mut() = if snapshot.is_some() { None } else { Some((own_scope, time::now_ms() + RETRY_MS)) };
            Ok(snapshot)
        });
        if !result.is_settled() {
            self.0.pending.borrow_mut().insert(scope, result.clone());
        }
        result
    }

    /// Listing and persistence have separate trust boundaries. A complete
    /// model/list response is what the current CLI reports, even in a scope
    /// where a cross-session credential identity cannot be established.
    async fn list(&self, subject: &Rc<Subject>, previous: Option<Rc<SavedCatalog>>) -> Res<Option<Rc<SavedCatalog>>> {
        let context = &subject.context;
        if !model_discovery_enabled(&context.env) {
            return Ok(None);
        }
        let discovered = discover_codex(&context.env, Some(&context.cwd)).await?;
        if !self.is_same_scope(subject).await {
            return Ok(None);
        }
        if discovered.models.is_empty() {
            if let Some(previous) = previous {
                self.remove(context, &previous).await;
                (self.0.invalidate)();
            }
            return Ok(None);
        }
        let mut choices = vec![json!({ "id": "", "efforts": [""] })];
        choices.extend(discovered_choices_for_models(DiscoveryEngine::Codex, &discovered.models, &context.env).await.iter().map(ModelChoice::to_value));
        let unchanged = previous.as_ref().filter(|previous| previous.choices == choices);
        let revision = unchanged.map_or_else(hash::uuid, |previous| previous.revision.clone());
        let next = saved_schema().parse(&json!({ "scope": context.scope, "revision": revision, "choices": choices, "readAt": time::now_ms() }))?;
        let Some(saved) = SavedCatalog::read(&next) else { return Ok(None) };
        if context.reusable {
            let (this, subject) = (self.clone(), subject.clone());
            let write = move || async move {
                if !this.is_same_scope(&subject).await {
                    return Ok(false);
                }
                this.0.store.write(&next).await?;
                Ok(true)
            };
            if !with_file_mutex(&self.0.file, write, FileMutexOptions::default()).await? {
                return Ok(None);
            }
        } else {
            let mut sessions = self.0.session_catalogs.borrow_mut();
            sessions.shift_remove(&context.scope);
            sessions.insert(context.scope.clone(), saved.clone());
            if sessions.len() > SESSION_CATALOGS_MAX {
                sessions.shift_remove_index(0);
            }
        }
        if previous.is_some_and(|previous| previous.revision != saved.revision) {
            (self.0.invalidate)();
        }
        Ok(Some(saved))
    }
}
