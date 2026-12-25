//! `cron-native-crash.test.ts` with the original as the other process: the old
//! and the new background share the job file and the locks. Needs the
//! worktree's node_modules and is skipped without them.
#![cfg(unix)]
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;

use tb_js::json::{Value, parse};
use tb_js::time::{iso, now_ms, sleep};
use tb_js::{AbortController, JsError, Promise};
use tb_runtime::cron_scheduler::{CronScheduler, CronSchedulerOptions};
use tb_state::cron_store::{CronJobInput, CronJobRecord, CronStore, RunOnceStatus, RunOnceTrigger, resolve_cron_store_path};
use tb_state::turn_lock::{BridgeTurnLockOptions, with_bridge_turn_lock};

struct Original(Child);

impl Original {
    /// Returns once the original holds what it was asked for.
    fn start(arguments: &[&str]) -> Option<Self> {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
        if !std::path::Path::new(&format!("{root}/node_modules/tsx")).exists() {
            tb_js::warn!("skipped: the node_modules of the worktree are missing");
            return None;
        }
        // Without the wrapper of the tsx command, so that the pid is the owner's.
        let mut process = Command::new("node")
            .args(["--import", "tsx", "bot-worker/vectors/rtparts-live.ts"])
            .args(arguments)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(process.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line, "READY\n");
        Some(Self(process))
    }
    fn pid(&self) -> i64 {
        i64::from(self.0.id())
    }
    fn is_running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
    fn kill(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
    /// Ends its input and waits for it.
    fn finish(&mut self) {
        drop(self.0.stdin.take());
        assert!(self.0.wait().unwrap().success());
    }
}

impl Drop for Original {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Folder(String);

impl Folder {
    fn new() -> Self {
        let path = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("tb-cron-live-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path.to_string_lossy().into_owned())
    }
    fn effects(&self) -> Vec<String> {
        std::fs::read_to_string(format!("{}/effects.txt", self.0)).unwrap_or_default().lines().map(str::to_owned).collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn local<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

fn once(target_ms: i64) -> CronJobInput {
    CronJobInput {
        chat_id: 1,
        user_id: 1,
        cron_expr: "0 9 * * *".into(),
        prompt: "fixture only".into(),
        run_once: Some(true),
        timeout_mins: Some(0),
        target_at: Some(iso(target_ms)),
        ..CronJobInput::default()
    }
}

/// Its jobs leave a line in the same file as those of the original.
fn scheduler(folder: &Folder) -> CronScheduler {
    let file = format!("{}/effects.txt", folder.0);
    CronScheduler::new(CronSchedulerOptions {
        store: Rc::new(CronStore::new(&folder.0, None)),
        executor: Rc::new(move |job: CronJobRecord, _, _| {
            let file = file.clone();
            Box::pin(async move {
                tb_js::fs::write(&file, format!("port {}\n", job.id), None, tb_js::fs::Flag::Append).await?;
                Ok(None)
            })
        }),
        executor_manages_admission: false,
        state_dir: folder.0.clone(),
        instance_name: None,
        log: Some(Rc::new(|_| {})),
        timeout_ms_per_minute: None,
        on_job_failure: None,
    })
}

#[test]
fn never_replays_a_job_whose_original_owner_was_killed() {
    local(async {
        let folder = Folder::new();
        let store = CronStore::new(&folder.0, None);
        let job = store.add(once(now_ms() - 1000)).await.unwrap();
        let Some(mut owner) = Original::start(&["run-job", &folder.0, &job.id]) else { return };
        let claimed = store.get(&job.id).await.unwrap().unwrap();
        let claim = claimed.run_once_execution.unwrap();
        assert_eq!((claimed.enabled, claim.status, claim.pid), (false, RunOnceStatus::Started, owner.pid()));
        // A second scheduler must also preserve the claim while the owner is alive.
        let observer = scheduler(&folder);
        observer.start().await.unwrap();
        assert!(!observer.run_job_now(&job.id).await.unwrap());
        observer.stop().await.unwrap();
        assert_eq!(store.get(&job.id).await.unwrap().unwrap().run_once_execution.unwrap().status, RunOnceStatus::Started);
        owner.kill();
        for _ in 0..2 {
            // A further restart must not duplicate the recovery record.
            let fresh = scheduler(&folder);
            fresh.start().await.unwrap();
            fresh.refresh().await.unwrap();
            assert!(!fresh.run_job_now(&job.id).await.unwrap());
            let saved = store.get(&job.id).await.unwrap().unwrap();
            assert!(!saved.enabled && saved.failure_count == 0 && saved.last_error.unwrap().contains("结果未确认"));
            assert_eq!(saved.run_once_execution.unwrap().status, RunOnceStatus::Unknown);
            assert_eq!(saved.run_history.len(), 1);
            fresh.stop().await.unwrap();
        }
        assert_eq!(folder.effects(), [format!("original {}", job.id)]);
    });
}

#[test]
fn both_backgrounds_together_run_every_job_once() {
    local(async {
        let folder = Folder::new();
        let store = CronStore::new(&folder.0, None);
        // Read by the original when it starts, and due while both are running.
        let first = now_ms() + 5000;
        let mut ids = Vec::new();
        for index in 0..45 {
            let target = if index % 9 == 0 { first } else { first + index * 40 };
            ids.push(store.add(once(target)).await.unwrap().id);
        }
        let port = scheduler(&folder);
        port.start().await.unwrap();
        let Some(mut original) = Original::start(&["schedule", &folder.0]) else { return };
        assert!(now_ms() < first, "the original started too late");
        let file = resolve_cron_store_path(&folder.0);
        for _ in 0..600 {
            sleep(100).await;
            let saved = parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
            let done = |job: &Value| job.get("lastSuccessAt").is_some() && job.get("runOnceExecution").is_none();
            if saved["jobs"].as_array().unwrap().iter().all(done) {
                break;
            }
        }
        port.stop().await.unwrap();
        original.finish();
        let mut effects = folder.effects();
        let count = |who: &str| effects.iter().filter(|line| line.starts_with(who)).count();
        println!("original ran {}, the port ran {}", count("original"), count("port"));
        assert!(count("original") > 0 && count("port") > 0);
        effects.iter_mut().for_each(|line| *line = line.split(' ').nth(1).unwrap().to_owned());
        effects.sort();
        ids.sort();
        assert_eq!(effects, ids);
        for job in store.list().await.unwrap() {
            assert!(!job.enabled && job.failure_count == 0 && job.last_error.is_none() && job.run_once_execution.is_none());
            assert_eq!(job.run_history.len(), 1);
        }
    });
}

#[test]
fn a_wait_for_the_turn_lock_of_the_original_can_be_cancelled_and_ends_with_its_owner() {
    local(async {
        let session = format!("native-lock:{}", tb_js::hash::uuid());
        let Some(mut owner) = Original::start(&["turn-lock", &session]) else { return };
        let (abort, waited, entered) = (AbortController::new(), Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        let options = |signal| {
            let waited = waited.clone();
            BridgeTurnLockOptions {
                signal,
                wait_notify_after_ms: Some(10),
                on_wait: Some(Rc::new(move |_| {
                    waited.set(true);
                    Box::pin(async { Ok(()) })
                })),
                ..BridgeTurnLockOptions::default()
            }
        };
        let task = || {
            let entered = entered.clone();
            move || async move {
                entered.set(true);
                Ok("recovered")
            }
        };
        let pending = Promise::start(with_bridge_turn_lock(&session, task(), options(Some(abort.signal()))));
        while !waited.get() {
            sleep(5).await;
        }
        abort.abort_with(JsError::new("cancel fixture wait"));
        assert_eq!(pending.await.unwrap_err().message(), "cancel fixture wait");
        assert!(!entered.get() && owner.is_running());
        let next = Promise::start(with_bridge_turn_lock(&session, task(), options(None)));
        sleep(60).await;
        assert!(!entered.get());
        owner.kill();
        assert_eq!(next.await.unwrap(), "recovered");
        assert!(entered.get());
    });
}

#[test]
fn a_claim_blocked_by_the_original_can_be_cancelled_without_disturbing_it() {
    local(async {
        let folder = Folder::new();
        let store = CronStore::new(&folder.0, None);
        let job = store.add(once(4_070_908_800_000)).await.unwrap();
        let file = resolve_cron_store_path(&folder.0);
        let Some(mut owner) = Original::start(&["file-mutex", &file]) else { return };
        let controller = AbortController::new();
        let failure: Rc<RefCell<Option<JsError>>> = Rc::default();
        let claim = Promise::start({
            let (store, id, revision, signal) = (store.clone(), job.id.clone(), job.updated_at.clone(), controller.signal());
            async move { store.claim_run_once(&id, &revision, RunOnceTrigger::Scheduled, Some(signal)).await }
        });
        tb_js::spawn({
            let (claim, failure) = (claim.clone(), failure.clone());
            async move { *failure.borrow_mut() = claim.await.err() }
        });
        let tickets = || {
            std::fs::read_dir(format!("{file}.mutex.lock"))
                .unwrap()
                .filter(|entry| entry.as_ref().unwrap().file_name().to_string_lossy().starts_with("ticket-v1."))
                .count()
        };
        for attempt in 0.. {
            if tickets() == 2 {
                break;
            }
            assert!(attempt < 2000, "never queued");
            sleep(5).await;
        }
        controller.abort_with(JsError::new("cancel foreign-lock claim"));
        let settled = async {
            while failure.borrow().is_none() {
                sleep(5).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_millis(500), settled).await.expect("the claim still waits");
        assert_eq!(failure.borrow().as_ref().unwrap().message(), "cancel foreign-lock claim");
        assert!(owner.is_running());
        owner.kill();
        let saved = CronStore::new(&folder.0, None).get(&job.id).await.unwrap().unwrap();
        assert!(saved.enabled && saved.failure_count == 0 && saved.run_once_execution.is_none());
    });
}
