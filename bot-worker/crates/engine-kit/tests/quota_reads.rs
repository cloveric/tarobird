//! Reading quotas: the cache, the Codex reader, a real `kimi web` stand-in and
//! the HTTP client under it. Ports of tests/account-quota.test.ts ("read-only
//! quota reader") and tests/kimi-account-quota.test.ts.
mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::{Check, advance, run, run_paused, settle, vectors};
use tb_engine_api::{Engine, QuotaOptions, QuotaResult};
use tb_engine_kit::Platform;
use tb_engine_kit::adapter_account_quota::{AdapterQuotaCache, AdapterQuotaScope, QuotaCacheOptions};
use tb_engine_kit::codex_account_quota::{CodexQuotaRead, CodexQuotaReading, CodexQuotaRequest, read_codex_account_quota};
use tb_engine_kit::env::Env;
use tb_engine_kit::http::{Bytes, FetchOptions, Method, Redirect, fetch};
use tb_js::json::ValueExt;
use tb_js::{AbortController, Deferred, JsError, Map, Promise, Value, json, obj};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

/// Times that follow the clock, as the recording has them.
fn without_clock(value: Value) -> Value {
    let recent = |text: &str| tb_js::time::parse(text).is_some_and(|ms| (tb_js::time::now_ms() - ms).abs() < 300_000);
    match value {
        Value::String(text) if recent(&text) => json!("NOW"),
        Value::Array(items) => items.into_iter().map(without_clock).collect(),
        Value::Object(object) => Value::Object(object.into_iter().map(|(key, value)| (key, without_clock(value))).collect::<Map<_, _>>()),
        other => other,
    }
}

/// Keys in one order: the original keeps a place for keys that are `undefined`.
fn sorted(value: Value) -> Value {
    match value {
        Value::Array(items) => items.into_iter().map(sorted).collect(),
        Value::Object(object) => {
            let mut entries: Vec<_> = object.into_iter().map(|(key, value)| (key, sorted(value))).collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().collect())
        }
        other => other,
    }
}

fn shown(result: Option<QuotaResult>) -> Value {
    result.map_or(Value::Null, |result| without_clock(obj! { "revision": result.revision, "snapshot": result.snapshot, "proof" ?: result.proof }))
}

#[test]
fn a_cache_remembers_and_forgets_like_the_original() {
    let recorded = vectors("kit-quota");
    let mut check = Check::default();
    let key = |value: &Value| value.as_u64().map(|byte| vec![byte as u8; 32]);
    for (index, row) in list(&recorded["cacheRuns"]).iter().enumerate() {
        let engine: Engine = serde_json::from_value(row[0].clone()).unwrap();
        let options = QuotaCacheOptions { platform: Platform::Linux, ..QuotaCacheOptions::default() };
        let cache = AdapterQuotaCache::new(engine, "program", Env::new(), options);
        for (step, call) in list(&row[1]).iter().map(list).enumerate() {
            let scope = || AdapterQuotaScope {
                revision: call[1].str_prop("revision").unwrap().to_owned(),
                credential_revision: "c".to_owned(),
                account_identity: "i".to_owned(),
                verifiable: call[1]["verifiable"] == true,
                auth_mode: ["subscription", "api_key", "unknown"].into_iter().find(|mode| call[1]["authMode"] == *mode).unwrap(),
                antigravity_unified: false,
            };
            let actual = match call[0].as_str().unwrap() {
                "store" => Some(cache.store(&scope(), call[2].clone(), Some(call[3].clone()).filter(|proof| !proof.is_null()), key(&call[4]).as_deref())),
                "invalidate" => {
                    cache.invalidate();
                    None
                }
                _ => {
                    let abort = AbortController::new();
                    if call[4] == true {
                        abort.abort();
                    }
                    let options = QuotaOptions {
                        refresh: call[2] == true,
                        expected_revision: call[3].as_str().map(str::to_owned),
                        signal: Some(abort.signal()),
                        timeout_ms: None,
                        account_proof_key: key(&call[5]),
                    };
                    cache.response(&scope(), &options)
                }
            };
            let mut expected = call[call.len() - 1].clone();
            // One path of the original also returns the cache's proof key, a
            // secret of the Host. That is a mistake and not repeated.
            if let Some(result) = expected.as_object_mut() {
                result.shift_remove("proofKeyHex");
            }
            check.same(&format!("{index}/{step} {}", json!(call[..call.len() - 1])), sorted(shown(actual)), &sorted(expected));
        }
    }
    check.finish(2000);
}

