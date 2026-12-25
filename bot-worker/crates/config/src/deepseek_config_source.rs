//! `src/runtime/deepseek-config-source.ts`
use tb_engine_kit::env::{Env, Platform};
use tb_engine_kit::paths::HOST;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{JsError, Res, Value, fs, re};
use tokio::io::AsyncReadExt;

use crate::config::resolve_deep_seek_home;
use crate::files::open_to_read;

pub const DEEPSEEK_DESKTOP_SOURCE_UNAVAILABLE: &str = "deepseek_desktop_source_unavailable";

/// Whose DeepSeek Harness profile a Bot uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DeepSeekConfigSource {
    #[default]
    Web,
    Desktop,
}

impl DeepSeekConfigSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Desktop => "desktop",
        }
    }
    /// The value of `deepseekConfigSource` in `config.json`.
    pub fn from_config(value: Option<&Value>) -> Option<Self> {
        value.and_then(Value::as_str).and_then(Self::from_name)
    }
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "web" => Some(Self::Web),
            "desktop" => Some(Self::Desktop),
            _ => None,
        }
    }
}

pub const DEEPSEEK_DESKTOP_SOURCE_ERROR: &str = "DeepSeekDesktopSourceError";

/// `new DeepSeekDesktopSourceError()`; test for it with `error.is(DEEPSEEK_DESKTOP_SOURCE_ERROR)`.
pub fn deep_seek_desktop_source_error() -> JsError {
    JsError::class(
        &[DEEPSEEK_DESKTOP_SOURCE_ERROR],
        "DeepSeek Harness Desktop configuration is unavailable. Open DeepSeek Harness Desktop on this Host to initialize its profile. For a separate Desktop DSH_HOME, set TAROBOT_DSH_DESKTOP_HOME on the TaroBird Host.",
    )
}

/// Desktop uses the normal Harness home unless it was launched with its own DSH_HOME.
/// Electron userData stores shell preferences, not the Harness profile. Require the
/// manifest created by Desktop, since an existing directory alone proves nothing.
pub async fn resolve_deep_seek_config_home(env: &Env, source: DeepSeekConfigSource) -> Res<String> {
    let web_home = resolve_deep_seek_home(env)?;
    if source == DeepSeekConfigSource::Web {
        return Ok(web_home);
    }
    let explicit = env.lookup("TAROBOT_DSH_DESKTOP_HOME", Platform::current()).map(trim).filter(|home| !home.is_empty());
    let candidates = match explicit {
        Some(home) => vec![re!(r#"^"(.*)"$"#).replace(home, "$1")],
        None => {
            let mut plain = env.clone();
            plain.remove("DSH_HOME");
            vec![web_home, resolve_deep_seek_home(&plain)?]
        }
    };
    for (index, home) in candidates.iter().enumerate() {
        if HOST.is_absolute(home) && !candidates[..index].contains(home) && has_desktop_profile(home).await {
            return fs::realpath(home).await;
        }
    }
    Err(deep_seek_desktop_source_error())
}

async fn has_desktop_profile(home: &str) -> bool {
    const LIMIT: usize = 256 * 1024;
    let read = async {
        let (mut file, info) = open_to_read(&HOST.join(&[home, "profiles", "desktop", "package.json"])).await.ok()?;
        if !info.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        (&mut file).take(LIMIT as u64).read_to_end(&mut bytes).await.ok()?;
        if bytes.len() == LIMIT { None } else { tb_js::json::parse(&String::from_utf8_lossy(&bytes)).ok() }
    };
    let Some(manifest) = read.await else { return false };
    let bundles = manifest.prop("dsh").and_then(|dsh| dsh.prop("profile")).and_then(|profile| profile.arr_prop("bundles"));
    bundles.is_some_and(|bundles| !bundles.is_empty() && bundles.iter().all(|bundle| bundle.as_str().is_some_and(|name| !name.is_empty())))
}
