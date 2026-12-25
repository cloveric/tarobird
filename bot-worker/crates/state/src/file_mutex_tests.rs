//! Ported from tests/file-mutex.test.ts, file-mutex-creation-race.test.ts and
//! file-mutex-release.test.ts. Contention between processes is in
//! `tests/interop.rs`.
use super::*;
use crate::files::{Op, faults};
use crate::testing::{Temp, dead_pid, list, local, sleep, temp};
use tb_js::{AbortController, json};

const OLD_BOOT: &str = "darwin:11111111-1111-1111-1111-111111111111";
const CURRENT_BOOT: &str = "darwin:22222222-2222-2222-2222-222222222222";
const GUID: &str = "33333333-3333-3333-3333-333333333333";

struct Clock;
impl Clock {
    fn at(ms: f64) -> Self {
        FIXED_CLOCK.set(Some(ms));
        Clock
    }
}
impl Drop for Clock {
    fn drop(&mut self) {
        FIXED_CLOCK.set(None);
    }
}

fn epoch(boot: Option<&str>, birth: Option<&str>, machine: Option<String>) -> ProcessEpoch {
    ProcessEpoch { boot_id: boot.map(Into::into), process_birth: birth.map(Into::into), machine_id: machine }
}

fn reads(epoch: ProcessEpoch) -> Option<EpochReader> {
    Some(Rc::new(move |_| {
        let epoch = epoch.clone();
        Box::pin(async move { Ok(epoch) })
    }))
}

fn boot(id: &str) -> Option<EpochReader> {
    reads(epoch(Some(id), None, None))
}

fn seed_ticket(lock_path: &str, pid: i64, epoch: &str, number: Option<&str>, host: Option<&str>) -> String {
    let host = host.map_or_else(host_hash, hash_host);
    let encoded = if epoch.is_empty() { "-".to_owned() } else { tb_js::hash::base64url(epoch) };
    let directory = join(lock_path, &format!("ticket-v1.{pid}.{host}.{encoded}.{}", tb_js::hash::uuid()));
    std::fs::create_dir_all(&directory).unwrap();
    if let Some(number) = number {
        std::fs::write(join(&directory, "number"), number).unwrap();
    }
    directory
}

fn seed_lock(lock_path: &str, owner: Value) {
    std::fs::create_dir_all(lock_path).unwrap();
    std::fs::write(join(lock_path, "owner.json"), tb_js::json::stringify(&owner)).unwrap();
}

fn read(path: impl AsRef<std::path::Path>) -> String {
    std::fs::read_to_string(path).unwrap()
}

struct Place {
    target: String,
    tickets: String,
    legacy: String,
    _root: Temp,
}

fn place() -> Place {
    let root = temp("mutex");
    let target = root.join("state.json");
    Place { tickets: format!("{target}.mutex.lock"), legacy: format!("{target}.lock"), target, _root: root }
}

/// A task that records that it ran.
fn count(calls: &Rc<Cell<u32>>) -> impl FnOnce() -> std::future::Ready<Res> + 'static {
    let calls = calls.clone();
    move || {
        calls.set(calls.get() + 1);
        std::future::ready(Ok(()))
    }
}

async fn enter(place: &Place, options: FileMutexOptions) -> Res {
    with_file_mutex(&place.target, || async { Ok(()) }, options).await
}

async fn blocked(place: &Place, wait: f64, read_epoch: Option<EpochReader>) -> JsError {
    let options = FileMutexOptions { wait_timeout_ms: Some(wait), read_epoch, ..Default::default() };
    let error = with_file_mutex(&place.target, || async { panic!("entered") as Res }, options).await.unwrap_err();
    assert!(error.is("FileMutexTimeoutError"), "{error:?}");
    error
}

