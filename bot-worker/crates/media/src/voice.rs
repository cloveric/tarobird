//! Transcription of voice messages and recordings.
//!
//! Settings, from the environment of the process: `ASR_HTTP_URL` (a warm local
//! service; empty turns it off), `ASR_CLI_PYTHON` and `ASR_CLI_SCRIPT` (a
//! program that starts cold), `ASR_HTTP_TIMEOUT_MS`, `ASR_HTTP_RETRY_WINDOW_MS`,
//! `ASR_HTTP_RETRY_DELAY_MS`, `ASR_CHUNK_AFTER_SECONDS`, `ASR_CHUNK_SECONDS`,
//! `ASR_CLI_CHUNK_SECONDS`, `ASR_UNKNOWN_DURATION_DIRECT_MAX_BYTES`,
//! `ASR_MAX_AUDIO_SECONDS`. With neither a service nor a program, voice
//! messages fail with an "ASR not configured" error.
use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

use tb_js::json::{ValueExt, number_text, parse, stringify};
use tb_js::promise::LocalFuture;
use tb_js::string::{head16, len16, trim};
use tb_js::{AbortSignal, JsError, Res, Value, bail, fs, json, obj, path, re, time, warn};

use crate::asr_cloud::{
    CloudAsrConfig, CloudAsrOverride, EMPTY_RESULT, TranscribeMediaOptions, cloud_asr_required_error, detect_cloud_asr_override, is_cloud_asr_cancelled_error,
    read_cloud_asr_config, transcribe_via_tingwu_cloud,
};
use crate::asr_watchdog::AsrWatchdog;
use crate::exec::{ExecOptions, exec_text};
use crate::http::fetch_json;
use crate::media_extensions::has_transcribable_video_extension;
use crate::media_transcript::{partial_media_transcription, partial_media_transcription_error};
use crate::media_transcript_cache::{ReuseMediaTranscript, reuse_media_transcript};
use crate::numbers::{millis, non_negative, positive};
use crate::qwen_asr_paths::standard_asr_ready;
use crate::shared_local_asr::{
    DEFAULT_ASR_URL, FindOptions, Probe, SharedLocalAsr, can_share_local_asr, find_shared_local_asr, is_no_local_speech_error, no_local_speech_error,
    qing_yu_port, transcribe_shared_wav,
};
use crate::video_input::{DURATION_ARGS, duration};
use crate::voice_policy::VoiceMode;
use tb_engine_kit::env::Env;

pub fn missing_speech_converter_error() -> JsError {
    JsError::class(&["MissingSpeechConverterError"], "Local voice transcription requires ffmpeg on this host")
}
pub fn is_missing_speech_converter_error(error: &JsError) -> bool {
    error.is("MissingSpeechConverterError")
}

fn summarize_error(error: &JsError) -> String {
    let message = error.message();
    if len16(message) > 180 { format!("{}...", head16(message, 177)) } else { message.to_owned() }
}

/// A private folder in the temporary directory, removed at the latest when
/// the work on it is dropped.
struct TemporaryFolder(Option<String>);

impl TemporaryFolder {
    /// `mkdtemp(path.join(os.tmpdir(), prefix))`
    async fn new(prefix: &str) -> Res<Self> {
        Ok(Self(Some(fs::mkdtemp(path::join(&[&path::tmp(), prefix])).await?)))
    }
    fn path(&self) -> &str {
        self.0.as_deref().unwrap_or("")
    }
    async fn remove(mut self) -> Res {
        match self.0.take() {
            Some(folder) => fs::rm_all_retry(folder, 5, 20).await,
            None => Ok(()),
        }
    }
}

