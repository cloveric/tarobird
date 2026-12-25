//! `src/runtime/settings-write.ts`
use std::future::Future;

use tb_engine_api::SettingsCancellation;
use tb_js::fs::Flag;
use tb_js::{Map, Res, Value, bail};
use tb_state::state_permissions::STATE_FILE_MODE;

use crate::config_text::config_file_text;
use crate::files::{self, now_ms};

/// `SettingsWriteCancellation`
pub use tb_engine_api::SettingsCancellation as SettingsWriteCancellation;

pub fn assert_settings_write_active(cancel: Option<&SettingsCancellation>) -> Res {
    let Some(cancel) = cancel else { return Ok(()) };
    if let Some(signal) = &cancel.signal {
        signal.throw_if_aborted()?;
    }
    if cancel.deadline_at.is_some_and(|deadline| now_ms() >= deadline) {
        bail!("gateway_call_timeout");
    }
    Ok(())
}

/// Removes the temporary file when the caller stops waiting half way.
struct Temporary(Option<String>);

impl Drop for Temporary {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Runs the end of the commit phase exactly once.
struct Commit(Option<Box<dyn FnOnce()>>);

impl Drop for Commit {
    fn drop(&mut self) {
        if let Some(end) = self.0.take() {
            end();
        }
    }
}

/// Replaces a settings file unless the caller has given up by then.
/// `check_commit` runs last, right before the change becomes irrevocable.
pub async fn write_settings_json_atomically(
    file: &str,
    config: &Map<String, Value>,
    cancel: Option<&SettingsCancellation>,
    check_commit: Option<&dyn Fn() -> Res>,
) -> Res {
    replace_settings_file(file, config, cancel, async { check_commit.map_or(Ok(()), |check| check()) }).await
}

/// The same with a check that may have to wait for something.
pub(crate) async fn replace_settings_file(
    file: &str,
    config: &Map<String, Value>,
    cancel: Option<&SettingsCancellation>,
    check_commit: impl Future<Output = Res>,
) -> Res {
    assert_settings_write_active(cancel)?;
    let temporary = format!("{file}.{}.tmp", tb_js::hash::uuid());
    let mut cleanup = Temporary(Some(temporary.clone()));
    let written = async {
        files::write(&temporary, config_file_text(config), STATE_FILE_MODE, Flag::CreateNew).await?;
        assert_settings_write_active(cancel)?;
        let handle = files::open_writable(&temporary).await?;
        assert_settings_write_active(cancel)?;
        files::sync_and_close(handle, &temporary).await?;
        assert_settings_write_active(cancel)?;
        check_commit.await?;
        let _commit = Commit(cancel.and_then(|cancel| cancel.on_commit_start.as_ref()).map(|start| start()));
        files::rename(&temporary, file).await
    };
    let result = written.await;
    // The rename has moved the file away when everything went well.
    cleanup.0 = None;
    let _ = tb_js::fs::unlink(&temporary).await;
    result
}
