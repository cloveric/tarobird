//! `src/codex/kimi-account-quota.ts`: asks a short-lived local `kimi web` for
//! the account's usage. Sends no model turn and reads no Kimi credential.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::{Engine, QuotaOptions, QuotaResult};
use tb_js::json::{ValueExt, number_text};
use tb_js::string::{to_fixed, trim};
use tb_js::{AbortSignal, Deferred, Promise, Res, Value, json, obj, re, time};
use tb_protocol::engine_quota::ENGINE_QUOTA_REFRESH_MS;

use crate::account_quota::{QUOTA_TTL_MS, QuotaReason, date_time_ms, percent, quota_read_error, quota_read_reason, safe_snapshot, unavailable_quota};
use crate::adapter_account_quota::{AdapterQuotaCache, AdapterQuotaScope};
use crate::child::{ChildProcess, Signal, SpawnFn, SpawnOptions};
use crate::env::Env;
use crate::http::{FetchOptions, Redirect, Response, fetch};
use crate::process_tree::{KillOptions, kill_process_tree};
use crate::text_decoder::Utf8Decoder;

const MAX_STDOUT_BYTES: usize = 64 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 256 * 1024;
/// Stopping the process tree and waiting for its close share this allowance, so
/// that a read ends within its limit plus 2 s (inside the Hub's own limit).
const STOP_ALLOWANCE_MS: u64 = 2000;
const MONTH_SECONDS: u32 = 30 * 86_400;

/// Key in the reply, id, label, period in seconds.
const KIMI_WINDOWS: [(&str, &str, &str, u32); 4] = [
    ("limit5h", "five_hour", "5 hours", 18_000),
    ("limit7d", "seven_day", "7 days", 604_800),
    ("monthTotal", "month_total", "Monthly", MONTH_SECONDS),
    ("monthCode", "month_code", "Coding · 30 days", MONTH_SECONDS),
];

/// `cancelOwnedKimiQuotaReads`
pub async fn cancel_owned_kimi_quota_reads(cache: &AdapterQuotaCache) -> Res {
    cache.cancel_owned_reads().await
}

fn invalid() -> tb_js::JsError {
    quota_read_error("invalid_response")
}

fn object<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|value| value.is_object())
}

/// The failure Kimi puts into a successful HTTP reply.
fn usage_error(data: &Value, now: i64) -> Value {
    let status = data.f64_prop("status").unwrap_or(0.0);
    let message = data.str_prop("message").unwrap_or("");
    let unavailable = |reason, auth_mode| unavailable_quota(Engine::Kimi, reason, now, auth_mode);
    if status == 401.0
        || re!(r"no token for|run \/login|re-?login required|authorization failed|not logged in|unauthorized|try \/login|please login", "i").test(message)
    {
        return unavailable("login_required", "unknown");
    }
    if status == 404.0 || re!("usage endpoint not available|kimi for coding", "i").test(message) {
        // The mode stays "active" so that the owner can refresh after an upgrade
        // to Kimi For Coding on the web, without a restart of the Host.
        let mut snapshot = unavailable("mode_not_supported", "other");
        snapshot["capability"] = json!({ "mode": "active", "reason": "mode_not_supported" });
        return snapshot;
    }
    if status == 429.0 || re!("rate.?limit|too many requests", "i").test(message) {
        return unavailable("rate_limited", "subscription");
    }
    if status == 408.0 || status == 504.0 || re!(r"request timed out|timed out|\btimeout\b", "i").test(message) {
        return unavailable("timeout", "subscription");
    }
    if re!("api.?key", "i").test(message) {
        return unavailable("mode_not_supported", "api_key");
    }
    unavailable("native_error", "subscription")
}

