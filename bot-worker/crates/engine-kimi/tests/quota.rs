//! From `tests/kimi-account-quota.test.ts` and the adapter's part of
//! `tests/kimi-quota-persistence.test.ts`; the parser cases are recorded
//! results in `helpers.rs`.
mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use common::{TempDir, pass, run};
use tb_engine_api::{Engine, EngineAdapter, QuotaOptions, QuotaResult};
use tb_engine_kimi::kimi_acp_adapter::{KimiAcpAdapter, KimiAcpAdapterOptions};
use tb_engine_kit::adapter_account_quota::{AdapterQuotaCache, QuotaCacheOptions};
use tb_engine_kit::child::{ChildProcess, SpawnFn};
use tb_engine_kit::engine_process::spawn_engine;
use tb_engine_kit::env::{Env, Platform};
use tb_js::json::{ValueExt, stringify};
use tb_js::{Promise, Value, json, spawn, time};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Fixture {
    root: TempDir,
    env: Env,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new();
        root.write("home/.kimi-code/config.toml", "default_model = \"kimi-for-coding\"\n");
        let mut env = Env::new();
        env.set("HOME", root.path("home"));
        env.set("KIMI_CODE_HOME", root.path("home/.kimi-code"));
        Self { root, env }
    }

    fn credential(&self, text: &str) -> String {
        self.root.write("home/.kimi-code/credentials/kimi-code.json", text)
    }

    fn adapter(&self, web: &Web, config_path: Option<String>) -> KimiAcpAdapter {
        KimiAcpAdapter::new(
            "kimi",
            KimiAcpAdapterOptions {
                child_env: Some(self.env.clone()),
                spawn: Some(web.spawn()),
                workspace_path: Some(self.root.text()),
                idle_sweep_interval_ms: Some(0),
                config_path,
                ..KimiAcpAdapterOptions::default()
            },
        )
    }

    fn cache(&self, env: &Env, platform: Platform) -> AdapterQuotaCache {
        let options = QuotaCacheOptions { config_path: Some(self.root.path("config.json")), platform, ..QuotaCacheOptions::default() };
        AdapterQuotaCache::new(Engine::Kimi, "kimi", env.clone(), options)
    }
}

/// How the stand-in for `kimi web` ends when it is stopped.
#[derive(Clone, Copy)]
enum End {
    AtOnce,
    /// Cleans up for a moment first.
    Slowly,
    /// Something it started keeps its output open: not known to be closed.
    Never,
}

/// `kimi web --port 0 --json`, played by a shell that prints `ready` after
/// plenty of errors, which have to be drained.
struct Web {
    ready: Option<Value>,
    end: End,
    children: Rc<RefCell<Vec<ChildProcess>>>,
}

impl Web {
    fn at(origin: &str, token: &str) -> Self {
        let ready = json!({ "origin": origin, "ws_url": format!("{}/ws", origin.replace("http", "ws")), "token": token });
        Self { ready: Some(ready), end: End::AtOnce, children: Rc::default() }
    }

    fn silent(end: End) -> Self {
        Self { ready: None, end, children: Rc::default() }
    }

    fn started(&self) -> usize {
        self.children.borrow().len()
    }

    fn closed(&self) -> bool {
        self.children.borrow().iter().all(ChildProcess::has_exited)
    }

    fn spawn(&self) -> SpawnFn {
        let (children, ready) = (self.children.clone(), self.ready.as_ref().map(stringify).unwrap_or_default());
        let end = match self.end {
            End::AtOnce => "exec sleep 20",
            End::Slowly => "trap 'sleep 0.05; exit' TERM; sleep 20 & wait",
            End::Never => "(sleep 4 2>/dev/null &); exec sleep 20",
        };
        let script = format!("PATH=/usr/bin:/bin; head -c 131072 /dev/zero >&2; [ -z \"$1\" ] || printf '%s\\n' \"$1\"; {end}");
        Rc::new(move |command, args, options| {
            assert_eq!((command, args.join(" ").as_str()), ("kimi", "web --port 0 --json"));
            let web = spawn_engine("/bin/sh", &["-c", &script, "kimi", &ready].map(str::to_owned), options)?;
            children.borrow_mut().push(web.clone());
            Ok(web)
        })
    }
}

