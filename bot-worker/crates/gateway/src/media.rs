//! `src/gateway/media.ts`
use std::rc::Rc;

use tb_core_api::{ActiveRun, Card, CoreChannel, SendInput, SendOptions, ServiceRuntime, TranscribeMedia, TranscribeOptions};
use tb_js::abort::check;
use tb_js::string::{head16, len16, trim};
use tb_js::{AbortSignal, JsError, Res, Value, json, path, time};
use tb_locale::core_locale::{TranscriptionFailure, render_core_audio_transcription_failure};
use tb_locale::{Locale, host_t};
use tb_media::media_transcript::partial_media_transcription;
use tb_media::message_normalizer::build_core_conversation_key;
use tb_protocol::voice_presentation::is_generated_voice_filename;

use crate::channel::GatewayChannel;
use tb_config::instance_config::load_instance_config;
use tb_media::asr_cloud::is_cloud_asr_required_error;
use tb_media::shared_local_asr::{is_no_local_speech_error, is_qing_yu_unavailable_error};
use tb_media::voice::is_missing_speech_converter_error;

/// The longest part of a transcript that its status card shows.
const EXCERPT: usize = 2000;

/// The status card of one transcription.
struct Progress {
    channel: Rc<dyn CoreChannel>,
    locale: Locale,
    file_name: String,
    started_at: i64,
    message_id: Option<String>,
}

impl Progress {
    fn card(&self, title: &str, body: &str, active: bool) -> Card {
        let mut elements = vec![json!({ "tag": "markdown", "content": format!("**{title}**") })];
        if !is_generated_voice_filename(&self.file_name) {
            elements.push(json!({ "tag": "div", "text": { "tag": "plain_text", "content": self.file_name } }));
        }
        if !body.is_empty() {
            elements.push(json!({ "tag": "markdown", "content": body }));
        }
        Card::from(json!({
            "schema": "2.0",
            "appTranscription": { "version": 1, "active": active, "at": self.started_at },
            "config": { "update_multi": true },
            "body": { "elements": elements },
        }))
    }

    /// Whether the card now shows this.
    async fn update(&self, title: &str, body: &str) -> Res<bool> {
        let Some(message_id) = &self.message_id else { return Ok(false) };
        match self.channel.update_card(message_id, self.card(title, body, false), false).await {
            Ok(()) => Ok(true),
            // Do not mask a transport stop into a completed message receipt when
            // the terminal transcription card update was lost before journaling.
            Err(error) if error.message() == "gateway_stopped" => Err(error),
            Err(_) => Ok(false),
        }
    }

    fn excerpt(&self, text: &str) -> String {
        if len16(text) <= EXCERPT {
            return text.to_owned();
        }
        let more = host_t!(self.locale, "这里只显示前 2000 字，完整转写已交给 Bot。");
        format!("{}\n\n{more}", head16(text, EXCERPT))
    }
}

/// Per-message wrapper; it must not replace the transcriber of the shared
/// runtime or capture the wrong conversation when two Bots are working.
///
/// `default_transcribe` is `createDefaultTranscribeVoice()` of
/// `src/core/voice.ts`, used when the runtime has no transcriber.
pub fn gateway_media_runtime(
    runtime: &ServiceRuntime,
    channel: &GatewayChannel,
    state_dir: &str,
    chat_id: &str,
    reply_to: &str,
    default_transcribe: TranscribeMedia,
) -> ServiceRuntime {
    media_runtime(runtime, Rc::new(channel.clone()), state_dir, chat_id, reply_to, default_transcribe)
}

/// The same for any channel.
pub fn media_runtime(
    runtime: &ServiceRuntime,
    channel: Rc<dyn CoreChannel>,
    state_dir: &str,
    chat_id: &str,
    reply_to: &str,
    default_transcribe: TranscribeMedia,
) -> ServiceRuntime {
    let transcriber = Rc::new(Transcriber {
        transcribe: runtime.transcribe_media.clone().unwrap_or(default_transcribe),
        runtime: runtime.clone(),
        channel,
        state_dir: state_dir.to_owned(),
        chat_id: chat_id.to_owned(),
        reply_to: reply_to.to_owned(),
    });
    let transcribe: TranscribeMedia = Rc::new(move |file, options| {
        let transcriber = transcriber.clone();
        Box::pin(async move { transcriber.run(file, options).await })
    });
    ServiceRuntime { transcribe_media: Some(transcribe), ..runtime.clone() }
}

