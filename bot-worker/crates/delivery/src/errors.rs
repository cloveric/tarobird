//! `src/core/errors.ts`: what the user reads when something failed.
//!
//! `renderedEngineFailure` and `renderedEngineResetHint` read these texts back
//! in the Hub process and are not part of this program.
use tb_engine_api::Locale;
use tb_engine_api::errors::{
    ANTIGRAVITY_COMMAND_INTERRUPTED, CANCELLATION_UNCONFIRMED, CODEX_THREAD_ARCHIVED, CODEX_THREAD_MISSING, EXTRA_WORKSPACES_UNSUPPORTED, HISTORY_BUSY,
    IncompleteReason, KIMI_PROMPT_FAILURE, KIMI_TURN_FAILED, START_FAILED, STOP_TOO_LATE, incomplete_details,
};
use tb_engine_kit::error_classification::{
    FailureCategory, classify_failure, code_span, extract_quota_reset_hint, render_deepseek_office_timeout, render_engine_busy_error,
    render_engine_settings_error, render_generation_failure, render_malformed_tool_input_error, render_pi_provider_failure,
};
use tb_engine_kit::turn_retry::ENGINE_RETRYABLE;
use tb_js::json::number_text;
use tb_js::path::basename;
use tb_js::string::{head16, len16, trim};
use tb_js::{JsError, number, re};
use tb_locale::{host_t, is_chinese_locale};
use tb_media::message_normalizer::AttachmentKind;
use tb_runtime::engine_recovery::{ENGINE_RECOVERY_BUDGET, ENGINE_RECOVERY_EXHAUSTED, ENGINE_RECOVERY_UNCONFIRMED};
use tb_state::zip_archive::archive_read_error_message;

use crate::files::{attachment_too_large, format_core_file_size};
use crate::redaction::redact_core_error_detail;
use crate::teamwork_background_answer::TEAMWORK_BACKGROUND_ANSWER_ERROR;

/// Where the work was when it failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorPhase {
    Prepare,
    Engine,
    Tool,
}

/// An oversize inbound attachment gets its own message: the generic
/// file-workflow text ("换一个文件") does not tell the user what actually
/// happened, and the generic prepare text ("准备这条消息时失败") is actively
/// misleading.
fn render_core_attachment_too_large(error: &JsError, locale: Locale) -> Option<String> {
    let refused = attachment_too_large(error)?;
    let size = format_core_file_size(refused.attachment_bytes);
    let limit = format_core_file_size(refused.limit_bytes);
    let kind = match refused.attachment_kind {
        AttachmentKind::Image => "图片",
        AttachmentKind::Audio => "音频",
        AttachmentKind::Video => "视频",
        AttachmentKind::File => "文件",
    };
    let kind = host_t!(locale, kind);
    Some(host_t!(locale, "这个{0} {1}，超过可接收的附件上限（{2}），请压缩或切分后再发。", kind, size, limit))
}

/// `DeepSeekHarnessRunFailure`: the end of a run as the harness reported it.
struct HarnessFailure {
    origin: String,
    status: String,
    code: Option<String>,
    http_status: Option<f64>,
}

const HARNESS_RPC_CODES: [&str; 7] =
    ["internal", "not_found", "bad_request", "gateway/internal", "session/agent-busy", "session/writer-held", "transport/timeout"];

fn harness_failure(error: &JsError) -> Option<HarnessFailure> {
    if error.is("DeepSeekHarnessRunFailure") {
        return Some(HarnessFailure {
            origin: error.get_str("origin").unwrap_or_default(),
            status: error.get_str("status").unwrap_or_default(),
            code: error.code().map(str::to_owned),
            http_status: error.get("httpStatus").and_then(|status| status.as_f64()),
        });
    }
    // A refused prompt counts as a failed run; only known codes are shown.
    let prompt = error.is("DeepSeekHarnessRpcError") && matches!(error.get_str("method").as_deref(), Some("session/prompt" | "session.prompt"));
    prompt.then(|| HarnessFailure {
        origin: "prompt-rpc".to_owned(),
        status: "rejected".to_owned(),
        code: error.code().filter(|code| HARNESS_RPC_CODES.contains(code)).map(str::to_owned),
        http_status: None,
    })
}

