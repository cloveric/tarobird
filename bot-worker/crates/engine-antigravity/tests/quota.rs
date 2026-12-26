//! `tests/antigravity-account-quota.test.ts` and the local service part of
//! `tests/quota-deepseek-pi-antigravity.test.ts`. Reading the replies of agy
//! itself is tested in the kit.
mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::{TempDir, run, run_paused};
use tb_engine_antigravity::antigravity_account_quota::*;
use tb_engine_antigravity::antigravity_local_server::*;
use tb_engine_api::{Engine, QuotaOptions, QuotaResult};
use tb_engine_kit::account_quota::CatalogModel;
use tb_engine_kit::adapter_account_quota::{AdapterQuotaCache, AdapterQuotaScope, QuotaCacheOptions};
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::child::{ChildProcess, SpawnFn, SpawnOptions};
use tb_engine_kit::{Env, Platform};
use tb_js::json::ValueExt;
use tb_js::{AbortController, JsError, Promise, Res, Value, json, time};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// What `agy /usage` answers now.
fn usage_payload() -> Value {
    let reset = |hours: i64| time::iso(time::now_ms() + hours * 3_600_000);
    let bucket = |id: &str, window: &str, remaining: f64| json!({ "id": id, "name": "Limit Remaining", "window": window, "remaining_fraction": remaining, "reset_time": reset(if window == "5h" { 3 } else { 100 }) });
    json!({ "status": "SUCCESS", "num_turns": 0, "response": "private", "command": { "name": "usage", "data": { "groups": [
        { "name": "Gemini Models", "description": "Models within this group: Gemini 4 Neon, Gemini 3.8 Flash",
          "buckets": [bucket("gemini-weekly", "weekly", 0.628_604), bucket("gemini-5h", "5h", 0.934_497)] },
        { "name": "Claude and GPT models", "buckets": [bucket("3p-weekly", "weekly", 1.0)] },
    ] } } })
}

type Reply = Rc<dyn Fn(&FakeChild, &[String])>;

/// Starts fake programs and notes their arguments.
#[derive(Clone)]
struct Programs {
    calls: Rc<RefCell<Vec<String>>>,
    children: Rc<RefCell<Vec<FakeChild>>>,
    reply: Reply,
}

impl Programs {
    fn new(reply: impl Fn(&FakeChild, &[String]) + 'static) -> Self {
        Self { calls: Rc::default(), children: Rc::default(), reply: Rc::new(reply) }
    }
    /// The version, then one answer for everything else.
    fn answering(version: &'static str, answer: impl Fn(&[String]) -> String + 'static) -> Self {
        Self::new(move |child, args| finish(child, 0, &if args[0] == "--version" { version.to_owned() } else { answer(args) }, ""))
    }
    fn spawn(&self) -> SpawnFn {
        let programs = self.clone();
        Rc::new(move |_: &str, args: &[String], _: SpawnOptions| -> Res<ChildProcess> {
            programs.calls.borrow_mut().push(args.join(" "));
            let child = FakeChild::new(0);
            child.exit_when_killed();
            (programs.reply)(&child, args);
            let process = child.child.clone();
            programs.children.borrow_mut().push(child);
            Ok(process)
        })
    }
    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
}

fn finish(child: &FakeChild, code: i64, stdout: &str, stderr: &str) {
    drop(child.stdout().write(stdout.as_bytes().to_vec()));
    drop(child.stderr().write(stderr.as_bytes().to_vec()));
    child.exit(Some(code), None);
}

const LINUX_MARKER: &str = "home/.gemini/antigravity-cli/antigravity-oauth-token-unified-session";