fn account() -> Value {
    json!({
        "account": { "type": "chatgpt", "email": "private@example.invalid", "planType": "pro", "workspaceName": "Private workspace" },
        "userId": "private-user", "requiresOpenaiAuth": true, "workspaceRouting": { "chatgptAccountId": "private-account" },
    })
}

fn limits() -> Value {
    json!({ "accountId": "private-account", "ordinaryUsageAllowed": true, "rateLimits": { "primary": { "usedPercent": 40, "windowDurationMins": 300 } } })
}

/// Reads with `answer(number of the call, method)`.
fn codex(answer: impl Fn(u32, &str) -> Promise<Value> + 'static) -> (CodexQuotaRead, Rc<RefCell<Vec<Value>>>) {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let seen = calls.clone();
    let request: CodexQuotaRequest = Rc::new(move |method, params, _, _| {
        seen.borrow_mut().push(json!([method, params]));
        let number = seen.borrow().len() as u32;
        answer(number, method)
    });
    (CodexQuotaRead { request, capture_scope: Rc::new(|| "v1".to_owned()), proof_key: vec![7; 32], signal: None, timeout_ms: None }, calls)
}

fn usual(method: &str) -> Value {
    if method == "account/read" { account() } else { limits() }
}

fn reason(reading: &CodexQuotaReading) -> &str {
    assert!(reading.proof.is_none());
    reading.snapshot.str_prop("reason").unwrap_or("")
}

#[test]
fn reads_codex_with_fixed_requests_and_proves_the_account() {
    run(async {
        let (read, calls) = codex(|_, method| Promise::resolved(usual(method)));
        let reading = read_codex_account_quota(read).await.unwrap();
        assert_eq!(
            *calls.borrow(),
            [
                json!(["account/read", { "refreshToken": false }]),
                json!(["account/rateLimits/read", { "excludeResetCreditDetails": true }]),
                json!(["account/read", { "refreshToken": false }]),
            ]
        );
        assert_eq!(reading.snapshot["state"], "ready");
        let proof = reading.proof.clone().unwrap();
        assert_eq!((&proof["scopeStamp"], &proof["engine"]), (&json!("v1"), &json!("codex")));
        assert!(!format!("{} {proof}", reading.snapshot).contains("rivate"));

        // Neither an unrouted account nor one without a user proves anything.
        for key in ["workspaceRouting", "userId"] {
            let (read, _) = codex(move |_, method| {
                let mut reply = usual(method);
                if method == "account/read" {
                    reply[key] = Value::Null;
                }
                Promise::resolved(reply)
            });
            let reading = read_codex_account_quota(read).await.unwrap();
            assert_eq!((&reading.snapshot["state"], reading.proof), (&json!("ready"), None));
        }
    });
}

