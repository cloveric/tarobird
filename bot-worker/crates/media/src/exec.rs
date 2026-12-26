//! Short-lived helper programs: ffmpeg, ffprobe, speech recognition.
use std::cell::{Cell, RefCell};
use std::process::Stdio;
use std::time::Duration;

use tb_js::string::trim;
use tb_js::{AbortSignal, JsError, Res};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

use tb_engine_kit::env::Env;

/// `maxBuffer` of `execFile`, for each stream.
const MAX_OUTPUT: usize = 1024 * 1024;

#[derive(Default)]
pub struct ExecOptions<'a> {
    /// The environment of this process when absent.
    pub env: Option<&'a Env>,
    pub timeout_ms: Option<u64>,
    pub signal: Option<&'a AbortSignal>,
}

/// A program without a console window, with nothing inherited by accident.
pub fn command(file: &str, args: &[&str], env: Option<&Env>) -> Command {
    let mut command = Command::new(file);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    if let Some(env) = env {
        command.env_clear().envs(env.iter());
    }
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    command
}

/// `child.kill("SIGTERM")`. Windows has no signals and ends the program.
pub fn terminate(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
        // SAFETY: `id` is empty once the child was reaped, so this is the child.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    #[cfg(windows)]
    let _ = child.start_kill();
}

