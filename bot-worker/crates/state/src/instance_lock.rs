//! One running service per state directory.
use std::cell::Cell;
use std::rc::Rc;

use tb_js::fs::{Flag, is_missing};
use tb_js::json::{ValueExt, stringify_pretty};
use tb_js::{JsError, Res, Value, bail, obj, warn};

use crate::file_mutex::{FileMutexOptions, with_file_mutex};
use crate::files::{self, join};
use crate::instance_lock_schema::{boot_id_schema, instance_lock_record_schema, process_birth_schema};
use crate::os;
use crate::process_epoch::{EpochReader, ProcessEpoch, default_reader};
use crate::state_permissions::{STATE_DIR_MODE, STATE_FILE_MODE, ensure_state_dir_permissions};

const INSTANCE_LOCK_FILENAME: &str = "instance.lock.json";

pub struct InstanceLockHandle {
    pub file_path: String,
    pub pid: i64,
    /// True when acquiring required removing a stale lock left by a dead (or
    /// corrupt) previous owner, so the previous run ended WITHOUT a clean
    /// release. The restart-loop breaker keys on this.
    pub recovered_stale: bool,
    token: String,
}

fn process_alive(pid: i64) -> Res<bool> {
    match os::probe(pid) {
        Ok(()) => Ok(true),
        Err(error) if error.has_code("ESRCH") => Ok(false),
        Err(error) if error.has_code("EPERM") => Ok(true),
        Err(error) => Err(error),
    }
}

pub type ProcessAlive = Rc<dyn Fn(i64) -> bool>;

#[derive(Clone, Default)]
pub struct OwnerCheck {
    pub process_alive: Option<ProcessAlive>,
    pub read_epoch: Option<EpochReader>,
    pub current_epoch: Option<ProcessEpoch>,
}

/// Read-only owner check of a lock record as it stands in the file: no
/// directory creation, lock replacement or repair. Missing epoch evidence
/// stays conservative; a proven mismatch is stale.
pub async fn is_instance_lock_owner_alive(record: &Value, options: OwnerCheck) -> Res<bool> {
    let Some(pid) = record.i64_prop("pid") else {
        return Err(JsError::type_error("The \"pid\" argument must be of type number.").with_code("ERR_INVALID_ARG_TYPE"));
    };
    let alive = match &options.process_alive {
        Some(check) => check(pid),
        None => process_alive(pid)?,
    };
    if !alive {
        return Ok(false);
    }
    // Service recovery also calls this with raw lock JSON. Invalid optional
    // epochs are missing evidence, never proof that a live PID is stale.
    let clean = |schema: tb_js::z::Schema, value: Option<&Value>| -> Res<Option<String>> {
        Ok(schema.parse_opt(value)?.and_then(|value| value.as_str().map(str::to_owned)))
    };
    let boot_id = clean(boot_id_schema(), record.prop("bootId"))?;
    let process_birth = clean(process_birth_schema(), record.prop("processBirth"))?;
    let read_epoch = options.read_epoch.unwrap_or_else(default_reader);
    let current = match options.current_epoch {
        Some(epoch) => epoch,
        None => read_epoch(os::pid()).await.unwrap_or_default(),
    };
    let current_boot = clean(boot_id_schema(), current.boot_id.map(Value::from).as_ref())?;
    if boot_id.is_some() && current_boot.is_some() && boot_id != current_boot {
        return Ok(false);
    }
    if process_birth.is_some() {
        let observed = read_epoch(pid).await.unwrap_or_default();
        let observed_birth = clean(process_birth_schema(), observed.process_birth.map(Value::from).as_ref())?;
        if observed_birth.is_some() && process_birth != observed_birth {
            return Ok(false);
        }
    }
    Ok(true)
}

fn check_record(contents: &str) -> Res<Value> {
    match instance_lock_record_schema().ok(&tb_js::json::parse(contents)?) {
        Some(record) => Ok(record),
        None => bail!("invalid instance lock"),
    }
}

