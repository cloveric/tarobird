//! Compares the settings, delivery and image helpers with results recorded from
//! the TypeScript by `bot-worker/vectors/media-config.ts`.
use std::fmt::Debug;

use tb_engine_kit::env::Env;
use tb_js::json::{Map, Value, ValueExt, parse, stringify};
use tb_js::{json, obj, time};
use tb_media::asr_cloud::{CloudAsrOverride, build_cloud_asr_child_env, detect_cloud_asr_override, read_cloud_asr_config};
use tb_media::command_detection::is_reset_command;
use tb_media::cron_snapshot::CronSnapshotter;
use tb_media::delivery_preflight::*;
use tb_media::image_media::{SupportedImageMediaType, detect_image_media_type, normalize_image_file_name};
use tb_media::integration_environment::parse_integration_environment;
use tb_media::turn_lock::{bridge_conversation_lock_id, resolve_bridge_turn_lock_path};
use tb_media::video_input::{PreparedVideoInput, VideoInputMode, format_prepared_video_input};
use tb_media::voice_policy::{VoiceMode, legacy_voice_mode};
use tb_state::cron_store_schema::{CronChannel, CronJobRecord};

fn vectors() -> Value {
    parse(include_str!("../../../vectors/media-config.json")).expect("vectors")
}
fn cases(name: &str) -> Vec<Value> {
    vectors().arr_prop(name).unwrap_or_else(|| panic!("{name}")).clone()
}
fn text<'a>(case: &'a Value, name: &str) -> &'a str {
    case.str_prop(name).unwrap_or_else(|| panic!("{name} in {case}"))
}
fn owned(case: &Value, name: &str) -> Option<String> {
    case.str_prop(name).map(str::to_owned)
}
#[track_caller]
fn same<T: PartialEq + Debug>(actual: T, expected: T, case: &Value) {
    assert_eq!(actual, expected, "for {}", stringify(case));
}
fn object(env: &Env) -> Value {
    Value::Object(env.iter().map(|(name, value)| (name.to_owned(), Value::from(value))).collect::<Map<_, _>>())
}
fn environment(value: &Value) -> Env {
    value.as_object().unwrap().iter().map(|(name, value)| (name.as_str(), value.as_str().unwrap())).collect()
}

#[test]
fn settings_match() {
    for case in cases("environments") {
        // Compared as text, so the order counts too.
        same(stringify(&object(&parse_integration_environment(text(&case, "text")))), stringify(&case["out"]), &case);
    }
    for case in cases("clouds") {
        let actual = read_cloud_asr_config(&environment(&case["env"])).map(|config| {
            obj! {
                "dir": config.dir,
                "mode" ?: (config.mode == VoiceMode::Cloud).then_some("cloud"),
                "pythonPath": config.python_path,
                "scriptPath": config.script_path,
                "thresholdSeconds": config.threshold_seconds,
                "taskTimeoutSeconds": config.task_timeout_seconds,
                "processWallClockSeconds": config.process_wall_clock_seconds,
                "jobRetentionDays": config.job_retention_days,
            }
        });
        same(stringify(&actual.unwrap_or(Value::Null)), stringify(&case["out"]), &case);
    }
    for case in cases("modes") {
        same(legacy_voice_mode(case.str_prop("mode"), case.str_prop("directory")).as_str(), text(&case, "out"), &case);
    }
    let child = vectors()["childEnv"].clone();
    same(object(&build_cloud_asr_child_env(&environment(&child["source"]))), child["out"].clone(), &child);
    for case in cases("speech") {
        let name = detect_cloud_asr_override(case.str_prop("text")).map(|route| if route == CloudAsrOverride::Cloud { "cloud" } else { "local" });
        same(name, case.str_prop("out"), &case);
    }
    for case in cases("resets") {
        same(Some(is_reset_command(text(&case, "text"))), case.bool_prop("out"), &case);
    }
}

fn sent(result: Result<CoreSendRequest, InvalidSendTool>) -> Value {
    match result {
        Ok(request) => {
            let artifacts = request.artifacts.into_iter().map(|item| obj! { "path": item.path, "kind": item.kind.as_str(), "caption" ?: item.caption });
            json!({ "ok": true, "artifacts": artifacts.collect::<Vec<_>>(), "message": request.message })
        }
        Err(problem) => {
            let (reason, field) = match problem {
                InvalidSendTool::RequiresPath => ("requires_path", None),
                InvalidSendTool::StringArray(field) => ("string_array", Some(field)),
                InvalidSendTool::FileEntries => ("file_entries", Some("files")),
                InvalidSendTool::ImageEntries => ("image_entries", Some("images")),
            };
            obj! { "ok": false, "reason": reason, "field" ?: field }
        }
    }
}

