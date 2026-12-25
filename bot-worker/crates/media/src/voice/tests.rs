//! Ported from tests/core-voice, asr-cloud-routing and shared-local-asr. The
//! programs are shell scripts and the services are servers of the test.
use super::*;
use crate::asr_watchdog::AsrWatchdogOptions;
use crate::http::routes;
use crate::media_transcript::partial_media_transcription;
use crate::shared_local_asr::is_qing_yu_unavailable_error;
use crate::testing::{Reply, Request, Server, Temp, local};
use std::cell::RefCell;
use tb_js::AbortController;

const QWEN: &str = r#"{"ok":true,"state":"ready","model":"Qwen3-ASR-0.6B","service":"qingyu-local-v1"}"#;
const SENSE: &str = r#"{"ok":true,"model":"SenseVoiceSmall-int8"}"#;
const XASR: &str = r#"{"ok":true,"service":"qingyu-xasr-v1","model":"X-ASR-zh-en-480ms-int8"}"#;

struct Lab {
    root: Temp,
    options: VoiceOptions,
    /// Failures that would have repaired the service.
    repairs: Rc<RefCell<Vec<String>>>,
}

impl Lab {
    /// `duration` is what ffprobe says, or fails with; ffmpeg makes `chunks`
    /// files and writes its arguments to `ffmpeg.log`.
    fn new(duration: Result<&str, &str>, chunks: usize) -> Self {
        let root = Temp::new();
        let says = match duration {
            Ok(seconds) => format!("echo {seconds}"),
            Err(message) => format!("echo '{message}' >&2; exit 1"),
        };
        let ffprobe = root.script(
            "ffprobe",
            &format!("echo run >> \"$0.log\"\ncase \"$*\" in *codec_type*) echo '{{\"streams\":[{{\"codec_type\":\"audio\"}}]}}';; *) {says};; esac"),
        );
        let ffmpeg = root.script(
            "ffmpeg",
            &format!("printf '%s\\n' \"$@\" >> \"$0.log\"\nfor last; do :; done\ncase \"$last\" in *%03d*) n=0; while [ $n -lt {chunks} ]; do echo wav > \"$(printf \"$last\" $n)\"; n=$((n+1)); done;; *) head -c 100 /dev/zero > \"$last\";; esac"),
        );
        let repairs = Rc::<RefCell<Vec<String>>>::default();
        let seen = repairs.clone();
        let watchdog = AsrWatchdog::new(AsrWatchdogOptions {
            service_command: Some("repair".into()),
            restart_after_failures: Some(1.0),
            restart_cooldown_ms: Some(0.0),
            now: None,
            spawn_service: Some(Rc::new(move |command| {
                seen.borrow_mut().push(command);
                Box::pin(async { Ok(()) })
            })),
        });
        let options = VoiceOptions {
            cli_python: Some(String::new()),
            cli_script: Some(String::new()),
            watchdog: Some(Rc::new(watchdog)),
            ffprobe_path: Some(ffprobe),
            ffmpeg_path: Some(ffmpeg),
            http_retry_delay_ms: Some(1.0),
            env: Some(Env::new()),
            ..VoiceOptions::default()
        };
        Self { root, options, repairs }
    }
    /// `name` prints a transcript of the file it was asked about.
    fn cli(&mut self, body: &str) {
        self.options.cli_python = Some(self.root.script("python", &format!("echo \"$2\" >> \"$0.log\"\n{body}")));
        self.options.cli_script = Some("transcribe.py".into());
    }
    fn http(&mut self, server: &Server) {
        self.options.http_url = Some(format!("http://127.0.0.1:{}/transcribe", server.port));
    }
    fn lines(&self, log: &str) -> Vec<String> {
        std::fs::read_to_string(self.root.path(log)).unwrap_or_default().lines().map(str::to_owned).collect()
    }
    async fn run(&self, file: &str) -> Res<String> {
        self.with(file, TranscribeMediaOptions::default()).await
    }
    async fn with(&self, file: &str, options: TranscribeMediaOptions) -> Res<String> {
        create_default_transcribe_voice(self.options.clone())(file.to_owned(), options).await
    }
}

/// `chunk-000 transcript` for `…/chunk-000.wav`
fn named(request: &Request) -> Reply {
    Reply::text(200, format!(" {} transcript\n", path::basename(&request.file()).trim_end_matches(".wav")))
}
fn message(result: Res<String>) -> String {
    result.unwrap_err().message().to_owned()
}