/// The text for a failed message, turn or tool.
pub fn render_core_user_facing_error(error: &JsError, phase: ErrorPhase, locale: Locale) -> String {
    use FailureCategory::*;
    let original = if error.is(ENGINE_RETRYABLE) { error.cause() } else { Some(error) };
    let Some(cause) = original.filter(|_| phase == ErrorPhase::Engine).and_then(harness_failure) else {
        return render_core_error_text(error, phase, locale);
    };
    let http_status = cause.http_status.map(|status| format!("HTTP {}", number_text(status)));
    let status: Vec<String> = [Some(cause.status), cause.code, http_status].into_iter().flatten().filter(|part| !part.is_empty()).collect();
    let status = status.join(" · ");
    if cause.origin == "result-delivery" {
        return host_t!(locale, "DeepSeek Harness 已完成本轮，但结果未能交付。请先查看运行过程。");
    }
    let category = classify_failure(error);
    // Preserve the existing dispatch label when it was already classified as a
    // runtime failure. A new diagnostic alone must not mark an engine unhealthy.
    let lead = if category == EngineCli { format!("{} ", host_t!(locale, "错误：引擎运行失败。")) } else { String::new() };
    if cause.origin == "reply-stream" {
        return lead + &host_t!(locale, "错误：DeepSeek Harness 的回复流已中断（{0}）。本轮原生结束状态尚未确认，请先查看运行过程。", status);
    }
    if cause.origin == "prompt-rpc" {
        return lead + &host_t!(locale, "错误：DeepSeek Harness 拒绝了本轮提交请求（{0}）。请先查看运行过程。", status);
    }
    let native = if cause.origin == "turn-end" {
        host_t!(locale, "错误：DeepSeek Harness 已报告本轮原生终态（{0}）。", status)
    } else {
        host_t!(locale, "错误：DeepSeek Harness 报告了原生代理错误，本轮结束状态尚未确认。请先查看运行过程。")
    };
    if matches!(category, Auth | EngineQuota | EngineRateLimit | EngineBackend | EngineContentPolicy | EngineToolInput) {
        return format!("{native}\n\n{}", render_core_error_text(error, phase, locale));
    }
    lead + &native
}

fn find_error_in_chain<'a>(error: &'a JsError, class: &str) -> Option<&'a JsError> {
    std::iter::successors(Some(error), |error| error.cause()).take(8).find(|error| error.is(class))
}

/// The chat stays bound to its old thread. Only the user can give up that
/// context, so name both ways on.
fn render_codex_thread_unavailable(error: &JsError, locale: Locale) -> String {
    let (lead, keep) = if error.is(CODEX_THREAD_ARCHIVED) {
        let thread_id = error.get_str("threadId").unwrap_or_default();
        (
            host_t!(locale, "这段对话的 Codex 原生会话已在主机上归档，这次操作没有执行，也没有自动换成新会话。App 消息记录仍可查看。"),
            host_t!(locale, "想接着原来的上下文：在主机上运行 `codex unarchive {0}`，然后重新发送。", thread_id),
        )
    } else {
        (
            host_t!(locale, "主机上找不到对应的 Codex 原生会话，这次操作没有执行，也没有自动换成新会话。App 消息记录仍可查看。"),
            host_t!(locale, "想接着原来的上下文：检查主机上的 Codex 历史是否被移走或清理，恢复后重新发送。"),
        )
    };
    let start_over =
        host_t!(locale, "想重新开始：发送 `/reset`，或在「对话设置 → 高级对话管理」中选择「重新开始上下文」，然后重新发送。新会话不带之前的上下文。");
    format!("{lead}\n\n- {keep}\n- {start_over}")
}