struct Fixture {
    root: TempDir,
    env: Env,
    cache: Rc<AdapterQuotaCache>,
    memory: Rc<QuotaMemory>,
    generation: Rc<RefCell<String>>,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new("quota");
        root.write("home/.gemini/antigravity-cli/cache/onboarding.json", r#"{"onboardingComplete":true}"#);
        let env: Env = [("HOME", root.path("home")), ("PATH", std::env::var("PATH").unwrap_or_default())].into_iter().collect();
        Self::with(root, env, Platform::current())
    }
    fn with(root: TempDir, env: Env, platform: Platform) -> Self {
        let options = QuotaCacheOptions { platform, ..QuotaCacheOptions::default() };
        let cache = Rc::new(AdapterQuotaCache::new(Engine::Antigravity, "agy", env.clone(), options));
        Self { root, env, cache, memory: Rc::default(), generation: Rc::new(RefCell::new("process".to_owned())) }
    }
    /// Windows, with nothing but the marker of a unified sign-in.
    fn unified() -> Self {
        let root = TempDir::new("quota-unified");
        root.write(
            "home/.gemini/antigravity-cli/cache/onboarding.json",
            r#"{"onboardingComplete":false,"consumerOnboardingComplete":false,"enterpriseOnboardingComplete":false}"#,
        );
        root.write("home/.gemini/antigravity-unified-session", "");
        let env: Env = [("UserProfile", root.path("home")), ("HOME", root.text())].into_iter().collect();
        Self::with(root, env, Platform::Win32)
    }
    fn linux() -> Self {
        let root = TempDir::new("quota-linux");
        root.write(LINUX_MARKER, "");
        let env: Env = [("HOME", root.path("home")), ("PATH", root.text())].into_iter().collect();
        Self::with(root, env, Platform::Linux)
    }
    async fn passive(&self, programs: &Programs) -> QuotaResult {
        read_owned_antigravity_quota(self.input(programs, QuotaOptions { timeout_ms: Some(2_000), ..Default::default() })).await.unwrap()
    }
    fn scope(&self) -> AdapterQuotaScope {
        self.cache.capture(&self.generation.borrow())
    }
    fn input(&self, programs: &Programs, options: QuotaOptions) -> AntigravityQuotaRead {
        self.with_spawn(programs.spawn(), options)
    }
    fn with_spawn(&self, spawn: SpawnFn, options: QuotaOptions) -> AntigravityQuotaRead {
        let (cache, generation) = (self.cache.clone(), self.generation.clone());
        AntigravityQuotaRead {
            executable: "agy".to_owned(),
            cwd: self.root.text(),
            env: Rc::new(self.env.clone()),
            spawn,
            cache: self.cache.clone(),
            memory: self.memory.clone(),
            scope: self.scope(),
            options,
            capture_scope: Rc::new(move || cache.capture(&generation.borrow())),
            preferred_pids: Vec::new(),
            is_preferred_pid_live: None,
            local_probe: None,
            model_catalog: None,
            now: Rc::new(time::now_ms),
        }
    }
    async fn refresh(&self, programs: &Programs) -> QuotaResult {
        read_owned_antigravity_quota(self.input(programs, refresh())).await.unwrap()
    }
}

fn refresh() -> QuotaOptions {
    QuotaOptions { refresh: true, ..QuotaOptions::default() }
}

fn state(result: &QuotaResult) -> (&str, &str, usize) {
    let snapshot = &result.snapshot;
    (snapshot.str_prop("state").unwrap(), snapshot.str_prop("reason").unwrap_or(""), snapshot.arr_prop("pools").unwrap().len())
}

fn signed_in(account: &str) -> String {
    format!("Signed in as {account} (Google OAuth).\r\n")
}

#[test]
fn reads_the_legacy_and_the_unified_quota_of_the_cli() {
    run(async {
        for (version, args) in [("1.5.14", "-p /usage --output-format json"), ("1.5.22", "usage --json"), ("v1.5.30", "usage --json")] {
            let fixture = Fixture::new();
            let programs = Programs::answering(version, |_| usage_payload().to_string());
            let result = fixture.refresh(&programs).await;
            assert_eq!(state(&result), ("ready", "", 2));
            assert_eq!(programs.calls(), ["--version", args]);
            let again = read_owned_antigravity_quota(fixture.input(&programs, QuotaOptions::default())).await.unwrap();
            assert_eq!(state(&again), ("ready", "", 2));
            assert_eq!(programs.calls().len(), 2, "a cached reading starts nothing");
        }
        let fixture = Fixture::unified();
        let programs = Programs::answering("1.6.0\n", |args| if args[0] == "login" { signed_in("first@example.test") } else { usage_payload().to_string() });
        let result = fixture.refresh(&programs).await;
        assert_eq!(state(&result), ("ready", "", 2));
        assert!(!result.snapshot.to_string().contains("first@example.test"));
        assert_eq!(programs.calls(), ["--version", "login --status", "usage --json", "login --status"]);
    });
}

#[test]
fn revalidates_a_unified_login_before_returning_a_cached_quota() {
    run(async {
        let fixture = Fixture::unified();
        let account = Rc::new(RefCell::new("first@example.test"));
        let current = account.clone();
        let programs = Programs::answering("1.6.1\n", move |args| if args[0] == "login" { signed_in(&current.borrow()) } else { usage_payload().to_string() });
        let first = fixture.refresh(&programs).await;
        assert_eq!(state(&first).0, "ready");
        let cached = read_owned_antigravity_quota(fixture.input(&programs, QuotaOptions::default())).await.unwrap();
        assert_eq!(cached, first);
        assert_eq!(programs.calls()[4..], ["--version", "login --status"]);
        // Only the credential manager account changes. No public revision relies on the marker being rewritten.
        *account.borrow_mut() = "second@example.test";
        let changed = read_owned_antigravity_quota(fixture.input(&programs, QuotaOptions::default())).await.unwrap();
        assert_ne!(changed.revision, first.revision);
        assert_eq!(state(&changed), ("unknown", "auth_changed", 0));
        assert_eq!(programs.calls().iter().filter(|call| call.starts_with("usage")).count(), 1);
        assert_eq!(state(&fixture.refresh(&programs).await).0, "ready");
        std::fs::remove_file(fixture.root.path("home/.gemini/antigravity-unified-session")).unwrap();
        let signed_out = read_owned_antigravity_quota(fixture.input(&programs, QuotaOptions::default())).await.unwrap();
        assert_eq!(state(&signed_out), ("login_required", "login_required", 0));
    });
}

