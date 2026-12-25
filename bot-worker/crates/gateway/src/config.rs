//! `src/gateway/config.ts`
use tb_js::json::ValueExt;
use tb_js::path::join;
use tb_js::{Res, fs, json, schema, z};

schema! {
    pub fn gateway_config_schema() = z::object([
        ("enabled", z::boolean().default(false)),
        ("hubUrl", z::string().url().default("ws://127.0.0.1:8788/instance")),
        ("secretPath", z::string().min(1).optional()),
        ("alertChatId", z::string().regex("^oc_[A-Za-z0-9_-]+$", "").optional()),
    ]);
    fn file_schema() = z::object([("gateway", gateway_config_schema().optional())]);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayConfig {
    pub enabled: bool,
    pub hub_url: String,
    pub secret_path: Option<String>,
    pub alert_chat_id: Option<String>,
}

/// Reads the `gateway` section of the Bot's `config.json`.
pub async fn read_gateway_config(state_dir: &str) -> Res<GatewayConfig> {
    let raw = match fs::read_text(join(&[state_dir, "config.json"])).await {
        Ok(text) => json::parse(&text)?,
        Err(error) if fs::is_missing(&error) => json!({}),
        Err(error) => return Err(error),
    };
    let section = match file_schema().parse(&raw)?.prop("gateway") {
        Some(section) => section.clone(),
        None => gateway_config_schema().parse(&json!({}))?,
    };
    let text = |key: &str| section.str_prop(key).map(str::to_owned);
    Ok(GatewayConfig {
        enabled: section.bool_prop("enabled") == Some(true),
        hub_url: text("hubUrl").unwrap_or_default(),
        secret_path: text("secretPath"),
        alert_chat_id: text("alertChatId"),
    })
}
