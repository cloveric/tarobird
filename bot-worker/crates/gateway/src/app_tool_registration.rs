//! `src/gateway/app-tool-registration.ts`: which tool contract an engine
//! session was started with. The files outlive this program and are shared with
//! the TypeScript worker.
use tb_js::hash::sha256_hex;
use tb_js::json::ValueExt;
use tb_js::{Res, Value, bail, obj, path, schema, z};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::json_store::JsonStore;

schema! {
    fn registration_schema() = z::object([("toolVersion", z::string().min(1).max(256))]).nullable();
}

fn registration_path(state_dir: &str, id: &str) -> String {
    path::join(&[state_dir, "app-tool-threads", &format!("{}.json", sha256_hex(id))])
}

/// The version stored for one session. Reading a file that was never written
/// gives `None`.
#[derive(Clone)]
pub struct AppToolRegistration(JsonStore<Value>);

impl AppToolRegistration {
    pub fn new(state_dir: &str, id: &str) -> Self {
        Self(JsonStore::new(registration_path(state_dir, id), |value| registration_schema().parse(&value)))
    }

    pub async fn read(&self) -> Res<Option<String>> {
        Ok(self.0.read(Value::Null).await?.str_prop("toolVersion").map(str::to_owned))
    }

    pub async fn write(&self, tool_version: &str) -> Res {
        self.0.write(&obj! { "toolVersion": tool_version }).await
    }
}

/// Missing is a legacy/native-only thread. Unreadable is not missing: a fork
/// must not silently lose the exact tool contract persisted by its source.
pub async fn capture_app_tool_version(state_dir: &str, source: &str) -> Res<Option<String>> {
    AppToolRegistration::new(state_dir, source).read().await
}

/// Retryable local finalization, before the new App binding is made usable.
/// Copy only the version, never a turn context, permission or delivery receipt.
pub async fn inherit_app_tool_version(state_dir: &str, destination: &str, version: Option<&str>) -> Res {
    let store = AppToolRegistration::new(state_dir, destination);
    let version = version.map(str::to_owned);
    let finalize = async move {
        let current = store.read().await?;
        if current.is_some() && current != version {
            bail!("history_app_tools_conflict");
        }
        match version.filter(|_| current.is_none()) {
            Some(version) => store.write(&version).await,
            None => Ok(()),
        }
    };
    let options = FileMutexOptions { wait_timeout_ms: Some(10_000.0), ..FileMutexOptions::default() };
    with_file_mutex(&registration_path(state_dir, destination), move || finalize, options).await
}