#[test]
fn codex_readings_fail_closed_when_something_changes() {
    run(async {
        let changed = |key: &'static str, value: Value, when: u32| {
            codex(move |call, method| {
                let mut reply = usual(method);
                if call == when {
                    reply[key] = value.clone();
                }
                Promise::resolved(reply)
            })
            .0
        };
        for read in [changed("userId", json!("another"), 3), changed("accountId", json!("workspace-b"), 2)] {
            let reading = read_codex_account_quota(read).await.unwrap();
            assert_eq!((reason(&reading), &reading.snapshot["pools"]), ("auth_changed", &json!([])));
        }
        // The login changes during the first request.
        let stamp = Rc::new(Cell::new("v1"));
        let (mut read, calls) = codex({
            let stamp = stamp.clone();
            move |_, method| {
                stamp.set("v2");
                Promise::resolved(usual(method))
            }
        });
        read.capture_scope = Rc::new(move || stamp.get().to_owned());
        assert_eq!(reason(&read_codex_account_quota(read).await.unwrap()), "auth_changed");
        assert_eq!(calls.borrow().len(), 1);
        let (mut read, _) = codex(|_, method| Promise::resolved(usual(method)));
        read.capture_scope = Rc::new(String::new);
        assert_eq!(reason(&read_codex_account_quota(read).await.unwrap()), "scope_unverifiable");
        assert_eq!(reason(&read_codex_account_quota(changed("extra", json!("x".repeat(262_144)), 1)).await.unwrap()), "invalid_response");

        let native = |message: &str| JsError::new(message).with("jsonRpcCode", -32603);
        let prefix = "failed to fetch codex rate limits: GET http://127.0.0.1/x failed: ";
        for (when, error, expected) in [
            (1, native("workspace routing discovery unauthorized (401)"), "login_required"),
            (1, JsError::new("workspace routing discovery unauthorized (401)"), "native_error"),
            (1, native("workspace routing discovery failed"), "native_error"),
            (2, native(&format!("{prefix}401 Unauthorized; private")), "login_required"),
            (2, native(&format!("{prefix}429 Too Many Requests")), "rate_limited"),
            (2, native(&format!("{prefix}500 x; body: 429 Too Many Requests")), "native_error"),
            (1, native(&format!("{prefix}429 Too Many Requests")), "native_error"),
            (2, JsError::new("private").with_code("429"), "rate_limited"),
            (2, JsError::new("private").with_code("unauthorized"), "login_required"),
        ] {
            let (read, _) = codex(move |call, method| if call == when { Promise::rejected(error.clone()) } else { Promise::resolved(usual(method)) });
            let reading = read_codex_account_quota(read).await.unwrap();
            assert_eq!(reason(&reading), expected);
            assert!(!reading.snapshot.to_string().contains("private"));
        }
        for timeout_ms in [0, 30_001] {
            let (mut read, _) = codex(|_, method| Promise::resolved(usual(method)));
            read.timeout_ms = Some(timeout_ms);
            assert_eq!(read_codex_account_quota(read).await.unwrap_err().message(), "invalid_quota_timeout");
        }
    });
}

#[test]
fn codex_readings_have_one_deadline_and_ignore_late_answers() {
    run_paused(async {
        let late = Deferred::<Value>::new();
        let promise = late.promise();
        let (mut read, calls) = codex(move |_, method| if method == "account/read" { Promise::resolved(account()) } else { promise.clone() });
        read.timeout_ms = Some(100);
        let seen = Rc::new(RefCell::new(None));
        let (request, signal) = (read.request.clone(), seen.clone());
        read.request = Rc::new(move |method, params, abort, left| {
            assert!((1..=100).contains(&left));
            *signal.borrow_mut() = Some(abort.clone());
            request(method, params, abort, left)
        });
        let pending = Promise::start(read_codex_account_quota(read));
        advance(99).await;
        assert!(!pending.is_settled());
        advance(2).await;
        assert_eq!(reason(&pending.peek().unwrap().unwrap()), "timeout");
        assert!(seen.borrow().as_ref().unwrap().is_aborted());
        late.resolve(limits());
        settle().await;
        assert_eq!(calls.borrow().len(), 2);

        let abort = AbortController::new();
        abort.abort();
        let (mut read, calls) = codex(|_, method| Promise::resolved(usual(method)));
        read.signal = Some(abort.signal());
        assert_eq!(reason(&read_codex_account_quota(read).await.unwrap()), "cancelled");
        assert!(calls.borrow().is_empty());
    });
}

