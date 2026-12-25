//! Fingerprints and quota scopes depend on inodes and file times, so the
//! original answers for the same files while this test runs. It needs the
//! worktree's node_modules and is skipped without them.
#![cfg(unix)]
mod common;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::symlink;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use common::{Check, TempDir};
use tb_engine_api::Engine;
use tb_engine_kit::adapter_account_quota::{AdapterQuotaCache, AdapterQuotaScope, QuotaCacheOptions};
use tb_engine_kit::engine_cli_fingerprint::{EngineCliSnapshot, inspect_engine_cli};
use tb_engine_kit::engine_process::executable_signature;
use tb_engine_kit::env::{Env, Platform};
use tb_js::{Value, json};

struct Original {
    process: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    check: Check,
}

impl Original {
    fn start() -> Option<Self> {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
        let tsx = format!("{root}/node_modules/tsx/dist/cli.mjs");
        if !std::path::Path::new(&tsx).exists() {
            tb_js::warn!("skipped: {tsx} is missing");
            return None;
        }
        let mut process =
            Command::new("node").args([&tsx, &format!("{root}/bot-worker/vectors/kit-live.ts")]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let (input, output) = (process.stdin.take().unwrap(), BufReader::new(process.stdout.take().unwrap()));
        Some(Self { process, input, output, check: Check::default() })
    }

    fn ask(&mut self, request: &Value) -> Value {
        writeln!(self.input, "{request}").unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        tb_js::json::parse(&line).unwrap()
    }

    fn compare(&mut self, label: &str, request: &Value, actual: Value) {
        let expected = self.ask(request);
        self.check.same(label, actual, &expected);
    }

    fn cli(&mut self, label: &str, engine: &str, env: &[(&str, &str)]) -> EngineCliSnapshot {
        let map: tb_js::Map<String, Value> = env.iter().map(|(name, value)| ((*name).to_owned(), json!(value))).collect();
        let env: Env = env.iter().copied().collect();
        let snapshot = inspect_engine_cli(engine, &env);
        self.compare(label, &json!({ "kind": "cli", "engine": engine, "env": map }), serde_json::to_value(&snapshot).unwrap());
        snapshot
    }

    fn finish(mut self, at_least: usize) {
        drop(self.input);
        assert!(self.process.wait().unwrap().success());
        self.check.finish(at_least);
    }
}

/// Whole and complete.
fn known(snapshot: &EngineCliSnapshot) -> String {
    snapshot.fingerprint.clone().unwrap()
}

/// Puts a new file in place of another, as installers do.
fn replace(dir: &TempDir, name: &str, content: &str) {
    let staged = dir.script(&format!("{name}.next"), content);
    std::fs::rename(staged, dir.path(name)).unwrap();
}

#[test]
fn notices_reinstalls_at_the_same_path() {
    let Some(mut original) = Original::start() else { return };
    let dir = TempDir::new("reinstall");
    let payload = "#!/bin/sh\necho codex-cli 0.172.0\n";
    let bin = dir.script("codex", payload);
    let root = dir.text();
    let env = [("PATH", root.as_str()), ("CODEX_EXECUTABLE", bin.as_str())];
    let first = original.cli("first", "codex", &env);
    assert_eq!(first.installation_id.as_deref(), Some(format!("codex:{bin}").as_str()));
    assert_eq!(known(&original.cli("again", "codex", &env)), known(&first));
    replace(&dir, "codex", payload);
    let renamed = original.cli("renamed", "codex", &env);
    assert_ne!(known(&renamed), known(&first));
    assert_eq!(renamed.installation_id, first.installation_id);
    std::fs::write(&bin, payload).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
    std::fs::File::options().write(true).open(&bin).unwrap().set_modified(later).unwrap();
    assert_ne!(known(&original.cli("overwritten", "codex", &env)), known(&renamed));
    std::fs::remove_file(&bin).unwrap();
    assert_eq!(original.cli("missing", "codex", &env).fingerprint, None);
    original.cli("no engine", "claude", &env);
    original.finish(6);
}

#[test]
fn follows_codex_packages_and_links() {
    let Some(mut original) = Original::start() else { return };
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let cpu = if cfg!(target_arch = "aarch64") { "aarch64" } else { "x86_64" };
    let (package, triple) = if cfg!(target_os = "macos") {
        (format!("@openai/codex-darwin-{arch}"), format!("{cpu}-apple-darwin"))
    } else {
        (format!("@openai/codex-linux-{arch}"), format!("{cpu}-unknown-linux-musl"))
    };
    for required in [false, true] {
        let dir = TempDir::new("layout");
        let root = "lib/node_modules/@openai/codex";
        let mut manifest = json!({ "name": "@openai/codex", "version": "0.172.0" });
        if required {
            manifest["optionalDependencies"] = json!({ package.as_str(): "0.172.0" });
        }
        dir.write(&format!("{root}/package.json"), manifest.to_string());
        let entry = dir.script(&format!("{root}/bin/codex.js"), "#!/usr/bin/env node\nconsole.log('v');\n");
        std::fs::create_dir_all(dir.path("bin")).unwrap();
        let link = dir.path("bin/codex");
        symlink(&entry, &link).unwrap();
        let bin = dir.path("bin");
        let env = [("PATH", bin.as_str()), ("CODEX_EXECUTABLE", link.as_str())];
        assert_eq!(original.cli("no vendor", "codex", &env).fingerprint.is_none(), required);

        let vendor = format!("{root}/node_modules/{package}/vendor/{triple}/bin");
        dir.script(&format!("{vendor}/codex"), "binary-v1");
        let first = original.cli("nested", "codex", &env);
        assert!(first.watch_dirs.contains(&dir.path(&vendor)) && first.watch_dirs.contains(&bin));
        dir.script(&format!("{vendor}/codex-code-mode-host"), "host-v1");
        let second = original.cli("host", "codex", &env);
        replace(&dir, &format!("{vendor}/codex"), "binary-v1");
        let third = original.cli("vendor swap", "codex", &env);
        assert!(known(&first) != known(&second) && known(&second) != known(&third));
        dir.script(&format!("lib/node_modules/{package}/vendor/{triple}/bin/codex"), "hoisted-v1");
        assert_ne!(known(&original.cli("hoisted", "codex", &env)), known(&third));
        std::fs::remove_file(dir.path(&format!("{vendor}/codex"))).unwrap();
        original.cli("only hoisted", "codex", &env);

        // The command through PATH, relative links, chains, loops.
        original.cli("through PATH", "codex", &[("PATH", bin.as_str())]);
        symlink("codex", dir.path("bin/second")).unwrap();
        symlink("../bin/second", dir.path("bin/third")).unwrap();
        symlink("loop-b", dir.path("bin/loop-a")).unwrap();
        symlink("loop-a", dir.path("bin/loop-b")).unwrap();
        for name in ["third", "loop-a"] {
            original.cli(name, "codex", &[("CODEX_EXECUTABLE", &dir.path(&format!("bin/{name}")))]);
        }
    }
    let dir = TempDir::new("pi");
    let pi = dir.script("node_modules/pi/dist/cli.js", "#!/usr/bin/env node\n");
    dir.write("node_modules/pi/package.json", "{}");
    original.cli("pi", "pi", &[("PI_EXECUTABLE", &pi)]);
    dir.write("node_modules/pi/dist/cli-runtime.js", "1");
    original.cli("pi runtime", "pi", &[("PI_EXECUTABLE", &pi)]);
    original.finish(20);
}

struct Random(u32);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as usize % limit
    }
    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }
}

