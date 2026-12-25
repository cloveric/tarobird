//! Finding and starting engine programs. All adapters start engines with
//! [`spawn_engine`]; the example is in [`crate::child`].
//!
//! On Unix this is `spawn`: engines stay in the worker's own process group
//! (`background_processes` relies on it) unless `detached` is set, and
//! `kill_process_tree` finds their children through `pgrep`. On Windows, npm
//! shims, `.ps1` files and other batch files need extra care, decided by
//! [`plan_windows_launch`] exactly like the original and `cross-spawn` 7.1.2.
//!
//! The original runs npm launchers with its own Node (`process.execPath`). The
//! worker is not Node any more, so it uses `TAROBOT_NODE_EXECUTABLE`, which the
//! Hub sets for every worker. Without it, the shim runs through `cmd.exe`.
use std::rc::Rc;

use tb_js::string::{len16, trim};
use tb_js::{JsError, Res, Value, json, re};

use crate::child::{ChildProcess, SpawnFn, SpawnOptions, spawn};
use crate::env::{Env, Platform, var};
use crate::executable_scan::{Disk, Files};
use crate::paths::{self, Paths};

/// `value.trim().replace(/^"(.*)"$/, "$1")`
pub(crate) fn unquote(value: &str) -> String {
    strip_quotes(trim(value))
}

