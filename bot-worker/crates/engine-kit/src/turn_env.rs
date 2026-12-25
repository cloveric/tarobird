//! Which of a turn's extra variables an engine process may see.
use crate::env::Env;

const ALLOWED_TURN_EXTRA_ENV_KEYS: [&str; 14] = [
    "CCTB_SEND_URL",
    "CCTB_SEND_TOKEN",
    "CCTB_SEND_COMMAND",
    "TAROBOT_MESSAGE_ID",
    "TAROBOT_HOST_DIR",
    "TAROBOT_CLI_ENTRYPOINT",
    "TAROBOT_NODE_EXECUTABLE",
    "TAROBOT_ACTIVE_TURN",
    "TAROBOT_ACTIVE_INSTANCE",
    "TAROBOT_ACTIVE_STATE_DIR",
    "CCTB_LARK_ACTIVE_TURN",
    "CCTB_LARK_ACTIVE_INSTANCE",
    "CCTB_LARK_ACTIVE_STATE_DIR",
    "PATH",
];

const DEPRECATED_TURN_EXTRA_ENV_KEYS: [&str; 2] = ["CCTB_CRON_URL", "CCTB_CRON_TOKEN"];

pub fn merge_allowed_turn_extra_env(child_env: &Env, extra_env: Option<&[(String, String)]>) -> Env {
    let mut merged = child_env.clone();
    for key in DEPRECATED_TURN_EXTRA_ENV_KEYS {
        merged.remove(key);
    }
    for (key, value) in extra_env.unwrap_or_default() {
        if ALLOWED_TURN_EXTRA_ENV_KEYS.contains(&key.as_str()) {
            merged.set(key, value);
        }
    }
    merged
}
