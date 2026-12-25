//! `src/codex/kimi-models.ts`: model choices from Kimi's own `config.toml`.
use tb_engine_kit::env::{Env, Platform};
use tb_engine_kit::paths::HOST;
use tb_engine_kit::toml_text::parse_toml;
use tb_js::json::ValueExt;
use tb_js::object_order::entries;
use tb_js::string::{head16, len16, trim};
use tb_js::{Res, Value, fs, obj, re};
use tokio::io::AsyncReadExt;

use crate::files::open_to_read;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KimiModel {
    pub id: String,
    pub label: Option<String>,
    /// Always starts with `""`, the engine's own default.
    pub efforts: Vec<&'static str>,
    pub default_thinking: Option<String>,
}

impl KimiModel {
    pub fn to_value(&self) -> Value {
        obj! { "id": self.id, "label" ?: self.label.as_ref(), "efforts": self.efforts, "defaultThinking" ?: self.default_thinking.as_ref() }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KimiModelConfig {
    pub default_model: Option<String>,
    pub models: Vec<KimiModel>,
}

impl KimiModelConfig {
    pub fn to_value(&self) -> Value {
        obj! { "defaultModel" ?: self.default_model.as_ref(), "models": self.models.iter().map(KimiModel::to_value).collect::<Vec<_>>() }
    }
}

const LEVELS: [&str; 3] = ["low", "high", "max"];
const MAX_BYTES: u64 = 1024 * 1024;

fn is_model_id(text: &str) -> bool {
    !text.is_empty() && len16(text) <= 128 && !re!(r"[\s\p{Cc}]", "u").test(text)
}

fn lists(value: &Value, key: &str, wanted: &str) -> bool {
    value.arr_prop(key).is_some_and(|items| items.iter().any(|item| item == wanted))
}

/// Whether the owner's configuration runs commands on Kimi events. `None`: a file that cannot be read says nothing.
pub async fn read_kimi_configures_hooks(env: &Env, home: Option<&str>) -> Option<bool> {
    let config = read_config(env, home).await?;
    Some(match config.prop("hooks") {
        Some(Value::Array(hooks)) => !hooks.is_empty(),
        hooks => hooks.is_some(),
    })
}

/// Only expose model metadata.
/// Read fresh so native /model and catalog updates take effect at safe boundaries.
pub async fn read_kimi_model_config(env: &Env, home: Option<&str>) -> KimiModelConfig {
    // Missing/old/malformed configuration leaves native ACP in charge.
    read_config(env, home).await.map(|config| read_models(&config)).unwrap_or_default()
}

/// config.toml also contains provider credentials: this result stays in this file.
/// Bound the read, reject special files, and allow ordinary config symlinks.
async fn read_config(env: &Env, home: Option<&str>) -> Option<Value> {
    // Never echo TOML parse errors: they may contain credentials from nearby lines.
    read(env, home).await.ok().flatten()
}

async fn read(env: &Env, home: Option<&str>) -> Res<Option<Value>> {
    let set = |name: &str| env.lookup(name, Platform::current());
    let home = home.or_else(|| set("KIMI_CODE_HOME")).map(str::to_owned).unwrap_or_else(|| {
        let user = set("HOME").or_else(|| set("USERPROFILE")).map_or_else(tb_js::path::home, str::to_owned);
        HOST.join(&[&user, ".kimi-code"])
    });
    let file = fs::realpath(HOST.join(&[&home, "config.toml"])).await?;
    let (handle, info) = open_to_read(&file).await?;
    if !info.is_file() || info.len() > MAX_BYTES {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    handle.take(info.len() + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > info.len() {
        return Ok(None);
    }
    Ok(Some(Value::Object(parse_toml(&String::from_utf8_lossy(&bytes))?)))
}

fn read_models(config: &Value) -> KimiModelConfig {
    let thinking_off = config.obj_prop("thinking").is_some_and(|thinking| thinking.get("enabled") == Some(&Value::Bool(false)));
    let listed = config.obj_prop("models").map(entries).unwrap_or_default();
    let models = listed.into_iter().take(512).filter_map(|(id, model)| read_model(id, model, thinking_off)).collect();
    let default_model = config.str_prop("default_model").filter(|model| is_model_id(model)).map(str::to_owned);
    KimiModelConfig { default_model, models }
}

fn read_model(id: &str, model: &Value, thinking_off: bool) -> Option<KimiModel> {
    if !is_model_id(id) || !model.str_prop("model").is_some_and(is_model_id) || model.str_prop("provider").is_none() {
        return None;
    }
    let mut efforts = vec![""];
    efforts.extend(LEVELS.into_iter().filter(|level| lists(model, "support_efforts", level)));
    let always_thinking = lists(model, "capabilities", "always_thinking");
    let default_effort = model.str_prop("default_effort").filter(|effort| !effort.is_empty() && efforts.contains(effort));
    let default_thinking = if lists(model, "capabilities", "thinking") && !always_thinking && thinking_off {
        Some("off")
    } else {
        default_effort.or_else(|| (always_thinking && efforts.len() == 1).then_some("on"))
    };
    let label = model.str_prop("display_name").map(|name| {
        let clean = re!(r"[\x00-\x1f\x7f]", "g").replace_all(name, " ");
        head16(trim(&clean), 160).to_owned()
    });
    Some(KimiModel { id: id.to_owned(), label: label.filter(|label| !label.is_empty()), default_thinking: default_thinking.map(str::to_owned), efforts })
}