#[test]
fn long_audio_is_split_and_the_parts_are_removed() {
    local(async {
        let server = Server::start(named).await;
        let mut lab = Lab::new(Ok("1069.261333"), 2);
        lab.http(&server);
        (lab.options.chunk_after_seconds, lab.options.chunk_seconds) = (Some(300.0), Some(120.0));
        assert_eq!(lab.run("/tmp/long-meeting.m4a").await.unwrap(), "chunk-000 transcript\nchunk-001 transcript");
        let files = server.files();
        assert!(files.len() == 2 && files.iter().all(|file| file.contains("/cctb-asr-chunks-") && !Path::new(file).exists()));
        let pattern = path::join(&[&path::dirname(&files[0]), "chunk-%03d.wav"]);
        let expected = format!(
            "-nostdin -hide_banner -loglevel error -i /tmp/long-meeting.m4a -vn -map_metadata -1 -c:a pcm_s16le -ac 1 -ar 16000 -f segment -segment_time 120 -reset_timestamps 1 {pattern}"
        );
        assert_eq!(lab.lines("ffmpeg.log").join(" "), expected);
        assert!(lab.repairs.borrow().is_empty());
        // Segments stay below the hard limit of the service.
        lab.options.chunk_seconds = Some(99_999.0);
        lab.run("/tmp/long-meeting.m4a").await.unwrap();
        assert!(lab.lines("ffmpeg.log").contains(&"270".to_owned()));
    });
}

#[test]
fn a_failed_part_gives_a_partial_transcript() {
    local(async {
        let server = Server::start(|request| if request.file().contains("chunk-001") { Reply::text(500, "") } else { named(request) }).await;
        let mut lab = Lab::new(Ok("1069"), 3);
        lab.http(&server);
        let error = lab.run("/tmp/long-meeting.m4a").await.unwrap_err();
        let partial = partial_media_transcription(&error).unwrap();
        assert_eq!(
            (partial.transcript.as_str(), partial.failed_chunk_numbers.as_slice(), partial.total_chunks),
            ("chunk-000 transcript\nchunk-002 transcript", &[2][..], 3)
        );
        assert_eq!(lab.repairs.borrow().len(), 1);
        let mut lab = Lab::new(Ok("1069"), 0);
        lab.http(&server);
        assert_eq!(message(lab.run("/tmp/long-meeting.m4a").await), "ffmpeg did not produce ASR audio chunks");
        let failing = Server::start(|_| Reply::text(200, " \n")).await;
        let mut lab = Lab::new(Ok("1069"), 2);
        lab.http(&failing);
        assert_eq!(message(lab.run("/tmp/a.m4a").await), "ASR chunk transcription failed or returned empty for all chunks");
    });
}

#[test]
fn a_busy_service_is_asked_again_before_the_program_starts() {
    local(async {
        let count = Cell::new(0);
        let server = Server::start(move |request| {
            count.set(count.get() + 1);
            match count.get() {
                1 => Reply::text(503, ""),
                2 => Reply::drop(),
                _ => named(request),
            }
        })
        .await;
        let mut lab = Lab::new(Ok("30"), 0);
        lab.http(&server);
        lab.cli("echo cli");
        lab.options.http_retry_window_ms = Some(5000.0);
        assert_eq!(lab.run("/tmp/voice.ogg").await.unwrap(), "voice.ogg transcript");
        assert_eq!((server.files().len(), lab.lines("python.log").len()), (3, 0));
        let refusing = Server::start(|_| Reply::text(400, "")).await;
        lab.http(&refusing);
        assert_eq!(lab.run("/tmp/voice.ogg").await.unwrap(), "cli");
        assert_eq!((refusing.files().len(), lab.lines("python.log")), (1, vec!["/tmp/voice.ogg".to_owned()]));
        assert!(lab.repairs.borrow().is_empty());
    });
}