/// Names only the folder, not its path: everyone in the group can read this reply.
pub fn render_group_workspace_error(error: &JsError, locale: Locale) -> String {
    let reason = error.get_str("reason").unwrap_or_default();
    let folder = error.get_str("folder").filter(|folder| !folder.is_empty());
    let Some(folder) = folder.filter(|_| reason != "unconfirmed") else {
        return host_t!(locale, "暂时无法确认本群的主文件夹，这条消息没有执行，也没有改用 Bot 的默认文件夹。请重试。");
    };
    let name = match basename(&folder) {
        "" => folder.as_str(),
        name => name,
    };
    let why = host_t!(
        locale,
        match reason.as_str() {
            "moved" => "该路径现在指向另一个文件夹，不是建群时选择的那个",
            "not_found" => "主机上找不到此文件夹",
            "not_directory" => "这不是文件夹",
            _ => "主机没有读取权限",
        }
    );
    host_t!(locale, "本群的主文件夹「{0}」不可用：{1}。这条消息没有执行，也没有改用其他文件夹。请恢复原文件夹后重试，或新建群组。", name, why)
}

fn render_engine_start_error(error: &JsError, locale: Locale) -> String {
    let engine_name = error.get_str("engineName").unwrap_or_default();
    let detail = error.get_str("detail").unwrap_or_default();
    match error.get_str("reason").as_deref() {
        Some("missing") => host_t!(
            locale,
            "错误：无法启动引擎，主机上找不到 {0} 的程序“{1}”，它可能已被移动或卸载。请在主机上恢复该程序，或用新的启动命令重新添加后重试。",
            engine_name,
            basename(&detail)
        ),
        Some("silent") => {
            host_t!(locale, "错误：无法启动引擎，{0} 在 {1} 秒内没有应答。请在主机上检查该程序后重试，原会话已保留。", engine_name, detail)
        }
        _ => {
            let said = short_error_line(&JsError::new(detail)).map(|said| host_t!(locale, "\n程序说明：{0}", code_span(&said))).unwrap_or_default();
            host_t!(locale, "错误：无法启动引擎，{0} 启动失败。请在主机上检查该程序后重试，原会话已保留。", engine_name) + &said
        }
    }
}

