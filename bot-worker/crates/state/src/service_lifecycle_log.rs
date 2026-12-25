//! `service.lifecycle.log.jsonl`: starts, stops and crashes of the service.
use std::cell::Cell;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tb_js::{Map, Value, obj};

use crate::files::join;
use crate::log_redaction::redact_log_metadata;
use crate::os;
use crate::secret_redaction::redact_secrets;

pub const SERVICE_LIFECYCLE_LOG_FILE: &str = "service.lifecycle.log.jsonl";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceLifecycleEventType {
    ServiceStarting,
    ServiceStarted,
    ServiceStopped,
    ServiceStartupMaintenance,
    ServiceCliUpdateRestart,
    ServiceShutdownCleanup,
    ServiceFatal,
    ProcessSignal,
    ProcessExit,
    ProcessUncaughtException,
    ProcessUnhandledRejection,
}

impl ServiceLifecycleEventType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ServiceStarting => "service.starting",
            Self::ServiceStarted => "service.started",
            Self::ServiceStopped => "service.stopped",
            Self::ServiceStartupMaintenance => "service.startup_maintenance",
            Self::ServiceCliUpdateRestart => "service.cli_update_restart",
            Self::ServiceShutdownCleanup => "service.shutdown_cleanup",
            Self::ServiceFatal => "service.fatal",
            Self::ProcessSignal => "process.signal",
            Self::ProcessExit => "process.exit",
            Self::ProcessUncaughtException => "process.uncaught_exception",
            Self::ProcessUnhandledRejection => "process.unhandled_rejection",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ServiceLifecycleEvent {
    pub kind: ServiceLifecycleEventType,
    pub instance_name: String,
    /// `Some(true)` is "success", `Some(false)` is "error".
    pub success: Option<bool>,
    pub detail: Option<String>,
    pub metadata: Option<Map<String, Value>>,
}

impl ServiceLifecycleEvent {
    pub fn new(kind: ServiceLifecycleEventType, instance_name: impl Into<String>) -> Self {
        Self { kind, instance_name: instance_name.into(), success: None, detail: None, metadata: None }
    }
}

/// Blocks shortly, so that it also works while the process is ending.
/// Lifecycle logging must never take the bot down: failures are ignored.
pub fn append_service_lifecycle_event_sync(state_dir: &str, event: &ServiceLifecycleEvent) {
    // Defense-in-depth: a thrown error's message can carry a bearer token or a
    // `*_secret=...` assignment, and lifecycle events persist verbatim to disk.
    let record = obj! {
        "timestamp": tb_js::time::now_iso(),
        "pid": os::pid(),
        "ppid": os::parent_pid(),
        "type": event.kind.as_str(),
        "instanceName": event.instance_name,
        "outcome" ?: event.success.map(|success| if success { "success" } else { "error" }),
        "detail" ?: event.detail.as_deref().map(redact_secrets),
        "metadata" ?: event.metadata.as_ref().map(redact_log_metadata),
    };
    let line = format!("{}\n", tb_js::json::stringify(&record));
    // 0700/0600: the lifecycle log records instance names, pids and error detail.
    let mut directory = std::fs::DirBuilder::new();
    directory.recursive(true);
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        directory.mode(0o700);
        options.mode(0o600);
    }
    let _ = directory
        .create(state_dir)
        .and_then(|()| options.open(join(state_dir, SERVICE_LIFECYCLE_LOG_FILE)))
        .and_then(|mut file| file.write_all(line.as_bytes()));
}

thread_local!(static EXPECTED: Cell<bool> = const { Cell::new(false) });

/// Runs code from a library that may panic on bad input. The panic becomes
/// `None` and is neither printed nor recorded as a crash of the service.
pub fn contain_panic<T>(work: impl FnOnce() -> T) -> Option<T> {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            EXPECTED.set(self.0);
        }
    }
    let _restore = Restore(EXPECTED.replace(true));
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).ok()
}

/// Stops recording when dropped.
pub struct CrashMonitor(Arc<AtomicBool>);