#[test]
fn the_program_gets_short_parts_and_its_problems_are_named() {
    local(async {
        let server = Server::start(|_| Reply::text(503, "")).await;
        let mut lab = Lab::new(Ok("90"), 2);
        lab.http(&server);
        lab.cli("echo \"$(basename \"$2\") transcript\"");
        lab.options.http_retry_window_ms = Some(0.0);
        assert_eq!(lab.run("/tmp/meeting.m4a").await.unwrap(), "chunk-000.wav transcript\nchunk-001.wav transcript");
        assert_eq!((server.files().len(), lab.lines("python.log").len()), (1, 2));
        assert!(lab.lines("ffmpeg.log").contains(&"45".to_owned()));
        let mut lab = Lab::new(Ok("30"), 0);
        lab.options.http_url = Some(String::new());
        assert!(message(lab.run("/tmp/a.ogg").await).starts_with("ASR not configured: set ASR_HTTP_URL or ASR_CLI_PYTHON"));
        lab.cli("echo");
        assert_eq!(message(lab.run("/tmp/a.ogg").await), "ASR CLI returned an empty transcript");
        lab.cli("echo ' model missing ' >&2; exit 2");
        assert_eq!(message(lab.run("/tmp/a.ogg").await), "model missing");
    });
}

#[test]
fn video_and_large_files_of_unknown_length_are_converted_first() {
    local(async {
        let server = Server::start(named).await;
        for duration in [Ok("37.5"), Err("ffprobe failed")] {
            let mut lab = Lab::new(duration, 1);
            lab.http(&server);
            let video = lab.root.write("short-clip.mp4", "video");
            assert_eq!(lab.run(&video).await.unwrap(), "chunk-000 transcript");
        }
        let mut lab = Lab::new(Err("ffprobe missing"), 1);
        lab.http(&server);
        let audio = lab.root.write("meeting.m4a", vec![0; 128 * 1024]);
        assert_eq!(lab.run(&audio).await.unwrap(), "meeting.m4a transcript");
        lab.root.write("meeting.m4a", vec![0; 128 * 1024 + 1]);
        assert_eq!(lab.run(&audio).await.unwrap(), "chunk-000 transcript");
        lab.options.ffmpeg_path = Some("tb-none-such".into());
        assert!(is_missing_speech_converter_error(&lab.run(&audio).await.unwrap_err()));
    });
}

#[test]
fn a_stopped_turn_ends_the_request_and_the_program() {
    local(async {
        let server = Server::start(|_| Reply::hang()).await;
        let mut lab = Lab::new(Ok("30"), 0);
        lab.http(&server);
        lab.cli("exec sleep 30");
        let stop = |when: Rc<dyn Fn() -> bool>| {
            let controller = AbortController::new();
            let signal = controller.signal();
            tb_js::spawn(async move {
                while !when() {
                    time::sleep(10).await;
                }
                controller.abort_with(JsError::new("stopped by user"));
            });
            TranscribeMediaOptions { abort_signal: Some(signal), ..Default::default() }
        };
        let seen = server.requests.clone();
        let options = stop(Rc::new(move || !seen.borrow().is_empty()));
        assert_eq!(message(lab.with("/tmp/voice.ogg", options).await), "stopped by user");
        assert_eq!((server.files().len(), lab.lines("python.log").len(), lab.repairs.borrow().len()), (1, 0, 0));
        lab.options.http_url = Some(String::new());
        let started = std::time::Instant::now();
        let log = lab.root.path("python.log");
        let options = stop(Rc::new(move || Path::new(&log).exists()));
        assert_eq!(message(lab.with("/tmp/voice.ogg", options).await), "The operation was aborted");
        assert!(started.elapsed().as_secs() < 10);
        let options = stop(Rc::new(|| true));
        time::sleep(20).await;
        assert_eq!(message(lab.with("/tmp/voice.ogg", options).await), "stopped by user");
    });
}

#[test]
fn a_dead_service_is_reported_once_to_the_watchdog() {
    local(async {
        let server = Server::start(|request| match request.path.as_str() {
            "/empty" => Reply::text(200, ""),
            "/hang" => Reply::hang(),
            _ => Reply::drop(),
        })
        .await;
        for (path, expected) in
            [("/empty", "ASR HTTP server returned an empty transcript"), ("/hang", "The operation was aborted due to timeout"), ("/", "fetch failed")]
        {
            let mut lab = Lab::new(Ok("30"), 0);
            lab.options.http_url = Some(format!("http://127.0.0.1:{}{path}", server.port));
            lab.options.http_timeout_ms = Some(100.0);
            assert_eq!(message(lab.run("/tmp/voice.ogg").await), expected);
            assert_eq!(*lab.repairs.borrow(), ["repair"]);
        }
    });
}