#[test]
fn linux_unified_marker_is_only_a_hint_for_the_cli() {
    run(async {
        let fixture = Fixture::linux();
        fixture.root.write("home/.gemini/antigravity-cli/cache/onboarding.json", "{malformed");
        let scope = fixture.scope();
        assert!(scope.verifiable && scope.antigravity_unified);
        let programs = Programs::answering("1.6.4", |args| if args[0] == "login" { signed_in("first@example.test") } else { usage_payload().to_string() });
        let first = fixture.refresh(&programs).await;
        assert_eq!(state(&first), ("ready", "", 2));
        assert_eq!(fixture.passive(&programs).await, first);
        assert_eq!(programs.calls(), ["--version", "login --status", "usage --json", "login --status", "--version", "login --status"]);
        fixture.root.write(LINUX_MARKER, "replacement");
        assert_eq!(state(&fixture.passive(&programs).await), ("unknown", "not_loaded", 0));
        assert_ne!(fixture.scope().revision, scope.revision);
        for (key, mode) in [("GEMINI_API_KEY", "api_key"), ("GOOGLE_APPLICATION_CREDENTIALS", "adc")] {
            let mut env = fixture.env.clone();
            env.set(key, "synthetic");
            let cache = AdapterQuotaCache::new(Engine::Antigravity, "agy", env, QuotaCacheOptions { platform: Platform::Linux, ..Default::default() });
            let scope = cache.capture("process");
            assert_eq!(scope.auth_mode, mode);
            assert!(!scope.antigravity_unified);
            assert_eq!(state(&cache.response(&scope, &refresh()).unwrap()), ("unsupported", "mode_not_supported", 0));
        }
    });
}

#[test]
fn linux_rejects_non_file_markers_and_other_platforms_ignore_the_linux_path() {
    let fixture = Fixture::linux();
    for platform in [Platform::Darwin, Platform::Win32] {
        let cache = AdapterQuotaCache::new(Engine::Antigravity, "agy", fixture.env.clone(), QuotaCacheOptions { platform, ..Default::default() });
        let scope = cache.capture("process");
        assert!(!scope.antigravity_unified);
        assert_eq!(scope.auth_mode, "unknown");
    }
    let marker = fixture.root.path(LINUX_MARKER);
    std::fs::remove_file(&marker).unwrap();
    fixture.root.write("home/.gemini/oauth_creds.json", "legacy");
    assert_eq!(fixture.scope().auth_mode, "subscription");
    std::fs::create_dir(&marker).unwrap();
    assert!(!fixture.scope().verifiable);
    #[cfg(unix)]
    {
        std::fs::remove_dir(&marker).unwrap();
        let target = fixture.root.write("other", "synthetic");
        std::os::unix::fs::symlink(&target, &marker).unwrap();
        assert!(!fixture.scope().verifiable);
        std::fs::remove_file(&marker).unwrap();
        std::fs::hard_link(&target, &marker).unwrap();
        assert!(!fixture.scope().verifiable);
    }
}

#[test]
fn passive_unified_timeout_hides_then_rechecks_the_account() {
    run_paused(async {
        for fixture in [Fixture::unified(), Fixture::linux()] {
            let login = Rc::new(Cell::new("first@example.test"));
            let current = login.clone();
            let programs = Programs::new(move |child, args| match args[0].as_str() {
                "--version" => finish(child, 0, "1.6.4", ""),
                "login" if current.get().is_empty() => {}
                "login" => finish(child, 0, &signed_in(current.get()), ""),
                "usage" => finish(child, 0, &usage_payload().to_string(), ""),
                _ => unreachable!(),
            });
            let first = fixture.refresh(&programs).await;
            assert_eq!(state(&first), ("ready", "", 2));
            for account in ["first@example.test", "second@example.test"] {
                login.set("");
                let failed = fixture.passive(&programs).await;
                assert_eq!(state(&failed), ("unavailable", "timeout", 0));
                assert!(failed.snapshot.get("observedAt").is_none() && failed.proof.is_none());
                assert_eq!(failed.revision, first.revision, "a timeout must not reset the refresh cooldown");
                login.set(account);
                let next = fixture.passive(&programs).await;
                if account == "first@example.test" {
                    assert_eq!(next, first);
                } else {
                    assert_eq!(state(&next), ("unknown", "auth_changed", 0));
                    assert_ne!(next.revision, first.revision);
                }
                assert_eq!(programs.calls().last().unwrap(), "login --status");
            }
            assert_eq!(programs.calls().iter().filter(|call| *call == "usage --json").count(), 1);
        }
    });
}