/// Answers every connection with what `answer` makes of the request's text, in
/// pieces 20 ms apart, and closes it.
async fn serve(answer: impl Fn(&str) -> Vec<String> + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let answer = Rc::new(answer);
    tokio::task::spawn_local(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let answer = answer.clone();
            tokio::task::spawn_local(async move {
                let (mut request, mut buffer) = (Vec::new(), [0; 4096]);
                loop {
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request).into_owned();
                    let complete = text.split_once("\r\n\r\n").is_some_and(|(_, body)| !text.starts_with("POST") || body.ends_with("END"));
                    if complete || read == 0 {
                        break;
                    }
                }
                for piece in answer(&String::from_utf8_lossy(&request)) {
                    if socket.write_all(piece.as_bytes()).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            });
        }
    });
    origin
}

fn reply(status: &str, headers: &str, body: &str) -> String {
    format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}", body.len())
}

#[test]
fn fetches_like_node() {
    run(async {
        let origin = serve(|request| {
            let path = request.split(' ').nth(1).unwrap_or("").to_owned();
            let number = path.rsplit('/').next().and_then(|number| number.parse::<u32>().ok()).unwrap_or(0);
            match path.split(['/', '?']).nth(1).unwrap_or("") {
                "echo" => vec![reply("201 Created", "X-Test: yes\r\n", request)],
                "chunks" => ["HTTP/1.1 200 OK\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n4\r\none \r\n", "5\r\ntwo\n!\r\n", "0\r\n\r\n"]
                    .map(str::to_owned)
                    .into(),
                "cut" => vec!["HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 100\r\n\r\nonly this".to_owned()],
                "nothing" => vec![],
                "slow" => vec!["HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 1000\r\n\r\n".to_owned(), "x".to_owned()]
                    .into_iter()
                    .chain((0..100).map(|_| "y".to_owned()))
                    .collect(),
                "hop" if number > 0 => vec![reply("302 Found", &format!("Location: /hop/{}\r\n", number - 1), "moved")],
                "hop" => vec![reply("200 OK", "", "end")],
                "same" => vec![reply("304 Not Modified", "", "")],
                _ => vec![reply("404 Not Found", "", "no")],
            }
        })
        .await;
        let get = |path: &str, redirect: Redirect| {
            let url = format!("{origin}/{path}");
            async move { fetch(&url, FetchOptions { redirect, ..FetchOptions::default() }).await }
        };
        let options = FetchOptions {
            method: Method::POST,
            headers: vec![("authorization", "Bearer secret".to_owned()), ("content-type", "text/plain".to_owned())],
            body: Some(Bytes::from_static(b"body END")),
            ..FetchOptions::default()
        };
        let response = fetch(&format!("{origin}/echo?token=secret"), options).await.unwrap();
        assert_eq!((response.status(), response.is_ok(), response.header("x-test")), (201, true, Some("yes")));
        let seen = response.text_within(4096).await.unwrap().unwrap();
        assert!(
            seen.starts_with("POST /echo?token=secret HTTP/1.1\r\n") && seen.contains("authorization: Bearer secret\r\n") && seen.ends_with("\r\n\r\nbody END"),
            "{seen}"
        );

        assert_eq!(get("chunks", Redirect::Follow).await.unwrap().text_within(9).await.unwrap().as_deref(), Some("one two\n!"));
        assert_eq!(get("chunks", Redirect::Follow).await.unwrap().text_within(8).await.unwrap(), None);
        assert_eq!(get("hop/0", Redirect::Follow).await.unwrap().text_within(2).await.unwrap(), None);
        let missing = get("missing", Redirect::Error).await.unwrap();
        assert_eq!((missing.status(), missing.is_ok()), (404, false));
        assert_eq!(get("same", Redirect::Error).await.unwrap().status(), 304);

        assert_eq!(get("hop/20", Redirect::Follow).await.unwrap().text_within(9).await.unwrap().as_deref(), Some("end"));
        let manual = get("hop/1", Redirect::Manual).await.unwrap();
        assert_eq!((manual.status(), manual.header("location")), (302, Some("/hop/0")));
        for (path, redirect) in [("hop/21", Redirect::Follow), ("hop/1", Redirect::Error), ("nothing", Redirect::Follow)] {
            let error = get(path, redirect).await.err().unwrap();
            assert_eq!((error.name(), error.message()), ("TypeError", "fetch failed"));
            assert!(!format!("{error:?}").contains("127.0.0.1"), "{error:?}");
        }
        let cut = get("cut", Redirect::Follow).await.unwrap().text_within(4096).await.unwrap_err();
        assert_eq!((cut.name(), cut.message()), ("TypeError", "terminated"));

        // Nobody listens there any more.
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        for url in [format!("http://{closed}/?token=secret"), "http://".to_owned(), format!("https://{closed}/")] {
            let error = fetch(&url, FetchOptions::default()).await.err().unwrap();
            assert_eq!(error.message(), "fetch failed");
            assert!(!format!("{error:?}").contains("secret"));
            if url.starts_with("http://1") {
                assert!(error.cause().unwrap().has_code("ECONNREFUSED"));
            }
        }

        // An abort ends the wait for the answer and the reading of its body.
        for delay in [0, 70] {
            let abort = Rc::new(AbortController::new());
            let options = FetchOptions { signal: Some(abort.signal()), ..FetchOptions::default() };
            let reason = JsError::new("enough");
            tokio::task::spawn_local({
                let (abort, reason) = (abort.clone(), reason.clone());
                async move {
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    abort.abort_with(reason);
                }
            });
            let result = match fetch(&format!("{origin}/slow"), options).await {
                Ok(response) => response.text_within(4096).await.map(drop),
                Err(error) => Err(error),
            };
            assert!(result.unwrap_err().same(&reason));
        }
    });
}

