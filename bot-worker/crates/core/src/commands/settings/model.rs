//! `/model`
use tb_config::antigravity_models::antigravity_preset_effort;
use tb_config::custom_catalog_max::is_custom_codex_max;
use tb_config::instance_config::{
    CLAUDE_MODEL_CHOICES, InstanceConfig, normalize_model_command_input, resolve_instance_workspace_path, update_instance_config,
};
use tb_config::pi_models::decode_pi_model;
use tb_engine_api::{Engine, Locale};
use tb_engine_kit::model_capabilities::{CODEX_MODEL_CHOICES, is_extended_codex_effort, known_codex_model_max_effort, known_codex_model_supports_effort};
use tb_engine_kit::opencode_models::is_valid_opencode_model_id;
use tb_js::json::ValueExt;
use tb_js::string::len16;
use tb_js::{Res, Value, json, re};
use tb_locale::{host_t, is_chinese_locale};

use super::{change_config, custom_acp_agent, deepseek_settings_error, revision, settings_changed, settings_of, still_selected};
use crate::settings::settings;

fn is_single_token_core_model_name(model: &str) -> bool {
    !re!(r"\s").test(model)
}

fn render_core_model_selection_message(config: &InstanceConfig, locale: Locale) -> String {
    let current = config.model.as_deref().unwrap_or("default");
    match config.engine {
        Engine::Claude => host_t!(
            locale,
            "当前模型: `{0}`\n用 /model <名称> 选择模型：\n{1}\n`/model off`\n`opus` 跟随 Claude Code 提供的 Opus 版本。",
            current,
            CLAUDE_MODEL_CHOICES.map(|model| format!("`/model {model}`")).join("\n")
        ),
        Engine::Codex => host_t!(
            locale,
            "当前模型: {0}\n用 /model <名称> 选择模型：\n{1}\n/model off\n{2}",
            current,
            CODEX_MODEL_CHOICES.map(|model| format!("/model {model}")).join("\n"),
            host_t!(locale, "Astra/Sol/Terra 支持 max 和 ultra；Luna 支持 max，但不支持 ultra。")
        ),
        Engine::Kimi => host_t!(
            locale,
            "当前模型: {0}\n用 /model <id> 设置当前 Kimi provider 配置实际提供的模型。\n/model off\n下一轮开始时会通过 ACP 校验该模型 ID。",
            current
        ),
        Engine::Deepseek => host_t!(
            locale,
            "当前模型: {0}\n用 /model <provider/model> 或 /model <model-id> 选择 DeepSeek Harness 提供的模型。\n/model off\nDeepSeek Harness 会通过 session model API 校验该选择。",
            current
        ),
        Engine::Omp => host_t!(
            locale,
            "当前模型: {0}\n用 /model <provider/model> 选择 oh-my-pi (omp) 提供的模型。\n/model off\nomp 会通过 RPC 会话模型 API 校验该选择。",
            current
        ),
        Engine::Opencode => host_t!(
            locale,
            "当前模型: {0}\n用 /model <provider/model> 选择 OpenCode 提供的模型。\n/model off\nOpenCode 会通过 ACP 会话模型 API 校验该选择。",
            current
        ),
        Engine::Antigravity | Engine::Pi | Engine::CustomAcp => {
            host_t!(locale, "当前模型: {0}\n用 /model <id> 设置 agy models 列出的模型；下一轮启动时由 agy 校验。\n/model off", current)
        }
    }
}

/// The ids of a list that was read completely.
fn listed_models(settings: &Value) -> Option<Vec<&str>> {
    let ids = settings.arr_prop("choices").into_iter().flatten().filter_map(|choice| choice.str_prop("id")).filter(|id| !id.is_empty());
    (settings.str_prop("catalogStatus") == Some("ready")).then(|| ids.collect())
}

fn command_line(model: &str) -> String {
    format!("/model {model}")
}

