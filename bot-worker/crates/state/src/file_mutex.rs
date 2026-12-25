//! A mutex between processes, held as a numbered ticket directory next to the
//! file it protects. The Hub, the CLI and a TypeScript worker take part in the
//! same queue, so ticket names, their contents and the order of file
//! operations are a protocol.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;

use futures_util::FutureExt;
use tb_js::abort::unless_aborted;
use tb_js::fs::{self, Flag, is_missing};
use tb_js::json::{Value, ValueExt, number_text, safe_integer};
use tb_js::promise::LocalFuture;
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, bail, re, warn};

use crate::files::{self, join};
use crate::os;
use crate::process_epoch::{EpochReader, ProcessEpoch, default_reader};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TicketOwner {
    pub pid: Option<i64>,
    pub host_hash: Option<String>,
    pub epoch: ProcessEpoch,
}

struct ObservedTicketEpoch {
    observed_at: f64,
    value: Promise<ProcessEpoch>,
}
type Epochs = RefCell<HashMap<String, ObservedTicketEpoch>>;

thread_local! {
    static IN_PROCESS_QUEUES: RefCell<HashMap<String, Promise<()>>> = RefCell::default();
    /// Only this process can know that it has finished with a ticket it still owns.
    static PENDING_RELEASES: RefCell<HashMap<String, String>> = RefCell::default();
}

const BOOT: &str = "^(?:linux|darwin):[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$";
const BIRTH: &str = r"^(?:win32|linux|darwin):\d{1,20}$";
const MACHINE: &str = "^win32:[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$";
const MANUAL_RECOVERY: &str = "file_mutex_invalid_legacy_owner_manual_recovery_required";

fn hash_host(name: &str) -> String {
    tb_js::hash::sha256_hex(name)[..16].to_owned()
}

fn host_hash() -> String {
    thread_local!(static HASH: String = hash_host(&os::hostname()));
    HASH.with(Clone::clone)
}

/// `performance.now()`
#[cfg(not(test))]
fn clock() -> f64 {
    tb_js::time::monotonic_ms()
}
#[cfg(test)]
thread_local!(static FIXED_CLOCK: Cell<Option<f64>> = const { Cell::new(None) });
#[cfg(test)]
fn clock() -> f64 {
    FIXED_CLOCK.get().unwrap_or_else(tb_js::time::monotonic_ms)
}

pub type OnWait = Rc<dyn Fn(FileMutexWaitEvent) -> LocalFuture<'static, Res>>;

#[derive(Clone, Default)]
pub struct FileMutexOptions {
    pub signal: Option<AbortSignal>,
    /// Retained for callers; age never authorizes stealing a live or unknown owner.
    pub stale_lock_ms: Option<i64>,
    pub wait_notify_after_ms: Option<i64>,
    /// Called at most once. A failure is logged.
    pub on_wait: Option<OnWait>,
    pub read_epoch: Option<EpochReader>,
    /// Explicit bound even for verified live owners; unknown owners default to 5m.
    pub wait_timeout_ms: Option<f64>,
}

impl FileMutexOptions {
    pub fn signal(signal: Option<AbortSignal>) -> Self {
        Self { signal, ..Self::default() }
    }
    pub fn stale(ms: i64) -> Self {
        Self { stale_lock_ms: Some(ms), ..Self::default() }
    }
    fn throw_if_aborted(&self) -> Res {
        self.signal.as_ref().map_or(Ok(()), AbortSignal::throw_if_aborted)
    }
}

/// Attached as data to an error of class `FileMutexTimeoutError`.
#[derive(Clone, Debug)]
pub struct FileMutexTimeout {
    pub lock_path: String,
    pub waited_ms: f64,
    pub owner: TicketOwner,
}

fn timeout_error(lock_path: &str, waited_ms: f64, owner: TicketOwner) -> JsError {
    let message = format!(
        "file_mutex_wait_timeout: waited {}ms; pid={}; host={}; epoch={}; {lock_path}",
        number_text(waited_ms),
        owner.pid.map_or_else(|| "unknown".to_owned(), |pid| pid.to_string()),
        owner.host_hash.as_deref().unwrap_or("unknown"),
        owner.epoch.boot_id.as_deref().or(owner.epoch.process_birth.as_deref()).unwrap_or("unknown"),
    );
    JsError::class(&["FileMutexTimeoutError"], message).with_data(FileMutexTimeout { lock_path: lock_path.to_owned(), waited_ms, owner })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitReason {
    InProcessQueue,
    FileLock,
}

impl WaitReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InProcessQueue => "in_process_queue",
            Self::FileLock => "file_lock",
        }
    }
}

