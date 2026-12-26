//! `src/codex/antigravity-account-quota.ts`: the quota of the account `agy` is
//! signed in to.
//!
//! `cancelOwnedAntigravityQuotaReads` is `AdapterQuotaCache::cancel_owned_reads`
//! of the kit.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::{Engine, QuotaOptions, QuotaResult};
use tb_engine_kit::account_quota::{
    CatalogModel, QuotaReason, antigravity_quota_args, parse_antigravity_quota, quota_read_reason, unavailable_quota, with_antigravity_model_ids,
};
use tb_engine_kit::adapter_account_quota::{AdapterQuotaCache, AdapterQuotaScope};
use tb_engine_kit::child::{ChildProcess, Signal, SpawnFn, SpawnOptions, Stdio};
use tb_engine_kit::command_invocation::build_command_invocation;
use tb_engine_kit::process_tree::{KillOptions, kill_process_tree};
use tb_engine_kit::text_decoder::Utf8Decoder;
use tb_engine_kit::{Env, Platform};
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{AbortController, AbortSignal, Deferred, Promise, Res, Value, hash, json, re, time, timer};
use tb_protocol::engine_quota::{ENGINE_QUOTA_REFRESH_MS, quota_reading_expired};
use tokio::time::Instant;

use crate::antigravity_local_server::{AntigravityLocalProbeDeps, LocalQuotaProbe, probe_antigravity_local_server_quota};
use tb_config::antigravity_acp_support::apply_antigravity_child_env;

const MAX_STDOUT_BYTES: usize = 256 * 1024;
const MAX_STDERR_BYTES: usize = 16 * 1024;
const CLOSE_ALLOWANCE_MS: u64 = 2000;

fn asks_for_login(text: &str) -> bool {
    re!("Authentication required|Please visit the URL to log in", "i").test(text)
}

fn is_rate_limited(text: &str) -> bool {
    re!(r"429 Too Many Requests|\bRESOURCE_EXHAUSTED\b", "i").test(text)
}

/// What earlier readings left for the next. One per [`AdapterQuotaCache`].
#[derive(Default)]
pub struct QuotaMemory {
    /// The signed-in account of a unified login, as the last published reading
    /// saw it. A marker can survive a keyring-only account switch. Compare the
    /// CLI identity privately.
    unified_account: RefCell<Option<(String, String)>>,
    /// A missed identity check must never bring back an expired reading.
    retry_pending: Cell<bool>,
    /// A timed-out passive check can still be reaping its private CLI child.
    closing: RefCell<Option<Promise<QuotaResult>>>,
    /// The last model list, for a reading that cannot wait for the next one.
    catalog: RefCell<Vec<CatalogModel>>,
}

fn supports_unified_quota(version_output: &str) -> bool {
    // Require a stable version known to have login --status. Older binaries
    // could dispatch a positional subcommand as a prompt.
    let version = re!(r"^(?:(?:agy|Antigravity CLI) )?v?(\d+)\.(\d+)\.(\d+)(?:\+[\w.-]+)?$", "i").exec(trim(version_output));
    let Some(version) = version else { return false };
    let part = |index: usize| version.at(index).parse::<u64>().ok().filter(|value| *value <= 9_007_199_254_740_991);
    let (Some(major), Some(minor), Some(patch)) = (part(1), part(2), part(3)) else { return false };
    (major, minor, patch) >= (1, 5, 30)
}

fn stop_child(child: &ChildProcess) -> Promise<()> {
    if child.pid().is_some_and(|pid| pid != 0) {
        return kill_process_tree(child.pid(), KillOptions::grace(300));
    }
    child.kill(Signal::SIGTERM);
    Promise::resolved(())
}

#[derive(Default)]
struct RunResult {
    code: Option<i64>,
    stdout: String,
    stderr: String,
    overflow: bool,
    login_required: bool,
    did_close: bool,
    did_stop: bool,
    error_code: Option<String>,
}

impl RunResult {
    fn not_started(error_code: Option<String>) -> Self {
        Self { did_close: true, did_stop: true, error_code, ..Self::default() }
    }
}

