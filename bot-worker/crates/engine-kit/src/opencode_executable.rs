//! `src/runtime/opencode-executable.ts`. The options of `scanOpenCodeAuto`
//! that only the Hub's settings page uses (a finished `PATH` walk, the login
//! shell's hit, a remembered file, `standaloneOnly`) are not here.
use tb_js::re;

use crate::engine_process::{absolute_location, executable_candidates, resolve_launch_command, scan_engine_executable, unquote};
use crate::env::{Env, Platform};
use crate::executable_scan::{Disk, Files};
use crate::omp_executable::{resolve_dir, system_bin_dirs, trimmed};
use crate::paths::{self, HOST, WIN32};

/// OpenCode's configuration directory: `OPENCODE_CONFIG_DIR`,
/// `$XDG_CONFIG_HOME/opencode` or `~/.config/opencode`.
pub fn opencode_config_dir(env: &Env, home_dir: &str, cwd: Option<&str>) -> String {
    if let Some(explicit) = trimmed(env, "OPENCODE_CONFIG_DIR") {
        return resolve_dir(explicit, home_dir, cwd);
    }
    if let Some(xdg) = trimmed(env, "XDG_CONFIG_HOME") {
        return HOST.join(&[&resolve_dir(xdg, home_dir, cwd), "opencode"]);
    }
    HOST.join(&[home_dir, ".config", "opencode"])
}

/// The file an `opencode` launch runs, found like Pi's.
pub fn resolve_opencode_launch_command(command: &str, env: &Env, platform: Platform) -> Option<String> {
    resolve_launch_command(&Disk, command, env, platform)
}

/// The Electron GUI on Windows and the packaged Linux GUI share the CLI's
/// name; this is the CLI beside such a GUI. A known Electron install root is
/// still a GUI location when its resources folder is absent for a moment
/// during a Desktop update.
fn desktop_companion(files: &dyn Files, file: &str, platform: Platform) -> Option<String> {
    match platform {
        Platform::Win32 if re!(r"^[A-Za-z]:[\\/].*[\\/]opencode\.exe$", "i").test(file) => {
            let dir = WIN32.dirname(file);
            let cli = WIN32.join(&[&dir, "resources", "opencode-cli.exe"]);
            let known = re!(r"[\\/]Programs[\\/](?:OpenCode|ai\.opencode\.desktop|@opencodedesktop)$", "i").test(&dir);
            (known || files.runnable(&cli, platform)).then_some(cli)
        }
        Platform::Linux if file == "/usr/bin/opencode" || file == "/bin/opencode" => {
            let cli = "/usr/share/opencode/opencode-cli";
            files.runnable(cli, platform).then(|| cli.to_owned())
        }
        _ => None,
    }
}

/// One search order for launch, catalog, Doctor and settings: the command to
/// use. Never adds an app's resources folder to `PATH` or looks through
/// versioned staging caches.
pub fn scan_opencode_auto(files: &dyn Files, env: &Env, platform: Platform) -> Option<String> {
    let (windows, p) = (platform.is_windows(), paths::of(platform));
    let runs = |file: &str| files.runnable(file, platform);
    let companion_of = |file: &str| desktop_companion(files, file, platform);
    let mut companion = None;
    if let Some(first) = scan_engine_executable(files, "opencode", env, platform) {
        companion = companion_of(&first);
        if companion.is_none() {
            return Some("opencode".to_owned());
        }
        // A bare launch would reopen the GUI. Use the absolute path of a later CLI.
        let later = executable_candidates("opencode", env, platform)
            .into_iter()
            .find(|file| *file != first && p.is_absolute(file) && runs(file) && companion_of(file).is_none());
        if later.is_some() {
            return later;
        }
    }
    let place = |key: &str| absolute_location(env.lookup(key, platform), platform).map(str::to_owned);
    let home = place(if windows { "USERPROFILE" } else { "HOME" });
    let home = home.as_deref();
    let app_data = |key: &str, folder: &str| place(key).or_else(|| Some(p.join(&[home?, "AppData", folder])));
    let local_app_data = app_data("LOCALAPPDATA", "Local").filter(|_| windows);
    let roaming = app_data("APPDATA", "Roaming").filter(|_| windows);

    let mut dirs = Vec::new();
    if let Some(home) = home {
        dirs.push(p.join(&[home, ".opencode", "bin"]));
    }
    if let Some(bun) = place("BUN_INSTALL") {
        dirs.push(p.join(&[&bun, "bin"]));
    }
    if let Some(home) = home {
        dirs.extend([p.join(&[home, ".bun", "bin"]), p.join(&[home, ".local", "bin"])]);
    }
    dirs.extend(system_bin_dirs(platform).iter().map(|dir| (*dir).to_owned()));
    if let Some(local) = &local_app_data {
        dirs.extend([p.join(&[local, "opencode", "bin"]), p.join(&[local, "Programs", "OpenCode"])]);
    }
    if let Some(roaming) = roaming {
        dirs.push(p.join(&[&roaming, "npm"]));
    }
    if windows && let Some(home) = home {
        dirs.push(p.join(&[home, "scoop", "shims"]));
    }
    let names: &[&str] = if windows { &["opencode.exe", "opencode.cmd", "opencode.ps1"] } else { &["opencode"] };
    for candidate in dirs.iter().flat_map(|dir| names.iter().map(|name| p.join(&[dir, name]))) {
        if !runs(&candidate) {
            continue;
        }
        match companion_of(&candidate) {
            None => return Some(candidate),
            Some(cli) => companion = companion.or(Some(cli)),
        }
    }

    let mut bundles: Vec<String> = companion.iter().cloned().collect();
    match platform {
        Platform::Darwin => {
            let own = home.map(|home| p.join(&[home, "Applications"]));
            for root in ["/Applications"].into_iter().chain(own.as_deref()) {
                bundles.push(p.join(&[root, "OpenCode.app", "Contents", "Resources", "opencode-cli"]));
            }
        }
        Platform::Win32 => {
            // Current installer and earlier Electron installations, including in-place migrations.
            for folder in ["ai.opencode.desktop", "OpenCode", "@opencodedesktop"] {
                let Some(local) = &local_app_data else { break };
                let root = p.join(&[local, "Programs", folder]);
                bundles.extend([p.join(&[&root, "opencode-cli.exe"]), p.join(&[&root, "resources", "opencode-cli.exe"])]);
            }
        }
        Platform::Linux => bundles.extend(["/usr/share/opencode/opencode-cli", "/opt/OpenCode/resources/opencode-cli"].map(str::to_owned)),
        Platform::Other => {}
    }
    // Do not fall back to bare "opencode" when that would run the GUI: a
    // missing companion is reported to launchers by its path.
    bundles.into_iter().find(|file| runs(file)).or(companion)
}

pub fn opencode_executable_override(env: &Env, platform: Platform) -> Option<String> {
    env.lookup("OPENCODE_EXECUTABLE", platform).filter(|value| !value.is_empty()).map(unquote)
}

pub fn resolve_opencode_executable(env: &Env, platform: Platform) -> String {
    resolve_opencode_executable_in(&Disk, env, platform)
}

pub fn resolve_opencode_executable_in(files: &dyn Files, env: &Env, platform: Platform) -> String {
    opencode_executable_override(env, platform).or_else(|| scan_opencode_auto(files, env, platform)).unwrap_or_else(|| "opencode".to_owned())
}
