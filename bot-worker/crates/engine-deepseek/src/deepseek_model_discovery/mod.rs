//! `src/runtime/deepseek-model-discovery.ts`: asking the installed Harness for
//! its models, and sharing the answer.
//!
//! `read` is one such read, `home` the private directory it runs in.
mod home;
mod read;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use indexmap::IndexMap;
use tb_config::cli_model_discovery::model_discovery_enabled;
use tb_config::deepseek_config_source::{DEEPSEEK_DESKTOP_SOURCE_ERROR, DeepSeekConfigSource, resolve_deep_seek_config_home};
use tb_config::deepseek_models::{CatalogStatus, DeepSeekCatalogFailure, DeepSeekModelCatalog};
use tb_config::model_sources::{DeepSeekCatalogQuery, StillCurrent};
use tb_engine_kit::deepseek_executable::resolve_deepseek_executable;
use tb_engine_kit::engine_process::executable_signature;
use tb_engine_kit::{Env, Platform};
use tb_js::json::stringify;
use tb_js::{Deferred, Promise, Res, Value, blocking, fs, hash, json, path};
pub use tb_protocol::deepseek_catalog_timing::DEEPSEEK_CATALOG_REFRESH_DEADLINE_MS;
use tb_protocol::deepseek_catalog_timing::{DEEPSEEK_CATALOG_PREPARATION_MS, DEEPSEEK_CATALOG_QUERY_MS};

use crate::disk::Done;
use home::CONFIG_FILES;
pub use home::{read_deep_seek_catalog_config, shared_packages_signature};
use read::{CatalogRead, read_catalog};

// Background and legacy reads keep the short budget.
pub const DEEPSEEK_CATALOG_PASSIVE_DEADLINE_MS: u64 = 7_000;
// A replacing read first waits this long for the previous child to exit and its private home to go.
const RECLAIM_WAIT_MS: u64 = 3_000;

fn unavailable() -> DeepSeekModelCatalog {
    DeepSeekModelCatalog::unavailable(None)
}

fn timed_out() -> DeepSeekModelCatalog {
    DeepSeekModelCatalog::unavailable(Some(DeepSeekCatalogFailure::Timeout))
}

/// `Date.now()`
#[cfg(not(test))]
pub(crate) fn now() -> i64 {
    tb_js::time::now_ms()
}
#[cfg(test)]
thread_local!(pub(crate) static CLOCK_AHEAD: Cell<i64> = const { Cell::new(0) });
#[cfg(test)]
pub(crate) fn now() -> i64 {
    tb_js::time::now_ms() + CLOCK_AHEAD.get()
}

#[derive(Clone)]
struct Verified {
    fingerprint: String,
    expires: i64,
}

struct Entry {
    query_budget: u64,
    answer: Deferred<DeepSeekModelCatalog>,
    answered: Cell<bool>,
    status: Cell<Option<CatalogStatus>>,
    expires: Cell<i64>,
    verified: RefCell<Option<Verified>>,
    /// Settled once the child of this read is gone and its home is clean.
    reclaimed: Deferred<()>,
}

thread_local! {
    static CACHE: RefCell<IndexMap<String, Rc<Entry>>> = RefCell::default();
}

fn cached(key: &str) -> Option<Rc<Entry>> {
    CACHE.with_borrow(|cache| cache.get(key).cloned())
}

#[derive(Clone, Default)]
pub struct DeepSeekDiscoveryTiming {
    pub source: Option<DeepSeekConfigSource>,
    /// Bind a prepared settings read to this exact CLI, profile and catalog contents.
    pub on_read: Option<Rc<dyn Fn(StillCurrent)>>,
    /// A short in-flight probe may be retried once, without escalating background reads.
    pub interactive: bool,
    /// Hub freshness owns settled results while ongoing reads are shared.
    pub reread: bool,
    pub deadline_ms: Option<u64>,
    pub refresh_deadline_ms: Option<u64>,
    pub reclaim_wait_ms: Option<u64>,
    /// When set, lock and profile preparation have a separate deadline before the CLI query starts.
    pub preparation_deadline_ms: Option<u64>,
    /// A persistent private home for catalog reads, shared by every process of one Host and used one read at a
    /// time. Its profile mirror is kept between reads, so an unchanged shared profile is not copied again.
    /// Without it each read copies the profile into a new temporary home, as before.
    pub catalog_home: Option<String>,
}