#[cfg(unix)]
mod kimi {
    use std::time::Instant;

    use tb_engine_kit::child::{ChildProcess, SpawnFn, SpawnOptions};
    use tb_engine_kit::engine_process::{spawn_engine, spawn_engine_fn};
    use tb_engine_kit::kimi_account_quota::{KimiQuotaRead, cancel_owned_kimi_quota_reads, read_owned_kimi_quota};

    use super::*;
    use crate::common::{TempDir, alive, until};

    /// `kimi web --port 0 --json` as far as the reader knows it. Its behaviour
    /// comes from `KIMI_TEST`.
    const PROGRAM: &str = r##"#!/usr/bin/env node
const mode = process.env.KIMI_TEST;
const { createServer } = require("node:http"), { spawn } = require("node:child_process");
if (process.argv.slice(2).join(" ") !== "web --port 0 --json") process.exit(9);
if (mode === "exit") process.exit(3);
if (mode === "stubborn") process.on("SIGTERM", () => {});
if (mode === "held") spawn("/bin/sh", ["-c", "sleep 4 &"], { stdio: ["ignore", "inherit", "ignore"] });
process.stderr.write("x".repeat(1 << 20));
const usage = data => JSON.stringify({ code: 0, msg: "success", data });
const ok = usage({ kind: "ok", quota: { usages: { limit5h: { usedRatio: 0.15 } }, extraUsage: { balanceCents: 300, currency: "CNY", monthlyChargeLimitEnabled: false, monthlyChargeLimitCents: 0, monthlyUsedCents: 0 } } });
const server = createServer((request, response) => {
  if (request.url !== "/api/v1/oauth/usage" || request.headers.authorization !== "Bearer ephemeral-token") return response.writeHead(400).end();
  if (mode === "json") return response.end("{not json");
  if (mode === "big") return response.end(" ".repeat(300 * 1024));
  if (mode === "redirect") return response.writeHead(302, { location: "/elsewhere" }).end();
  if (/^\d+$/.test(mode)) return response.writeHead(Number(mode)).end("text");
  if (mode === "signed out") return response.end(usage({ kind: "error", message: 'No token for "kimi-code". Run /login to authenticate.' }));
  if (mode === "silent") return;
  response.write(ok.slice(0, 40));
  setTimeout(() => response.end(ok.slice(40)), 25);
});
server.listen(0, "127.0.0.1", () => {
  if (mode === "mute") return;
  if (mode === "flood") return process.stdout.write("y".repeat(70 * 1024));
  const line = JSON.stringify({ origin: mode === "remote" ? "http://example.invalid:1" : `http://127.0.0.1:${server.address().port}/`, token: "ephemeral-token" });
  process.stdout.write("starting\n{broken}\n" + line.slice(0, 9));
  setTimeout(() => process.stdout.write(line.slice(9) + "\nmore\n"), 10);
});
"##;

