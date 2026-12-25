//! `src/core/locale.ts`
use std::path::Path;

use tb_engine_api::Locale;
use tb_js::{Map, Value, fs, json};

use crate::background_task_header::render_background_task_header;
use crate::{LocaleArg, host_t, normalize_locale};

/// `config.json` of the Bot, or an empty object when it cannot be read.
pub async fn read_raw_core_config(state_dir: impl AsRef<Path>) -> Map<String, Value> {
    let text = fs::read_text(state_dir.as_ref().join("config.json")).await;
    match text.and_then(|text| json::parse(&text)) {
        Ok(Value::Object(config)) => config,
        _ => Map::new(),
    }
}

pub async fn resolve_core_locale(state_dir: impl AsRef<Path>) -> Locale {
    normalize_locale(read_raw_core_config(state_dir).await.get("locale"), Locale::Zh)
}

/// Shared with the Telegram channel so the two cannot disagree on a status.
pub fn render_core_background_task_header(locale: impl LocaleArg, status: Option<&str>) -> String {
    render_background_task_header(locale, status)
}

pub fn render_core_stop_result(stopped: bool, locale: impl LocaleArg) -> String {
    host_t(locale, if stopped { "已停止。" } else { "当前没有正在运行的任务。" }, &[])
}

pub fn render_core_queued_task_skipped(locale: impl LocaleArg) -> String {
    host_t(locale, "已跳过排队中的任务。", &[])
}

pub fn render_core_conversation_queue_wait(locale: impl LocaleArg) -> String {
    host_t(locale, "同一个会话里还有任务在运行，这条消息已排队；如果前一个任务卡住，请发送 `/stop` 取消。", &[])
}

pub fn render_core_turn_pool_wait(locale: impl LocaleArg) -> String {
    host_t(locale, "当前 AI worker 名额已满，这条消息已排队；有空位后会继续处理。", &[])
}

/// Why a recording could not be turned into text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TranscriptionFailure {
    /// `false`
    #[default]
    Unknown,
    Qingyu,
    Converter,
    Failed,
    Empty,
    Audio,
}

pub fn render_core_audio_transcription_failure(locale: impl LocaleArg, reason: TranscriptionFailure) -> String {
    use TranscriptionFailure::*;
    let key = match reason {
        Qingyu => "清语选中的本机语音服务暂不可用。请在 Bot 所在电脑上启动服务或切换引擎后重试，原录音仍保留。",
        Converter => "Bot 所在主机缺少 ffmpeg，无法转换录音格式。请在那台电脑上安装 ffmpeg 后重试，原录音仍保留。",
        Empty => "云端未返回转写文字，可能是静音录音或结果格式变化，原录音仍保留。",
        Audio => "未能确认或提取可用音频，原文件未上传云端。请检查主机的音频处理组件（ffprobe / ffmpeg）后重试。",
        Failed => "云端语音转写失败。当前主机选择了全部云端，因此未切换到本地。请检查通义配置或稍后重试，原录音仍保留。",
        Unknown => "音频转写失败，请发送文字消息或较短的音频文件。",
    };
    host_t(locale, key, &[])
}

pub fn render_core_cron_runtime_missing(locale: impl LocaleArg) -> String {
    host_t(locale, "Lark cron runtime 尚未启动。请重启 Lark service 后再试。", &[])
}

pub fn render_core_approval_expired(locale: impl LocaleArg) -> String {
    host_t(locale, "审批已过期，已拒绝。", &[])
}

pub fn render_core_chat_access_denied(locale: impl LocaleArg) -> String {
    host_t(locale, "当前聊天未获授权。", &[])
}

pub fn render_core_user_access_denied(locale: impl LocaleArg) -> String {
    host_t(locale, "当前用户未获授权。", &[])
}

pub fn render_core_operator_access_denied(locale: impl LocaleArg) -> String {
    host_t(locale, "当前操作者未获授权。", &[])
}
