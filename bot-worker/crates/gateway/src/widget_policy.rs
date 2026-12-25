//! `src/runtime/widget-policy.ts`: whether this Host allows widgets.
use std::io::Read;
use std::path::{Path, PathBuf};

use tb_js::hash::sha256_hex;
use tb_js::{Res, Value, schema, z};

const MAX_BYTES: u64 = 32 * 1024;

schema! {
    fn host_widget_policy_schema() = z::object([
        ("format", z::literal(1)),
        ("revision", z::string()),
        ("enabled", z::boolean()),
        (
            "receipts",
            z::array(z::object([("requestId", z::string()), ("digest", z::string()), ("revision", z::string())])).max(32),
        ),
    ])
    .strict();
}

#[derive(Debug, Default, PartialEq)]
pub struct WidgetPolicyReadError {
    /// Names a damaged file, so that a repair replaces only what was seen.
    pub recovery_revision: Option<String>,
}

pub fn widget_policy_file(host_dir: &Path) -> PathBuf {
    host_dir.join("widget-settings.json")
}

/// Tiny bounded host policy, read at turn/call boundaries. Never poll or cache a
/// stale enable decision across processes. Missing preserves the existing default.
pub fn read_host_widget_policy(host_dir: &Path) -> Result<Option<Value>, WidgetPolicyReadError> {
    let refused = |_| WidgetPolicyReadError::default();
    let file = widget_policy_file(host_dir);
    let expected = match std::fs::symlink_metadata(&file) {
        Ok(info) => info,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(WidgetPolicyReadError::default()),
    };
    if !expected.is_file() {
        return Err(WidgetPolicyReadError::default());
    }
    let opened = match tb_js::fs::open_no_follow(&file) {
        Ok(opened) => opened,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(WidgetPolicyReadError::default()),
    };
    let info = opened.metadata().map_err(refused)?;
    if !info.is_file() || info.len() > MAX_BYTES {
        return Err(WidgetPolicyReadError::default());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if info.ino() != expected.ino() || info.dev() != expected.dev() || Some(info.uid()) != tb_js::fs::uid() || info.mode() & 0o077 != 0 {
            return Err(WidgetPolicyReadError::default());
        }
    }
    let mut content = Vec::new();
    opened.take(MAX_BYTES + 1).read_to_end(&mut content).map_err(refused)?;
    if content.len() as u64 > MAX_BYTES {
        return Err(WidgetPolicyReadError::default());
    }
    let damaged = || WidgetPolicyReadError { recovery_revision: Some(format!("damaged-{}", sha256_hex(&content))) };
    let raw: Res<Value> = tb_js::json::parse(&String::from_utf8_lossy(&content));
    let raw = raw.map_err(|_| damaged())?;
    // Never overwrite a newer or unknown policy format through this client.
    if raw.get("format").is_some_and(|format| format.as_f64() != Some(1.0)) {
        return Err(WidgetPolicyReadError::default());
    }
    host_widget_policy_schema().parse(&raw).map(Some).map_err(|_| damaged())
}

pub fn widgets_enabled_in(host_dir: &Path) -> bool {
    match read_host_widget_policy(host_dir) {
        Ok(policy) => policy.is_none_or(|policy| policy["enabled"] == true),
        Err(_) => false,
    }
}

pub fn widgets_enabled() -> bool {
    match std::env::var_os("TAROBOT_HOST_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => widgets_enabled_in(Path::new(&dir)),
        None => true,
    }
}