/// The path and the `authorization` of every request.
type Calls = Rc<RefCell<Vec<(String, String)>>>;

/// The HTTP side of `kimi web`: answers every request with what `reply` says
/// at that time. Returns its origin.
async fn server(address: &str, reply: impl Fn() -> (u16, String) + 'static) -> (String, Calls) {
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let calls = Calls::default();
    let seen = calls.clone();
    spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let head = request_head(&mut socket).await;
            let token = head.lines().find_map(|line| line.to_lowercase().starts_with("authorization: ").then(|| line[15..].to_owned()));
            seen.borrow_mut().push((head.split(' ').nth(1).unwrap().to_owned(), token.unwrap_or_default()));
            let (status, body) = reply();
            let answer = format!("HTTP/1.1 {status} Any\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            // The reader hangs up on an answer that is too long.
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    (origin, calls)
}

async fn request_head(socket: &mut tokio::net::TcpStream) -> String {
    let mut text = Vec::new();
    while !text.ends_with(b"\r\n\r\n") {
        text.push(socket.read_u8().await.unwrap());
    }
    String::from_utf8(text).unwrap()
}

fn usage(quota: &Value) -> (u16, String) {
    (200, stringify(&json!({ "code": 0, "msg": "success", "data": { "kind": "ok", "quota": quota } })))
}

fn failed(message: &str, status: Option<i64>) -> (u16, String) {
    (200, stringify(&json!({ "code": 0, "msg": "success", "data": { "kind": "error", "status": status, "message": message } })))
}

fn in_an_hour() -> String {
    time::iso(time::now_ms() + 3_600_000)
}

fn refresh() -> QuotaOptions {
    QuotaOptions { refresh: true, ..QuotaOptions::default() }
}

async fn read(adapter: &KimiAcpAdapter, refresh: bool) -> QuotaResult {
    adapter.get_account_quota(QuotaOptions { refresh, ..QuotaOptions::default() }).await.unwrap()
}

#[track_caller]
fn has(result: &QuotaResult, expected: Value) {
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(result.snapshot.get(key), Some(value), "{key} of {}", stringify(&result.snapshot));
    }
}

/// The file gets another time even when the clock is coarse.
fn touch(file: &str) {
    std::fs::File::options().write(true).open(file).unwrap().set_modified(SystemTime::now() + Duration::from_secs(5)).unwrap();
}

