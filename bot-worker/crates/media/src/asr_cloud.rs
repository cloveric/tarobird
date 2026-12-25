//! Long-audio cloud transcription via Aliyun Tongyi Tingwu.
//!
//! Host policy chooses all-local, all-cloud or duration-based routing. The
//! cloud route runs the operator's own script, `tingwu_transcribe.py` in
//! `TINGWU_ASR_DIR`, which uploads, polls, downloads and cleans up by itself
//! and loads its credentials from `.env.local` next to it. That file and every
//! credential in the environment must never be read, copied or logged here.
//!
//! The settings are read for every recording, so changing them needs no
//! restart: `TINGWU_ASR_DIR` (empty turns the route off), `ASR_CLOUD_MODE`,
//! `ASR_CLOUD_THRESHOLD_SECONDS`, `ASR_CLOUD_TASK_TIMEOUT_SECONDS`,
//! `ASR_CLOUD_JOB_RETENTION_DAYS`.
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tb_js::json::number_text;
use tb_js::string::trim;
use tb_js::{AbortSignal, JsError, Res, Value, fs, obj, path, re, time};

use crate::exec::{cancelled, command, terminate};
use crate::numbers::{explicit_positive, millis, positive};
use crate::voice_policy::{VoiceMode, host_voice_environment, legacy_voice_mode};
use tb_engine_kit::env::Env;
use tb_state::state_permissions::ensure_state_tree_permissions;