#[derive(Clone, Debug)]
pub struct FileMutexWaitEvent {
    pub lock_path: String,
    pub waited_ms: i64,
    pub reason: WaitReason,
}

async fn sleep(ms: u64, signal: Option<&AbortSignal>) -> Res {
    unless_aborted(signal, async {
        tb_js::time::sleep(ms).await;
        Ok(())
    })
    .await
}

fn clean_epoch(value: ProcessEpoch) -> ProcessEpoch {
    ProcessEpoch {
        boot_id: value.boot_id.filter(|id| re!(BOOT, "i").test(id)).map(|id| id.to_lowercase()),
        process_birth: value.process_birth.filter(|birth| re!(BIRTH).test(birth)),
        machine_id: value.machine_id.filter(|id| re!(MACHINE, "i").test(id)).map(|id| id.to_lowercase()),
    }
}

fn epoch_of(record: &Value) -> ProcessEpoch {
    let text = |key: &str| record.str_prop(key).map(str::to_owned);
    clean_epoch(ProcessEpoch { boot_id: text("bootId"), process_birth: text("processBirth"), machine_id: text("machineId") })
}

fn ticket_name(pid: i64, host: &str, epoch: &ProcessEpoch) -> String {
    // Keep ticket-v1 names readable by released runtimes during rollback. POSIX
    // birth evidence lives in an optional immutable sidecar, before number.
    let text = match (&epoch.machine_id, &epoch.boot_id, &epoch.process_birth) {
        (Some(machine), _, birth) => Some(format!("win32-machine:{}:{}", &machine[6..], birth.as_deref().map_or("-", |birth| &birth[6..]))),
        (None, Some(boot), _) => Some(boot.clone()),
        (None, None, Some(birth)) if birth.starts_with("win32:") => Some(birth.clone()),
        _ => None,
    };
    let encoded = text.map_or_else(|| "-".to_owned(), tb_js::hash::base64url);
    format!("ticket-v1.{pid}.{host}.{encoded}.{}", tb_js::hash::uuid())
}

fn ticket_owner(name: &str) -> Res<TicketOwner> {
    const INVALID: &str = "file_mutex_invalid_ticket_identity";
    let Some(caps) = re!(r"^ticket-v1\.(\d+)\.([a-f0-9]{16})\.([A-Za-z0-9_-]+)\.([a-f0-9-]{36})$").exec(name) else { bail!("{INVALID}") };
    let Some(pid) = caps.at(1).parse::<i64>().ok().filter(|pid| (1..=9_007_199_254_740_991).contains(pid)) else { bail!("{INVALID}") };
    let epoch = if caps.at(3) == "-" { String::new() } else { String::from_utf8_lossy(&tb_js::hash::from_base64(caps.at(3))).into_owned() };
    let machine = re!(r"^win32-machine:([a-f0-9-]{36}):(\d{1,20}|-)$", "i").exec(&epoch);
    let posix = re!(r"^posix:((?:linux|darwin):[a-f0-9-]{36}):((?:linux|darwin):\d{1,20})$", "i").exec(&epoch);
    let parsed = clean_epoch(if let Some(posix) = &posix {
        ProcessEpoch { boot_id: posix.get(1).map(Into::into), process_birth: posix.get(2).map(Into::into), machine_id: None }
    } else if let Some(machine) = &machine {
        ProcessEpoch {
            machine_id: Some(format!("win32:{}", machine.at(1))),
            process_birth: (machine.at(2) != "-").then(|| format!("win32:{}", machine.at(2))),
            boot_id: None,
        }
    } else {
        ProcessEpoch { boot_id: Some(epoch.clone()), process_birth: Some(epoch.clone()), machine_id: None }
    });
    if (machine.is_some() && parsed.machine_id.is_none()) || (!epoch.is_empty() && parsed == ProcessEpoch::default()) {
        bail!("file_mutex_invalid_ticket_epoch");
    }
    Ok(TicketOwner { pid: Some(pid), host_hash: Some(caps.at(2).to_owned()), epoch: parsed })
}

