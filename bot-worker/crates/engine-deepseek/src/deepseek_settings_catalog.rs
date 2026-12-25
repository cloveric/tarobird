//! `src/runtime/deepseek-settings-catalog.ts`
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use indexmap::IndexMap;
use tb_config::deepseek_config_source::DeepSeekConfigSource;
use tb_config::deepseek_models::{CatalogStatus, DeepSeekCatalogFailure};
use tb_config::instance_config::normalize_model_command_input;
use tb_config::model_catalog::{ModelCatalogOptions, ModelCatalogRead, PreparedDeepSeekCatalog, read_model_catalog};
use tb_config::model_choice::ModelChoice;
use tb_config::model_sources::{ModelSources, StillCurrent};
use tb_engine_api::Engine;
use tb_engine_kit::Env;
use tb_js::json::{Value, ValueExt, parse};
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::timer::set_timeout;
use tb_js::{Promise, Res, bail, fs, hash, path, z};
use tb_protocol::config_file_schema::config_file_schema;

use crate::deepseek_model_discovery::{DEEPSEEK_CATALOG_PASSIVE_DEADLINE_MS, DEEPSEEK_CATALOG_REFRESH_DEADLINE_MS, now, read_deep_seek_catalog};

const READ_TTL_MS: u64 = 30_000;

/// `readModelCatalog("deepseek", …)` asks nobody else.
pub(crate) fn sources() -> ModelSources {
    let other = || Rc::new(|_| Box::pin(async { bail!("not a DeepSeek Harness catalog") }) as LocalFuture<'static, _>);
    ModelSources { pi: other(), omp: other(), deepseek: Rc::new(|query| Box::pin(read_deep_seek_catalog(query))) }
}

fn timed_out() -> ModelCatalogRead {
    ModelCatalogRead {
        choices: vec![ModelChoice::new("", vec![""])],
        status: Some(CatalogStatus::Unavailable),
        answered: false,
        deepseek_source_unavailable: false,
        failure_reason: Some(DeepSeekCatalogFailure::Timeout),
    }
}

tb_js::schema! {
    fn prepare_schema() = z::strict([
        ("refresh", z::boolean()),
        ("short", z::literal(true).optional()),
        ("model", z::string().optional()),
        ("effort", z::string().optional()),
    ]);
}

/// Only the Gateway knows this Bot's executable, environment and profile. Hold a
/// short-lived reference to a discovery result, never trust a client-supplied list.
/// A global change may use the same reference for its get, set and recovery probe.
pub struct DeepSeekSettingsCatalog {
    reads: Rc<RefCell<IndexMap<String, Rc<PreparedDeepSeekCatalog>>>>,
    state_dir: String,
    env: Env,
}

impl DeepSeekSettingsCatalog {
    pub fn new(state_dir: impl Into<String>, env: Env) -> Self {
        Self { reads: Rc::default(), state_dir: state_dir.into(), env }
    }

    /// Reads the catalog and answers the id under which `get` finds it.
    pub async fn prepare(&self, raw: &Value) -> Res<String> {
        let input = prepare_schema().parse(raw)?;
        let config = fs::read_text(path::join(&[&self.state_dir, "config.json"])).await?;
        let config = config_file_schema().parse(&parse(&config)?)?;
        let own = config.str_prop("workspacePath").or_else(|| config.prop("resume")?.str_prop("workspacePath"));
        let workspace = own.map_or_else(|| path::join(&[&self.state_dir, "workspace"]), str::to_owned);
        let source = DeepSeekConfigSource::from_config(config.prop("deepseekConfigSource")).unwrap_or_default();
        let model = config.str_prop("model").map_or("", trim);
        let fresh = input.bool_prop("refresh") == Some(true)
            || input.str_prop("model").is_some_and(|asked| normalize_model_command_input(Some(Engine::Deepseek), asked) != model)
            || input.str_prop("effort").is_some_and(|asked| asked != config.str_prop("effort").unwrap_or_default());
        let short = input.prop("short").is_some();

        let check: Rc<RefCell<Option<StillCurrent>>> = Rc::default();
        let found = check.clone();
        let options = ModelCatalogOptions {
            interactive_deepseek: !short,
            deepseek_config_source: Some(source),
            on_deepseek_read: Some(Rc::new(move |check| drop(found.replace(Some(check))))),
            ..ModelCatalogOptions::default()
        };
        let (env, cwd) = (self.env.clone(), workspace.clone());
        let reading = Promise::start(async move { read_model_catalog(&sources(), Engine::Deepseek, &env, Some(&cwd), fresh, options).await });
        // A short read may join another caller's cold interactive probe. Bound
        // only this waiter, leaving shared discovery and its cache intact.
        let catalog = if short {
            let limit = if fresh { DEEPSEEK_CATALOG_REFRESH_DEADLINE_MS } else { DEEPSEEK_CATALOG_PASSIVE_DEADLINE_MS };
            tokio::time::timeout(Duration::from_millis(limit), reading).await.unwrap_or_else(|_| Ok(timed_out()))?
        } else {
            reading.await?
        };
        let id = hash::uuid();
        let expires = now() + READ_TTL_MS as i64;
        let unavailable = catalog.status == Some(CatalogStatus::Unavailable);
        let current = move |cwd: &str, profile: Option<DeepSeekConfigSource>| -> LocalFuture<'static, Res<bool>> {
            let same = cwd == workspace && profile.unwrap_or_default() == source && now() < expires;
            let check = check.borrow().clone();
            Box::pin(async move {
                Ok(same
                    && (unavailable
                        || match check {
                            Some(check) => check().await.unwrap_or(false),
                            None => false,
                        }))
            })
        };
        let prepared = PreparedDeepSeekCatalog { catalog: Rc::new(catalog), current: Rc::new(current) };
        let old = {
            let mut reads = self.reads.borrow_mut();
            let old = if reads.len() >= 16 { reads.shift_remove_index(0) } else { None };
            reads.insert(id.clone(), Rc::new(prepared));
            old
        };
        drop(old);
        let (reads, over) = (Rc::downgrade(&self.reads), Cell::new(Some(id.clone())));
        set_timeout(READ_TTL_MS, move || {
            let old = reads.upgrade().zip(over.take()).and_then(|(reads, id)| reads.borrow_mut().shift_remove(&id));
            drop(old);
        })
        .forget();
        Ok(id)
    }

    pub fn get(&self, id: &str) -> Option<Rc<PreparedDeepSeekCatalog>> {
        self.reads.borrow().get(id).cloned()
    }
}
