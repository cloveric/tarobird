//! `src/runtime/engine-cli-fingerprint.ts`: which engine program a Bot runs,
//! precisely enough to notice an update at the same path and version.
//!
//! The Hub compares these fingerprints with its own, so they are the original's
//! to the last byte. Only file metadata is read; nothing is ever started.
use serde::Serialize;
use tb_js::hash::sha256_hex;
use tb_js::string::trim;
use tb_js::{Value, json, obj, re};

use crate::deepseek_executable::resolve_deepseek_executable;
use crate::engine_process::{deepseek_desktop_launcher, npm_shim_entrypoint, resolve_engine_executable};
use crate::env::{Env, Platform};
use crate::file_times::{FileTimes, real_path};
use crate::omp_executable::{resolve_omp_executable, resolve_omp_launch_command};
use crate::opencode_executable::{resolve_opencode_executable, resolve_opencode_launch_command};
use crate::paths::{self, HOST};
use crate::pi_executable::{resolve_pi_executable, resolve_pi_launch_command};

const MAX_SYMLINK_HOPS: usize = 16;
const MAX_WRAPPER_BYTES: u64 = 16_384;
const MAX_SMALL_SCRIPT_HASH_BYTES: u64 = 65_536;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineCliSnapshot {
    pub engine: String,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub real_path: Option<String>,
    /// Name of this concrete installation (`None` when missing).
    pub installation_id: Option<String>,
    /// Digest over symlink hops and file times in nanoseconds (`None` when
    /// missing or incomplete).
    pub fingerprint: Option<String>,
    /// Existing directories whose changes concern this installation.
    pub watch_dirs: Vec<String>,
}

/// A set that keeps the order in which entries were added.
#[derive(Default)]
struct Ordered(Vec<String>);

impl Ordered {
    fn add(&mut self, value: String) {
        if !self.has(&value) {
            self.0.push(value);
        }
    }

    fn has(&self, value: &str) -> bool {
        self.0.iter().any(|known| known == value)
    }
}

fn exists(file: &str) -> bool {
    std::fs::metadata(file).is_ok()
}

fn read_text(file: &str) -> Option<String> {
    Some(String::from_utf8_lossy(&std::fs::read(file).ok()?).into_owned())
}

/// The npm package and target triple of Codex's own binary.
fn codex_target(platform: Platform, arch: &str) -> Option<(&'static str, &'static str)> {
    Some(match (platform, arch) {
        (Platform::Darwin, "arm64") => ("@openai/codex-darwin-arm64", "aarch64-apple-darwin"),
        (Platform::Darwin, "x64") => ("@openai/codex-darwin-x64", "x86_64-apple-darwin"),
        (Platform::Linux, "arm64") => ("@openai/codex-linux-arm64", "aarch64-unknown-linux-musl"),
        (Platform::Linux, "x64") => ("@openai/codex-linux-x64", "x86_64-unknown-linux-musl"),
        (Platform::Win32, "arm64") => ("@openai/codex-win32-arm64", "aarch64-pc-windows-msvc"),
        (Platform::Win32, "x64") => ("@openai/codex-win32-x64", "x86_64-pc-windows-msvc"),
        _ => return None,
    })
}

/// `process.arch`
fn current_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    }
}

fn unquote(value: &str) -> String {
    let trimmed = trim(value);
    trimmed.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(trimmed).to_owned()
}

fn resolve_home_dir(env: &Env, platform: Platform) -> Option<&str> {
    let (first, second) = if platform.is_windows() { ("USERPROFILE", "HOME") } else { ("HOME", "USERPROFILE") };
    env.lookup(first, platform).or_else(|| env.lookup(second, platform))
}