#[test]
fn bounds_in_process_waits_without_entering_timed_out_work_or_bypassing_the_owner() {
    local(async {
        let place = place();
        let (held, entered, calls) = (Deferred::<()>::new(), Deferred::<()>::new(), Rc::new(RefCell::new(Vec::new())));
        let owner = {
            let (held, entered, calls) = (held.promise(), entered.clone(), calls.clone());
            with_file_mutex(
                &place.target,
                move || async move {
                    entered.resolve(());
                    held.await?;
                    calls.borrow_mut().push("owner");
                    Ok(())
                },
                Default::default(),
            )
        };
        entered.promise().await.unwrap();
        blocked(&place, 20.0, None).await;
        let next = {
            let calls = calls.clone();
            with_file_mutex(
                &place.target,
                move || async move {
                    calls.borrow_mut().push("next");
                    Ok(())
                },
                Default::default(),
            )
        };
        sleep(30).await;
        assert!(calls.borrow().is_empty());
        held.resolve(());
        owner.await.unwrap();
        next.await.unwrap();
        assert_eq!(*calls.borrow(), ["owner", "next"]);
        assert!(IN_PROCESS_QUEUES.with_borrow(HashMap::is_empty));
    });
}

#[test]
fn never_age_steals_a_live_legacy_owner_even_with_stale_lock_ms_zero() {
    local(async {
        let place = place();
        // A clock change, sleep or long task cannot authorize a second writer.
        seed_lock(&place.legacy, json!({ "pid": os::pid(), "acquiredAt": "2025-01-01T00:00:00.000Z", "token": "live", "host": os::hostname() }));
        let calls = Rc::new(Cell::new(0));
        let run = with_file_mutex(&place.target, count(&calls), FileMutexOptions::stale(0));
        sleep(150).await;
        assert_eq!(calls.get(), 0);
        std::fs::remove_file(join(&place.legacy, "owner.json")).unwrap();
        run.await.unwrap();
        assert_eq!(calls.get(), 1);
    });
}

#[test]
fn recovers_a_dead_owners_lock_promptly_regardless_of_age() {
    local(async {
        let place = place();
        seed_lock(&place.legacy, json!({ "pid": dead_pid(), "acquiredAt": tb_js::time::now_iso(), "token": "dead", "host": os::hostname() }));
        enter(&place, FileMutexOptions::stale(5_000)).await.unwrap();
        assert!(!std::path::Path::new(&place.legacy).exists());
    });
}

#[test]
fn never_steals_an_unverifiable_foreign_host_owner() {
    local(async {
        let place = place();
        seed_lock(&place.legacy, json!({ "pid": os::pid(), "token": "other", "host": "some-other-host.invalid" }));
        let calls = Rc::new(Cell::new(0));
        let run = with_file_mutex(&place.target, count(&calls), FileMutexOptions::stale(0));
        sleep(150).await;
        assert_eq!(calls.get(), 0);
        std::fs::remove_file(join(&place.legacy, "owner.json")).unwrap();
        run.await.unwrap();
    });
}

#[test]
fn refreshes_a_waiting_tickets_process_birth_when_its_live_pid_is_reused() {
    local(async {
        let place = place();
        let _clock = Clock::at(0.0);
        let observations = Rc::new(Cell::new(0));
        seed_ticket(&place.tickets, os::pid(), &format!("win32-machine:{GUID}:123"), Some("1"), None);
        let read_epoch: EpochReader = {
            let observations = observations.clone();
            Rc::new(move |_| {
                observations.set(observations.get() + 1);
                let birth = if observations.get() <= 2 { "win32:123" } else { "win32:456" };
                Box::pin(async move { Ok(epoch(None, Some(birth), Some(format!("win32:{GUID}")))) })
            })
        };
        let on_wait: OnWait = Rc::new(|_| {
            FIXED_CLOCK.set(Some(1_001.0));
            Box::pin(async {
                sleep(100).await;
                FIXED_CLOCK.set(Some(2_001.0));
                Ok(())
            })
        });
        enter(&place, FileMutexOptions { wait_timeout_ms: Some(2_000.0), read_epoch: Some(read_epoch), on_wait: Some(on_wait), ..Default::default() })
            .await
            .unwrap();
        assert_eq!(observations.get(), 3);
        assert!(!std::path::Path::new(&place.tickets).exists());
    });
}