impl Drop for TemporaryFolder {
    fn drop(&mut self) {
        if let Some(folder) = self.0.take() {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

#[derive(Clone, Default)]
pub struct VoiceOptions {
    /// Verified installer-made shared settings that no Bot or process overrides.
    pub default_asr_install: bool,
    pub http_url: Option<String>,
    pub cli_python: Option<String>,
    pub cli_script: Option<String>,
    pub watchdog: Option<Rc<AsrWatchdog>>,
    pub ffprobe_path: Option<String>,
    pub ffmpeg_path: Option<String>,
    pub http_timeout_ms: Option<f64>,
    pub http_retry_window_ms: Option<f64>,
    pub http_retry_delay_ms: Option<f64>,
    pub chunk_after_seconds: Option<f64>,
    pub chunk_seconds: Option<f64>,
    pub cli_chunk_seconds: Option<f64>,
    pub unknown_duration_direct_max_bytes: Option<f64>,
    pub max_audio_seconds: Option<f64>,
    /// The environment of the process when absent. Local settings are read
    /// once, by `create_default_transcribe_voice`; those for the cloud route
    /// are read for every recording.
    pub env: Option<Env>,
    /// For cloud job folders when a call names no state folder.
    pub state_dir: Option<String>,
    /// How to ask the services of this computer for their state, for tests.
    pub probe: Option<Probe>,
}

pub type TranscribeVoice = Rc<dyn Fn(String, TranscribeMediaOptions) -> LocalFuture<'static, Res<String>>>;

struct Transcriber {
    /// Given explicitly, or `None` for the environment of the process.
    explicit_env: Option<Env>,
    env: Env,
    asr_home: bool,
    default_asr_install: bool,
    share_local: bool,
    http_url: String,
    cli_python: Option<String>,
    cli_script: Option<String>,
    watchdog: Rc<AsrWatchdog>,
    ffprobe_path: String,
    ffmpeg_path: String,
    http_timeout_ms: f64,
    http_retry_window_ms: f64,
    http_retry_delay_ms: f64,
    chunk_after_seconds: f64,
    chunk_seconds: f64,
    cli_chunk_seconds: f64,
    unknown_duration_direct_max_bytes: f64,
    max_audio_seconds: f64,
    state_dir: Option<String>,
    probe: Option<Probe>,
    http_retry_cooldown_until: Cell<f64>,
}

/// Which local service takes a recording.
#[derive(Clone, Copy, Default)]
struct LocalRoute {
    shared: Option<SharedLocalAsr>,
    /// Time left for a service that has no program to fall back on.
    http_only_window_ms: Option<f64>,
}

pub fn create_default_transcribe_voice(options: VoiceOptions) -> TranscribeVoice {
    let transcriber = Rc::new(Transcriber::new(options));
    Rc::new(move |audio_path, options| {
        let transcriber = transcriber.clone();
        Box::pin(async move { transcriber.transcribe(audio_path, options).await })
    })
}

impl Transcriber {
    fn new(options: VoiceOptions) -> Self {
        let env = options.env.clone().unwrap_or_else(Env::current);
        let home = env.get("HOME").or_else(|| env.get("USERPROFILE")).filter(|home| !home.is_empty());
        let installed = home.map(|home| path::join(&[home, ".tarobot/integrations/qwen3-asr"]));
        let legacy = home.map(|home| path::join(&[home, "projects/qwen3-asr"]));
        let standard_ready = installed.as_deref().is_some_and(standard_asr_ready);
        let legacy = legacy.filter(|root| !standard_ready && Path::new(&path::join(&[root, "transcribe.py"])).exists());
        let default_cli = |of_legacy: &str, of_installed: &str| match (&legacy, &installed) {
            (Some(root), _) => Some(path::join(&[root, of_legacy])),
            (None, Some(root)) => Some(path::join(&[root, of_installed])),
            (None, None) => None,
        };
        let text = |name: &str| env.get(name).map(str::to_owned);
        let asr_cli_python = text("ASR_CLI_PYTHON").or_else(|| default_cli("venv/bin/python3", ".venv/bin/python"));
        let asr_cli_script = text("ASR_CLI_SCRIPT").or_else(|| default_cli("transcribe.py", "transcribe.py"));
        let share_local = options.http_url.is_none()
            && options.cli_python.is_none()
            && options.cli_script.is_none()
            && (can_share_local_asr(&env) || options.default_asr_install);
        let asr_max_audio_seconds = positive(env.get("ASR_MAX_AUDIO_SECONDS"), 300.0);
        let max_audio_seconds = options.max_audio_seconds.filter(|seconds| seconds.is_finite() && *seconds > 0.0).unwrap_or(asr_max_audio_seconds);
        // Leave headroom below the service's hard limit: a segment of exactly
        // 300 s can measure slightly more and be rejected.
        let safe_chunk_seconds = (max_audio_seconds * 0.9).floor().max(1.0);
        let direct_max_bytes = non_negative(env.get("ASR_UNKNOWN_DURATION_DIRECT_MAX_BYTES"), 128.0 * 1024.0);
        let filled = |value: Option<String>| value.filter(|text| !text.is_empty());
        Self {
            asr_home: home.is_some(),
            default_asr_install: options.default_asr_install,
            share_local,
            http_url: options.http_url.or_else(|| text("ASR_HTTP_URL")).unwrap_or_else(|| DEFAULT_ASR_URL.to_owned()),
            cli_python: filled(options.cli_python.or(asr_cli_python)),
            // A default home folder alone is no installed program. Above all,
            // no second retry window after QingYu has started cold.
            cli_script: filled(options.cli_script.or(if share_local && !standard_ready && legacy.is_none() { None } else { asr_cli_script })),
            watchdog: options.watchdog.unwrap_or_else(|| Rc::new(AsrWatchdog::from_env(&env))),
            ffprobe_path: options.ffprobe_path.unwrap_or_else(|| "ffprobe".to_owned()),
            ffmpeg_path: options.ffmpeg_path.unwrap_or_else(|| "ffmpeg".to_owned()),
            http_timeout_ms: options.http_timeout_ms.unwrap_or_else(|| positive(env.get("ASR_HTTP_TIMEOUT_MS"), 180_000.0)),
            http_retry_window_ms: options.http_retry_window_ms.unwrap_or_else(|| non_negative(env.get("ASR_HTTP_RETRY_WINDOW_MS"), 20_000.0)),
            http_retry_delay_ms: options.http_retry_delay_ms.unwrap_or_else(|| positive(env.get("ASR_HTTP_RETRY_DELAY_MS"), 1_000.0)),
            chunk_after_seconds: options.chunk_after_seconds.unwrap_or_else(|| positive(env.get("ASR_CHUNK_AFTER_SECONDS"), 120.0)).min(max_audio_seconds),
            chunk_seconds: options.chunk_seconds.unwrap_or_else(|| positive(env.get("ASR_CHUNK_SECONDS"), 60.0)).min(safe_chunk_seconds),
            cli_chunk_seconds: options.cli_chunk_seconds.unwrap_or_else(|| positive(env.get("ASR_CLI_CHUNK_SECONDS"), 45.0)).min(safe_chunk_seconds),
            unknown_duration_direct_max_bytes: options
                .unknown_duration_direct_max_bytes
                .filter(|bytes| bytes.is_finite() && *bytes >= 0.0)
                .unwrap_or(direct_max_bytes),
            max_audio_seconds,
            state_dir: options.state_dir,
            probe: options.probe,
            http_retry_cooldown_until: Cell::new(0.0),
            explicit_env: options.env,
            env,
        }
    }

    fn cli(&self) -> Option<(&str, &str)> {
        self.cli_python.as_deref().zip(self.cli_script.as_deref())
    }

    async fn probe_audio_duration_seconds(&self, audio_path: &str, signal: Option<&AbortSignal>) -> Res<Option<f64>> {
        let mut args = DURATION_ARGS.to_vec();
        args.push(audio_path);
        match exec_text(&self.ffprobe_path, &args, ExecOptions { timeout_ms: Some(10_000), signal, env: None }).await {
            Ok(output) => Ok(duration(&output)),
            Err(error) if signal.is_some_and(AbortSignal::is_aborted) => Err(error),
            Err(error) => {
                if fs::exists(audio_path).await {
                    warn!(
                        "ASR ffprobe failed for {}; duration is unknown and large files will be pre-chunked by size: {}",
                        path::basename(audio_path),
                        summarize_error(&error)
                    );
                }
                Ok(None)
            }
        }
    }

    async fn split_audio_into_chunks(&self, input_path: &str, chunk_seconds: f64, signal: Option<&AbortSignal>) -> Res<(Vec<String>, TemporaryFolder)> {
        let folder = TemporaryFolder::new("cctb-asr-chunks-").await?;
        let (pattern, seconds) = (path::join(&[folder.path(), "chunk-%03d.wav"]), number_text(chunk_seconds));
        let args = [
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            input_path,
            "-vn",
            "-map_metadata",
            "-1",
            "-c:a",
            "pcm_s16le",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-f",
            "segment",
            "-segment_time",
            &seconds,
            "-reset_timestamps",
            "1",
            &pattern,
        ];
        let split = async {
            exec_text(&self.ffmpeg_path, &args, ExecOptions { timeout_ms: Some(300_000), signal, env: None }).await?;
            let mut names: Vec<String> = fs::names(folder.path()).await?.into_iter().filter(|name| re!(r"^chunk-\d+\.wav$").test(name)).collect();
            names.sort();
            if names.is_empty() {
                bail!("ffmpeg did not produce ASR audio chunks");
            }
            Ok(names.iter().map(|name| path::join(&[folder.path(), name])).collect())
        };
        match split.await {
            Ok(chunks) => Ok((chunks, folder)),
            Err(error) => {
                folder.remove().await?;
                Err(if error.cause().is_some_and(|cause| cause.has_code("ENOENT")) { missing_speech_converter_error() } else { error })
            }
        }
    }

    async fn transcribe_via_cli(&self, audio_path: &str, signal: Option<&AbortSignal>) -> Res<String> {
        let Some((python, script)) = self.cli() else {
            bail!(
                "ASR not configured: set ASR_HTTP_URL or ASR_CLI_PYTHON + ASR_CLI_SCRIPT env vars, or run scripts/install-qwen-asr.sh and configure ~/.tarobot/integrations.env."
            );
        };
        tb_js::abort::check(signal)?;
        let output = exec_text(python, &[script, audio_path], ExecOptions { timeout_ms: Some(300_000), signal, env: self.explicit_env.as_ref() }).await?;
        match trim(&output) {
            "" => Err(JsError::new("ASR CLI returned an empty transcript")),
            transcript => Ok(transcript.to_owned()),
        }
    }

    async fn transcribe_chunk_files(
        &self,
        chunks: &[String],
        transcribe_chunk: impl AsyncFn(&str) -> Res<String>,
        signal: Option<&AbortSignal>,
    ) -> Res<String> {
        let (mut transcripts, mut failed, mut silent) = (Vec::new(), Vec::new(), 0);
        for (number, chunk) in (1i64..).zip(chunks) {
            tb_js::abort::check(signal)?;
            match transcribe_chunk(chunk).await {
                Ok(transcript) if !trim(&transcript).is_empty() => transcripts.push(trim(&transcript).to_owned()),
                Ok(_) => {
                    failed.push(number);
                    warn!("ASR chunk {number}/{} returned an empty transcript", chunks.len());
                }
                Err(error) if signal.is_some_and(AbortSignal::is_aborted) => return Err(error),
                Err(error) if is_no_local_speech_error(&error) => silent += 1,
                Err(error) => {
                    failed.push(number);
                    warn!("ASR chunk {number}/{} transcription failed: {}", chunks.len(), summarize_error(&error));
                }
            }
        }
        if silent > 0 && silent == chunks.len() {
            return Err(no_local_speech_error());
        }
        let merged = transcripts.join("\n");
        if merged.is_empty() {
            bail!("ASR chunk transcription failed or returned empty for all chunks");
        }
        if failed.is_empty() { Ok(merged) } else { Err(partial_media_transcription_error(merged, failed, chunks.len() as i64)) }
    }

    async fn transcribe_via_chunked_cli(&self, audio_path: &str, signal: Option<&AbortSignal>) -> Res<String> {
        let (chunks, folder) = self.split_audio_into_chunks(audio_path, self.cli_chunk_seconds, signal).await?;
        let result = self.transcribe_chunk_files(&chunks, async |chunk| self.transcribe_via_cli(chunk, signal).await, signal).await;
        folder.remove().await?;
        result
    }

    /// One request to the service: the transcript, or the failure with
    /// whether another try may help and whether the service itself is broken.
    async fn request_transcript(&self, audio_path: &str, signal: Option<&AbortSignal>) -> Res<Result<String, (JsError, bool, bool)>> {
        let body = stringify(&json!({ "path": audio_path }));
        let answer = fetch_json(&self.http_url, body, millis(self.http_timeout_ms), !self.share_local, signal).await;
        if signal.is_some_and(AbortSignal::is_aborted) {
            tb_js::abort::check(signal)?;
        }
        Ok(match answer {
            Ok(response) if (200..300).contains(&response.status) => match trim(&response.text) {
                "" => Err((JsError::new("ASR HTTP server returned an empty transcript"), true, true)),
                text => Ok(text.to_owned()),
            },
            Ok(response) => {
                let status = response.status;
                // Invalid or silent audio and a full queue are no broken
                // service. Never restart another Bot's recognition for them.
                let (retryable, broken) = (matches!(status, 408 | 429) || status >= 500, status >= 500 && status != 503);
                Err((JsError::new(format!("ASR HTTP server returned {status}")), retryable, broken))
            }
            Err(error) => Err((error, true, true)),
        })
    }

    async fn transcribe_single_file(
        &self,
        audio_path: &str,
        duration: Option<f64>,
        signal: Option<&AbortSignal>,
        allow_cli_chunking: bool,
        http_only_deadline: Option<f64>,
    ) -> Res<String> {
        tb_js::abort::check(signal)?;
        let now = || time::now_ms() as f64;
        if !self.http_url.is_empty() {
            let retry_deadline = http_only_deadline.unwrap_or_else(|| now() + self.http_retry_window_ms.max(0.0));
            let mut failure_recorded = false;
            loop {
                let (failure, retryable, broken) = match self.request_transcript(audio_path, signal).await? {
                    Ok(transcript) => {
                        self.http_retry_cooldown_until.set(0.0);
                        self.watchdog.record_success();
                        return Ok(transcript);
                    }
                    Err(failure) => failure,
                };
                if !failure_recorded {
                    failure_recorded = true;
                    if broken { self.watchdog.record_failure(&failure).await } else { self.watchdog.record_success() }
                }
                let remaining = if now() < self.http_retry_cooldown_until.get() { 0.0 } else { retry_deadline - now() };
                let has_cli = self.cli().is_some();
                if !has_cli && http_only_deadline.is_none() {
                    return Err(failure);
                }
                if !retryable || remaining <= 0.0 || self.http_retry_window_ms <= 0.0 {
                    if !has_cli {
                        return Err(failure);
                    }
                    break;
                }
                let pause = self.http_retry_delay_ms.min(remaining);
                if pause > 0.0 {
                    let wait = async {
                        time::sleep(millis(pause)).await;
                        Ok(())
                    };
                    match signal {
                        Some(signal) => signal.race(wait).await?,
                        None => wait.await?,
                    }
                }
            }
            self.http_retry_cooldown_until.set(now() + self.http_retry_window_ms.max(0.0));
        }
        let long = duration.is_none_or(|seconds| seconds > self.cli_chunk_seconds) || has_transcribable_video_extension(audio_path);
        if allow_cli_chunking && self.cli().is_some() && long {
            return self.transcribe_via_chunked_cli(audio_path, signal).await;
        }
        self.transcribe_via_cli(audio_path, signal).await
    }

    async fn transcribe_locally(&self, audio_path: &str, duration: Option<f64>, route: LocalRoute, signal: Option<&AbortSignal>) -> Res<String> {
        tb_js::abort::check(signal)?;
        // An unknown duration is no evidence of a short recording. Large files
        // are split, so that a missing ffprobe cannot make the local service
        // silently cut a long recording. Tiny voice notes stay whole.
        let large = duration.is_none() && fs::stat(audio_path).await.is_ok_and(|info| info.size as f64 > self.unknown_duration_direct_max_bytes);
        // Only finding the service uses up the first retry window, not the
        // conversion of the media.
        let initial_deadline = || route.http_only_window_ms.map(|window| time::now_ms() as f64 + window);
        let split = large
            // Even short recordings can be AAC, WebM or Ogg. The shared
            // engines only ever receive temporary mono WAV files.
            || route.shared.is_some()
            || has_transcribable_video_extension(audio_path)
            || duration.is_some_and(|seconds| seconds > self.chunk_after_seconds);
        if !split {
            return self.transcribe_single_file(audio_path, duration, signal, true, initial_deadline()).await;
        }
        let (chunks, folder) = self.split_audio_into_chunks(audio_path, self.chunk_seconds, signal).await?;
        let deadline = Cell::new(initial_deadline());
        let transcribe_chunk = async |chunk: &str| {
            if let Some(shared) = route.shared {
                return transcribe_shared_wav(shared, chunk, millis(self.http_timeout_ms), signal).await;
            }
            let text = self.transcribe_single_file(chunk, Some(self.chunk_seconds), signal, false, deadline.get()).await?;
            // The next chunk gets its own window only after a success: an
            // absent service must not cost a full wait for every chunk.
            if deadline.get().is_some() {
                deadline.set(Some(time::now_ms() as f64 + self.http_retry_window_ms));
            }
            Ok(text)
        };
        let result = self.transcribe_chunk_files(&chunks, transcribe_chunk, signal).await;
        folder.remove().await?;
        result
    }

    /// Resolved once per recording, before the cache is asked.
    async fn discover(&self, signal: Option<&AbortSignal>) -> Res<LocalRoute> {
        if !self.share_local {
            return Ok(LocalRoute::default());
        }
        // A service installed by hand can recover without a program. Finding
        // it and the first request share one retry window.
        let deadline = (self.asr_home && self.cli_script.is_none()).then(|| time::now_ms() as f64 + self.http_retry_window_ms);
        let selected = qing_yu_port(&self.env);
        tb_js::abort::check(signal)?;
        if self.default_asr_install && selected.is_none() {
            return Ok(LocalRoute::default());
        }
        let shared = find_shared_local_asr(FindOptions {
            selected,
            signal: signal.cloned(),
            probe: self.probe.clone(),
            wait_ms: self.http_retry_window_ms,
            retry_ms: Some(self.http_retry_delay_ms),
        })
        .await?;
        Ok(LocalRoute { shared, http_only_window_ms: deadline.map(|deadline| (deadline - time::now_ms() as f64).max(0.0)) })
    }

    /// Only a clear answer that there is nothing but audio allows uploading
    /// the original. Type, name and the caller's hint prove nothing.
    async fn is_audio_only(&self, audio_path: &str, signal: Option<&AbortSignal>) -> Res<bool> {
        let args = ["-v", "error", "-show_entries", "stream=codec_type", "-of", "json", audio_path];
        let probed = exec_text(&self.ffprobe_path, &args, ExecOptions { timeout_ms: Some(10_000), signal, env: None }).await;
        let parsed = probed.and_then(|output| parse(&output));
        if parsed.is_err() {
            tb_js::abort::check(signal)?;
        }
        let streams = parsed.ok().and_then(|output| output.arr_prop("streams").cloned()).unwrap_or_default();
        Ok(!streams.is_empty() && streams.iter().all(|stream| stream.str_prop("codec_type") == Some("audio")))
    }

    /// The cloud route covers audio, not pictures. Time and size are bounded,
    /// and the original is never uploaded when the extraction fails.
    async fn extract_audio(&self, audio_path: &str, output: &str, signal: Option<&AbortSignal>) -> Res {
        const LIMIT: u64 = 64 * 1024 * 1024;
        let limit = LIMIT.to_string();
        let args = [
            "-nostdin",
            "-v",
            "error",
            "-i",
            audio_path,
            "-map",
            "0:a:0",
            "-vn",
            "-sn",
            "-dn",
            "-map_metadata",
            "-1",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
            "-fs",
            &limit,
            output,
        ];
        exec_text(&self.ffmpeg_path, &args, ExecOptions { timeout_ms: Some(120_000), signal, env: None }).await?;
        let size = fs::stat(output).await?.size;
        if size <= 44 || size >= LIMIT {
            bail!("audio extraction unavailable");
        }
        Ok(())
    }

    /// The transcript, or `None` when automatic routing goes on locally.
    async fn transcribe_in_cloud(&self, audio_path: &str, config: &CloudAsrConfig, options: &TranscribeMediaOptions) -> Res<Option<String>> {
        let signal = options.abort_signal.as_ref();
        let job_root = match options.state_dir.as_ref().or(self.state_dir.as_ref()).filter(|dir| !dir.is_empty()) {
            Some(state_dir) => path::join(&[state_dir, "asr-jobs"]),
            None => path::join(&[&path::tmp(), "cctb-asr-jobs"]),
        };
        let started = Cell::new(false);
        let work = async {
            let extracted = if options.media_kind != Some("video") && self.is_audio_only(audio_path, signal).await? {
                None
            } else {
                let folder = TemporaryFolder::new("tarobot-asr-audio-").await?;
                let output = path::join(&[folder.path(), "audio.wav"]);
                self.extract_audio(audio_path, &output, signal).await?;
                Some((folder, output))
            };
            // The caller's signal reaches the child process: a cancelled turn
            // must not leave a job holding the chat's queue slot.
            started.set(true);
            let upload = extracted.as_ref().map_or(audio_path, |(_, output)| output);
            transcribe_via_tingwu_cloud(upload, config, &job_root, signal).await
        };
        let error = match work.await {
            Ok(transcript) => return Ok(Some(transcript)),
            Err(error) => error,
        };
        // A cancelled job is no failure: starting the same work locally would
        // defeat the stop.
        if is_cloud_asr_cancelled_error(&error) || signal.is_some_and(AbortSignal::is_aborted) || partial_media_transcription(&error).is_some() {
            return Err(error);
        }
        if config.mode == VoiceMode::Cloud {
            return Err(cloud_asr_required_error(if !started.get() {
                "audio"
            } else if error.is(EMPTY_RESULT) {
                "empty"
            } else {
                "failed"
            }));
        }
        // The error is not shown: it cannot leak a signed URL that way.
        warn!("ASR cloud transcription failed; falling back to local ASR");
        Ok(None)
    }

    fn policy(&self, cloud: Option<&CloudAsrConfig>, media_kind: Option<&str>, local: Option<LocalRoute>) -> Value {
        json!({
            "cloud": cloud.map(CloudAsrConfig::to_json),
            "mediaKind": media_kind.unwrap_or("unknown"),
            "local": obj! {
                "httpUrl": self.http_url.as_str(),
                "shared" ?: local.and_then(|local| local.shared).map(SharedLocalAsr::to_json),
                "cliPython" ?: self.cli_python.as_deref(),
                "cliScript" ?: self.cli_script.as_deref(),
                "chunkAfterSeconds": self.chunk_after_seconds,
                "chunkSeconds": self.chunk_seconds,
                "cliChunkSeconds": self.cli_chunk_seconds,
                "unknownDurationDirectMaxBytes": self.unknown_duration_direct_max_bytes,
                "maxAudioSeconds": self.max_audio_seconds,
            },
        })
    }

    async fn transcribe(self: Rc<Self>, audio_path: String, options: TranscribeMediaOptions) -> Res<String> {
        let signal = options.abort_signal.clone();
        tb_js::abort::check(signal.as_ref())?;
        // Host routing is fixed before probing: changed settings must not
        // reroute a recording that is already here.
        let cloud_env = self.explicit_env.clone().unwrap_or_else(Env::current);
        let config = read_cloud_asr_config(&cloud_env);
        let duration = self.probe_audio_duration_seconds(&audio_path, signal.as_ref()).await?;
        // Fixed modes override the keywords in a message. Automatic routing
        // keeps an unknown duration local unless the cloud is asked for.
        let wanted = detect_cloud_asr_override(options.message_text.as_deref());
        let process_wall_clock_seconds = config.as_ref().map_or(0.0, |config| config.process_wall_clock_seconds);
        let cloud = config.filter(|config| {
            config.mode == VoiceMode::Cloud
                || match wanted {
                    Some(CloudAsrOverride::Local) => false,
                    Some(CloudAsrOverride::Cloud) => true,
                    None => duration.is_some_and(|seconds| seconds >= config.threshold_seconds),
                }
        });
        // A cloud request must not contact local services unless automatic
        // routing really needs them.
        let local = if cloud.is_some() { None } else { Some(self.discover(signal.as_ref()).await?) };
        let host_dir = cloud_env.get("TAROBOT_HOST_DIR").filter(|dir| !dir.is_empty()).map(str::to_owned);
        // Changing the route must not reuse a result of another one.
        let policy = self.policy(cloud.as_ref(), options.media_kind, local);
        let reuse = options.reuse.clone().zip(host_dir);
        let file = audio_path.clone();
        let transcribe = move || async move {
            let signal = options.abort_signal.as_ref();
            if let Some(config) = &cloud
                && let Some(transcript) = self.transcribe_in_cloud(&audio_path, config, &options).await?
            {
                return Ok(transcript);
            }
            let local = match local {
                Some(local) => local,
                None => self.discover(signal).await?,
            };
            self.transcribe_locally(&audio_path, duration, local, signal).await
        };
        let Some(((conversation_id, attachment_id), host_dir)) = reuse else { return transcribe().await };
        let input = ReuseMediaTranscript {
            host_dir,
            conversation_id,
            attachment_id,
            file,
            policy,
            signal,
            wait_timeout_ms: Some((20.0 * 60_000.0f64).max(process_wall_clock_seconds * 1000.0 + 90_000.0)),
        };
        reuse_media_transcript(input, transcribe).await
    }
}

#[cfg(all(test, unix))]
mod tests;
