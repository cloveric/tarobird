//! Paths and the search for engine programs on every platform, against
//! recorded results, with the tests of `tests/pi-executable.test.ts` and the
//! executable part of `tests/opencode-executable-and-discovery.test.ts`.
mod common;

use std::collections::HashSet;

use common::{Check, or_undefined, vectors};
use tb_engine_kit::deepseek_executable::resolve_deepseek_executable_in;
use tb_engine_kit::engine_process::{executable_candidates, resolve_launch_command, scan_engine_executable};
use tb_engine_kit::executable_scan::{FileInfo, Files};
use tb_engine_kit::omp_executable::*;
use tb_engine_kit::opencode_executable::*;
use tb_engine_kit::paths::{POSIX, WIN32};
use tb_engine_kit::pi_executable::*;
use tb_engine_kit::{Env, Platform};
use tb_js::json::ValueExt;
use tb_js::{Value, json};

struct Listed(HashSet<String>);

impl Files for Listed {
    fn runnable(&self, file: &str, _platform: Platform) -> bool {
        self.0.contains(file)
    }
    fn stat(&self, file: &str) -> Option<FileInfo> {
        self.0.contains(file).then_some(FileInfo { is_file: true, is_dir: false, size: 0 })
    }
    fn read(&self, _file: &str, _limit: usize) -> Option<Vec<u8>> {
        None
    }
}

fn listed(files: &[&str]) -> Listed {
    Listed(files.iter().map(|file| (*file).to_owned()).collect())
}

fn env_of(value: &Value) -> Env {
    value.as_object().unwrap().iter().map(|(name, value)| (name.as_str(), value.as_str().unwrap())).collect()
}

#[test]
fn recorded_paths() {
    // Recorded there too: `D:x` depends on the working directory.
    std::env::set_current_dir("/").unwrap();
    let mut check = Check::default();
    for case in vectors("kit-programs").arr_prop("paths").unwrap() {
        let posix = case.str_prop("name") == Some("posix");
        let (p, base, short) = if posix { (POSIX, "/base/dir", "/base") } else { (WIN32, "C:\\base\\dir", "C:\\base") };
        let (text, other) = (case.str_prop("text").unwrap(), case.str_prop("other").unwrap());
        let label = format!("{} {text:?} {other:?}", case["name"]);
        check.same(&format!("normalize {label}"), json!(p.normalize(text)), &case["normalize"]);
        check.same(&format!("dirname {label}"), json!(p.dirname(text)), &case["dirname"]);
        check.same(&format!("basename {label}"), json!(p.basename(text)), &case["basename"]);
        check.same(&format!("extname {label}"), json!(p.extname(text)), &case["extname"]);
        check.same(&format!("absolute {label}"), json!(p.is_absolute(text)), &case["absolute"]);
        check.same(&format!("join {label}"), json!(p.join(&[text, other])), &case["join"]);
        check.same(&format!("join3 {label}"), json!(p.join(&["root", text, "", other])), &case["join3"]);
        check.same(&format!("resolve {label}"), json!(p.resolve(&[base, text, other])), &case["resolve"]);
        let (from, to) = (p.resolve(&[short, text]), p.resolve(&[short, other]));
        // Node takes a server called `c:`, which cannot exist, for the drive.
        if !to.starts_with("\\\\c:") {
            check.same(&format!("relative {label}"), json!(p.relative(&from, &to)), &case["relative"]);
        }
    }
    check.finish(6900);
}

#[test]
fn recorded_program_searches() {
    let mut check = Check::default();
    for case in vectors("kit-programs").arr_prop("programs").unwrap() {
        let platform = Platform::from_name(case.str_prop("platform").unwrap());
        let files = Listed(case.arr_prop("files").unwrap().iter().map(|file| file.as_str().unwrap().to_owned()).collect());
        let (env, command) = (env_of(&case["env"]), case.str_prop("command").unwrap());
        let label = case.to_string();
        check.same(&format!("pi {label}"), json!(resolve_pi_executable_in(&files, &env, platform)), &case["pi"]);
        check.same(&format!("omp {label}"), json!(resolve_omp_executable_in(&files, &env, platform)), &case["omp"]);
        check.same(&format!("opencode {label}"), json!(resolve_opencode_executable_in(&files, &env, platform)), &case["opencode"]);
        check.same(&format!("deepseek {label}"), json!(resolve_deepseek_executable_in(&files, &env, platform)), &case["deepseek"]);
        check.same(&format!("launch {label}"), or_undefined(resolve_launch_command(&files, command, &env, platform)), &case["launch"]);
        check.same(&format!("found {label}"), or_undefined(scan_engine_executable(&files, command, &env, platform)), &case["found"]);
        check.same(&format!("candidates {label}"), json!(executable_candidates(command, &env, platform)), &case["candidates"]);
    }
    check.finish(10_000);
}