/// One stream of the program, up to a number of bytes.
struct Bounded {
    decoder: Utf8Decoder,
    text: String,
    bytes: usize,
    limit: usize,
}

impl Bounded {
    fn new(limit: usize) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self { decoder: Utf8Decoder::new(), text: String::new(), bytes: 0, limit }))
    }
    /// Whether the piece still fitted.
    fn push(&mut self, chunk: &[u8]) -> bool {
        let text = self.decoder.write(chunk);
        let fits = self.bytes + text.len() <= self.limit;
        if fits {
            self.bytes += text.len();
            self.text.push_str(&text);
        }
        fits
    }
    fn end(&mut self) {
        let rest = self.decoder.end();
        self.text.push_str(&rest);
    }
}

struct Stop {
    child: ChildProcess,
    stopping: RefCell<Option<Promise<()>>>,
    did_stop: Rc<Cell<bool>>,
}

impl Stop {
    /// Only the first call stops the child; a later one (more stderr, the abort) must not undo a finished stop.
    fn terminate(&self) {
        if self.stopping.borrow().is_some() {
            return;
        }
        self.did_stop.set(false);
        let (stopped, did_stop) = (stop_child(&self.child), self.did_stop.clone());
        let stopping = Promise::start(async move {
            let _ = stopped.await;
            did_stop.set(true);
            Ok(())
        });
        *self.stopping.borrow_mut() = Some(stopping);
    }
}

struct Runner {
    executable: String,
    cwd: String,
    env: Rc<Env>,
    spawn: SpawnFn,
    signal: AbortSignal,
}

impl Runner {
    async fn run(&self, args: &[&str], detect_interactive_login: bool) -> RunResult {
        if self.signal.is_aborted() {
            return RunResult::not_started(None);
        }
        let (command, args) = build_command_invocation(&self.executable, args, Platform::current());
        let options = SpawnOptions {
            stdio: vec![Stdio::Pipe, Stdio::Pipe, Stdio::Pipe],
            env: Some(apply_antigravity_child_env(&self.env, Platform::current())),
            cwd: Some(self.cwd.clone()),
            windows_hide: true,
            ..SpawnOptions::default()
        };
        let child = match (self.spawn)(&command, &args, options) {
            Ok(child) => child,
            Err(error) => return RunResult::not_started(error.code().map(str::to_owned)),
        };

        let (stdout, stderr) = (Bounded::new(MAX_STDOUT_BYTES), Bounded::new(MAX_STDERR_BYTES));
        let (overflow, login_required) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        let (code, error_code) = (Rc::new(Cell::new(None)), Rc::new(RefCell::new(None)));
        let closed = Deferred::<()>::new();
        let stop = Rc::new(Stop { child: child.clone(), stopping: RefCell::default(), did_stop: Rc::new(Cell::new(true)) });

        let (failed, failure) = (closed.clone(), error_code.clone());
        child.on_error(move |error| {
            *failure.borrow_mut() = Some(error.code().unwrap_or("error").to_owned());
            failed.resolve(());
        });
        let (ended, out, err, exit_code) = (closed.clone(), stdout.clone(), stderr.clone(), code.clone());
        child.on_close(move |exit| {
            out.borrow_mut().end();
            err.borrow_mut().end();
            exit_code.set(exit.code);
            ended.resolve(());
        });
        let on_abort = stop.clone();
        let _abort = self.signal.on_abort(move |_| on_abort.terminate());

        let (out, too_much, stopper) = (stdout.clone(), overflow.clone(), stop.clone());
        child.stdout().on_data(move |chunk| {
            if !out.borrow_mut().push(chunk) {
                too_much.set(true);
                stopper.terminate();
            }
        });
        let (err, login, stopper) = (stderr.clone(), login_required.clone(), stop.clone());
        child.stderr().on_data(move |chunk| {
            err.borrow_mut().push(chunk);
            // Unauthenticated `agy -p /usage` prints an OAuth URL on stderr and blocks waiting for browser auth.
            // Kill immediately so the read never hangs or exposes the URL.
            if detect_interactive_login && asks_for_login(&err.borrow().text) {
                login.set(true);
                stopper.terminate();
            }
        });
        child.stdin().on_error(|_| {});
        child.stdin().end();

        // Waiting for the stop and the close after an abort shares one 2 s allowance (three separate ones added up to
        // 6 s), so a read ends within its limit plus 2 s and the Hub, which waits longer, gets this answer.
        let allowance: RefCell<Option<Promise<()>>> = RefCell::default();
        let start = || {
            Promise::start(async {
                time::sleep(CLOSE_ALLOWANCE_MS).await;
                Ok(())
            })
        };
        let allow = || allowance.borrow_mut().get_or_insert_with(start).clone();
        tokio::select! {
            biased;
            _ = closed.promise() => {}
            _ = async { drop(self.signal.cancelled().await); allow().await } => {}
        }
        let stopping = stop.stopping.borrow().clone();
        if let Some(stopping) = stopping {
            tokio::select! { biased; _ = stopping => {} _ = allow() => {} }
        }
        if !closed.is_settled() {
            tokio::select! { biased; _ = closed.promise() => {} _ = allow() => {} }
        }
        let text = |stream: &Rc<RefCell<Bounded>>| std::mem::take(&mut stream.borrow_mut().text);
        RunResult {
            code: code.get(),
            stdout: text(&stdout),
            stderr: text(&stderr),
            overflow: overflow.get(),
            login_required: login_required.get(),
            did_close: closed.is_settled(),
            did_stop: stop.did_stop.get(),
            error_code: error_code.take(),
        }
    }
}