    struct Fixture {
        dir: TempDir,
        env: Env,
        cache: Rc<AdapterQuotaCache>,
        child: Rc<RefCell<Option<ChildProcess>>>,
    }

    impl Fixture {
        fn new(mode: &str) -> Self {
            let dir = TempDir::new("kimi");
            dir.script("kimi", PROGRAM);
            dir.write("home/.kimi-code/config.toml", "default_model = \"kimi-for-coding\"\n");
            let path = std::env::var("PATH").unwrap();
            let env: Env = [("HOME", dir.path("home")), ("PATH", path), ("KIMI_TEST", mode.to_owned())].into_iter().collect();
            let cache = Rc::new(AdapterQuotaCache::new(Engine::Kimi, "kimi", env.clone(), QuotaCacheOptions::default()));
            Self { dir, env, cache, child: Rc::default() }
        }

        fn read(&self, options: QuotaOptions) -> Promise<QuotaResult> {
            let (cache, child) = (self.cache.clone(), self.child.clone());
            let spawn: SpawnFn = Rc::new(move |command, args, options: SpawnOptions| {
                let started = spawn_engine(command, args, options)?;
                *child.borrow_mut() = Some(started.clone());
                Ok(started)
            });
            read_owned_kimi_quota(KimiQuotaRead {
                executable: self.dir.path("kimi"),
                cwd: self.dir.text(),
                env: self.env.clone(),
                spawn,
                cache: self.cache.clone(),
                scope: self.cache.capture("process"),
                options,
                capture_scope: Rc::new(move || cache.capture("process")),
            })
        }

        fn ended(&self) -> bool {
            self.child.borrow().as_ref().is_some_and(ChildProcess::has_exited)
        }
    }

    fn refresh() -> QuotaOptions {
        QuotaOptions { refresh: true, ..QuotaOptions::default() }
    }

    fn state(result: &QuotaResult) -> (&str, &str) {
        (result.snapshot.str_prop("state").unwrap(), result.snapshot.str_prop("reason").unwrap_or(""))
    }

    #[test]
    fn asks_a_short_lived_server_and_stops_it() {
        run(async {
            for mode in ["", "stubborn"] {
                let fixture = Fixture::new(mode);
                let result = fixture.read(refresh()).await.unwrap();
                assert_eq!(state(&result), ("ready", ""));
                assert_eq!(result.snapshot["pools"][0]["windows"][0]["usedPercent"].as_f64(), Some(15.0));
                assert_eq!(result.snapshot["pools"][0]["balances"][0]["amount"], "3.00");
                assert!(!result.snapshot.to_string().contains("ephemeral-token"));
                assert!(fixture.ended());
                // Kept for later reads of the same login, not after a change.
                let kept = || fixture.cache.response(&fixture.cache.capture("process"), &QuotaOptions::default()).unwrap();
                assert_eq!(kept().snapshot, result.snapshot);
                fixture.dir.write("home/.kimi-code/credentials.json", "account-b");
                assert_eq!(state(&kept()), ("unknown", "not_loaded"));
            }
        });
    }