/// Errors whose class alone, or with a few fields, says what happened.
fn render_known_error(error: &JsError, phase: ErrorPhase, locale: Locale) -> Option<String> {
    use FailureCategory::*;
    let say = |key: &str| Some(host_t!(locale, key));
    if error.is(TEAMWORK_BACKGROUND_ANSWER_ERROR) {
        return say("未确认后台任务的最终结果。请在此对话查看任务进展或随后到达的结果，再决定是否重试此步骤。");
    }
    if error.is("GroupWorkspaceUnavailableError") {
        return Some(render_group_workspace_error(error, locale));
    }
    if error.is(EXTRA_WORKSPACES_UNSUPPORTED) {
        return say(if error.get_str("reason").as_deref() == Some("engine") {
            "当前引擎不能使用本群的多个项目文件夹，这条消息没有执行。请换回支持的引擎（Claude、Codex、Antigravity、Kimi、OpenCode、OMP 或 Pi），或新建单文件夹群组。"
        } else {
            "本机的引擎命令行版本不支持本群的多个项目文件夹，这条消息没有执行。请更新该引擎后重试。"
        });
    }
    if error.is("ClaudeTurnWorkspaceUnavailableError") {
        return say(
            "为恢复 Claude 会话选用的工作区不可用。请恢复原文件夹或修复主机对已配置文件夹的访问权限，然后重试。如需使用其他文件夹，请选择有效的工作区新建对话，再用 /resume 绑定同一个 Claude 会话。",
        );
    }
    if error.is("SessionHistoryPendingError") {
        return say("上一次历史操作的结果尚未确认，请先在会话历史操作中核对结果，再继续。对话和文件已保留。");
    }
    if error.is(HISTORY_BUSY) {
        return say("会话历史操作仍在处理中，请等待结果确认后再发送消息。");
    }
    if error.is(CODEX_THREAD_MISSING) || error.is(CODEX_THREAD_ARCHIVED) {
        return Some(render_codex_thread_unavailable(error, locale));
    }
    if let Some(text) = archive_read_error_message(error, locale.as_str()) {
        return Some(text.to_owned());
    }
    if error.is(ENGINE_RECOVERY_BUDGET) {
        return Some(error.message().to_owned());
    }
    if error.is(ENGINE_RECOVERY_UNCONFIRMED) {
        let cause = match error.get_str("retryReason").as_deref() {
            Some("capacity") => host_t!(locale, "模型服务暂时繁忙。"),
            Some("connection") => host_t!(locale, "模型服务连接中断。"),
            Some("rate-limit") => host_t!(locale, "模型服务当前触发限流。"),
            _ => String::new(),
        };
        let detail = if error.get_str("reason").as_deref() == Some("unfinished-work") {
            "还有工具或后台任务尚未确认结束，暂未自动续接，以免重复执行。原会话已保留，请先核对这些任务的状态，再继续。"
        } else {
            "引擎的恢复回执与当前会话或执行记录不一致，已停止自动恢复。原会话已保留，请核对运行过程后继续。"
        };
        return Some(cause + &host_t!(locale, detail));
    }
    if error.is(ENGINE_RECOVERY_EXHAUSTED) {
        return say("模型服务仍未恢复，本轮自动恢复已结束。原会话和已完成的工作已保留；服务恢复后发送“继续”，即可接着处理未完成的任务。");
    }
    if error.is(ANTIGRAVITY_COMMAND_INTERRUPTED) {
        return say("Antigravity 在命令仍处于运行状态时停止返回进度，回答可能不完整。原会话已保留。请先核对命令结果，系统未自动重发请求。");
    }
    let native_code = || error.get_str("nativeCode").filter(|code| !code.is_empty());
    if error.is(KIMI_PROMPT_FAILURE) && classify_failure(error) == EngineRequestRejected {
        match native_code().as_deref() {
            Some("session.occupied") => {
                return say("这个 Kimi 会话正被主机上的另一个 Kimi Code 使用，这条消息没有执行。请在那边停止任务或退出，再重发这条消息。对话已保留。");
            }
            Some("session.stale") => {
                return say("这个 Kimi 会话在别处有了新内容，这条消息没有执行。请先发送 /restart 重新载入会话，再重发这条消息。对话已保留。");
            }
            _ => {}
        }
        return Some(host_t!(locale, "Kimi 未能完成本次请求（{0}）。原会话已保留。", error.get_str("nativeCode").unwrap_or_default()));
    }
    if error.is(KIMI_TURN_FAILED) {
        let cause = native_code().map(|code| host_t!(locale, "Kimi 错误码：{0}。", code) + "\n").unwrap_or_default();
        let detail = host_t!(locale, "Kimi 本轮执行失败，回答可能不完整。请先核对已执行的操作，再继续未完成的任务。原会话已保留，未自动重发请求。");
        return Some(cause + &detail);
    }
    if let Some(details) = incomplete_details(error) {
        if details.reason != IncompleteReason::Interrupted {
            return say("引擎返回了占位内容，本轮未确认完成。已执行操作的结果可能仍不确定；请先查看运行过程，再决定是否继续。");
        }
        // Rewind is offered only when the adapter's native history can drop the
        // refused input; the App still shows the action only where it applies.
        if details.invalid_argument {
            return say(if details.native_rewind {
                "模型服务判定本次请求无效，请检查所选模型、设置和附件。这并不能证明对话已损坏。之前的操作可能已执行；原对话已保留，未自动重发请求。被拒收的内容可能仍留在本对话上下文中。若之后的消息也被拒收，且带入该内容的消息上有「回退到这条消息之前」，可用它回退（工作区文件不会回滚）；否则可新开对话。"
            } else {
                "模型服务判定本次请求无效，请检查所选模型、设置和附件。这并不能证明对话已损坏。之前的操作可能已执行；原对话已保留，未自动重发请求。若确认输入有效后仍持续失败，可新开对话。"
            });
        }
        // Keep the incomplete type non-retryable. Only bounded known causes are
        // exposed; never print the engine's raw diagnostics.
        let category = classify_failure(&JsError::new(error.message()));
        if phase == ErrorPhase::Engine
            && matches!(category, Unknown | EngineCli)
            && let Some(generation) = render_generation_failure(error, EngineIncomplete, locale)
        {
            return Some(generation);
        }
        let cause = match category {
            Auth => host_t!(locale, "引擎尚未登录或登录已过期，请先在主机上完成登录。"),
            EngineQuota => host_t!(locale, "引擎额度已用尽，请等待额度恢复或增加账户额度。"),
            _ => String::new(),
        };
        let detail = host_t!(locale, "引擎提前结束了本轮，回答可能不完整。请先核对已执行的操作，再继续未完成的任务。原会话已保留，未自动重发请求。");
        return Some(cause + &detail);
    }
    if error.is(STOP_TOO_LATE) {
        return say("这条消息在停止请求到达前已结束，未取消任何任务；完整结果请查看主机记录。");
    }
    if error.is(CANCELLATION_UNCONFIRMED) {
        return say(match error.get_str("reason").as_deref() {
            Some("runtime-deadline") => "本轮已达到运行时限，但已启动的命令尚未确认结束。原会话已保留，请先核对命令结果再继续。",
            Some("tool-recovery") => "已停止自动恢复，但先前启动的命令尚未确认结束。请先核对执行结果再继续，避免重复执行。",
            _ => "尚未确认停止。这条消息可能仍会在主机上执行，请先检查主机状态，避免重复发送。",
        });
    }
    render_core_attachment_too_large(error, locale)
}