/// `agy models`, cached by the caller.
pub type ModelCatalogFn = Rc<dyn Fn() -> Promise<Vec<CatalogModel>>>;

/// Optional enrichment must finish before the quota timeout, even after a slow usage read.
/// A list that comes too late or not at all leaves the last one: without model
/// ids the App cannot tell which group the Bot's model uses.
async fn catalog_for(memory: &Rc<QuotaMemory>, read: Option<&ModelCatalogFn>, signal: &AbortSignal, remaining: Duration) -> Vec<CatalogModel> {
    // A cold model list can take several seconds. Reserve time to recheck the account and publish.
    let budget_ms = remaining.as_millis().saturating_sub(250).min(7_000) as u64;
    if let Some(read) = read.filter(|_| !signal.is_aborted() && budget_ms > 0) {
        let (catalog, memory) = (read(), memory.clone());
        let reading = Promise::start(async move {
            if let Some(models) = catalog.await.ok().filter(|models| !models.is_empty()) {
                *memory.catalog.borrow_mut() = models;
            }
            Ok(())
        });
        tokio::select! {
            biased;
            _ = reading => {}
            () = time::sleep(budget_ms) => {}
            _ = signal.cancelled() => {}
        }
    }
    memory.catalog.borrow().clone()
}

pub struct AntigravityQuotaRead {
    pub executable: String,
    pub cwd: String,
    pub env: Rc<Env>,
    pub spawn: SpawnFn,
    pub cache: Rc<AdapterQuotaCache>,
    pub memory: Rc<QuotaMemory>,
    pub scope: AdapterQuotaScope,
    pub options: QuotaOptions,
    pub capture_scope: Rc<dyn Fn() -> AdapterQuotaScope>,
    pub preferred_pids: Vec<u32>,
    pub is_preferred_pid_live: Option<Rc<dyn Fn(u32) -> bool>>,
    /// `None` never asks the local service.
    pub local_probe: Option<AntigravityLocalProbeDeps>,
    /// Used only to add model ids to each group; never required.
    pub model_catalog: Option<ModelCatalogFn>,
    pub now: Rc<dyn Fn() -> i64>,
}

/// Reads the shared print/ACP adapter cache or the native quota. Legacy reads
/// prefer the owned loopback service. Unified login uses a fresh CLI account
/// check because a running worker may still be attached to the previous account.
///
/// It runs to its end even when nobody waits any more, so that its process is
/// always stopped.
pub async fn read_owned_antigravity_quota(input: AntigravityQuotaRead) -> Res<QuotaResult> {
    Promise::start(read(input)).await
}