fn strip_quotes(value: &str) -> String {
    re!(r#"^"(.*)"$"#).replace(value, "$1")
}

/// A program file at a fixed place: a drive or share on Windows, a rooted path
/// elsewhere, without control characters.
pub(crate) fn absolute_location(value: Option<&str>, platform: Platform) -> Option<&str> {
    let value = value.filter(|value| !value.is_empty() && !re!(r"[\x00-\x1f\x7f]").test(value))?;
    fixed_location(value, platform).then_some(value)
}

pub(crate) fn fixed_location(value: &str, platform: Platform) -> bool {
    if platform.is_windows() { re!(r"^(?:[A-Za-z]:[\\/]|[\\/]{2}[^\\/]+[\\/][^\\/]+)").test(value) } else { value.starts_with('/') }
}

pub fn executable_candidates(command: &str, env: &Env, platform: Platform) -> Vec<String> {
    let windows = platform.is_windows();
    let paths = paths::of(platform);
    let name = unquote(command);
    if name.is_empty() || re!(r"[\x00-\x1f\x7f]").test(&name) {
        return Vec::new();
    }
    let dirs: Vec<String> = if paths.is_absolute(&name) {
        vec![String::new()]
    } else {
        env.lookup("PATH", platform).unwrap_or("").split(paths.delimiter()).map(strip_quotes).filter(|dir| !dir.is_empty()).collect()
    };
    // Windows does not treat extensionless npm shims as executables. Prefer the
    // native/.cmd entries just as CreateProcess and npm do, never a cwd shadow.
    let extensions: Vec<&str> = if windows && paths.extname(&name).is_empty() {
        env.lookup("PATHEXT", platform).unwrap_or(".COM;.EXE;.BAT;.CMD").split(';').filter(|extension| re!(r"^\.[a-z0-9]+$", "i").test(extension)).collect()
    } else {
        vec![""]
    };
    dirs.iter().flat_map(|dir| extensions.iter().map(|extension| paths.join(&[dir, &format!("{name}{extension}")]))).collect()
}

pub fn resolve_engine_executable(command: &str, env: &Env, platform: Platform) -> Option<String> {
    scan_engine_executable(&Disk, command, env, platform)
}

pub fn scan_engine_executable(files: &dyn Files, command: &str, env: &Env, platform: Platform) -> Option<String> {
    executable_candidates(command, env, platform).into_iter().find(|file| files.runnable(file, platform))
}

/// The file a bare name launches: only absolute `PATH` directories count, so a
/// program in the workspace can never take the engine's place. An explicit
/// path is the owner's setting and is returned unchanged.
pub fn resolve_launch_command(files: &dyn Files, command: &str, env: &Env, platform: Platform) -> Option<String> {
    let name = unquote(command);
    if name.is_empty() {
        return None;
    }
    if name.contains('/') || (platform.is_windows() && name.contains('\\')) {
        return Some(command.to_owned());
    }
    executable_candidates(&name, env, platform)
        .iter()
        .filter(|file| fixed_location(file, platform))
        .find_map(|file| scan_engine_executable(files, file, env, platform))
}

/// The executable that would run, through symlinks, so an upgrade or a moved
/// install is a new entry. A Windows wrapper (npm's, DeepSeek Desktop's) does
/// not change on upgrade; what it starts does.
pub fn executable_signature(command: &str, env: &Env) -> Value {
    let Some(resolved) = resolve_engine_executable(command, env, Platform::current()) else {
        return json!([command, null]);
    };
    let real = crate::file_times::real_path(&resolved).unwrap_or_else(|_| resolved.clone());
    let mut signatures = vec![file_signature(&real)];
    if cfg!(windows) && re!(r"\.cmd$", "i").test(&resolved) {
        if let Some(desktop) = deepseek_desktop_launcher(&resolved) {
            // DeepSeek Desktop: its runtime and the archive holding the CLI.
            signatures.push(file_signature(&desktop.executable));
            let archive = desktop.entrypoint.find("app.asar").map_or("", |at| &desktop.entrypoint[..at + "app.asar".len()]);
            signatures.push(file_signature(archive));
        } else if let Some(entry) = npm_shim_entrypoint(&resolved) {
            signatures.push(file_signature(&entry));
        }
    }
    Value::Array(signatures)
}

/// A file as it is now; any change of it gives another value.
pub fn file_signature(file: &str) -> Value {
    match crate::file_times::FileTimes::read(file) {
        Some(info) => json!([file, info.size, info.mtime_ms(), info.ctime_ms(), info.ino]),
        None => json!([file, null]),
    }
}

/// Whether the process we actually started is DeepSeek Desktop's own runtime,
/// independent of the profile source and of any later change to `PATH` or the
/// launcher during an update.
pub fn uses_windows_deepseek_desktop(child: &ChildProcess) -> bool {
    child.is_deepseek_desktop()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopLauncher {
    pub executable: String,
    pub entrypoint: String,
}

/// Recognize only the vendor's exact Desktop shim, never arbitrary batch code.
pub fn deepseek_desktop_launcher(shim: &str) -> Option<DesktopLauncher> {
    desktop_launcher(&Disk, paths::HOST, shim)
}

/// The launcher DeepSeek Desktop installs, with normalized line ends.
pub(crate) const DESKTOP_SHIM: &str = concat!(
    "@echo off\n",
    "setlocal DisableDelayedExpansion\n",
    "set \"ELECTRON_RUN_AS_NODE=1\"\n",
    r#""%~dp0..\..\..\..\DeepSeek Harness.exe" --expose-internals "%~dp0..\..\..\app.asar\dsh\node_modules\@deepseek-ai\dsh-desktop-host\lib\cli.js" %*"#,
    "\n",
    "exit /b %errorlevel%",
);

fn desktop_launcher(files: &dyn Files, paths: Paths, shim: &str) -> Option<DesktopLauncher> {
    if paths.basename(shim).to_lowercase() != "dsh.cmd" || files.stat(shim)?.size > 16384 {
        return None;
    }
    let body = String::from_utf8_lossy(&files.read(shim, 16385)?).into_owned();
    let body = body.strip_prefix('\u{feff}').unwrap_or(&body).replace("\r\n", "\n");
    if trim(&body) != DESKTOP_SHIM {
        return None;
    }
    let directory = paths.dirname(shim);
    let executable = paths.resolve(&[&directory, "../../../..", "DeepSeek Harness.exe"]);
    let archive = paths.resolve(&[&directory, "../../..", "app.asar"]);
    if !files.stat(&executable)?.is_file || !files.stat(&archive)?.is_file {
        return None;
    }
    let entrypoint = paths.join(&[&archive, "dsh/node_modules/@deepseek-ai/dsh-desktop-host/lib/cli.js"]);
    Some(DesktopLauncher { executable, entrypoint })
}

/// The script an npm launcher runs, if `shim` is one.
pub fn npm_shim_entrypoint(shim: &str) -> Option<String> {
    npm_entrypoint(&Disk, paths::HOST, shim)
}

fn npm_entrypoint(files: &dyn Files, paths: Paths, shim: &str) -> Option<String> {
    // 16384 UTF-16 units are at most three times as many bytes.
    let body = String::from_utf8_lossy(&files.read(shim, 3 * 16384 + 1)?).into_owned();
    if len16(&body) > 16384 {
        return None;
    }
    let found = re!(r#""%~?dp0%?[\\/]([^"\r\n]+\.(?:js|mjs|cjs))""#, "i").exec(&body)?;
    let directory = paths.dirname(shim);
    let parts: Vec<&str> = std::iter::once(directory.as_str()).chain(found.get(1)?.split(['\\', '/'])).collect();
    let candidate = paths.resolve(&parts);
    files.stat(&candidate)?.is_file.then_some(candidate)
}

/// The Node program that runs npm launchers directly on Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeRuntime {
    pub executable: String,
    /// The program is Electron and acts as Node only when told to.
    pub electron: bool,
}

impl NodeRuntime {
    pub fn current() -> Option<Self> {
        let executable = var("TAROBOT_NODE_EXECUTABLE").filter(|file| !file.is_empty())?;
        Some(Self { executable, electron: var("ELECTRON_RUN_AS_NODE").is_some_and(|value| !value.is_empty()) })
    }
}

/// What Windows launch code looks at besides the command itself.
pub struct WindowsHost<'a> {
    pub files: &'a dyn Files,
    pub node: Option<NodeRuntime>,
    pub env: &'a Env,
    pub cwd: &'a str,
}

/// The process to create for a command on Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsLaunch {
    pub program: String,
    pub args: Vec<String>,
    /// The arguments already are a command line (`windowsVerbatimArguments`).
    pub verbatim: bool,
    /// `ELECTRON_RUN_AS_NODE=1` is added to the environment.
    pub electron_as_node: bool,
    pub deepseek_desktop: bool,
    /// The command, when nothing was found for it: exit code 1 of `cmd.exe`
    /// then means "not found" and is reported as `spawn <command> ENOENT`.
    pub missing: Option<String>,
}