#[test]
fn keeps_tickets_whose_owner_cannot_be_checked_from_here() {
    local(async {
        let linux = "linux:22222222-2222-2222-2222-222222222222";
        let other = Some("win32:44444444-4444-4444-4444-444444444444".to_owned());
        let cases: [(String, Option<&str>, Option<EpochReader>); 4] = [
            // A shared Linux boot UUID cannot reap another hostname's PID namespace.
            (linux.into(), Some("container-host"), boot(linux)),
            // Another Windows machine's ticket, even when hostnames and dead PIDs coincide.
            (format!("win32-machine:{GUID}:123"), None, reads(epoch(None, Some("win32:456"), other.clone()))),
            // Old Windows tickets after a hostname change.
            ("win32:123".into(), Some("unverified-old-name"), reads(epoch(None, Some("win32:456"), other))),
            // A foreign host's dead PID whose boot is not this machine's.
            (OLD_BOOT.into(), Some("foreign-machine"), boot(CURRENT_BOOT)),
        ];
        for (text, host, read_epoch) in cases {
            let place = place();
            let ticket = seed_ticket(&place.tickets, dead_pid(), &text, Some("1"), host);
            blocked(&place, 20.0, read_epoch).await;
            assert_eq!(read(join(&ticket, "number")), "1");
        }
    });
}

#[test]
fn recovers_tickets_that_provably_have_no_owner() {
    local(async {
        // (epoch text, pid is alive, host, number, what the system reports)
        let machine = || Some(format!("win32:{GUID}"));
        let cases = [
            // A renamed Windows machine's dead ticket, by its stable identity.
            (format!("win32-machine:{GUID}:123"), false, Some("old-windows-name"), reads(epoch(None, Some("win32:456"), machine()))),
            // A dead local ticket after a rename while the boot still matches.
            (CURRENT_BOOT.to_owned(), false, Some("previous-hostname"), boot(CURRENT_BOOT)),
            // A reused live PID from a previous boot.
            (OLD_BOOT.to_owned(), true, None, boot(CURRENT_BOOT)),
            // A reused Windows PID, by its creation time.
            ("win32:123456".to_owned(), true, None, reads(epoch(None, Some("win32:123457"), None))),
        ];
        for (text, alive, host, read_epoch) in cases {
            let place = place();
            let pid = if alive { os::pid() } else { dead_pid() };
            seed_ticket(&place.tickets, pid, &text, Some("5"), host);
            // Also one that crashed before it published a number.
            seed_ticket(&place.tickets, pid, &text, None, host);
            enter(&place, FileMutexOptions { wait_timeout_ms: Some(500.0), read_epoch, ..Default::default() }).await.unwrap();
            assert!(!std::path::Path::new(&place.tickets).exists());
        }
    });
}

#[test]
fn bounds_the_default_wait_for_a_live_pid_without_process_birth_proof() {
    local(async {
        let place = place();
        let _clock = Clock::at(0.0);
        let live = seed_ticket(&place.tickets, os::pid(), CURRENT_BOOT, Some("1"), None);
        let on_wait: OnWait = Rc::new(|_| {
            FIXED_CLOCK.set(Some(300_001.0));
            Box::pin(async { Ok(()) })
        });
        let error = enter(&place, FileMutexOptions { read_epoch: boot(CURRENT_BOOT), on_wait: Some(on_wait), ..Default::default() }).await.unwrap_err();
        assert!(error.is("FileMutexTimeoutError"));
        assert_eq!(
            error.message(),
            format!("file_mutex_wait_timeout: waited 300001ms; pid={}; host={}; epoch={CURRENT_BOOT}; {}", os::pid(), host_hash(), place.tickets)
        );
        assert_eq!(error.data::<FileMutexTimeout>().unwrap().owner.pid, Some(os::pid()));
        assert_eq!(read(join(&live, "number")), "1");
    });
}

