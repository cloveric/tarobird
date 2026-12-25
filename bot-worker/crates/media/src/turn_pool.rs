//! A limit on simultaneous turns that every process sharing the file obeys.
use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;

use tb_js::fs::{self, Flag};
use tb_js::hash::uuid;
use tb_js::json::{self, ValueExt, assign, safe_integer};
use tb_js::promise::LocalFuture;
use tb_js::timer::set_interval;
use tb_js::{AbortSignal, JsError, Map, Res, Snapshot, Value, bail, obj, path, time};

use crate::files_io::{OpenError, open_no_follow, read_file, stat_file};
use crate::telemetry::{TelemetryAdapter, TelemetryTags};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::os;

#[derive(Clone, Debug, PartialEq)]
pub struct TurnPoolWaitEvent {
    pub waited_ms: i64,
    pub active_count: usize,
    pub max_active: usize,
}

impl TurnPoolWaitEvent {
    pub const REASON: &'static str = "turn_pool";
}

pub type OnPoolWait = Rc<dyn Fn(TurnPoolWaitEvent) -> LocalFuture<'static, Res>>;

/// Goes into the lease and the metric tags; empty text counts as absent.
#[derive(Clone, Debug, Default)]
pub struct TurnPoolMetadata {
    pub channel: Option<String>,
    pub instance_name: Option<String>,
    pub conversation_key: Option<String>,
    pub session_id: Option<String>,
}

impl TurnPoolMetadata {
    fn fields(&self) -> Map<String, Value> {
        let text = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
        let fields = obj! {
            "channel" ?: text(&self.channel),
            "instanceName" ?: text(&self.instance_name),
            "conversationKey" ?: text(&self.conversation_key),
            "sessionId" ?: text(&self.session_id),
        };
        fields.as_object().cloned().unwrap_or_default()
    }
}

#[derive(Clone, Default)]
pub struct TurnPoolRunOptions {
    pub signal: Option<AbortSignal>,
    pub wait_notify_after_ms: Option<i64>,
    /// Called at most once. Its failure ends the run.
    pub on_wait: Option<OnPoolWait>,
    pub metadata: TurnPoolMetadata,
}

#[derive(Clone, Default)]
pub struct FileTurnPoolOptions {
    pub max_active: f64,
    pub pool_path: Option<String>,
    pub stale_lease_ms: Option<i64>,
    pub poll_interval_ms: Option<u64>,
    pub heartbeat_interval_ms: Option<u64>,
    pub telemetry: Option<Rc<dyn TelemetryAdapter>>,
    pub telemetry_tags: TelemetryTags,
}

const DEFAULT_STALE_LEASE_MS: i64 = 2 * 60 * 60 * 1000;
const DEFAULT_POLL_INTERVAL_MS: u64 = 250;
/// Refreshes a held lease well within `DEFAULT_STALE_LEASE_MS`, so a long turn
/// is never mistaken for an abandoned one and evicted.
const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 60 * 1000;

pub fn resolve_default_turn_pool_path() -> String {
    path::join(&[&path::tmp(), "tarocub-turn-pool", "turns.json"])
}

pub const TURN_POOL_STATE_INVALID: &str = "turn_pool_state_invalid";
pub const TURN_POOL_LOCATION_UNSAFE: &str = "turn_pool_location_unsafe";

/// The shared pool cannot be used safely. Pooled turns fail closed: an unread
/// or untrusted file could hide live leases and admit past the limit. The file
/// is never rewritten or removed here, so it stays available as evidence.
fn state_error(code: &'static str, target: &str, detail: &str) -> JsError {
    let message = if code == TURN_POOL_STATE_INVALID {
        format!(
            "{code}: turn pool state {target} is unreadable ({detail}); active leases cannot be counted, so pooled turns are refused and the file is left unchanged. \
             Recover: stop every service that shares this pool (TAROCUB_MAX_CONCURRENT_TURNS with the same TAROCUB_TURN_POOL_PATH or default path), \
             move the file aside (for example to {target}.corrupt), then start the services again."
        )
    } else {
        format!(
            "{code}: turn pool path {target} is unsafe ({detail}); pooled turns are refused. \
             Recover: stop every service that shares this pool, inspect and remove the unsafe path or set one private TAROCUB_TURN_POOL_PATH for all of them, then start them again. \
             Do not move only some services: separate pools would each admit the full limit."
        )
    };
    JsError::class(&["TurnPoolStateError"], message).with_code(code).with("targetPath", target)
}