/// PATHEXT, npm shims, spaces and shell metacharacters use cross-spawn's
/// Windows escaping. Prompts stay on stdin; a shell never sees them.
pub fn plan_windows_launch(host: &WindowsHost, command: &str, args: &[String], cwd: Option<&str>, env: Option<&Env>) -> Res<WindowsLaunch> {
    let own = env.unwrap_or(host.env);
    let resolved = scan_engine_executable(host.files, command, own, Platform::Win32);
    let direct = |program: String, first: Vec<String>| WindowsLaunch {
        program,
        args: first.into_iter().chain(args.iter().cloned()).collect(),
        verbatim: false,
        electron_as_node: false,
        deepseek_desktop: false,
        missing: None,
    };
    if let Some(shim) = resolved.as_deref().filter(|file| re!(r"\.cmd$", "i").test(file)) {
        // cmd.exe loses the extra App-tool pipes. Electron may then reuse those fd
        // numbers for its ASAR archive, so keep the official Desktop runtime direct.
        if let Some(desktop) = desktop_launcher(host.files, paths::WIN32, shim) {
            return Ok(WindowsLaunch {
                electron_as_node: true,
                deepseek_desktop: true,
                ..direct(desktop.executable, vec!["--expose-internals".to_owned(), desktop.entrypoint])
            });
        }
        // npm's JS launcher can run directly with our Node. Avoiding an
        // intermediate cmd.exe preserves DSH's additional IPC pipe handles too.
        if let Some(node) = &host.node
            && let Some(entry) = npm_entrypoint(host.files, paths::WIN32, shim)
        {
            return Ok(WindowsLaunch { electron_as_node: node.electron, ..direct(node.executable.clone(), vec![entry]) });
        }
    }
    let target = resolved.unwrap_or_else(|| command.to_owned());
    if re!(r"\.ps1$", "i").test(&target) {
        let first = ["-NoLogo", "-NoProfile", "-File", &target].map(str::to_owned);
        return Ok(direct("powershell.exe".to_owned(), first.into()));
    }
    cross_spawn(host, &target, args, cwd, own)
}