#[test]
fn never_removes_a_live_choosing_ticket_even_after_stale_lock_ms() {
    local(async {
        let place = place();
        let live = seed_ticket(&place.tickets, os::pid(), CURRENT_BOOT, None, None);
        let calls = Rc::new(Cell::new(0));
        let run =
            with_file_mutex(&place.target, count(&calls), FileMutexOptions { stale_lock_ms: Some(0), read_epoch: boot(CURRENT_BOOT), ..Default::default() });
        sleep(150).await;
        assert_eq!(calls.get(), 0);
        assert!(list(&live).is_empty());
        std::fs::remove_dir_all(&live).unwrap();
        run.await.unwrap();
        assert_eq!(calls.get(), 1);
    });
}

#[test]
fn dead_legacy_recovery_preserves_a_separate_active_ticket_and_waits_for_it() {
    local(async {
        let place = place();
        seed_lock(&place.legacy, json!({ "pid": dead_pid(), "host": os::hostname() }));
        let live = seed_ticket(&place.tickets, os::pid(), CURRENT_BOOT, Some("1"), None);
        let calls = Rc::new(Cell::new(0));
        let run = with_file_mutex(&place.target, count(&calls), FileMutexOptions { read_epoch: boot(CURRENT_BOOT), ..Default::default() });
        sleep(150).await;
        assert_eq!(calls.get(), 0);
        assert_eq!(read(join(&live, "number")), "1");
        assert!(!std::path::Path::new(&join(&place.legacy, "owner.json")).exists());
        std::fs::remove_dir_all(&live).unwrap();
        run.await.unwrap();
    });
}

#[test]
fn preserves_a_live_ticket_when_boot_identity_is_unavailable() {
    local(async {
        let place = place();
        let live = seed_ticket(&place.tickets, os::pid(), OLD_BOOT, Some("1"), None);
        let calls = Rc::new(Cell::new(0));
        let run = with_file_mutex(&place.target, count(&calls), FileMutexOptions { read_epoch: reads(ProcessEpoch::default()), ..Default::default() });
        sleep(100).await;
        assert_eq!(calls.get(), 0);
        std::fs::remove_dir_all(&live).unwrap();
        run.await.unwrap();
    });
}

#[test]
fn does_not_recover_malformed_legacy_owner_data_by_age() {
    local(async {
        for contents in [json!({ "pid": "unknown", "acquiredAt": "1900-01-01" }), json!(null), json!("{")] {
            let place = place();
            seed_lock(&place.legacy, contents);
            let error = enter(&place, FileMutexOptions::stale(0)).await.unwrap_err();
            assert!(error.message().contains("manual_recovery_required"));
            assert_eq!(list(&place.legacy), ["owner.json"]);
        }
    });
}

#[test]
fn reports_an_unknown_owners_bounded_wait_without_stealing_it() {
    local(async {
        let place = place();
        let live = seed_ticket(&place.tickets, os::pid(), "", Some("1"), None);
        let error = blocked(&place, 20.0, reads(ProcessEpoch::default())).await;
        assert_eq!(error.data::<FileMutexTimeout>().unwrap().owner.pid, Some(os::pid()));
        assert_eq!(read(join(&live, "number")), "1");
        assert_eq!(list(&place.tickets), [tb_js::path::basename(&live)]);
    });
}

#[test]
fn released_tombstones_let_a_live_pids_partially_deleted_ticket_be_recovered() {
    local(async {
        let place = place();
        let released = seed_ticket(&place.tickets, os::pid(), CURRENT_BOOT, None, None);
        std::fs::write(join(&released, "released"), "").unwrap();
        enter(&place, FileMutexOptions { read_epoch: boot(CURRENT_BOOT), ..Default::default() }).await.unwrap();
        assert!(!std::path::Path::new(&place.tickets).exists());
    });
}