struct Inner {
    max_active: usize,
    pool_path: String,
    /// The default path lives in the system's temporary folder, which all users
    /// share on Linux. Its directory must be a private, real directory.
    require_private_directory: bool,
    stale_lease_ms: i64,
    poll_interval_ms: u64,
    heartbeat_interval_ms: u64,
    telemetry: Option<Rc<dyn TelemetryAdapter>>,
    telemetry_tags: TelemetryTags,
}

/// Cheap to clone; every clone is the same pool.
#[derive(Clone)]
pub struct FileTurnPool(Rc<Inner>);

/// What must happen however a pooled run ends.
struct Cleanup {
    pool: FileTurnPool,
    lease_id: String,
    metadata: TurnPoolMetadata,
    acquired: Cell<bool>,
    waiting: Cell<bool>,
}

impl Cleanup {
    async fn finish(pool: FileTurnPool, lease_id: String, metadata: TurnPoolMetadata, acquired: bool, waiting: bool) {
        if acquired {
            if let Ok(active) = pool.release(&lease_id).await {
                pool.record("pool_active", active, &metadata).await;
            }
        } else if waiting {
            // Stopped while still queued: clear the gauge, otherwise the
            // dashboard shows a phantom waiter forever.
            pool.record("pool_waiting", 0, &metadata).await;
        }
    }

    async fn run(self) {
        let (acquired, waiting) = (self.acquired.replace(false), self.waiting.replace(false));
        Self::finish(self.pool.clone(), self.lease_id.clone(), self.metadata.clone(), acquired, waiting).await;
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.acquired.get() || self.waiting.get() {
            let work = Self::finish(self.pool.clone(), self.lease_id.clone(), self.metadata.clone(), self.acquired.get(), self.waiting.get());
            tokio::task::spawn_local(Snapshot::current().bind(work));
        }
    }
}

fn throw_if_aborted(signal: Option<&AbortSignal>) -> Res {
    if signal.is_some_and(AbortSignal::is_aborted) {
        bail!("turn pool wait aborted");
    }
    Ok(())
}

impl FileTurnPool {
    pub fn new(options: FileTurnPoolOptions) -> Self {
        Self(Rc::new(Inner {
            // A NaN limit admits nothing past `activeCount < NaN` in the
            // original; `as` turns it into 0, which means no limit. The only
            // caller passes a checked positive integer.
            max_active: options.max_active.floor().max(0.0) as usize,
            require_private_directory: options.pool_path.is_none(),
            pool_path: options.pool_path.unwrap_or_else(resolve_default_turn_pool_path),
            stale_lease_ms: options.stale_lease_ms.unwrap_or(DEFAULT_STALE_LEASE_MS),
            poll_interval_ms: options.poll_interval_ms.unwrap_or(DEFAULT_POLL_INTERVAL_MS),
            heartbeat_interval_ms: options.heartbeat_interval_ms.unwrap_or(DEFAULT_HEARTBEAT_INTERVAL_MS),
            telemetry: options.telemetry,
            telemetry_tags: options.telemetry_tags,
        }))
    }

    pub async fn run<T>(&self, task: impl Future<Output = Res<T>>, options: TurnPoolRunOptions) -> Res<T> {
        if self.0.max_active == 0 {
            return task.await;
        }
        let lease_id = format!("{}-{}-{}", os::pid(), time::now_ms(), uuid());
        let cleanup = Cleanup {
            pool: self.clone(),
            lease_id: lease_id.clone(),
            metadata: options.metadata.clone(),
            acquired: Cell::new(false),
            waiting: Cell::new(false),
        };
        let result = async {
            self.wait_for_lease(&cleanup, &options).await?;
            let (pool, id) = (self.clone(), lease_id.clone());
            let _heartbeat = set_interval(self.0.heartbeat_interval_ms, move || {
                let (pool, id) = (pool.clone(), id.clone());
                tb_js::promise::spawn_quiet(async move { pool.renew_lease(id).await });
            });
            task.await
        }
        .await;
        cleanup.run().await;
        result
    }