#[test]
fn passive_timeout_replies_before_cleanup_and_the_retry_waits_within_its_budget() {
    run_paused(async {
        let fixture = Fixture::unified();
        let ok = Programs::answering("1.6.4", |args| if args[0] == "login" { signed_in("first@example.test") } else { usage_payload().to_string() });
        let first = fixture.refresh(&ok).await;
        let slow = Programs::new(|child, _| {
            child.on_kill(|_| true);
            let child = child.clone();
            tb_js::spawn(async move {
                time::sleep(2_800).await;
                finish(&child, 0, "1.6.4", "");
            });
        });
        let start = tokio::time::Instant::now();
        let hidden = fixture.passive(&slow).await;
        assert_eq!(state(&hidden), ("unavailable", "timeout", 0));
        assert_eq!(hidden.revision, first.revision);
        assert!((2_000..2_050).contains(&start.elapsed().as_millis()));
        assert!(fixture.cache.begin_owned_read().is_none(), "the helper still owns the read");
        let short = fixture.input(&ok, QuotaOptions { timeout_ms: Some(100), ..Default::default() });
        assert_eq!(state(&read_owned_antigravity_quota(short).await.unwrap()), ("unavailable", "timeout", 0));
        assert_eq!(ok.calls().len(), 4);
        assert_eq!(fixture.passive(&ok).await, first);
        assert!(start.elapsed().as_millis() >= 2_800);
        assert_eq!(ok.calls()[4..], ["--version", "login --status"]);
    });
}

#[test]
fn unified_timeout_cannot_revive_an_expired_or_unconfirmed_reading() {
    run_paused(async {
        for scenario in ["ttl", "reset", "expires_before_retry", "scope", "no_proof", "refresh", "second_status", "logout"] {
            let fixture = Fixture::unified();
            let ok = Programs::answering("1.6.4", |args| if args[0] == "login" { signed_in("first@example.test") } else { usage_payload().to_string() });
            let first = fixture.refresh(&ok).await;
            assert_eq!(state(&first).0, "ready");
            let observed = time::parse(first.snapshot.str_prop("observedAt").unwrap()).unwrap();
            let generation = fixture.generation.clone();
            let statuses = Cell::new(0);
            let slow = Programs::new(move |child, args| match args[0].as_str() {
                "--version" => finish(child, 0, "1.6.4", ""),
                "login" if scenario == "scope" => {
                    *generation.borrow_mut() = "restarted".to_owned();
                    child.on_kill(|_| true);
                    let child = child.clone();
                    tb_js::spawn(async move {
                        time::sleep(120).await;
                        finish(&child, 0, "", "");
                    });
                }
                "login" if scenario == "second_status" && statuses.replace(1) == 0 => finish(child, 0, &signed_in("first@example.test"), ""),
                "login" => {}
                "usage" => finish(child, 0, &usage_payload().to_string(), ""),
                _ => unreachable!(),
            });
            let active = matches!(scenario, "refresh" | "second_status");
            let mut input = fixture.input(&slow, QuotaOptions { refresh: active, timeout_ms: Some(30), ..Default::default() });
            if scenario == "ttl" {
                input.now = Rc::new(move || observed + 60_000);
            }
            if scenario == "reset" {
                let mut snapshot = first.snapshot.clone();
                snapshot["pools"][0]["windows"][0]["resetsAt"] = time::iso(observed).into();
                fixture.cache.store(&fixture.scope(), snapshot, None, None);
            }
            if scenario == "no_proof" {
                input.memory = Rc::default();
            }
            let failed = read_owned_antigravity_quota(input).await.unwrap();
            let reason = if scenario == "scope" { "auth_changed" } else { "timeout" };
            assert_eq!((state(&failed).1, state(&failed).2), (reason, 0), "{scenario}");
            if scenario == "scope" {
                // Even a change reverted before the helper closes invalidates the old reading.
                *fixture.generation.borrow_mut() = "process".to_owned();
            }
            if scenario == "second_status" {
                assert_eq!(slow.calls(), ["--version", "login --status", "usage --json", "login --status"]);
            }
            let logout =
                Programs::new(|child, args| if args[0] == "--version" { finish(child, 0, "1.6.4", "") } else { finish(child, 1, "Not signed in.", "") });
            let mut retry = fixture.input(if scenario == "logout" { &logout } else { &ok }, QuotaOptions::default());
            if scenario == "expires_before_retry" {
                retry.now = Rc::new(move || observed + 60_000);
            }
            let result = read_owned_antigravity_quota(retry).await.unwrap();
            assert_eq!(state(&result).2, 0, "{scenario}");
            if scenario == "logout" {
                assert_eq!(state(&result).1, "login_required");
                assert_eq!(state(&fixture.refresh(&ok).await).1, "login_required");
            }
        }
    });
}

#[cfg(unix)]
#[test]
fn unified_revalidation_with_a_real_cli_process() {
    use std::os::unix::fs::PermissionsExt;
    use tb_engine_kit::engine_process::spawn_engine_fn;
    run(async {
        let fixture = Fixture::linux();
        let program = fixture.root.write(
            "agy",
            r#"#!/bin/sh
echo "$*" >> calls
case "$*" in
  --version) echo 1.6.4 ;;
  "login --status")
    if [ -f slow ]; then exec /bin/sleep 10; fi
    echo 'Signed in as first@example.test (Google OAuth).' ;;
  "usage --json") /bin/cat usage ;;
  *) exit 2 ;;