#[test]
fn cancels_an_in_process_waiter_promptly_without_releasing_or_bypassing_the_owner() {
    local(async {
        let place = place();
        let (held, entered) = (Deferred::<()>::new(), Deferred::<()>::new());
        let owner = {
            let (held, entered) = (held.promise(), entered.clone());
            with_file_mutex(
                &place.target,
                move || async move {
                    entered.resolve(());
                    held.await
                },
                Default::default(),
            )
        };
        entered.promise().await.unwrap();
        let (aborted, next) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let controller = AbortController::new();
        let waiting = with_file_mutex(&place.target, count(&aborted), FileMutexOptions::signal(Some(controller.signal())));
        controller.abort();
        assert!(waiting.await.unwrap_err().is("AbortError"));
        let following = with_file_mutex(&place.target, count(&next), Default::default());
        sleep(30).await;
        assert_eq!(next.get(), 0);
        held.resolve(());
        owner.await.unwrap();
        following.await.unwrap();
        assert_eq!((aborted.get(), next.get()), (0, 1));
    });
}

#[test]
fn cancels_a_filesystem_waiter_and_retires_only_its_own_ticket() {
    local(async {
        let place = place();
        let controller = AbortController::new();
        seed_lock(&place.legacy, json!({ "pid": os::pid(), "host": os::hostname() }));
        let calls = Rc::new(Cell::new(0));
        let on_wait: OnWait = {
            let controller = controller.clone();
            Rc::new(move |_| {
                controller.abort();
                Box::pin(async { Ok(()) })
            })
        };
        let waiting =
            with_file_mutex(&place.target, count(&calls), FileMutexOptions { signal: Some(controller.signal()), on_wait: Some(on_wait), ..Default::default() });
        assert!(waiting.await.unwrap_err().is("AbortError"));
        assert_eq!(calls.get(), 0);
        assert!(read(join(&place.legacy, "owner.json")).contains(&os::pid().to_string()));
        assert!(list(&place.tickets).is_empty());
    });
}

#[test]
fn keeps_a_verified_posix_owner_beyond_the_unknown_owner_timeout_until_cancellation() {
    local(async {
        let birth = "darwin:123456789";
        for format in ["inline", "sidecar", "sidecar-no-boot"] {
            let place = place();
            let controller = AbortController::new();
            let waited = Rc::new(Cell::new(0));
            let _clock = Clock::at(0.0);
            let text = match format {
                "inline" => format!("posix:{CURRENT_BOOT}:{birth}"),
                "sidecar" => CURRENT_BOOT.to_owned(),
                _ => String::new(),
            };
            let ticket = seed_ticket(&place.tickets, os::pid(), &text, Some("1"), None);
            if format != "inline" {
                std::fs::write(join(&ticket, "birth"), birth).unwrap();
            }
            let on_wait: OnWait = {
                let (controller, waited) = (controller.clone(), waited.clone());
                Rc::new(move |event| {
                    assert_eq!(event.reason, WaitReason::FileLock);
                    waited.set(waited.get() + 1);
                    FIXED_CLOCK.set(Some(300_001.0));
                    let controller = controller.clone();
                    Box::pin(async move {
                        sleep(30).await;
                        controller.abort();
                        Ok(())
                    })
                })
            };
            let calls = Rc::new(Cell::new(0));
            let options = FileMutexOptions {
                read_epoch: reads(epoch(Some(CURRENT_BOOT), Some(birth), None)),
                signal: Some(controller.signal()),
                on_wait: Some(on_wait),
                ..Default::default()
            };
            assert!(with_file_mutex(&place.target, count(&calls), options).await.unwrap_err().is("AbortError"), "{format}");
            assert_eq!((waited.get(), calls.get()), (1, 0));
        }
    });
}

