//! The commands that change the settings of the whole Bot.
mod effort;
mod engine;
mod fast;
mod model;
mod running;

use tb_config::instance_config::{ConfigFile, InstanceConfig, update_instance_config};
use tb_engine_api::{Engine, Locale};
use tb_engine_kit::custom_acp_agents::read_custom_agent_by_id;
use tb_js::json::ValueExt;
use tb_js::path::resolve;
use tb_js::{Res, Value};
use tb_locale::host_t;

use super::outside;

pub(super) use effort::handle_core_effort_command;
pub(super) use engine::{handle_core_engine_command, handle_core_yolo_command};
pub(super) use fast::{apply_changed_speed, handle_core_fast_command};
pub(super) use model::handle_core_model_command;
pub(super) use running::{handle_core_steer_command, handle_core_stream_command, handle_core_timeout_command};

async fn change_config(state_dir: &str, change: impl FnOnce(&mut ConfigFile) + 'static) -> Res {
    update_instance_config(state_dir, move |config| {
        change(config);
        Ok(())
    })
    .await
}

/// The saved engine, model and effort are still the ones this command read.
fn still_selected(config: &ConfigFile, read: &InstanceConfig) -> bool {
    let text = |key: &str| config.get(key).filter(|value| !value.is_null()).cloned();
    text("engine").unwrap_or_else(|| "codex".into()) == read.engine.as_str()
        && config.get("model").cloned() == read.model.as_deref().map(Value::from)
        && config.get("effort").cloned() == read.effort.map(|effort| Value::from(effort.as_str()))
}

/// The custom ACP agent of a Bot: its name, and its models when it lets TaroBird choose one.
fn custom_acp_agent(state_dir: &str, config: &InstanceConfig) -> Res<(String, Option<Vec<String>>)> {
    let host_dir = outside::env().get("TAROBOT_HOST_DIR").filter(|folder| !folder.is_empty()).map(str::to_owned);
    let host_dir = host_dir.unwrap_or_else(|| resolve(&[state_dir, "..", ".."]));
    let agent = match config.custom_agent_id.as_deref() {
        Some(id) => read_custom_agent_by_id(&host_dir, id)?,
        None => None,
    };
    let Some(agent) = agent else { return Ok(("ACP Agent".to_owned(), None)) };
    let capabilities = agent.capabilities.filter(|capabilities| capabilities.bool_prop("modelSelection") == Some(true));
    let ids = |models: &Vec<Value>| models.iter().filter_map(|model| model.str_prop("id")).map(str::to_owned).collect();
    Ok((agent.name, capabilities.map(|capabilities| capabilities.arr_prop("models").map(ids).unwrap_or_default())))
}

/// The `settings` of a successful answer; otherwise its `error` and `detail`.
fn settings_of(answer: &Value) -> Result<&Value, (&str, Option<&str>)> {
    match answer.prop("settings") {
        Some(settings) if answer.bool_prop("ok") == Some(true) => Ok(settings),
        _ => Err((answer.str_prop("error").unwrap_or_default(), answer.str_prop("detail"))),
    }
}

fn revision(settings: &Value) -> Value {
    settings.prop("revision").cloned().unwrap_or_default()
}

fn deepseek_settings_error(code: &str, locale: Locale) -> String {
    let description = if code.ends_with("conflict") {
        settings_changed(locale)
    } else if code.ends_with("incompatible") {
        host_t!(locale, "当前模型未提供这个推理档位。请用 /effort default 或选择支持的档位。")
    } else {
        host_t!(locale, "DeepSeek 模型目录或所选模型暂不可用。请重新读取目录并检查原生提供商配置。")
    };
    format!("{description} ({code})")
}

fn settings_changed(locale: Locale) -> String {
    host_t!(locale, "设置已变化，请重新读取后再试。")
}

const ENGINE_CHOICES: [Engine; 8] =
    [Engine::Claude, Engine::Codex, Engine::Kimi, Engine::Deepseek, Engine::Antigravity, Engine::Pi, Engine::Omp, Engine::Opencode];
