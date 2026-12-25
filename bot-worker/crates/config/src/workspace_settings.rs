//! `src/runtime/workspace-settings.ts`
use tb_engine_kit::paths::HOST;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Res, Value, bail, fs, obj};
use tb_protocol::saved_workspaces::{bot_workspace_error_schema, bot_workspace_patch_schema};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

use crate::instance_config::{ConfigFile, config_path};
use crate::settings::{ActiveTurns, answer, put_nonce, read_config, revision, text};
use crate::settings_write::write_settings_json_atomically;

const UNREADABLE: &str = "workspace_config_unreadable";
const NONCE: &str = "_clientWorkspaceRevision";

fn snapshot(config: &ConfigFile, state_dir: &str, active_turns: usize) -> Value {
    let default_path = HOST.resolve(&[state_dir, "workspace"]);
    let configured = text(config, "workspacePath").map(trim).filter(|path| !path.is_empty());
    let workspace_path = configured.map_or_else(|| default_path.clone(), |path| HOST.resolve(&[path]));
    let revision = revision(&[workspace_path.as_str().into(), text(config, NONCE).into()]);
    obj! { "scope": "bot", "revision": revision, "workspacePath": workspace_path, "defaultWorkspacePath": default_path, "activeTurns": active_turns }
}

/// Read or update a Bot's default workspace in config.json without interrupting
/// active turns or altering existing conversations' pinned folders.
pub async fn workspace_settings(state_dir: &str, active_turns: ActiveTurns, patch: Option<Value>) -> Res<Value> {
    let (file, state_dir) = (config_path(state_dir), state_dir.to_owned());
    let target = file.clone();
    let change = move || async move {
        let mut config = read_config(&file, UNREADABLE).await?;
        let before = snapshot(&config, &state_dir, active_turns());
        let Some(patch) = patch else { return Ok(before) };
        let update = bot_workspace_patch_schema().parse(&patch)?;
        if update.str_prop("revision") != before.str_prop("revision") {
            bail!("workspace_conflict");
        }
        let requested = trim(update.str_prop("workspacePath").unwrap_or_default());
        let next_path = if requested.is_empty() {
            let default_path = before.str_prop("defaultWorkspacePath").unwrap_or_default().to_owned();
            fs::mkdir_all(&default_path, Some(0o700)).await?;
            default_path
        } else {
            let resolved = HOST.resolve(&[requested]);
            if !HOST.is_absolute(requested) || !fs::stat(&resolved).await.is_ok_and(|info| info.is_dir) {
                bail!("workspace_unavailable");
            }
            resolved
        };
        if before.str_prop("workspacePath") == Some(&next_path) {
            return Ok(before);
        }
        config.insert("workspacePath".into(), next_path.into());
        put_nonce(&mut config, NONCE);
        write_settings_json_atomically(&file, &config, None, None).await?;
        Ok(snapshot(&read_config(&file, UNREADABLE).await?, &state_dir, active_turns()))
    };
    answer(with_file_mutex(&target, change, FileMutexOptions::default()).await, bot_workspace_error_schema())
}