/// `cross-spawn`'s `parse` for Windows.
fn cross_spawn(host: &WindowsHost, target: &str, args: &[String], cwd: Option<&str>, env: &Env) -> Res<WindowsLaunch> {
    let find = |command: &str| which(host, command, cwd, env, false).or_else(|| which(host, command, cwd, env, true));
    let mut command = target.replace('"', "");
    let mut args = args.to_vec();
    let found = find(&command);
    let missing = found.is_none().then(|| target.to_owned());
    let mut file = found.clone();
    if let Some(script) = &found
        && let Some(program) = shebang(host.files, script)
    {
        args.insert(0, script.clone());
        command = program;
        file = find(&command);
    }
    if !file.as_deref().is_some_and(|file| re!(r"\.(?:com|exe)$", "i").test(file)) {
        command = paths::WIN32.normalize(&command);
        let batch = is_batch(&find, &command, file.as_deref());
        if let Some(file) = file.as_ref().filter(|_| batch) {
            command = paths::WIN32.normalize(file);
        }
        let mut line = quoted_name(&command)?;
        for arg in &args {
            line.push(' ');
            line.push_str(&if batch { batch_argument(arg)? } else { shell_argument(arg)? });
        }
        args = ["/d", "/e:on", "/v:off", "/s", "/c"].map(str::to_owned).to_vec();
        args.push(format!("\"{line}\""));
        // `process.env` ignores the case of names on Windows.
        let shell = host.env.lookup("COMSPEC", Platform::Win32).filter(|shell| !shell.is_empty());
        return Ok(WindowsLaunch {
            program: shell.unwrap_or("cmd.exe").to_owned(),
            args,
            verbatim: true,
            electron_as_node: false,
            deepseek_desktop: false,
            missing,
        });
    }
    Ok(WindowsLaunch { program: command, args, verbatim: false, electron_as_node: false, deepseek_desktop: false, missing })
}

fn is_batch(find: &impl Fn(&str) -> Option<String>, command: &str, file: Option<&str>) -> bool {
    let batch = re!(r"\.(?:bat|cmd)$", "i");
    let strip = |name: &str| re!(r"[.\s]+$").replace(name, "");
    match file {
        Some(file) => batch.test(&strip(file)),
        None => {
            // cmd.exe might still find a batch file after stripping trailing
            // dots and spaces, e.g. `foo ` might run `foo.bat`.
            let stripped = strip(command);
            let file = if stripped == command { None } else { find(&stripped) };
            batch.test(file.as_deref().unwrap_or(&stripped))
        }
    }
}

/// `which.sync` as `resolveCommand` calls it, including the current directory
/// that Windows searches first.
fn which(host: &WindowsHost, command: &str, cwd: Option<&str>, env: &Env, any_extension: bool) -> Option<String> {
    let paths = paths::WIN32;
    // `process.chdir(options.cwd)`, which keeps the old one when it fails.
    let current = match cwd {
        Some(cwd) if host.files.stat(&paths.resolve(&[host.cwd, cwd])).is_some_and(|info| info.is_dir) => paths.resolve(&[host.cwd, cwd]),
        _ => host.cwd.to_owned(),
    };
    let not_empty = |value: &&str| !value.is_empty();
    let path = env.iter().filter(|(name, _)| name.to_uppercase() == "PATH").last().map(|(_, value)| value);
    let path = path.filter(not_empty).or_else(|| host.env.lookup("PATH", Platform::Win32)).unwrap_or("");
    let extensions = if any_extension {
        ";"
    } else {
        env.iter()
            .find(|(name, _)| name.to_uppercase() == "PATHEXT")
            .map(|(_, value)| value)
            .filter(not_empty)
            .or_else(|| host.env.lookup("PATHEXT", Platform::Win32).filter(not_empty))
            .unwrap_or(".EXE;.CMD;.BAT;.COM")
    };
    let dirs: Vec<&str> = if command.contains(['/', '\\']) { vec![""] } else { std::iter::once(current.as_str()).chain(path.split(';')).collect() };
    let mut tried: Vec<&str> = extensions.split(';').collect();
    if command.contains('.') && tried.first() != Some(&"") {
        tried.insert(0, "");
    }
    let allowed = |file: &str| extensions.split(';').any(|extension| extension.is_empty() || file.to_lowercase().ends_with(&extension.to_lowercase()));
    for dir in dirs {
        let dir = if dir.len() > 1 && dir.starts_with('"') && dir.ends_with('"') { &dir[1..dir.len() - 1] } else { dir };
        let mut base = paths.join(&[dir, command]);
        if dir.is_empty() && (command.starts_with("./") || command.starts_with(".\\")) {
            base = format!("{}{base}", &command[..2]);
        }
        for extension in &tried {
            let file = format!("{base}{extension}");
            let place = paths.resolve(&[&current, &file]);
            if host.files.stat(&place).is_some_and(|info| info.is_file) && allowed(&file) {
                return Some(match cwd {
                    Some(cwd) => paths.resolve(&[host.cwd, cwd, &file]),
                    None => paths.resolve(&[host.cwd, &file]),
                });
            }
        }
    }
    None
}

