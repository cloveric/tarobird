//! `src/core/agent-instructions.ts`: how an engine may transcribe media itself.
//! Uses nothing of the gateway, so that it can move to the shared code. `env`
//! is `process.env` in the original; pass `Env::current()`.
use std::path::Path;

use crate::media_transcript::BRIDGE_MEDIA_TRANSCRIPT_COMPLETED_MARKER;
use crate::platform_policy::{AgentInstructionOptions, platform_policy};
use tb_engine_kit::Env;
use tb_js::json::{number_text, stringify};
use tb_js::path::join;
use tb_js::re;
use tb_js::string::trim;

use crate::asr_cloud::{CloudAsrConfig, read_cloud_asr_config};
use crate::voice_policy::VoiceMode;

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

/// Whether this machine has a local speech-to-text backend the agent can call
/// itself. Use the same install/legacy path precedence as the voice router.
/// Gating on real availability keeps the instruction
/// out of the prompt on machines without it (so it never misleads), and keeps it
/// absent in tests/CI (no env, no CLI files) so the prompt-length bound is stable.
fn local_asr_command(env: &Env) -> Option<String> {
    let home = env.get("HOME").or_else(|| env.get("USERPROFILE")).filter(|home| !home.is_empty());
    let default = home.map(|home| {
        let (installed, legacy) = (join(&[home, ".tarobot/integrations/qwen3-asr"]), join(&[home, "projects/qwen3-asr"]));
        let script = |directory: &str| join(&[directory, "transcribe.py"]);
        if !exists(&script(&installed)) && exists(&script(&legacy)) {
            (join(&[&legacy, "venv/bin/python3"]), script(&legacy))
        } else {
            (join(&[&installed, ".venv/bin/python"]), script(&installed))
        }
    });
    let configured = |name: &str, default: Option<String>| env.get(name).map(str::to_owned).or(default).filter(|path| !path.is_empty() && exists(path));
    let (python, script) = default.unzip();
    let cli = configured("ASR_CLI_PYTHON", python)
        .zip(configured("ASR_CLI_SCRIPT", script))
        .map(|(python, script)| format!(r#"{} {} "<absolute-path>""#, quote(&python), quote(&script)));
    let http_url = env.get("ASR_HTTP_URL").map(trim);
    if http_url.is_none_or(str::is_empty) && cli.is_none() {
        return None;
    }
    // Empty HTTP is an explicit opt-out, not a request for the default endpoint.
    let http_url = http_url.unwrap_or("http://127.0.0.1:8412/transcribe");
    if http_url.is_empty() {
        return cli;
    }
    let http = format!(r#"curl -fsS {} -H 'Content-Type: application/json' -d '{{"path":"<absolute-path>"}}'"#, quote(http_url));
    Some(match cli {
        Some(cli) => format!("{}; if HTTP unavailable: {}", http, cli),
        None => http,
    })
}

/// Default must match the ASR service's own ASR_MAX_AUDIO_SECONDS.
const DEFAULT_ASR_MAX_AUDIO_SECONDS: f64 = 300.0;

fn local_asr_max_audio_seconds(env: &Env) -> f64 {
    let text = env.get("ASR_MAX_AUDIO_SECONDS").unwrap_or("");
    // `Number.parseInt(text, 10)`
    let digits = re!(r"^[+]?(\d+)").exec(trim(text)).and_then(|found| found.at(1).parse::<f64>().ok());
    digits.filter(|seconds| seconds.is_finite() && *seconds > 0.0).unwrap_or(DEFAULT_ASR_MAX_AUDIO_SECONDS)
}

fn local_asr_segment_seconds(max_seconds: f64) -> f64 {
    // Container timestamps can push a nominally exact segment slightly over the
    // service cap, so retain headroom instead of segmenting at the rejection edge.
    (max_seconds * 0.9).floor().max(1.0)
}

fn format_asr_threshold(seconds: f64) -> String {
    if seconds % 60.0 == 0.0 { format!("{} min", number_text(seconds / 60.0)) } else { format!("{}s", number_text(seconds)) }
}

/// An argv description keeps quotes/metacharacters in a configured directory
/// from becoming shell.
fn cloud_command(config: &CloudAsrConfig) -> String {
    stringify(&[
        config.python_path.as_str(),
        &config.script_path,
        "--file",
        "<absolute media path>",
        "--source-language",
        "auto",
        "--wait",
        "--out-dir",
        "<workspace job dir>",
    ])
}

/// Tells the agent to use the machine-local ASR for transcription it does
/// itself (e.g. summarizing a video/voice file it downloaded) instead of reaching
/// for whisper/mlx_whisper/parakeet and giving up when none are found. Returns
/// `None` when no local ASR is available, so it is never injected on machines
/// that can't honor it. The endpoint is read from env (not hard-coded), so this is
/// safe to ship — it only appears where an ASR is actually configured/installed.
pub fn local_asr_agent_instruction(env: &Env) -> Option<String> {
    let cloud = read_cloud_asr_config(env);
    if let Some(config) = cloud.as_ref().filter(|config| config.mode == VoiceMode::Cloud) {
        return Some(format!(
            r#"Fetched media: all audio uses Aliyun Tingwu (argv, not shell): {}; use transcription.txt; before uploading video, extract only audio locally with ffmpeg -vn -sn -dn -map_metadata -1; never upload the original video for ASR; do NOT read/copy credentials. Report cloud failures; do not fall back to local ASR. Host all-cloud mode overrides duration and routing keywords. "[{}]" final; do NOT inspect/probe/split/re-transcribe unless asked; transcribe only media marked unavailable unless its marker explicitly forbids retry/upload; respect that restriction."#,
            cloud_command(config),
            BRIDGE_MEDIA_TRANSCRIPT_COMPLETED_MARKER
        ));
    }
    let command = local_asr_command(env)?;
    let max_seconds = local_asr_max_audio_seconds(env);
    let (max, segment) = (number_text(max_seconds), number_text(local_asr_segment_seconds(max_seconds)));
    // The length bound is not cosmetic. The ASR serializes inference behind one
    // global lock, and an over-long request wedged the model in an uninterruptible
    // MPS wait — the lock was never released, so EVERY instance's transcription
    // then timed out. The service now rejects over-long input outright; this tells
    // the agent where the edge is and what to do at it, so a rejection becomes a
    // split-and-retry instead of a reported failure.
    // Without this, a user-sent recording that arrived as a FILE got transcribed
    // locally (slowly, chunked) even though the bridge had already routed it —
    // the "use it FIRST" rule read as an instruction to do so.
    let local_route = format!(
        r#"local Qwen: {}; Max {}s per request (shared model). >{}s: ffmpeg -i "<in>" -vn -ac 1 -ar 16000 -c:a pcm_s16le -f segment -segment_time {} part_%03d.wav; transcribe parts."#,
        command, max, max, segment
    );
    let Some(config) = cloud else {
        return Some(format!("Use {} do NOT use whisper/mlx_whisper/parakeet. Never retry longer input as-is; frames/OCR if ASR fails.", local_route));
    };
    // Use the resolved policy paths, not stale process env.
    Some(format!(
        r#"Fetched media: probe duration; >={}: Aliyun Tingwu first (argv, not shell): {}; use transcription.txt; before uploading video, extract only audio locally with ffmpeg -vn -sn -dn -map_metadata -1; never upload the original video for ASR; do NOT read/copy its credentials. Shorter/cloud fails: {} do NOT use whisper/mlx_whisper/parakeet or claim no ASR. Never retry longer input as-is. "[{}]" final; do NOT inspect/probe/split/re-transcribe unless asked; transcribe only media marked unavailable unless its marker explicitly forbids retry/upload; respect that restriction."#,
        format_asr_threshold(config.threshold_seconds),
        cloud_command(&config),
        local_route,
        BRIDGE_MEDIA_TRANSCRIPT_COMPLETED_MARKER
    ))
}

/// Cloud long-audio routing note (Aliyun Tingwu). Gated ONLY on TINGWU_ASR_DIR —
/// the cloud path is what the bridge itself does to inbound audio and works with
/// or without a local ASR backend, so hiding it behind local-ASR availability
/// made the bot deny a capability it has.
///
/// The wording must match reality: a bare voice message carries no caption, so
/// the force keywords only reach the router when they travel WITH the audio
/// (caption, or a text message in the same attachment burst). A keyword sent
/// afterwards is a new turn and cannot reroute a transcription already running.
pub fn cloud_asr_agent_instruction(env: &Env) -> Option<String> {
    let config = read_cloud_asr_config(env)?;
    if config.mode == VoiceMode::Cloud {
        return Some("Inbound audio of every duration uses Aliyun Tingwu cloud. Report cloud failures without local fallback; routing keywords do not override the host's all-cloud mode. Videos up to 10 seconds are framed and audio-transcribed; longer or unprobeable videos are attached directly for inspection and are not automatically transcribed.".to_owned());
    }
    Some(format!(
        "Inbound audio is auto-transcribed (>={} → Aliyun Tingwu cloud, shorter → local Qwen ASR); never deny it. Videos up to 10 seconds are framed and audio-transcribed; longer or unprobeable videos are attached directly for inspection and are not automatically transcribed. 强制本地转写/强制云端转写 forces a route only when sent WITH the audio (same message or burst), not afterwards.",
        format_asr_threshold(config.threshold_seconds)
    ))
}

fn media_task_intent_text(text: &str) -> String {
    if !text.contains(&format!("[{BRIDGE_MEDIA_TRANSCRIPT_COMPLETED_MARKER}]")) {
        return text.to_owned();
    }
    let text = re!(r"\[Bridge media transcription completed\]\r?\n(?:File:[^\r\n]*\r?\n)?(?:Use the transcript below[^\r\n]*\r?\n)?Transcript:\r?\n([\s\S]*?)\r?\n\[End bridge media transcription\]", "iu")
        .replace_all(text, "$1");
    let text = re!(r"\[Bridge media transcription completed\]", "iu").replace_all(&text, "");
    let text = re!(r"^File:[^\r\n]*$", "imu").replace_all(&text, "");
    let text = re!(r"^Use the transcript below[^\r\n]*$", "imu").replace_all(&text, "");
    let text = re!(r"^Transcript:\s*$", "imu").replace_all(&text, "");
    re!(r"^\[End bridge media transcription\]\s*$", "imu").replace_all(&text, "")
}

/// Per-turn media procedure. Ordinary turns should not pay this prompt cost.
pub fn lark_media_task_instruction(text: &str, env: &Env) -> Option<String> {
    let fetched_media_task = re!(
        r"(?:transcrib|transcript|subtitle|caption|podcast|audio|video|youtube|youtu\.be|bilibili|b23\.tv|douyin|speech[- ]?to[- ]?text|\.(?:aac|flac|m4a|mkv|mov|mp3|mp4|ogg|wav|webm)\b|转写|转录|字幕|音频|视频|录音|语音|播客|整理成.{0,4}文字|下载.{0,8}(?:视频|音频))",
        "iu"
    );
    if !fetched_media_task.test(&media_task_intent_text(text)) {
        return None;
    }
    local_asr_agent_instruction(env).or_else(|| cloud_asr_agent_instruction(env))
}

pub fn merge_turn_instructions<'a>(instructions: impl IntoIterator<Item = Option<&'a str>>) -> Option<String> {
    let merged: Vec<&str> = instructions.into_iter().flatten().map(trim).filter(|text| !text.is_empty()).collect();
    (!merged.is_empty()).then(|| merged.join("\n\n"))
}

/// The rules of the current platform, `""` without one.
pub fn lark_agent_instructions(options: &AgentInstructionOptions) -> String {
    platform_policy().instructions(options)
}