esac
"#,
        );
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        fixture.root.write("usage", usage_payload().to_string());
        let read = |options| {
            let mut input = fixture.with_spawn(spawn_engine_fn(), options);
            input.executable = program.clone();
            read_owned_antigravity_quota(input)
        };
        let first = read(refresh()).await.unwrap();
        assert_eq!(state(&first), ("ready", "", 2));
        let slow = fixture.root.write("slow", "");
        let hidden = read(QuotaOptions { timeout_ms: Some(2_000), ..Default::default() }).await.unwrap();
        assert_eq!(state(&hidden), ("unavailable", "timeout", 0));
        std::fs::remove_file(slow).unwrap();
        assert_eq!(read(QuotaOptions::default()).await.unwrap(), first);
        let calls = std::fs::read_to_string(fixture.root.path("calls")).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            ["--version", "login --status", "usage --json", "login --status", "--version", "login --status", "--version", "login --status"]
        );
    });
}

#[test]
fn refuses_a_unified_quota_that_cannot_be_verified() {
    run(async {
        for (version, code, text, reason, calls) in [
            ("1.5.14", 0, "", "native_unverified", 1),
            ("1.5.30-rc.1", 0, "", "native_unverified", 1),
            ("unknown agy (launcher 1.6.1)", 0, "", "native_unverified", 1),
            ("1.6.0", 1, "Not signed in.", "login_required", 2),
            ("1.6.1", 0, "Signed in as [hidden] (Google OAuth).", "scope_unverifiable", 2),
        ] {
            let fixture = Fixture::unified();
            // A legacy hint left by the previous install must not reactivate the print fallback.
            fixture.root.write("home/.gemini/oauth_creds.json", "synthetic legacy marker");
            let programs = Programs::new(move |child, args| if args[0] == "--version" { finish(child, 0, version, "") } else { finish(child, code, text, "") });
            let result = fixture.refresh(&programs).await;
            assert_eq!((state(&result).1, state(&result).2), (reason, 0), "{version}");
            assert_eq!(programs.calls(), ["--version", "login --status"][..calls]);
        }
    });
}

#[test]
fn drops_a_unified_quota_when_the_account_or_the_marker_changes_meanwhile() {
    run(async {
        for replace_marker in [false, true] {
            let fixture = Fixture::unified();
            let account = Rc::new(Cell::new("first@example.test"));
            let marker = fixture.root.path("home/.gemini/antigravity-unified-session");
            let programs = Programs::answering("1.6.1", move |args| {
                if args[0] == "login" {
                    return signed_in(account.get());
                }
                account.set("second@example.test");
                if replace_marker {
                    std::fs::write(&marker, "new marker").unwrap();
                }
                usage_payload().to_string()
            });
            let result = fixture.refresh(&programs).await;
            assert_eq!((state(&result).1, state(&result).2), ("auth_changed", 0));
            assert_eq!(programs.calls().len(), if replace_marker { 3 } else { 4 });
        }
    });
}

#[test]
fn keeps_a_valid_quota_with_a_slow_model_catalog() {
    for (timeout_ms, usage_ms, reads, mapped) in [(15_000, 5_000, 1, true), (6_000, 5_000, 1, false), (6_000, 5_900, 0, false)] {
        run_paused(async {
            let fixture = Fixture::new();
            let programs = Programs::new(move |child, args| {
                if args[0] == "--version" {
                    return finish(child, 0, "1.5.30", "");
                }
                let mut payload = usage_payload();
                payload["command"]["data"]["groups"][0]["description"] = "Models within this group: Orchestrator (Neon)".into();
                let child = child.clone();
                tb_js::spawn(async move {
                    time::sleep(usage_ms).await;
                    finish(&child, 0, &payload.to_string(), "");
                });
            });
            let asked = Rc::new(Cell::new(0));
            let count = asked.clone();
            let mut input = fixture.input(&programs, QuotaOptions { timeout_ms: Some(timeout_ms), ..refresh() });
            input.model_catalog = Some(Rc::new(move || {
                count.set(count.get() + 1);
                Promise::start(async {
                    time::sleep(4_700).await;
                    Ok(vec![CatalogModel { id: "gemini-pro-orchestrator-neon".to_owned(), label: Some("Orchestrator (Neon)".to_owned()) }])
                })
            }));
            let result = read_owned_antigravity_quota(input).await.unwrap();
            assert_eq!(state(&result), ("ready", "", 2));
            assert_eq!(asked.get(), reads);
            let expected: &[&str] = if mapped { &["Orchestrator (Neon)", "gemini-pro-orchestrator-neon"] } else { &["Orchestrator (Neon)"] };
            assert_eq!(result.snapshot["pools"][0]["models"], json!(expected));
        });
    }
}