struct Transcriber {
    transcribe: TranscribeMedia,
    runtime: ServiceRuntime,
    channel: Rc<dyn CoreChannel>,
    state_dir: String,
    chat_id: String,
    reply_to: String,
}

impl Transcriber {
    async fn run(&self, file: String, options: TranscribeOptions) -> Res<String> {
        check(options.abort_signal.as_ref())?;
        let locale = load_instance_config(&self.state_dir).await.locale;
        let mut progress =
            Progress { channel: self.channel.clone(), locale, file_name: path::basename(&file).to_owned(), started_at: time::now_ms(), message_id: None };
        // Status delivery is best effort; it cannot turn a successful
        // transcription into a failure or prevent cancellation when the client
        // disconnects.
        let card = progress.card(&host_t!(locale, "正在转写音频…"), &host_t!(locale, "完成后 Bot 会自动继续；可点输入框旁的停止按钮取消。"), true);
        let options_ = SendOptions { reply_to: Some(self.reply_to.clone()), ..SendOptions::default() };
        progress.message_id = self.channel.send(&self.chat_id, SendInput::Card(card), options_).await.ok();
        let active_run = progress.message_id.as_ref().and_then(|_| self.run_of(&options));
        if let Some(run) = &active_run {
            run.has_run_card.set(true);
        }
        let mut stopped_card_rendered = false;
        let transcribed = self.transcribe(file, &options, &progress, &mut stopped_card_rendered).await;
        if let Some(run) = active_run
            && !stopped_card_rendered
        {
            run.has_run_card.set(false);
        }
        let text = transcribed?;
        check(options.abort_signal.as_ref())?;
        Ok(text)
    }

    /// The run that is preparing this attachment.
    fn run_of(&self, options: &TranscribeOptions) -> Option<Rc<ActiveRun>> {
        let signal = options.abort_signal.as_ref()?;
        let key = build_core_conversation_key(&self.chat_id, None);
        let concurrent = self.runtime.concurrent_runs.get(&key).unwrap_or_default();
        self.runtime.active_runs.get(&key).into_iter().chain(concurrent).find(|run| run.abort_controller.signal().same(signal))
    }

    async fn transcribe(&self, file: String, options: &TranscribeOptions, progress: &Progress, stopped: &mut bool) -> Res<String> {
        let (locale, signal) = (progress.locale, options.abort_signal.as_ref());
        let explained = |reason: String| if options.answers_failure { String::new() } else { reason };
        let silent = || (host_t!(locale, "未识别到语音"), explained(host_t!(locale, "请检查录音内容后重试。")));
        let attempt = async {
            check(signal)?;
            let text = (self.transcribe)(file, options.clone()).await?;
            check(signal)?;
            let (title, body) = if trim(&text).is_empty() { silent() } else { (host_t!(locale, "音频转写完成"), progress.excerpt(&text)) };
            progress.update(&title, &body).await?;
            Ok::<_, JsError>(text)
        };
        let error = match attempt.await {
            Ok(text) => return Ok(text),
            Err(error) if error.message() == "gateway_stopped" => return Err(error),
            Err(error) => error,
        };
        let partial = partial_media_transcription(&error);
        let aborted = signal.is_some_and(AbortSignal::is_aborted);
        let failure = |reason| explained(render_core_audio_transcription_failure(locale, reason));
        let (title, body) = if !aborted && is_no_local_speech_error(&error) {
            silent()
        } else {
            let title = match partial {
                _ if aborted => host_t!(locale, "已停止转写"),
                Some(_) => host_t!(locale, "部分转写完成"),
                None => host_t!(locale, "转写未完成"),
            };
            let body = if let Some(partial) = partial {
                let missing: Vec<String> = partial.failed_chunk_numbers.iter().map(i64::to_string).collect();
                let label = host_t!(locale, "缺失片段");
                format!("{label}: {} / {}\n\n{}", missing.join(", "), partial.total_chunks, progress.excerpt(&partial.transcript))
            } else if aborted {
                host_t!(locale, "原录音仍保留在对话中。")
            } else if is_cloud_asr_required_error(&error) {
                failure(cloud_failure(error.get("reason")))
            } else if is_qing_yu_unavailable_error(&error) {
                failure(TranscriptionFailure::Qingyu)
            } else if is_missing_speech_converter_error(&error) {
                failure(TranscriptionFailure::Converter)
            } else {
                host_t!(locale, "原录音仍保留在对话中。")
            };
            (title, body)
        };
        let updated = progress.update(&title, &body).await?;
        *stopped = aborted && updated;
        Err(error)
    }
}