/// The exact command a worker for `engine` starts under `env`.
pub fn resolve_engine_launch_command(engine: &str, env: &Env, platform: Platform) -> String {
    let p = paths::of(platform);
    let (setting, program) = match engine {
        "deepseek" => return resolve_deepseek_executable(env, platform),
        "pi" => return resolve_pi_executable(env, platform),
        "omp" => return resolve_omp_executable(env, platform),
        "opencode" => return resolve_opencode_executable(env, platform),
        "kimi" => ("KIMI_EXECUTABLE", "kimi"),
        "claude" => ("CLAUDE_EXECUTABLE", "claude"),
        "antigravity" => ("ANTIGRAVITY_EXECUTABLE", "agy"),
        _ => ("CODEX_EXECUTABLE", "codex"),
    };
    if let Some(explicit) = env.lookup(setting, platform).filter(|value| !value.is_empty()) {
        return unquote(explicit);
    }
    let home = resolve_home_dir(env, platform).filter(|home| !home.is_empty());
    let installed = if engine == "kimi" {
        let file = if platform.is_windows() { "kimi.exe" } else { "kimi" };
        home.map(|home| p.join(&[home, ".kimi-code", "bin", file])).filter(|file| exists(file))
    } else if platform.is_windows() {
        env.lookup("APPDATA", platform)
            .map(str::to_owned)
            .or_else(|| home.map(|home| p.join(&[home, "AppData", "Roaming"])))
            .filter(|app_data| !app_data.is_empty())
            .and_then(|app_data| {
                ["cmd", "ps1"].map(|extension| p.join(&[&app_data, "npm", &format!("{program}.{extension}")])).into_iter().find(|file| exists(file))
            })
    } else {
        None
    };
    installed.unwrap_or_else(|| program.to_owned())
}

/// The command and the file it starts, if there is one.
pub fn resolve_engine_launch_path(engine: &str, env: &Env, platform: Platform) -> (String, Option<String>) {
    let command = resolve_engine_launch_command(engine, env, platform);
    let launch = match engine {
        "pi" => resolve_pi_launch_command(&command, env, platform),
        "omp" => resolve_omp_launch_command(&command, env, platform),
        "opencode" => resolve_opencode_launch_command(&command, env, platform),
        _ => Some(command.clone()),
    };
    let resolved = launch.filter(|launch| !launch.is_empty()).and_then(|launch| resolve_engine_executable(&launch, env, platform));
    (command, resolved)
}

fn file_record(file: &str, with_small_hash: bool) -> Option<Value> {
    let info = FileTimes::read(file).filter(|info| info.is_file)?;
    let content_hash = (with_small_hash && info.size <= MAX_SMALL_SCRIPT_HASH_BYTES)
        // Unreadable, or a passing error: the file's metadata must do.
        .then(|| std::fs::read(file).ok().map(sha256_hex))
        .flatten();
    Some(obj! {
        "path": file,
        "kind": "file",
        "dev": info.dev.to_string(),
        "ino": info.ino.to_string(),
        "size": info.size.to_string(),
        "mtimeNs": info.mtime_ns.to_string(),
        "ctimeNs": info.ctime_ns.to_string(),
        "contentHash" ?: content_hash,
    })
}

fn trace_symlink_chain(start: &str, records: &mut Vec<Value>, watch_dirs: &mut Ordered, platform: Platform) -> String {
    let p = paths::of(platform);
    let mut current = start.to_owned();
    let mut visited = Ordered::default();
    for _ in 0..MAX_SYMLINK_HOPS {
        let key = path_key(&current, platform);
        if visited.has(&key) {
            break;
        }
        visited.add(key);
        watch_dirs.add(p.dirname(&current));
        let Some(info) = FileTimes::lstat(&current).ok().filter(|info| info.is_link) else { break };
        let Ok(target) = std::fs::read_link(&current) else { break };
        let target = target.to_string_lossy().into_owned();
        records.push(json!({
            "path": current,
            "kind": "link",
            "linkTarget": target,
            "dev": info.dev.to_string(),
            "ino": info.ino.to_string(),
            "size": info.size.to_string(),
            "mtimeNs": info.mtime_ns.to_string(),
            "ctimeNs": info.ctime_ns.to_string(),
        }));
        current = if p.is_absolute(&target) { target } else { p.resolve(&[&p.dirname(&current), &target]) };
    }
    match real_path(start) {
        Ok(real) => {
            watch_dirs.add(p.dirname(&real));
            real
        }
        Err(_) => current,
    }
}

fn path_key(file: &str, platform: Platform) -> String {
    if platform.is_windows() { file.to_lowercase() } else { file.to_owned() }
}

#[derive(Debug, PartialEq, Eq)]
enum WordPart {
    Literal {
        text: String,
        quoted: bool,
    },
    /// A whole `$(...)`.
    Command(String),
    /// `None` for an expansion that cannot be told from the script alone,
    /// e.g. `$@` or `${NAME:-default}`.
    Variable(Option<String>),
}