/// `<dir>/.venv/bin/python` stands in for the operator's Tingwu script.
fn tingwu(lab: &Lab, body: &str) -> Env {
    lab.root.write("tingwu/tingwu_transcribe.py", "");
    let write = "for a; do [ \"$prev\" = --out-dir ] && out=\"$a\"; prev=\"$a\"; done";
    lab.root.script(
        "tingwu/.venv/bin/python",
        &format!("printf '%s\\n' \"$@\" >> '{}'\necho 'fake stdout'; echo 'fake stderr' >&2\n{write}\n{body}", lab.root.path("cloud.log")),
    );
    [("TINGWU_ASR_DIR", lab.root.path("tingwu"))].into_iter().collect()
}
const CLOUD: &str = "printf ' cloud transcript\\n' > \"$out/transcription.txt\"";

async fn cloud_lab(duration: Result<&str, &str>, server: &Server, body: &str) -> Lab {
    let mut lab = Lab::new(duration, 1);
    lab.http(server);
    lab.options.env = Some(tingwu(&lab, body));
    lab.options.state_dir = Some(lab.root.path("state"));
    (lab.options.chunk_after_seconds, lab.options.max_audio_seconds) = (Some(100_000.0), Some(100_000.0));
    lab
}

#[test]
fn long_recordings_go_to_the_cloud_with_exact_arguments() {
    local(async {
        let server = Server::start(|_| Reply::text(200, "local")).await;
        let lab = cloud_lab(Ok("60"), &server, CLOUD).await;
        assert_eq!(lab.run("/tmp/short-note.m4a").await.unwrap(), "local");
        assert_eq!((server.files().len(), lab.lines("cloud.log").len()), (1, 0));
        let mut lab = cloud_lab(Ok("900"), &server, CLOUD).await;
        assert_eq!(lab.run("/tmp/long meeting.m4a").await.unwrap(), "cloud transcript");
        assert_eq!(server.files().len(), 1);
        let args = lab.lines("cloud.log");
        let job = args.last().unwrap().clone();
        assert_eq!(
            args[..11].join("|"),
            format!(
                "{}|--file|/tmp/long meeting.m4a|--source-language|auto|--wait|--poll-interval|5|--timeout|7200|--out-dir",
                lab.root.path("tingwu/tingwu_transcribe.py")
            )
        );
        assert!(job.starts_with(&lab.root.path("state/asr-jobs/")) && job.contains("-long-meeting.m4a-"));
        assert_eq!(std::fs::read_to_string(path::join(&[&job, "stdout.log"])).unwrap(), "fake stdout\n");
        assert_eq!(std::fs::read_to_string(path::join(&[&job, "stderr.log"])).unwrap(), "fake stderr\n");
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &str| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&job), mode(&path::join(&[&job, "transcription.txt"])), mode(&path::join(&[&job, "stderr.log"]))), (0o700, 0o600, 0o600));
        lab.options.state_dir = None;
        let mut env = lab.options.env.clone().unwrap();
        env.set("ASR_CLOUD_THRESHOLD_SECONDS", "100");
        env.set("ASR_CLOUD_TASK_TIMEOUT_SECONDS", "300");
        lab.options.env = Some(env);
        let options = TranscribeMediaOptions { state_dir: Some(lab.root.path("other")), ..Default::default() };
        assert_eq!(lab.with("/tmp/a.m4a", options).await.unwrap(), "cloud transcript");
        let args = lab.lines("cloud.log");
        assert!(args[21] == "300" && args.last().unwrap().starts_with(&lab.root.path("other/asr-jobs/")));
    });
}

#[test]
fn a_failed_cloud_job_goes_on_locally_only_in_automatic_mode() {
    local(async {
        let server = Server::start(|_| Reply::text(200, "local")).await;
        for (body, reason) in [("exit 1", "failed"), ("exit 0", "empty"), ("echo > \"$out/transcription.txt\"", "empty")] {
            let mut lab = cloud_lab(Ok("1200"), &server, body).await;
            assert_eq!(lab.run("/tmp/long.m4a").await.unwrap(), "local");
            assert!(!lab.lines("cloud.log").is_empty());
            let mut env = lab.options.env.clone().unwrap();
            env.set("ASR_CLOUD_MODE", "cloud");
            lab.options.env = Some(env);
            let before = server.files().len();
            let error = lab.run("/tmp/long.m4a").await.unwrap_err();
            assert_eq!((error.get_str("reason").as_deref(), error.code()), (Some(reason), Some("cloud_asr_required_failed")));
            assert_eq!(server.files().len(), before);
        }
        let down = Server::start(|_| Reply::text(400, "")).await;
        let lab = cloud_lab(Ok("1200"), &down, "exit 1").await;
        assert_eq!(message(lab.run("/tmp/long.m4a").await), "ASR HTTP server returned 400");
    });
}

