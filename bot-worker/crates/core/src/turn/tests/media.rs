//! Recordings, videos and files of a message (`core-service-compat.test.ts`,
//! `audio-recording-vs-upload.test.ts`).
use tb_core_api::TranscribeOptions;
use tb_js::{JsError, json};
use tb_media::asr_cloud::cloud_asr_required_error;
use tb_media::media_transcript::partial_media_transcription_error;
use tb_media::message_normalizer::ResourceDescriptor;
use tb_media::video_input::{PreparedVideoInput, VideoInputMode};

use super::*;

pub(super) fn with_file(message: IncomingMessage, kind: &str, name: &str) -> IncomingMessage {
    let mut resources = message.resources.clone();
    resources.push(ResourceDescriptor {
        kind: kind.to_owned(),
        file_key: Some(format!("key_{name}")),
        file_name: Some(name.to_owned()),
        recording: (kind == "audio").then_some(true),
        ..ResourceDescriptor::default()
    });
    IncomingMessage { resources, ..message }
}

type Heard = Rc<RefCell<Vec<(String, TranscribeOptions)>>>;

/// Transcribes every recording like this.
fn transcribes(bot: &mut Bot, transcript: impl Fn(&str) -> Res<String> + 'static) -> Heard {
    let heard = Heard::default();
    let log = heard.clone();
    bot.runtime.transcribe_media = Some(Rc::new(move |path, options| {
        let result = transcript(path::basename(&path));
        log.borrow_mut().push((path, options));
        Box::pin(std::future::ready(result))
    }));
    heard
}

/// Every video is this long.
fn videos(bot: &mut Bot, seconds: f64) {
    bot.hooks.prepare_video_input = Some(Rc::new(move |path, _| {
        let short = seconds <= 10.0;
        let frame_paths = if short { vec![format!("{path}.frames/frame-01.jpg"), format!("{path}.frames/frame-02.jpg")] } else { vec![] };
        let mode = if short { VideoInputMode::Frames } else { VideoInputMode::Direct };
        Box::pin(async move { Ok(PreparedVideoInput { duration_seconds: Some(seconds), frame_paths, mode }) })
    }));
}

fn names(files: &[String]) -> Vec<&str> {
    files.iter().map(|file| path::basename(file)).collect()
}

#[test]
fn recordings_and_videos_become_text_before_the_engine_starts() {
    local(async {
        let mut bot = Bot::codex();
        let heard = transcribes(&mut bot, |name| Ok(format!("transcript:{name}")));
        videos(&mut bot, 7.0);
        bot.says("done");
        let input = with_file(with_file(message("om_1", "整理这两段素材"), "audio", "voice.m4a"), "video", "clip.mp4");
        assert!(bot.run(input).await.unwrap());
        let input = bot.bridge.input(0);
        assert!(input.text.contains("整理这两段素材") && input.text.contains("[Bridge video prepared]"), "{}", input.text);
        assert_eq!(input.text.matches("[Bridge media transcription completed]").count(), 2);
        assert!(input.text.contains("Do not inspect, probe, split, or transcribe the attached media again"));
        assert!(
            names(&input.files).ends_with(&["frame-01.jpg", "frame-02.jpg", names(&input.files)[2]]) && input.files[2].contains("clip.mp4"),
            "{:?}",
            input.files
        );
        // Transcripts are no words of the owner.
        let written = "整理这两段素材\n\n[audio:key_voice.m4a voice.m4a]\n[video:key_clip.mp4 clip.mp4]";
        assert_eq!(input.authored_text.as_deref(), Some(written));
        let kinds: Vec<_> = heard.borrow().iter().map(|(_, options)| options.media_kind).collect();
        assert_eq!(kinds, [Some("audio"), Some("video")]);
        let (_, options) = heard.borrow()[0].clone();
        assert_eq!((options.message_text.as_deref(), options.reuse), (Some(written), Some((CHAT.to_owned(), "key_voice.m4a".to_owned()))));
        assert!(options.state_dir == Some(bot.state_dir()) && options.abort_signal.is_some());
    });
}

#[test]
fn an_incomplete_transcript_names_its_gap() {
    local(async {
        let mut bot = Bot::codex();
        transcribes(&mut bot, |_| Err(partial_media_transcription_error("first part\nthird part".to_owned(), vec![2], 3)));
        bot.says("done");
        assert!(bot.run(with_file(message("om_1", "总结录音"), "audio", "meeting.m4a")).await.unwrap());
        let text = bot.bridge.input(0).text;
        assert!(
            text.contains("[Bridge media transcription partial]") && text.contains("missing audio chunk(s): 2/3") && text.contains("first part\nthird part"),
            "{text}"
        );
        assert!(!text.contains("[Bridge media transcription completed]"));
        assert!(bot.logged(json!({ "type": "file.accepted", "outcome": "partial", "metadata": { "failedChunkNumbers": [2], "totalChunks": 3 } })));
    });
}

#[test]
fn a_silent_video_still_reaches_the_engine() {
    local(async {
        let mut bot = Bot::codex();
        transcribes(&mut bot, |_| Err(JsError::new("video has no audio stream")));
        videos(&mut bot, 7.0);
        bot.says("I can see the game result");
        assert!(bot.run(with_file(message("om_1", "看看这个视频"), "video", "game.mp4")).await.unwrap());
        let input = bot.bridge.input(0);
        assert!(input.text.contains("[Bridge video prepared]") && input.files.len() == 3, "{:?}", input.files);
        assert!(bot.channel.texts().is_empty());
        assert_eq!(bot.card.last(), "done: I can see the game result");
    });
}