async fn read_lock_record(path: &str) -> Res<Option<Value>> {
    match files::read_text(path).await {
        Ok(contents) => check_record(&contents).map(Some),
        Err(error) if is_missing(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn format_lock_record(pid: i64, token: &str, epoch: &ProcessEpoch) -> String {
    stringify_pretty(&obj! {
        "pid": pid,
        "token": token,
        "acquiredAt": tb_js::time::now_iso(),
        "bootId" ?: epoch.boot_id.as_deref(),
        "machineId" ?: epoch.machine_id.as_deref(),
        "processBirth" ?: epoch.process_birth.as_deref(),
    })
}

async fn write_exclusive_lock(path: &str, record: &str) -> Res {
    files::write(path, record, STATE_FILE_MODE, Flag::CreateNew).await
}

pub fn resolve_instance_lock_path(state_dir: &str) -> String {
    join(state_dir, INSTANCE_LOCK_FILENAME)
}

pub async fn acquire_instance_lock(state_dir: &str) -> Res<InstanceLockHandle> {
    acquire_instance_lock_as(state_dir, os::pid(), None).await
}

pub async fn acquire_instance_lock_as(state_dir: &str, pid: i64, read_epoch: Option<EpochReader>) -> Res<InstanceLockHandle> {
    files::mkdirp(state_dir, STATE_DIR_MODE).await?;
    // Service boot hook: repair any state dir/files an older build created 0755/0644
    // before this process starts writing bot tokens and sessions into them.
    ensure_state_dir_permissions(state_dir).await;

    let file_path = resolve_instance_lock_path(state_dir);
    let token = tb_js::hash::uuid();
    let read_epoch = read_epoch.unwrap_or_else(default_reader);
    let epoch = read_epoch(pid).await.unwrap_or_default();
    let record = format_lock_record(pid, &token, &epoch);
    let recovered_stale = Rc::new(Cell::new(false));

    // First creation must share the recovery mutex too: exclusive creation
    // exposes an empty file before its contents finish writing. A contender must
    // never classify that still-active writer as a corrupt stale owner.
    let task = {
        let (path, recovered) = (file_path.clone(), recovered_stale.clone());
        move || async move {
            match write_exclusive_lock(&path, &record).await {
                Err(error) if error.has_code("EEXIST") => {}
                other => return other,
            }
            match read_lock_record(&path).await {
                Ok(Some(existing)) => {
                    let check = OwnerCheck { read_epoch: Some(read_epoch), current_epoch: Some(epoch), ..OwnerCheck::default() };
                    if is_instance_lock_owner_alive(&existing, check).await? {
                        bail!("Instance lock already held by pid {}", existing.i64_prop("pid").unwrap_or_default());
                    }
                }
                Ok(None) => {}
                Err(error) if error.is("SyntaxError") || error.message() == "invalid instance lock" => {}
                Err(error) => return Err(error),
            }
            files::rm_file(&path).await?;
            write_exclusive_lock(&path, &record).await?;
            recovered.set(true);
            Ok(())
        }
    };
    with_file_mutex(&format!("{file_path}.acquire"), task, FileMutexOptions::default()).await?;
    Ok(InstanceLockHandle { file_path, pid, recovered_stale: recovered_stale.get(), token })
}

impl InstanceLockHandle {
    fn owns(&self, record: &Value) -> bool {
        record.i64_prop("pid") == Some(self.pid) && record.str_prop("token") == Some(&self.token)
    }

    pub async fn release(&self) -> Res {
        match read_lock_record(&self.file_path).await? {
            Some(current) if self.owns(&current) => files::rm_file(&self.file_path).await,
            _ => Ok(()),
        }
    }

    /// For the last moments of the process. A failure is only logged.
    pub fn release_sync(&self) {
        let path = std::path::Path::new(&self.file_path);
        let result = std::fs::read(path)
            .map_err(|error| tb_js::fs::io_error(&error, "open", Some(path)))
            .and_then(|bytes| tb_js::json::parse(&String::from_utf8_lossy(&bytes)))
            .and_then(|current| match instance_lock_record_schema().accepts(&current) && self.owns(&current) {
                true => std::fs::remove_file(path).map_err(|error| tb_js::fs::io_error(&error, "unlink", Some(path))),
                false => Ok(()),
            });
        if let Err(error) = result {
            warn!("Failed to release instance lock synchronously at {}: {}", self.file_path, error.message());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{Op, faults};
    use crate::testing::{list, local, sleep, temp};
    use tb_js::{Deferred, json};

    const FIRST: &str = "darwin:11111111-1111-4111-8111-111111111111";
    const SECOND: &str = "darwin:22222222-2222-4222-8222-222222222222";

    fn reads(boot: Option<&str>, birth: Option<&str>) -> EpochReader {
        let epoch = ProcessEpoch { boot_id: boot.map(Into::into), machine_id: None, process_birth: birth.map(Into::into) };
        Rc::new(move |_| {
            let epoch = epoch.clone();
            Box::pin(async move { Ok(epoch) })
        })
    }

    #[test]
    fn normalizes_raw_optional_epochs_before_making_a_read_only_live_owner_decision() {
        local(async {
            let options = OwnerCheck {
                process_alive: Some(Rc::new(|_| true)),
                read_epoch: Some(reads(Some(FIRST), Some("win32:130000000000000000"))),
                current_epoch: None,
            };
            for record in [
                json!({ "pid": os::pid(), "bootId": "invalid", "processBirth": "invalid" }),
                json!({ "pid": os::pid(), "bootId": FIRST.to_uppercase().replace("DARWIN", "darwin") }),
                json!({ "pid": os::pid(), "processBirth": "invalid" }),
            ] {
                assert!(is_instance_lock_owner_alive(&record, options.clone()).await.unwrap(), "{record}");
            }
        });
    }

    #[test]
    fn recovers_only_locks_whose_owner_is_proven_gone() {
        local(async {
            let old = Some("win32:130000000000000000");
            // (stored, observed, recovered)
            let cases = [
                (json!({ "bootId": FIRST }), (Some(SECOND), None), true),
                (json!({ "bootId": FIRST }), (Some(FIRST), None), false),
                (json!({ "bootId": FIRST }), (None, None), false),
                (json!({}), (Some(SECOND), None), false),
                (json!({ "processBirth": old }), (None, Some("win32:140000000000000000")), true),
                (json!({ "processBirth": old }), (None, old), false),
                (json!({ "bootId": 123, "processBirth": "invalid" }), (Some(SECOND), None), false),
            ];
            for (stored, (boot, birth), recover) in cases {
                let root = temp("instance-epoch");
                let path = resolve_instance_lock_path(root.path());
                let mut original = json!({ "pid": os::pid(), "token": "previous-owner", "acquiredAt": "1900-01-01T00:00:00.000Z" });
                tb_js::json::assign(original.as_object_mut().unwrap(), stored.as_object().unwrap());
                let text = original.to_string();
                std::fs::write(&path, &text).unwrap();
                let result = acquire_instance_lock_as(root.path(), os::pid(), Some(reads(boot, birth))).await;
                if recover {
                    let handle = result.unwrap();
                    assert!(handle.recovered_stale);
                    let written = tb_js::json::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
                    assert_eq!((written.str_prop("bootId"), written.str_prop("processBirth")), (boot, birth));
                    handle.release().await.unwrap();
                    assert!(list(root.path()).is_empty());
                } else {
                    assert_eq!(result.err().unwrap().message(), format!("Instance lock already held by pid {}", os::pid()));
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
                }
            }
        });
    }

    #[test]
    fn replaces_stale_and_corrupt_locks_but_not_live_ones() {
        local(async {
            let me = os::pid();
            // (file contents, recovered; None when refused)
            let cases = [
                (None, Some(false)),
                (Some(json!({ "pid": 99_999_999, "token": "stale-token", "acquiredAt": "2026-04-08T00:00:00.000Z" }).to_string()), Some(true)),
                (Some(json!({ "pid": me, "token": "live-token", "acquiredAt": "2026-04-08T00:00:00.000Z" }).to_string()), None),
                (Some(json!({ "pid": me, "token": "live-token", "acquiredAt": "2026-04-08T00:00:00Z" }).to_string()), None),
                (Some(json!({ "pid": me, "token": "live-token", "acquiredAt": "not-a-timestamp" }).to_string()), Some(true)),
                (Some("{bad json\n".to_owned()), Some(true)),
            ];
            for (contents, expected) in cases {
                let root = temp("instance");
                let path = resolve_instance_lock_path(root.path());
                if let Some(contents) = &contents {
                    std::fs::write(&path, contents).unwrap();
                }
                let result = acquire_instance_lock(root.path()).await;
                assert_eq!(result.as_ref().ok().map(|lock| lock.recovered_stale), expected, "{contents:?}");
                if let Ok(lock) = result {
                    let written = tb_js::json::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
                    assert_eq!(written.i64_prop("pid"), Some(me));
                    lock.release_sync();
                    assert!(!std::path::Path::new(&path).exists());
                }
            }
        });
    }

    #[test]
    fn allows_only_one_winner_when_many_starters_race_to_replace_the_same_stale_lock() {
        local(async {
            let root = temp("instance-race");
            let stale = json!({ "pid": 99_999_999, "token": "stale-token", "acquiredAt": "2026-04-08T00:00:00.000Z" });
            std::fs::write(resolve_instance_lock_path(root.path()), stale.to_string()).unwrap();
            let results = futures_util::future::join_all((0..12).map(|_| acquire_instance_lock(root.path()))).await;
            let winners: Vec<_> = results.into_iter().filter_map(Result::ok).collect();
            assert_eq!(winners.len(), 1);
            winners[0].release().await.unwrap();
        });
    }

    #[test]
    fn swallows_sync_release_failures() {
        local(async {
            let root = temp("instance-sync");
            let lock = acquire_instance_lock(root.path()).await.unwrap();
            std::fs::write(&lock.file_path, "{bad json\n").unwrap();
            lock.release_sync();
            assert_eq!(list(root.path()), [INSTANCE_LOCK_FILENAME]);
        });
    }

    #[test]
    fn never_treats_a_fresh_owners_incomplete_write_as_a_stale_lock() {
        local(async {
            let root = temp("instance-admission");
            let (opened, resume) = (Deferred::<()>::new(), Deferred::<()>::new());
            let paused = Cell::new(false);
            let _hook = {
                let (opened, resume) = (opened.clone(), resume.promise());
                faults::install(move |op, path| {
                    if op != Op::Write || !path.ends_with(INSTANCE_LOCK_FILENAME) || paused.replace(true) {
                        return None;
                    }
                    let (opened, resume) = (opened.clone(), resume.clone());
                    Some(Box::pin(async move {
                        opened.resolve(());
                        let _ = resume.await;
                        None
                    }))
                })
            };
            let start = || {
                let state = root.path().to_owned();
                tb_js::Promise::start(async move { acquire_instance_lock(&state).await.map(Rc::new) })
            };
            let first = start();
            opened.promise().await.unwrap();
            let second = start();
            sleep(150).await;
            resume.resolve(());
            let owner = first.await.unwrap();
            assert_eq!(second.await.err().unwrap().message(), format!("Instance lock already held by pid {}", os::pid()));
            owner.release().await.unwrap();
        });
    }
}