#[test]
#[cfg_attr(windows, ignore = "`kimi web` is played by a shell")]
fn reads_the_plan_once_stops_the_process_and_forgets_it_on_an_account_switch() {
    run(async {
        let fixture = Fixture::new();
        let quota = json!({
            "usages": { "limit5h": { "usedRatio": 0.1, "resetAt": in_an_hour() }, "limit7d": { "usedRatio": 0.25, "resetAt": in_an_hour() } },
            "extraUsage": { "balanceCents": 1250, "totalCents": 2000, "monthlyChargeLimitEnabled": false, "currency": "CNY" }
        });
        let (origin, calls) = server("127.0.0.1:0", move || usage(&quota)).await;
        let web = Web::at(&origin, "ephemeral-secret");
        let adapter = fixture.adapter(&web, None);
        let initial = read(&adapter, false).await;
        has(&initial, json!({ "state": "unknown", "reason": "not_loaded", "capability": { "mode": "active", "reason": "not_loaded" } }));
        assert_eq!(web.started(), 0);

        let options = QuotaOptions { expected_revision: Some(initial.revision.clone()), ..refresh() };
        let refreshed = adapter.get_account_quota(options).await.unwrap();
        has(&refreshed, json!({ "state": "ready" }));
        let pool = &refreshed.snapshot["pools"][0];
        assert_eq!(pool["windows"].as_array().unwrap().len(), 2);
        assert_eq!((pool["balances"][0].str_prop("amount"), pool["balances"][0].str_prop("unit")), (Some("12.50"), Some("CNY")));
        assert_eq!(*calls.borrow(), [("/api/v1/oauth/usage".to_owned(), "Bearer ephemeral-secret".to_owned())]);
        assert!(web.closed());
        assert!(!stringify(&refreshed.snapshot).contains("ephemeral-secret"));
        has(&read(&adapter, false).await, json!({ "state": "ready" }));

        // Switching Kimi account (metadata change on credentials file) invalidates the old reading immediately.
        fixture.root.write("home/.kimi-code/credentials.json", "account-b");
        let switched = read(&adapter, false).await;
        assert_ne!(switched.revision, initial.revision);
        has(&switched, json!({ "pools": [] }));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn an_api_key_alone_is_unsupported_and_starts_nothing() {
    run(async {
        let (mut fixture, web) = (Fixture::new(), Web::silent(End::AtOnce));
        fixture.env.set("KIMI_API_KEY", "sk-synthetic-only");
        // Real `kimi logout` unlinks the token file while leaving the empty `credentials/` directory behind.
        std::fs::create_dir(fixture.root.path("home/.kimi-code/credentials")).unwrap();
        let adapter = fixture.adapter(&web, None);
        let result = read(&adapter, true).await;
        has(
            &result,
            json!({ "state": "unsupported", "reason": "mode_not_supported", "authMode": "api_key", "capability": { "mode": "unsupported", "reason": "mode_not_supported" }, "pools": [] }),
        );
        assert_eq!(web.started(), 0);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn every_change_of_the_login_changes_the_revision() {
    let fixture = Fixture::new();
    let token = fixture.credential(r#"{"access_token":"acct-a"}"#);
    let cache = fixture.cache(&fixture.env, Platform::Linux);
    let first = cache.capture("process");
    assert_eq!((first.verifiable, first.auth_mode), (true, "subscription"));
    assert_eq!(cache.capture("process"), first);
    // In-place overwrite of the same filename inside `credentials/` with identical byte length.
    std::fs::write(&token, r#"{"access_token":"acct-b"}"#).unwrap();
    touch(&token);
    let mut revisions = vec![first.revision, cache.capture("process").revision];
    for region in ["cn\n", "global\n"] {
        fixture.root.write("home/.kimi-code/region", region);
        revisions.push(cache.capture("process").revision);
    }
    for (name, value) in [
        ("KIMI_CODE_BASE_URL", "https://a.example"),
        ("KIMI_CODE_BASE_URL", "https://b.example"),
        ("KIMI_CODE_OAUTH_HOST", "https://a.example"),
        ("KIMI_OAUTH_HOST", "https://a.example"),
    ] {
        let mut env = fixture.env.clone();
        env.set(name, value);
        revisions.push(fixture.cache(&env, Platform::Linux).capture("process").revision);
    }
    let count = revisions.len();
    revisions.sort();
    revisions.dedup();
    assert_eq!(revisions.len(), count);
}

#[cfg(unix)]
#[test]
fn an_unreadable_credential_directory_is_never_an_empty_one() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: only reads the user number.
    if unsafe { libc::getuid() } == 0 {
        return;
    }
    let fixture = Fixture::new();
    fixture.credential("{}");
    let cache = fixture.cache(&fixture.env, Platform::Linux);
    let directory = fixture.root.path("home/.kimi-code/credentials");
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o000)).unwrap();
    let scope = cache.capture("process");
    let answer = cache.response(&scope, &refresh());
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!scope.verifiable);
    has(&answer.unwrap(), json!({ "reason": "scope_unverifiable", "pools": [] }));
}

#[test]
fn the_kimi_home_and_variables_are_found_the_windows_way_on_windows() {
    let fixture = Fixture::new();
    let (profile, empty) = (fixture.root.path("win-profile"), fixture.root.path("empty-profile"));
    let token = fixture.root.write("win-profile/.kimi-code/credentials/kimi-code.json", r#"{"access_token":"acct-a"}"#);
    std::fs::create_dir(&empty).unwrap();
    let env = |pairs: &[(&str, &str)]| {
        let mut env = Env::new();
        pairs.iter().for_each(|(name, value)| env.set(*name, *value));
        env
    };
    let mode = |pairs: &[(&str, &str)], platform| fixture.cache(&env(pairs), platform).capture("process").auth_mode;
    let key = "sk-synthetic-only";

    // Git for Windows / MSYS may set HOME elsewhere; the login under USERPROFILE is the one Kimi uses.
    let cache = fixture.cache(&env(&[("HOME", &empty), ("UserProfile", &profile), ("KIMI_API_KEY", key)]), Platform::Win32);
    let first = cache.capture("process");
    assert_eq!((first.verifiable, first.auth_mode), (true, "subscription"));
    std::fs::write(&token, r#"{"access_token":"acct-b"}"#).unwrap();
    touch(&token);
    assert_ne!(cache.capture("process").revision, first.revision);
    // The same environment read the POSIX way finds no login under HOME: an API key alone.
    assert_eq!(mode(&[("HOME", &empty), ("USERPROFILE", &profile), ("KIMI_API_KEY", key)], Platform::Linux), "api_key");

    // Windows environment names are case-insensitive.
    assert_eq!(mode(&[("USERPROFILE", &empty), ("Kimi_Api_Key", key)], Platform::Win32), "api_key");
    assert_eq!(mode(&[("HOME", &empty), ("Kimi_Api_Key", key)], Platform::Linux), "subscription");
    let kimi_home = tb_js::path::join(&[&profile, ".kimi-code"]);
    assert_eq!(mode(&[("USERPROFILE", &empty), ("Kimi_Code_Home", &kimi_home), ("KIMI_API_KEY", key)], Platform::Win32), "subscription");
    // The caches share the key file, so their revisions compare.
    let revision = |platform, home: &str, url: &str| fixture.cache(&env(&[(home, &empty), ("Kimi_Code_Base_Url", url)]), platform).capture("process").revision;
    let (a, b) = ("https://a.example", "https://b.example");
    assert_eq!(revision(Platform::Win32, "USERPROFILE", a), revision(Platform::Win32, "USERPROFILE", a));
    assert_ne!(revision(Platform::Win32, "USERPROFILE", a), revision(Platform::Win32, "USERPROFILE", b));
    assert_eq!(revision(Platform::Linux, "HOME", a), revision(Platform::Linux, "HOME", b));
}

#[test]
#[cfg_attr(windows, ignore = "`kimi web` is played by a shell")]
fn a_revoked_token_clears_the_cached_pools() {
    run(async {
        let fixture = Fixture::new();
        let revoked = Rc::new(Cell::new(false));
        let (origin, _) = server("127.0.0.1:0", {
            let revoked = revoked.clone();
            move || match revoked.get() {
                false => usage(&json!({ "usages": { "limit5h": { "usedRatio": 0.2, "resetAt": in_an_hour() } }, "extraUsage": null })),
                true => failed("Stored token for \"kimi-code\" was rejected; re-login required.", None),
            }
        })
        .await;
        let web = Web::at(&origin, "tok");
        let adapter = fixture.adapter(&web, None);
        let first = read(&adapter, true).await;
        has(&first, json!({ "state": "ready" }));
        assert_eq!(first.snapshot["pools"].as_array().unwrap().len(), 1);
        revoked.set(true);
        let signed_out = json!({ "state": "login_required", "reason": "login_required", "pools": [] });
        has(&read(&adapter, true).await, signed_out.clone());
        // Cached read must also have cleared the revoked account's prior pools.
        has(&read(&adapter, false).await, signed_out);
        adapter.destroy().await.unwrap();
    });
}

/// A server for one request; answers the request text through the promise.
async fn serve(answer: impl AsyncFnOnce(&mut tokio::net::TcpStream) + 'static) -> (String, Promise<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let request = Promise::start(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let head = request_head(&mut socket).await;
        answer(&mut socket).await;
        Ok(head)
    });
    (origin, request)
}

#[test]
#[cfg_attr(windows, ignore = "`kimi web` is played by a shell")]
fn drains_a_real_chunked_response_before_the_process_is_stopped() {
    run(async {
        let fixture = Fixture::new();
        let body = usage(&json!({
            "usages": { "limit5h": { "usedRatio": 0.15, "resetAt": in_an_hour() } },
            "extraUsage": { "balanceCents": 300, "currency": "CNY" }
        }))
        .1;
        let (origin, request) = serve(async move |socket| {
            let chunk = |text: &str| format!("{:x}\r\n{text}\r\n", text.len());
            socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n").await.unwrap();
            // Stream body after headers to catch any terminate-before-body-read race.
            pass(40).await;
            socket.write_all(chunk(&body[..40]).as_bytes()).await.unwrap();
            pass(25).await;
            socket.write_all((chunk(&body[40..]) + "0\r\n\r\n").as_bytes()).await.unwrap();
        })
        .await;
        // The origin ends with a slash, which has to go.
        let web = Web::at(&origin, "chunked-token");
        let adapter = fixture.adapter(&web, None);
        let result = read(&adapter, true).await;
        has(&result, json!({ "state": "ready" }));
        let pool = &result.snapshot["pools"][0];
        assert_eq!((pool["windows"][0].str_prop("id"), pool["windows"][0].f64_prop("usedPercent")), (Some("five_hour"), Some(15.0)));
        assert_eq!((pool["balances"][0].str_prop("id"), pool["balances"][0].str_prop("amount")), (Some("top_up"), Some("3.00")));
        assert!(web.closed());
        let request = request.await.unwrap().to_lowercase();
        assert!(request.starts_with("get /api/v1/oauth/usage http/1.1\r\n") && request.contains("authorization: bearer chunked-token\r\n"), "{request}");
        adapter.destroy().await.unwrap();
    });
}

#[test]
#[cfg_attr(windows, ignore = "`kimi web` is played by a shell")]
fn a_redirect_is_an_error() {
    run(async {
        let fixture = Fixture::new();
        let (origin, request) = serve(async |socket| {
            socket.write_all(b"HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:1/\r\ncontent-length: 0\r\n\r\n").await.unwrap();
        })
        .await;
        let web = Web::at(&origin, "tok");
        let adapter = fixture.adapter(&web, None);
        has(&read(&adapter, true).await, json!({ "state": "unavailable", "reason": "native_error", "pools": [] }));
        request.await.unwrap();
        adapter.destroy().await.unwrap();
    });
}

#[test]
#[cfg_attr(windows, ignore = "`kimi web` is played by a shell")]
fn tells_bad_answers_and_local_http_errors_apart() {
    run(async {
        let fixture = Fixture::new();
        let next = Rc::new(RefCell::new((200, "{not json".to_owned())));
        let (origin, calls) = server("[::1]:0", {
            let next = next.clone();
            move || next.borrow().clone()
        })
        .await;
        let web = Web::at(&format!("{origin}/"), "ipv6-tok");
        let adapter = fixture.adapter(&web, None);
        for (status, body, state, reason) in [
            (200, "{not json".to_owned(), "unavailable", "invalid_response"),
            // More than 256 KiB.
            (200, " ".repeat(300 * 1024), "unavailable", "invalid_response"),
            // Raw HTTP 404 from an older `kimi web`: does NOT blame the account's plan.
            (404, "Not Found".to_owned(), "unsupported", "native_unverified"),
            // Raw HTTP 401 from the local loopback auth: does NOT report `login_required` to the user.
            (401, "Unauthorized".to_owned(), "unavailable", "native_error"),
            (429, String::new(), "unavailable", "rate_limited"),
        ] {
            *next.borrow_mut() = (status, body);
            has(&read(&adapter, true).await, json!({ "state": state, "reason": reason, "pools": [] }));
        }
        assert_eq!(calls.borrow().len(), 5);
        assert_eq!(calls.borrow()[0].0, "/api/v1/oauth/usage");
        adapter.destroy().await.unwrap();
    });
}

#[test]
#[cfg_attr(windows, ignore = "`kimi web` is played by a shell")]
fn an_explicit_refresh_works_after_a_plan_upgrade() {
    run(async {
        let fixture = Fixture::new();
        let upgraded = Rc::new(Cell::new(false));
        let (origin, _) = server("127.0.0.1:0", {
            let upgraded = upgraded.clone();
            move || match upgraded.get() {
                true => usage(&json!({ "usages": { "limit5h": { "usedRatio": 0.05, "resetAt": in_an_hour() } }, "extraUsage": null })),
                false => failed("Usage endpoint not available. Try Kimi For Coding.", Some(404)),
            }
        })
        .await;
        let web = Web::at(&origin, "tok");
        let adapter = fixture.adapter(&web, None);
        let not_coding = json!({
            "state": "unsupported", "reason": "mode_not_supported", "authMode": "other", "capability": { "mode": "active", "reason": "mode_not_supported" }, "pools": []
        });
        has(&read(&adapter, true).await, not_coding.clone());
        // Cached read preserves the 404 explanation and keeps capability.mode = "active".
        has(&read(&adapter, false).await, not_coding);
        upgraded.set(true);
        let after = read(&adapter, true).await;
        has(&after, json!({ "state": "ready" }));
        assert_eq!(after.snapshot["pools"][0]["windows"][0].f64_prop("usedPercent"), Some(5.0));
        adapter.destroy().await.unwrap();
    });
}

#[test]
#[cfg_attr(windows, ignore = "`kimi web` is played by a shell")]
fn stopping_is_bounded_and_nothing_is_ready_while_the_process_still_runs() {
    run(async {
        let fixture = Fixture::new();
        // 1. The process never closes: done within the limit and 2 s.
        let hung = Web::silent(End::Never);
        let adapter = fixture.adapter(&hung, None);
        let began = Instant::now();
        let timed_out = adapter.get_account_quota(QuotaOptions { timeout_ms: Some(50), ..refresh() }).await.unwrap();
        has(&timed_out, json!({ "state": "unavailable", "reason": "timeout", "pools": [] }));
        assert!(began.elapsed() < Duration::from_millis(50 + 2_000 + 500), "{:?}", began.elapsed());
        adapter.destroy().await.unwrap();

        // 2. It does not exit after the answer: must NEVER return or cache "ready" while it is still alive.
        let (origin, _) = server("127.0.0.1:0", || usage(&json!({ "usages": { "limit5h": { "usedRatio": 0.1 } }, "extraUsage": null }))).await;
        let stubborn = Web { end: End::Never, ..Web::at(&origin, "tok") };
        let adapter = fixture.adapter(&stubborn, None);
        has(&read(&adapter, true).await, json!({ "state": "unavailable", "reason": "native_error", "pools": [] }));
        adapter.destroy().await.unwrap();

        // 3. Destroying the adapter waits for the owned process to actually close.
        let slow = Web::silent(End::Slowly);
        let adapter = Rc::new(fixture.adapter(&slow, None));
        let reading = adapter.clone();
        let pending = Promise::start(async move { reading.get_account_quota(refresh()).await });
        common::until(|| slow.started() == 1).await;
        assert!(!slow.closed());
        adapter.destroy().await.unwrap();
        assert!(slow.closed());
        has(&pending.await.unwrap(), json!({ "reason": "cancelled", "pools": [] }));
    });
}

#[test]
#[cfg_attr(windows, ignore = "`kimi web` is played by a shell")]
fn the_revision_survives_a_restart_and_other_settings_but_not_another_login() {
    run(async {
        let fixture = Fixture::new();
        fixture.credential("{\"account\":\"synthetic-a\"}\n");
        let config =
            |bot: &str| fixture.root.write(&format!("{bot}/config.json"), r#"{"engine":"kimi","model":"kimi-for-coding","effort":"high","locale":"zh"}"#);
        let (one, two) = (config("bot-1"), config("bot-2"));
        // Only a top-up balance is a reading too.
        let (origin, _) = server("127.0.0.1:0", || usage(&json!({ "usages": {}, "extraUsage": { "balanceCents": 1850, "currency": "CNY" } }))).await;
        let web = Web::at(&origin, "synthetic-ephemeral-token");
        let host = fixture.adapter(&web, Some(one.clone()));
        let ready = read(&host, true).await;
        has(&ready, json!({ "state": "ready" }));
        let pool = &ready.snapshot["pools"][0];
        assert_eq!((&pool["windows"], pool["balances"][0].str_prop("amount")), (&json!([]), Some("18.50")));
        host.destroy().await.unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(fixture.root.path("bot-1/quota-scope.key")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Even if unrelated Bot config fields (model/effort) changed before restart, same Kimi account keeps its saved snapshot.
        std::fs::write(&one, r#"{"engine":"kimi","model":"kimi-k2","effort":"low","locale":"en"}"#).unwrap();
        let host = fixture.adapter(&web, Some(one.clone()));
        let restarted = read(&host, false).await;
        has(&restarted, json!({ "reason": "not_loaded" }));
        assert_eq!(restarted.revision, ready.revision);
        assert_eq!(web.started(), 1);
        host.destroy().await.unwrap();

        // Another Bot has a key of its own.
        let other = fixture.adapter(&web, Some(two));
        assert_ne!(read(&other, false).await.revision, ready.revision);
        other.destroy().await.unwrap();
        fixture.credential("{\"account\":\"synthetic-switched-b\",\"extra\":1}\n");
        let host = fixture.adapter(&web, Some(one));
        assert_ne!(read(&host, false).await.revision, ready.revision);
        host.destroy().await.unwrap();
    });
}

#[test]
fn repairs_a_corrupt_key_once() {
    run(async {
        let (fixture, web) = (Fixture::new(), Web::silent(End::AtOnce));
        let config = fixture.root.write("bot/config.json", r#"{"engine":"kimi"}"#);
        // An interrupted write.
        fixture.root.write("bot/quota-scope.key", "");
        let mut revisions = Vec::new();
        let mut keys = Vec::new();
        for _ in 0..3 {
            let adapter = fixture.adapter(&web, Some(config.clone()));
            let result = read(&adapter, false).await;
            has(&result, json!({ "reason": "not_loaded" }));
            revisions.push(result.revision);
            keys.push(fixture.root.read("bot/quota-scope.key"));
            adapter.destroy().await.unwrap();
        }
        assert!(tb_js::re!(r"^[0-9a-f]{64}\n$").test(&keys[0]), "{}", keys[0]);
        keys.dedup();
        revisions.dedup();
        assert_eq!((keys.len(), revisions.len()), (1, 1));
    });
}

#[cfg(unix)]
#[test]
fn refuses_a_link_in_place_of_the_key() {
    run(async {
        let (fixture, web) = (Fixture::new(), Web::silent(End::AtOnce));
        let config = fixture.root.write("bot/config.json", r#"{"engine":"kimi"}"#);
        let text = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
        let target = fixture.root.write("decoy-target.txt", text);
        std::os::unix::fs::symlink(target, fixture.root.path("bot/quota-scope.key")).unwrap();
        let adapter = fixture.adapter(&web, Some(config));
        for refresh in [false, true] {
            has(&read(&adapter, refresh).await, json!({ "state": "unknown", "reason": "scope_unverifiable" }));
        }
        assert_eq!(web.started(), 0);
        assert_eq!(fixture.root.read("decoy-target.txt"), text);
        adapter.destroy().await.unwrap();
    });
}