#[test]
fn words_in_the_message_choose_the_route() {
    local(async {
        let server = Server::start(|_| Reply::text(200, "local")).await;
        let say = |text: &str| TranscribeMediaOptions { message_text: Some(text.into()), ..Default::default() };
        let lab = cloud_lab(Ok("60"), &server, CLOUD).await;
        assert_eq!(lab.with("/tmp/a.m4a", say("转写一下这段，强制云端转写")).await.unwrap(), "cloud transcript");
        let mut lab = cloud_lab(Ok("1200"), &server, CLOUD).await;
        assert_eq!(lab.with("/tmp/a.m4a", say("强制本地转写")).await.unwrap(), "local");
        lab.options.env = Some(Env::new());
        assert_eq!(lab.with("/tmp/a.m4a", say("强制云端转写")).await.unwrap(), "local");
        assert!(lab.lines("cloud.log").is_empty());
        let lab = cloud_lab(Err("ffprobe unavailable"), &server, CLOUD).await;
        assert_eq!(lab.run("/tmp/mystery.m4a").await.unwrap(), "local");
        assert!(lab.lines("cloud.log").is_empty());
    });
}

#[test]
fn only_the_sound_of_a_video_is_uploaded() {
    local(async {
        let server = Server::start(|_| Reply::text(200, "local")).await;
        let mut lab = cloud_lab(Ok("1200"), &server, CLOUD).await;
        let video = TranscribeMediaOptions { media_kind: Some("video"), ..Default::default() };
        assert_eq!(lab.with("/tmp/clip.3gp", video.clone()).await.unwrap(), "cloud transcript");
        let uploaded = lab.lines("cloud.log")[2].clone();
        assert!(uploaded.contains("/tarobot-asr-audio-") && uploaded.ends_with("/audio.wav") && !Path::new(&uploaded).exists());
        let expected =
            format!("-nostdin -v error -i /tmp/clip.3gp -map 0:a:0 -vn -sn -dn -map_metadata -1 -ac 1 -ar 16000 -c:a pcm_s16le -fs 67108864 {uploaded}");
        assert_eq!(lab.lines("ffmpeg.log").join(" "), expected);
        // Without the extraction nothing is uploaded.
        lab.options.ffmpeg_path = Some("tb-none-such".into());
        let mut env = lab.options.env.clone().unwrap();
        env.set("ASR_CLOUD_MODE", "cloud");
        lab.options.env = Some(env);
        let before = lab.lines("cloud.log").len();
        let error = lab.with("/tmp/clip.3gp", video).await.unwrap_err();
        assert_eq!((error.get_str("reason").as_deref(), lab.lines("cloud.log").len()), (Some("audio"), before));
    });
}

#[test]
fn a_stopped_cloud_job_is_not_repeated_locally() {
    local(async {
        let server = Server::start(|_| Reply::text(200, "local")).await;
        let lab = cloud_lab(Ok("1200"), &server, "exec sleep 30").await;
        let controller = AbortController::new();
        let options = TranscribeMediaOptions { abort_signal: Some(controller.signal()), ..Default::default() };
        let log = lab.root.path("cloud.log");
        tb_js::spawn(async move {
            while !Path::new(&log).exists() {
                time::sleep(10).await;
            }
            controller.abort();
        });
        let error = lab.with("/tmp/a.m4a", options).await.unwrap_err();
        assert!(is_cloud_asr_cancelled_error(&error) && server.files().is_empty());
    });
}

