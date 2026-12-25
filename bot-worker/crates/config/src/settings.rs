//! What the settings the App reads and writes have in common.
use std::rc::Rc;

use tb_engine_kit::paths::HOST;
use tb_js::hash::sha256_hex;
use tb_js::json::{ValueExt, stringify};
use tb_js::z::Schema;
use tb_js::{JsError, Res, Value, fs, obj};
use tb_protocol::config_file_schema::config_file_schema;

use crate::config_text::parse_config;
use crate::deepseek_config_source::DeepSeekConfigSource;
use crate::instance_config::ConfigFile;
use crate::model_catalog::PreparedDeepSeekCatalog;

/// How many turns run right now. Asked each time, since a turn can start while
/// a request waits for the file.
pub type ActiveTurns = Rc<dyn Fn() -> usize>;

/// Where the DeepSeek models of a settings call come from.
#[derive(Clone, Default)]
pub enum DeepSeekRead {
    /// Read them, however long it takes (`prepared === undefined`).
    #[default]
    Interactive,
    /// Read them within the short deadline of an old Hub (`prepared === null`).
    Short,
    /// They were read before this call.
    Prepared(Rc<PreparedDeepSeekCatalog>),
}

impl DeepSeekRead {
    pub(crate) fn prepared(&self) -> Option<&PreparedDeepSeekCatalog> {
        match self {
            Self::Prepared(prepared) => Some(prepared),
            _ => None,
        }
    }
    pub(crate) fn is_short(&self) -> bool {
        matches!(self, Self::Short)
    }
    /// Whether a prepared list, if there is one, still holds.
    pub(crate) async fn is_current(&self, workspace: &str, config: &ConfigFile) -> Res<bool> {
        match self.prepared() {
            Some(prepared) => (prepared.current)(workspace, DeepSeekConfigSource::from_config(config.get("deepseekConfigSource"))).await,
            None => Ok(true),
        }
    }
}

/// A settings picker must never repair or reset a damaged config, or expose its
/// secrets.
pub(crate) async fn read_config(file: &str, unreadable: &'static str) -> Res<ConfigFile> {
    let config = async { config_file_schema().parse(&parse_config(&fs::read_text(file).await?)?) };
    match config.await {
        Ok(Value::Object(config)) => Ok(config),
        _ => Err(JsError::new(unreadable)),
    }
}

/// The saved engine; Codex is the default.
pub(crate) fn engine_name(config: &ConfigFile) -> &str {
    text(config, "engine").unwrap_or("codex")
}

pub(crate) fn text<'a>(config: &'a ConfigFile, key: &str) -> Option<&'a str> {
    config.get(key).and_then(Value::as_str)
}

/// `config[key] ?? null`
pub(crate) fn or_null(config: &ConfigFile, key: &str) -> Value {
    config.get(key).cloned().unwrap_or_default()
}

/// The folder a Bot works in: its own setting, that of the session it resumed,
/// or the one in its state directory.
pub(crate) fn workspace(config: &ConfigFile, state_dir: &str) -> String {
    let resumed = || config.get("resume").and_then(|resume| resume.str_prop("workspacePath"));
    text(config, "workspacePath").or_else(resumed).map_or_else(|| HOST.join(&[state_dir, "workspace"]), str::to_owned)
}

/// `config.deepseekConfigSource ?? "web"`
pub(crate) fn deepseek_source(config: Option<&ConfigFile>) -> DeepSeekConfigSource {
    config.and_then(|config| DeepSeekConfigSource::from_config(config.get("deepseekConfigSource"))).unwrap_or_default()
}

/// Sets a text, or removes the setting when it is empty.
pub(crate) fn put_text(config: &mut ConfigFile, key: &str, value: &str) {
    if value.is_empty() {
        config.shift_remove(key);
    } else {
        config.insert(key.to_owned(), value.into());
    }
}

/// Every write gets a new nonce, so that a picker opened before it is stale.
pub(crate) fn put_nonce(config: &mut ConfigFile, key: &str) {
    config.insert(key.to_owned(), tb_js::hash::uuid().into());
}

/// Names one state of the settings, so that a late change is refused.
pub(crate) fn revision(parts: &[Value]) -> String {
    sha256_hex(stringify(parts))
}

/// `{ ok: true, settings }`, or `{ ok: false, error }` for an error the App
/// knows. Any other error stays one.
pub(crate) fn answer(result: Res<Value>, known: Schema) -> Res<Value> {
    match result {
        Ok(settings) => Ok(obj! { "ok": true, "settings": settings }),
        Err(error) if known.accepts(&error.message().into()) => Ok(obj! { "ok": false, "error": error.message() }),
        Err(error) => Err(error),
    }
}
