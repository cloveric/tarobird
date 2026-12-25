//! The settings that commands read and change. `tb-config` asks the engine
//! programs for their model lists (`ModelSources`), so the program hands them
//! over once at start; tests hand over a scripted `Settings`.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::{Effort, Engine};
use tb_js::promise::LocalFuture;
use tb_js::{Res, Value, bail};

/// `(id, efforts)` of each model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OmpCatalog {
    pub models: Vec<(String, Vec<String>)>,
    pub default_model: Option<String>,
}

pub trait Settings {
    /// `modelSettings(stateDir, engine, 0, patch)`: `{ ok: true, settings }` or
    /// `{ ok: false, error, detail? }`. So do the next two.
    fn model_settings(&self, state_dir: String, engine: Engine, patch: Option<Value>) -> LocalFuture<'static, Res<Value>>;
    fn effort_settings(&self, state_dir: String, engine: Engine, patch: Option<Value>) -> LocalFuture<'static, Res<Value>>;
    fn speed_settings(&self, state_dir: String, engine: Engine, patch: Option<Value>) -> LocalFuture<'static, Res<Value>>;
    /// `verifyCustomCodexMax(model, effort, process.env, cwd)`
    fn verify_custom_codex_max(&self, model: Option<String>, effort: Effort, cwd: Option<String>) -> LocalFuture<'static, bool>;
    /// `modelEffortChoices("pi", model, await modelCatalog("pi", process.env, cwd))`
    fn pi_efforts(&self, model: String, cwd: String) -> LocalFuture<'static, Res<Vec<String>>>;
    /// `discoverOmpModels(process.env, cwd)`
    fn omp_models(&self, cwd: String) -> LocalFuture<'static, Res<OmpCatalog>>;
}

thread_local! {
    static SETTINGS: RefCell<Option<Rc<dyn Settings>>> = const { RefCell::new(None) };
}

/// Called once by the program (and by tests) before any command runs.
pub fn connect(settings: Rc<dyn Settings>) {
    SETTINGS.set(Some(settings));
}

pub fn settings() -> Res<Rc<dyn Settings>> {
    match SETTINGS.with_borrow(Clone::clone) {
        Some(settings) => Ok(settings),
        None => bail!("The settings of the Bot are not connected"),
    }
}