/// A new home whose QingYu worker is `server`, reached through `port`.
fn shared_lab(duration: &str, port: u16, server: &Server) -> Lab {
    let mut lab = Lab::new(Ok(duration), 2);
    for real in [8412, 18412, 18413, 18414] {
        routes::set(real, (real == port).then_some(server.port));
    }
    (lab.options.cli_python, lab.options.cli_script) = (None, None);
    lab.options.env = Some(["HOME", "QINGYU_DATA_DIR", "TAROBOT_HOST_DIR"].into_iter().map(|key| (key, lab.root.0.clone())).collect());
    lab
}
/// Answers `/health` with the current text, everything else with `status`.
async fn worker(health: &Rc<RefCell<String>>, status: &Rc<Cell<u16>>) -> Server {
    let (health, status) = (health.clone(), status.clone());
    Server::start(move |request| match request.path.as_str() {
        "/health" => Reply::text(200, health.borrow().clone()),
        "/other" => Reply::text(200, "redirected"),
        _ => Reply { location: Some("/other".into()), ..Reply::text(status.get(), "synthetic transcript") },
    })
    .await
}

#[test]
fn all_parts_use_one_shared_worker_and_the_cache_knows_it() {
    local(async {
        let (health, status) = (Rc::new(RefCell::new(SENSE.to_owned())), Rc::new(Cell::new(200)));
        let server = worker(&health, &status).await;
        let lab = shared_lab("3.5", 18413, &server);
        let transcribe = create_default_transcribe_voice(lab.options.clone());
        let file = lab.root.write("phone.m4a", "recording");
        let options = TranscribeMediaOptions { reuse: Some(("chat".into(), "id".into())), ..Default::default() };
        for _ in 0..2 {
            assert_eq!(transcribe(file.clone(), options.clone()).await.unwrap(), "synthetic transcript\nsynthetic transcript");
            assert_eq!(server.files().len(), 2);
        }
        assert!(server.files().iter().all(|file| file.ends_with(".wav") && !Path::new(file).exists()));
        // Another route must not get that transcript.
        *health.borrow_mut() = "null".into();
        let old = Server::start(|_| Reply::text(200, "old service")).await;
        routes::set(8412, Some(old.port));
        assert_eq!(transcribe(file.clone(), options).await.unwrap(), "old service");
        assert_eq!(old.files(), [file]);
        assert_eq!(lab.lines("ffmpeg.log").iter().filter(|line| *line == "-nostdin").count(), 1);
    });
}

#[test]
fn a_shared_worker_never_forwards_repairs_or_redirects() {
    local(async {
        for code in [307, 500, 503, 422] {
            let (health, status) = (Rc::new(RefCell::new(SENSE.to_owned())), Rc::new(Cell::new(code)));
            let server = worker(&health, &status).await;
            let lab = shared_lab("3.5", 18413, &server);
            let error = lab.run("note.webm").await.unwrap_err();
            assert_eq!(is_no_local_speech_error(&error), code == 422);
            assert!(server.requests.borrow().iter().all(|request| request.path != "/other"));
            assert!(server.files().len() == 2 && lab.repairs.borrow().is_empty());
        }
        let server = Server::start(|_| Reply::text(200, SENSE)).await;
        let mut lab = shared_lab("2", 18413, &server);
        lab.options.ffmpeg_path = Some("tb-none-such".into());
        assert!(is_missing_speech_converter_error(&lab.run("phone.m4a").await.unwrap_err()));
        assert!(server.files().is_empty());
    });
}

#[test]
fn a_service_without_a_program_gets_time_to_recover() {
    local(async {
        for first in [408, 429, 500, 503, 0] {
            let asked = Cell::new(false);
            let server = Server::start(move |request| match (request.path.as_str(), asked.replace(request.path != "/health" || asked.get())) {
                ("/health", _) => Reply::text(200, "null"),
                (_, false) => Reply::text(first, ""),
                _ => Reply::text(200, "recovered"),
            })
            .await;
            let mut lab = shared_lab("2", 8412, &server);
            lab.options.http_retry_window_ms = Some(5000.0);
            assert_eq!(lab.run("note.ogg").await.unwrap(), "recovered");
            assert_eq!(server.files().len(), 2);
        }
        for (code, window) in [(400, 1000.0), (422, 1000.0), (503, 0.0)] {
            let server = Server::start(move |request| if request.path == "/health" { Reply::text(200, "null") } else { Reply::text(code, "") }).await;
            let mut lab = shared_lab("2", 8412, &server);
            lab.options.http_retry_window_ms = Some(window);
            assert_eq!(message(lab.run("note.ogg").await), format!("ASR HTTP server returned {code}"));
            assert_eq!(server.files().len(), 1);
        }
        let server = Server::start(|request| if request.path == "/health" { Reply::text(200, "null") } else { Reply::text(503, "") }).await;
        let mut lab = shared_lab("2", 8412, &server);
        (lab.options.http_retry_window_ms, lab.options.http_retry_delay_ms) = (Some(20_000.0), Some(10_000.0));
        let controller = AbortController::new();
        let options = TranscribeMediaOptions { abort_signal: Some(controller.signal()), ..Default::default() };
        let seen = server.requests.clone();
        tb_js::spawn(async move {
            while seen.borrow().iter().all(|request| request.method != "POST") {
                time::sleep(5).await;
            }
            controller.abort();
        });
        assert_eq!(lab.with("note.ogg", options).await.unwrap_err().name(), "AbortError");
        assert_eq!(server.files().len(), 1);
    });
}

