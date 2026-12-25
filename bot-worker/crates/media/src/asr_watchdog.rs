//! Restarts the local speech recognition service after repeated failures.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::{JsError, Promise, Res, number, time, warn};

use crate::exec::command;
use tb_engine_kit::env::Env;

const DEFAULT_RESTART_AFTER_FAILURES: f64 = 2.0;
const DEFAULT_RESTART_COOLDOWN_MS: f64 = 60_000.0;

/// Starts the repair command, replaced in tests.
pub type SpawnService = Rc<dyn Fn(String) -> LocalFuture<'static, Res>>;

#[derive(Clone, Default)]
pub struct AsrWatchdogOptions {
    pub service_command: Option<String>,
    pub restart_after_failures: Option<f64>,
    pub restart_cooldown_ms: Option<f64>,
    pub now: Option<Rc<dyn Fn() -> i64>>,
    pub spawn_service: Option<SpawnService>,
}

pub struct AsrWatchdog {
    options: AsrWatchdogOptions,
    consecutive_failures: Cell<f64>,
    last_restart_at: Cell<Option<i64>>,
    restart_in_flight: RefCell<Option<Promise<()>>>,
}

fn positive_integer(value: Option<&str>, fallback: f64) -> f64 {
    value.filter(|text| !trim(text).is_empty()).map(number::from_text).filter(|parsed| parsed.fract() == 0.0 && *parsed > 0.0).unwrap_or(fallback)
}

/// The shell and its arguments for the configured command.
pub fn build_asr_service_shell_invocation(service_command: &str) -> (String, [String; if cfg!(windows) { 4 } else { 2 }]) {
    #[cfg(windows)]
    return (tb_engine_kit::env::var("ComSpec").unwrap_or_else(|| "cmd.exe".to_owned()), ["/d", "/s", "/c", service_command].map(str::to_owned));
    #[cfg(not(windows))]
    return ("/bin/sh".to_owned(), ["-lc", service_command].map(str::to_owned));
}

