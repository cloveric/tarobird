//! The Codex account's limits, read over this Bot's own child when it runs.
use std::rc::Rc;

use tb_engine_api::{QuotaOptions, QuotaResult};
use tb_engine_kit::{KillOptions, Signal, kill_process_tree};
use tb_js::{AbortSignal, JsError, Promise, Res, bail};
use tokio::time::Instant;

use super::CodexAppServerAdapter;
use super::process::real_pid;
use super::rpc::RequestOptions;
use crate::codex_quota_process::{OwnedQuotaRead, read_owned_codex_quota};
use tb_engine_kit::adapter_account_quota::AdapterQuotaScope;
use tb_engine_kit::codex_account_quota::{CodexQuotaRead, CodexQuotaReading, CodexQuotaRequest, read_codex_account_quota};

const QUOTA_READ_LIMIT_MS: u64 = 7_000;

/// The scope of whoever started the quota helper, checked around every answer.
pub(crate) struct OwnedProcessRead {
    pub signal: AbortSignal,
    pub proof_key: Vec<u8>,
    pub capture_scope: Rc<dyn Fn() -> String>,
    pub deadline: Instant,
}

impl CodexAppServerAdapter {
    pub(super) fn quota_scope(&self) -> AdapterQuotaScope {
        let account_generation = self.quota_account_generation.get().saturating_sub(1);
        let live = if self.has_child() { "live" } else { "none" };
        self.quota_cache.capture(&format!("{}:{account_generation}:{live}", self.child_generation.get()))
    }

    /// Sends the quota requests over the current child, once `initial` is done.
    fn quota_request(&self, initial: Option<Promise<()>>) -> CodexQuotaRequest {
        let this = self.clone();
        Rc::new(move |method, params, signal, timeout_ms| {
            let (this, initial) = (this.clone(), initial.clone());
            Promise::start(async move {
                if let Some(initial) = initial {
                    initial.await?;
                    if signal.is_aborted() {
                        bail!("quota_cancelled");
                    }
                }
                this.request(method, params, RequestOptions::within(timeout_ms).non_blocking().signal(Some(signal))).await
            })
        })
    }

    pub(super) async fn account_quota(&self, options: QuotaOptions) -> Res<QuotaResult> {
        let scope = self.quota_scope();
        if let Some(cached) = self.quota_cache.response(&scope, &options) {
            return Ok(cached);
        }
        let this = self.clone();
        if !self.has_child() {
            let read = OwnedQuotaRead {
                executable: self.codex_executable.clone(),
                cwd: self.cwd.clone(),
                env: self.child_env.clone(),
                spawn: self.spawn_codex.clone(),
                cache: self.quota_cache.clone(),
                scope,
                options,
                capture_scope: Rc::new(move || this.quota_scope()),
            };
            return Ok(read_owned_codex_quota(read).await);
        }
        // Compare the account, not the credential bytes: a token refresh or an unrelated config.toml rewrite after
        // the worker started must not disown it until it restarts (#204). A real account switch still does.
        if self.quota_identity_at_spawn.borrow().as_ref() != Some(&scope.account_identity) {
            self.quota_cache.invalidate();
            return Ok(self.quota_cache.failure(&scope, "auth_changed"));
        }
        let initial = self.initialize_promise.borrow().clone().unwrap_or_else(|| Promise::resolved(()));
        let CodexQuotaReading { snapshot, proof } = read_codex_account_quota(CodexQuotaRead {
            request: self.quota_request(Some(initial)),
            capture_scope: Rc::new(move || this.quota_scope().revision),
            proof_key: options.account_proof_key.clone().unwrap_or_else(|| self.quota_cache.proof_key().to_vec()),
            signal: options.signal.clone(),
            timeout_ms: Some(options.timeout_ms.unwrap_or(QUOTA_READ_LIMIT_MS).min(QUOTA_READ_LIMIT_MS)),
        })
        .await?;
        let after = self.quota_scope();
        if after.revision != scope.revision {
            return Ok(self.quota_cache.failure(&after, "auth_changed"));
        }
        Ok(self.quota_cache.store(&after, snapshot, proof, options.account_proof_key.as_deref()))
    }

    /// Only the quota-owned helper calls this. Its caller owns termination and waits for actual close.
    /// Uses read-only, plugin-disabled args (matching Orca's short-lived probe) so startup stays fast and clean.
    pub(crate) async fn read_account_quota_from_owned_process(&self, read: OwnedProcessRead) -> Res<CodexQuotaReading> {
        let cancelled = || JsError::new("quota_cancelled");
        if read.signal.is_aborted() {
            return Err(cancelled());
        }
        let args = ["-c", "approval_policy=never", "-c", "features.plugins=false", "app-server"];
        self.start_child_and_initialize(args.map(str::to_owned).to_vec()).await?;
        if read.signal.is_aborted() {
            return Err(cancelled());
        }
        let (this, capture_scope) = (self.clone(), read.capture_scope);
        let left = read.deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
        read_codex_account_quota(CodexQuotaRead {
            request: self.quota_request(None),
            // The first account/updated is startup discovery, later events fence a login/workspace switch.
            capture_scope: Rc::new(move || {
                let account_generation = this.quota_account_generation.get().saturating_sub(1);
                format!("{}:{}:{account_generation}", capture_scope(), this.child_generation.get())
            }),
            proof_key: read.proof_key,
            signal: Some(read.signal),
            timeout_ms: Some(left.max(1)),
        })
        .await
    }

    /// Exclusive quota helper only: there are no model turns or tools to drain.
    pub(crate) fn stop_owned_account_quota_process(&self) -> Promise<()> {
        let child = self.child.borrow().clone();
        let stopped = match child.as_ref().map(|child| (child, real_pid(child))) {
            Some((_, Some(pid))) => kill_process_tree(Some(pid), KillOptions::grace(100)),
            Some((child, None)) => {
                child.kill(Signal::SIGTERM);
                Promise::resolved(())
            }
            None => Promise::resolved(()),
        };
        self.fail_all_pending(JsError::new("Quota reader closed"));
        self.reset_child_state();
        stopped
    }
}