    async fn wait_for_lease(&self, cleanup: &Cleanup, options: &TurnPoolRunOptions) -> Res {
        let started = time::now_ms();
        let mut notified = false;
        loop {
            throw_if_aborted(options.signal.as_ref())?;
            let active_count = self.try_acquire(&cleanup.lease_id, &options.metadata).await?;
            if active_count < self.0.max_active {
                cleanup.acquired.set(true);
                self.record("pool_active", active_count + 1, &options.metadata).await;
                self.record("pool_waiting", 0, &options.metadata).await;
                return Ok(());
            }
            if !cleanup.waiting.replace(true) {
                self.record("pool_active", active_count, &options.metadata).await;
                self.record("pool_waiting", 1, &options.metadata).await;
            }
            let waited_ms = (time::now_ms() - started).max(0);
            if let Some(on_wait) = options.on_wait.as_ref().filter(|_| !notified && waited_ms >= options.wait_notify_after_ms.unwrap_or(0)) {
                notified = true;
                on_wait(TurnPoolWaitEvent { waited_ms, active_count, max_active: self.0.max_active }).await?;
            }
            match &options.signal {
                Some(signal) => tokio::select! {
                    biased;
                    _ = signal.cancelled() => bail!("turn pool wait aborted"),
                    () = time::sleep(self.0.poll_interval_ms) => {}
                },
                None => time::sleep(self.0.poll_interval_ms).await,
            }
        }
    }

    async fn locked<T: 'static, Fut: Future<Output = Res<T>> + 'static>(&self, task: impl FnOnce(FileTurnPool) -> Fut + 'static) -> Res<T> {
        self.prepare_pool_directory().await?;
        let pool = self.clone();
        with_file_mutex(&self.0.pool_path, move || task(pool), FileMutexOptions::default()).await
    }

    async fn renew_lease(&self, lease_id: String) -> Res {
        self.locked(move |pool| async move {
            let mut leases = pool.read_state().await?;
            let mut changed = false;
            for lease in leases.iter_mut().filter_map(Value::as_object_mut) {
                if lease.get("id").and_then(Value::as_str) == Some(&lease_id) {
                    changed = true;
                    lease.insert("updatedAt".into(), time::now_iso().into());
                }
            }
            if changed { pool.write_state(leases).await } else { Ok(()) }
        })
        .await
    }

    async fn try_acquire(&self, lease_id: &str, metadata: &TurnPoolMetadata) -> Res<usize> {
        let (lease_id, metadata) = (lease_id.to_owned(), metadata.fields());
        self.locked(move |pool| async move {
            let mut leases = Vec::new();
            for lease in pool.read_state().await? {
                if pool.is_lease_alive(&lease)? {
                    leases.push(lease);
                }
            }
            let active_count = leases.len();
            if active_count < pool.0.max_active {
                let now = time::now_iso();
                leases.push(obj! { "id": lease_id, "pid": os::pid(), "acquiredAt": now, "updatedAt": now, ..metadata });
            }
            pool.write_state(leases).await?;
            Ok(active_count)
        })
        .await
    }

    async fn release(&self, lease_id: &str) -> Res<usize> {
        let lease_id = lease_id.to_owned();
        self.locked(move |pool| async move {
            let mut leases = pool.read_state().await?;
            leases.retain(|lease| lease.str_prop("id") != Some(&lease_id));
            let active_count = leases.len();
            pool.write_state(leases).await?;
            Ok(active_count)
        })
        .await
    }

    async fn record(&self, name: &str, value: usize, metadata: &TurnPoolMetadata) {
        if let Some(telemetry) = &self.0.telemetry {
            let mut tags = self.0.telemetry_tags.clone();
            assign(&mut tags, &metadata.fields());
            let _ = telemetry.record_metric(name, value as f64, tags).await;
        }
    }

    /// Runs before the file mutex, whose lock directory lives beside the pool.
    async fn prepare_pool_directory(&self) -> Res {
        let directory = path::dirname(&self.0.pool_path);
        let private = self.0.require_private_directory;
        if let Err(error) = fs::mkdir_all(&directory, Some(0o700)).await
            && (!private || !matches!(error.code(), Some("EEXIST" | "ENOTDIR")))
        {
            return Err(error);
        }
        if !private {
            return Ok(());
        }
        let stats = fs::lstat(&directory).await?;
        if stats.is_symlink || !stats.is_dir {
            return Err(state_error(TURN_POOL_LOCATION_UNSAFE, &directory, "not a real directory"));
        }
        if let Some(uid) = os::uid() {
            if stats.uid != uid {
                return Err(state_error(TURN_POOL_LOCATION_UNSAFE, &directory, &format!("owned by uid {}, expected {uid}", stats.uid)));
            }
            if stats.mode & 0o022 != 0 {
                return Err(state_error(TURN_POOL_LOCATION_UNSAFE, &directory, &format!("writable by other users (mode {:o})", stats.mode & 0o777)));
            }
        }
        Ok(())
    }