struct Read {
    input: Rc<AntigravityQuotaRead>,
    abort: AbortSignal,
    timed_out: Rc<Cell<bool>>,
    unified: bool,
    remembered: Option<String>,
    cached: Option<QuotaResult>,
    runner: Runner,
    /// On the clock of the timers, so that both run together.
    deadline: Instant,
}

impl AntigravityQuotaRead {
    /// Invalidate as soon as a change is seen, even while an old child is
    /// stopping. Its original scope could be restored before it closes.
    fn unchanged(&self) -> Result<AdapterQuotaScope, Box<QuotaResult>> {
        let after = (self.capture_scope)();
        if after.revision == self.scope.revision {
            return Ok(after);
        }
        if self.scope.antigravity_unified {
            self.cache.invalidate();
            self.memory.unified_account.take();
            self.memory.retry_pending.set(false);
        }
        Err(Box::new(self.cache.failure(&after, "auth_changed")))
    }
}

impl Read {
    fn fresh(&self, cached: &QuotaResult) -> bool {
        cached.snapshot.str_prop("state") == Some("ready") && !quota_reading_expired(&cached.snapshot, (self.input.now)())
    }

    fn fail(&self, reason: QuotaReason) -> QuotaResult {
        let mut after = match self.input.unchanged() {
            Ok(scope) => scope,
            Err(changed) => return *changed,
        };
        if self.unified {
            if reason == "timeout" && !self.input.options.refresh && self.remembered.is_some() {
                // Return no values. Storing a failure would overwrite the verified
                // reading or change the revision that owns the refresh cooldown.
                if self.cached.as_ref().is_some_and(|cached| self.fresh(cached)) {
                    self.input.memory.retry_pending.set(true);
                } else {
                    self.input.cache.invalidate();
                }
                return self.input.cache.failure(&after, reason);
            }
            if self.remembered.is_some() {
                self.input.cache.invalidate_unified_antigravity();
                after = (self.input.capture_scope)();
            } else {
                self.input.cache.invalidate();
            }
            *self.input.memory.unified_account.borrow_mut() = None;
        }
        self.input.cache.store(&after, unavailable_quota(Engine::Antigravity, reason, (self.input.now)(), after.auth_mode), None, None)
    }

    fn ended(&self) -> QuotaReason {
        if self.timed_out.get() { "timeout" } else { "cancelled" }
    }

    async fn publish(&self, snapshot: Value) -> QuotaResult {
        let catalog = self.input.model_catalog.as_ref().filter(|_| !self.unified);
        let catalog = catalog_for(&self.input.memory, catalog, &self.abort, self.deadline.saturating_duration_since(Instant::now())).await;
        if self.abort.is_aborted() {
            return self.fail(self.ended());
        }
        match self.input.unchanged() {
            Ok(after) => self.input.cache.store(&after, with_antigravity_model_ids(&snapshot, &catalog), None, None),
            Err(changed) => *changed,
        }
    }

    async fn verify_unified_account(&self) -> Result<String, QuotaReason> {
        let status = self.runner.run(&["login", "--status"], true).await;
        if self.abort.is_aborted() {
            return Err(self.ended());
        }
        if !status.did_close || !status.did_stop {
            return Err("native_error");
        }
        if status.error_code.as_deref() == Some("ENOENT") {
            return Err("cli_unavailable");
        }
        if status.error_code.is_some() || status.overflow {
            return Err("native_unverified");
        }
        if status.login_required || status.code == Some(1) {
            return Err("login_required");
        }
        let signed_in = re!(r"^Signed in as ([\w.+-]{1,128}@[a-z\d.-]{1,253}\.[a-z]{2,63}) \(Google OAuth\)\.[ \t\r]*$", "im");
        let identity = (status.code == Some(0)).then(|| signed_in.exec(&status.stdout)).flatten().ok_or("scope_unverifiable")?;
        Ok(hash::hmac_sha256_hex(self.input.cache.proof_key(), identity.at(1)))
    }