/// Per-call options the transcribe hooks may carry alongside the media path.
#[derive(Clone, Default)]
pub struct TranscribeMediaOptions {
    /// The message that came with the media, for explicit routing overrides:
    /// 强制云端转写 and 强制本地转写. May be the whole composed envelope.
    pub message_text: Option<String>,
    /// Trusted attachment kind, `audio`, `video` or `unknown`; recordings in
    /// audio/webm are not video uploads.
    pub media_kind: Option<&'static str>,
    /// Cloud job folders live under `<state dir>/asr-jobs/`.
    pub state_dir: Option<String>,
    /// `(conversation id, attachment id)`, supplied only after the resource
    /// was authorised and downloaded.
    pub reuse: Option<(String, String)>,
    /// Cancels the entire pipeline, so that `/stop` promptly frees the queue.
    pub abort_signal: Option<AbortSignal>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CloudAsrConfig {
    /// `Cloud` or `Auto`.
    pub mode: VoiceMode,
    pub dir: String,
    pub python_path: String,
    pub script_path: String,
    pub threshold_seconds: f64,
    pub task_timeout_seconds: f64,
    /// Bound for the child process itself, independent of the script's own
    /// `--timeout`: a stuck job must not hold a chat's queue slot for hours.
    pub process_wall_clock_seconds: f64,
    /// Job folders older than this are removed on each new job.
    pub job_retention_days: f64,
}

impl CloudAsrConfig {
    /// As the original serialises it into the key of a cached transcript.
    pub(crate) fn to_json(&self) -> Value {
        obj! {
            "dir": self.dir.as_str(),
            "mode" ?: (self.mode == VoiceMode::Cloud).then_some("cloud"),
            "pythonPath": self.python_path.as_str(),
            "scriptPath": self.script_path.as_str(),
            "thresholdSeconds": self.threshold_seconds,
            "taskTimeoutSeconds": self.task_timeout_seconds,
            "processWallClockSeconds": self.process_wall_clock_seconds,
            "jobRetentionDays": self.job_retention_days,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudAsrOverride {
    Cloud,
    Local,
}

const DEFAULT_CLOUD_THRESHOLD_SECONDS: f64 = 900.0;
/// The script's own `--timeout`.
const DEFAULT_CLOUD_TASK_TIMEOUT_SECONDS: f64 = 7200.0;
/// The script transcribes half an hour in well under a minute.
const DEFAULT_CLOUD_PROCESS_WALL_CLOCK_SECONDS: f64 = 900.0;
const DEFAULT_CLOUD_JOB_RETENTION_DAYS: f64 = 7.0;
/// The script normally ends on its own timeout; ending the process later is a
/// backstop against a hung interpreter.
const CLOUD_PROCESS_KILL_GRACE_MS: f64 = 60_000.0;
/// From SIGTERM to SIGKILL.
const CLOUD_PROCESS_HARD_KILL_DELAY: Duration = Duration::from_secs(10);

/// The caller stopped a cloud job. That is not a failure: a cancelled turn
/// must not silently restart the work on the local engine.
fn cancelled_error(message: impl Into<String>) -> JsError {
    JsError::class(&["CloudAsrCancelledError"], message).with("cancelled", true)
}

pub fn is_cloud_asr_cancelled_error(error: &JsError) -> bool {
    error.is("CloudAsrCancelledError") || error.get("cancelled") == Some(Value::Bool(true))
}

/// Fixed cloud routing failed. Callers show safe, localized guidance instead
/// of suggesting shorter audio. `reason`, read with `get_str("reason")`, is
/// `failed`, `empty` or `audio`.
pub fn cloud_asr_required_error(reason: &str) -> JsError {
    JsError::class(&["CloudAsrRequiredError"], "Cloud transcription failed in cloud-only mode").with_code("cloud_asr_required_failed").with("reason", reason)
}

pub fn is_cloud_asr_required_error(error: &JsError) -> bool {
    error.is("CloudAsrRequiredError")
}

pub(crate) const EMPTY_RESULT: &str = "CloudAsrEmptyResultError";

fn empty_result(message: &str) -> JsError {
    JsError::class(&[EMPTY_RESULT], message)
}

const CLOUD_ASR_CHILD_ENV_KEYS: [&str; 30] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "TMP",
    "TEMP",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "SystemRoot",
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "PYTHONUTF8",
    "PYTHONIOENCODING",
];

/// A minimal environment for the operator's script: engine tokens, channel
/// secrets and variables that inject code must never reach it.
pub fn build_cloud_asr_child_env(source: &Env) -> Env {
    CLOUD_ASR_CHILD_ENV_KEYS.iter().filter_map(|key| source.get(key).map(|value| (*key, value))).collect()
}

/// `None` when the cloud route is off.
pub fn read_cloud_asr_config(env: &Env) -> Option<CloudAsrConfig> {
    let env = host_voice_environment(env);
    let dir = trim(env.get("TINGWU_ASR_DIR").unwrap_or("")).to_owned();
    let mode = legacy_voice_mode(env.get("ASR_CLOUD_MODE"), Some(&dir));
    if mode == VoiceMode::Local {
        return None;
    }
    let posix_python = path::join(&[&dir, ".venv", "bin", "python"]);
    let windows_python = path::join(&[&dir, ".venv", "Scripts", "python.exe"]);
    let python_path = if !Path::new(&posix_python).exists() && Path::new(&windows_python).exists() { windows_python } else { posix_python };
    // An explicit timeout is the operator saying how long a cloud job may
    // take: it moves both the script's timeout and the process bound.
    let task_timeout = explicit_positive(env.get("ASR_CLOUD_TASK_TIMEOUT_SECONDS"));
    Some(CloudAsrConfig {
        mode,
        python_path,
        script_path: path::join(&[&dir, "tingwu_transcribe.py"]),
        threshold_seconds: positive(env.get("ASR_CLOUD_THRESHOLD_SECONDS"), DEFAULT_CLOUD_THRESHOLD_SECONDS),
        task_timeout_seconds: task_timeout.unwrap_or(DEFAULT_CLOUD_TASK_TIMEOUT_SECONDS),
        process_wall_clock_seconds: task_timeout.unwrap_or(DEFAULT_CLOUD_PROCESS_WALL_CLOCK_SECONDS),
        job_retention_days: positive(env.get("ASR_CLOUD_JOB_RETENTION_DAYS"), DEFAULT_CLOUD_JOB_RETENTION_DAYS),
        dir,
    })
}

/// Only what the person typed: a file named after the keyword, or a forwarded
/// message quoting it, must not reroute someone else's audio.
fn extract_user_body_text(message_text: &str) -> String {
    let text = re!(r"<lark_context>[\s\S]*?<\/lark_context>").replace_all(message_text, " ");
    let text = re!(r"<lark_comment_context>[\s\S]*?<\/lark_comment_context>").replace_all(&text, " ");
    let text = re!(r"<forwarded_lark_messages>[\s\S]*?<\/forwarded_lark_messages>").replace_all(&text, " ");
    re!(r"^\[(?:image|file|audio|video):[^\]]*\]$", "m").replace_all(&text, " ")
}

/// An explicit routing override in the user's own message. The local keyword
/// wins when both appear, which is the safe reading of a conflicting request.
/// The keyword must travel with the audio: a later message is a new turn.
pub fn detect_cloud_asr_override(message_text: Option<&str>) -> Option<CloudAsrOverride> {
    let body = extract_user_body_text(message_text.filter(|text| !text.is_empty())?);
    if body.contains("强制本地转写") { Some(CloudAsrOverride::Local) } else { body.contains("强制云端转写").then_some(CloudAsrOverride::Cloud) }
}

/// Removes stale `asr-jobs/<id>/` folders, as far as possible: each keeps the
/// raw cloud payloads. Never fails a transcription.
pub async fn prune_cloud_asr_job_dirs(job_root_dir: &str, retention_days: f64) -> usize {
    let cutoff = time::now_ms() as f64 - retention_days * 24.0 * 60.0 * 60_000.0;
    let mut pruned = 0;
    for entry in fs::read_dir(job_root_dir).await.unwrap_or_default() {
        if entry.is_dir && fs::stat(&entry.path).await.is_ok_and(|info| info.mtime_ms < cutoff) && fs::rm_all_retry(&entry.path, 3, 20).await.is_ok() {
            pruned += 1;
        }
    }
    pruned
}

fn sanitize_job_id_segment(input: &str) -> String {
    let dashes = re!(r"[^a-zA-Z0-9._-]+").replace_all(input, "-");
    let sanitized = dashes.trim_start_matches(['-', '.']).trim_end_matches(['-', '.']);
    if sanitized.is_empty() { "media".to_owned() } else { sanitized.to_owned() }
}

pub struct CloudAsrProcess<'a> {
    pub python_path: &'a str,
    pub args: &'a [&'a str],
    pub job_dir: &'a str,
    pub kill_after_ms: u64,
    pub wall_clock_seconds: f64,
    pub abort_signal: Option<&'a AbortSignal>,
}

/// SIGTERM, then SIGKILL if that is not enough.
async fn end(mut child: tokio::process::Child) {
    terminate(&mut child);
    if tokio::time::timeout(CLOUD_PROCESS_HARD_KILL_DELAY, child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
}

/// Runs the script and returns its exit code. Its output goes to private files
/// in the job folder, because it can name signed URLs and task ids; for the
/// same reason no error mentions more than the folder.
pub async fn run_cloud_asr_process(options: CloudAsrProcess<'_>) -> Res<i64> {
    if options.abort_signal.is_some_and(AbortSignal::is_aborted) {
        return Err(cancelled_error("cloud ASR transcription was cancelled before it started"));
    }
    let job_dir = options.job_dir;
    let log = |name: &str| -> std::io::Result<Stdio> {
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        open.open(path::join(&[job_dir, name])).map(Stdio::from)
    };
    let (Ok(stdout), Ok(stderr)) = (log("stdout.log"), log("stderr.log")) else {
        return Err(JsError::new(format!("cloud ASR could not write its job logs; job dir {job_dir}")));
    };
    let env = build_cloud_asr_child_env(&Env::current());
    // No shell: a file name can never be interpreted.
    let mut child = command(options.python_path, options.args, Some(&env))
        .stdout(stdout)
        .stderr(stderr)
        .spawn()
        .map_err(|_| JsError::new(format!("cloud ASR process failed to start; logs in {job_dir}")))?;
    let status = tokio::select! {
        biased;
        _ = cancelled(options.abort_signal) => {
            // The caller gets its queue slot back at once.
            tb_js::spawn(end(child));
            return Err(cancelled_error(format!("cloud ASR transcription was cancelled; logs in {job_dir}")));
        }
        status = child.wait() => status,
        () = time::sleep(options.kill_after_ms) => {
            end(child).await;
            return Err(JsError::new(format!("cloud ASR task timed out after {}s; logs in {job_dir}", number_text(options.wall_clock_seconds))));
        }
    };
    Ok(status.ok().and_then(|status| status.code()).map_or(1, i64::from))
}

/// Transcribes one file with the operator's script and returns the text it
/// leaves in `<job dir>/transcription.txt`. The job folder is kept for
/// debugging. On failure automatic routing may fall back to the local engine;
/// all-cloud routing must report it.
pub async fn transcribe_via_tingwu_cloud(audio_path: &str, config: &CloudAsrConfig, job_root_dir: &str, abort_signal: Option<&AbortSignal>) -> Res<String> {
    // Voice messages all have the same file name, so the id needs more than
    // the clock: two chats must never read each other's transcript.
    let job_id = format!("{}-{}-{}", time::now_ms(), sanitize_job_id_segment(path::basename(audio_path)), tb_js::hash::uuid());
    let job_dir = path::join(&[job_root_dir, &job_id]);
    prune_cloud_asr_job_dirs(job_root_dir, config.job_retention_days).await;
    fs::mkdir_all(&job_dir, Some(0o700)).await?;
    let timeout = number_text(config.task_timeout_seconds);
    let args = [
        config.script_path.as_str(),
        "--file",
        audio_path,
        "--source-language",
        "auto",
        "--wait",
        "--poll-interval",
        "5",
        "--timeout",
        &timeout,
        "--out-dir",
        &job_dir,
    ];
    let exit_code = run_cloud_asr_process(CloudAsrProcess {
        python_path: &config.python_path,
        args: &args,
        job_dir: &job_dir,
        kill_after_ms: millis(config.process_wall_clock_seconds * 1000.0 + CLOUD_PROCESS_KILL_GRACE_MS),
        wall_clock_seconds: config.process_wall_clock_seconds,
        abort_signal,
    })
    .await?;
    // The script writes with its own umask; nobody else may read the results.
    ensure_state_tree_permissions(&job_dir).await;
    if exit_code != 0 {
        return Err(JsError::new(format!("cloud ASR exited with code {exit_code}; logs in {job_dir}")));
    }
    let transcript = fs::read_text(path::join(&[&job_dir, "transcription.txt"])).await.map_err(|_| empty_result("Cloud ASR returned no transcript"))?;
    match trim(&transcript) {
        "" => Err(empty_result("Cloud ASR returned an empty transcript")),
        text => Ok(text.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Temp, local};
    use std::time::SystemTime;

    #[test]
    fn old_job_folders_are_removed() {
        local(async {
            let temp = Temp::new();
            for name in ["old", "new"] {
                temp.write(&format!("jobs/{name}/transcription.txt"), "x");
            }
            let file = temp.write("jobs/old.txt", "x");
            let age = |path: &str| std::fs::File::open(path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(8 * 86_400)).unwrap();
            assert_eq!(prune_cloud_asr_job_dirs(&temp.path("jobs"), 7.0).await, 0);
            if cfg!(unix) {
                age(&temp.path("jobs/old"));
                age(&file);
                assert_eq!(prune_cloud_asr_job_dirs(&temp.path("jobs"), 7.0).await, 1);
                let mut left: Vec<_> = std::fs::read_dir(temp.path("jobs")).unwrap().map(|entry| entry.unwrap().file_name()).collect();
                left.sort();
                assert_eq!(left, ["new", "old.txt"]);
            }
            assert_eq!(prune_cloud_asr_job_dirs(&temp.path("missing"), 7.0).await, 0);
        });
    }

    #[test]
    fn the_interpreter_of_a_windows_folder_is_found() {
        let temp = Temp::new();
        let env: Env = [("TINGWU_ASR_DIR", temp.0.as_str())].into_iter().collect();
        assert_eq!(read_cloud_asr_config(&env).unwrap().python_path, temp.path(".venv/bin/python"));
        let windows = temp.write(".venv/Scripts/python.exe", "");
        assert_eq!(read_cloud_asr_config(&env).unwrap().python_path, windows);
        let posix = temp.write(".venv/bin/python", "");
        assert_eq!(read_cloud_asr_config(&env).unwrap().python_path, posix);
    }

    #[test]
    fn job_names_are_safe() {
        for (name, expected) in [("a b/c.m4a", "a-b-c.m4a"), ("..-.x.-", "x"), ("语音", "media"), ("", "media"), ("a语音b", "a-b")] {
            assert_eq!(sanitize_job_id_segment(name), expected);
        }
    }
}