pub fn deep_seek_interactive_catalog_timing(platform: Platform) -> DeepSeekDiscoveryTiming {
    let query_timing = DeepSeekDiscoveryTiming {
        deadline_ms: Some(DEEPSEEK_CATALOG_QUERY_MS),
        refresh_deadline_ms: Some(DEEPSEEK_CATALOG_QUERY_MS),
        ..DeepSeekDiscoveryTiming::default()
    };
    if platform != Platform::Win32 {
        return query_timing;
    }
    DeepSeekDiscoveryTiming {
        preparation_deadline_ms: Some(DEEPSEEK_CATALOG_PREPARATION_MS),
        reclaim_wait_ms: Some(DEEPSEEK_CATALOG_PREPARATION_MS),
        ..query_timing
    }
}

/// What a read depends on.
#[derive(Clone)]
struct Context {
    key: String,
    home: String,
    source: DeepSeekConfigSource,
    executable: String,
    catalog_home: Option<String>,
}

async fn context(env: &Env, cwd: Option<&str>, source: DeepSeekConfigSource, catalog_home: Option<&str>) -> Res<Context> {
    let home = resolve_deep_seek_config_home(env, source).await?;
    let executable = resolve_deepseek_executable(env, Platform::current());
    let catalog_home = catalog_home.filter(|home| !home.is_empty()).map(|catalog_home| match source {
        DeepSeekConfigSource::Desktop => path::join(&[catalog_home, "desktop", &hash::sha256_hex(&home)[..16]]),
        DeepSeekConfigSource::Web => catalog_home.to_owned(),
    });
    let (files_home, program, files_env) = (home.clone(), executable.clone(), env.clone());
    let work = move || {
        let profile = ["cordis.patch.yml", "package.json"].map(|name| format!("profiles/{}/{name}", source.as_str()));
        let names = CONFIG_FILES.iter().map(|name| (*name).to_owned()).chain(profile);
        let signatures: Done<Vec<Value>> = names.map(|name| home::config_signature(&files_home, &name)).collect();
        signatures.map(|signatures| json!([executable_signature(&program, &files_env), signatures]))
    };
    let signatures = blocking(work).await??;
    let variables: Vec<Value> = env.iter().map(|(name, value)| json!([name, value])).collect();
    let key = hash::sha256_hex(stringify(&json!([signatures, source.as_str(), home, variables, cwd, catalog_home])));
    Ok(Context { key, home, source, executable, catalog_home })
}

/// Hands out a read, telling the caller how to check it later.
fn select(entry: &Rc<Entry>, context: &Context, env: &Env, cwd: Option<&str>, timing: &DeepSeekDiscoveryTiming) -> Promise<DeepSeekModelCatalog> {
    if let Some(on_read) = &timing.on_read {
        let (entry, key, source) = (entry.clone(), context.key.clone(), context.source);
        let (env, cwd, catalog_home) = (env.clone(), cwd.map(str::to_owned), timing.catalog_home.clone());
        on_read(Rc::new(move || {
            let (entry, key) = (entry.clone(), key.clone());
            let (env, cwd, catalog_home) = (env.clone(), cwd.clone(), catalog_home.clone());
            Box::pin(async move {
                if self::context(&env, cwd.as_deref(), source, catalog_home.as_deref()).await?.key != key {
                    return Ok(false);
                }
                let latest = cached(&key).and_then(|latest| latest.verified.borrow().clone());
                // A concurrent refresh may replace the cache entry without changing
                // any model or capability. Never wait for a probe inside a write.
                let verified = entry.verified.borrow();
                let fingerprint = verified.as_ref().map(|verified| &verified.fingerprint);
                Ok(latest.is_some_and(|latest| fingerprint == Some(&latest.fingerprint) && latest.expires > now()))
            })
        }));
    }
    entry.answer.promise()
}

