//! `src/runtime/effort-settings.ts`
use std::rc::Rc;

use tb_engine_api::{Engine, SettingsCancellation};
use tb_engine_kit::Env;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Res, Value, bail, obj};
use tb_protocol::effort::{effort_error_schema, effort_patch_schema};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

use crate::custom_catalog_max::{codex_catalog_file, is_custom_codex_max};
use crate::deepseek_config_source::DeepSeekConfigSource;
use crate::deepseek_models::find_deep_seek_model;
use crate::instance_config::{ConfigFile, config_path};
use crate::model_catalog::{ModelCatalogOptions, model_effort_choices, read_model_catalog};
use crate::model_choice::{CatalogStatus, ModelChoice};
use crate::model_sources::ModelSources;
use crate::settings::{ActiveTurns, DeepSeekRead, answer, deepseek_source, engine_name, or_null, put_nonce, put_text, read_config, revision, text, workspace};
use crate::settings_write::{assert_settings_write_active, write_settings_json_atomically};

const UNREADABLE: &str = "effort_config_unreadable";

pub struct EffortRequest {
    pub state_dir: String,
    /// The engine this process runs.
    pub engine: Engine,
    pub active_turns: ActiveTurns,
    /// `None` only reads the settings.
    pub patch: Option<Value>,
    pub cancel: Option<SettingsCancellation>,
    pub deepseek: DeepSeekRead,
    /// `process.env` when left out.
    pub env: Option<Env>,
}

/// Engines whose models depend on the folder they run in.
pub(crate) fn reads_workspace(engine: Engine) -> bool {
    matches!(engine, Engine::Pi | Engine::Omp | Engine::Opencode | Engine::Deepseek)
}

fn snapshot(config: &ConfigFile, runtime_engine: Engine, active_turns: usize, models: &[ModelChoice], status: Option<CatalogStatus>) -> Res<Value> {
    if engine_name(config) != runtime_engine.as_str() {
        bail!("effort_engine_changed");
    }
    let model = trim(text(config, "model").unwrap_or_default());
    let revision = revision(&[engine_name(config).into(), model.into(), or_null(config, "effort"), or_null(config, "_clientEffortRevision")]);
    Ok(obj! {
        "scope": "bot", "revision": revision, "engine": engine_name(config), "model": model, "effort": text(config, "effort").unwrap_or_default(),
        "choices": model_effort_choices(runtime_engine, model, models), "activeTurns": active_turns,
        "catalogStatus" ?: status.map(CatalogStatus::as_str),
    })
}

/// Same Bot-level config and file mutex as /effort. Never touches session bindings
/// or live workers: each native adapter reads this at its next safe boundary.
pub async fn effort_settings(sources: &ModelSources, request: EffortRequest) -> Res<Value> {
    answer(settings(sources, request).await, effort_error_schema())
}

async fn settings(sources: &ModelSources, request: EffortRequest) -> Res<Value> {
    let EffortRequest { state_dir, engine, active_turns, patch, cancel, deepseek, env } = request;
    let env = env.unwrap_or_else(Env::current);
    assert_settings_write_active(cancel.as_ref())?;
    let file = config_path(&state_dir);
    let update = patch.map(|patch| effort_patch_schema().parse(&patch)).transpose()?;
    let wanted = update.as_ref().and_then(|update| update.str_prop("effort")).map(str::to_owned);
    let custom_catalog = engine == Engine::Codex && codex_catalog_file(&env).await.is_some();
    let bound = custom_catalog || reads_workspace(engine);
    let initial = if bound { Some(read_config(&file, UNREADABLE).await?) } else { None };
    let place = initial.as_ref().map_or_else(|| workspace(&ConfigFile::new(), &state_dir), |initial| workspace(initial, &state_dir));
    let saved = |key: &str| initial.as_ref().and_then(|initial| text(initial, key)).unwrap_or_default();
    let fresh = wanted.as_deref().is_some_and(|wanted| engine != Engine::Deepseek || wanted != saved("effort"));
    let catalog = match deepseek.prepared() {
        Some(prepared) => prepared.catalog.clone(),
        None => {
            let options = ModelCatalogOptions {
                opencode_models: vec![saved("model").to_owned()],
                reread: engine == Engine::Codex && is_custom_codex_max(Some(saved("model")), wanted.as_deref()),
                deepseek_config_source: initial.as_ref().and_then(|initial| DeepSeekConfigSource::from_config(initial.get("deepseekConfigSource"))),
                interactive_deepseek: engine == Engine::Deepseek && !deepseek.is_short(),
                ..ModelCatalogOptions::default()
            };
            Rc::new(read_model_catalog(sources, engine, &env, Some(&place), fresh, options).await?)
        }
    };
    assert_settings_write_active(cancel.as_ref())?;
    let options = FileMutexOptions::signal(cancel.as_ref().and_then(|cancel| cancel.signal.clone()));
    let target = file.clone();
    let change = move || async move {
        assert_settings_write_active(cancel.as_ref())?;
        let mut config = read_config(&file, UNREADABLE).await?;
        let is_deepseek = engine == Engine::Deepseek;
        if is_deepseek && deepseek_source(Some(&config)) != deepseek_source(initial.as_ref()) {
            bail!("effort_conflict");
        }
        if !deepseek.is_current(&place, &config).await? {
            bail!("effort_conflict");
        }
        let status = catalog.status.filter(|_| is_deepseek);
        let before = snapshot(&config, engine, active_turns(), &catalog.choices, status)?;
        if bound && workspace(&config, &state_dir) != place {
            bail!("effort_conflict");
        }
        let Some((update, wanted)) = update.zip(wanted) else { return Ok(before) };
        if update.str_prop("revision") != before.str_prop("revision") {
            bail!("effort_conflict");
        }
        let unchanged = before.str_prop("effort") == Some(&wanted);
        if is_deepseek {
            if unchanged {
                return Ok(before);
            }
            if catalog.status == Some(CatalogStatus::Unavailable) {
                bail!("effort_catalog_unavailable");
            }
            let selected = find_deep_seek_model(&catalog.choices, before.str_prop("model").unwrap_or_default());
            if !selected.is_some_and(ModelChoice::is_routed) {
                bail!("effort_model_unavailable");
            }
        }
        if !before.arr_prop("choices").into_iter().flatten().any(|choice| *choice == wanted.as_str()) {
            bail!("effort_incompatible");
        }
        if unchanged {
            return Ok(before);
        }
        put_text(&mut config, "effort", &wanted);
        put_nonce(&mut config, "_clientEffortRevision");
        write_settings_json_atomically(&file, &config, cancel.as_ref(), None).await?;
        snapshot(&read_config(&file, UNREADABLE).await?, engine, active_turns(), &catalog.choices, status)
    };
    with_file_mutex(&target, change, options).await
}
