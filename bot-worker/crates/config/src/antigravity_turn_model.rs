//! `src/codex/antigravity-turn-model.ts`
use tb_engine_api::{Engine, EngineOverride};
use tb_engine_kit::Env;
use tb_js::{Res, bail};
use tb_protocol::antigravity_presets::{Choice, antigravity_preset, antigravity_presets};

use crate::antigravity_models::discover_antigravity_models;
use crate::config_text::non_empty;
use crate::instance_config::resolve_engine_override;

/// The `(model, effort)` a turn runs with.
pub async fn resolve_antigravity_turn_model(
    configured: (Option<String>, Option<String>),
    requested: Option<&EngineOverride>,
    executable: &str,
    env: &Env,
) -> Res<(Option<String>, Option<String>)> {
    let Some(requested) = requested.filter(|requested| requested.antigravity_conversation) else {
        return resolve_engine_override(Engine::Antigravity, configured, requested);
    };
    let requested_model = non_empty(requested.model.as_deref());
    let model = requested_model.or(configured.0.as_deref()).filter(|model| !model.is_empty()).map(str::to_owned);
    let preset = model.as_deref().and_then(antigravity_preset);
    let mut selected = model.clone();
    if let Some(effort) = requested.effort {
        let Some(model) = &model else { bail!("antigravity_preset_unavailable") };
        if preset.map(|(_, preset)| preset) != Some(effort) {
            // A separate Bot model or account change can invalidate an old conversation
            // effort. Resolve against the adapter account rather than constructing an ID.
            let mut env = env.clone();
            env.set("ANTIGRAVITY_EXECUTABLE", executable);
            let choices = discover_antigravity_models(&env, false).await?;
            if choices.is_empty() {
                bail!("antigravity_preset_catalog_unavailable");
            }
            let choices: Vec<_> =
                choices.into_iter().map(|choice| Choice { id: choice.id, efforts: choice.efforts.into_iter().map(str::to_owned).collect() }).collect();
            let found = antigravity_presets(&choices, model).into_iter().find(|(_, offered)| *offered == effort);
            let Some((id, _)) = found else { bail!("antigravity_preset_unavailable") };
            selected = Some(id);
        }
    }
    // A concrete preset owns its effort. Inherited effort and redundant legacy
    // config values must never be forwarded alongside a preset ID.
    // An explicit opaque model uses its native settings. Model family and default
    // configurations with a saved Bot-level effort still use the legacy setting.
    if selected.as_deref().and_then(antigravity_preset).is_some() || requested_model.is_some() {
        return Ok((selected, None));
    }
    Ok(configured)
}