#[test]
fn keeps_posix_ticket_names_readable_by_released_v1_parsers_with_birth_in_a_sidecar() {
    local(async {
        let birth = "darwin:123456789";
        for with_boot in [true, false] {
            let place = place();
            let tickets = place.tickets.clone();
            let task = move || async move {
                let names = list(&tickets);
                assert_eq!(names.len(), 1);
                // Released 0.1.442 only accepts a bare boot UUID.
                let part = names[0].split('.').nth(3).unwrap().to_owned();
                if with_boot {
                    assert_eq!(String::from_utf8(tb_js::hash::from_base64(&part)).unwrap(), CURRENT_BOOT);
                } else {
                    assert_eq!(part, "-");
                }
                let directory = join(&tickets, &names[0]);
                assert_eq!(read(join(&directory, "birth")), birth);
                assert_eq!(read(join(&directory, "number")), "1");
                assert_eq!(list(&directory), ["birth", "number"]);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = |path: &str| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
                    assert_eq!((mode(&tickets), mode(&directory), mode(&join(&directory, "number"))), (0o700, 0o700, 0o600));
                }
                Ok(())
            };
            let reader = reads(epoch(with_boot.then_some(CURRENT_BOOT), Some(birth), None));
            with_file_mutex(&place.target, task, FileMutexOptions { read_epoch: reader, ..Default::default() }).await.unwrap();
            let ticket = seed_ticket(&place.tickets, os::pid(), CURRENT_BOOT, Some("1"), None);
            std::fs::write(join(&ticket, "birth"), birth).unwrap();
            let reader = reads(epoch(Some(CURRENT_BOOT), Some("darwin:999999999"), None));
            enter(&place, FileMutexOptions { wait_timeout_ms: Some(500.0), read_epoch: reader, ..Default::default() }).await.unwrap();
            assert!(list(&place.tickets).is_empty());
        }
    });
}

#[test]
fn numbers_grow_past_any_integer_type() {
    let next = |text: &str| Number(text.into()).next().0;
    assert_eq!(next("0"), "1");
    assert_eq!(next("9"), "10");
    assert_eq!(next("99999999999999999999999999"), "100000000000000000000000000");
    assert_eq!(next("18446744073709551615"), "18446744073709551616");
    assert!(Number("10".into()) > Number("9".into()));
    assert!(Number::parse("0").is_none() && Number::parse("01").is_none() && Number::parse(&"9".repeat(101)).is_none());
    assert!(Number::parse(&"9".repeat(100)).is_some());
}

#[test]
fn rejects_malformed_ticket_names() {
    let host = host_hash();
    let uuid = tb_js::hash::uuid();
    for name in [format!("ticket-v1.0.{host}.-.{uuid}"), format!("ticket-v1.x.{host}.-.{uuid}"), format!("ticket-v1.9007199254740992.{host}.-.{uuid}")] {
        assert_eq!(ticket_owner(&name).unwrap_err().message(), "file_mutex_invalid_ticket_identity");
    }
    let bad = tb_js::hash::base64url("other:1");
    assert_eq!(ticket_owner(&format!("ticket-v1.5.{host}.{bad}.{uuid}")).unwrap_err().message(), "file_mutex_invalid_ticket_epoch");
}

// A releasing process may remove the empty container during recursive mkdir.
fn fail_container(code: &'static str, remaining: u32) -> (Place, Rc<Cell<u32>>, faults::Installed) {
    let (place, calls) = (place(), Rc::new(Cell::new(0)));
    let (container, seen) = (place.tickets.clone(), calls.clone());
    let hook = faults::install(move |op, path| {
        if op != Op::Mkdir || path != container || seen.get() >= remaining {
            return None;
        }
        seen.set(seen.get() + 1);
        faults::fail(JsError::new("injected concurrent empty-container removal").with_code(code))
    });
    (place, calls, hook)
}

#[test]
fn acquires_exactly_once_when_another_process_removes_the_empty_container() {
    local(async {
        let (place, faulted, _hook) = fail_container("ENOENT", 1);
        let calls = Rc::new(Cell::new(0));
        with_file_mutex(&place.target, count(&calls), Default::default()).await.unwrap();
        assert_eq!((faulted.get(), calls.get()), (1, 1));
        with_file_mutex(&place.target, count(&calls), Default::default()).await.unwrap();
        assert_eq!(calls.get(), 2);
    });
}

#[test]
fn does_not_hide_a_non_race_filesystem_denial_or_enter_protected_work() {
    local(async {
        let (place, faulted, _hook) = fail_container("EACCES", 1);
        let calls = Rc::new(Cell::new(0));
        assert!(with_file_mutex(&place.target, count(&calls), Default::default()).await.unwrap_err().has_code("EACCES"));
        assert_eq!((faulted.get(), calls.get()), (1, 0));
    });
}

