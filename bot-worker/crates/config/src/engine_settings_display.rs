//! `src/runtime/engine-settings-display.ts`
use tb_engine_api::{Engine, Locale};
use tb_engine_kit::user_defaults::{CodexUserDefaults, render_codex_effort_setting, render_codex_model_setting};
use tb_locale::host_t;

use crate::config_text::non_empty;

pub fn render_engine_model_setting(engine: Engine, explicit_model: Option<&str>, codex_defaults: Option<&CodexUserDefaults>, locale: Locale) -> String {
    match (engine, non_empty(explicit_model)) {
        (Engine::Codex, _) => render_codex_model_setting(explicit_model, codex_defaults, locale),
        (_, Some(model)) => model.to_owned(),
        (Engine::Claude, None) => host_t(locale, "默认（Claude CLI 默认；未设置 --model 覆盖）", &[]),
        _ => host_t(locale, "默认", &[]),
    }
}

pub fn render_engine_effort_setting(engine: Engine, explicit_effort: Option<&str>, codex_defaults: Option<&CodexUserDefaults>, locale: Locale) -> String {
    match (engine, non_empty(explicit_effort)) {
        (Engine::Codex, _) => render_codex_effort_setting(explicit_effort, codex_defaults, locale),
        (_, Some(effort)) => effort.to_owned(),
        (Engine::Claude, None) => host_t(locale, "默认（Claude CLI 默认；未设置 --effort 覆盖）", &[]),
        _ => host_t(locale, "默认", &[]),
    }
}