/// A helper may ignore SIGTERM. Bound the grace period even on abort,
/// when the caller has already left and only this task owns the child.
async fn reap(mut child: Child) {
    if tokio::time::timeout(Duration::from_secs(1), child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
}

enum Stop {
    Aborted,
    TimedOut,
    TooLong(&'static str),
}

/// `execFile(file, args, { windowsHide: true, … })` as text. The error of a
/// program that ended badly is what it wrote to stderr; its cause is the
/// original error, with a code such as `ENOENT` when it did not start.
pub async fn exec_text(file: &str, args: &[&str], options: ExecOptions<'_>) -> Res<String> {
    let mut command = command(file, args, options.env);
    // Node leaves an input pipe open until the program ends.
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if options.signal.is_some_and(AbortSignal::is_aborted) {
        return Err(wrap(aborted(), ""));
    }
    let mut child = command.spawn().map_err(|error| {
        let code = tb_js::fs::io_error(&error, "spawn", None).code().unwrap_or("UNKNOWN").to_owned();
        wrap(JsError::new(format!("spawn {file} {code}")).with_code(code), "")
    })?;
    let _input = child.stdin.take();
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let (output, errors) = (RefCell::default(), RefCell::default());
    let ended = Cell::new(None);
    let stop = {
        let finished = async {
            let status = async {
                ended.set(Some(child.wait().await));
                Ok(())
            };
            tokio::try_join!(collect(stdout, &output, "stdout"), collect(stderr, &errors, "stderr"), status)
        };
        tokio::select! {
            biased;
            _ = cancelled(options.signal) => Some(Stop::Aborted),
            result = finished => result.err().map(Stop::TooLong),
            () = expired(options.timeout_ms) => Some(Stop::TimedOut),
        }
    };
    let text = |bytes: &RefCell<Vec<u8>>| String::from_utf8_lossy(&bytes.borrow()).into_owned();
    if let Some(stop) = stop {
        let status = ended.take();
        if status.is_none() {
            terminate(&mut child);
            if matches!(stop, Stop::Aborted) {
                tb_js::spawn(reap(child));
            } else {
                reap(child).await;
            }
        }
        if matches!(stop, Stop::TimedOut) && matches!(status, Some(Ok(status)) if status.success()) {
            // The program itself is done; only something it started still holds the pipes.
            return Ok(text(&output));
        }
        let error = match stop {
            Stop::Aborted => aborted(),
            Stop::TimedOut => failed(file, args, &text(&errors)),
            Stop::TooLong(name) => JsError::class(&["RangeError"], format!("{name} maxBuffer length exceeded")).with_code("ERR_CHILD_PROCESS_STDIO_MAXBUFFER"),
        };
        return Err(wrap(error, &text(&errors)));
    }
    match ended.take() {
        Some(Ok(status)) if status.success() => Ok(text(&output)),
        _ => Err(wrap(failed(file, args, &text(&errors)), &text(&errors))),
    }
}

/// Node's `AbortError`, which `execFile` and `http.request` report whatever
/// the reason of the signal is.
pub fn aborted() -> JsError {
    JsError::class(&["AbortError"], "The operation was aborted").with_code("ABORT_ERR")
}

fn failed(file: &str, args: &[&str], stderr: &str) -> JsError {
    let command = std::iter::once(&file).chain(args).copied().collect::<Vec<_>>().join(" ");
    let details = if stderr.is_empty() { String::new() } else { format!("\n{stderr}") };
    JsError::new(format!("Command failed: {command}{details}"))
}

fn wrap(error: JsError, stderr: &str) -> JsError {
    let message = match trim(stderr) {
        "" => error.message(),
        text => text,
    };
    JsError::new(message).with_cause(error)
}

pub async fn cancelled(signal: Option<&AbortSignal>) -> JsError {
    match signal {
        Some(signal) => signal.cancelled().await,
        None => std::future::pending().await,
    }
}

async fn expired(ms: Option<u64>) {
    match ms {
        Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
        None => std::future::pending().await,
    }
}

/// Reads to the end, or fails with the stream's name when it is too long.
async fn collect(stream: Option<impl AsyncRead + Unpin>, into: &RefCell<Vec<u8>>, name: &'static str) -> Result<(), &'static str> {
    let Some(mut stream) = stream else { return Ok(()) };
    let mut buffer = vec![0; 8192];
    loop {
        let count = stream.read(&mut buffer).await.unwrap_or(0);
        if count == 0 {
            return Ok(());
        }
        let mut into = into.borrow_mut();
        let room = MAX_OUTPUT - into.len();
        into.extend_from_slice(&buffer[..count.min(room)]);
        if count > room {
            return Err(name);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::local;
    use tb_js::AbortController;

    async fn shell(script: &str, options: ExecOptions<'_>) -> Res<String> {
        exec_text("/bin/sh", &["-c", script], options).await
    }

    #[test]
    fn reports_output_failure_and_missing_programs() {
        local(async {
            assert_eq!(shell("printf hi; echo no >&2", ExecOptions::default()).await.unwrap(), "hi");
            assert_eq!(shell("echo ' why ' >&2; exit 3", ExecOptions::default()).await.unwrap_err().message(), "why");
            assert_eq!(shell("exit 3", ExecOptions::default()).await.unwrap_err().message(), "Command failed: /bin/sh -c exit 3");
            let missing = exec_text("tb-none-such", &[], ExecOptions::default()).await.unwrap_err();
            assert_eq!(missing.message(), "spawn tb-none-such ENOENT");
            assert!(missing.cause().unwrap().has_code("ENOENT"));
            let env: Env = [("ONLY", "this")].into_iter().collect();
            assert_eq!(shell("printf \"$ONLY$HOME\"", ExecOptions { env: Some(&env), ..Default::default() }).await.unwrap(), "this");
        });
    }

    #[test]
    fn a_helper_that_ignores_term_cannot_hold_the_turn() {
        local(async {
            let options = ExecOptions { timeout_ms: Some(500), ..Default::default() };
            let task = shell("trap '' TERM; echo started >&2; exec /bin/sleep 8", options);
            let stopped = tokio::time::timeout(Duration::from_secs(5), task).await.expect("timeout did not end the helper");
            assert_eq!(stopped.unwrap_err().message(), "started");
        });
    }

    #[test]
    fn stops_on_time_size_and_abort() {
        local(async {
            let started = std::time::Instant::now();
            let slow = shell("echo part >&2; exec sleep 20", ExecOptions { timeout_ms: Some(150), ..Default::default() }).await;
            assert_eq!(slow.unwrap_err().message(), "part");
            let long = shell("yes 0123456789", ExecOptions::default()).await.unwrap_err();
            assert_eq!(long.message(), "stdout maxBuffer length exceeded");
            let controller = AbortController::new();
            let signal = controller.signal();
            tb_js::spawn(async move {
                tb_js::time::sleep(50).await;
                controller.abort();
            });
            let error = shell("exec sleep 20", ExecOptions { signal: Some(&signal), ..Default::default() }).await.unwrap_err();
            assert_eq!(error.message(), "The operation was aborted");
            assert!(started.elapsed().as_secs() < 10);
        });
    }
}