/// Catalog reads use the same selected CLI, source profile and environment as
/// native turns, but a disposable private home. No session/create, prompt,
/// model selection or settings write is sent. Shared credentials are copied,
/// never linked, because even CLI boot/migration must not write through them.
pub async fn discover_deep_seek_models(env: &Env, cwd: Option<&str>, fresh: bool, timing: DeepSeekDiscoveryTiming) -> DeepSeekModelCatalog {
    if !model_discovery_enabled(env) {
        return unavailable();
    }
    discover(env, cwd, fresh, timing)
        .await
        .unwrap_or_else(|error| DeepSeekModelCatalog { source_unavailable: error.is(DEEPSEEK_DESKTOP_SOURCE_ERROR), ..unavailable() })
}

async fn discover(env: &Env, cwd: Option<&str>, mut fresh: bool, mut timing: DeepSeekDiscoveryTiming) -> Res<DeepSeekModelCatalog> {
    loop {
        let context = context(env, cwd, timing.source.unwrap_or_default(), timing.catalog_home.as_deref()).await?;
        let key = context.key.clone();
        let current = cached(&key);
        // One read per configuration at a time: a read that has not answered yet is joined, refreshes included.
        if let Some(current) = current.as_ref().filter(|current| !current.answered.get()) {
            let result = select(current, &context, env, cwd, &timing).await?;
            // A picker joining a short background probe can retry its timeout once.
            let short = timing.deadline_ms.unwrap_or(0) > current.query_budget;
            if !timing.interactive || result.failure_reason != Some(DeepSeekCatalogFailure::Timeout) || !short {
                return Ok(result);
            }
            fresh = cached(&key).is_some_and(|latest| Rc::ptr_eq(&latest, current));
            (timing.reread, timing.interactive) = (false, false);
            timing.preparation_deadline_ms = timing.preparation_deadline_ms.or(timing.deadline_ms.filter(|_| context.catalog_home.is_some()));
            continue;
        }
        return start(env, cwd, fresh, timing, context, current).await;
    }
}