/// The reply of Kimi's local `GET /api/v1/oauth/usage` as a `QuotaSnapshot`.
/// Tells apart plan limits with the top-up balance, not signed in, an account
/// that is not Kimi For Coding, and an API key alone.
pub fn parse_kimi_managed_usage(payload: &Value, now: i64) -> Res<Value> {
    if !payload.is_object() {
        return Err(invalid());
    }
    let data = object(payload, "data").unwrap_or(payload);
    if data.str_prop("kind") == Some("error") {
        return Ok(usage_error(data, now));
    }
    let quota = object(data, "quota").filter(|_| data.str_prop("kind") == Some("ok")).ok_or_else(invalid)?;
    let (observed_at, expires_at) = (time::iso(now), time::iso(now + QUOTA_TTL_MS));
    let window = |id: &str, label: &str, period: u32, ratio: f64, resets_at: Option<String>| {
        obj! {
            "id": id, "label": label, "periodSeconds": period, "metric": "percent", "usedPercent": percent(ratio),
            "availability": "unknown", "observedAt": &*observed_at, "expiresAt": &*expires_at, "resetsAt" ?: resets_at,
        }
    };
    let mut windows = Vec::new();
    for (key, id, label, period) in KIMI_WINDOWS {
        let Some(entry) = object(quota, "usages").and_then(|usages| object(usages, key)) else { continue };
        let ratio = entry.f64_prop("usedRatio").filter(|ratio| (0.0..=1000.0).contains(ratio)).ok_or_else(invalid)?;
        windows.push(window(id, label, period, ratio, entry.get("resetAt").and_then(date_time_ms).map(time::iso)));
    }

    let mut balances = Vec::new();
    if let Some(extra) = object(quota, "extraUsage") {
        let currency = extra.str_prop("currency").map_or_else(|| "CNY".to_owned(), |currency| trim(currency).to_uppercase());
        let unit = if re!(r"^[A-Za-z0-9._-]{1,16}$").test(&currency) { currency } else { "CNY".to_owned() };
        let cents = |key: &str| extra.f64_prop(key);
        if let Some(balance) = cents("balanceCents").filter(|cents| *cents >= 0.0).map(|cents| cents / 100.0) {
            // `toFixed` gives up its digits from here on.
            let amount = if balance >= 1e21 { number_text(balance) } else { to_fixed(balance, 2) };
            balances.push(json!({ "id": "top_up", "kind": "currency", "amount": amount, "unit": unit, "observedAt": observed_at, "expiresAt": expires_at }));
        }
        if extra.bool_prop("monthlyChargeLimitEnabled") == Some(true)
            && let (Some(limit), Some(used)) = (cents("monthlyChargeLimitCents"), cents("monthlyUsedCents"))
            && limit > 0.0
            && used >= 0.0
        {
            windows.push(window("extra_monthly", "Top-up monthly limit", MONTH_SECONDS, used / limit, None));
        }
    }

    let has_data = !windows.is_empty() || !balances.is_empty();
    let pool = json!({
        "id": "kimi", "label": "Kimi Code", "sharing": "shared", "availability": "unknown",
        "windows": windows, "balances": balances, "constraints": [],
    });
    safe_snapshot(&obj! {
        "authMode": "subscription", "capability": json!({ "mode": "active" }), "state": if has_data { "ready" } else { "unknown" },
        "availability": "unknown", "observedAt": &*observed_at, "lastAttemptAt": &*observed_at,
        "pools": if has_data { vec![pool] } else { Vec::new() }, "constraints": json!([]), "help": "kimi_usage",
    })
}

/// The origin of an HTTP address of this computer, `None` for any other.
pub fn normalize_loopback_origin(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    let plain = matches!(url.scheme(), "http" | "https") && url.username().is_empty() && url.password().is_none_or(str::is_empty);
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    (plain && loopback).then(|| url.origin().ascii_serialization())
}

pub struct KimiQuotaRead {
    pub executable: String,
    pub cwd: String,
    pub env: Env,
    pub spawn: SpawnFn,
    pub cache: Rc<AdapterQuotaCache>,
    pub scope: AdapterQuotaScope,
    pub options: QuotaOptions,
    pub capture_scope: Rc<dyn Fn() -> AdapterQuotaScope>,
}

/// The first line of `kimi web --json`.
#[derive(Clone)]
struct Ready {
    origin: String,
    token: Option<String>,
}

fn ready_line(line: &str) -> Option<Ready> {
    let line = trim(line);
    let ready = line.starts_with('{').then(|| tb_js::json::parse(line).ok())??;
    let origin = normalize_loopback_origin(trim(ready.str_prop("origin")?))?;
    Some(Ready { origin, token: ready.str_prop("token").map(|token| trim(token).to_owned()) })
}