#[test]
fn keeps_the_model_ids_of_the_last_list_while_a_new_one_is_slow_or_fails() {
    run_paused(async {
        let fixture = Fixture::new();
        let mut payload = usage_payload();
        payload["command"]["data"]["groups"][0]["description"] = "Models within this group: Orchestrator (Neon)".into();
        let programs = Programs::answering("1.5.30", move |_| payload.to_string());
        let model = CatalogModel { id: "gemini-pro-orchestrator-neon".to_owned(), label: Some("Orchestrator (Neon)".to_owned()) };
        // The first list comes after the limit of 7 s; the next reading has it.
        for (wait_ms, list, mapped) in [(8_000, Ok(vec![model]), false), (8_000, Ok(vec![]), true), (0, Err("offline"), true), (0, Ok(vec![]), true)] {
            let mut input = fixture.input(&programs, refresh());
            input.model_catalog = Some(Rc::new(move || {
                let list = list.clone().map_err(JsError::new);
                Promise::start(async move {
                    time::sleep(wait_ms).await;
                    list
                })
            }));
            let result = read_owned_antigravity_quota(input).await.unwrap();
            let expected: &[&str] = if mapped { &["Orchestrator (Neon)", "gemini-pro-orchestrator-neon"] } else { &["Orchestrator (Neon)"] };
            assert_eq!(result.snapshot["pools"][0]["models"], json!(expected));
            time::sleep(2_000).await;
        }
    });
}

#[test]
fn discards_a_quota_when_the_scope_changes_during_model_discovery() {
    run(async {
        let fixture = Fixture::new();
        let programs = Programs::answering("1.2.0", |_| usage_payload().to_string());
        let mut input = fixture.input(&programs, refresh());
        let generation = fixture.generation.clone();
        input.model_catalog = Some(Rc::new(move || {
            *generation.borrow_mut() = "after".to_owned();
            Promise::resolved(Vec::new())
        }));
        let result = read_owned_antigravity_quota(input).await.unwrap();
        assert_eq!(result.revision, fixture.scope().revision);
        assert_eq!((state(&result).1, state(&result).2), ("auth_changed", 0));
    });
}

