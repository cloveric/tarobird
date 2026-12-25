//! Private, operator-owned settings accepted by both the Bot and the shared
//! configuration. Code loading, engine homes and proxies stay out of it.
use tb_js::re;
use tb_js::string::trim;

use tb_engine_kit::env::Env;
use tb_engine_kit::env_parser::parse_env_value;

pub const INTEGRATION_ENV_KEYS: [&str; 20] = [
    "ASR_HTTP_URL",
    "ASR_CLI_PYTHON",
    "ASR_CLI_SCRIPT",
    "ASR_MODEL_PATH",
    "ASR_HTTP_TIMEOUT_MS",
    "ASR_HTTP_RETRY_WINDOW_MS",
    "ASR_HTTP_RETRY_DELAY_MS",
    "ASR_CHUNK_AFTER_SECONDS",
    "ASR_CHUNK_SECONDS",
    "ASR_CLI_CHUNK_SECONDS",
    "ASR_UNKNOWN_DURATION_DIRECT_MAX_BYTES",
    "ASR_MAX_AUDIO_SECONDS",
    "ASR_SERVICE_COMMAND",
    "ASR_RESTART_AFTER_FAILURES",
    "ASR_RESTART_COOLDOWN_MS",
    "TINGWU_ASR_DIR",
    "ASR_CLOUD_MODE",
    "ASR_CLOUD_THRESHOLD_SECONDS",
    "ASR_CLOUD_TASK_TIMEOUT_SECONDS",
    "ASR_CLOUD_JOB_RETENTION_DAYS",
];

/// Reads `integrations.env` with the quoting rules of `.env`; shell
/// expressions are never evaluated.
pub fn parse_integration_environment(content: &str) -> Env {
    let entry = |line: &str| {
        let (key, value) = line.split_once('=')?;
        let key = trim(key);
        INTEGRATION_ENV_KEYS.contains(&key).then(|| (key.to_owned(), parse_env_value(trim(value))))
    };
    re!(r"\r?\n").split(content).into_iter().filter_map(entry).collect()
}
