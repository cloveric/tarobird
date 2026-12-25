//! Compares texts and classifications with results recorded from the
//! TypeScript by `bot-worker/vectors/delivery-text.ts`.
mod support;

use std::fmt::Debug;

use support::{TestChannel, local, temp};
use tb_cards::async_user_input::normalize_async_user_input;
use tb_cards::background_task_notice::{background_task_body, background_task_context, background_task_reply_to};
use tb_cards::card_renderer::{BackgroundNotice, clean_card_text, normalize_core_markdown, render_core_notification_card};
use tb_cards::question_feedback::{AsyncAnswerPhase, async_answer_feedback, question_feedback};
use tb_cards::tools::cron_add_tool::render_cron_add_invalid_payload_message;
use tb_cards::turn_termination::{CoreTurnTermination, classify_core_turn_termination};
use tb_core_api::Channel;
use tb_delivery::delivery::{build_core_recovery_response, caption_for_core_image, has_core_post_turn_delivery};
use tb_delivery::delivery_followup::*;
use tb_delivery::delivery_recovery::recovered_reply_marker;
use tb_delivery::errors::{ErrorPhase, render_core_user_facing_error};
use tb_delivery::files::{
    AttachmentTooLarge, DownloadAttachments, attachment_too_large_error, core_inbound_retention_days, download_core_attachments, format_core_file_size,
    safe_segment,
};
use tb_delivery::teamwork_background_answer::teamwork_background_answer_error;
use tb_engine_api::errors::{self, Incomplete, IncompleteReason};
use tb_engine_api::{AnswerPhase, AnswerProgress, Locale, Origin, TaskNotification};
use tb_engine_kit::env::Env;
use tb_engine_kit::turn_retry::{EngineRetryReason, EngineRetryReceipt, RetryMode, engine_retryable_error};
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::path::basename;
use tb_js::{AbortController, JsError, Value, json};

const ARCHIVED: &str = "0199a1b2-0000-7000-8000-00000000beef";
use tb_media::delivery_preflight::{CoreDeliveryPreflightInput, CoreFileRejectReason, CoreSendPathKind};
use tb_media::message_normalizer::{AttachmentKind, NormalizedAttachment};
use tb_runtime::engine_recovery::*;
use tb_state::pinned_folder::{PinnedFolderProblem, group_workspace_unavailable_error};
use tb_state::session_history_error::session_history_pending_error;
use tb_state::zip_archive::ArchiveErrorCode;

const LOCALES: [Locale; 3] = [Locale::Zh, Locale::En, Locale::Ja];
const KINDS: [AttachmentKind; 4] = [AttachmentKind::Image, AttachmentKind::Audio, AttachmentKind::Video, AttachmentKind::File];

fn vectors(name: &str) -> Value {
    thread_local!(static ALL: Value = parse(include_str!("../../../vectors/delivery-text.json")).expect("vectors"));
    ALL.with(|all| all[name].clone())
}
fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}
fn text<'a>(case: &'a Value, name: &str) -> &'a str {
    case.str_prop(name).unwrap_or_else(|| panic!("{name} in {case}"))
}
fn own(case: &Value, name: &str) -> Option<String> {
    case.str_prop(name).map(str::to_owned)
}
#[track_caller]
fn same<T: PartialEq + Debug>(actual: T, expected: T, case: &Value) {
    assert_eq!(actual, expected, "for {}", stringify(case));
}
fn in_all_locales(render: impl Fn(Locale) -> String) -> Value {
    json!(LOCALES.map(render))
}

