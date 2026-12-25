//! Videos for engines that take image paths, not video.
use tb_js::json::stringify;
use tb_js::number::parse_float;
use tb_js::string::{to_fixed, trim};
use tb_js::{AbortSignal, Res, fs, path, re};

use crate::exec::{ExecOptions, exec_text};

pub const SHORT_VIDEO_AUTO_FRAME_SECONDS: f64 = 10.0;
pub const SHORT_VIDEO_MAX_FRAMES: usize = 10;
const VIDEO_PROBE_TIMEOUT_MS: u64 = 10_000;
const VIDEO_FRAME_TIMEOUT_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoInputMode {
    Frames,
    Direct,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreparedVideoInput {
    pub duration_seconds: Option<f64>,
    pub frame_paths: Vec<String>,
    pub mode: VideoInputMode,
}

#[derive(Clone, Default)]
pub struct VideoInputOptions {
    /// `ffprobe` when absent.
    pub ffprobe_path: Option<String>,
    /// `ffmpeg` when absent.
    pub ffmpeg_path: Option<String>,
    pub abort_signal: Option<AbortSignal>,
}

/// The arguments of `ffprobe` that print only the duration in seconds.
pub(crate) const DURATION_ARGS: [&str; 6] = ["-v", "error", "-show_entries", "format=duration", "-of", "default=noprint_wrappers=1:nokey=1"];

/// The duration that `ffprobe` printed, if it is one.
pub(crate) fn duration(output: &str) -> Option<f64> {
    Some(parse_float(trim(output))).filter(|seconds| seconds.is_finite() && *seconds > 0.0)
}

/// `None` when the duration cannot be found out. Fails only when aborted.
pub async fn probe_video_duration_seconds(video_path: &str, options: &VideoInputOptions) -> Res<Option<f64>> {
    let signal = options.abort_signal.as_ref();
    let mut args = DURATION_ARGS.to_vec();
    args.push(video_path);
    let program = options.ffprobe_path.as_deref().unwrap_or("ffprobe");
    match exec_text(program, &args, ExecOptions { timeout_ms: Some(VIDEO_PROBE_TIMEOUT_MS), signal, env: None }).await {
        Ok(output) => Ok(duration(&output)),
        Err(error) if signal.is_some_and(AbortSignal::is_aborted) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Short clips become one frame per second, at most ten. Longer clips and
/// those of unknown length are handed over as they are, for the engine to
/// inspect with its own tools.
pub async fn prepare_video_input(video_path: &str, options: &VideoInputOptions) -> Res<PreparedVideoInput> {
    let duration_seconds = probe_video_duration_seconds(video_path, options).await?;
    let direct = PreparedVideoInput { duration_seconds, frame_paths: Vec::new(), mode: VideoInputMode::Direct };
    if duration_seconds.is_none_or(|seconds| seconds > SHORT_VIDEO_AUTO_FRAME_SECONDS) {
        return Ok(direct);
    }
    let frame_dir = format!("{video_path}.frames");
    match extract_frames(video_path, &frame_dir, options).await {
        Ok(frame_paths) if !frame_paths.is_empty() => return Ok(PreparedVideoInput { duration_seconds, frame_paths, mode: VideoInputMode::Frames }),
        Err(error) if options.abort_signal.as_ref().is_some_and(AbortSignal::is_aborted) => return Err(error),
        _ => {}
    }
    let _ = fs::rm_all(&frame_dir).await;
    Ok(direct)
}

async fn extract_frames(video_path: &str, frame_dir: &str, options: &VideoInputOptions) -> Res<Vec<String>> {
    fs::rm_all(frame_dir).await?;
    fs::mkdir_all(frame_dir, None).await?;
    let (frames, pattern) = (SHORT_VIDEO_MAX_FRAMES.to_string(), path::join(&[frame_dir, "frame-%02d.jpg"]));
    let args = ["-hide_banner", "-loglevel", "error", "-i", video_path, "-vf", "fps=1,scale='min(1280,iw)':-2", "-frames:v", &frames, "-q:v", "3", &pattern];
    let program = options.ffmpeg_path.as_deref().unwrap_or("ffmpeg");
    exec_text(program, &args, ExecOptions { timeout_ms: Some(VIDEO_FRAME_TIMEOUT_MS), signal: options.abort_signal.as_ref(), env: None }).await?;
    let mut names: Vec<String> = fs::names(frame_dir).await?.into_iter().filter(|name| re!(r"^frame-\d+\.jpg$", "i").test(name)).collect();
    names.sort();
    Ok(names.iter().take(SHORT_VIDEO_MAX_FRAMES).map(|name| path::join(&[frame_dir, name])).collect())
}

pub fn format_prepared_video_input(file_name: &str, prepared: &PreparedVideoInput) -> String {
    let duration = prepared.duration_seconds.map_or_else(|| "unknown".to_owned(), |seconds| format!("{} seconds", to_fixed(seconds, 1)));
    let detail = match prepared.mode {
        VideoInputMode::Frames => {
            format!("Extracted {} chronological frame(s), approximately one per second. The original video is also attached.", prepared.frame_paths.len())
        }
        VideoInputMode::Direct => format!(
            "The clip was not auto-framed because its duration is unknown or exceeds {SHORT_VIDEO_AUTO_FRAME_SECONDS} seconds. Inspect the attached original video with available tools if needed."
        ),
    };
    format!("[Bridge video prepared]\nFile: {}\nDuration: {duration}\n{detail}\n[End bridge video preparation]", stringify(file_name))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::{Temp, local};
    use tb_js::AbortController;

    fn lab(probe: &str, convert: &str) -> (Temp, VideoInputOptions, String) {
        let temp = Temp::new();
        let options = VideoInputOptions {
            ffprobe_path: Some(temp.script("ffprobe", &format!("printf '%s\\n' \"$@\" > \"$0.log\"\n{probe}"))),
            ffmpeg_path: Some(temp.script("ffmpeg", &format!("printf '%s\\n' \"$@\" > \"$0.log\"\nfor last; do :; done\n{convert}"))),
            abort_signal: None,
        };
        let video = temp.write("clip 1.mp4", "video");
        (temp, options, video)
    }
    const FRAMES: &str = "for n in 1 2 3 4 5 6 7 8 9 10 11 12; do echo f > \"$(printf \"$last\" $n)\"; done; touch \"$(dirname \"$last\")/notes.txt\"";

    #[test]
    fn short_clips_become_at_most_ten_frames() {
        local(async {
            let (temp, options, video) = lab("echo 10", FRAMES);
            temp.write("clip 1.mp4.frames/frame-99.jpg", "left over");
            let prepared = prepare_video_input(&video, &options).await.unwrap();
            assert_eq!((prepared.mode, prepared.duration_seconds), (VideoInputMode::Frames, Some(10.0)));
            assert_eq!(prepared.frame_paths, (1..=10).map(|n| format!("{video}.frames/frame-{n:02}.jpg")).collect::<Vec<_>>());
            let args = std::fs::read_to_string(temp.path("ffmpeg.log")).unwrap();
            let expected = format!(
                "-hide_banner\n-loglevel\nerror\n-i\n{video}\n-vf\nfps=1,scale='min(1280,iw)':-2\n-frames:v\n10\n-q:v\n3\n{video}.frames/frame-%02d.jpg\n"
            );
            assert_eq!(args, expected);
            let args = std::fs::read_to_string(temp.path("ffprobe.log")).unwrap();
            assert_eq!(args, format!("-v\nerror\n-show_entries\nformat=duration\n-of\ndefault=noprint_wrappers=1:nokey=1\n{video}\n"));
        });
    }

    #[test]
    fn everything_else_is_handed_over_as_it_is() {
        local(async {
            for (probe, convert, seconds) in [
                ("echo 10.01", FRAMES, Some(10.01)),
                ("echo N/A", FRAMES, None),
                ("echo 0", FRAMES, None),
                ("exit 1", FRAMES, None),
                ("echo 4", "exit 1", Some(4.0)),
                ("echo 4", ":", Some(4.0)),
            ] {
                let (temp, options, video) = lab(probe, convert);
                let expected = PreparedVideoInput { duration_seconds: seconds, frame_paths: Vec::new(), mode: VideoInputMode::Direct };
                assert_eq!(prepare_video_input(&video, &options).await.unwrap(), expected, "{probe}; {convert}");
                assert!(!std::path::Path::new(&temp.path("clip 1.mp4.frames")).exists());
            }
            let nowhere = VideoInputOptions { ffprobe_path: Some("/missing/ffprobe".into()), ..VideoInputOptions::default() };
            assert_eq!(prepare_video_input("/missing.mp4", &nowhere).await.unwrap().duration_seconds, None);
        });
    }

    #[test]
    fn a_stopped_turn_stops_the_program() {
        local(async {
            for (probe, convert) in [("exec sleep 20", ":"), ("echo 4", "exec sleep 20")] {
                let (_temp, mut options, video) = lab(probe, convert);
                let controller = AbortController::new();
                options.abort_signal = Some(controller.signal());
                let started = std::time::Instant::now();
                tb_js::spawn(async move {
                    tb_js::time::sleep(600).await;
                    controller.abort();
                });
                let error = prepare_video_input(&video, &options).await.unwrap_err();
                assert!(error.cause().unwrap().is("AbortError"), "{}", error.message());
                assert!(started.elapsed().as_secs() < 10);
            }
        });
    }
}