#[test]
fn recorded_directories() {
    let recorded = vectors("kit-programs");
    let mut check = Check::default();
    for case in recorded.arr_prop("expansions").unwrap() {
        let platform = Platform::from_name(case.str_prop("platform").unwrap());
        // Recorded on Windows, a path of another system is still written the Windows way.
        if cfg!(windows) && !platform.is_windows() {
            continue;
        }
        let out = expand_pi_path_on(case.str_prop("value").unwrap(), case.str_prop("home").unwrap(), platform);
        check.same(&case.to_string(), json!(out), &case["out"]);
    }
    if cfg!(unix) {
        for case in recorded.arr_prop("dirs").unwrap() {
            let (env, cwd) = (env_of(&case["env"]), case.str_prop("cwd"));
            check.same(&case.to_string(), json!(omp_agent_dir(&env, "/h/u", cwd)), &case["agent"]);
            check.same(&case.to_string(), json!(omp_native_sessions_dir(&env, "/h/u", cwd)), &case["sessions"]);
            check.same(&case.to_string(), json!(opencode_config_dir(&env, "/h/u", cwd)), &case["opencode"]);
        }
    }
    check.finish(if cfg!(windows) { 30 } else { 50 });
}

#[test]
fn file_urls_on_windows() {
    // From Node's documentation and its tests; the vectors cannot record them on another system.
    let expand = |value: &str| expand_pi_path_on(value, "C:\\Users\\a", Platform::Win32);
    assert_eq!(expand("file:///C:/a%20b/c"), "C:\\a b\\c");
    assert_eq!(expand("file://server/share/x"), "\\\\server\\share\\x");
    for unusable in ["file:///no-drive/x", "file:///C:/a%2Fb", "file:///C:/a%5cb", "file:///C:/%ff"] {
        assert_eq!(expand(unusable), unusable);
    }
}

fn pi(files: &[&str], env: &[(&str, &str)], platform: Platform) -> String {
    resolve_pi_executable_in(&listed(files), &env.iter().copied().collect(), platform)
}

#[test]
fn pi_discovery() {
    // An explicit path fails closed and goes before installed alternatives.
    let explicit = [("PI_EXECUTABLE", "\"C:\\missing folder\\pi.cmd\"")];
    assert_eq!(pi(&["C:\\bin\\pi.EXE"], &explicit, Platform::Win32), "C:\\missing folder\\pi.cmd");
    let env = [("USERPROFILE", "C:\\Users\\Example"), ("APPDATA", "C:\\Users\\Example\\AppData\\Roaming"), ("PATH", "C:\\bin")];
    let (managed, npm) = ("C:\\Users\\Example\\.pi\\agent\\bin\\pi.cmd", "C:\\Users\\Example\\AppData\\Roaming\\npm\\pi.cmd");
    assert_eq!(pi(&["C:\\bin\\pi.CMD", managed], &env, Platform::Win32), "pi");
    assert_eq!(pi(&[managed], &env, Platform::Win32), managed);
    assert_eq!(pi(&[managed, npm], &env, Platform::Win32), npm);
    let own = "/opt/pi-state/bin/pi";
    assert_eq!(pi(&[own], &[("HOME", "/home/example"), ("PI_CODING_AGENT_DIR", "/opt/pi-state")], Platform::Linux), own);
    assert_eq!(pi(&[own], &[("HOME", "/home/example"), ("PI_CODING_AGENT_DIR", "relative")], Platform::Darwin), "pi");
    assert_eq!(pi(&[], &[("USERPROFILE", "\\relative"), ("APPDATA", "bad\npath")], Platform::Win32), "pi");
}

#[cfg(unix)]
#[test]
fn opencode_discovery_on_disk() {
    let root = common::TempDir::new("opencode");
    let installed = root.script("home/.opencode/bin/opencode", "#!/bin/sh\nexit 0\n");
    let (home, bin) = (root.path("home"), root.path("home/.opencode/bin"));
    let env = |more: &[(&str, &str)]| [("HOME", home.as_str()), ("PATH", "")].iter().chain(more).copied().collect::<Env>();
    assert_eq!(resolve_opencode_executable(&env(&[]), Platform::Darwin), installed);
    let explicit = env(&[("OPENCODE_EXECUTABLE", "/opt/bin/opencode")]);
    assert_eq!(resolve_opencode_executable(&explicit, Platform::Darwin), "/opt/bin/opencode");
    let launch = |command, path: &str| resolve_opencode_launch_command(command, &env(&[("PATH", path)]), Platform::Darwin);
    assert_eq!(launch("/opt/bin/opencode", "").as_deref(), Some("/opt/bin/opencode"));
    assert_eq!(launch("opencode", &bin).as_deref(), Some(installed.as_str()));
    assert_eq!(launch("opencode", "relative:."), None);
}