fn render_core_error_text(error: &JsError, phase: ErrorPhase, locale: Locale) -> String {
    use FailureCategory::*;
    if let Some(text) = render_known_error(error, phase, locale) {
        return text;
    }
    let say = |key: &str| host_t!(locale, key);
    let category = classify_failure(error);
    if phase == ErrorPhase::Engine
        && let Some(generation) = render_generation_failure(error, category, locale)
    {
        return generation;
    }
    if category == EngineTimeout
        && let Some(office_timeout) = render_deepseek_office_timeout(error, locale)
    {
        return office_timeout;
    }
    match category {
        EngineToolInput => return render_malformed_tool_input_error(locale),
        EngineSettings => return render_engine_settings_error(error, locale),
        EngineBusy => return render_engine_busy_error(locale, Some(error.into())),
        _ => {}
    }
    if let Some(pi_provider) = render_pi_provider_failure(error, category, locale) {
        return pi_provider;
    }
    let error_text = format!("{}\n{}", error.name(), error.message());
    if let Some(timeout) = find_error_in_chain(error, "DeepSeekHarnessStartupTimeoutError") {
        let timeout_ms = timeout.get("timeoutMs").and_then(|ms| ms.as_f64()).unwrap_or(0.0);
        let seconds = number::round(timeout_ms / 1000.0).max(1.0);
        return host_t!(
            locale,
            "错误：无法启动引擎，DeepSeek Harness 启动超时（{0} 秒）。首次冷启动或包含较慢的 MCP 连接时可能需要更长时间；请稍后重试，或检查已配置的 MCP 服务器是否卡住。",
            seconds
        );
    }
    if find_error_in_chain(error, "DeepSeekDesktopSourceError").is_some() {
        return host_t!(
            locale,
            "错误：无法启动引擎，主机上找不到可用的 DeepSeek Desktop 配置。请先打开原生 Desktop 完成初始化，或在 Bot 设置中改用 Web 配置来源，再重试。若 Desktop 使用独立目录，请在主机设置 TAROBOT_DSH_DESKTOP_HOME。"
        );
    }
    if category == EngineCli && error.message().starts_with("DeepSeek Harness exited before startup ") {
        // Name only what is missing; the rest of the engine's output can hold paths.
        return match re!(r#"cannot resolve profile bundle "(@?[A-Za-z0-9_./-]{1,120})""#).exec(&error_text) {
            Some(bundle) => {
                host_t!(
                    locale,
                    "错误：无法启动引擎，DeepSeek Harness 找不到配置中的插件包「{0}」。请在主机上安装此插件包，或从配置中移除后重试。",
                    bundle.at(1)
                )
            }
            None => host_t!(
                locale,
                "错误：无法启动引擎，DeepSeek Harness 在启动时退出。请检查主机上 DeepSeek Harness 的配置和插件，确认它能在主机上正常打开后再重试。"
            ),
        };
    }
    if error.is("OmpProtocolVersionError") {
        return if is_chinese_locale(locale) {
            "错误：无法启动引擎，当前主机上的 oh-my-pi (omp) RPC 协议版本不受支持。请更新主机上的 TaroBird 或 oh-my-pi 后重试。"
        } else {
            "Error: engine could not start because this oh-my-pi (omp) RPC protocol version is not supported. Update TaroBird or oh-my-pi on the host, then retry."
        }
        .to_owned();
    }
    if error.is("OmpFrameError") {
        return if is_chinese_locale(locale) {
            "错误：引擎运行失败，oh-my-pi (omp) RPC 通信帧损坏或中断。原会话已保留，请重试或检查主机上的 omp 版本。"
        } else {
            "Error: engine runtime failed because an oh-my-pi (omp) RPC frame was malformed or interrupted. The conversation is preserved; retry or check the omp version on the host."
        }
        .to_owned();
    }
    if error.is(START_FAILED) && category == EngineCli {
        return render_engine_start_error(error, locale);
    }
    // ENOENT from spawn can mean either the executable/interpreter or cwd is missing.
    let missing_launch_path = re!(r"^spawn [^\r\n]+ ENOENT(?:\r?\n|$)").test(error.message());
    let not_found = |class: &str, message: &str| error.is(class) && error.get_str("reason").as_deref() == Some("spawn") && error.message() == message;
    if phase == ErrorPhase::Engine
        && (missing_launch_path || not_found("PiStartupError", "Pi executable was not found") || not_found("OmpStartupError", "omp executable was not found"))
    {
        return say(
            "错误：无法启动引擎，找不到启动程序或工作目录。请检查主机的 CLI 安装、启动路径（PATH）和 Bot 工作目录后重试。主机所有者可到「设置 → 引擎程序」检查检测结果或指定程序路径。",
        );
    }
    let omp_command = error.is("OmpRpcCommandError");
    if omp_command && error.code().is_some_and(|code| code.to_lowercase() == "cost_cap") {
        return say("错误：此 omp 会话已达到费用上限（当前预算使用额度已用完）。请在 omp 中调整或清除上限，或新开对话。");
    }
    if omp_command && category == EngineRequestRejected {
        let http_status = error.get("httpStatus").and_then(|status| status.as_f64()).map(|status| format!("HTTP {}", number_text(status)));
        let label: Vec<String> = [http_status, error.code().map(str::to_owned)].into_iter().flatten().filter(|part| !part.is_empty()).collect();
        return if label.is_empty() {
            say("错误：模型服务拒绝了本轮 omp 请求。请检查所选模型、思考强度和附件后重试；重启实例无效。原会话已保留，未自动重发请求。")
        } else {
            host_t!(
                locale,
                "错误：模型服务拒绝了本轮 omp 请求（{0}）。请检查所选模型、思考强度和附件后重试；重启实例无效。原会话已保留，未自动重发请求。",
                label.join(" · ")
            )
        };
    }
    match category {
        EngineThreadLocked => {
            // The adapter already produced an operator-actionable explanation (who
            // holds the lock, what to do). Surfacing it verbatim is the whole point —
            // a generic "run failed" is exactly what sent the operator hunting.
            let detail = trim(error.message().split_once("\n\n").map_or("", |(_, detail)| detail));
            let header = say("错误：该会话的 Codex 线程被其他写入方占用。");
            if detail.is_empty() { header } else { format!("{header}\n{detail}") }
        }
        Auth => {
            if error.is("PiRpcCommandError") {
                say("Pi 提供商凭据缺失或已失效。请在运行 Bot 的主机上执行 `pi auth login` 或更新提供商凭据后重试；原会话已保留。")
            } else if omp_command {
                say("omp 提供商凭据缺失或已失效。请在运行 Bot 的主机上运行 `omp` 并执行 `/login`（或更新提供商凭据）后重试；原会话已保留。")
            } else if re!(r"^Kimi Code authentication required(?:$|\n)").test(error.message()) {
                say("错误：Kimi Code 尚未登录或登录已过期。请在运行此 Bot 的主机上执行 `kimi login`，完成登录后重试。聊天记录会保留。")
            } else if error.name() == "ClaudeError" {
                say("错误：Claude Code 尚未登录或登录已过期。请在运行此 Bot 的主机上执行 `claude auth login`，完成登录后重试。聊天记录会保留。")
            } else if re!(r"(?:antigravity|\bagy\b)", "i").test(&error_text) {
                say("错误：Antigravity 认证刷新失败。请先在本机运行 `agy` 完成登录，再重试。")
            } else if re!(r"\bopencode\b", "i").test(&error_text) {
                say(
                    "错误：OpenCode 尚未登录或提供商凭据已失效。请在运行此 Bot 的主机上执行 `opencode auth login`（或配置提供商凭据），完成后重试。聊天记录会保留。",
                )
            } else if phase == ErrorPhase::Engine {
                say("错误：模型引擎尚未登录或登录已过期。请在运行此 Bot 的主机上登录对应 CLI，再重试。")
            } else {
                say("错误：服务授权缺失或已过期，请重新连接对应服务后重试。")
            }
        }
        WritePermission => say("错误：当前运行环境没有写入权限，请调整权限后重试。"),
        FileWorkflow => say("错误：文件处理失败，请换一个文件或缩小文件后重试。"),
        SessionState => say("错误：会话状态不可用，请重置会话或让运维检查状态文件。"),
        WorkflowState => say("错误：工作流状态不可用，请稍后重试或让运维检查服务状态。"),
        EngineCli => say("错误：引擎运行失败，请重启实例后重试。"),
        EngineBackend => {
            let at_capacity = re!(r"(?:selected model is at capacity|no capacity available for model)", "i").test(&error_text);
            say(if at_capacity {
                "错误：模型服务暂时繁忙，无法继续本轮请求。此提示不代表账号额度用完或本机存储已满。请稍后重试，或临时切换模型；无需重启实例。"
            } else {
                "错误：模型后端暂时过载或连接中断，请重试；无需重启实例。"
            })
        }
        EngineRateLimit => say("错误：模型服务当前触发限流。请稍等后重试；重置聊天或重启实例都无效。"),
        EngineQuota => {
            let message = say(if re!(r"\bkimi\b", "i").test(&error_text) {
                "错误：Kimi 当前 5 小时使用额度已用完。请等待额度窗口重置，或购买额外额度/升级套餐；重新登录或重启都无效。"
            } else {
                "错误：引擎使用额度已用完。请等待额度窗口重置或提高账户额度；重新登录或重启都无效。"
            });
            match extract_quota_reset_hint(error).filter(|hint| !hint.is_empty()) {
                Some(hint) => message + &host_t!(locale, " 重置信息：{0}。", hint),
                None => message,
            }
        }
        EngineContentPolicy => say(
            "错误：本轮被模型的内容安全策略拦截。请换一种表述，或移除可能触发风控的上下文或附件后重试；必要时发送 `/reset` 清除旧上下文，或切换模型。重启实例无效。",
        ),
        EngineTimeout => render_timeout(&error_text, locale),
        _ => match phase {
            ErrorPhase::Prepare => match short_error_line(error) {
                Some(reason) => host_t!(locale, "错误：准备这条消息时失败（{0}），请稍后重试。", reason),
                None => say("错误：准备这条消息时失败，请稍后重试。"),
            },
            ErrorPhase::Tool => say("错误：工具执行失败，详细原因已记录到日志。"),
            ErrorPhase::Engine => say("错误：本轮运行失败，详细原因已记录到日志。"),
        },
    }
}