#[test]
fn a_long_video_is_handed_over_without_a_transcript() {
    local(async {
        let mut bot = Bot::codex();
        let heard = transcribes(&mut bot, |_| Ok("should not run".to_owned()));
        videos(&mut bot, 30.0);
        bot.says("done");
        assert!(bot.run(with_file(message("om_1", "分析这个长视频"), "video", "long.mp4")).await.unwrap());
        let input = bot.bridge.input(0);
        assert!(heard.borrow().is_empty() && input.files.len() == 1 && input.files[0].contains("long.mp4"), "{:?}", input.files);
        assert!(input.text.contains("exceeds 10 seconds"), "{}", input.text);
    });
}

/// A video sent as a file is a video; a document beside it is not transcribed.
#[test]
fn a_video_sent_as_a_file_is_transcribed_too() {
    for heard in [true, false] {
        local(async move {
            let mut bot = Bot::codex();
            transcribes(&mut bot, move |name| if heard { Ok(format!("transcript:{name}")) } else { Err(JsError::new("asr exploded")) });
            videos(&mut bot, 7.0);
            bot.says("done");
            let input = with_file(with_file(message("om_1", "帮我看一下"), "file", "clip.mp4"), "file", "合同.docx");
            assert!(bot.run(input).await.unwrap());
            let input = bot.bridge.input(0);
            assert_eq!(input.text.contains("[Bridge media transcription completed]"), heard);
            assert!(
                input.files.iter().any(|file| file.contains("合同.docx")) && input.files.iter().any(|file| file.ends_with("clip.mp4")),
                "{:?}",
                input.files
            );
            assert!(bot.channel.texts().is_empty());
        });
    }
}

/// An uploaded audio file stays a file; only recordings are transcribed.
#[test]
fn uploaded_audio_is_not_a_voice_message() {
    for (name, recording, transcribed) in [
        ("meeting.m4a", Some(false), false),
        ("podcast.mp3", None, false),
        ("voice-1791780593981.m4a", Some(false), false),
        ("voice-1791780593999.m4a", Some(true), true),
        ("voice-1791780594000.webm", None, true),
    ] {
        local(async move {
            let mut bot = Bot::new(json!({ "engine": "pi" }));
            let heard = transcribes(&mut bot, |_| Ok("录音转写内容".to_owned()));
            bot.says("done");
            let mut input = with_file(message("om_1", "原样保留附件"), "audio", name);
            input.resources[0].recording = recording;
            assert!(bot.run(input).await.unwrap());
            let input = bot.bridge.input(0);
            assert_eq!((heard.borrow().len(), input.text.contains("录音转写内容")), (usize::from(transcribed), transcribed), "{name}");
            // A recording is only its text; a file is there to work with.
            assert_eq!(input.files.iter().any(|file| file.contains(name)), !transcribed, "{name}: {:?}", input.files);
        });
    }
}

#[test]
fn a_voice_message_that_cannot_be_understood_ends_the_turn() {
    let failures: [(&str, fn() -> JsError, &str); 3] = [
        ("en", || JsError::new("asr down"), "Audio transcription failed. Please send text or a shorter audio file."),
        ("zh", || cloud_asr_required_error("failed"), ""),
        ("zh", || JsError::class(&["NoLocalSpeechError"], "no speech"), ""),
    ];
    for (locale, error, text) in failures {
        local(async move {
            let mut bot = Bot::new(json!({ "engine": "codex", "locale": locale }));
            transcribes(&mut bot, move |_| Err(error()));
            assert!(bot.run(with_file(message("om_1", "summarize this"), "audio", "voice.m4a")).await.unwrap());
            assert_eq!((bot.bridge.turns(), bot.channel.texts().len()), (0, 1));
            assert!(text.is_empty() || bot.channel.texts() == [text], "{:?}", bot.channel.texts());
            assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "error", "metadata": { "phase": "prepare", "kind": "audio" } })));
            assert!(bot.runtime.active_runs.get(KEY).is_none());
        });
    }
}

/// A stop ends the transcription at once and is not reported as its failure.
#[test]
fn a_stop_during_a_transcription_is_an_interruption() {
    local(async {
        let mut bot = Bot::codex();
        let runs = bot.runtime.active_runs.clone();
        bot.runtime.transcribe_media = Some(Rc::new(move |_, options| {
            let runs = runs.clone();
            Box::pin(async move {
                let run = runs.get(KEY).unwrap();
                assert!(run.preparing_media.get());
                run.abort_controller.abort();
                Err(options.abort_signal.unwrap().cancelled().await)
            })
        }));
        assert!(bot.run(with_file(message("om_1", ""), "audio", "voice.m4a")).await.unwrap());
        assert_eq!((bot.bridge.turns(), bot.channel.texts(), bot.outcomes()), (0, vec!["已停止。".to_owned()], vec![json!({ "outcome": "cancelled" })]));
        assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "interrupted", "metadata": { "phase": "prepare" } })));
    });
}

#[test]
fn downloads_are_gone_after_the_turn_only_when_they_expire() {
    local(async {
        let bot = Bot::codex();
        bot.answer(|input| async move {
            assert_eq!(std::fs::read_to_string(&input.files[0]).unwrap(), "content of key_note.txt");
            assert!(std::fs::metadata(input.request_output_dir.unwrap()).unwrap().is_dir());
            Ok(said("Done from bridge"))
        });
        assert!(bot.run(with_file(message("om_1", "hello"), "file", "note.txt")).await.unwrap());
        let kept = bot.bridge.input(0).files[0].clone();
        assert!(std::fs::exists(&kept).unwrap(), "a later turn may still need {kept}");
        assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "success", "metadata": { "attachments": 1 } })));
    });
}