    /// The leases, with every field another version may have written.
    async fn read_state(&self) -> Res<Vec<Value>> {
        let pool_path = &self.0.pool_path;
        let unsafe_location = |detail: &str| state_error(TURN_POOL_LOCATION_UNSAFE, pool_path, detail);
        let mut file = match open_no_follow(pool_path) {
            Ok(file) => file,
            Err(OpenError::SymbolicLink(error)) => return Err(unsafe_location("symbolic link").with_cause(error)),
            Err(OpenError::Other(error)) if error.has_code("ENOENT") => return Ok(Vec::new()),
            Err(OpenError::Other(error)) => return Err(error),
        };
        let stats = stat_file(&file)?;
        if !stats.is_file {
            return Err(unsafe_location("not a regular file"));
        }
        if let Some(uid) = os::uid().filter(|uid| stats.uid != *uid) {
            return Err(unsafe_location(&format!("owned by uid {}, expected {uid}", stats.uid)));
        }
        let raw = String::from_utf8_lossy(&read_file(&mut file)?).into_owned();
        let invalid = |detail: &str| state_error(TURN_POOL_STATE_INVALID, pool_path, detail);
        let mut parsed = json::parse(&raw).map_err(|error| invalid("invalid JSON").with_cause(error))?;
        let Some(Value::Array(leases)) = parsed.as_object_mut().and_then(|root| root.get_mut("leases")).map(Value::take) else {
            return Err(invalid("root must be an object with a leases array"));
        };
        if let Some(index) = leases.iter().position(|lease| !is_turn_pool_lease(lease)) {
            return Err(invalid(&format!("lease {index} is malformed")));
        }
        Ok(leases)
    }

    /// Readers only ever see the previous or the next complete state.
    async fn write_state(&self, leases: Vec<Value>) -> Res {
        let directory = path::dirname(&self.0.pool_path);
        fs::mkdir_all(&directory, Some(0o700)).await?;
        let temporary = path::join(&[&directory, &format!(".{}.{}.tmp", path::basename(&self.0.pool_path), uuid())]);
        let text = json::stringify_pretty(&obj! { "leases": leases }) + "\n";
        let written = async {
            fs::write(&temporary, text, Some(0o600), Flag::CreateNew).await?;
            fs::sync_file(&temporary).await?;
            fs::rename(&temporary, &self.0.pool_path).await
        }
        .await;
        if written.is_err() {
            let _ = fs::unlink(&temporary).await;
            return written;
        }
        // Best effort: the replacement is already complete and its bytes are
        // synced. Failing here would strand a lease this call just recorded.
        let _ = fs::sync_dir(&directory).await;
        Ok(())
    }

    fn is_lease_alive(&self, lease: &Value) -> Res<bool> {
        let updated = lease.str_prop("updatedAt").and_then(time::parse);
        if updated.is_none_or(|updated| time::now_ms() - updated > self.0.stale_lease_ms) {
            return Ok(false);
        }
        match os::probe(lease.i64_prop("pid").unwrap_or(0)) {
            Ok(()) => Ok(true),
            Err(error) if error.has_code("ESRCH") => Ok(false),
            Err(error) if error.has_code("EPERM") => Ok(true),
            Err(error) => Err(error),
        }
    }
}