fn render_timeout(error_text: &str, locale: Locale) -> String {
    let Some(found) = re!(r"turn (timed out|became inactive) after\s+(\d+(?:\.\d+)?)\s*minute", "i").exec(error_text) else {
        return host_t!(
            locale,
            "⏱️ 本轮达到配置的时限运行上限，已自动停止（非崩溃）。原会话和已完成工作已保留；请先核对已完成步骤，再在本对话发送消息继续剩余工作，无需盲目重跑已完成操作（如当前引擎设置了硬上限且确需放开，可了解 `/timeout off`）。"
        );
    };
    let minutes = found.at(2);
    if found.at(1).eq_ignore_ascii_case("became inactive") {
        return host_t!(
            locale,
            "⏱️ 本轮连续 {0} 分钟没有可验证的引擎进展，已被空闲看门狗停止（非崩溃）。原会话和已完成工作已保留；请先核对已完成步骤，再在本对话发送消息继续剩余工作，无需盲目重跑已完成操作。",
            minutes
        );
    }
    host_t!(
        locale,
        "⏱️ 本轮达到 {0} 分钟运行上限，已自动停止（非崩溃）。原会话和已完成工作已保留；请先核对已完成步骤，再在本对话发送消息继续剩余工作，无需盲目重跑已完成操作（如当前引擎设置了硬上限且确需放开，可了解 `/timeout off`）。",
        minutes
    )
}