#[test]
fn names_why_a_reading_failed() {
    run(async {
        let cases: [(&str, i64, String, &str, &str); 6] = [
            ("1.5.30", 1, String::new(), "429 Too Many Requests", "rate_limited"),
            ("1.5.30", 1, String::new(), "Authentication required", "login_required"),
            ("1.5.30", 1, String::new(), "boom", "native_error"),
            ("1.5.30", 0, "not JSON".to_owned(), "", "invalid_response"),
            ("1.5.30", 0, usage_payload().to_string().replace(r#""num_turns":0"#, r#""num_turns":1"#), "", "invalid_response"),
            ("1.1.10\n", 0, String::new(), "", "native_unverified"),
        ];
        for (version, code, stdout, stderr, reason) in cases {
            let fixture = Fixture::new();
            let programs =
                Programs::new(move |child, args| if args[0] == "--version" { finish(child, 0, version, "") } else { finish(child, code, &stdout, stderr) });
            let result = fixture.refresh(&programs).await;
            assert_eq!((state(&result).1, state(&result).2), (reason, 0));
            assert_eq!(result.snapshot.str_prop("help"), Some("antigravity_usage"));
        }
        let fixture = Fixture::new();
        let programs = Programs::new(|child, _| {
            let child = child.clone();
            tb_js::spawn(async move {
                tokio::task::yield_now().await;
                child.fail(JsError::new("spawn agy ENOENT").with_code("ENOENT"));
            });
        });
        assert_eq!(state(&fixture.refresh(&programs).await), ("unavailable", "cli_unavailable", 0));
        let fixture = Fixture::new();
        let programs = Programs::answering("1.5.30", |_| "x".repeat(257 * 1024));
        assert_eq!(state(&fixture.refresh(&programs).await).1, "invalid_response");
    });
}

#[test]
fn stops_an_interactive_login_at_once_and_never_shows_its_address() {
    run(async {
        let fixture = Fixture::new();
        let programs = Programs::new(|child, args| {
            if args[0] == "--version" {
                return finish(child, 0, "1.5.14\n", "");
            }
            let prompt = "Authentication required. Please visit the URL to log in:\n  https://accounts.google.com/o/oauth2/auth?client_id=secret\n";
            drop(child.stderr().write(prompt.as_bytes().to_vec()));
            let stderr = child.stderr().clone();
            tb_js::spawn(async move {
                // The rest of the prompt arrives after the stop.
                time::sleep(1).await;
                drop(stderr.write(b"Waiting for authentication\n".to_vec()));
            });
        });
        let result = fixture.refresh(&programs).await;
        assert_eq!(state(&result), ("login_required", "login_required", 0));
        assert_eq!(programs.children.borrow()[1].signals().len(), 1);
        let shown = result.snapshot.to_string();
        assert!(!shown.contains("accounts.google.com") && !shown.contains("secret"));
        // Asking again can open the browser sign-in again: agy is left alone for half an hour.
        assert_eq!(state(&fixture.refresh(&programs).await).0, "login_required");
        assert_eq!(programs.calls().len(), 2);
    });
}

#[test]
fn waits_nine_seconds_for_an_answer_and_ends_one_that_never_comes() {
    run_paused(async {
        let fixture = Fixture::new();
        let answer_after = Rc::new(Cell::new(Some(9_000)));
        let after = answer_after.clone();
        let programs = Programs::new(move |child, args| {
            if args[0] == "--version" {
                return finish(child, 0, "1.5.14\n", "");
            }
            let Some(ms) = after.get() else {
                // It neither answers nor closes when it is told to stop.
                child.on_kill(|_| true);
                return;
            };
            let child = child.clone();
            tb_js::spawn(async move {
                time::sleep(ms).await;
                finish(&child, 0, &usage_payload().to_string(), "");
            });
        });
        assert_eq!(state(&fixture.refresh(&programs).await).0, "ready");
        answer_after.set(None);
        let began = tokio::time::Instant::now();
        // The earlier reading stays, marked as old, with the reason of the failed attempt.
        let silent = fixture.refresh(&programs).await;
        assert_eq!((state(&silent).0, state(&silent).1), ("stale", "timeout"));
        let took = began.elapsed().as_millis();
        assert!((17_000..17_100).contains(&took), "one allowance of two seconds, but {took} ms");
    });
}

#[test]
fn a_cancelled_reading_ends_with_its_process() {
    run(async {
        let fixture = Fixture::new();
        let programs = Programs::new(|_, _| {});
        let reading = Promise::start(read_owned_antigravity_quota(fixture.input(&programs, refresh())));
        time::sleep(5).await;
        fixture.cache.cancel_owned_reads().await.unwrap();
        assert!(programs.children.borrow()[0].child.has_exited());
        assert_eq!(state(&reading.await.unwrap()).1, "cancelled");
        // A signal of the caller does the same.
        let abort = AbortController::new();
        let options = QuotaOptions { signal: Some(abort.signal()), ..refresh() };
        let reading = Promise::start(read_owned_antigravity_quota(fixture.input(&programs, options)));
        time::sleep(5).await;
        abort.abort();
        assert_eq!(state(&reading.await.unwrap()).1, "cancelled");
    });
}

// The local service of a running agy.

fn summary(remaining: f64) -> String {
    json!({ "response": { "groups": [{ "displayName": "Gemini Models", "buckets": [
        { "bucketId": "weekly", "displayName": "Weekly Limit Remaining", "remainingFraction": remaining },
    ] }] } })
    .to_string()
}

fn windows_report(owners: Value, current: Value, listeners: Value) -> String {
    json!({ "owners": owners, "current": current, "listeners": listeners }).to_string()
}

async fn probe(platform: Platform, report: String, asked: &Rc<RefCell<Vec<String>>>) -> Option<Value> {
    let requests = asked.clone();
    probe_antigravity_local_server_quota(LocalQuotaProbe {
        preferred_pids: &[6441],
        is_preferred_pid_live: None,
        signal: None,
        now: Rc::new(time::now_ms),
        deps: AntigravityLocalProbeDeps {
            platform: Some(platform),
            exec_file: Some(Rc::new(move |_, _, _| Promise::resolved(report.clone()))),
            request: Some(Rc::new(move |request| {
                requests.borrow_mut().push(format!("{}:{} {} {}", request.endpoint.host.as_str(), request.endpoint.port, request.tls, request.path));
                Promise::resolved(Some(LocalConnectReply { status: 200, text: summary(0.75) }))
            })),
        },
    })
    .await
}

#[test]
fn finds_only_verified_windows_listeners() {
    run(async {
        let worker = std::process::id();
        let wrapper = json!({ "pid": 6441, "parentPid": worker, "name": "cmd.exe", "started": "1000" });
        let agy = json!({ "pid": 6442, "parentPid": 6441, "name": "agy.exe", "started": "2000" });
        let other = json!({ "pid": 6443, "parentPid": 6441, "name": "node.exe", "started": "2000" });
        let changed = |row: &Value, started: &str| {
            let mut row = row.clone();
            row["started"] = started.into();
            row
        };
        let owners = json!([{ "lineage": [wrapper, agy] }]);
        let listener = json!([{ "pid": 6442, "address": "127.0.0.1", "port": 63_643 }]);
        let asked = Rc::default();
        let found = probe(Platform::Win32, windows_report(owners.clone(), json!([wrapper, agy]), listener.clone()), &asked).await.unwrap();
        assert_eq!(found["pools"][0]["windows"][0]["usedPercent"], json!(25.0));
        assert_eq!(asked.borrow().len(), 1);
        assert!(asked.borrow()[0].starts_with("127.0.0.1:63643 false") && asked.borrow()[0].ends_with("RetrieveUserQuotaSummary"));
        asked.borrow_mut().clear();
        for (name, report) in [
            ("exited child", windows_report(owners.clone(), json!([wrapper]), listener.clone())),
            ("recycled child", windows_report(owners.clone(), json!([wrapper, changed(&agy, "3000")]), listener.clone())),
            ("recycled wrapper", windows_report(owners.clone(), json!([changed(&wrapper, "3000"), agy]), listener.clone())),
            (
                "unrelated engine",
                windows_report(json!([{ "lineage": [wrapper, other] }]), json!([wrapper, other]), json!([{ "pid": 6443, "address": "::1", "port": 5 }])),
            ),
            ("other address", windows_report(owners.clone(), json!([wrapper, agy]), json!([{ "pid": 6442, "address": "192.0.2.1", "port": 5 }]))),
            ("no listener", windows_report(owners.clone(), json!([wrapper, agy]), json!([]))),
            ("nothing", String::new()),
        ] {
            assert!(probe(Platform::Win32, report, &asked).await.is_none(), "{name}");
        }
        assert!(asked.borrow().is_empty());
    });
}

#[test]
fn reads_the_listeners_of_lsof() {
    let text = "agy 6441 user 12u IPv4 0x1 0t0 TCP 127.0.0.1:63643 (LISTEN)\nagy 6441 user 13u IPv4 0x2 0t0 TCP [::1]:63645 (LISTEN)\n\
                agy 6441 user 14u IPv4 0x3 0t0 TCP 198.51.100.5:51111->203.0.113.10:443 (ESTABLISHED)\nagy 6441 user 15u IPv4 0x4 0t0 TCP 198.51.100.5:63646 (LISTEN)";
    assert_eq!(parse_lsof_listening_ports(text), [63643, 63645]);
}

#[test]
fn stops_between_two_requests_when_aborted() {
    run(async {
        let abort = AbortController::new();
        let (signal, asked) = (abort.signal(), Rc::new(Cell::new(0)));
        let count = asked.clone();
        let result = probe_antigravity_local_server_quota(LocalQuotaProbe {
            preferred_pids: &[6441],
            is_preferred_pid_live: None,
            signal: Some(signal),
            now: Rc::new(time::now_ms),
            deps: AntigravityLocalProbeDeps {
                platform: Some(Platform::Darwin),
                exec_file: Some(Rc::new(|_, _, _| Promise::resolved("agy 1 u 1 IPv4 0 0 TCP 127.0.0.1:5 (LISTEN)\n".to_owned()))),
                request: Some(Rc::new(move |_| {
                    count.set(count.get() + 1);
                    abort.abort();
                    Promise::resolved(None)
                })),
            },
        });
        assert!(result.await.is_none());
        assert_eq!(asked.get(), 1);
    });
}

/// Answers every connection with these bytes and closes it.
async fn server(address: &str, reply: Vec<u8>) -> u16 {
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::task::spawn_local(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = vec![0; 4096];
            let _ = socket.read(&mut request).await;
            let _ = socket.write_all(&reply).await;
        }
    });
    port
}