/// Strict: silently dropping a malformed lease would under-count active turns.
fn is_turn_pool_lease(value: &Value) -> bool {
    let timestamp = |key: &str| value.str_prop(key).is_some_and(|text| time::parse(text).is_some());
    value.str_prop("id").is_some_and(|id| !id.is_empty())
        && value.prop("pid").and_then(safe_integer).is_some_and(|pid| pid > 0)
        && timestamp("acquiredAt")
        && timestamp("updatedAt")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Temp, local, until};
    use async_trait::async_trait;
    use std::cell::RefCell;
    use tb_js::{AbortController, Deferred, Promise, json};

    #[derive(Default)]
    struct Metrics(RefCell<Vec<String>>);

    #[async_trait(?Send)]
    impl TelemetryAdapter for Metrics {
        async fn record_metric(&self, name: &str, value: f64, tags: TelemetryTags) -> Res {
            let tag = |name: &str| tags.get(name).and_then(Value::as_str).unwrap_or("-").to_owned();
            self.0.borrow_mut().push(format!("{name}={value} {} {}", tag("channel"), tag("conversationKey")));
            Ok(())
        }
    }
    impl Metrics {
        fn has(&self, line: &str) -> bool {
            self.0.borrow().iter().any(|known| known == line)
        }
    }

    fn options(path: &str) -> FileTurnPoolOptions {
        FileTurnPoolOptions { max_active: 1.0, pool_path: Some(path.into()), poll_interval_ms: Some(5), ..FileTurnPoolOptions::default() }
    }
    fn key(name: &str) -> TurnPoolRunOptions {
        TurnPoolRunOptions {
            metadata: TurnPoolMetadata { conversation_key: Some(name.into()), ..TurnPoolMetadata::default() },
            ..TurnPoolRunOptions::default()
        }
    }
    fn start<T: Clone + 'static>(pool: &FileTurnPool, task: impl Future<Output = Res<T>> + 'static, options: TurnPoolRunOptions) -> Promise<T> {
        let pool = pool.clone();
        Promise::start(async move { pool.run(task, options).await })
    }
    fn lease() -> Value {
        let now = time::now_iso();
        json!({ "id": "held-elsewhere", "pid": os::pid(), "acquiredAt": now, "updatedAt": now, "channel": "lark", "instanceName": "other" })
    }
    fn stored(path: &str) -> Value {
        json::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
    }
    fn leftovers(temp: &Temp) -> usize {
        std::fs::read_dir(&temp.0).unwrap().filter(|entry| entry.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp")).count()
    }

    #[test]
    fn the_limit_holds_and_the_gauges_follow() {
        local(async {
            let (temp, metrics, gate) = (Temp::new(), Rc::new(Metrics::default()), Deferred::new());
            let tags = json!({ "channel": "gateway" }).as_object().cloned().unwrap();
            let pool = FileTurnPool::new(FileTurnPoolOptions { telemetry: Some(metrics.clone()), telemetry_tags: tags, ..options(&temp.path("pool.json")) });
            let first = start(&pool, gate.promise(), key("one"));
            until(|| metrics.has("pool_active=1 gateway one")).await;
            let second = start(&pool, async { Ok("second") }, key("two"));
            until(|| metrics.has("pool_waiting=1 gateway two")).await;

            let controller = AbortController::new();
            let third = start(&pool, async { Ok(()) }, TurnPoolRunOptions { signal: Some(controller.signal()), ..key("three") });
            until(|| metrics.has("pool_waiting=1 gateway three")).await;
            controller.abort();
            assert_eq!(third.await.unwrap_err().message(), "turn pool wait aborted");
            // Not left at one for ever.
            assert!(metrics.has("pool_waiting=0 gateway three"));

            gate.resolve("first");
            assert_eq!((first.await.unwrap(), second.await.unwrap()), ("first", "second"));
            assert!(metrics.has("pool_active=0 gateway two"));
            assert_eq!(stored(&temp.path("pool.json")), json!({ "leases": [] }));
        });
    }

    #[test]
    fn a_long_turn_keeps_its_lease_and_an_abandoned_one_expires() {
        local(async {
            let (temp, gate, ran) = (Temp::new(), Deferred::new(), Rc::new(Cell::new(false)));
            let quick = |heartbeat| {
                FileTurnPool::new(FileTurnPoolOptions { stale_lease_ms: Some(120), heartbeat_interval_ms: Some(heartbeat), ..options(&temp.path("pool.json")) })
            };
            let pool = quick(25);
            let first = start(&pool, gate.promise(), TurnPoolRunOptions::default());
            time::sleep(350).await;
            let seen = ran.clone();
            let second = start(
                &pool,
                async move {
                    seen.set(true);
                    Ok(())
                },
                TurnPoolRunOptions::default(),
            );
            time::sleep(80).await;
            assert!(!ran.get());
            gate.resolve(());
            first.await.unwrap();
            second.await.unwrap();

            let mut old = lease();
            old["updatedAt"] = "2026-01-01T00:00:00.000Z".into();
            // The process of this lease has ended; pids stay far below this.
            let mut dead = lease();
            dead["pid"] = json!(2_147_483_600);
            temp.write("pool.json", json::stringify(&json!({ "leases": [old, dead] })));
            assert_eq!(quick(1000).run(async { Ok(1) }, TurnPoolRunOptions::default()).await.unwrap(), 1);
        });
    }

    #[test]
    fn a_stopped_caller_gives_its_place_back() {
        local(async {
            let temp = Temp::new();
            let pool = FileTurnPool::new(options(&temp.path("pool.json")));
            {
                let run = pool.run(std::future::pending::<Res>(), TurnPoolRunOptions::default());
                assert!(tokio::time::timeout(std::time::Duration::from_millis(200), run).await.is_err());
            }
            assert_eq!(pool.run(async { Ok(1) }, TurnPoolRunOptions::default()).await.unwrap(), 1);
        });
    }

    #[test]
    fn an_unreadable_state_refuses_every_turn_and_stays_as_it_is() {
        local(async {
            let with = |change: &dyn Fn(&mut Value)| {
                let mut lease = lease();
                change(&mut lease);
                json::stringify(&json!({ "leases": [lease] }))
            };
            let damaged = [
                "{\n  \"leases\": [\n    {\n      \"id\": \"x".to_owned(),
                String::new(),
                json::stringify(&json!({ "leases": { "held": lease() } })),
                "{}".to_owned(),
                "null".to_owned(),
                with(&|lease| lease["pid"] = os::pid().to_string().into()),
                with(&|lease| lease["pid"] = json!(0)),
                with(&|lease| lease["pid"] = json!(1.5)),
                with(&|lease| lease["id"] = "".into()),
                with(&|lease| lease["updatedAt"] = "soon".into()),
            ];
            for contents in damaged {
                let temp = Temp::new();
                let path = temp.write("pool.json", &contents);
                let ran = Rc::new(Cell::new(false));
                let pool = FileTurnPool::new(FileTurnPoolOptions { max_active: 4.0, ..options(&path) });
                for _ in 0..2 {
                    let seen = ran.clone();
                    let error = pool
                        .run(
                            async move {
                                seen.set(true);
                                Ok(())
                            },
                            TurnPoolRunOptions::default(),
                        )
                        .await
                        .unwrap_err();
                    assert_eq!((error.name(), error.code()), ("TurnPoolStateError", Some(TURN_POOL_STATE_INVALID)));
                    assert_eq!(error.get_str("targetPath"), Some(path.clone()));
                    assert!(error.message().contains("stop every service that shares this pool"));
                }
                assert!(!ran.get() && leftovers(&temp) == 0);
                assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
            }
        });
    }

    #[test]
    fn leases_of_earlier_versions_count_and_waiting_is_reported_once() {
        local(async {
            let temp = Temp::new();
            let path = temp.write("pool.json", json::stringify_pretty(&json!({ "leases": [lease()] })) + "\n");
            let (controller, waits) = (AbortController::new(), Rc::<RefCell<Vec<TurnPoolWaitEvent>>>::default());
            let seen = waits.clone();
            let on_wait: OnPoolWait = Rc::new(move |event| {
                seen.borrow_mut().push(event);
                Box::pin(async { Ok(()) })
            });
            let wait = TurnPoolRunOptions { signal: Some(controller.signal()), on_wait: Some(on_wait), ..TurnPoolRunOptions::default() };
            let waiting = start(&FileTurnPool::new(options(&path)), async { Ok(()) }, wait);
            until(|| !waits.borrow().is_empty()).await;
            time::sleep(30).await;
            controller.abort();
            assert_eq!(waiting.await.unwrap_err().message(), "turn pool wait aborted");
            assert_eq!(waits.borrow().len(), 1);
            assert_eq!((waits.borrow()[0].active_count, waits.borrow()[0].max_active), (1, 1));
            assert_eq!(stored(&path)["leases"][0]["id"], "held-elsewhere");
        });
    }

    #[test]
    fn no_limit_means_no_file() {
        local(async {
            let temp = Temp::new();
            let pool = FileTurnPool::new(FileTurnPoolOptions { max_active: 0.9, ..options(&temp.path("pool.json")) });
            assert_eq!(pool.run(async { Ok(3) }, TurnPoolRunOptions::default()).await.unwrap(), 3);
            assert!(!std::path::Path::new(&temp.path("pool.json")).exists());
        });
    }

    #[cfg(unix)]
    mod unix {
        use super::*;
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

        fn mode(path: &str) -> u32 {
            std::fs::symlink_metadata(path).unwrap().mode() & 0o777
        }
        async fn refused(pool: &FileTurnPool, detail: &str) {
            let ran = Rc::new(Cell::new(false));
            let seen = ran.clone();
            let error = pool
                .run(
                    async move {
                        seen.set(true);
                        Ok(())
                    },
                    TurnPoolRunOptions::default(),
                )
                .await
                .unwrap_err();
            assert_eq!((error.name(), error.code(), ran.get()), ("TurnPoolStateError", Some(TURN_POOL_LOCATION_UNSAFE), false));
            assert!(error.message().contains(detail), "{}", error.message());
        }

        #[test]
        fn the_file_is_replaced_whole_and_private() {
            local(async {
                let temp = Temp::new();
                let path = temp.write("pool.json", "{\"leases\":[]}");
                let before = std::fs::metadata(&path).unwrap().ino();
                let file = path.clone();
                let (during, inode) = FileTurnPool::new(options(&path))
                    .run(async move { Ok((stored(&file), std::fs::metadata(&file).unwrap().ino())) }, key("lark:one"))
                    .await
                    .unwrap();
                let lease = &during["leases"][0];
                assert_eq!((lease["pid"].as_i64(), lease["conversationKey"].as_str()), (Some(os::pid()), Some("lark:one")));
                assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\n  \"leases\": []\n}\n");
                // The number of the first file may come back with the third.
                assert!(leftovers(&temp) == 0 && inode != before && std::fs::metadata(&path).unwrap().ino() != inode);
                assert_eq!(mode(&path), 0o600);
            });
        }

        #[test]
        fn links_and_pipes_are_refused_without_waiting() {
            local(async {
                let temp = Temp::new();
                let victim = temp.write("victim.json", "{\"important\":true}");
                symlink(&victim, temp.path("pool.json")).unwrap();
                refused(&FileTurnPool::new(options(&temp.path("pool.json"))), "symbolic link").await;
                assert_eq!(std::fs::read_to_string(&victim).unwrap(), "{\"important\":true}");
                assert!(std::process::Command::new("mkfifo").arg(temp.path("pipe.json")).status().unwrap().success());
                refused(&FileTurnPool::new(options(&temp.path("pipe.json"))), "not a regular file").await;
            });
        }

        /// The rules for the default place, tried in a folder of the test.
        #[test]
        fn the_default_folder_must_be_private_and_real() {
            local(async {
                let temp = Temp::new();
                let (folder, path) = (temp.path("tarocub-turn-pool"), temp.path("tarocub-turn-pool/turns.json"));
                let pool = || {
                    let FileTurnPool(inner) = FileTurnPool::new(options(&path));
                    FileTurnPool(Rc::new(Inner { require_private_directory: true, ..Rc::into_inner(inner).unwrap() }))
                };
                pool().run(async { Ok(()) }, TurnPoolRunOptions::default()).await.unwrap();
                assert_eq!((mode(&folder), mode(&path)), (0o700, 0o600));

                std::fs::remove_dir_all(&folder).unwrap();
                std::fs::create_dir(&folder).unwrap();
                std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o777)).unwrap();
                refused(&pool(), "writable by other users (mode 777)").await;
                assert_eq!((mode(&folder), std::fs::read_dir(&folder).unwrap().count()), (0o777, 0));

                std::fs::remove_dir(&folder).unwrap();
                std::fs::create_dir(temp.path("elsewhere")).unwrap();
                symlink(temp.path("elsewhere"), &folder).unwrap();
                refused(&pool(), "not a real directory").await;
                std::fs::remove_file(&folder).unwrap();
                temp.write("tarocub-turn-pool", "a file");
                refused(&pool(), "not a real directory").await;
            });
            assert!(resolve_default_turn_pool_path().replace('\\', "/").ends_with("/tarocub-turn-pool/turns.json"));
        }
    }
}
