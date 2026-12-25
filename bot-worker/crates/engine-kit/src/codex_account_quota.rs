//! `src/codex/codex-account-quota.ts`: asks a running Codex app-server for its
//! account's limits.
use std::rc::Rc;

use tb_engine_api::Engine;
use tb_js::string::len16;
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, Value, bail, json, re, time};
use tokio::time::{Duration, Instant, sleep_until};

use crate::account_quota::{
    QuotaReason, codex_account_mode, parse_codex_quota, quota_native_identity, quota_object, quota_read_error, quota_read_reason, unavailable_quota,
};
use crate::engine_quota_scope::prove_quota_account;

const ACCOUNT_READ: &str = "account/read";
const LIMITS_READ: &str = "account/rateLimits/read";
const MAX_RESPONSE_BYTES: usize = 256 * 1024;

/// Sends one of the two requests: method, parameters, abort signal, time limit
/// in milliseconds.
pub type CodexQuotaRequest = Rc<dyn Fn(&'static str, Value, AbortSignal, u64) -> Promise<Value>>;

pub struct CodexQuotaRead {
    pub request: CodexQuotaRequest,
    /// The login as it is now, `AdapterQuotaScope::revision`.
    pub capture_scope: Rc<dyn Fn() -> String>,
    /// At least 32 bytes.
    pub proof_key: Vec<u8>,
    pub signal: Option<AbortSignal>,
    /// 1 to 30 000, 10 000 by default.
    pub timeout_ms: Option<u64>,
}

/// What [`read_codex_account_quota`] learnt.
#[derive(Clone, Debug, PartialEq)]
pub struct CodexQuotaReading {
    pub snapshot: Value,
    /// `QuotaAccountProof`
    pub proof: Option<Value>,
}

/// codex-cli 0.170.0 reports refusals of its backend on these two requests as
/// JSON-RPC -32603 with fixed messages. Only that code, the request that failed
/// and the exact bounded start with the HTTP status in its own place count;
/// other failures, transport errors or a status inside a response body stay
/// ordinary native errors. A 429 while Codex looks for the account reaches
/// account/read without its status, so it cannot be told apart.
fn native_quota_failure(method: &str, error: &JsError) -> Option<QuotaReason> {
    if error.get("jsonRpcCode") != Some(json!(-32603)) || len16(error.message()) > 8192 {
        return None;
    }
    let message = error.message();
    if method == ACCOUNT_READ {
        return re!(r"^workspace routing discovery unauthorized \(401\)$").test(message).then_some("login_required");
    }
    if re!(r"^failed to fetch codex rate limits: GET [^\s;]{1,2048} failed: 401 Unauthorized(?:;|$)").test(message) {
        return Some("login_required");
    }
    re!(r"^failed to fetch codex rate limits: GET [^\s;]{1,2048} failed: 429 Too Many Requests(?:;|$)").test(message).then_some("rate_limited")
}

/// Neither starts nor stops the worker. Cancelling this read never destroys a
/// worker somebody chats with.
pub async fn read_codex_account_quota(options: CodexQuotaRead) -> Res<CodexQuotaReading> {
    let timeout_ms = options.timeout_ms.unwrap_or(10_000);
    if !(1..=30_000).contains(&timeout_ms) {
        bail!("invalid_quota_timeout");
    }
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let abort = AbortController::new();
    let signal = abort.signal();
    let cancelled = async {
        match &options.signal {
            Some(signal) => drop(signal.cancelled().await),
            None => std::future::pending().await,
        }
    };
    let stopped = tokio::select! {
        biased;
        () = cancelled => "cancelled",
        () = sleep_until(deadline) => "timeout",
        result = read(&options, &signal, deadline) => {
            let error = match result {
                Ok(reading) => return Ok(reading),
                Err(error) => error,
            };
            // Never return native messages: they can contain sign-in URLs, paths
            // or account identifiers.
            quota_read_reason(&error).unwrap_or(match error.code() {
                Some("401" | "unauthorized") => "login_required",
                Some("429" | "rate_limited") => "rate_limited",
                _ => "native_error",
            })
        }
    };
    // Also tells the request that is still running.
    abort.abort();
    Ok(CodexQuotaReading { snapshot: unavailable_quota(Engine::Codex, stopped, time::now_ms(), "unknown"), proof: None })
}

async fn read(options: &CodexQuotaRead, signal: &AbortSignal, deadline: Instant) -> Res<CodexQuotaReading> {
    let stamp = (options.capture_scope)();
    if stamp.is_empty() {
        return Err(quota_read_error("scope_unverifiable"));
    }
    let check_scope = || if (options.capture_scope)() == stamp { Ok(()) } else { Err(quota_read_error("auth_changed")) };
    let ask = async |method: &'static str, params: Value| {
        check_scope()?;
        let left = deadline.saturating_duration_since(Instant::now()).as_secs_f64() * 1000.0;
        let response = (options.request)(method, params, signal.clone(), left.ceil().max(1.0) as u64)
            .await
            .map_err(|error| native_quota_failure(method, &error).map_or(error, quota_read_error))?;
        check_scope()?;
        // The transport must bound its input too; this caps what the parser gets.
        if tb_js::json::stringify(&response).len() > MAX_RESPONSE_BYTES {
            return Err(quota_read_error("invalid_response"));
        }
        Ok(response)
    };
    let before = codex_account_mode(Some(&ask(ACCOUNT_READ, json!({ "refreshToken": false })).await?))?;
    if before.auth_mode != "subscription" {
        let snapshot = unavailable_quota(Engine::Codex, "mode_not_supported", time::now_ms(), before.auth_mode);
        return Ok(CodexQuotaReading { snapshot, proof: None });
    }
    let limits = ask(LIMITS_READ, json!({ "excludeResetCreditDetails": true })).await?;
    let account = ask(ACCOUNT_READ, json!({ "refreshToken": false })).await?;
    let after = codex_account_mode(Some(&account))?;
    if before.identity != after.identity {
        return Err(quota_read_error("auth_changed"));
    }
    let snapshot = parse_codex_quota(Some(&account), Some(&limits), time::now_ms())?;
    let account_id = quota_native_identity(quota_object(Some(&limits))?.get("accountId"))?;
    if after.account_id.is_some() && account_id.is_some() && after.account_id != account_id {
        return Err(quota_read_error("auth_changed"));
    }
    // The protocol does not tie account/rateLimits/read to the workspace, and
    // the reply names its account only "when supplied by the backend". A proof
    // therefore needs that account to be there AND to be the routed workspace,
    // which the comparison above holds equal in both account/read replies. The
    // routing never fills in a missing account.
    let proof = match &after.account_id {
        Some(routed) if account_id.as_ref() == Some(routed) => {
            prove_quota_account(&options.proof_key, Engine::Codex, &stamp, account_id.as_deref(), after.user_id.as_deref())?
        }
        _ => None,
    };
    check_scope()?;
    Ok(CodexQuotaReading { snapshot, proof: proof.map(|proof| json!(proof)) })
}