fn push_literal(parts: &mut Vec<WordPart>, text: &str, quoted: bool) {
    match parts.last_mut() {
        Some(WordPart::Literal { text: last, quoted: same }) if *same == quoted => last.push_str(text),
        _ if text.is_empty() => {}
        _ => parts.push(WordPart::Literal { text: text.to_owned(), quoted }),
    }
}

/// The length of the `$(...)` at the start of `line`. Each nested one has its
/// own quoting.
fn command_length(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut position = 2;
    let mut quotes: Vec<Option<u8>> = vec![None];
    while let Some(quote) = quotes.last_mut() {
        let byte = *bytes.get(position)?;
        let opens = byte == b'$' && bytes.get(position + 1) == Some(&b'(');
        let escapes = byte == b'\\' && position + 1 < bytes.len();
        match *quote {
            Some(b'\'') => {
                if byte == b'\'' {
                    *quote = None;
                }
            }
            _ if escapes => position += 1,
            _ if opens => {
                quotes.push(None);
                position += 1;
            }
            Some(_) => {
                if byte == b'"' {
                    *quote = None;
                }
            }
            None => match byte {
                b'\'' | b'"' => *quote = Some(byte),
                b'(' => quotes.push(None),
                b')' => {
                    quotes.pop();
                }
                _ => {}
            },
        }
        position += 1;
    }
    Some(position)
}

/// Reads the expansion at the start of `line`, which begins with `$`.
fn expansion(line: &str) -> Option<(WordPart, usize)> {
    if line.starts_with("$(") {
        let length = command_length(line)?;
        return Some((WordPart::Command(line.get(..length)?.to_owned()), length));
    }
    let found = re!(r"^\$(?:\{([A-Za-z_][A-Za-z0-9_]*)\}|([A-Za-z_][A-Za-z0-9_]*))").exec(line);
    Some(match found {
        Some(found) => {
            let name = found.get(1).or_else(|| found.get(2)).map(str::to_owned);
            (WordPart::Variable(name), found.get(0).map_or(1, str::len))
        }
        None => (WordPart::Variable(None), 1),
    })
}

/// Splits one simple shell command into words, up to a separator, redirection
/// or comment. `None` for syntax this reader does not know.
fn parse_posix_shell_words(line: &str) -> Option<Vec<Vec<WordPart>>> {
    const SEPARATORS: [char; 5] = [';', '&', '|', '<', '>'];
    let mut words = Vec::new();
    let mut rest = line;
    loop {
        rest = rest.trim_start_matches([' ', '\t']);
        if rest.is_empty() || rest.starts_with('#') || rest.starts_with(SEPARATORS) {
            return Some(words);
        }
        let mut parts = Vec::new();
        while let Some(char) = rest.chars().next().filter(|char| !matches!(char, ' ' | '\t') && !SEPARATORS.contains(char)) {
            let after = &rest[char.len_utf8()..];
            match char {
                '\'' => {
                    let (text, next) = after.split_once('\'')?;
                    push_literal(&mut parts, text, true);
                    rest = next;
                }
                '"' => rest = double_quoted(after, &mut parts)?,
                '\\' => {
                    let escaped = after.chars().next()?;
                    let (text, next) = after.split_at(escaped.len_utf8());
                    push_literal(&mut parts, text, false);
                    rest = next;
                }
                '`' => return None,
                '$' => {
                    let (part, length) = expansion(rest)?;
                    parts.push(part);
                    rest = &rest[length..];
                }
                _ => {
                    let (text, next) = rest.split_at(char.len_utf8());
                    push_literal(&mut parts, text, false);
                    rest = next;
                }
            }
        }
        words.push(parts);
    }
}

/// Reads up to the closing quote and returns what follows it.
fn double_quoted<'a>(mut rest: &'a str, parts: &mut Vec<WordPart>) -> Option<&'a str> {
    loop {
        let char = rest.chars().next()?;
        let after = &rest[char.len_utf8()..];
        match char {
            '"' => return Some(after),
            '`' => return None,
            '\\' if !after.is_empty() => {
                let escaped = after.chars().next()?;
                let (text, next) = after.split_at(escaped.len_utf8());
                if !matches!(escaped, '"' | '$' | '`' | '\\') {
                    push_literal(parts, "\\", true);
                }
                push_literal(parts, text, true);
                rest = next;
            }
            '$' => {
                let (part, length) = expansion(rest)?;
                parts.push(part);
                rest = &rest[length..];
            }
            _ => {
                let (text, next) = rest.split_at(char.len_utf8());
                push_literal(parts, text, true);
                rest = next;
            }
        }
    }
}