fn leak(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

/// The same error as `build` in the recorder.
fn error_of(spec: &Value) -> JsError {
    let message = spec.str_prop("message").unwrap_or_default();
    let cause = || error_of(&spec["cause"]);
    let reason = || spec.str_prop("reason").map(leak);
    let with = |error: JsError, keys: &[&str]| {
        for key in keys {
            if let Some(value) = spec.prop(key) {
                error.set(key, value.clone());
            }
        }
        error
    };
    let class = |name: &'static str| JsError::class(Box::leak(Box::new([name])), message);
    let coded = |error: JsError| match spec.str_prop("code") {
        Some(code) => error.with_code(code),
        None => error,
    };
    match text(spec, "kind") {
        "Error" => {
            let error = coded(spec.str_prop("name").map_or_else(|| JsError::new(message), |name| class(leak(name))));
            if spec.prop("cause").is_some() { error.with_cause(cause()) } else { error }
        }
        "retryable" => {
            let reason = match text(spec, "reason") {
                "capacity" => EngineRetryReason::Capacity,
                "connection" => EngineRetryReason::Connection,
                _ => EngineRetryReason::RateLimit,
            };
            let receipt = EngineRetryReceipt {
                session_id: "s".into(),
                mode: RetryMode::Continue,
                reason,
                unfinished_work: false,
                reconcile_tools: None,
                release_tools: None,
                retry_after_ms: None,
                usage: None,
            };
            engine_retryable_error(message, receipt, Some(cause()))
        }
        "historyPending" => session_history_pending_error(),
        "historyBusy" => errors::history_busy(),
        "extraWorkspaces" => errors::extra_workspaces_unsupported(reason().unwrap()),
        "claudeWorkspace" => JsError::class(
            &["ClaudeTurnWorkspaceUnavailableError"],
            "The selected Claude workspace is unavailable. Restore access or choose a valid workspace folder.",
        ),
        "codexThreadArchived" => {
            JsError::class(&["CodexThreadArchivedError"], format!("Codex thread {ARCHIVED} is archived: {message}")).with("threadId", ARCHIVED)
        }
        "codexThreadMissing" => JsError::class(&["CodexThreadMissingError"], format!("Codex thread thread-1 no longer exists: {message}")),
        "groupWorkspace" => {
            let problems = [PinnedFolderProblem::Moved, PinnedFolderProblem::NotFound, PinnedFolderProblem::NotDirectory, PinnedFolderProblem::NoAccess];
            group_workspace_unavailable_error(problems.into_iter().find(|problem| Some(problem.as_str()) == reason()), spec.str_prop("folder"))
        }
        "archive" => {
            use ArchiveErrorCode::*;
            let code = [Invalid, Encrypted, Name, Path, Duplicate, Limit].into_iter().find(|code| code.as_str() == text(spec, "code")).unwrap();
            JsError::class(&["ArchiveReadError"], format!("Archive extraction failed: {}", code.as_str())).with_code(code.as_str()).with_data(code)
        }
        "recoveryBudget" => recovery_budget(message),
        "recoveryTimeout" => recovery_timeout(spec.i64_prop("limitMs").unwrap()),
        "recoveryExhausted" => recovery_exhausted(3, cause()),
        "recoveryUnconfirmed" => {
            recovery_unconfirmed(cause(), if reason() == Some("receipt") { UnconfirmedReason::Receipt } else { UnconfirmedReason::UnfinishedWork })
        }
        "antigravityInterrupted" => errors::antigravity_command_interrupted(message),
        "kimiPrompt" => errors::kimi_prompt_failure(text(spec, "nativeCode"), cause()),
        "kimiTurn" => errors::kimi_turn_failed(cause(), spec.str_prop("nativeCode")),
        "incomplete" => {
            let reason = if reason() == Some("placeholder") { IncompleteReason::Placeholder } else { IncompleteReason::Interrupted };
            errors::incomplete(message, Incomplete { reason, invalid_argument: spec.prop("rejection").is_some(), native_rewind: spec["rewind"] == true })
        }
        "start" => {
            let reason = ["missing", "failed", "silent"].into_iter().find(|name| Some(*name) == reason()).unwrap();
            let detail = spec.str_prop("stderr").map_or_else(|| text(spec, "detail").to_owned(), errors::last_error_line);
            errors::start_failed(message, "Some `Agent`", reason, detail)
        }
        "stopTooLate" => errors::stop_too_late(),
        "turnCancelled" => errors::turn_cancelled(message),
        "cancellation" => errors::cancellation_unconfirmed(None, reason()),
        "teamwork" => teamwork_background_answer_error(),
        "tooLarge" => attachment_too_large_error(AttachmentTooLarge {
            attachment_kind: KINDS.into_iter().find(|kind| kind.as_str() == text(spec, "attachment")).unwrap(),
            attachment_bytes: spec.f64_prop("bytes").unwrap(),
            limit_bytes: spec.f64_prop("limit").unwrap(),
            attachment_name: own(spec, "file"),
        }),
        "piCommand" => class("PiRpcCommandError").with("kind", text(spec, "piKind")),
        "piStartup" => with(class("PiStartupError"), &["reason"]),
        "ompCommand" => with(coded(class("OmpRpcCommandError")), &["httpStatus"]),
        "ompStartup" => with(class("OmpStartupError"), &["reason"]),
        "ompFrame" => class("OmpFrameError"),
        "ompVersion" => class("OmpProtocolVersionError"),
        "dshRpc" => with(coded(class("DeepSeekHarnessRpcError")), &["method"]),
        "dshRun" => with(coded(class("DeepSeekHarnessRunFailure")), &["origin", "status", "httpStatus"]),
        "dshStartup" => {
            let timeout = spec.f64_prop("timeoutMs").unwrap();
            with(JsError::class(&["DeepSeekHarnessStartupTimeoutError"], format!("DeepSeek Harness startup timed out after {timeout}ms")), &["timeoutMs"])
        }
        "dshDesktop" => class("DeepSeekDesktopSourceError"),
        other => panic!("{other}"),
    }
}

fn termination(error: &JsError, aborted: bool) -> Value {
    let controller = AbortController::default();
    if aborted {
        controller.abort();
    }
    match classify_core_turn_termination(error, aborted.then(|| controller.signal()).as_ref()) {
        CoreTurnTermination::Interrupted => json!({ "kind": "interrupted" }),
        CoreTurnTermination::Error => json!({ "kind": "error" }),
        CoreTurnTermination::IdleTimeout { minutes } => json!({ "kind": "idle_timeout", "minutes": minutes as u64 }),
        CoreTurnTermination::RuntimeLimit { minutes } => json!({ "kind": "runtime_limit", "minutes": minutes as u64 }),
    }
}

#[test]
fn errors_read_the_same() {
    for case in list(&vectors("errors")) {
        let error = error_of(&case["spec"]);
        same(error.message(), text(case, "message"), case);
        for (phase, name) in [(ErrorPhase::Prepare, "prepare"), (ErrorPhase::Engine, "engine"), (ErrorPhase::Tool, "tool")] {
            same(in_all_locales(|locale| render_core_user_facing_error(&error, phase, locale)), case["text"][name].clone(), case);
        }
        same(termination(&error, false), case["termination"].clone(), case);
        same(termination(&error, true), case["aborted"].clone(), case);
    }
    for case in list(&vectors("terminations")) {
        let error = JsError::new(text(case, "message"));
        same(termination(&error, false), case["termination"].clone(), case);
        same(termination(&error, true), case["aborted"].clone(), case);
    }
}

#[test]
fn delivery_follow_ups_match() {
    for case in list(&vectors("followups")) {
        same(is_core_delivery_followup_request(text(case, "text")), case["is"] == true, case);
    }
    let constants = vectors("constants");
    assert_eq!(core_delivery_followup_instruction("好了吗"), constants.str_prop("instruction"));
    assert_eq!(core_delivery_followup_instruction("你好"), None);
    assert_eq!(core_delivery_followup_repair_prompt(), text(&constants, "prompt"));
    assert_eq!(in_all_locales(render_unverified_core_delivery_claim), constants["claim"]);
    assert_eq!(in_all_locales(recovered_reply_marker), constants["marker"]);
}

#[test]
fn delivery_claims_match() {
    local(async {
        let issue = DeliveryDirectiveIssue {
            path: "x".into(),
            kind: None,
            caption: None,
            reason: DirectiveIssueReason::Rejected(CoreFileRejectReason::NotFound),
            real_path: None,
            file_bytes: None,
            workspace_root: None,
        };
        let sent = DeliveryDirectivePreflight { saw_directive: true, artifact_count: 1, ..Default::default() };
        let failed = DeliveryDirectivePreflight { issues: vec![issue], ..sent.clone() };
        for case in list(&vectors("claims")) {
            let claim = text(case, "text");
            same(should_repair_core_delivery_followup("好了吗", claim, &CoreDeliveryPreflightInput::default()).await, case["repair"] == true, case);
            same(json!([&sent, &failed].map(|preflight| build_core_delivery_repair_base(claim, preflight))), case["base"].clone(), case);
        }
    });
}

#[test]
fn recovery_responses_match() {
    for case in list(&vectors("responses")) {
        let answer = text(case, "text");
        same(build_core_recovery_response(answer).as_str(), text(case, "recovery"), case);
        same(has_core_post_turn_delivery(answer), case["postTurn"] == true, case);
        if let Some(caption) = case.prop("caption") {
            same(caption_for_core_image(answer, caption["index"].as_u64().unwrap() as usize), own(caption, "text"), case);
        }
    }
}

fn preflight_of(value: &Value) -> DeliveryDirectivePreflight {
    let kind = |value: &Value| value.str_prop("kind").and_then(CoreSendPathKind::from_name);
    let issue = |value: &Value| DeliveryDirectiveIssue {
        path: text(value, "path").into(),
        kind: kind(value),
        caption: own(value, "caption"),
        reason: match text(value, "reason") {
            "invalid-directive" => DirectiveIssueReason::InvalidDirective,
            reason => DirectiveIssueReason::Rejected(CoreFileRejectReason::from_name(reason).unwrap()),
        },
        real_path: None,
        file_bytes: value.prop("fileBytes").and_then(Value::as_u64),
        workspace_root: own(value, "workspaceRoot"),
    };
    let artifact = |value: &Value| AcceptedArtifact {
        path: text(value, "path").into(),
        kind: kind(value).unwrap(),
        caption: own(value, "caption"),
        file_identity: own(value, "fileIdentity"),
    };
    DeliveryDirectivePreflight {
        saw_directive: true,
        artifact_count: value["artifactCount"].as_u64().unwrap() as usize,
        issues: list(&value["issues"]).iter().map(issue).collect(),
        accepted_artifacts: list(&value["acceptedArtifacts"]).iter().map(artifact).collect(),
        delivery_messages: list(&value["deliveryMessages"]).iter().map(|message| message.as_str().unwrap().to_owned()).collect(),
    }
}

#[test]
fn delivery_repairs_match() {
    use DeliveryRepairFailure::*;
    for case in list(&vectors("repairs")) {
        let (initial, repaired) = (preflight_of(&case["initial"]), preflight_of(&case["repaired"]));
        let left: Vec<AcceptedArtifact> =
            list(&case["left"]).iter().map(|index| repaired.accepted_artifacts[index.as_u64().unwrap() as usize].clone()).collect();
        same(exclude_already_accepted_core_delivery_repairs(&initial, repaired.clone()).accepted_artifacts, left, case);
        same(render_core_merged_delivery_repair_directives(&initial, &repaired).as_str(), text(case, "merged"), case);
        same(json!([true, false].map(|messages| render_core_accepted_delivery_directives(&initial, messages))), case["accepted"].clone(), case);
        same(core_delivery_preflight_repair_prompt(&initial).as_str(), text(case, "prompt"), case);
        same(json!([0, 1].map(|count| core_delivery_repair_failure(&repaired, count).as_str())), case["kinds"].clone(), case);
        let failures = [InvalidDirective, MissingReplacement, IncompleteReplacement, RejectedReplacement, Interrupted];
        let failure = failures.into_iter().find(|failure| failure.as_str() == text(case, "failure")).unwrap();
        let confirmed = case["confirmed"].as_u64().unwrap() as usize;
        same(in_all_locales(|locale| render_core_delivery_preflight_failure(locale, &repaired, &initial, failure, confirmed)), case["notice"].clone(), case);
    }
}

#[test]
fn card_texts_match() {
    for case in list(&vectors("markdown")) {
        same(normalize_core_markdown(text(case, "text")).as_str(), text(case, "plain"), case);
    }
    for case in list(&vectors("cards")) {
        let locale = Locale::from_name(text(case, "locale")).unwrap();
        same(clean_card_text(text(case, "text"), locale).as_str(), text(case, "clean"), case);
        let background = case.prop("background").map(|background| BackgroundNotice {
            origin: if text(background, "origin") == "bound" { Origin::Bound } else { Origin::Unattributed },
            context: text(background, "context").into(),
            status: own(background, "status"),
            command_output: background.prop("contentKind").is_some(),
            conversation_work: background["conversationWork"] == true,
        });
        same(
            render_core_notification_card("**H**", text(case, "text"), locale, background.as_ref()),
            case.prop("card").filter(|card| !card.is_null()).cloned(),
            case,
        );
    }
}

#[test]
fn names_and_sizes_match() {
    for case in list(&vectors("segments")) {
        same(safe_segment(text(case, "text")).as_str(), text(case, "out"), case);
    }
    for case in list(&vectors("sizes")) {
        same(format_core_file_size(case.f64_prop("size").unwrap()).as_str(), text(case, "out"), case);
    }
    for case in list(&vectors("constants")["retention"]) {
        let env: Env = case.str_prop("value").map(|value| ("TAROBOT_INBOUND_FILE_RETENTION_DAYS", value)).into_iter().collect();
        same(core_inbound_retention_days(&env), case.f64_prop("days").unwrap(), case);
    }
    local(async {
        let (root, state) = temp();
        let fake = TestChannel::new();
        let channel: Channel = fake.clone();
        for (index, case) in list(&vectors("files")).iter().enumerate() {
            let kind = KINDS.into_iter().find(|kind| kind.as_str() == text(case, "kind")).unwrap();
            fake.files.borrow_mut().insert("key_1".into(), Ok("x".into()));
            let attachment = NormalizedAttachment {
                kind,
                file_key: "key_1".into(),
                file_name: own(case, "fileName"),
                file_size: None,
                mime: None,
                recording: None,
                source_message_id: None,
            };
            let input = DownloadAttachments { channel: &channel, state_dir: &state, message_id: &format!("m{index}"), attachments: &[attachment] };
            let done = download_core_attachments(input).await;
            let done = done.map(|files| basename(&files[0].local_path).to_owned()).map_err(|error| error.code().unwrap_or(error.message()).to_owned());
            same(done, own(case, "name").ok_or_else(|| text(case, "error").to_owned()), case);
        }
        drop(root);
    });
}

#[test]
fn notices_match() {
    let feedback = vectors("feedback");
    for (phase, case) in AsyncAnswerPhase::ALL.into_iter().zip(list(&feedback["answers"])) {
        same(phase.as_str(), text(case, "phase"), case);
        same(in_all_locales(|locale| async_answer_feedback(phase, locale)), case["text"].clone(), case);
    }
    for case in list(&feedback["progress"]) {
        let progress = case
            .prop("progress")
            .map(|progress| AnswerProgress { phase: AnswerPhase::from_name(text(progress, "phase")).unwrap(), tool_name: own(progress, "toolName") });
        same(in_all_locales(|locale| question_feedback(progress.as_ref(), locale)), case["text"].clone(), case);
    }
    for case in list(&vectors("notices")) {
        let event: TaskNotification = serde_json::from_value(case["event"].clone()).unwrap();
        same(in_all_locales(|locale| background_task_body(&event, locale)), case["body"].clone(), case);
        same(json!(LOCALES.map(|locale| background_task_context(event.origin, locale))), case["context"].clone(), case);
        same(json!(background_task_reply_to(&event, Some("om_1"))), case["replyTo"].clone(), case);
    }
    for case in list(&vectors("questions")) {
        let outcome = |locale| match normalize_async_user_input(&case["raw"], locale) {
            Ok(input) => json!({ "ok": input }),
            Err(error) => json!({ "error": error.name() }),
        };
        same(json!(LOCALES.map(outcome)), case["out"].clone(), case);
    }
    for case in list(&vectors("constants")["cron"]) {
        same(json!(LOCALES.map(|locale| render_cron_add_invalid_payload_message(text(case, "detail"), locale))), case["text"].clone(), case);
    }
}
