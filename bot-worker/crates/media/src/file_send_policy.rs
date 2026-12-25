use tb_config::instance_config::{ReadOptions, read_validated_config_file};
use tb_engine_kit::env::Env;
use tb_engine_kit::env_parser::parse_core_env_file;
use tb_js::string::trim;
use tb_js::{Res, Value, fs, path, re};
use tb_protocol::permission_options::{PermissionChoice, current_permission};

fn setting(env: &Env) -> Option<String> {
    env.get("TAROBOT_ALLOW_ANY_FILE_PATH").or_else(|| env.get("CCTB_LARK_ALLOW_ANY_FILE_PATH")).map(str::to_owned)
}

/// Whether files outside the workspace may be sent. App and headless delivery
/// share the Bot's effective permission. It is read at delivery time, so that
/// an earlier Bypass turn does not outlive a later downgrade. An explicit zero
/// can narrow full access; no variable can widen a lesser mode.
///
/// The original also reads the variable from `process.env`; pass
/// `Env::current()` for that.
pub async fn app_any_file_path_allowed(state_dir: Option<&str>, env: &Env) -> bool {
    let Some(state_dir) = state_dir.filter(|dir| !dir.is_empty()) else { return false };
    // Unreadable or corrupt permissions never imply full access.
    allowed(state_dir, env).await.unwrap_or(false)
}

async fn allowed(state_dir: &str, env: &Env) -> Res<bool> {
    let config = read_validated_config_file(&path::join(&[state_dir, "config.json"]), ReadOptions::execution()).await?;
    let engine = config.get("engine").and_then(Value::as_str).unwrap_or("codex");
    if current_permission(engine, &config) != PermissionChoice::Bypass {
        return Ok(false);
    }
    let mut value = setting(env);
    for name in ["bot.env", "lark.env"] {
        if value.is_none()
            && let Some(text) = fs::optional(fs::read_text(path::join(&[state_dir, name])).await)?
        {
            value = setting(&parse_core_env_file(&text));
        }
    }
    Ok(value.is_none_or(|value| re!(r"^(?:1|true|yes|on)$", "i").test(trim(&value))))
}