/// The program named in the first line of a script, with its first argument.
fn shebang(files: &dyn Files, file: &str) -> Option<String> {
    let head = files.read(file, 150)?;
    let head = String::from_utf8_lossy(&head).into_owned();
    let line = re!(r"^#!(.*)").exec(&head)?.get(0)?.to_owned();
    let line = re!(r"#! ?").replace(&line, "");
    let mut words = line.split(' ');
    let binary = words.next().unwrap_or("").rsplit('/').next().unwrap_or("").to_owned();
    let argument = words.next().filter(|word| !word.is_empty());
    let program = match (binary.as_str(), argument) {
        ("env", argument) => argument?.to_owned(),
        (_, Some(argument)) => format!("{binary} {argument}"),
        (_, None) => binary,
    };
    (!program.is_empty()).then_some(program)
}

fn one_line(text: &str) -> Res {
    if text.contains(['\r', '\n']) {
        return Err(JsError::type_error("The command and its arguments cannot contain line breaks when executed through cmd.exe"));
    }
    Ok(())
}

/// `%VAR%` is expanded even inside quotes; `%cd:~,%` is an empty text that
/// interrupts the expansion.
fn escape_percent(text: &str) -> String {
    text.replace('%', "%%cd:~,%")
}

/// Quotes an argument for programs that follow the Microsoft C runtime rules.
fn quote_argument(arg: &str, escaped_quote: &str) -> String {
    let mut quoted = String::from("\"");
    let mut backslashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }
        if ch == '"' {
            quoted.push_str(&"\\".repeat(backslashes * 2));
            quoted.push_str(escaped_quote);
        } else {
            quoted.push_str(&"\\".repeat(backslashes));
            quoted.push(ch);
        }
        backslashes = 0;
    }
    quoted.push_str(&"\\".repeat(backslashes * 2));
    quoted.push('"');
    quoted
}

fn quoted_name(command: &str) -> Res<String> {
    one_line(command)?;
    Ok(format!("\"{}\"", escape_percent(command)))
}

fn shell_argument(arg: &str) -> Res<String> {
    one_line(arg)?;
    let quoted = quote_argument(arg, "\\\"");
    Ok(escape_percent(&re!(r#"([()\][!^"`<>&|;, *?])"#).replace_all(&quoted, "^$1")))
}

fn batch_argument(arg: &str) -> Res<String> {
    one_line(arg)?;
    Ok(escape_percent(&quote_argument(arg, "\"\"")))
}

/// Starts an engine program. Same events, streams and errors as
/// [`crate::child::spawn`]; on Windows it also knows launcher files.
pub fn spawn_engine<A: AsRef<str>>(command: &str, args: &[A], options: SpawnOptions) -> Res<ChildProcess> {
    if !cfg!(windows) {
        return spawn(command, args, options);
    }
    let args: Vec<String> = args.iter().map(|arg| arg.as_ref().to_owned()).collect();
    let own = Env::current();
    let cwd = paths::cwd();
    let host = WindowsHost { files: &Disk, node: NodeRuntime::current(), env: &own, cwd: &cwd };
    let plan = plan_windows_launch(&host, command, &args, options.cwd.as_deref(), options.env.as_ref())?;
    let mut options = SpawnOptions { windows_hide: true, windows_verbatim: plan.verbatim, ..options };
    if plan.electron_as_node {
        let mut env = options.env.take().unwrap_or(own);
        env.set("ELECTRON_RUN_AS_NODE", "1");
        options.env = Some(env);
    }
    let child = spawn(&plan.program, &plan.args, options)?;
    if plan.deepseek_desktop {
        child.mark_deepseek_desktop();
    }
    if let Some(command) = plan.missing {
        child.report_missing(command, args);
    }
    Ok(child)
}

/// [`spawn_engine`] for adapters that let tests replace it.
pub fn spawn_engine_fn() -> SpawnFn {
    Rc::new(spawn_engine)
}