struct ScriptDirs {
    /// Directory of `$0`, as invoked.
    invocation: String,
    /// The same with links resolved (`cd "$(dirname "$0")" && pwd -P`).
    invocation_physical: String,
    /// Directory of the script file itself (`realpath "$0"`, `readlink -f "$0"`).
    script: String,
}

/// Variables of a script whose value is known.
type StaticVars = Vec<(String, String)>;

fn resolve_static_word(parts: &[WordPart], dirs: &ScriptDirs, vars: &StaticVars) -> Option<String> {
    let mut resolved = String::new();
    for part in parts {
        match part {
            // Unquoted wildcards expand to something else than a fixed path.
            WordPart::Literal { text, quoted: false } if text.contains(['*', '?', '[', ']']) => return None,
            WordPart::Literal { text, .. } => resolved.push_str(text),
            WordPart::Command(text) => resolved.push_str(script_dir(text, dirs)?),
            WordPart::Variable(name) => {
                let name = name.as_ref()?;
                resolved.push_str(&vars.iter().find(|(known, _)| known == name)?.1);
            }
        }
    }
    (!resolved.is_empty() && !re!(r"[\x00-\x1f\x7f]").test(&resolved)).then_some(resolved)
}

/// The usual ways in which a script finds its own directory.
fn script_dir<'a>(command: &str, dirs: &'a ScriptDirs) -> Option<&'a str> {
    if re!(r#"^\$\(\s*(?:dirname\s+(?:--\s+)?(?:["']?\$0["']?)|cd\s+(?:--\s+)?["']?\$\(\s*dirname\s+(?:--\s+)?["']?\$0["']?\s*\)["']?(?:\s*>\s*\/dev\/null(?:\s+2>&1)?)?\s*&&\s*pwd(?:\s+-L)?)\s*\)$"#).test(command) {
        Some(&dirs.invocation)
    } else if re!(r#"^\$\(\s*cd\s+(?:--\s+)?["']?\$\(\s*dirname\s+(?:--\s+)?["']?\$0["']?\s*\)["']?(?:\s*>\s*\/dev\/null(?:\s+2>&1)?)?\s*&&\s*pwd\s+-P\s*\)$"#).test(command) {
        Some(&dirs.invocation_physical)
    } else if re!(r#"^\$\(\s*dirname\s+(?:--\s+)?["']?\$\(\s*(?:realpath|readlink\s+-f)\s+(?:--\s+)?["']?\$0["']?\s*\)["']?\s*\)$"#).test(command) {
        Some(&dirs.script)
    } else {
        None
    }
}

/// The text of a wrapper small enough to be one.
fn wrapper_text(file: &str) -> Option<String> {
    let info = FileTimes::read(file)?;
    (info.is_file && info.size != 0 && info.size <= MAX_WRAPPER_BYTES).then(|| read_text(file)).flatten()
}

/// What a shell wrapper starts with `exec`: an absolute path, one relative to
/// the script's own directory, or the script given to an interpreter. An update
/// of the wrapper or of its target then changes the fingerprint, unused files
/// next to it do not, and a missing target means an incomplete installation.
fn posix_wrapper_targets(script: &str, invoked_as: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let Some(text) = wrapper_text(script).filter(|text| text.starts_with("#!") && !text.contains('\0')) else { return targets };
    let mut lines = text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).peekable();
    if !lines.peek().is_some_and(|line| re!(r"\b(?:sh|bash|zsh|dash)\b", "i").test(line)) {
        return targets;
    }
    let invocation = HOST.dirname(invoked_as);
    let dirs = ScriptDirs { invocation_physical: real_path(&invocation).unwrap_or_else(|_| invocation.clone()), invocation, script: HOST.dirname(script) };
    let mut vars = StaticVars::new();
    for line in lines.map(trim).filter(|line| !line.is_empty() && !line.starts_with('#')) {
        if let Some(assignment) = re!(r"^(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)=(.+)$").exec(line) {
            let name = assignment.get(1).unwrap_or_default();
            let words = parse_posix_shell_words(assignment.get(2).unwrap_or_default());
            let value = match words.as_deref() {
                Some([word]) => resolve_static_word(word, &dirs, &vars),
                _ => None,
            };
            vars.retain(|(known, _)| known != name);
            if let Some(value) = value.filter(|value| HOST.is_absolute(value)) {
                vars.push((name.to_owned(), HOST.resolve(&[&value])));
            }
            continue;
        }
        if !re!(r"^exec(?:\s|$)").test(line) {
            continue;
        }
        let Some(target) = exec_target(line, &dirs, &vars).filter(|target| HOST.is_absolute(target)) else { continue };
        let target = HOST.resolve(&[&target]);
        if target != script && target != invoked_as && !targets.contains(&target) {
            targets.push(target);
        }
    }
    targets
}