    async fn read(mut self, timeout_ms: u64) -> Res<QuotaResult> {
        let input = &self.input;
        if let Some(deps) = input.local_probe.as_ref().filter(|_| !self.unified && !input.preferred_pids.is_empty()) {
            // Leave time for the one-shot CLI if Windows ownership lookup or its
            // loopback listeners are slow. Expiring the probe does not cancel /usage.
            let signal = if deps.platform.unwrap_or(Platform::current()).is_windows() {
                AbortSignal::any([self.abort.clone(), AbortSignal::timeout(timeout_ms.div_ceil(2).min(5_000))])
            } else {
                self.abort.clone()
            };
            let local = probe_antigravity_local_server_quota(LocalQuotaProbe {
                preferred_pids: &input.preferred_pids,
                is_preferred_pid_live: input.is_preferred_pid_live.clone(),
                signal: Some(signal),
                now: input.now.clone(),
                deps: deps.clone(),
            });
            let local = local.await;
            if self.abort.is_aborted() {
                return Ok(self.fail(self.ended()));
            }
            if let Err(changed) = self.input.unchanged() {
                return Ok(*changed);
            }
            if let Some(snapshot) = local {
                return Ok(self.publish(snapshot).await);
            }
        }

        let version = self.runner.run(&["--version"], false).await;
        if self.abort.is_aborted() {
            return Ok(self.fail(self.ended()));
        }
        if !version.did_close || !version.did_stop {
            return Ok(self.fail("native_error"));
        }
        if version.error_code.as_deref() == Some("ENOENT") {
            return Ok(self.fail("cli_unavailable"));
        }
        let args: Option<&[&str]> =
            if self.unified { supports_unified_quota(&version.stdout).then_some(&["usage", "--json"]) } else { antigravity_quota_args(&version.stdout) };
        let Some(args) = args.filter(|_| version.error_code.is_none() && !version.overflow && version.code == Some(0)) else {
            return Ok(self.fail("native_unverified"));
        };
        if let Err(changed) = self.input.unchanged() {
            return Ok(*changed);
        }

        let mut unified_account = None;
        if self.unified {
            let account = match self.verify_unified_account().await {
                Ok(account) => account,
                Err(reason) => return Ok(self.fail(reason)),
            };
            if let Err(changed) = self.input.unchanged() {
                return Ok(*changed);
            }
            if self.remembered.as_ref().is_some_and(|remembered| *remembered != account) {
                return Ok(self.fail("auth_changed"));
            }
            if let Some(cached) = self.cached.take() {
                if self.remembered.is_none() {
                    return Ok(self.fail("scope_unverifiable"));
                }
                if input.memory.retry_pending.replace(false) && !self.fresh(&cached) {
                    input.cache.invalidate();
                    return Ok(input.cache.failure(&input.scope, "not_loaded"));
                }
                return Ok(cached);
            }
            unified_account = Some(account);
        }

        let usage = self.runner.run(args, true).await;
        if usage.login_required {
            return Ok(self.fail(if !usage.did_close || !usage.did_stop { "native_error" } else { "login_required" }));
        }
        if self.abort.is_aborted() {
            return Ok(self.fail(self.ended()));
        }
        if !usage.did_close || !usage.did_stop {
            return Ok(self.fail("native_error"));
        }
        if usage.error_code.as_deref() == Some("ENOENT") {
            return Ok(self.fail("cli_unavailable"));
        }
        if usage.overflow {
            return Ok(self.fail("invalid_response"));
        }
        if usage.code != Some(0) {
            let reason = match &usage.stderr {
                text if asks_for_login(text) => "login_required",
                text if is_rate_limited(text) => "rate_limited",
                _ => "native_error",
            };
            return Ok(self.fail(reason));
        }
        if let Err(changed) = self.input.unchanged() {
            return Ok(*changed);
        }

        let Ok(parsed) = json::parse(&usage.stdout) else { return Ok(self.fail("invalid_response")) };
        let snapshot = match parse_antigravity_quota(Some(&parsed), (input.now)()) {
            Ok(snapshot) => snapshot,
            Err(error) => return quota_read_reason(&error).map(|reason| self.fail(reason)).ok_or(error),
        };
        let Some(account) = unified_account else { return Ok(self.publish(snapshot).await) };
        match self.verify_unified_account().await {
            Ok(confirmed) if confirmed == account => {}
            Ok(_) => return Ok(self.fail("auth_changed")),
            Err(reason) => return Ok(self.fail(reason)),
        }
        let result = self.publish(snapshot).await;
        if result.snapshot.str_prop("observedAt").is_some() {
            input.memory.retry_pending.set(false);
            *input.memory.unified_account.borrow_mut() = Some((result.revision.clone(), account));
        }
        Ok(result)
    }
}