/// The unclassified prepare failure used to say only "retry later", while the
/// real cause (for example a Windows EPERM on the attachment write) stayed in the
/// Host timeline the App user often cannot reach. Show one short, redacted line;
/// absolute paths shrink to their last segment so no home directory leaks.
fn short_error_line(error: &JsError) -> Option<String> {
    let detail = redact_core_error_detail(error);
    let line = trim(detail.split('\n').next().unwrap_or_default());
    if line.is_empty() {
        return None;
    }
    let last_segment = |path: &str| path.split(['/', '\\']).rfind(|part| !part.is_empty()).map(str::to_owned);
    let short = re!(r"'([^']+)'").replace_all_with(line, |found| {
        let quoted = found.at(1);
        if quoted.contains(['/', '\\']) { format!("'{}'", last_segment(quoted).unwrap_or_default()) } else { found.at(0).to_owned() }
    });
    let short = re!(r#"(?:[A-Za-z]:[\\/]|\\\\)[^'"\s]*"#).replace_all_with(&short, |found| last_segment(found.at(0)).unwrap_or_else(|| found.at(0).to_owned()));
    let short = re!(r#"(?<![\w.])\/(?:[^/'"\s]+\/)+([^/'"\s]*)"#).replace_all_with(&short, |found| found.at(1).to_owned());
    Some(if len16(&short) > 160 { format!("{}…", head16(&short, 159)) } else { short })
}
