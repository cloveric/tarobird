//! `src/runtime/permissions-settings.ts`
use tb_engine_api::Engine;
use tb_js::json::ValueExt;
use tb_js::{Res, Value, bail, obj};
use tb_protocol::permission_options::{PermissionChoice, apply_permission, current_permission, default_permission, permission_options, permission_runtime};
use tb_protocol::permissions::{permission_error_schema, permission_patch_schema};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

use crate::instance_config::{ConfigFile, config_path};
use crate::settings::{ActiveTurns, answer, engine_name, or_null, put_nonce, read_config, revision, text};
use crate::settings_write::write_settings_json_atomically;

const UNREADABLE: &str = "permissions_config_unreadable";

fn snapshot(config: &ConfigFile, runtime_engine: Engine, active_turns: usize) -> Res<Value> {
    let engine = engine_name(config);
    if engine != runtime_engine.as_str() {
        bail!("permissions_engine_changed");
    }
    let mut parts = vec![engine.into()];
    parts.extend(
        ["approvalMode", "claudePermissionMode", "kimiAutoNeverAskAcknowledged", "codexRuntime", "_clientPermissionsRevision"].map(|key| or_null(config, key)),
    );
    parts.extend(text(config, "antigravityRuntime").map(Value::from));
    parts.extend(config.get("antigravityAcpLegacyTurnApproval").filter(|approval| approval.truthy()).map(|_| true.into()));
    Ok(obj! {
        "scope": "bot", "revision": revision(&parts), "engine": engine, "choice": current_permission(engine, config).as_str(),
        "defaultChoice": default_permission(engine).as_str(), "choices": permission_options(engine, permission_runtime(engine, config)),
        "activeTurns": active_turns,
    })
}

/// Same Bot-level config and file mutex as other settings. Never touches session bindings
/// or live workers: each native adapter reads this at its next safe boundary.
pub async fn permission_settings(state_dir: &str, engine: Engine, active_turns: ActiveTurns, patch: Option<Value>) -> Res<Value> {
    let file = config_path(state_dir);
    let target = file.clone();
    let change = move || async move {
        let mut config = read_config(&file, UNREADABLE).await?;
        let before = snapshot(&config, engine, active_turns())?;
        let Some(patch) = patch else { return Ok(before) };
        let update = permission_patch_schema().parse(&patch)?;
        if update.str_prop("revision") != before.str_prop("revision") {
            bail!("permissions_conflict");
        }
        let offered = before.arr_prop("choices").into_iter().flatten().any(|option| option.prop("id") == update.prop("choice"));
        let choice = update.str_prop("choice").and_then(PermissionChoice::from_name).filter(|_| offered);
        let Some(choice) = choice else { bail!("permissions_incompatible") };
        let idle = || if active_turns() > 0 { bail!("permissions_busy") } else { Ok(()) };
        idle()?;
        apply_permission(&mut config, engine.as_str(), choice)?;
        put_nonce(&mut config, "_clientPermissionsRevision");
        // A new run can start while this request waits for the file mutex or
        // writes the temporary file. Never rely on the RPC's old idle snapshot.
        write_settings_json_atomically(&file, &config, None, Some(&idle)).await?;
        snapshot(&read_config(&file, UNREADABLE).await?, engine, active_turns())
    };
    answer(with_file_mutex(&target, change, FileMutexOptions::default()).await, permission_error_schema())
}