    #[test]
    fn names_what_went_wrong() {
        run(async {
            for (mode, expected) in [
                ("json", ("unavailable", "invalid_response")),
                ("big", ("unavailable", "invalid_response")),
                ("flood", ("unavailable", "invalid_response")),
                ("404", ("unsupported", "native_unverified")),
                ("429", ("unavailable", "rate_limited")),
                ("401", ("unavailable", "native_error")),
                ("redirect", ("unavailable", "native_error")),
                ("exit", ("unavailable", "native_error")),
                ("signed out", ("login_required", "login_required")),
                ("remote", ("unavailable", "timeout")),
            ] {
                let fixture = Fixture::new(mode);
                let options = QuotaOptions { timeout_ms: (mode == "remote").then_some(400), ..refresh() };
                assert_eq!(state(&fixture.read(options).await.unwrap()), expected, "{mode}");
                assert!(fixture.ended(), "{mode}");
            }
            let fixture = Fixture::new("");
            std::fs::remove_file(fixture.dir.path("kimi")).unwrap();
            assert_eq!(state(&fixture.read(refresh()).await.unwrap()), ("unavailable", "cli_unavailable"));
        });
    }

    #[test]
    fn a_timeout_or_a_cancel_always_ends_the_process() {
        run(async {
            for mode in ["mute", "silent"] {
                let fixture = Fixture::new(mode);
                let began = Instant::now();
                let options = QuotaOptions { timeout_ms: Some(400), ..refresh() };
                assert_eq!(state(&fixture.read(options).await.unwrap()), ("unavailable", "timeout"));
                assert!(fixture.ended() && began.elapsed().as_millis() < 2900);

                // The caller's signal, and a cache that is being closed.
                let abort = AbortController::new();
                let pending = fixture.read(QuotaOptions { signal: Some(abort.signal()), ..refresh() });
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                abort.abort();
                assert_eq!(state(&pending.await.unwrap()).1, "cancelled");
                let pending = fixture.read(refresh());
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                let second = fixture.read(refresh()).await.unwrap();
                assert_eq!(state(&second).1, "timeout");
                let pid = fixture.child.borrow().as_ref().unwrap().pid().unwrap();
                cancel_owned_kimi_quota_reads(&fixture.cache).await.unwrap();
                assert!(until(|| !alive(pid), 1000).await);
                assert_eq!(state(&pending.await.unwrap()).1, "cancelled");
                cancel_owned_kimi_quota_reads(&fixture.cache).await.unwrap();
            }
        });
    }

    #[test]
    fn a_reading_does_not_count_while_the_process_is_not_known_to_be_gone() {
        run(async {
            let fixture = Fixture::new("held");
            let began = Instant::now();
            assert_eq!(state(&fixture.read(refresh()).await.unwrap()), ("unavailable", "native_error"));
            assert!((1900..3500).contains(&began.elapsed().as_millis()), "{:?}", began.elapsed());
        });
    }

    #[test]
    fn a_login_that_changes_meanwhile_is_not_stored() {
        run(async {
            let fixture = Fixture::new("");
            let changed = Cell::new(false);
            let (cache, home) = (fixture.cache.clone(), fixture.dir.path("home/.kimi-code/credentials.json"));
            let result = read_owned_kimi_quota(KimiQuotaRead {
                executable: fixture.dir.path("kimi"),
                cwd: fixture.dir.text(),
                env: fixture.env.clone(),
                spawn: spawn_engine_fn(),
                cache: cache.clone(),
                scope: cache.capture("process"),
                options: refresh(),
                capture_scope: Rc::new(move || {
                    if !changed.replace(true) {
                        std::fs::write(&home, "account-b").unwrap();
                    }
                    cache.capture("process")
                }),
            });
            let result = result.await.unwrap();
            assert_eq!(state(&result), ("unknown", "auth_changed"));
            assert_eq!(result.revision, fixture.cache.capture("process").revision);
        });
    }
}