impl Drop for CrashMonitor {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// Records every panic, the counterpart of Node's uncaught exception, and
/// leaves its outcome to the code that already handles it. There is no
/// unhandled rejection here: an ignored `Err` is visible to the compiler.
#[must_use = "dropping the monitor stops it"]
pub fn monitor_service_crashes(state_dir: &str, instance_name: &str, channel: &str) -> CrashMonitor {
    let active = Arc::new(AtomicBool::new(true));
    let previous = std::panic::take_hook();
    let (enabled, state_dir) = (active.clone(), state_dir.to_owned());
    let (instance_name, channel) = (instance_name.to_owned(), channel.to_owned());
    std::panic::set_hook(Box::new(move |info| {
        if EXPECTED.try_with(Cell::get).unwrap_or(false) {
            return;
        }
        if enabled.load(Ordering::Relaxed) {
            let detail = info.payload().downcast_ref::<&str>().map(|text| (*text).to_owned()).or_else(|| info.payload().downcast_ref::<String>().cloned());
            append_service_lifecycle_event_sync(
                &state_dir,
                &ServiceLifecycleEvent {
                    kind: ServiceLifecycleEventType::ProcessUncaughtException,
                    instance_name: instance_name.clone(),
                    success: Some(false),
                    detail: Some(detail.unwrap_or_default()),
                    metadata: Some(Map::from_iter([("channel".to_owned(), channel.as_str().into())])),
                },
            );
        }
        previous(info);
    }));
    CrashMonitor(active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::temp;
    use tb_js::json;
    use tb_js::json::ValueExt;

    fn lines(root: &str) -> Vec<Value> {
        std::fs::read_to_string(join(root, SERVICE_LIFECYCLE_LOG_FILE)).unwrap().lines().map(|line| tb_js::json::parse(line).unwrap()).collect()
    }

    #[test]
    fn redacts_nested_secrets_while_retaining_recovery_diagnostics() {
        let root = temp("lifecycle");
        let metadata = json!({
            "channel": "gateway", "uncleanBoots": 3, "exitCode": -1, "recoverySkipped": true,
            "token": 424242, "apiKey": { "id": "object-secret" }, "nested": { "error": "Bearer nested-secret" }, "argv": ["--token=argv-secret"],
        });
        append_service_lifecycle_event_sync(
            root.path(),
            &ServiceLifecycleEvent {
                detail: Some("Authorization: Basic fixture-base64".into()),
                metadata: metadata.as_object().cloned(),
                ..ServiceLifecycleEvent::new(ServiceLifecycleEventType::ServiceFatal, "test-bot")
            },
        );
        append_service_lifecycle_event_sync(root.path(), &ServiceLifecycleEvent::new(ServiceLifecycleEventType::ProcessSignal, "test-bot"));
        let events = lines(root.path());
        assert_eq!(events.len(), 2);
        let keys: Vec<&String> = events[0].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["timestamp", "pid", "ppid", "type", "instanceName", "detail", "metadata"]);
        assert_eq!(events[0].i64_prop("pid"), Some(os::pid()));
        assert!(events[0].i64_prop("ppid").is_some_and(|pid| pid > 0));
        assert_eq!(events[0].str_prop("detail"), Some("Authorization: [redacted]"));
        assert_eq!(
            events[0]["metadata"],
            json!({
                "channel": "gateway", "uncleanBoots": 3, "exitCode": -1, "recoverySkipped": true,
                "token": "[redacted]", "apiKey": "[redacted]", "nested": { "error": "Bearer [redacted]" }, "argv": ["--token=[redacted]"],
            })
        );
        append_service_lifecycle_event_sync("/dev/null/not-a-directory", &ServiceLifecycleEvent::new(ServiceLifecycleEventType::ServiceStarting, "x"));
    }

    #[test]
    fn records_unexpected_panics_only() {
        let root = temp("lifecycle-crash");
        let monitor = monitor_service_crashes(root.path(), "bot6", "gateway");
        assert_eq!(contain_panic(|| -> u8 { panic!("library") }), None);
        let crash = |text: &'static str| std::thread::spawn(move || panic!("{text} token=abc")).join().unwrap_err();
        crash("expected by this test");
        drop(monitor);
        crash("not recorded");
        let events: Vec<Value> =
            lines(root.path()).into_iter().filter(|event| event.str_prop("detail").is_some_and(|detail| detail.contains("token"))).collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].str_prop("type"), Some("process.uncaught_exception"));
        assert_eq!(events[0].str_prop("detail"), Some("expected by this test token=[redacted]"));
        assert_eq!(events[0]["metadata"], json!({ "channel": "gateway" }));
    }
}