fn request(host: LoopbackHost, port: u16, tls: bool) -> LocalConnectRequest {
    LocalConnectRequest { endpoint: ListeningEndpoint { host, port }, tls, path: "/test", body: "{}", signal: None }
}

#[test]
fn asks_the_loopback_service_and_survives_broken_answers() {
    run(async {
        let body = summary(0.75);
        let good = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        let port = server("[::1]:0", good.into_bytes()).await;
        let reply = post_loopback_connect(request(LoopbackHost::V6, port, false)).await.unwrap();
        assert_eq!(reply, LocalConnectReply { status: 200, text: body });
        let cut = server("127.0.0.1:0", b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\npartial".to_vec()).await;
        assert!(post_loopback_connect(request(LoopbackHost::V4, cut, false)).await.is_none());
        let huge = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}", 300 * 1024, "x".repeat(300 * 1024));
        let huge = server("127.0.0.1:0", huge.into_bytes()).await;
        assert!(post_loopback_connect(request(LoopbackHost::V4, huge, false)).await.is_none());
        // Not a TLS service.
        assert!(post_loopback_connect(request(LoopbackHost::V4, huge, true)).await.is_none());
    });
}

#[test]
fn a_retry_can_be_cancelled_while_the_old_helper_is_closing() {
    run_paused(async {
        let fixture = Fixture::unified();
        let ok = Programs::answering("1.6.4", |args| if args[0] == "login" { signed_in("first@example.test") } else { usage_payload().to_string() });
        assert_eq!(state(&fixture.refresh(&ok).await).0, "ready");
        let slow = Programs::new(|child, _| child.on_kill(|_| true));
        assert_eq!(state(&fixture.passive(&slow).await).1, "timeout");
        for switched in [false, true] {
            if switched {
                *fixture.generation.borrow_mut() = "another".into();
            }
            let abort = AbortController::new();
            let options = QuotaOptions { signal: Some(abort.signal()), timeout_ms: Some(500), ..Default::default() };
            let retry = Promise::start(read_owned_antigravity_quota(fixture.input(&ok, options)));
            time::sleep(5).await;
            abort.abort();
            let answer = tokio::time::timeout(std::time::Duration::from_millis(20), retry).await.expect("cancel promptly").unwrap();
            assert_eq!(state(&answer), ("unavailable", "cancelled", 0));
            assert!(fixture.cache.begin_owned_read().is_none());
            assert_eq!(ok.calls().len(), 4);
        }
        *fixture.generation.borrow_mut() = "process".into();
        finish(&slow.children.borrow()[0], 0, "", "");
        assert_eq!(state(&fixture.passive(&ok).await).2, 0, "a restored scope cannot revive the old pools");
    });
}
