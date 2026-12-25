//! `src/runtime/model-settings.ts`
use std::rc::Rc;

use tb_engine_api::{Engine, SettingsCancellation};
use tb_engine_kit::Env;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Res, Value, bail, obj};
use tb_protocol::model::{model_error_schema, model_patch_schema, model_value_schema};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

use crate::custom_catalog_max::{codex_catalog_file, is_custom_codex_max};
use crate::deepseek_config_source::DeepSeekConfigSource;
use crate::deepseek_models::find_deep_seek_model;
use crate::effort_settings::reads_workspace;
use crate::instance_config::{ConfigFile, config_path, normalize_model_command_input};
use crate::model_catalog::{ModelCatalogOptions, ModelCatalogRead, model_effort_choices, read_model_catalog};
use crate::model_choice::{CatalogStatus, ModelChoice};
use crate::model_sources::{ModelSources, StillCurrent};
use crate::opencode_model_discovery::is_valid_opencode_model_id;
use crate::pi_models::decode_pi_model;
use crate::settings::{ActiveTurns, DeepSeekRead, answer, deepseek_source, engine_name, or_null, put_nonce, put_text, read_config, revision, text, workspace};
use crate::settings_write::{assert_settings_write_active, replace_settings_file};

const UNREADABLE: &str = "model_config_unreadable";

/// `CodexPickerCatalogRead` of `src/runtime/codex-picker-catalog.ts`: the list
/// a picker already shows, with proof that it still holds.
#[derive(Clone)]
pub struct CodexPickerCatalogRead {
    pub choices: Vec<ModelChoice>,
    pub revision: String,
    pub needs_refresh: bool,
    pub current: StillCurrent,
}

pub struct ModelRequest {
    pub state_dir: String,
    /// The engine this process runs.
    pub engine: Engine,
    pub active_turns: ActiveTurns,
    /// `None` only reads the settings.
    pub patch: Option<Value>,
    pub cancel: Option<SettingsCancellation>,
    /// The user asked for a new list.
    pub refresh: bool,
    pub verified: Option<CodexPickerCatalogRead>,
    pub deepseek: DeepSeekRead,
    pub selected_opencode_model: Option<String>,
    /// `process.env` when left out.
    pub env: Option<Env>,
}

/// What a snapshot takes from the list of models.
struct Listed {
    catalog: Rc<ModelCatalogRead>,
    /// The revision of a picker's own list.
    revision: Option<String>,
}

fn snapshot(config: &ConfigFile, engine: Engine, active_turns: usize, listed: &Listed, needs_refresh: bool) -> Res<Value> {
    if engine_name(config) != engine.as_str() {
        bail!("model_engine_changed");
    }
    let model = trim(text(config, "model").unwrap_or_default());
    let mut parts = vec![engine.as_str().into(), model.into(), or_null(config, "effort"), or_null(config, "_clientEffortRevision")];
    parts.extend(listed.revision.as_deref().map(Value::from));
    let choices = &listed.catalog.choices;
    let mut visible: Vec<Value> = choices.iter().map(ModelChoice::to_value).collect();
    if listed.revision.is_none() && !choices.iter().any(|choice| choice.id == model) {
        visible.push(ModelChoice::new(model, model_effort_choices(engine, model, choices)).to_value());
    }
    Ok(obj! {
        "scope": "bot", "revision": revision(&parts), "engine": engine.as_str(), "model": model, "effort": text(config, "effort").unwrap_or_default(),
        "choices": visible, "customEfforts": model_effort_choices(engine, "", &[]), "activeTurns": active_turns,
        "catalogStatus" ?: listed.catalog.status.map(CatalogStatus::as_str), "catalogNeedsRefresh" ?: needs_refresh.then_some(true),
    })
}

/// Same config/mutex as /model. Persist model and its compatible effort together;
/// leave sessions and active workers intact for the next native task boundary.
pub async fn model_settings(sources: &ModelSources, request: ModelRequest) -> Res<Value> {
    answer(settings(sources, request).await, model_error_schema())
}

