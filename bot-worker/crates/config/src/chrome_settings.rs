//! `src/runtime/chrome-settings.ts`
use tb_engine_api::Engine;
use tb_js::json::ValueExt;
use tb_js::{Res, Value, bail, obj};
use tb_protocol::chrome::{chrome_error_schema, chrome_patch_schema};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

use crate::config_text::is_true;
use crate::instance_config::{ConfigFile, config_path};
use crate::settings::{ActiveTurns, answer, engine_name, or_null, put_nonce, read_config, revision};
use crate::settings_write::write_settings_json_atomically;

const UNREADABLE: &str = "chrome_config_unreadable";

fn snapshot(config: &ConfigFile, runtime_engine: Engine, active_turns: usize) -> Res<Value> {
    let engine = engine_name(config);
    if engine != runtime_engine.as_str() {
        bail!("chrome_engine_changed");
    }
    if engine != "claude" {
        bail!("chrome_unsupported");
    }
    let enabled = is_true(config.get("claudeChrome"));
    let revision = revision(&[engine.into(), enabled.into(), or_null(config, "_clientChromeRevision")]);
    Ok(obj! { "scope": "bot", "engine": engine, "enabled": enabled, "revision": revision, "activeTurns": active_turns })
}

/// Changes only this Bot's launch policy, never the shared Claude/Chrome profile.
/// Native workers apply it between turns while retaining their session ID.
pub async fn chrome_settings(state_dir: &str, engine: Engine, active_turns: ActiveTurns, patch: Option<Value>) -> Res<Value> {
    let file = config_path(state_dir);
    let target = file.clone();
    let change = move || async move {
        let mut config = read_config(&file, UNREADABLE).await?;
        let before = snapshot(&config, engine, active_turns())?;
        let Some(patch) = patch else { return Ok(before) };
        let update = chrome_patch_schema().parse(&patch)?;
        if update.str_prop("revision") != before.str_prop("revision") {
            bail!("chrome_conflict");
        }
        let enabled = is_true(update.prop("enabled"));
        if before.bool_prop("enabled") == Some(enabled) {
            return Ok(before);
        }
        config.insert("claudeChrome".into(), enabled.into());
        put_nonce(&mut config, "_clientChromeRevision");
        write_settings_json_atomically(&file, &config, None, None).await?;
        snapshot(&read_config(&file, UNREADABLE).await?, engine, active_turns())
    };
    answer(with_file_mutex(&target, change, FileMutexOptions::default()).await, chrome_error_schema())
}