async fn read(input: AntigravityQuotaRead) -> Res<QuotaResult> {
    let unified = input.scope.antigravity_unified;
    let mut timeout_ms = input.options.timeout_ms.unwrap_or(ENGINE_QUOTA_REFRESH_MS).clamp(1, ENGINE_QUOTA_REFRESH_MS);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    // A retry shares its budget with any cleanup still in progress. Never
    // start two helpers or use the scope captured before a login change.
    let closing = input.memory.closing.borrow().clone();
    if let Some(closing) = closing.filter(|job| !job.is_settled()) {
        // A different login may be observed only by a waiting caller. Forget
        // the old proof immediately, even if this caller then goes away.
        if input.memory.unified_account.borrow().as_ref().is_some_and(|(revision, _)| *revision != input.scope.revision) {
            input.cache.invalidate();
            input.memory.unified_account.take();
            input.memory.retry_pending.set(false);
        }
        if let Err(changed) = input.unchanged() {
            return Ok(*changed);
        }
        let wait = tokio::time::timeout_at(deadline, closing);
        if let Some(signal) = &input.options.signal {
            tokio::select! {
                biased;
                _ = signal.cancelled() => {
                    return Ok(match input.unchanged() {
                        Ok(scope) => input.cache.failure(&scope, "cancelled"),
                        Err(changed) => *changed,
                    });
                }
                _ = wait => {}
            }
        } else {
            let _ = wait.await;
        }
        let after = match input.unchanged() {
            Ok(after) => after,
            Err(changed) => return Ok(*changed),
        };
        timeout_ms = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
        if timeout_ms == 0 {
            return Ok(input.cache.failure(&after, "timeout"));
        }
    }
    let cached = input.cache.response(&input.scope, &input.options);
    if let Some(cached) = cached.as_ref().filter(|cached| !unified || cached.snapshot.str_prop("observedAt").is_none()) {
        return Ok(cached.clone());
    }
    let Some(owned) = input.cache.begin_owned_read() else {
        return Ok(input.cache.failure(&input.scope, if unified { "scope_unverifiable" } else { "timeout" }));
    };
    let abort: AbortController = owned.abort().clone();
    let timed_out = Rc::new(Cell::new(false));

    let cancel = abort.clone();
    let _cancelled = input.options.signal.as_ref().map(|signal| signal.on_abort(move |_| cancel.abort()));
    let (expire, expired) = (abort.clone(), timed_out.clone());
    let _timer = timer::set_timeout(timeout_ms, move || {
        expired.set(true);
        expire.abort();
    });

    let previous = input.memory.unified_account.borrow().clone();
    let remembered = previous.filter(|(revision, _)| unified && *revision == input.scope.revision).map(|(_, fingerprint)| fingerprint);
    let runner =
        Runner { executable: input.executable.clone(), cwd: input.cwd.clone(), env: input.env.clone(), spawn: input.spawn.clone(), signal: abort.signal() };
    let input = Rc::new(input);
    let read = Read { abort: abort.signal(), timed_out: timed_out.clone(), unified, remembered, cached, runner, deadline, input: input.clone() };
    if input.options.refresh || read.remembered.is_none() {
        return read.read(timeout_ms).await;
    }

    // The Hub's reply margin is shorter than the process-close allowance.
    // Send an empty timeout at the deadline but retain ownership until exit.
    let signal = read.abort.clone();
    let reading = Promise::start(async move {
        let _owned = owned;
        read.read(timeout_ms).await
    });
    tokio::select! {
        biased;
        result = reading.clone() => result,
        _ = signal.cancelled() => {
            if !timed_out.get() {
                return reading.await;
            }
            input.memory.closing.replace(Some(reading));
            Ok(match input.unchanged() {
                Ok(after) => input.cache.failure(&after, "timeout"),
                Err(changed) => *changed,
            })
        }
    }
}