async fn read_ticket_owner(directory: &str, name: &str) -> Res<TicketOwner> {
    let mut owner = ticket_owner(name)?;
    if owner.epoch.process_birth.is_none() {
        match fs::read_text(join(directory, "birth")).await {
            Ok(birth) => {
                let foreign = owner.epoch.boot_id.as_ref().is_some_and(|boot| !birth.starts_with(&format!("{}:", boot.split(':').next().unwrap_or(""))));
                if !re!(BIRTH).test(&birth) || !re!("^(linux|darwin):").test(&birth) || foreign {
                    bail!("file_mutex_invalid_ticket_birth");
                }
                owner.epoch.process_birth = Some(birth);
            }
            Err(error) if is_missing(&error) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(owner)
}

type ReadEpoch<'a> = &'a dyn Fn(i64) -> LocalFuture<'static, ProcessEpoch>;

/// `readEpoch(pid).catch(() => ({}))`
fn quiet(read: &EpochReader, pid: i64) -> LocalFuture<'static, ProcessEpoch> {
    let work = read(pid);
    Box::pin(async move { work.await.unwrap_or_default() })
}

async fn owner_is_dead(owner: &TicketOwner, read_epoch: ReadEpoch<'_>) -> bool {
    let pid = owner.pid.unwrap_or_default();
    let mut current = None;
    if owner.epoch.machine_id.is_some() {
        let observed = clean_epoch(read_epoch(pid).await);
        if owner.epoch.machine_id != observed.machine_id {
            return false;
        }
        current = Some(observed);
    } else if owner.host_hash.as_deref() != Some(host_hash().as_str()) {
        // Only macOS boot UUIDs identify this PID namespace after a rename.
        // Linux containers share boot_id with the host but not PID identities.
        // Legacy Windows tickets have no stable machine identity: do not guess.
        let observed = clean_epoch(read_epoch(pid).await);
        if !owner.epoch.boot_id.as_ref().is_some_and(|boot| boot.starts_with("darwin:")) || owner.epoch.boot_id != observed.boot_id {
            return false;
        }
        current = Some(observed);
    }
    // EPERM means alive. Any other unknown result must remain conservative.
    if os::probe(pid).is_err_and(|error| error.has_code("ESRCH")) {
        return true;
    }
    if owner.epoch.boot_id.is_none() && owner.epoch.process_birth.is_none() {
        return false;
    }
    let current = match current {
        Some(current) => current,
        None => clean_epoch(read_epoch(pid).await),
    };
    let differs = |ours: &Option<String>, theirs: &Option<String>| ours.is_some() && theirs.is_some() && ours != theirs;
    differs(&owner.epoch.boot_id, &current.boot_id) || differs(&owner.epoch.process_birth, &current.process_birth)
}

/// Legacy records are read only. New binaries never replace owner.json, so a
/// dead legacy record can be unlinked without touching any new owner's ticket.
/// Concurrent old binaries are unsupported; live/unknown legacy owners block.
async fn legacy_owner_blocks(lock_path: &str, read_epoch: &EpochReader) -> Res<bool> {
    let owner_path = join(lock_path, "owner.json");
    let raw = match fs::read_text(&owner_path).await {
        Ok(raw) => raw,
        Err(error) if is_missing(&error) => return Ok(false),
        Err(error) => return Err(error),
    };
    let Ok(record) = tb_js::json::parse(&raw) else { bail!("{MANUAL_RECOVERY}") };
    let Some(pid) = record.prop("pid").and_then(safe_integer).filter(|pid| *pid > 0) else { bail!("{MANUAL_RECOVERY}") };
    let host = record.str_prop("host").map_or_else(host_hash, hash_host);
    let owner = TicketOwner { pid: Some(pid), host_hash: Some(host), epoch: epoch_of(&record) };
    if !owner_is_dead(&owner, &|pid| quiet(read_epoch, pid)).await {
        return Ok(true);
    }
    files::rm_file(&owner_path).await?;
    let _ = fs::rmdir(lock_path).await;
    Ok(false)
}

/// Windows answers with one of these while another process holds or deletes
/// the file.
fn is_busy(error: &JsError) -> bool {
    matches!(error.code(), Some("EPERM" | "EBUSY" | "EACCES"))
}

async fn is_released(directory: &str) -> Res<bool> {
    match fs::read(join(directory, "released")).await {
        Ok(_) => Ok(true),
        Err(error) if is_missing(&error) || is_busy(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn cleanup_released_ticket(directory: &str) -> Res {
    if files::rm_all(directory, 3, 10).await.is_ok() {
        return Ok(());
    }
    // NTFS may refuse deletion while a reader holds a handle. Preserve a
    // durable tombstone if recursive removal already removed that marker.
    match files::write(&join(directory, "released"), "", 0o600, Flag::CreateNew).await {
        Err(error) if !is_missing(&error) && !error.has_code("EEXIST") => Err(error),
        _ => Ok(()),
    }
}

/// A ticket number: any size, as decimal text without leading zeros.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Number(String);

impl Number {
    fn parse(text: &str) -> Option<Self> {
        re!(r"^[1-9]\d{0,99}$").test(text).then(|| Self(text.to_owned()))
    }
    fn next(&self) -> Self {
        let mut digits = self.0.clone().into_bytes();
        for digit in digits.iter_mut().rev() {
            if *digit < b'9' {
                *digit += 1;
                return Self(String::from_utf8_lossy(&digits).into_owned());
            }
            *digit = b'0';
        }
        Self(format!("1{}", String::from_utf8_lossy(&digits)))
    }
}

impl Ord for Number {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.len().cmp(&other.0.len()).then_with(|| self.0.cmp(&other.0))
    }
}
impl PartialOrd for Number {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, PartialEq)]
enum Ticket {
    Number(Number),
    Choosing,
    Gone,
}

/// Missing number means choosing=true. A unique ticket is published atomically
/// by mkdir, with immutable owner identity in its name before any content write.
async fn read_ticket(lock_path: &str, name: &str, read_epoch: &EpochReader, epochs: &Epochs) -> Res<Ticket> {
    let directory = join(lock_path, name);
    if is_released(&directory).await? {
        cleanup_released_ticket(&directory).await?;
        return Ok(Ticket::Gone);
    }
    let owner = read_ticket_owner(&directory, name).await?;
    // A ticket is immutable, but its PID may be reused while we wait. Refresh
    // process birth at most once a second instead of retaining stale live proof
    // forever or starting a PowerShell query on every 10ms poll.
    let ticket_epoch = |pid: i64| -> LocalFuture<'static, ProcessEpoch> {
        let now = clock();
        let fresh = epochs.borrow().get(name).filter(|observed| now - observed.observed_at < 1_000.0).map(|observed| observed.value.clone());
        let value = fresh.unwrap_or_else(|| {
            let work = quiet(read_epoch, pid);
            let value = Promise::start(async move { Ok(work.await) });
            epochs.borrow_mut().insert(name.to_owned(), ObservedTicketEpoch { observed_at: now, value: value.clone() });
            value
        });
        Box::pin(async move { value.await.unwrap_or_default() })
    };
    if owner_is_dead(&owner, &ticket_epoch).await {
        // This UUID path can never be acquired by a replacement owner. Unlike a
        // shared-directory rename, a late reaper cannot remove a live lock.
        files::rm_all(&directory, 0, 0).await?;
        return Ok(Ticket::Gone);
    }
    match fs::read_text(join(&directory, "number")).await {
        Ok(value) => match Number::parse(&value) {
            Some(number) => Ok(Ticket::Number(number)),
            None => Err("file_mutex_invalid_ticket_number".into()),
        },
        Err(error) if !is_missing(&error) && !is_busy(&error) => Err(error),
        Err(_) => {
            if is_released(&directory).await? {
                cleanup_released_ticket(&directory).await?;
                return Ok(Ticket::Gone);
            }
            // A released directory and a live choosing directory both lack a
            // number. Listing distinguishes them without ever deleting an
            // unverified owner.
            match fs::read_dir(&directory).await {
                Ok(_) => Ok(Ticket::Choosing),
                Err(missing) if is_missing(&missing) => Ok(Ticket::Gone),
                Err(missing) if is_busy(&missing) => Ok(Ticket::Choosing),
                Err(missing) => Err(missing),
            }
        }
    }
}

async fn tickets(lock_path: &str) -> Res<Vec<String>> {
    Ok(fs::names(lock_path).await?.into_iter().filter(|name| name.starts_with("ticket-v1.")).collect())
}

/// Lamport bakery protocol on a local filesystem. All participants publish a
/// choosing ticket, pick max(number)+1, then wait for choosing/lower tickets.
/// Later arrivals necessarily choose a higher number. Shared lock directories
/// are never renamed or recursively removed; an empty container may be rmdir'd.
/// Network filesystems and simultaneous legacy binaries are not supported.
async fn acquire(lock_path: &str, legacy_path: &str, options: &FileMutexOptions, notify_wait: &dyn Fn(WaitReason)) -> Res<String> {
    options.throw_if_aborted()?;
    let read_epoch = options.read_epoch.clone().unwrap_or_else(default_reader);
    let epoch = clean_epoch(quiet(&read_epoch, os::pid()).await);
    let epochs = Epochs::default();
    let (timeout, started) = (options.wait_timeout_ms.unwrap_or(300_000.0), clock());
    if !timeout.is_finite() || timeout < 0.0 {
        bail!("file_mutex_invalid_wait_timeout");
    }
    let wait = async |owner: TicketOwner, verified_live: bool| -> Res {
        options.throw_if_aborted()?;
        let waited = (clock() - started).floor();
        if (options.wait_timeout_ms.is_some() || !verified_live) && waited >= timeout {
            return Err(timeout_error(lock_path, waited, owner));
        }
        notify_wait(WaitReason::FileLock);
        sleep(10, options.signal.as_ref()).await
    };
    let name = ticket_name(os::pid(), &host_hash(), &epoch);
    let own = join(lock_path, &name);
    loop {
        options.throw_if_aborted()?;
        // A releasing process may rmdir the empty container during either mkdir,
        // including the filesystem steps inside recursive mkdir itself.
        let made = async {
            files::mkdirp(lock_path, 0o700).await?;
            files::mkdir(&own, 0o700).await
        };
        match made.await {
            Ok(()) => break,
            // On APFS `mkdir` in a folder that is being removed fails with EINVAL.
            Err(error) if is_missing(&error) || (cfg!(target_os = "macos") && error.has_code("EINVAL")) => wait(TicketOwner::default(), false).await?,
            Err(error) => return Err(error),
        }
    }
    let queue = async {
        if let Some(birth) = epoch.process_birth.as_ref().filter(|birth| re!("^(linux|darwin):").test(birth)) {
            files::write(&join(&own, "birth.tmp"), birth, 0o600, Flag::CreateNew).await?;
            files::rename(&join(&own, "birth.tmp"), &join(&own, "birth")).await?;
        }
        let mut maximum = Number("0".to_owned());
        for other in tickets(lock_path).await?.into_iter().filter(|other| *other != name) {
            if let Ticket::Number(number) = read_ticket(lock_path, &other, &read_epoch, &epochs).await?
                && number > maximum
            {
                maximum = number;
            }
        }
        let number = maximum.next();
        files::write(&join(&own, "number.tmp"), &number.0, 0o600, Flag::Replace).await?;
        files::rename(&join(&own, "number.tmp"), &join(&own, "number")).await?;
        while legacy_owner_blocks(legacy_path, &read_epoch).await? {
            let raw = fs::optional(fs::read_text(join(legacy_path, "owner.json")).await)?.unwrap_or_else(|| "{}".to_owned());
            let record = tb_js::json::parse(&raw)?;
            let owner = TicketOwner { pid: record.i64_prop("pid"), host_hash: record.str_prop("host").map(hash_host), epoch: epoch_of(&record) };
            wait(owner, false).await?;
        }
        for other in tickets(lock_path).await?.into_iter().filter(|other| *other != name) {
            loop {
                let before = read_ticket(lock_path, &other, &read_epoch, &epochs).await?;
                match &before {
                    Ticket::Gone => break,
                    Ticket::Number(theirs) if *theirs > number || (*theirs == number && other > name) => break,
                    _ => {}
                }
                let owner = read_ticket_owner(&join(lock_path, &other), &other).await?;
                let observed = epochs.borrow().get(&other).map(|observed| observed.value.clone());
                let observed = match observed {
                    Some(value) => value.await.unwrap_or_default(),
                    None => ProcessEpoch::default(),
                };
                // A matching boot does not prove that this PID has not been reused.
                // Until a process birth identity is available, retain the lock but
                // apply the bounded unknown-owner wait instead of hanging forever.
                let same_machine = match &owner.epoch.machine_id {
                    Some(machine) => Some(machine) == observed.machine_id.as_ref(),
                    None => owner.host_hash.as_deref() == Some(host_hash().as_str()),
                };
                let verified_live =
                    before != Ticket::Choosing && same_machine && owner.epoch.process_birth.is_some() && observed.process_birth == owner.epoch.process_birth;
                wait(owner, verified_live).await?;
            }
        }
        options.throw_if_aborted()
    };
    match queue.await {
        Ok(()) => Ok(own),
        Err(error) => {
            // A failed cleanup is retried on the next local acquisition.
            let _ = release(lock_path, &own).await;
            Err(error)
        }
    }
}

async fn retire_owned_ticket(ticket: &str) -> Res {
    // Keep the marker-first path for filesystems where removal can be partial.
    match files::write(&join(ticket, "released"), "", 0o600, Flag::CreateNew).await {
        // Creating the marker can itself fail on a full disk. The task has
        // already stopped, so try deleting just its unique ticket directly.
        Err(error) if !error.has_code("EEXIST") => files::rm_all(ticket, 3, 10).await,
        _ => cleanup_released_ticket(ticket).await,
    }
}

async fn release(lock_path: &str, ticket: &str) -> Res {
    if let Err(error) = retire_owned_ticket(ticket).await {
        PENDING_RELEASES.with_borrow_mut(|pending| pending.insert(lock_path.to_owned(), ticket.to_owned()));
        return Err(error);
    }
    PENDING_RELEASES.with_borrow_mut(|pending| pending.remove(lock_path));
    // The kernel only removes an empty directory. Never recursively remove or
    // rename this shared path: a concurrent entrant may already own a new ticket.
    match fs::rmdir(lock_path).await {
        Err(error) if !matches!(error.code(), Some("ENOENT" | "ENOTEMPTY" | "EEXIST" | "EBUSY" | "EPERM" | "EACCES" | "ENOSPC")) => Err(error),
        _ => Ok(()),
    }
}

/// Runs `task` while no other holder of the same path does, in this process or
/// any other. The place in the queue is taken when this is called, before the
/// returned future is awaited, and dropping that future cancels nothing: the
/// task still runs and its ticket is still released. Only `options.signal`
/// ends a wait early.
pub fn with_file_mutex<T, F, Fut>(target_path: &str, task: F, options: FileMutexOptions) -> LocalFuture<'static, Res<T>>
where
    T: 'static,
    F: FnOnce() -> Fut + 'static,
    Fut: Future<Output = Res<T>> + 'static,
{
    let lock_path = format!("{target_path}.mutex.lock");
    let legacy_path = format!("{target_path}.lock");
    let previous = IN_PROCESS_QUEUES.with_borrow(|queues| queues.get(&lock_path).cloned());
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let finished: Deferred<()> = Deferred::new();

    // A timed-out waiter must never execute later or remove the live predecessor
    // from the queue. Later callers still wait for that predecessor to release.
    let queued = {
        let (previous, finished) = (previous.clone(), finished.promise());
        Promise::start(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let _ = finished.await;
            Ok(())
        })
    };
    IN_PROCESS_QUEUES.with_borrow_mut(|queues| queues.insert(lock_path.clone(), queued.clone()));
    let leave = {
        let (lock_path, queued) = (lock_path.clone(), queued.clone());
        move || {
            IN_PROCESS_QUEUES.with_borrow_mut(|queues| {
                if queues.get(&lock_path).is_some_and(|current| current.same(&queued)) {
                    queues.remove(&lock_path);
                }
            });
        }
    };
    let (left, earlier) = (leave.clone(), previous.clone());
    tb_js::spawn(async move {
        let _ = queued.await;
        left();
    });
    tb_js::spawn(async move {
        // Settled however this ends, so that later callers never hang.
        struct Finish(Deferred<()>);
        impl Drop for Finish {
            fn drop(&mut self) {
                self.0.resolve(());
            }
        }
        let finish = Finish(finished);
        let result = run(lock_path, legacy_path, previous, task, options).await;
        drop(finish);
        // Whoever gets the answer may ask for the lock again at once, and must
        // not meet this holder then.
        if earlier.is_none_or(|earlier| earlier.is_settled()) {
            leave();
        }
        let _ = sender.send(result);
    });
    Box::pin(async move { receiver.await.unwrap_or_else(|_| Err("file mutex task ended without a result".into())) })
}