#[test]
fn send_requests_match() {
    for case in cases("sendNames") {
        same(Some(is_core_send_tool_name(text(&case, "name"))), case.bool_prop("out"), &case);
    }
    for case in cases("sends") {
        let name = CoreSendToolName::from_name(text(&case, "name")).unwrap();
        same(sent(normalize_core_send_tool(name, &case["payload"])), case["out"].clone(), &case);
    }
    for case in cases("blocks") {
        let actual = extract_whole_response_file_block(text(&case, "text"));
        let check = actual.as_ref().map(|file| match preflight_core_inline_file(file) {
            Ok(bytes) => json!({ "ok": true, "fileBytes": bytes }),
            Err((reason, bytes)) => json!({ "ok": false, "reason": reason.as_str(), "fileBytes": bytes }),
        });
        same(actual.map_or(Value::Null, |file| json!({ "fileName": file.file_name, "body": file.body })), case["out"].clone(), &case);
        same(check.unwrap_or(Value::Null), case["check"].clone(), &case);
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    for case in cases("replyPaths") {
        same(runtime.block_on(resolve_reply_artifact_path(text(&case, "text"))).as_str(), text(&case, "out"), &case);
    }
}

#[test]
fn images_and_videos_match() {
    use SupportedImageMediaType as Media;
    for case in cases("images") {
        let bytes: Vec<u8> = case.arr_prop("bytes").unwrap().iter().map(|byte| byte.as_u64().unwrap() as u8).collect();
        same(detect_image_media_type(&bytes).map(Media::as_str), case.str_prop("out"), &case);
    }
    for case in cases("imageNames") {
        let kind = [Media::Png, Media::Jpeg, Media::Webp, Media::Gif].into_iter().find(|kind| kind.as_str() == text(&case, "type")).unwrap();
        same(normalize_image_file_name(text(&case, "name"), kind).as_str(), text(&case, "out"), &case);
    }
    for case in cases("videos") {
        let prepared = &case["prepared"];
        let input = PreparedVideoInput {
            duration_seconds: prepared.f64_prop("durationSeconds"),
            frame_paths: prepared.arr_prop("framePaths").unwrap().iter().map(|path| path.as_str().unwrap().to_owned()).collect(),
            mode: if prepared.str_prop("mode") == Some("frames") { VideoInputMode::Frames } else { VideoInputMode::Direct },
        };
        same(format_prepared_video_input(text(&case, "name"), &input).as_str(), text(&case, "out"), &case);
    }
}

#[test]
fn locks_and_scheduled_jobs_match() {
    for case in cases("locks") {
        let scope = &case["scope"];
        let (chat, thread) = (scope.i64_prop("chatId").unwrap(), scope.i64_prop("messageThreadId"));
        let id = bridge_conversation_lock_id(chat, thread, scope.str_prop("conversationKey"), case.str_prop("namespace"));
        same(id.as_str(), text(&case, "out"), &case);
        same(resolve_bridge_turn_lock_path(&id).replace('\\', "/").ends_with(text(&case, "file")), true, &case);
    }
    let snapshots = vectors()["snapshots"].clone();
    let snapshotter = CronSnapshotter::new(time::parse(text(&snapshots, "reference")).unwrap());
    for case in snapshots.arr_prop("jobs").unwrap() {
        let job = &case["job"];
        let record = CronJobRecord {
            id: text(job, "id").to_owned(),
            channel: if text(job, "channel") == "lark" { CronChannel::Lark } else { CronChannel::Telegram },
            chat_id: job.i64_prop("chatId").unwrap(),
            user_id: job.i64_prop("userId").unwrap(),
            lark_chat_id: owned(job, "larkChatId"),
            lark_thread_id: owned(job, "larkThreadId"),
            lark_message_id: owned(job, "larkMessageId"),
            cron_expr: text(job, "cronExpr").to_owned(),
            timezone: owned(job, "timezone"),
            prompt: text(job, "prompt").to_owned(),
            enabled: job.bool_prop("enabled").unwrap(),
            run_once: job.bool_prop("runOnce").unwrap(),
            target_at: owned(job, "targetAt"),
            max_failures: job.i64_prop("maxFailures").unwrap(),
            last_run_at: owned(job, "lastRunAt"),
            last_success_at: owned(job, "lastSuccessAt"),
            last_error: owned(job, "lastError"),
            failure_count: job.i64_prop("failureCount").unwrap(),
            message_thread_id: None,
            chat_type: String::new(),
            conversation_key: None,
            locale: None,
            description: None,
            session_mode: Default::default(),
            delivery_mode: Default::default(),
            mute: false,
            silent: false,
            timeout_mins: 0,
            created_at: String::new(),
            updated_at: String::new(),
            run_history: Vec::new(),
            run_once_execution: None,
        };
        same(stringify(&snapshotter.snapshot(&record)), stringify(&case["out"]), case);
    }
}
