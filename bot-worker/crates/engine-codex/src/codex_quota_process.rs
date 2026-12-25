//! A dedicated `codex app-server` that only reads the account's limits, for a
//! Bot whose own one does not run.
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::{Engine, QuotaOptions, QuotaResult};
use tb_engine_kit::{Env, SpawnFn};
use tb_js::timer::set_timeout;
use tb_js::{Deferred, JsError, Promise, Value, time};
use tokio::time::Instant;

use crate::app_server::{CodexAppServerAdapter, CodexAppServerOptions, OwnedProcessRead};
use tb_engine_kit::adapter_account_quota::{AdapterQuotaCache, AdapterQuotaScope, QuotaCacheOptions};
use tb_engine_kit::codex_account_quota::CodexQuotaReading;

const READ_LIMIT_MS: u64 = 7_000;
const CLOSE_LIMIT_MS: u64 = 2_000;

/// The cache of one adapter. It also knows the helpers that adapter has running.
pub(crate) fn quota_cache(executable: &str, env: &Env, cwd: Option<&str>, config_path: Option<&str>) -> Rc<AdapterQuotaCache> {
    let options = QuotaCacheOptions { cwd: cwd.map(str::to_owned), config_path: config_path.map(str::to_owned), ..QuotaCacheOptions::default() };
    Rc::new(AdapterQuotaCache::new(Engine::Codex, executable, env.clone(), options))
}

pub struct OwnedQuotaRead {
    pub executable: String,
    pub cwd: String,
    pub env: Env,
    pub spawn: SpawnFn,
    pub cache: Rc<AdapterQuotaCache>,
    pub scope: AdapterQuotaScope,
    pub options: QuotaOptions,
    pub capture_scope: Rc<dyn Fn() -> AdapterQuotaScope>,
}

/// Dedicated, no-session helper only. Unlike a shared worker it may be terminated on timeout.
pub async fn read_owned_codex_quota(input: OwnedQuotaRead) -> QuotaResult {
    let OwnedQuotaRead { cache, scope, options, capture_scope, .. } = &input;
    let Some(owned) = cache.begin_owned_read() else { return cache.failure(scope, "timeout") };
    if tb_engine_api::is_aborted(options.signal.as_ref()) {
        return cache.failure(scope, "cancelled");
    }
    let timeout_ms = options.timeout_ms.unwrap_or(READ_LIMIT_MS).clamp(1, READ_LIMIT_MS);
    let abort = owned.abort().clone();
    let (timed_out, started) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
    let (child_closed, tree_stopped) = (Deferred::<()>::new(), Deferred::<()>::new());
    let closed = {
        let (child_closed, tree_stopped) = (child_closed.promise(), tree_stopped.promise());
        Promise::start(async move {
            let closed = async {
                child_closed.await?;
                tree_stopped.await
            }
            .await;
            // Before anybody hears of it, so that the caller's next read is not refused as a second one.
            drop(owned);
            closed
        })
    };
    let spawn: SpawnFn = {
        let (signal, spawn, started, child_closed) = (abort.signal(), input.spawn.clone(), started.clone(), child_closed.clone());
        Rc::new(move |command, args, options| {
            if signal.is_aborted() {
                return Err(JsError::new("quota_cancelled"));
            }
            let child = spawn(command, args, options)?;
            started.set(true);
            let child_closed = child_closed.clone();
            child.on_close(move |_| {
                child_closed.resolve(());
            });
            Ok(child)
        })
    };
    let adapter = CodexAppServerAdapter::new(
        &input.executable,
        &input.cwd,
        CodexAppServerOptions { child_env: Some(input.env.clone()), spawn: Some(spawn), ..Default::default() },
    );
    let stop = {
        let (adapter, tree_stopped, stopping) = (adapter.clone(), tree_stopped.clone(), Rc::new(Cell::new(false)));
        move || {
            if stopping.replace(true) {
                return;
            }
            let (stopped, tree_stopped) = (adapter.stop_owned_account_quota_process(), tree_stopped.clone());
            tb_js::spawn(async move {
                if stopped.await.is_ok() {
                    tree_stopped.resolve(());
                }
            });
        }
    };
    let on_abort = {
        let stop = stop.clone();
        abort.signal().on_abort(move |_| stop())
    };
    let on_cancel = options.signal.as_ref().map(|signal| {
        let abort = abort.clone();
        signal.on_abort(move |_| abort.abort())
    });
    let timer = {
        let (abort, timed_out) = (abort.clone(), timed_out.clone());
        set_timeout(timeout_ms, move || {
            timed_out.set(true);
            abort.abort();
        })
    };
    let stop_reason = || if timed_out.get() { "timeout" } else { "cancelled" };
    let native = adapter
        .read_account_quota_from_owned_process(OwnedProcessRead {
            signal: abort.signal(),
            proof_key: options.account_proof_key.clone().unwrap_or_else(|| cache.proof_key().to_vec()),
            capture_scope: {
                let capture_scope = capture_scope.clone();
                Rc::new(move || capture_scope().revision)
            },
            deadline: Instant::now() + Duration::from_millis(timeout_ms),
        })
        .await;
    let is_aborted = abort.signal().is_aborted();
    let result = match native {
        _ if is_aborted => Err(stop_reason()),
        Ok(_) if capture_scope().revision != scope.revision => Err("auth_changed"),
        Ok(native) => Ok(native),
        Err(_) => Err("native_error"),
    };
    let (snapshot, proof) = match result {
        Ok(CodexQuotaReading { snapshot, proof }) => (snapshot, proof),
        Err(reason) => (cache.failure(&capture_scope(), reason).snapshot, None),
    };
    drop((timer, on_cancel, on_abort));
    stop();
    if !started.get() {
        child_closed.resolve(());
    }
    tokio::select! {
        biased;
        _ = closed => {}
        () = time::sleep(CLOSE_LIMIT_MS) => {}
    }
    if !child_closed.is_settled() || !tree_stopped.is_settled() {
        return cache.failure(&capture_scope(), "native_error");
    }
    // A read is not complete while its owned process is still alive.
    let after = capture_scope();
    if after.revision != scope.revision {
        return cache.failure(&after, "auth_changed");
    }
    let proof = proof.map(|mut proof| {
        proof["scopeStamp"] = Value::from(after.revision.as_str());
        proof
    });
    cache.store(&after, snapshot, proof, options.account_proof_key.as_deref())
}