/// The process of one read.
struct Server {
    child: ChildProcess,
    did_stop: Cell<bool>,
    stopping: RefCell<Option<Promise<()>>>,
    start_error: RefCell<Option<String>>,
    did_close: Cell<bool>,
    closed: Deferred<()>,
}

impl Server {
    fn start(input: &KimiQuotaRead) -> Res<Rc<Self>> {
        let args = ["web", "--port", "0", "--json"].map(str::to_owned);
        let options = SpawnOptions { cwd: Some(input.cwd.clone()), env: Some(input.env.clone()), windows_hide: true, ..Default::default() };
        let child = (input.spawn)(&input.executable, &args, options)?;
        let server = Rc::new(Self {
            child,
            did_stop: Cell::new(true),
            stopping: RefCell::default(),
            start_error: RefCell::default(),
            did_close: Cell::new(false),
            closed: Deferred::new(),
        });
        // Weak: the listeners belong to the child, which the server owns.
        let closing = Rc::downgrade(&server);
        server.child.on_error(move |error| {
            if let Some(server) = closing.upgrade() {
                *server.start_error.borrow_mut() = Some(error.code().unwrap_or("error").to_owned());
                server.close();
            }
        });
        let closing = Rc::downgrade(&server);
        server.child.on_close(move |_| {
            if let Some(server) = closing.upgrade() {
                server.close();
            }
        });
        // Logs of `kimi web` must never fill the pipe and stop it.
        server.child.stderr().on_data(|_| {});
        server.child.stdin().on_error(|_| {});
        drop(server.child.stdin().end());
        Ok(server)
    }

    fn close(&self) {
        self.did_close.set(true);
        self.closed.resolve(());
    }

    fn terminate(self: &Rc<Self>) -> Promise<()> {
        if let Some(stopping) = &*self.stopping.borrow() {
            return stopping.clone();
        }
        if self.did_close.get() {
            return Promise::resolved(());
        }
        self.did_stop.set(false);
        let server = self.clone();
        let stopping = Promise::start(async move {
            match server.child.pid() {
                Some(pid) => kill_process_tree(Some(pid), KillOptions::grace(300)).await?,
                None => drop(server.child.kill(Signal::SIGTERM)),
            }
            server.did_stop.set(true);
            Ok(())
        });
        *self.stopping.borrow_mut() = Some(stopping.clone());
        stopping
    }

    /// Whether the process tree is known to be gone after at most 2 s.
    async fn stop_and_await_close(self: &Rc<Self>) -> bool {
        let gone = async {
            let _ = self.terminate().await;
            let _ = self.closed.promise().await;
        };
        tokio::select! {
            biased;
            () = gone => {}
            () = time::sleep(STOP_ALLOWANCE_MS) => {}
        }
        self.did_close.get() && self.did_stop.get()
    }

    /// Waits for the line that says where the server listens.
    async fn ready(&self) -> Result<Ready, QuotaReason> {
        let found: Deferred<Ready> = Deferred::new();
        let (result, decoder) = (found.clone(), RefCell::new(Utf8Decoder::new()));
        let (pending, bytes) = (RefCell::new(String::new()), Cell::new(0));
        // Stays after the first line and drains the rest.
        self.child.stdout().on_data(move |chunk| {
            if result.is_settled() {
                return;
            }
            let text = decoder.borrow_mut().write(chunk);
            bytes.set(bytes.get() + text.len());
            if bytes.get() > MAX_STDOUT_BYTES {
                result.reject(invalid());
                return;
            }
            let mut pending = pending.borrow_mut();
            pending.push_str(&text);
            while let Some(end) = pending.find('\n') {
                let line: String = pending.drain(..=end).collect();
                if let Some(ready) = ready_line(&line) {
                    result.resolve(ready);
                    return;
                }
            }
        });
        tokio::select! {
            biased;
            result = found.promise() => result.map_err(|_| "invalid_response"),
            _ = self.closed.promise() => {
                Err(if self.start_error.borrow().as_deref() == Some("ENOENT") { "cli_unavailable" } else { "native_error" })
            }
        }
    }
}

