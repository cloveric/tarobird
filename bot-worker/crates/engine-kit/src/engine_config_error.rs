//! A fixed, secret-free error: never include JSON contents or parser excerpts.
use tb_js::JsError;

pub const ENGINE_CONFIG_ERROR_CODE: &str = "engine_config_unreadable";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EngineConfigSetting {
    #[default]
    Permissions,
    Budget,
}

/// `new EngineConfigError(setting)`. Test for it with `error.is("EngineConfigError")`;
/// the property `setting` holds `"permissions"` or `"budget"`.
pub fn engine_config_error(setting: EngineConfigSetting) -> JsError {
    let (name, reason) = match setting {
        EngineConfigSetting::Budget => ("budget", "Bot budget configuration is invalid"),
        EngineConfigSetting::Permissions => ("permissions", "Bot configuration is unreadable or has invalid permission settings"),
    };
    JsError::class(&["EngineConfigError"], format!("{ENGINE_CONFIG_ERROR_CODE}: {reason}; execution blocked until config.json is repaired"))
        .with("setting", name)
}