async fn handle_deepseek_model(state_dir: &str, config: &InstanceConfig, model: &str, locale: Locale) -> Res<String> {
    let port = settings()?;
    let before = port.model_settings(state_dir.to_owned(), Engine::Deepseek, None).await?;
    let before = match settings_of(&before) {
        Ok(settings) => settings,
        Err((error, _)) => return Ok(deepseek_settings_error(error, locale)),
    };
    if model.is_empty() {
        let mut lines = vec![render_core_model_selection_message(config, locale)];
        match listed_models(before) {
            Some(models) => lines.extend(models.into_iter().map(command_line)),
            None => lines.push(deepseek_settings_error("model_catalog_unavailable", locale)),
        }
        return Ok(lines.join("\n"));
    }
    let selected = if matches!(model, "off" | "default") { "" } else { model };
    if !is_single_token_core_model_name(selected) || len16(selected) > 512 {
        return Ok(host_t!(locale, "用法: /model <单个模型名|default>"));
    }
    let patch = json!({ "revision": revision(before), "model": selected });
    let result = port.model_settings(state_dir.to_owned(), Engine::Deepseek, Some(patch)).await?;
    Ok(match settings_of(&result) {
        Err((error, _)) => deepseek_settings_error(error, locale),
        Ok(settings) => match settings.str_prop("model").filter(|model| !model.is_empty()) {
            Some(model) => host_t!(locale, "模型已设为 `{0}`。", model),
            None => host_t!(locale, "模型已恢复默认。"),
        },
    })
}

/// The models OpenCode lists now; empty when it cannot say.
async fn discovered_opencode_models(state_dir: &str) -> Vec<String> {
    let Ok(port) = settings() else { return Vec::new() };
    let Ok(answer) = port.model_settings(state_dir.to_owned(), Engine::Opencode, None).await else { return Vec::new() };
    let models = settings_of(&answer).ok().and_then(listed_models).unwrap_or_default();
    models.into_iter().map(str::to_owned).collect()
}

/// Whether the list without this model is complete; `None` when the model is
/// listed or no list can be read.
async fn unlisted(state_dir: &str, engine: Engine, model: &str) -> Option<bool> {
    let answer = settings().ok()?.model_settings(state_dir.to_owned(), engine, None).await.ok()?;
    let settings = settings_of(&answer).ok()?;
    let listed = settings.arr_prop("choices").into_iter().flatten().any(|choice| choice.str_prop("id") == Some(model))
        || (engine == Engine::Codex && CODEX_MODEL_CHOICES.contains(&model));
    (!listed).then(|| settings.str_prop("catalogStatus") == Some("ready"))
}