async fn settings(sources: &ModelSources, request: ModelRequest) -> Res<Value> {
    let ModelRequest { state_dir, engine, active_turns, patch, cancel, refresh, verified, deepseek, selected_opencode_model, env } = request;
    let env = env.unwrap_or_else(Env::current);
    assert_settings_write_active(cancel.as_ref())?;
    let file = config_path(&state_dir);
    let custom_catalog = engine == Engine::Codex && verified.is_none() && codex_catalog_file(&env).await.is_some();
    let bound = custom_catalog || reads_workspace(engine);
    let initial = if bound { Some(read_config(&file, UNREADABLE).await?) } else { None };
    let place = initial.as_ref().map_or_else(|| workspace(&ConfigFile::new(), &state_dir), |initial| workspace(initial, &state_dir));
    let update = patch.map(|patch| model_patch_schema().parse(&patch)).transpose()?;
    let saved = |key: &str| initial.as_ref().and_then(|initial| text(initial, key));
    // An unchanged DeepSeek save can use the passive catalog. Changed settings
    // still require a native read, including when the picker showed a ready list.
    let (current_model, current_effort) = (trim(saved("model").unwrap_or_default()), saved("effort").unwrap_or_default());
    let changed = update.as_ref().is_some_and(|update| {
        let same_model = normalize_model_command_input(Some(engine), update.str_prop("model").unwrap_or_default()) == current_model;
        engine != Engine::Deepseek || !same_model || update.str_prop("effort").unwrap_or(current_effort) != current_effort
    });
    let fresh = (engine == Engine::Deepseek && refresh) || changed;
    let catalog = match (&verified, deepseek.prepared()) {
        (Some(verified), _) => {
            let mut choices = verified.choices.clone();
            // The empty ID follows the configured model. Keep its Bot-wide effort policy
            // even when a saved catalog only carries a placeholder for this choice.
            choices.iter_mut().filter(|choice| choice.id.is_empty()).for_each(|choice| choice.efforts = model_effort_choices(Engine::Codex, "", &[]));
            Rc::new(ModelCatalogRead { choices, status: Some(CatalogStatus::Ready), answered: true, deepseek_source_unavailable: false, failure_reason: None })
        }
        (None, Some(prepared)) => prepared.catalog.clone(),
        (None, None) => {
            let requested = update.as_ref().and_then(|update| update.str_prop("model"));
            let effort = update.as_ref().and_then(|update| update.str_prop("effort")).or(saved("effort"));
            let options = ModelCatalogOptions {
                opencode_models: vec![selected_opencode_model.unwrap_or_else(|| requested.unwrap_or_default().to_owned()), current_model.to_owned()],
                deepseek_config_source: initial.as_ref().and_then(|initial| DeepSeekConfigSource::from_config(initial.get("deepseekConfigSource"))),
                interactive_deepseek: engine == Engine::Deepseek && !deepseek.is_short(),
                reread: (engine == Engine::Antigravity && refresh) || (custom_catalog && is_custom_codex_max(requested, effort)),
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
        let still_verified = async || match &verified {
            Some(verified) => (verified.current)().await,
            None => Ok(true),
        };
        if engine == Engine::Deepseek && deepseek_source(Some(&config)) != deepseek_source(initial.as_ref()) {
            bail!("model_conflict");
        }
        if !deepseek.is_current(&place, &config).await? {
            bail!("model_conflict");
        }
        let listed = Listed { catalog, revision: verified.as_ref().map(|verified| verified.revision.clone()).filter(|revision| !revision.is_empty()) };
        let needs_refresh = verified.as_ref().is_some_and(|verified| verified.needs_refresh);
        let before = snapshot(&config, engine, active_turns(), &listed, needs_refresh)?;
        if !still_verified().await? || (bound && workspace(&config, &state_dir) != place) {
            bail!("model_conflict");
        }
        let Some(update) = update else { return Ok(before) };
        let requested = update.prop("model").cloned().unwrap_or_default();
        if !reads_workspace(engine) {
            model_value_schema().max(128).parse(&requested)?;
        }
        if update.str_prop("revision") != before.str_prop("revision") {
            bail!("model_conflict");
        }
        let (saved_model, saved_effort) = (before.str_prop("model").unwrap_or_default(), before.str_prop("effort").unwrap_or_default());
        let effort = update.str_prop("effort").unwrap_or(saved_effort);
        let mut model = normalize_model_command_input(Some(engine), requested.as_str().unwrap_or_default());
        let choices = &listed.catalog.choices;
        let is_listed = |model: &str| choices.iter().any(|choice| choice.id == model);
        if verified.is_some() && !is_listed(&model) {
            bail!("model_unavailable");
        }
        if engine == Engine::Deepseek {
            if model == saved_model && effort == saved_effort {
                return Ok(before);
            }
            if listed.catalog.status == Some(CatalogStatus::Unavailable) {
                bail!("model_catalog_unavailable");
            }
            let Some(selected) = find_deep_seek_model(choices, &model).filter(|selected| selected.is_routed()) else { bail!("model_unavailable") };
            if !model.is_empty() {
                model = selected.id.clone();
            }
        }
        if !model.is_empty() {
            let is_id = match engine {
                Engine::Pi | Engine::Omp => decode_pi_model(&model).is_some(),
                Engine::Opencode => is_valid_opencode_model_id(&model),
                _ => true,
            };
            if !is_id {
                bail!("model_id_invalid");
            }
            // A Pi/OMP/OpenCode/Codex model an answered complete catalog does not list is the problem, whatever effort it was asked with
            // (an unlisted model's only effort is the native default, so "" alone would let it through).
            // The saved model is shown even when no longer listed; keeping it is not choosing it.
            let complete = matches!(engine, Engine::Pi | Engine::Omp | Engine::Opencode | Engine::Codex) && listed.catalog.status == Some(CatalogStatus::Ready);
            if complete && model != saved_model && !is_listed(&model) {
                bail!("model_unavailable");
            }
        }
        let efforts = choices.iter().find(|choice| choice.id == model).map(|choice| choice.efforts.clone());
        if !efforts.unwrap_or_else(|| model_effort_choices(engine, &model, choices)).contains(&effort) {
            bail!("model_effort_incompatible");
        }
        if model == saved_model && effort == saved_effort {
            return Ok(before);
        }
        put_text(&mut config, "model", &model);
        put_text(&mut config, "effort", effort);
        // Shared revision nonce also invalidates an already-open effort picker.
        put_nonce(&mut config, "_clientEffortRevision");
        let still_listed = async {
            if !deepseek.is_current(&place, &config).await? || !still_verified().await? {
                bail!("model_conflict");
            }
            assert_settings_write_active(cancel.as_ref())
        };
        replace_settings_file(&file, &config, cancel.as_ref(), still_listed).await?;
        snapshot(&read_config(&file, UNREADABLE).await?, engine, active_turns(), &listed, false)
    };
    with_file_mutex(&target, change, options).await
}