async fn run<T, F, Fut>(lock_path: String, legacy_path: String, previous: Option<Promise<()>>, task: F, options: FileMutexOptions) -> Res<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Res<T>>,
{
    let notify_after = options.wait_notify_after_ms.unwrap_or(0);
    let (wait_started, budget_started) = (tb_js::time::now_ms(), clock());
    let notified = Cell::new(false);
    let notify_wait = |reason: WaitReason| {
        let Some(on_wait) = options.on_wait.as_ref().filter(|_| !notified.get()) else { return };
        let waited_ms = (tb_js::time::now_ms() - wait_started).max(0);
        if waited_ms < notify_after {
            return;
        }
        notified.set(true);
        let work = on_wait(FileMutexWaitEvent { lock_path: lock_path.clone(), waited_ms, reason });
        tb_js::spawn(async move {
            if let Err(error) = work.await {
                warn!("Failed to notify file mutex wait: {}", error.message());
            }
        });
    };
    if let Some(previous) = previous {
        let notify = async {
            if notify_after > 0 {
                tb_js::time::sleep(notify_after as u64).await;
            }
            notify_wait(WaitReason::InProcessQueue);
            std::future::pending::<()>().await;
        };
        let deadline = async {
            match options.wait_timeout_ms {
                Some(limit) => {
                    let limit = if limit > 0.0 { limit.min(2_147_483_647.0) } else { 0.0 };
                    tokio::time::sleep(std::time::Duration::from_secs_f64(limit / 1000.0)).await;
                    let owner = TicketOwner { pid: Some(os::pid()), ..TicketOwner::default() };
                    timeout_error(&lock_path, clock() - budget_started, owner)
                }
                None => std::future::pending().await,
            }
        };
        let waiting = async {
            tokio::select! {
                biased;
                _ = previous => Ok(()),
                error = deadline => Err(error),
                () = notify => Ok(()),
            }
        };
        unless_aborted(options.signal.as_ref(), waiting).await?;
    }
    options.throw_if_aborted()?;
    let abandoned = PENDING_RELEASES.with_borrow(|pending| pending.get(&lock_path).cloned());
    if let Some(abandoned) = abandoned {
        release(&lock_path, &abandoned).await?;
    }
    let remaining = options.wait_timeout_ms.map(|limit| limit - (clock() - budget_started));
    if remaining.is_some_and(|remaining| remaining <= 0.0) {
        return Err(timeout_error(&lock_path, clock() - budget_started, TicketOwner::default()));
    }
    let budget = FileMutexOptions { wait_timeout_ms: remaining, ..options.clone() };
    let ticket = acquire(&lock_path, &legacy_path, &budget, &notify_wait).await?;
    // A panic in the task must not leave the ticket behind: this process stays
    // alive, so nobody else could ever recover it.
    let work = async {
        options.throw_if_aborted()?;
        task().await
    };
    match std::panic::AssertUnwindSafe(work).catch_unwind().await {
        Ok(Ok(result)) => {
            release(&lock_path, &ticket).await?;
            Ok(result)
        }
        Ok(Err(error)) => {
            // Preserve the task's error if releasing its ticket also fails.
            let _ = release(&lock_path, &ticket).await;
            Err(error)
        }
        Err(panic) => {
            let _ = release(&lock_path, &ticket).await;
            std::panic::resume_unwind(panic)
        }
    }
}

#[cfg(test)]
#[path = "file_mutex_tests.rs"]
mod tests;