pub(crate) async fn handle_core_model_command(state_dir: &str, config: &InstanceConfig, model: &str, locale: Locale) -> Res<String> {
    let engine = config.engine;
    if engine == Engine::Deepseek {
        return handle_deepseek_model(state_dir, config, model, locale).await;
    }
    let custom = if engine == Engine::CustomAcp { Some(custom_acp_agent(state_dir, config)?) } else { None };
    if let Some((name, None)) = &custom
        && !matches!(model, "off" | "default")
    {
        return Ok(host_t!(locale, "{0} 没有向 TaroBird 提供模型选择，不能在这里更改模型。请在该程序自己的设置中选择。", name));
    }
    if let Some((name, Some(models))) = custom.as_ref().filter(|_| model.is_empty()) {
        let current = config.model.as_deref().unwrap_or("default");
        let head = host_t!(locale, "当前模型: {0}\n用 /model <id> 选择 {1} 提供的模型。\n/model off", current, name);
        return Ok(std::iter::once(head).chain(models.iter().map(|model| command_line(model))).collect::<Vec<_>>().join("\n"));
    }
    if model.is_empty() {
        let mut lines = vec![render_core_model_selection_message(config, locale)];
        let discovered = if engine == Engine::Opencode { discovered_opencode_models(state_dir).await } else { Vec::new() };
        if !discovered.is_empty() {
            lines.push(String::new());
            lines.extend(discovered.iter().take(25).map(|model| command_line(model)));
            if discovered.len() > 25 {
                lines.push(host_t!(locale, "……共 {0} 个可用模型。", discovered.len()));
            }
        }
        return Ok(lines.join("\n"));
    }
    let model = normalize_model_command_input(Some(engine), model);
    if !is_single_token_core_model_name(&model) {
        return Ok(host_t!(locale, "用法: /model <单个模型名|off>"));
    }
    if model == "off" || model == "default" {
        if let Some(effort) = config.effort.filter(|effort| engine == Engine::Codex && is_extended_codex_effort(Some(*effort))) {
            return Ok(host_t!(locale, "当前 effort 为 {0}，不能恢复默认模型；请先重置 /effort。", effort.as_str()));
        }
        change_config(state_dir, |config| {
            config.shift_remove("model");
        })
        .await?;
        if let Some((name, Some(_))) = &custom {
            return Ok(host_t!(locale, "已不再为 {0} 指定模型。新会话使用该程序自己的默认模型，进行中的会话可能沿用之前的模型。", name));
        }
        return Ok(host_t!(locale, "模型已恢复默认。"));
    }
    if let Some(effort) = config.effort.filter(|_| engine == Engine::Codex) {
        let refused = match known_codex_model_supports_effort(Some(&model), effort) {
            Some(supported) => !supported,
            None => is_extended_codex_effort(Some(effort)),
        };
        let place = resolve_instance_workspace_path(config).map(str::to_owned);
        if refused && !settings()?.verify_custom_codex_max(Some(model.clone()), effort, place).await {
            return Ok(match known_codex_model_max_effort(Some(&model)) {
                Some(most) => {
                    host_t!(locale, "{0} 最高支持 {1}，与当前 effort {2} 不兼容；请先调整 /effort。", model, most.as_str(), effort.as_str())
                }
                None => host_t!(locale, "无法确认 {0} 是否支持 {1}；请先降低 /effort 或选择列表中的模型。", model, effort.as_str()),
            });
        }
    }
    if let Some(effort) = config.effort.filter(|_| engine == Engine::Antigravity)
        && antigravity_preset_effort(Some(&model)).is_some_and(|preset| preset != effort.as_str())
    {
        return Ok(host_t!(locale, "{0} 与当前 effort {1} 不兼容；请先用 /effort default 重置，再切换模型。", model, effort.as_str()));
    }
    if engine == Engine::Omp && decode_pi_model(&model).is_none() {
        let text = if is_chinese_locale(locale) {
            "omp 模型必须包含提供商前缀，例如 /model provider/model（或 /model off）。"
        } else {
            "omp models require a provider prefix, such as /model provider/model (or /model off)."
        };
        return Ok(text.to_owned());
    }
    if engine == Engine::Opencode && !is_valid_opencode_model_id(&model) {
        return Ok(host_t!(locale, "OpenCode 模型必须包含提供商前缀，例如 /model provider/model（或 /model off）。"));
    }
    // Like the App: a complete list decides, besides the names /model itself offers.
    // The lists of the other engines leave out names that a user's own provider or
    // configuration may add. Antigravity checks a name at its next start; its list
    // takes seconds.
    let complete = if matches!(engine, Engine::CustomAcp | Engine::Antigravity) { None } else { unlisted(state_dir, engine, &model).await };
    if complete == Some(true) {
        return Ok(host_t!(locale, "模型列表里没有 `{0}`，设置没有改变。请在 App 的模型菜单里选择。", model));
    }
    let (read, wanted) = (config.clone(), model.clone());
    let saved = update_instance_config(state_dir, move |config| {
        if engine == Engine::Codex && is_custom_codex_max(Some(&wanted), read.effort.map(|effort| effort.as_str())) && !still_selected(config, &read) {
            return Ok(false);
        }
        config.insert("model".to_owned(), wanted.into());
        Ok(true)
    })
    .await?;
    Ok(match (saved, complete) {
        (false, _) => settings_changed(locale),
        (true, None) => host_t!(locale, "模型已设为 `{0}`。", model),
        (true, Some(_)) => {
            host_t!(locale, "模型已设为 `{0}`。当前模型列表里没有这个名称；如果下一轮运行失败，请用 /model default 恢复默认。", model)
        }
    })
}