/// A launcher script put together from what such scripts contain, with
/// mistakes. `ROOT` stands for the temporary directory.
fn wrapper(random: &mut Random) -> String {
    const HEADS: [&str; 9] =
        ["#!/bin/sh", "#!/bin/sh", "#!/usr/bin/env bash", "#!/bin/zsh -f", "#! /bin/dash", "#!/bin/SH", "#!/bin/sshd", "#!/usr/bin/python3", "no shebang sh"];
    const DIRS: [&str; 20] = [
        r#""$(cd "$(dirname "$0")" && pwd)""#,
        r#""$(cd -- "$(dirname -- "$0")" > /dev/null 2>&1 && pwd -L)""#,
        r#""$(cd "$(dirname "$0")" >/dev/null && pwd -P)""#,
        "$(dirname $0)",
        r#"$(dirname "$0")"#,
        r#"$( dirname -- '$0' )"#,
        r#"$(dirname "$(readlink -f "$0")")"#,
        r#""$(dirname $(realpath "$0"))""#,
        r#""$(dirname "$(readlink "$0")")""#,
        "ROOT/src",
        "'ROOT/a dir'",
        r"ROOT/a\ dir",
        r#""$DIR/..""#,
        r#""${DIR}"/src"#,
        "$(pwd)",
        "relative",
        r#"ROOT/src extra"#,
        "`pwd`",
        "\"unclosed",
        "${DIR:-ROOT}",
    ];
    const TARGETS: [&str; 29] = [
        "ROOT/src/helper",
        r#""ROOT/src/helper""#,
        "'ROOT/a dir/helper'",
        r"ROOT/a\ dir/helper",
        r#""ROOT/a dir/real.js""#,
        "ROOT/src/missing",
        r#""$DIR/helper""#,
        r#""$DIR/a dir/helper""#,
        "${DIR}/helper",
        "$DIR/../src/helper",
        r#""$DIR"/hel'per'"#,
        r#""$(dirname "$0")/helper""#,
        r#"$(dirname "$0")/real.js"#,
        r#""$(dirname "$(readlink -f "$0")")/helper""#,
        r#""$(cd "$(dirname "$0")" && pwd -P)/helper""#,
        "helper",
        "./helper",
        "ROOT/src/hel*",
        r#""ROOT/src/hel*""#,
        r#""ROOT/src/helper"#,
        "`which helper`",
        r#""$1""#,
        "$UNKNOWN/helper",
        r#""ROOT/src/\$x""#,
        "ROOT/src/link",
        "ROOT/bin/helper",
        r#""${DIR}/link.js""#,
        "$(dirname $(dirname $0))/helper",
        "ROOT/src/../src/./helper",
    ];
    const BEFORE: [&str; 18] = [
        "",
        "",
        "",
        "",
        "-- ",
        "-a name ",
        "-cl ",
        "-c -a 'x y' ",
        "node ",
        "env node ",
        "/usr/bin/env -S FOO=1 node ",
        "ROOT/bin/node --flag -- ",
        "bun run ",
        "python3 -u ",
        "env ",
        "-x ",
        "env A=1 ",
        "deno --allow-all ",
    ];
    const AFTER: [&str; 10] = [r#" "$@""#, r#" "$@""#, "", " $@", ";", " > /dev/null", " # note", " || exit 1", "&& echo", " 'open"];
    const OTHER: [&str; 11] = [
        "set -e",
        "",
        "# exec ROOT/src/real.js",
        "echo exec",
        "execute ROOT/src/real.js",
        "exec",
        "exec 2>&1",
        "if true; then",
        "fi",
        "export PATH=ROOT/bin:$PATH",
        "A=1 exec ROOT/src/helper",
    ];
    let end = random.pick(&["\n", "\n", "\n", "\r\n"]);
    let mut lines = vec![random.pick(&HEADS).to_owned()];
    for _ in 0..random.below(5) {
        let indent = random.pick(&["", "", "  ", "\t"]);
        let line = match random.below(7) {
            0 => random.pick(&OTHER).to_owned(),
            1..=3 => format!("{}{}={}", random.pick(&["", "", "export ", "local "]), random.pick(&["DIR", "DIR", "DIR", "BIN", "2X"]), random.pick(&DIRS)),
            _ => format!("exec {}{}{}", random.pick(&BEFORE), random.pick(&TARGETS), random.pick(&AFTER)),
        };
        lines.push(format!("{indent}{line}"));
    }
    lines.push(format!("exec {}{}{}", random.pick(&BEFORE), random.pick(&TARGETS), random.pick(&AFTER)));
    lines.join(end)
}

#[test]
fn reads_launcher_scripts_like_the_original() {
    let Some(mut original) = Original::start() else { return };
    let dir = TempDir::new("wrappers");
    let root = dir.text();
    for place in ["src", "bin", "a dir", "src/a dir"] {
        dir.script(&format!("{place}/helper"), "#!/bin/sh\necho v1\n");
        dir.script(&format!("{place}/real.js"), "console.log(1);\n");
    }
    dir.write("src/package.json", "{}");
    dir.script("bin/node", "");
    symlink("helper", dir.path("src/link")).unwrap();
    symlink("../a dir/real.js", dir.path("src/link.js")).unwrap();
    symlink(dir.path("src"), dir.path("linked")).unwrap();
    let mut random = Random(77);
    let mut complete = 0;
    for number in 0..1500 {
        let text = wrapper(&mut random).replace("ROOT", &root);
        dir.script("src/wrapper", &text);
        if number % 100 == 0 {
            let _ = std::fs::remove_file(dir.path("bin/wrapper"));
            symlink(if number % 200 == 0 { "../src/wrapper" } else { "../linked/wrapper" }, dir.path("bin/wrapper")).unwrap();
        }
        let place = random.pick(&["src", "bin", "linked"]);
        let command = dir.path(&format!("{place}/wrapper"));
        complete += usize::from(original.cli(&format!("{place}\n{text}"), "claude", &[("CLAUDE_EXECUTABLE", &command)]).fingerprint.is_some());
    }
    assert!((300..1400).contains(&complete), "{complete}");

    // Launchers of npm, whole and without their target.
    for body in [
        "@ECHO off\r\n\"%_prog%\"  \"%dp0%\\node_modules\\tool\\cli.js\" %*\r\n",
        "\u{feff}@\"%~dp0\\..\\src\\real.js\" %*",
        "\"%~dp0/%NAME%/cli.js\"",
        "@echo off\r\necho other",
        "",
    ] {
        let shim = dir.script("shims/tool.cmd", body);
        original.cli(body, "claude", &[("CLAUDE_EXECUTABLE", &shim)]);
    }
    dir.write("shims/node_modules/tool/cli.js", "1");
    dir.write("shims/node_modules/tool/package.json", "{}");
    dir.script("shims/tool.cmd", "\"%dp0%\\node_modules\\tool\\cli.js\" %*");
    assert!(original.cli("npm", "claude", &[("CLAUDE_EXECUTABLE", &dir.path("shims/tool.cmd"))]).fingerprint.is_some());

    for command in [dir.path("bin/wrapper"), dir.path("src/helper"), dir.path("nowhere"), "helper".to_owned()] {
        let bin = dir.path("bin");
        let actual = executable_signature(&command, &[("PATH", bin.as_str())].into_iter().collect());
        original.compare(&command, &json!({ "kind": "signature", "command": command, "env": { "PATH": bin } }), actual);
    }
    original.finish(1500);
}

#[test]
fn wrapper_links_belong_to_the_invocation_directory() {
    let Some(mut original) = Original::start() else { return };
    let dir = TempDir::new("invocation");
    let source = dir.script("src/codex-wrapper.sh", "#!/bin/sh\nexec \"$(dirname \"$0\")/helper\" \"$@\"\n");
    dir.script("bin/helper", "#!/bin/sh\necho link-v1\n");
    dir.script("src/helper", "#!/bin/sh\necho decoy-v1\n");
    let link = dir.path("bin/codex");
    symlink(source, &link).unwrap();
    let env = [("CODEX_EXECUTABLE", link.as_str())];
    let first = original.cli("first", "codex", &env);
    replace(&dir, "src/helper", "#!/bin/sh\necho decoy-v2\n");
    assert_eq!(known(&original.cli("decoy", "codex", &env)), known(&first));
    std::fs::remove_file(dir.path("bin/helper")).unwrap();
    assert_eq!(original.cli("gone", "codex", &env).fingerprint, None);
    dir.script("bin/helper", "#!/bin/sh\necho link-v2\n");
    assert_ne!(known(&original.cli("restored", "codex", &env)), known(&first));
    original.finish(4);
}

/// Compares one scope: label, engine, platform, more variables.
type Compare<'a> = &'a mut dyn FnMut(&str, Engine, &str, &[(&str, &str)]) -> AdapterQuotaScope;

#[test]
fn quota_scopes_of_file_metadata_are_the_same() {
    let Some(mut original) = Original::start() else { return };
    let dir = TempDir::new("scopes");
    let config = dir.write("bot/config.json", "{\"engine\":\"kimi\",\"model\":\"one\"}");
    let home = dir.path("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut scope = |label: &str, engine: Engine, platform: &str, extra: &[(&str, &str)]| {
        let env: Vec<(&str, &str)> = [("HOME", home.as_str()), ("USERPROFILE", home.as_str())].iter().chain(extra).copied().collect();
        let map: tb_js::Map<String, Value> = env.iter().map(|(name, value)| ((*name).to_owned(), json!(value))).collect();
        let options = QuotaCacheOptions { cwd: None, config_path: Some(config.clone()), platform: Platform::from_name(platform), proof_key: vec![7; 32] };
        let actual = AdapterQuotaCache::new(engine, "tool", env.into_iter().collect::<Env>(), options).capture("worker");
        let revision = if actual.antigravity_unified { &actual.revision[..actual.revision.len() - 64] } else { &actual.revision };
        let mut value = json!({
            "credentialRevision": actual.credential_revision, "accountIdentity": actual.account_identity,
            "verifiable": actual.verifiable, "authMode": actual.auth_mode,
        });
        if actual.antigravity_unified {
            value["antigravityUnified"] = json!(true);
        }
        value["revision"] = json!(revision);
        let request = json!({
            "kind": "scope", "engine": engine.as_str(), "executable": "tool", "env": map,
            "configPath": config, "platform": platform, "proofKey": "07".repeat(32),
        });
        original.compare(&format!("{label} {platform}"), &request, value);
        actual
    };
    let platforms = ["darwin", "linux", "win32"];
    let kimi = |scope: Compare, label: &str| {
        for platform in platforms {
            scope(label, Engine::Kimi, platform, &[]);
            scope(label, Engine::Kimi, platform, &[("kimi_api_key", "k"), ("KIMI_REGION", "x")]);
            scope(label, Engine::Kimi, platform, &[("KIMI_API_KEY", "k"), ("KIMI_CODE_HOME", &dir.path("other"))]);
        }
    };
    kimi(&mut scope, "empty");
    dir.write("home/.kimi-code/credentials/.DS_Store", "x");
    dir.write("home/.kimi-code/config.toml", "a = 1");
    kimi(&mut scope, "no credentials");
    dir.write("home/.kimi-code/credentials/b/token.json", "secret");
    dir.write("home/.kimi-code/credentials/a.json", "secret");
    dir.write("home/.kimi/oauth", "a file");
    dir.write("other/credentials.json", "secret");
    kimi(&mut scope, "signed in");
    symlink("a.json", dir.path("home/.kimi-code/credentials/c.json")).unwrap();
    kimi(&mut scope, "link");
    symlink("nowhere", dir.path("home/.kimi-code/credentials/d.json")).unwrap();
    kimi(&mut scope, "dangling link");

    let agy = |scope: Compare, label: &str| {
        for platform in platforms {
            scope(label, Engine::Antigravity, platform, &[]);
            scope(label, Engine::Antigravity, platform, &[("GEMINI_API_KEY", "k"), ("agy_x", "1"), ("AGY_B", "1")]);
            scope(label, Engine::Antigravity, platform, &[("GOOGLE_APPLICATION_CREDENTIALS", "/adc.json"), ("CLOUDSDK_A", "1")]);
        }
    };
    agy(&mut scope, "empty");
    dir.write("home/.gemini/oauth_creds.json", "");
    dir.write("home/.gemini/google_accounts.json", "{}");
    agy(&mut scope, "empty login");
    dir.write("home/.gemini/oauth_creds.json", "secret");
    dir.write("home/.gemini/antigravity-cli/settings.json", "{}");
    agy(&mut scope, "login");
    dir.write("home/.gemini/antigravity-cli/cache/onboarding.json", "{\"consumerOnboardingComplete\":true}");
    agy(&mut scope, "onboarded");
    dir.write("home/.gemini/antigravity-unified-session", "");
    agy(&mut scope, "unified");
    std::fs::remove_file(dir.path("home/.gemini/antigravity-unified-session")).unwrap();
    symlink("oauth_creds.json", dir.path("home/.gemini/antigravity-unified-session")).unwrap();
    agy(&mut scope, "unified link");

    // The Bot's other settings do not concern Kimi's login.
    let before = scope("settings", Engine::Kimi, "linux", &[]);
    std::fs::write(dir.path("bot/config.json"), "{\"engine\":\"kimi\",\"model\":\"two\"}").unwrap();
    assert_eq!(scope("settings", Engine::Kimi, "linux", &[]), before);
    original.finish(100);
}
