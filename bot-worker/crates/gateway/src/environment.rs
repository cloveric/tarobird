//! `src/gateway/environment.ts`
use tb_engine_kit::Env;
use tb_js::path::join;
use tb_js::{Res, blocking, fs};

use tb_engine_kit::env_parser::{CORE_BRIDGE_RUNTIME_ENV_KEYS, parse_core_env_extras, parse_core_env_file};
use tb_media::integration_environment::parse_integration_environment;
use tb_media::shared_local_asr::{can_share_local_asr, is_default_asr_install};

pub const GATEWAY_LEGACY_IDENTITY_KEYS: [&str; 8] = [
    "CCTB_LARK_STATE_DIR",
    "CODEX_TELEGRAM_STATE_DIR",
    "CCTB_LARK_INSTANCE",
    "CODEX_TELEGRAM_INSTANCE",
    "TAROCUB_INSTANCE",
    "CCTB_LARK_ACTIVE_TURN",
    "CCTB_LARK_ACTIVE_INSTANCE",
    "CCTB_LARK_ACTIVE_STATE_DIR",
];
const TURN_KEYS: [&str; 5] =
    ["TAROBOT_SEARCH_CREDENTIAL_FALLBACK", "TAROBOT_MESSAGE_ID", "TAROBOT_ACTIVE_TURN", "TAROBOT_ACTIVE_INSTANCE", "TAROBOT_ACTIVE_STATE_DIR"];
const SETTING_ALIASES: [(&str, &str); 3] = [
    ("TAROBOT_ALLOW_ANY_FILE_PATH", "CCTB_LARK_ALLOW_ANY_FILE_PATH"),
    ("TAROBOT_INBOUND_FILE_RETENTION_DAYS", "LARK_INBOUND_FILE_RETENTION_DAYS"),
    ("TAROBOT_ELEMENT_STREAM", "CCTB_LARK_ELEMENT_STREAM"),
];

/// Settings under their present names; the old name gives way to the new one.
fn canonical_settings(mut values: Env) -> Env {
    for (key, old) in SETTING_ALIASES {
        if let Some(value) = values.remove(old)
            && !values.has(key)
        {
            values.set(key, value);
        }
    }
    values
}

pub struct GatewayEnvironment {
    pub env: Env,
    /// The speech recognition settings are those our installer wrote.
    pub default_asr_install: bool,
}

/// The environment of an App worker: its own state files first, then what the
/// operator set for all Bots. The historical `lark.env` stays readable.
pub async fn load_gateway_configuration(state_dir: &str, bot_id: &str, base: &Env) -> Res<GatewayEnvironment> {
    let mut env = canonical_settings(base.clone());
    env.set("TAROBOT_STATE_DIR", state_dir);
    env.set("TAROBOT_INSTANCE", bot_id);
    // Never inherit another Bot's identity into an App worker.
    for key in GATEWAY_LEGACY_IDENTITY_KEYS.iter().chain(&TURN_KEYS) {
        env.remove(key);
    }
    let mut default_asr_install = false;
    let home = base.get("HOME").or_else(|| base.get("USERPROFILE"));
    let mut files = vec![join(&[state_dir, "bot.env"]), join(&[state_dir, "lark.env"])];
    if let Some(home) = home.filter(|home| !home.is_empty()) {
        files.extend([join(&[home, ".tarobot", "integrations.env"]), join(&[home, ".cctb", "shared.env"])]);
    }
    for (index, file) in files.iter().enumerate() {
        let Some(text) = fs::optional(fs::read_text(file).await)? else { continue };
        let mut values = parse_core_env_extras(&text, None);
        // These are settings owned by the operator, never process controls.
        if index < 3 {
            values.assign(&parse_integration_environment(&text));
        }
        if let (2, Some(home)) = (index, home)
            && can_share_local_asr(&env)
        {
            let (home, settings) = (home.to_owned(), values.clone());
            default_asr_install = blocking(move || is_default_asr_install(&home, &settings)).await?;
        }
        if index < 2 {
            let settings = parse_core_env_file(&text);
            for key in CORE_BRIDGE_RUNTIME_ENV_KEYS {
                if let Some(value) = settings.get(key) {
                    values.set(key, value);
                }
            }
        }
        for (key, value) in canonical_settings(values).iter() {
            if !env.has(key) {
                env.set(key, value);
            }
        }
    }
    Ok(GatewayEnvironment { env, default_asr_install })
}