async fn start(
    env: &Env,
    cwd: Option<&str>,
    fresh: bool,
    timing: DeepSeekDiscoveryTiming,
    context: Context,
    current: Option<Rc<Entry>>,
) -> Res<DeepSeekModelCatalog> {
    // A passive read may reuse a recent answer. An explicit refresh never does, and a failure is never
    // reused: the next read (typically the user's "reload") is a real, new read.
    let failed = current.as_ref().is_some_and(|current| current.status.get() == Some(CatalogStatus::Unavailable));
    // Do not hand out a nearly expired entry for a two-step settings
    // operation. Renew outside the Bot lock rather than extending its TTL.
    let headroom = if timing.on_read.is_some() { 1_000 } else { 0 };
    if let Some(current) = current.as_ref().filter(|current| !fresh && !timing.reread && !failed && current.expires.get() > now() + headroom) {
        return select(current, &context, env, cwd, &timing).await;
    }
    if current.is_none() && CACHE.with_borrow(IndexMap::len) >= 16 {
        let old = CACHE.with_borrow_mut(|cache| {
            let index = cache.values().position(|entry| entry.answered.get() && entry.reclaimed.is_settled())?;
            cache.shift_remove_index(index)
        });
        if old.is_none() {
            return Ok(unavailable());
        }
    }
    let query_budget = if fresh || failed {
        timing.refresh_deadline_ms.unwrap_or(DEEPSEEK_CATALOG_REFRESH_DEADLINE_MS)
    } else {
        timing.deadline_ms.unwrap_or(DEEPSEEK_CATALOG_PASSIVE_DEADLINE_MS)
    };
    // Separate contention for the shared mirror from a user's query. A second
    // Bot must still have its full CLI budget after the first releases the lock.
    let separate = timing.preparation_deadline_ms.is_some() || (context.catalog_home.is_some() && timing.interactive);
    let deadline = now() + timing.preparation_deadline_ms.unwrap_or(query_budget) as i64;
    let entry = Rc::new(Entry {
        query_budget,
        answer: Deferred::new(),
        answered: Cell::new(false),
        status: Cell::new(None),
        expires: Cell::new(0),
        verified: RefCell::new(current.as_ref().and_then(|current| current.verified.borrow().clone())),
        reclaimed: Deferred::new(),
    });
    CACHE.with_borrow_mut(|cache| cache.insert(context.key.clone(), entry.clone()));
    let read = CatalogRead {
        executable: context.executable.clone(),
        shared_home: context.home.clone(),
        source: context.source,
        env: env.clone(),
        cwd: cwd.map(str::to_owned),
        preparation_deadline: deadline,
        catalog_home: context.catalog_home.clone(),
        query_budget: separate.then_some(query_budget),
    };
    let reclaim_wait_ms = timing.reclaim_wait_ms.unwrap_or(RECLAIM_WAIT_MS) as i64;
    let reading = entry.clone();
    tb_js::spawn(async move {
        let result = match current {
            // Never overlap a replaced read's child or private home. If it does not finish exiting within the
            // bounded wait, answer unavailable without starting another; this entry is reclaimed with it.
            Some(old) if !settled_within(old.reclaimed.promise(), reclaim_wait_ms.min(deadline - now())).await => {
                let reclaimed = reading.reclaimed.clone();
                tb_js::spawn(async move {
                    let _ = old.reclaimed.promise().await;
                    reclaimed.resolve(());
                });
                timed_out()
            }
            _ => read_catalog(read, reading.reclaimed.clone()).await,
        };
        let ready = result.status == CatalogStatus::Ready;
        reading.answered.set(true);
        reading.status.set(Some(result.status));
        reading.expires.set(now() + if ready { 30_000 } else { 1_000 });
        let verified = ready.then(|| Verified { fingerprint: format!("{result:?}"), expires: reading.expires.get() });
        reading.verified.replace(verified);
        reading.answer.resolve(result);
    });
    select(&entry, &context, env, cwd, &timing).await
}

async fn settled_within(promise: Promise<()>, ms: i64) -> bool {
    promise.is_settled() || tokio::time::timeout(Duration::from_millis(ms.max(0) as u64), promise).await.is_ok()
}

#[cfg(test)]
pub(crate) fn reset_deep_seek_model_discovery_for_test() {
    CACHE.with_borrow_mut(IndexMap::clear);
    home::SWEPT.set(false);
}

/// `discoverDeepSeekModels` as the settings call it
/// (`tb_config::model_sources::DeepSeekCatalogReader`). Never fails: a list
/// that cannot be read is an unavailable one.
pub async fn read_deep_seek_catalog(query: DeepSeekCatalogQuery) -> Res<DeepSeekModelCatalog> {
    let timing = if query.interactive { deep_seek_interactive_catalog_timing(Platform::current()) } else { DeepSeekDiscoveryTiming::default() };
    let timing = DeepSeekDiscoveryTiming {
        interactive: query.interactive,
        on_read: query.on_read,
        catalog_home: query.catalog_home,
        source: query.source,
        reread: query.reread,
        ..timing
    };
    Ok(discover_deep_seek_models(&query.env, query.cwd.as_deref(), query.fresh, timing).await)
}

async fn is_there(file: &str) -> bool {
    fs::stat(file).await.is_ok()
}
