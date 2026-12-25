//! `src/runtime/model-catalog.ts`: the models a Bot can be set to. Left out:
//! `fallbackModelCatalog`, which only the Hub uses.
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::{Effort, Engine};
use tb_engine_kit::env::{Env, Platform};
use tb_engine_kit::model_capabilities::CODEX_MODEL_CHOICES;
use tb_engine_kit::paths::HOST;
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::{Res, Value, obj};

use crate::antigravity_models::{antigravity_effort_choices, discover_antigravity_models};
use crate::cli_model_discovery::{DiscoveredModel, DiscoveryEngine, discover_cli_models};
use crate::config::resolve_default_codex_executable;
use crate::config_text::non_empty;
use crate::custom_catalog_max::{codex_catalog_cwd, codex_catalog_file, declared_codex_max_models, is_custom_codex_max};
use crate::deepseek_config_source::DeepSeekConfigSource;
use crate::deepseek_models::{DeepSeekCatalogFailure, find_deep_seek_model};
use crate::instance_config::{CLAUDE_MODEL_CHOICES, engine_effort_validation_error};
use crate::kimi_models::read_kimi_model_config;
use crate::model_choice::{CatalogStatus, ModelChoice};
use crate::model_sources::{DeepSeekCatalogQuery, ModelSources, StillCurrent};
use crate::omp_model_discovery::discover_omp_models;
use crate::opencode_model_discovery::discover_opencode_models;
use crate::pi_model_discovery::discover_pi_models;

/// The efforts of one model; `""` is its own default.
pub fn model_effort_choices(engine: Engine, model: &str, discovered: &[ModelChoice]) -> Vec<&'static str> {
    match engine {
        Engine::Deepseek => return find_deep_seek_model(discovered, model).map_or_else(|| vec![""], |choice| choice.efforts.clone()),
        Engine::Antigravity => return antigravity_effort_choices(discovered, model),
        Engine::CustomAcp => {}
        _ => {
            if let Some(known) = discovered.iter().find(|choice| choice.id == model) {
                return known.efforts.clone();
            }
        }
    }
    // Native Pi/omp/OpenCode model metadata is authoritative. Unknown models can follow their
    // native default, but must not advertise invented reasoning capabilities.
    if matches!(engine, Engine::Pi | Engine::Omp | Engine::Opencode) {
        return vec![""];
    }
    let offered = |effort: &&Effort| engine_effort_validation_error(engine, Some(**effort), non_empty(Some(model))).is_none();
    std::iter::once("").chain(Effort::ALL.iter().filter(offered).map(|effort| effort.as_str())).collect()
}

