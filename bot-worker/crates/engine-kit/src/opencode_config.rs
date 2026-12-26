//! `src/runtime/opencode-config.ts`
use tb_js::json::ValueExt;
use tb_js::string::is_space;
use tb_js::{Value, json, path};

use std::io::{self, Read};

use crate::env::{Env, Platform};
use crate::opencode_executable::opencode_config_dir;

/// Removes comments, then commas before a closing bracket. A string stays as it
/// is. Everything looked for is ASCII, so the text can be cut at bytes.
pub fn strip_jsonc(text: &str) -> String {
    let is_line_comment = |rest: &str| rest.starts_with("//");
    let without_comments = outside_strings(text, |rest| {
        if is_line_comment(rest) {
            // The end of the line stays.
            return Some(rest.find('\n').unwrap_or(rest.len()));
        }
        let body = rest.strip_prefix("/*")?;
        Some(body.find("*/").map_or(rest.len(), |end| end + 4))
    });
    outside_strings(&without_comments, |rest| {
        let after = rest.strip_prefix(',')?.trim_start_matches(is_space);
        after.starts_with(['}', ']']).then_some(1)
    })
}

/// Copies `text` without the parts `skip` measures. `skip` sees the rest of the
/// text at every character outside strings.
fn outside_strings(text: &str, skip: impl Fn(&str) -> Option<usize>) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut at, mut copied, mut in_string) = (0, 0, false);
    let bytes = text.as_bytes();
    while at < bytes.len() {
        match bytes[at] {
            b'\\' if in_string => at += 2,
            b'"' => {
                in_string = !in_string;
                at += 1;
            }
            b'/' | b',' if !in_string => match skip(&text[at..]) {
                Some(length) => {
                    out.push_str(&text[copied..at]);
                    at += length;
                    copied = at;
                }
                None => at += 1,
            },
            _ => at += 1,
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// The rules of one configuration as OpenCode's `permissions`, in the order in
/// which it reads its older and its newer spellings. Of the rules that match,
/// the last one counts.
pub fn opencode_config_rules(config: &Value) -> Vec<Value> {
    let mut rules = Vec::new();
    let mut add = |name: &str, resource: &str, effect: &str| {
        let action = match name {
            "write" | "patch" | "apply_patch" => "edit",
            "task" => "subagent",
            "bash" => "shell",
            name => name,
        };
        if matches!(effect, "allow" | "ask" | "deny") {
            rules.push(json!({ "action": action, "resource": resource, "effect": effect }));
        }
    };
    let entries = |value: Option<&Value>| value.and_then(Value::as_object).cloned().unwrap_or_default();
    for (name, on) in entries(config.prop("tools")) {
        if let Some(on) = on.as_bool() {
            add(&name, "*", if on { "allow" } else { "deny" });
        }
    }
    let permission = config.prop("permission");
    if let Some(effect) = permission.and_then(Value::as_str) {
        add("*", "*", effect);
    }
    for (name, value) in entries(permission) {
        if let Some(effect) = value.as_str() {
            add(&name, "*", effect);
        }
        for (resource, effect) in entries(Some(&value)) {
            add(&name, &resource, effect.as_str().unwrap_or_default());
        }
    }
    for rule in config.arr_prop("permissions").into_iter().flatten() {
        if let (Some(action), Some(resource), Some(effect @ ("allow" | "ask" | "deny"))) =
            (rule.str_prop("action"), rule.str_prop("resource"), rule.str_prop("effect"))
        {
            rules.push(json!({ "action": action, "resource": resource, "effect": effect }));
        }
    }
    rules
}

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// Absence is ordinary. Other failures leave the effective permissions unknown.
pub fn read_config_text(file: &str) -> io::Result<Option<String>> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "not a bounded regular config file");
    let check = |meta: std::fs::Metadata| {
        if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
            return Err(invalid());
        }
        Ok(meta.len())
    };
    match std::fs::metadata(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && std::fs::symlink_metadata(file).is_err_and(|err| err.kind() == io::ErrorKind::NotFound) => {
            return Ok(None);
        }
        Err(e) => return Err(e),
        Ok(meta) => {
            check(meta)?;
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let handle = options.open(file)?;
    let len = check(handle.metadata()?)?;
    let mut text = String::new();
    handle.take(len + 1).read_to_string(&mut text)?;
    if text.len() as u64 != len {
        return Err(invalid());
    }
    Ok(Some(text))
}

/// Canonicalize just the names relevant to this child, including the one
/// overwritten after reading the inherited permission rules.
pub fn normalize_opencode_env(env: &mut Env, platform: Platform) {
    if !platform.is_windows() {
        return;
    }
    for key in ["USERPROFILE", "HOME", "XDG_CONFIG_HOME", "OPENCODE_CONFIG_DIR", "OPENCODE_CONFIG", "OPENCODE_CONFIG_CONTENT"] {
        if let Some(value) = env.lookup(key, platform).map(str::to_owned) {
            env.retain(|name| !name.eq_ignore_ascii_case(key));
            env.set(key, value);
        }
    }
}

pub struct FileRules {
    pub rules: Vec<Value>,
    pub complete: bool,
}

fn config_home(env: &Env, platform: Platform) -> String {
    let profile = platform.is_windows().then(|| env.lookup("USERPROFILE", platform)).flatten().filter(|home| !home.is_empty());
    profile.or_else(|| env.lookup("HOME", platform).filter(|home| !home.is_empty())).map_or_else(path::home, str::to_owned)
}

/// The rules of the user's and the project's own files, in OpenCode's order:
/// its configuration folder, `OPENCODE_CONFIG`, every folder from the root down
/// to the workspace, then each `.opencode` in them.
pub fn opencode_file_rules(workspace: &str, env: &Env) -> FileRules {
    let mut folders = vec![path::resolve(&[workspace])];
    while let Some(parent) = folders.last().map(|folder| path::dirname(folder)).filter(|parent| Some(parent) != folders.last()) {
        folders.push(parent);
    }
    folders.reverse();
    let both = |folder: &str| ["opencode.json", "opencode.jsonc"].map(|name| path::join(&[folder, name]));
    let home = config_home(env, Platform::current());
    let mut files = both(&opencode_config_dir(env, &home, Some(workspace))).to_vec();
    files.extend(env.get("OPENCODE_CONFIG").filter(|file| !file.is_empty()).map(|file| path::resolve(&[workspace, file])));
    files.extend(folders.iter().flat_map(|folder| both(folder)));
    files.extend(folders.iter().flat_map(|folder| both(&path::join(&[folder, ".opencode"]))));
    let mut result = FileRules { rules: Vec::new(), complete: true };
    for file in files {
        let config = match read_config_text(&file) {
            Ok(None) => continue,
            Ok(Some(text)) => tb_js::json::parse(&strip_jsonc(&text)).ok(),
            Err(_) => None,
        };
        if let Some(config) = config.filter(Value::is_object) {
            result.rules.extend(opencode_config_rules(&config));
        } else {
            result.complete = false;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_the_file_type_and_length_and_windows_profile() {
        let folder = std::env::temp_dir().join(format!("tb-opencode-read-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&folder).unwrap();
        let root = folder.to_str().unwrap();
        let file = folder.join("opencode.json");
        let name = file.to_str().unwrap();
        assert!(read_config_text(root).is_err());
        assert_eq!(read_config_text(name).unwrap(), None);
        std::fs::File::create(&file).unwrap().set_len(MAX_CONFIG_BYTES + 1).unwrap();
        assert!(read_config_text(name).is_err());
        let mut env = Env::new();
        env.set("HOME", "elsewhere");
        env.set("UserProfile", root);
        env.set("OpenCode_Config", name);
        env.set("opencode_config_content", "{}");
        normalize_opencode_env(&mut env, Platform::Win32);
        assert_eq!(config_home(&env, Platform::Win32), root);
        assert_eq!(env.get("OPENCODE_CONFIG"), Some(name));
        assert_eq!(env.get("OPENCODE_CONFIG_CONTENT"), Some("{}"));
        assert!(!env.has("opencode_config_content"));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn reads_the_rules_of_the_users_and_the_projects_files_in_opencodes_order() {
        let folder = std::env::temp_dir().join(format!("tb-opencode-config-{}", tb_js::hash::uuid()));
        let root = folder.to_str().unwrap();
        let at = |file: &str| path::join(&[root, file]);
        let put = |file: &str, text: &str| {
            std::fs::create_dir_all(path::dirname(&at(file))).unwrap();
            std::fs::write(at(file), text).unwrap();
        };
        let denies = |name: &str| format!(r#"{{"permission":{{"{name}":"deny"}}}}"#);
        put("home/.config/opencode/opencode.json", &denies("global"));
        put("home/.config/opencode/opencode.jsonc", "{\n  // Not here\n  \"permission\": { \"global-c\": \"deny\", /* no */ },\n}");
        put("own.json", &denies("explicit"));
        put("project/opencode.json", &denies("parent"));
        put("project/.opencode/opencode.json", &denies("parent-folder"));
        put("project/part/opencode.json", &denies("workspace"));
        put("project/part/opencode.jsonc", &denies("workspace-c"));
        put("project/part/.opencode/opencode.jsonc", &denies("workspace-folder"));
        put("opencode.json", "{ broken");
        let names = |variables: &[(&str, String)]| {
            let mut env = Env::new();
            for (name, value) in variables {
                env.set(*name, value);
            }
            let rules = opencode_file_rules(&at("project/part"), &env);
            assert!(!rules.complete);
            rules.rules.iter().map(|rule| rule.str_prop("action").unwrap().to_owned()).collect::<Vec<_>>()
        };
        let project = ["parent", "workspace", "workspace-c", "parent-folder", "workspace-folder"];
        let all = names(&[("HOME", at("home")), ("OPENCODE_CONFIG", at("own.json"))]);
        assert_eq!(all, [&["global", "global-c", "explicit"][..], &project].concat());
        assert_eq!(names(&[("HOME", root.to_owned())]), project);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
