//! `/effort`
use tb_config::antigravity_models::antigravity_preset_effort;
use tb_config::custom_catalog_max::is_custom_codex_max;
use tb_config::instance_config::{
    ANTIGRAVITY_EFFORT_LEVELS, ConfigFile, InstanceConfig, KIMI_EFFORT_LEVELS, engine_effort_validation_error, resolve_instance_workspace_path,
    update_instance_config,
};
use tb_config::pi_models::PI_THINKING_LEVELS;
use tb_engine_api::{Effort, Engine, Locale};
use tb_engine_kit::model_capabilities::{is_extended_codex_effort, known_codex_model_max_effort, known_codex_model_supports_effort};
use tb_engine_kit::opencode_models::OPENCODE_EFFORT_LEVELS;
use tb_js::json::ValueExt;
use tb_js::path::join;
use tb_js::string::trim;
use tb_js::{Res, Value, json};
use tb_locale::{host_t, is_chinese_locale};
use tb_protocol::config_file_schema::config_file_schema;
use tb_protocol::effort::effort_value_schema;

use super::{change_config, custom_acp_agent, deepseek_settings_error, revision, settings_changed, settings_of, still_selected};
use crate::settings::settings;

const VALID_EFFORT_LEVELS: [Effort; 7] = [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh, Effort::Max, Effort::Ultra, Effort::Persistent];

fn join_levels(levels: &[&str], locale: Locale) -> String {
    levels.join(if is_chinese_locale(locale) { "、" } else { ", " })
}

async fn save_effort(state_dir: &str, level: &str) -> Res {
    let level = level.to_owned();
    change_config(state_dir, move |config| {
        config.insert("effort".to_owned(), level.into());
    })
    .await
}

/// Reads the settings, then saves the effort if they are still the same.
/// `Err`: the code of the refusal.
async fn patch_effort(state_dir: &str, engine: Engine, effort: &str) -> Res<Result<(), String>> {
    let port = settings()?;
    let before = port.effort_settings(state_dir.to_owned(), engine, None).await?;
    let patch = match settings_of(&before) {
        Ok(settings) => json!({ "revision": revision(settings), "effort": effort }),
        Err((error, _)) => return Ok(Err(error.to_owned())),
    };
    let result = port.effort_settings(state_dir.to_owned(), engine, Some(patch)).await?;
    Ok(settings_of(&result).map(|_| ()).map_err(|(error, _)| error.to_owned()))
}

