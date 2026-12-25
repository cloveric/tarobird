//! Where recordings may be transcribed, as chosen for the whole Host.
use std::borrow::Cow;
use std::io::Read;

use tb_js::json::{ValueExt, number_text, parse};
use tb_js::string::trim;
use tb_js::{JsError, Res, Value, path, schema, z};

use crate::files_io::{open_no_follow, stat_file};
use tb_engine_kit::env::Env;
use tb_protocol::voice_settings::voice_routing_mode_schema;
use tb_state::os;

const MAX_BYTES: u64 = 32_768;

schema! {
    fn receipt_schema() = z::object([
        ("requestId", z::string()), ("digest", z::string()), ("revision", z::string()), ("at", z::number()), ("actor", z::string()),
    ]);
    fn policy_schema() = z::object([
        ("revision", z::string()), ("directory", z::string()),
        ("thresholdSeconds", z::number().int().min(60).max(7200)), ("receipts", z::array(receipt_schema()).max(32)),
    ]);
    fn stored_policy_schema() = z::union([
        policy_schema().extend([("format", z::literal(2)), ("mode", voice_routing_mode_schema())]).strict(),
        policy_schema().extend([("format", z::literal(1)), ("enabled", z::boolean())]).strict(),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceMode {
    Local,
    Cloud,
    Auto,
}

impl VoiceMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Cloud => "cloud",
            Self::Auto => "auto",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HostVoicePolicy {
    pub revision: String,
    pub directory: String,
    pub threshold_seconds: i64,
    pub receipts: Vec<Value>,
    pub mode: VoiceMode,
}

/// `hostVoicePolicySchema.parse(data)`: format 1 becomes format 2.
pub fn parse_host_voice_policy(data: &Value) -> Res<HostVoicePolicy> {
    let data = stored_policy_schema().parse(data)?;
    let text = |name: &str| data.str_prop(name).unwrap_or("").to_owned();
    let mode = match data.bool_prop("enabled") {
        Some(true) => VoiceMode::Auto,
        Some(false) => VoiceMode::Local,
        None => match data.str_prop("mode") {
            Some("cloud") => VoiceMode::Cloud,
            Some("auto") => VoiceMode::Auto,
            _ => VoiceMode::Local,
        },
    };
    Ok(HostVoicePolicy {
        revision: text("revision"),
        directory: text("directory"),
        threshold_seconds: data.i64_prop("thresholdSeconds").unwrap_or(0),
        receipts: data.arr_prop("receipts").cloned().unwrap_or_default(),
        mode,
    })
}

pub fn voice_policy_file(host_dir: &str) -> String {
    path::join(&[host_dir, "voice-settings.json"])
}

/// Legacy configuration is case-insensitive; unknown explicit modes must not
/// grant upload permission. An absent mode preserves threshold-based routing.
pub fn legacy_voice_mode(mode: Option<&str>, directory: Option<&str>) -> VoiceMode {
    if trim(directory.unwrap_or("")).is_empty() {
        return VoiceMode::Local;
    }
    match trim(mode.unwrap_or("")).to_lowercase().as_str() {
        "" | "auto" => VoiceMode::Auto,
        "cloud" => VoiceMode::Cloud,
        _ => VoiceMode::Local,
    }
}

/// `reason` is one of `file`, `permissions`, `oversized`, `format`, `future`
/// and `unreadable`, and can be read back with `get_str("reason")`.
fn read_error(reason: &str) -> JsError {
    JsError::class(&["VoicePolicyReadError"], format!("voice_settings_unavailable_{reason}")).with("reason", reason)
}

/// A tiny bounded, private, regular file. Missing means legacy configuration;
/// unreadable or corrupt is different and must never re-enable an old cloud
/// route.
pub fn read_host_voice_policy(host_dir: &str) -> Res<Option<HostVoicePolicy>> {
    let file = voice_policy_file(host_dir);
    let expected = match std::fs::symlink_metadata(&file) {
        Ok(info) => tb_js::fs::describe(&info),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(read_error("unreadable")),
    };
    if !expected.is_file || expected.is_symlink {
        return Err(read_error("file"));
    }
    let handle = match open_no_follow(&file).map_err(JsError::from) {
        Ok(handle) => handle,
        Err(error) if error.has_code("ENOENT") => return Ok(None),
        Err(_) => return Err(read_error("unreadable")),
    };
    let info = stat_file(&handle).map_err(|_| read_error("format"))?;
    // Without a handle Windows does not tell the number of a file (0).
    let replaced = expected.ino > 0 && (info.ino, info.dev) != (expected.ino, expected.dev);
    if !info.is_file || replaced {
        return Err(read_error("file"));
    }
    if info.size > MAX_BYTES {
        return Err(read_error("oversized"));
    }
    if cfg!(unix) && (Some(info.uid) != os::uid() || info.mode & 0o077 != 0) {
        return Err(read_error("permissions"));
    }
    let mut bytes = Vec::new();
    handle.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|_| read_error("format"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(read_error("oversized"));
    }
    let data = parse(&String::from_utf8_lossy(&bytes)).map_err(|_| read_error("format"))?;
    if data.f64_prop("format").is_some_and(|format| format > 2.0) {
        return Err(read_error("future"));
    }
    parse_host_voice_policy(&data).map(Some).map_err(|_| read_error("format"))
}

/// Only a Hub-launched worker supplies TAROBOT_HOST_DIR. Read on each new
/// transcription and prompt, so saving never restarts an active task.
pub fn host_voice_environment(env: &Env) -> Cow<'_, Env> {
    let Some(host_dir) = env.get("TAROBOT_HOST_DIR").filter(|dir| !dir.is_empty()) else { return Cow::Borrowed(env) };
    let mut changed = match read_host_voice_policy(host_dir) {
        Ok(None) => return Cow::Borrowed(env),
        Ok(Some(policy)) => {
            let mut changed = env.clone();
            changed.set("ASR_CLOUD_MODE", policy.mode.as_str());
            changed.set("ASR_CLOUD_THRESHOLD_SECONDS", number_text(policy.threshold_seconds as f64));
            if policy.mode != VoiceMode::Local {
                changed.set("TINGWU_ASR_DIR", policy.directory);
                return Cow::Owned(changed);
            }
            changed
        }
        // Preserve local transcription if the policy is damaged; never guess
        // permission to upload audio. The settings page reports the problem.
        Err(_) => env.clone(),
    };
    changed.set("TINGWU_ASR_DIR", "");
    Cow::Owned(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Temp;
    use tb_js::json;

    fn policy(mode: &str) -> Value {
        json!({ "format": 2, "revision": "r", "directory": "/cloud", "thresholdSeconds": 900, "receipts": [], "mode": mode })
    }
    fn save(temp: &Temp, text: &str) {
        let file = temp.write("voice-settings.json", text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let _ = file;
    }
    fn reason(temp: &Temp) -> String {
        read_host_voice_policy(&temp.0).unwrap_err().get_str("reason").unwrap()
    }

    #[test]
    fn reads_both_formats_and_names_every_problem() {
        let temp = Temp::new();
        assert_eq!(read_host_voice_policy(&temp.0).unwrap(), None);
        save(&temp, &policy("cloud").to_string());
        assert_eq!(read_host_voice_policy(&temp.0).unwrap().unwrap().mode, VoiceMode::Cloud);
        for (enabled, mode) in [(true, VoiceMode::Auto), (false, VoiceMode::Local)] {
            save(&temp, &json!({ "format": 1, "revision": "r", "directory": "/d", "thresholdSeconds": 60, "receipts": [], "enabled": enabled }).to_string());
            assert_eq!(read_host_voice_policy(&temp.0).unwrap().unwrap().mode, mode);
        }
        for (text, expected) in [("{", "format"), ("{\"format\":3}", "future"), ("{\"format\":2}", "format"), ("null", "format")] {
            save(&temp, text);
            assert_eq!(reason(&temp), expected);
        }
        save(&temp, &" ".repeat(32_769));
        assert_eq!(reason(&temp), "oversized");
        std::fs::remove_file(temp.path("voice-settings.json")).unwrap();
        std::fs::create_dir(temp.path("voice-settings.json")).unwrap();
        assert_eq!(reason(&temp), "file");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_links_and_files_others_can_read() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = Temp::new();
        let real = temp.write("real.json", policy("cloud").to_string());
        symlink(&real, temp.path("voice-settings.json")).unwrap();
        assert_eq!(reason(&temp), "file");
        std::fs::remove_file(temp.path("voice-settings.json")).unwrap();
        save(&temp, &policy("cloud").to_string());
        std::fs::set_permissions(temp.path("voice-settings.json"), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(reason(&temp), "permissions");
    }

    #[test]
    fn the_host_policy_replaces_the_environment() {
        let temp = Temp::new();
        let env: Env = [("TAROBOT_HOST_DIR", temp.0.as_str()), ("TINGWU_ASR_DIR", "/old"), ("ASR_CLOUD_MODE", "auto")].into_iter().collect();
        assert_eq!(*host_voice_environment(&env), env);
        save(&temp, &policy("cloud").to_string());
        let changed = host_voice_environment(&env);
        assert_eq!(
            (changed.get("TINGWU_ASR_DIR"), changed.get("ASR_CLOUD_MODE"), changed.get("ASR_CLOUD_THRESHOLD_SECONDS")),
            (Some("/cloud"), Some("cloud"), Some("900"))
        );
        save(&temp, &policy("local").to_string());
        assert_eq!(host_voice_environment(&env).get("TINGWU_ASR_DIR"), Some(""));
        save(&temp, "damaged");
        let damaged = host_voice_environment(&env);
        assert_eq!((damaged.get("TINGWU_ASR_DIR"), damaged.get("ASR_CLOUD_MODE")), (Some(""), Some("auto")));
    }

    #[test]
    fn unknown_modes_never_allow_uploads() {
        for (mode, directory, expected) in [
            (None, None, VoiceMode::Local),
            (Some("cloud"), Some(" "), VoiceMode::Local),
            (None, Some("/d"), VoiceMode::Auto),
            (Some(" CLOUD "), Some("/d"), VoiceMode::Cloud),
            (Some("Auto"), Some("/d"), VoiceMode::Auto),
            (Some("remote"), Some("/d"), VoiceMode::Local),
        ] {
            assert_eq!(legacy_voice_mode(mode, directory), expected);
        }
    }
}