#[test]
fn only_a_success_starts_a_new_waiting_time() {
    local(async {
        // The first part takes longer than the whole window; the busy second
        // one is asked again.
        let count = Cell::new(0);
        let server = Server::start(move |request| {
            if request.path == "/health" {
                return Reply::text(200, "null");
            }
            count.set(count.get() + 1);
            match count.get() {
                1 => Reply { delay_ms: 700, ..Reply::text(200, "first") },
                2 => Reply::text(503, ""),
                _ => Reply::text(200, "second"),
            }
        })
        .await;
        let mut lab = shared_lab("2", 8412, &server);
        lab.options.http_retry_window_ms = Some(600.0);
        assert_eq!(lab.run("long.mp4").await.unwrap(), "first\nsecond");
        let parts: Vec<String> = server.files().iter().map(|file| path::basename(file).to_owned()).collect();
        assert_eq!(parts, ["chunk-000.wav", "chunk-001.wav", "chunk-001.wav"]);
        // Looking for a worker has used up the window: one try for each part.
        let qwen = QWEN.replace("true", "false").replace("ready", "loading");
        let resident = Server::start(move |_| Reply { delay_ms: 300, ..Reply::text(200, qwen.clone()) }).await;
        let busy = Server::start(|request| Reply { delay_ms: 300, ..Reply::text(503, request.path.clone()) }).await;
        let mut lab = shared_lab("2", 18412, &resident);
        lab.options.http_url = None;
        lab.options.http_retry_window_ms = Some(200.0);
        let probe_port = resident.port;
        lab.options.probe = Some(Rc::new(move |port, _| {
            Box::pin(async move {
                if port != 18412 {
                    return Err(JsError::new("refused").with_code("ECONNREFUSED"));
                }
                crate::http::loopback(probe_port, "/health", None, 8192, None).await.map(|answer| answer.text)
            })
        }));
        routes::set(8412, Some(busy.port));
        assert_eq!(message(lab.run("long.mp4").await), "ASR chunk transcription failed or returned empty for all chunks");
        assert_eq!(busy.files().len(), 2);
    });
}

#[test]
fn the_engine_chosen_in_qing_yu_is_pinned_for_a_recording() {
    local(async {
        let (health, status) = (Rc::new(RefCell::new(XASR.to_owned())), Rc::new(Cell::new(200)));
        let server = worker(&health, &status).await;
        let lab = shared_lab("3.5", 18414, &server);
        let select = |port: u16| lab.root.write("settings.json", format!("{{\"asrMode\":\"localQwenHTTP\",\"localQwenURL\":\"http://127.0.0.1:{port}/\"}}"));
        select(18414);
        let transcribe = create_default_transcribe_voice(lab.options.clone());
        let file = lab.root.write("phone.m4a", "recording");
        let options = TranscribeMediaOptions { reuse: Some(("chat".into(), "id".into())), ..Default::default() };
        transcribe(file.clone(), options.clone()).await.unwrap();
        assert_eq!(server.files().len(), 2);
        select(18413);
        assert!(is_qing_yu_unavailable_error(&transcribe(file.clone(), options).await.unwrap_err()));
        assert_eq!(server.files().len(), 2);
        select(18414);
        status.set(503);
        transcribe(file, TranscribeMediaOptions::default()).await.unwrap_err();
        assert_eq!(server.files().len(), 4);
    });
}