pub(crate) async fn handle_core_effort_command(state_dir: &str, config: &InstanceConfig, level: &str, locale: Locale) -> Res<String> {
    let engine = config.engine;
    if engine == Engine::CustomAcp && !matches!(level, "off" | "default") {
        let (name, _) = custom_acp_agent(state_dir, config)?;
        return Ok(host_t!(locale, "{0} 没有向 TaroBird 提供思考强度设置，不能在这里更改。请在该程序自己的设置中调整。", name));
    }
    // Pi has a per-conversation level (/thinking) besides this Bot-wide default, so its replies name the scope.
    if level.is_empty() {
        let current = config.effort.map_or("default", |effort| effort.as_str());
        return Ok(match engine {
            Engine::Pi => host_t!(
                locale,
                "Bot 默认思考强度：{0}。它作用于整个 Bot：改动后，这个 Bot 的所有对话从下一轮起都改用新档位。查看或调整当前对话请用 /thinking。",
                current
            ),
            Engine::Omp => host_t!(locale, "Bot 默认思考强度：{0}。此设置作用于此 Bot 的所有对话。", current),
            _ => host_t!(locale, "当前 effort: {0}", current),
        });
    }
    if engine == Engine::Deepseek {
        let effort = if level == "default" { "" } else { level };
        if effort_value_schema().safe_parse(Some(&Value::from(effort))).is_err() {
            return Ok(deepseek_settings_error("effort_incompatible", locale));
        }
        return Ok(match patch_effort(state_dir, engine, effort).await? {
            Err(error) => deepseek_settings_error(&error, locale),
            Ok(()) if effort.is_empty() => host_t!(locale, "Effort 已恢复默认。"),
            Ok(()) => host_t!(locale, "Effort 已设为 {0}。", effort),
        });
    }
    if level == "default" || (level == "off" && !matches!(engine, Engine::Pi | Engine::Omp | Engine::Opencode)) {
        change_config(state_dir, |config| {
            config.shift_remove("effort");
        })
        .await?;
        return Ok(match engine {
            Engine::Pi => host_t!(
                locale,
                "已清除 Bot 默认思考强度，作用于整个 Bot：仍在用 Bot 所设档位的对话恢复到之前的档位；用 /thinking 自己选的保持不变。只改当前对话请用 /thinking。"
            ),
            Engine::Omp => host_t!(locale, "已恢复默认思考强度。此设置作用于此 Bot 的所有对话。"),
            _ => host_t!(locale, "Effort 已恢复默认。"),
        });
    }
    match engine {
        Engine::Pi => return handle_pi_effort(state_dir, config, level, locale).await,
        Engine::Omp => return handle_omp_effort(state_dir, config, level, locale).await,
        Engine::Opencode => {
            if !OPENCODE_EFFORT_LEVELS.contains(&level) {
                return Ok(host_t!(locale, "OpenCode 思考强度仅支持 {0} 或 default。", join_levels(&OPENCODE_EFFORT_LEVELS, locale)));
            }
            return Ok(match patch_effort(state_dir, engine, level).await? {
                Err(_) => host_t!(locale, "OpenCode 尚未确认当前模型支持这个思考档位。请重新读取模型列表，或使用 /effort default。"),
                Ok(()) => host_t!(locale, "Effort 已设为 {0}。", level),
            });
        }
        Engine::Claude if level == "ultra" => return Ok(host_t!(locale, "Claude 不支持 ultra；最高可用 max。")),
        _ => {}
    }
    let effort = Effort::from_name(level);
    let is_one_of = |levels: &[Effort]| effort.is_some_and(|effort| levels.contains(&effort));
    if engine == Engine::Kimi && !is_one_of(&KIMI_EFFORT_LEVELS) {
        return Ok(host_t!(locale, "Kimi effort 仅支持 low、high、max 或 off。"));
    }
    if engine == Engine::Antigravity && !is_one_of(&ANTIGRAVITY_EFFORT_LEVELS) {
        return Ok(host_t!(locale, "Antigravity effort 仅支持 low、medium、high、xhigh、max 或 off。"));
    }
    let Some(effort) = effort.filter(|effort| VALID_EFFORT_LEVELS.contains(effort)) else {
        return Ok(host_t!(locale, "用法: /effort [low|medium|high|xhigh|max|ultra|persistent|off]"));
    };
    let model = config.model.as_deref();
    if engine == Engine::Claude && engine_effort_validation_error(engine, Some(effort), model).is_some() {
        return Ok(host_t!(locale, "当前 Claude 模型不支持 {0}。", level));
    }
    if engine == Engine::Antigravity && antigravity_preset_effort(model).is_some_and(|preset| preset != effort.as_str()) {
        let model = model.unwrap_or_default();
        return Ok(host_t!(locale, "{0} 与 effort {1} 不兼容；请选择对应强度的模型，或用 /effort default 重置。", model, level));
    }
    if engine == Engine::Codex {
        let place = resolve_instance_workspace_path(config).map(str::to_owned);
        let refused = match known_codex_model_supports_effort(model, effort) {
            Some(supported) => !supported,
            None => is_extended_codex_effort(Some(effort)) && !settings()?.verify_custom_codex_max(config.model.clone(), effort, place).await,
        };
        if refused {
            return Ok(match known_codex_model_max_effort(model) {
                Some(most) => host_t!(locale, "{0} 不支持 {1}；最高可用 {2}。", model.unwrap_or_default(), level, most.as_str()),
                None => host_t!(locale, "请先选择明确兼容的模型再设置 {0}（例如 /model gpt-5.6-sol）。", level),
            });
        }
    }
    let read = config.clone();
    let saved = update_instance_config(state_dir, move |config| {
        if engine == Engine::Codex && is_custom_codex_max(read.model.as_deref(), Some(effort.as_str())) && !still_selected(config, &read) {
            return Ok(false);
        }
        config.insert("effort".to_owned(), effort.as_str().into());
        Ok(true)
    })
    .await?;
    Ok(if saved { host_t!(locale, "Effort 已设为 {0}。", level) } else { settings_changed(locale) })
}