#[test]
fn bounds_and_cancels_the_retry_of_container_creation() {
    local(async {
        let (place, faulted, hook) = fail_container("ENOENT", 10_000);
        blocked(&place, 20.0, None).await;
        assert!(faulted.get() < 10_000);
        drop(hook);
        let (place, _, _hook) = fail_container("ENOENT", 10_000);
        let controller = AbortController::new();
        let abort = controller.clone();
        tb_js::spawn(async move {
            sleep(20).await;
            abort.abort_with("cancel-create".into())
        });
        let calls = Rc::new(Cell::new(0));
        let error = with_file_mutex(&place.target, count(&calls), FileMutexOptions::signal(Some(controller.signal()))).await.unwrap_err();
        assert_eq!((error.message(), calls.get()), ("cancel-create", 0));
    });
}

// Failures while releasing.
#[derive(Default)]
struct Faults {
    writes: RefCell<HashMap<&'static str, JsError>>,
    removal: RefCell<Option<JsError>>,
    failed: RefCell<Vec<String>>,
}

fn disk_full(phase: &str) -> JsError {
    JsError::new(format!("{phase}: no space left on device")).with_code("ENOSPC")
}

fn install(faults: &Rc<Faults>) -> faults::Installed {
    let state = faults.clone();
    faults::install(move |op, path| {
        let name = tb_js::path::basename(path);
        let in_ticket = tb_js::path::basename(&tb_js::path::dirname(path)).starts_with("ticket-v1.");
        match op {
            Op::Remove if name.starts_with("ticket-v1.") => state.removal.borrow().clone().and_then(faults::fail),
            Op::Open if in_ticket => {
                let error = state.writes.borrow().get(name).cloned()?;
                state.failed.borrow_mut().push(name.to_owned());
                faults::fail(error)
            }
            _ => None,
        }
    })
}

#[test]
fn preserves_the_allocation_error_and_recovers_on_the_next_acquire() {
    local(async {
        for deletion_fails in [false, true] {
            let (place, faults) = (place(), Rc::new(Faults::default()));
            let _hook = install(&faults);
            let (original, calls) = (disk_full("publish number"), Rc::new(Cell::new(0)));
            faults.writes.borrow_mut().insert("number.tmp", original.clone());
            faults.writes.borrow_mut().insert("released", disk_full("release marker"));
            if deletion_fails {
                *faults.removal.borrow_mut() = Some(disk_full("remove ticket"));
            }
            assert!(with_file_mutex(&place.target, count(&calls), Default::default()).await.unwrap_err().same(&original));
            assert_eq!(*faults.failed.borrow(), ["number.tmp", "released"]);
            assert_eq!(calls.get(), 0);
            faults.writes.borrow_mut().clear();
            faults.removal.borrow_mut().take();
            with_file_mutex(&place.target, count(&calls), FileMutexOptions { wait_timeout_ms: Some(500.0), ..Default::default() }).await.unwrap();
            assert_eq!(calls.get(), 1);
            assert!(!std::path::Path::new(&place.tickets).exists());
        }
    });
}

#[test]
fn keeps_a_completed_task_successful_when_marker_creation_fails_but_ticket_deletion_succeeds() {
    local(async {
        let (place, faults) = (place(), Rc::new(Faults::default()));
        let _hook = install(&faults);
        faults.writes.borrow_mut().insert("released", disk_full("release marker"));
        assert_eq!(with_file_mutex(&place.target, || async { Ok("committed") }, Default::default()).await.unwrap(), "committed");
        assert_eq!(*faults.failed.borrow(), ["released"]);
        assert!(!std::path::Path::new(&place.tickets).exists());
    });
}