/// The property `reason` of a `CloudAsrRequiredError`.
pub(crate) fn cloud_failure(reason: Option<Value>) -> TranscriptionFailure {
    match reason.as_ref().and_then(Value::as_str) {
        Some("failed") => TranscriptionFailure::Failed,
        Some("empty") => TranscriptionFailure::Empty,
        Some("audio") => TranscriptionFailure::Audio,
        _ => TranscriptionFailure::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use async_trait::async_trait;
    use tb_core_api::MessageId;
    use tb_media::message_normalizer::ChatMode;
    use tb_media::shared_local_asr::no_local_speech_error;
    use tb_media::voice::missing_speech_converter_error;

    use super::*;

    /// Keeps the latest state of the status card.
    #[derive(Default)]
    struct App(RefCell<Vec<String>>);

    impl App {
        fn show(&self, card: &Card) {
            let elements = card.body["body"]["elements"].as_array().unwrap();
            *self.0.borrow_mut() =
                elements.iter().map(|element| element["content"].as_str().or(element["text"]["content"].as_str()).unwrap().to_owned()).collect();
        }
    }

    #[async_trait(?Send)]
    impl CoreChannel for App {
        async fn send(&self, _to: &str, input: SendInput, _options: SendOptions) -> Res<MessageId> {
            let SendInput::Card(card) = input else { panic!("not a card") };
            self.show(&card);
            Ok("msg_card".to_owned())
        }
        async fn update_card(&self, _message_id: &str, card: Card, _run_plan_refresh: bool) -> Res {
            self.show(&card);
            Ok(())
        }
        async fn recall_message(&self, _message_id: &str) -> Res {
            unreachable!()
        }
        async fn add_reaction(&self, _message_id: &str, _emoji_type: &str) -> Res<String> {
            unreachable!()
        }
        async fn remove_reaction(&self, _message_id: &str, _reaction_id: &str) -> Res {
            unreachable!()
        }
        async fn remove_reaction_by_emoji(&self, _message_id: &str, _emoji_type: &str) -> Res<bool> {
            unreachable!()
        }
        async fn get_chat_mode(&self, _chat_id: &str) -> Res<ChatMode> {
            unreachable!()
        }
        async fn download_resource(&self, _file_key: &str) -> Res<bytes::Bytes> {
            unreachable!()
        }
    }

    /// What the status card says in the end.
    async fn card_of(state_dir: &str, result: fn() -> Res<String>, answers_failure: bool) -> Vec<String> {
        let app = Rc::new(App::default());
        let transcribe: TranscribeMedia = Rc::new(move |_, _| Box::pin(std::future::ready(result())));
        let runtime = media_runtime(&ServiceRuntime::new(None), app.clone(), state_dir, "gw_chat", "msg_voice", transcribe);
        let options = TranscribeOptions { answers_failure, ..TranscribeOptions::default() };
        let _ = (runtime.transcribe_media.unwrap())("/files/voice.webm".to_owned(), options).await;
        app.0.take()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_card_leaves_the_reason_to_a_reply_that_follows() {
        let state_dir = std::env::temp_dir().join(format!("tb-media-{}", std::process::id()));
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(state_dir.join("config.json"), r#"{"engine":"codex","locale":"zh"}"#).unwrap();
        let bot = state_dir.to_str().unwrap();
        let kept = "原录音仍保留在对话中。";
        let cases: [(fn() -> Res<String>, &str, Option<&str>, &str); 4] = [
            (|| Err(no_local_speech_error()), "**未识别到语音**", None, "请检查录音内容后重试。"),
            (|| Ok("  ".to_owned()), "**未识别到语音**", None, "请检查录音内容后重试。"),
            (|| Err(missing_speech_converter_error()), "**转写未完成**", None, "Bot 所在主机缺少 ffmpeg"),
            (|| Err(JsError::new("asr down")), "**转写未完成**", Some(kept), kept),
        ];
        for (result, title, body, alone) in cases {
            let expected: Vec<&str> = [title, "voice.webm"].into_iter().chain(body).collect();
            assert_eq!(card_of(bot, result, true).await, expected);
            let card = card_of(bot, result, false).await;
            assert!(card.len() == 3 && card[0] == title && card[2].starts_with(alone), "{card:?}");
        }
        assert_eq!(card_of(bot, || Ok("你好".to_owned()), true).await, ["**音频转写完成**", "voice.webm", "你好"]);
        std::fs::remove_dir_all(state_dir).unwrap();
    }
}