async fn handle_pi_effort(state_dir: &str, config: &InstanceConfig, level: &str, locale: Locale) -> Res<String> {
    let place = resolve_instance_workspace_path(config).map_or_else(|| join(&[state_dir, "workspace"]), str::to_owned);
    let efforts = settings()?.pi_efforts(config.model.clone().unwrap_or_default(), place).await?;
    if !PI_THINKING_LEVELS.contains(&level) || !efforts.iter().any(|effort| effort == level) {
        return Ok(host_t!(locale, "Pi 尚未确认当前模型支持这个思考档位。请重新读取模型列表，或使用 /effort default。"));
    }
    save_effort(state_dir, level).await?;
    Ok(host_t!(
        locale,
        "已把 Bot 默认思考强度设为 {0}，作用于整个 Bot：这个 Bot 的所有对话从下一轮起都改用这一档，包括在对话里用 /thinking 选过档位的。只改当前对话请用 /thinking {0}。",
        level
    ))
}

async fn handle_omp_effort(state_dir: &str, config: &InstanceConfig, level: &str, locale: Locale) -> Res<String> {
    if !PI_THINKING_LEVELS.contains(&level) {
        return Ok(host_t!(locale, "omp 思考强度仅支持 {0} 或 default。", join_levels(&PI_THINKING_LEVELS, locale)));
    }
    let unconfirmed = || host_t!(locale, "omp 尚未确认当前模型支持这个思考档位。请重新读取模型列表，或使用 /effort default。");
    if level != "off" {
        if patch_effort(state_dir, Engine::Omp, level).await?.is_err() {
            return Ok(unconfirmed());
        }
    } else {
        // Keep the offline command usable, but never claim success for a known mandatory model.
        let default_place = join(&[state_dir, "workspace"]);
        let place = resolve_instance_workspace_path(config).unwrap_or(&default_place).to_owned();
        let catalog = settings()?.omp_models(place.clone()).await?;
        let selected = config.model.as_ref().or(catalog.default_model.as_ref());
        let selected = catalog.models.iter().find(|(id, _)| Some(id) == selected);
        if selected.is_some_and(|(_, efforts)| !efforts.iter().any(|effort| effort == "off")) {
            return Ok(unconfirmed());
        }
        let read = config.clone();
        let saved = update_instance_config(state_dir, move |config| {
            if !is_same_omp_selection(config, &read, &place, &default_place) {
                return Ok(false);
            }
            config.insert("effort".to_owned(), "off".into());
            Ok(true)
        })
        .await?;
        if !saved {
            return Ok(settings_changed(locale));
        }
    }
    Ok(host_t!(locale, "已将 Bot 默认思考强度设为 {0}。此设置作用于此 Bot 的所有对话，并从各对话的下一轮起应用。", level))
}

/// The saved settings are valid and still name the engine, model, effort and
/// folder this command read.
fn is_same_omp_selection(config: &ConfigFile, read: &InstanceConfig, place: &str, default_place: &str) -> bool {
    let saved = Value::Object(config.clone());
    if config_file_schema().safe_parse(Some(&saved)).is_err() || saved.str_prop("engine") != Some("omp") {
        return false;
    }
    let text = |value: Option<&str>| value.filter(|text| !text.is_empty()).map(str::to_owned);
    let folder = text(saved.str_prop("workspacePath").map(trim)).or_else(|| text(saved.prop("resume").and_then(|resume| resume.str_prop("workspacePath"))));
    text(saved.str_prop("model").map(trim)) == read.model
        && saved.str_prop("effort") == read.effort.map(|effort| effort.as_str())
        && folder.as_deref().unwrap_or(default_place) == place
}