#[test]
fn preserves_a_task_error_when_its_release_fails_and_retries_only_the_abandoned_ticket() {
    local(async {
        let (place, faults) = (place(), Rc::new(Faults::default()));
        let _hook = install(&faults);
        let original = JsError::new("task failed");
        let task = {
            let (faults, original) = (faults.clone(), original.clone());
            move || async move {
                faults.writes.borrow_mut().insert("released", disk_full("release marker"));
                *faults.removal.borrow_mut() = Some(disk_full("remove ticket"));
                Err::<(), _>(original)
            }
        };
        assert!(with_file_mutex(&place.target, task, Default::default()).await.unwrap_err().same(&original));
        faults.writes.borrow_mut().clear();
        faults.removal.borrow_mut().take();
        enter(&place, FileMutexOptions { wait_timeout_ms: Some(500.0), ..Default::default() }).await.unwrap();
    });
}

#[test]
fn restores_the_released_marker_after_partial_cleanup() {
    local(async {
        let place = place();
        let hook = faults::install(|op, path| {
            if op != Op::Remove || !tb_js::path::basename(path).starts_with("ticket-v1.") {
                return None;
            }
            let _ = std::fs::remove_file(join(path, "released"));
            faults::fail(JsError::new("simulated NTFS deletion pending").with_code("EPERM"))
        });
        enter(&place, Default::default()).await.unwrap();
        let names = list(&place.tickets);
        assert!(names.len() == 1 && names[0].starts_with("ticket-v1."));
        assert_eq!(read(join(&join(&place.tickets, &names[0]), "released")), "");
        drop(hook);
        enter(&place, Default::default()).await.unwrap();
        assert!(!std::path::Path::new(&place.tickets).exists());
    });
}

#[test]
fn separates_the_new_ticket_container_from_a_legacy_recoverers_directory_removal() {
    local(async {
        let place = place();
        std::fs::create_dir(&place.legacy).unwrap();
        let (tickets, legacy) = (place.tickets.clone(), place.legacy.clone());
        let task = move || async move {
            std::fs::remove_dir_all(&legacy).unwrap();
            std::fs::create_dir(&legacy).unwrap();
            std::fs::write(join(&legacy, "legacy-trash"), "").unwrap();
            assert_eq!(read(join(&join(&tickets, &list(&tickets)[0]), "number")), "1");
            Ok(())
        };
        with_file_mutex(&place.target, task, Default::default()).await.unwrap();
    });
}

/// Someone who refuses to wait, such as a history change, gets the lock as soon
/// as the one before has answered.
#[test]
fn a_lock_is_free_when_its_answer_arrives() {
    local(async {
        let place = place();
        let waits = Rc::new(Cell::new(0));
        for _ in 0..50 {
            let seen = waits.clone();
            let on_wait: OnWait = Rc::new(move |_| {
                seen.set(seen.get() + 1);
                Box::pin(async { Ok(()) })
            });
            let target = place.target.clone();
            // Asked for by the task that gets the answer, without a turn in between.
            let asked = Promise::start(async move {
                with_file_mutex(&target, || async { Ok(()) }, Default::default()).await?;
                with_file_mutex(&target, || async { Ok(()) }, FileMutexOptions { on_wait: Some(on_wait), ..Default::default() }).await
            });
            asked.await.unwrap();
        }
        assert_eq!(waits.get(), 0);
    });
}

// Behaviour that only matters here: futures can be dropped and code can panic.
#[test]
fn a_dropped_caller_or_a_panicking_task_never_strands_a_ticket() {
    local(async {
        let place = place();
        let calls = Rc::new(Cell::new(0));
        drop(with_file_mutex(&place.target, count(&calls), Default::default()));
        enter(&place, Default::default()).await.unwrap();
        assert_eq!(calls.get(), 1);
        assert!(with_file_mutex(&place.target, || async { panic!("expected by this test") as Res }, Default::default()).await.is_err());
        enter(&place, FileMutexOptions { wait_timeout_ms: Some(500.0), ..Default::default() }).await.unwrap();
        assert!(!std::path::Path::new(&place.tickets).exists());
        // The entry goes right after the answer.
        for _ in 0..10 {
            tb_js::next_turn().await;
        }
        assert!(IN_PROCESS_QUEUES.with_borrow(HashMap::is_empty));
    });
}