/// Both the complete native response and the explicit file must name the
/// same custom model. Never infer intermediate levels or extend a built-in.
pub async fn discovered_choices_for_models(engine: DiscoveryEngine, models: &[DiscoveredModel], env: &Env) -> Vec<ModelChoice> {
    let codex = engine == DiscoveryEngine::Codex;
    let custom = |row: &DiscoveredModel| row.efforts.contains(&"max") && is_custom_codex_max(Some(&row.id), Some("max"));
    let declared = if codex && models.iter().any(custom) { declared_codex_max_models(env).await } else { HashSet::new() };
    let engine = if codex { Engine::Codex } else { Engine::Claude };
    let (mut choices, mut seen) = (Vec::new(), HashSet::new());
    for model in models {
        if model.id.is_empty() || !seen.insert(model.id.as_str()) {
            continue;
        }
        let mut efforts = model_effort_choices(engine, &model.id, &[]);
        if declared.contains(&model.id) {
            efforts.push("max");
        }
        efforts.retain(|level| level.is_empty() || model.efforts.contains(level));
        choices.push(ModelChoice { label: model.label.clone().filter(|label| !label.is_empty()), ..ModelChoice::new(&*model.id, efforts) });
    }
    choices
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelCatalogRead {
    pub choices: Vec<ModelChoice>,
    pub status: Option<CatalogStatus>,
    /// False when the engine did not answer and the choices are this release's fallback.
    pub answered: bool,
    pub deepseek_source_unavailable: bool,
    pub failure_reason: Option<DeepSeekCatalogFailure>,
}

impl ModelCatalogRead {
    fn new(choices: Vec<ModelChoice>, status: Option<CatalogStatus>, answered: bool) -> Self {
        Self { choices, status, answered, deepseek_source_unavailable: false, failure_reason: None }
    }
    /// A complete list of an engine that names its own default.
    fn listed(default: ModelChoice, models: impl IntoIterator<Item = ModelChoice>, status: CatalogStatus) -> Self {
        Self::new(std::iter::once(default).chain(models).collect(), Some(status), status != CatalogStatus::Unavailable)
    }
    pub fn to_value(&self) -> Value {
        obj! {
            "choices": self.choices, "status" ?: self.status.map(CatalogStatus::as_str), "answered": self.answered,
            "failureReason" ?: self.failure_reason.map(DeepSeekCatalogFailure::as_str),
            "deepseekSourceUnavailable" ?: self.deepseek_source_unavailable.then_some(true),
        }
    }
}

/// `PreparedDeepSeekCatalog` of `src/runtime/deepseek-settings-catalog.ts`: a
/// list that was read a moment ago for this Bot.
#[derive(Clone)]
pub struct PreparedDeepSeekCatalog {
    pub catalog: Rc<ModelCatalogRead>,
    /// Whether it still holds for a workspace and a profile.
    pub current: Rc<dyn Fn(&str, Option<DeepSeekConfigSource>) -> LocalFuture<'static, Res<bool>>>,
}

#[derive(Clone, Default)]
pub struct ModelCatalogOptions {
    pub opencode_models: Vec<String>,
    /// Skip settled results in short-lived discovery caches while joining an
    /// in-progress read. The Hub catalog owns freshness for these requests.
    pub reread: bool,
    /// The caller can wait for interactive DeepSeek discovery, including cold Windows profile preparation.
    pub interactive_deepseek: bool,
    pub on_deepseek_read: Option<Rc<dyn Fn(StillCurrent)>>,
    /// DeepSeek's persistent catalog home. A managed Bot shares its Host's.
    pub deepseek_catalog_home: Option<String>,
    pub deepseek_config_source: Option<DeepSeekConfigSource>,
}

/// The Host directory's DeepSeek catalog home, for the Hub and its Bot processes alike.
pub fn deepseek_catalog_home(host_directory: &str) -> String {
    HOST.join(&[host_directory, "deepseek-catalog"])
}

/// Creation and existing-Bot settings use the same host-owned catalog.
/// `fresh` keeps its DeepSeek meaning (a new read with the longer budget).
pub async fn read_model_catalog(
    sources: &ModelSources,
    engine: Engine,
    env: &Env,
    cwd: Option<&str>,
    fresh: bool,
    options: ModelCatalogOptions,
) -> Res<ModelCatalogRead> {
    let default_efforts = |selected: Option<&ModelChoice>| selected.map_or_else(|| vec![""], |selected| selected.efforts.clone());
    let default_choice = |models: &[ModelChoice], default_model: Option<&str>| {
        let selected = models.iter().find(|model| Some(model.id.as_str()) == default_model);
        ModelChoice {
            label: selected.map(|selected| selected.label.clone().unwrap_or_else(|| selected.id.clone())),
            ..ModelChoice::new("", default_efforts(selected))
        }
    };
    match engine {
        Engine::Deepseek => {
            let host_directory = env.lookup("TAROBOT_HOST_DIR", Platform::current()).map(trim).filter(|directory| !directory.is_empty());
            let query = DeepSeekCatalogQuery {
                env: env.clone(),
                cwd: cwd.map(str::to_owned),
                fresh,
                interactive: options.interactive_deepseek,
                reread: options.reread,
                source: options.deepseek_config_source,
                catalog_home: options.deepseek_catalog_home.or_else(|| host_directory.map(deepseek_catalog_home)),
                on_read: options.on_deepseek_read,
            };
            let result = (sources.deepseek)(query).await?;
            let models: Vec<_> = result.models.iter().map(|model| model.choice()).collect();
            let selected = models.iter().find(|model| Some(&model.id) == result.default_model.as_ref());
            let default = match selected {
                None => ModelChoice::new("", vec![""]),
                Some(selected) => {
                    let (provider, label) = (selected.provider.as_deref().unwrap_or_default(), selected.label.as_deref().unwrap_or_default());
                    ModelChoice { id: String::new(), label: Some(format!("{provider} / {label}")), ..selected.clone() }
                }
            };
            Ok(ModelCatalogRead {
                deepseek_source_unavailable: result.source_unavailable,
                failure_reason: result.failure_reason,
                ..ModelCatalogRead::listed(default, models, result.status)
            })
        }
        Engine::Pi => {
            let result = discover_pi_models(&sources.pi, env, cwd, options.reread).await?;
            Ok(ModelCatalogRead::listed(default_choice(&result.models, result.default_model.as_deref()), result.models.iter().cloned(), result.status))
        }
        Engine::Omp => {
            let result = discover_omp_models(&sources.omp, env, cwd, options.reread, None).await?;
            Ok(ModelCatalogRead::listed(default_choice(&result.models, result.default_model.as_deref()), result.models.iter().cloned(), result.status))
        }
        Engine::Opencode => {
            let result = discover_opencode_models(env, cwd, options.reread, &options.opencode_models).await?;
            Ok(ModelCatalogRead::listed(default_choice(&result.models, result.default_model.as_deref()), result.models.iter().cloned(), result.status))
        }
        Engine::Antigravity => {
            let models = discover_antigravity_models(env, options.reread).await?;
            let status = if models.is_empty() { CatalogStatus::Unavailable } else { CatalogStatus::Ready };
            Ok(ModelCatalogRead::listed(ModelChoice::new("", vec![""]), models, status))
        }
        Engine::Kimi => {
            let config = read_kimi_model_config(env, None).await;
            let current = config.models.iter().find(|model| Some(&model.id) == config.default_model.as_ref());
            let label = config.default_model.as_ref().map(|default| current.and_then(|current| current.label.clone()).unwrap_or_else(|| default.clone()));
            let efforts = current.map_or_else(|| model_effort_choices(engine, "", &[]), |current| current.efforts.clone());
            let default = ModelChoice { label, ..ModelChoice::new("", efforts) };
            let models = config.models.iter().map(|model| ModelChoice { label: model.label.clone(), ..ModelChoice::new(&*model.id, model.efforts.clone()) });
            Ok(ModelCatalogRead::new(std::iter::once(default).chain(models).collect(), None, true))
        }
        Engine::Codex | Engine::Claude => Ok(cli_model_catalog(engine, env, options.reread, cwd).await?),
        Engine::CustomAcp => Ok(ModelCatalogRead::new(vec![ModelChoice::new("", model_effort_choices(engine, "", &[]))], None, true)),
    }
}

async fn cli_model_catalog(engine: Engine, env: &Env, reread: bool, cwd: Option<&str>) -> Res<ModelCatalogRead> {
    let codex = engine == Engine::Codex;
    let known: &[&str] = if codex { &CODEX_MODEL_CHOICES } else { &CLAUDE_MODEL_CHOICES };
    let fixed: Vec<_> = std::iter::once(&"").chain(known).map(|id| ModelChoice::new(*id, model_effort_choices(engine, id, &[]))).collect();
    // Ask the installed CLI first, so a model it gained since this release is
    // offered and an alias shows the version it resolves to. Without an answer
    // the built-in list stands unchanged.
    let cli = if codex { DiscoveryEngine::Codex } else { DiscoveryEngine::Claude };
    let discovered = if codex && codex_catalog_file(env).await.is_some() {
        let mut env = env.clone();
        env.set("CODEX_EXECUTABLE", resolve_default_codex_executable(&env));
        let cwd = codex_catalog_cwd(cwd).await;
        discover_cli_models(cli, &env, reread, cwd.as_deref())
    } else {
        discover_cli_models(cli, env, reread, None)
    };
    let Some(discovered) = discovered.await? else { return Ok(ModelCatalogRead::new(fixed, None, false)) };
    let found = discovered_choices_for_models(cli, &discovered.models, env).await;
    let mut default_efforts = fixed[0].efforts.clone();
    if codex && !found.is_empty() {
        let default = discovered.default_model.as_ref().and_then(|default| found.iter().find(|choice| choice.id == *default));
        default_efforts.retain(|level| match default {
            Some(default) => default.efforts.contains(level),
            None => level.is_empty() || found.iter().any(|choice| choice.efforts.contains(level)),
        });
    }
    let default = ModelChoice { label: discovered.default_label.clone(), ..ModelChoice::new("", default_efforts) };
    let mut choices: Vec<_> = std::iter::once(default).chain(found).collect();
    // When Codex CLI answered `model/list`, its answered catalog governs selectable models
    // (never merge unlisted built-in Codex entries back in, #343). For Claude Code, keep
    // built-in suffix/alias entries the CLI omits (e.g. "claude-opus-5-5[1m]").
    if !codex {
        for choice in fixed {
            if !choices.iter().any(|existing| existing.id == choice.id) {
                choices.push(choice);
            }
        }
    }
    Ok(ModelCatalogRead::new(choices, codex.then_some(CatalogStatus::Ready), true))
}