fn exec_target(line: &str, dirs: &ScriptDirs, vars: &StaticVars) -> Option<String> {
    let words = parse_posix_shell_words(line)?;
    let word = |index: usize| words.get(index).and_then(|word| resolve_static_word(word, dirs, vars));
    // Options of `exec` itself.
    let mut index = 1;
    while index < words.len() {
        match word(index).as_deref() {
            Some("--") => {
                index += 1;
                break;
            }
            Some("-a") => index += 2,
            Some(flag) if re!(r"^-[cl]+$").test(flag) => index += 1,
            _ => break,
        }
    }
    let mut command = word(index)?;
    if command == "env" || command == "/usr/bin/env" {
        index += 1;
        while word(index).is_some_and(|next| next.starts_with('-') || next.contains('=')) {
            index += 1;
        }
        command = word(index)?;
    }
    if !matches!(HOST.basename(&command), "node" | "bun" | "deno" | "python" | "python3") {
        return Some(command);
    }
    // An interpreter: its script is what matters.
    loop {
        index += 1;
        let argument = word(index)?;
        if !argument.starts_with('-') {
            return Some(argument);
        }
    }
}

/// The files a Windows `.cmd` launcher names, even if one is missing in the
/// middle of an update.
fn declared_cmd_targets(shim: &str, platform: Platform) -> Vec<String> {
    let p = paths::of(platform);
    let Some(text) = wrapper_text(shim) else { return Vec::new() };
    let body = text.strip_prefix('\u{feff}').unwrap_or(&text).replace("\r\n", "\n");
    let body = trim(&body);
    let directory = p.dirname(shim);
    if p.basename(shim).to_lowercase() == "dsh.cmd" && body == crate::engine_process::DESKTOP_SHIM {
        return vec![p.resolve(&[&directory, "../../../..", "DeepSeek Harness.exe"]), p.resolve(&[&directory, "../../..", "app.asar"])];
    }
    let found = re!(r#""%~?dp0%?[\\/]([^"\r\n]+\.(?:js|mjs|cjs))""#, "i").exec(body);
    match found.as_ref().and_then(|found| found.get(1)).filter(|target| !target.contains(['%', '$', '`'])) {
        Some(target) => {
            let parts: Vec<&str> = std::iter::once(directory.as_str()).chain(target.split(['\\', '/'])).collect();
            vec![p.resolve(&parts)]
        }
        None => Vec::new(),
    }
}

fn find_nearest_package_root(entry: &str, platform: Platform) -> Option<String> {
    let p = paths::of(platform);
    let mut dir = p.dirname(entry);
    for _ in 0..3 {
        if exists(&p.join(&[&dir, "package.json"])) {
            return Some(dir);
        }
        let parent = p.dirname(&dir);
        if parent == dir {
            break;
        }
        dir = parent;
    }
    None
}

#[derive(Default)]
struct CompanionPlan {
    companions: Vec<Companion>,
    /// Of each group, at least one file must exist.
    required_any_of: Vec<Alternatives>,
}

struct Companion {
    path: String,
    required: bool,
}

struct Alternatives {
    candidates: Vec<String>,
    watch_hint_dirs: Vec<String>,
}

impl CompanionPlan {
    fn add(&mut self, path: String, required: bool) {
        self.companions.push(Companion { path, required });
    }

    fn add_existing(&mut self, path: String) {
        if exists(&path) {
            self.add(path, false);
        }
    }
}

fn codex_package_requires_platform_binary(package_root: &str, target: &str, platform: Platform) -> bool {
    let package = read_text(&paths::of(platform).join(&[package_root, "package.json"])).and_then(|text| tb_js::json::parse(&text).ok());
    package.is_some_and(|package| {
        package.get("name").and_then(Value::as_str) == Some("@openai/codex")
            && ["optionalDependencies", "dependencies"]
                .iter()
                .any(|kind| package.get(kind).and_then(|kind| kind.get(target)).is_some_and(tb_js::json::ValueExt::truthy))
    })
}

fn is_script(file: &str) -> bool {
    re!(r"\.(?:[cm]?js)$", "i").test(file)
}

fn collect_companion_files(engine: &str, real: &str, resolved: &str, platform: Platform, arch: &str) -> CompanionPlan {
    let p = paths::of(platform);
    let mut plan = CompanionPlan::default();
    if re!(r"\.cmd$", "i").test(real) {
        for target in declared_cmd_targets(real, platform) {
            plan.add(target, true);
        }
        if let Some(desktop) = deepseek_desktop_launcher(real) {
            plan.add(desktop.executable, true);
            plan.add(p.resolve(&[&p.dirname(real), "../../..", "app.asar"]), true);
        }
        if let Some(entry) = npm_shim_entrypoint(real) {
            plan.add(entry, true);
        }
    }
    if !platform.is_windows() {
        let mut targets = posix_wrapper_targets(real, resolved);
        if targets.len() > 1 {
            let watch_hint_dirs = targets.iter().map(|target| p.dirname(target)).collect();
            plan.required_any_of.push(Alternatives { candidates: targets, watch_hint_dirs });
        } else if let Some(target) = targets.pop() {
            plan.add(target, true);
        }
    }

    let script = if is_script(real) { Some(real.to_owned()) } else { plan.companions.iter().map(|file| &file.path).find(|file| is_script(file)).cloned() };
    let Some(script) = script.filter(|script| exists(script)) else { return plan };
    let script = real_path(&script).unwrap_or(script);
    if script != real {
        plan.add(script.clone(), true);
    }
    if let Some(package_root) = find_nearest_package_root(&script, platform) {
        plan.add(p.join(&[&package_root, "package.json"]), false);
        if engine == "codex"
            && let Some((package, triple)) = codex_target(platform, arch)
        {
            collect_codex_binaries(&mut plan, &package_root, package, triple, platform);
        }
    }
    if engine == "pi" {
        plan.add_existing(p.join(&[&p.dirname(&script), "cli-runtime.js"]));
    }
    plan
}

/// Codex's npm package only starts a binary, which comes in a package of its
/// own: nested, next to it, or (older versions) in the package itself.
fn collect_codex_binaries(plan: &mut CompanionPlan, package_root: &str, package: &str, triple: &str, platform: Platform) {
    let p = paths::of(platform);
    let (binary, code_mode_host) = if platform.is_windows() { ("codex.exe", "codex-code-mode-host.exe") } else { ("codex", "codex-code-mode-host") };
    let (scope, name) = package.split_once('/').unwrap_or(("", package));
    let roots = [p.join(&[package_root, "node_modules", scope, name]), p.resolve(&[package_root, "..", "..", scope, name]), package_root.to_owned()];
    let bin_dirs = roots.each_ref().map(|root| p.join(&[root, "vendor", triple, "bin"]));
    let candidates = bin_dirs.each_ref().map(|dir| p.join(&[dir, binary]));
    if codex_package_requires_platform_binary(package_root, package, platform) {
        plan.required_any_of.push(Alternatives {
            candidates: candidates.into(),
            watch_hint_dirs: std::iter::once(package_root.to_owned()).chain(bin_dirs.iter().cloned()).collect(),
        });
    } else {
        candidates.into_iter().for_each(|candidate| plan.add_existing(candidate));
    }
    for (root, dir) in roots.iter().zip(&bin_dirs) {
        plan.add_existing(p.join(&[root, "package.json"]));
        plan.add_existing(p.join(&[dir, code_mode_host]));
    }
}

fn add_nearest_existing_watch_dir(target: &str, watch_dirs: &mut Ordered, platform: Platform) {
    let p = paths::of(platform);
    let mut dir = p.dirname(target);
    for _ in 0..4 {
        if exists(&dir) {
            watch_dirs.add(dir);
            return;
        }
        let parent = p.dirname(&dir);
        if parent == dir {
            break;
        }
        dir = parent;
    }
}

/// The fingerprint of the engine program installed for `engine` under `env`.
/// Short synchronous calls about files only.
pub fn inspect_engine_cli(engine: &str, env: &Env) -> EngineCliSnapshot {
    inspect_engine_cli_on(engine, env, Platform::current(), current_arch())
}

pub fn inspect_engine_cli_on(engine: &str, env: &Env, platform: Platform, arch: &str) -> EngineCliSnapshot {
    let (command, resolved) = resolve_engine_launch_path(engine, env, platform);
    let p = paths::of(platform);
    let mut snapshot = EngineCliSnapshot {
        engine: engine.to_owned(),
        command,
        resolved_path: None,
        real_path: None,
        installation_id: None,
        fingerprint: None,
        watch_dirs: Vec::new(),
    };
    let Some(resolved) = resolved else {
        if p.is_absolute(&snapshot.command) {
            snapshot.watch_dirs = Some(p.dirname(&snapshot.command)).into_iter().filter(|dir| exists(dir)).collect();
        }
        return snapshot;
    };

    let mut watch_dirs = Ordered::default();
    let (real, records) = installation_records(engine, &resolved, &mut watch_dirs, platform, arch);
    if let Some(records) = records {
        let real_key = path_key(&real, platform);
        let material = json!({
            "engine": engine,
            "resolvedPath": path_key(&resolved, platform),
            "realPath": real_key,
            "records": records,
        });
        snapshot.installation_id = Some(format!("{engine}:{real_key}"));
        snapshot.fingerprint = Some(sha256_hex(tb_js::json::stringify(&material)));
    }
    snapshot.resolved_path = Some(resolved);
    snapshot.real_path = Some(real);
    snapshot.watch_dirs = watch_dirs.0;
    snapshot.watch_dirs.retain(|dir| exists(dir));
    snapshot
}

/// The real path of the program and records of all its files, or `None` while
/// one of them is missing.
fn installation_records(engine: &str, resolved: &str, watch_dirs: &mut Ordered, platform: Platform, arch: &str) -> (String, Option<Vec<Value>>) {
    let mut records = Vec::new();
    let real = trace_symlink_chain(resolved, &mut records, watch_dirs, platform);
    let Some(primary) = file_record(&real, true) else { return (real, None) };
    records.push(primary);

    let mut seen = Ordered::default();
    seen.add(path_key(&real, platform));
    let plan = collect_companion_files(engine, &real, resolved, platform, arch);
    let mut inspect = |companion: &str, watch_dirs: &mut Ordered| {
        let key = path_key(companion, platform);
        if seen.has(&key) {
            return exists(companion);
        }
        seen.add(key);
        add_nearest_existing_watch_dir(companion, watch_dirs, platform);
        let file = trace_symlink_chain(companion, &mut records, watch_dirs, platform);
        seen.add(path_key(&file, platform));
        let small_text = file.ends_with("package.json") || re!(r"\.(?:[cm]?js|sh|cmd|ps1)$", "i").test(&file);
        match file_record(&file, small_text) {
            Some(record) => {
                records.push(record);
                true
            }
            None => {
                add_nearest_existing_watch_dir(&file, watch_dirs, platform);
                false
            }
        }
    };

    let mut complete = true;
    for companion in &plan.companions {
        if !inspect(&companion.path, watch_dirs) && companion.required {
            complete = false;
        }
    }
    for group in &plan.required_any_of {
        let mut found = false;
        for candidate in &group.candidates {
            found |= exists(candidate) && inspect(candidate, watch_dirs);
        }
        if !found {
            complete = false;
            for dir in &group.watch_hint_dirs {
                if exists(dir) {
                    watch_dirs.add(dir.clone());
                } else {
                    add_nearest_existing_watch_dir(dir, watch_dirs, platform);
                }
            }
        }
    }
    (real, complete.then_some(records))
}

/// Only the variables needed to find an engine program again.
pub fn pick_engine_launch_env(env: &Env, platform: Platform) -> Env {
    const KEYS: [&str; 16] = [
        "PATH",
        "PATHEXT",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "BUN_INSTALL",
        "PI_CODING_AGENT_DIR",
        "CODEX_EXECUTABLE",
        "CLAUDE_EXECUTABLE",
        "ANTIGRAVITY_EXECUTABLE",
        "KIMI_EXECUTABLE",
        "DSH_EXECUTABLE",
        "PI_EXECUTABLE",
        "OMP_EXECUTABLE",
        "OPENCODE_EXECUTABLE",
    ];
    let mut picked = env.clone();
    picked.retain(|name| if platform.is_windows() { KEYS.contains(&name.to_uppercase().as_str()) } else { KEYS.contains(&name) });
    picked
}