/// Starts the command so that it outlives this process.
fn spawn_detached(service_command: &str) -> Res {
    let (shell, args) = build_asr_service_shell_invocation(service_command);
    let mut command = command(&shell, &args.each_ref().map(String::as_str), None);
    command.kill_on_drop(false);
    #[cfg(unix)]
    // SAFETY: `setsid` is async-signal-safe and touches no memory.
    unsafe {
        command.pre_exec(|| if libc::setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    #[cfg(windows)]
    command.creation_flags(0x0800_0000 | 0x0000_0200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
    // The program is not waited for; the runtime collects it when it ends.
    command.spawn().map(drop).map_err(|error| tb_js::fs::io_error(&error, &format!("spawn {shell}"), None))
}

impl AsrWatchdog {
    pub fn new(options: AsrWatchdogOptions) -> Self {
        Self { options, consecutive_failures: Cell::new(0.0), last_restart_at: Cell::new(None), restart_in_flight: RefCell::new(None) }
    }

    pub fn from_env(env: &Env) -> Self {
        Self::new(AsrWatchdogOptions {
            service_command: env.get("ASR_SERVICE_COMMAND").map(str::to_owned),
            restart_after_failures: Some(positive_integer(env.get("ASR_RESTART_AFTER_FAILURES"), DEFAULT_RESTART_AFTER_FAILURES)),
            restart_cooldown_ms: Some(positive_integer(env.get("ASR_RESTART_COOLDOWN_MS"), DEFAULT_RESTART_COOLDOWN_MS)),
            ..AsrWatchdogOptions::default()
        })
    }

    pub fn record_success(&self) {
        self.consecutive_failures.set(0.0);
    }

    pub async fn record_failure(&self, error: &JsError) {
        self.consecutive_failures.set(self.consecutive_failures.get() + 1.0);
        if self.consecutive_failures.get() >= self.options.restart_after_failures.unwrap_or(DEFAULT_RESTART_AFTER_FAILURES).max(1.0) {
            self.restart(error).await;
        }
    }

    async fn restart(&self, error: &JsError) {
        let Some(service_command) = self.options.service_command.as_deref().map(trim).filter(|text| !text.is_empty()) else { return };
        let now = self.options.now.as_ref().map_or_else(time::now_ms, |now| now());
        let cooldown = self.options.restart_cooldown_ms.unwrap_or(DEFAULT_RESTART_COOLDOWN_MS).max(0.0);
        if self.last_restart_at.get().is_some_and(|last| ((now - last) as f64) < cooldown) {
            return;
        }
        // A caller that gave up leaves its entry behind.
        let running = self.restart_in_flight.borrow().clone().filter(|running| !running.is_settled());
        if let Some(running) = running {
            let _ = running.await;
            return;
        }
        self.last_restart_at.set(Some(now));
        self.consecutive_failures.set(0.0);
        warn!("ASR watchdog starting repair command after failure: {}", error.message());
        let (spawn, service_command) = (self.options.spawn_service.clone(), service_command.to_owned());
        let restart = Promise::start(async move {
            let started = match spawn {
                Some(spawn) => spawn(service_command).await,
                None => spawn_detached(&service_command),
            };
            if let Err(error) = started {
                warn!("ASR watchdog repair command failed to start: {}", error.message());
            }
            Ok(())
        });
        *self.restart_in_flight.borrow_mut() = Some(restart.clone());
        let _ = restart.await;
        self.restart_in_flight.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::local;

    fn watchdog(after: f64, clock: &Rc<Cell<i64>>, started: &Rc<RefCell<Vec<String>>>) -> AsrWatchdog {
        let (clock, started) = (clock.clone(), started.clone());
        AsrWatchdog::new(AsrWatchdogOptions {
            service_command: Some(" restart-asr ".into()),
            restart_after_failures: Some(after),
            restart_cooldown_ms: Some(1000.0),
            now: Some(Rc::new(move || clock.get())),
            spawn_service: Some(Rc::new(move |command| {
                started.borrow_mut().push(command);
                Box::pin(async { Err(JsError::new("no shell")) })
            })),
        })
    }

    #[test]
    fn restarts_after_failures_in_a_row_and_then_waits() {
        local(async {
            let (clock, started) = (Rc::new(Cell::new(10_000)), Rc::default());
            let watchdog = watchdog(2.0, &clock, &started);
            let error = JsError::new("down");
            watchdog.record_failure(&error).await;
            watchdog.record_success();
            watchdog.record_failure(&error).await;
            assert!(started.borrow().is_empty());
            watchdog.record_failure(&error).await;
            assert_eq!(*started.borrow(), ["restart-asr"]);
            for _ in 0..3 {
                watchdog.record_failure(&error).await;
            }
            assert_eq!(started.borrow().len(), 1);
            clock.set(11_000);
            watchdog.record_failure(&error).await;
            assert_eq!(started.borrow().len(), 2);
        });
    }

    #[test]
    fn needs_a_command_and_reads_whole_numbers() {
        local(async {
            let env: Env = [("ASR_SERVICE_COMMAND", "  "), ("ASR_RESTART_AFTER_FAILURES", "1")].into_iter().collect();
            let quiet = AsrWatchdog::from_env(&env);
            quiet.record_failure(&JsError::new("down")).await;
            assert_eq!(quiet.last_restart_at.get(), None);
        });
        for (text, expected) in [("3", 3.0), ("1.5", 2.0), ("0", 2.0), ("x", 2.0), (" ", 2.0)] {
            assert_eq!(positive_integer(Some(text), 2.0), expected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_real_command_runs_in_a_shell_of_its_own() {
        local(async {
            let temp = crate::testing::Temp::new();
            let marker = temp.path("started");
            spawn_detached(&format!("echo yes > '{marker}'")).unwrap();
            for _ in 0..200 {
                if std::fs::read_to_string(&marker).is_ok_and(|text| text == "yes\n") {
                    return;
                }
                time::sleep(25).await;
            }
            panic!("the command did not run");
        });
    }
}