async fn ask(ready: &Ready, signal: AbortSignal) -> Res<Response> {
    let token = ready.token.as_ref().filter(|token| !token.is_empty());
    let headers = token.map(|token| ("authorization", format!("Bearer {token}"))).into_iter().collect();
    let options = FetchOptions { headers, redirect: Redirect::Error, signal: Some(signal), ..Default::default() };
    fetch(&format!("{}/api/v1/oauth/usage", ready.origin), options).await
}

/// Starts `kimi web --port 0 --json`, asks its loopback
/// `GET /api/v1/oauth/usage` once with the token it prints, and stops the whole
/// process tree. The work goes on when the promise is dropped, so the process
/// is always stopped.
pub fn read_owned_kimi_quota(input: KimiQuotaRead) -> Promise<QuotaResult> {
    Promise::start(async move { Ok(read(input).await) })
}

async fn read(input: KimiQuotaRead) -> QuotaResult {
    let Some(owned) = input.cache.begin_owned_read() else { return input.cache.failure(&input.scope, "timeout") };
    let signal = input.options.signal.clone();
    if signal.as_ref().is_some_and(AbortSignal::is_aborted) {
        return input.cache.failure(&input.scope, "cancelled");
    }
    let timeout_ms = input.options.timeout_ms.unwrap_or(ENGINE_QUOTA_REFRESH_MS).clamp(1, ENGINE_QUOTA_REFRESH_MS);
    let finish = |outcome: Result<Value, QuotaReason>| {
        let after = (input.capture_scope)();
        if after.revision != input.scope.revision {
            return input.cache.failure(&after, "auth_changed");
        }
        let snapshot = outcome.unwrap_or_else(|reason| unavailable_quota(Engine::Kimi, reason, time::now_ms(), input.scope.auth_mode));
        input.cache.store(&after, snapshot, None, None)
    };
    let server = match Server::start(&input) {
        Ok(server) => server,
        Err(error) => return finish(Err(if error.has_code("ENOENT") { "cli_unavailable" } else { "native_error" })),
    };
    let abort = owned.abort().signal();
    let stopped = async {
        let cancelled = async {
            match &signal {
                Some(signal) => drop(signal.cancelled().await),
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            () = cancelled => "cancelled",
            _ = abort.cancelled() => "cancelled",
            () = time::sleep(timeout_ms) => "timeout",
        }
    };
    let result = tokio::select! {
        biased;
        reason = stopped => {
            // Ends the request, which has its own signal.
            owned.abort().abort();
            Err(reason)
        }
        result = usage(&input, &server, abort.clone()) => result,
    };
    // The limit is for the reading; stopping has its own allowance. An abort
    // that comes meanwhile still counts.
    let gone = server.stop_and_await_close().await;
    let cancelled = abort.is_aborted() || signal.as_ref().is_some_and(AbortSignal::is_aborted);
    match result {
        Err("timeout") => finish(Err("timeout")),
        // The login changed while the server started.
        Err("auth_changed") => input.cache.failure(&(input.capture_scope)(), "auth_changed"),
        _ if cancelled => finish(Err("cancelled")),
        _ if !gone => finish(Err("native_error")),
        result => finish(result),
    }
}

/// The reading itself, without stopping the process.
async fn usage(input: &KimiQuotaRead, server: &Server, abort: AbortSignal) -> Result<Value, QuotaReason> {
    let ready = server.ready().await?;
    if (input.capture_scope)().revision != input.scope.revision {
        return Err("auth_changed");
    }
    let known = |error: tb_js::JsError| quota_read_reason(&error).unwrap_or("native_error");
    let response = ask(&ready, abort).await.map_err(known)?;
    if !response.is_ok() {
        // `kimi web` wraps errors of its service (401/404/429) in a 200 reply. A
        // plain 404 means that this version has no `/api/v1/oauth/usage`, not
        // that the account is of another kind.
        return Err(match response.status() {
            404 => "native_unverified",
            429 => "rate_limited",
            _ => "native_error",
        });
    }
    // The body is read completely before `kimi web` is stopped.
    let body = response.text_within(MAX_HTTP_BODY_BYTES).await.map_err(known)?.ok_or("invalid_response")?;
    let payload = tb_js::json::parse(&body).map_err(|_| "invalid_response")?;
    parse_kimi_managed_usage(&payload, time::now_ms()).map_err(known)
}
