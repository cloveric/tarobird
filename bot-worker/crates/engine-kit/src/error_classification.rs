//! What went wrong with an engine turn, and the words for it.
//!
//! Errors of the engine clients are recognised by class name and by the
//! properties the TypeScript classes have: `PiRpcCommandError` (`kind`,
//! `provider: { status, code, reason, connection }`), `OmpRpcCommandError`
//! (`code`, `httpStatus`), `EngineConfigError` (`setting`),
//! `KimiPromptFailureError` (`nativeCode` and its cause).
use std::borrow::Cow;

use tb_engine_api::{Locale, errors};
use tb_js::json::{ValueExt, number_text};
use tb_js::string::trim;
use tb_js::{JsError, Value, json, names, re};

use crate::engine_config_error::ENGINE_CONFIG_ERROR_CODE;
use crate::text::host_t;

/// The fixed text for arguments that a model wrote and DeepSeek Harness refused
/// (`src/codex/deepseek-harness-failure.ts`).
pub const DEEPSEEK_INVALID_TOOL_ARGUMENTS_MESSAGE: &str = "DeepSeek Harness received invalid tool arguments from the model";

names! {
    FailureCategory {
        Auth = "auth",
        WritePermission = "write-permission",
        TelegramConflict = "telegram-conflict",
        TelegramDelivery = "telegram-delivery",
        EngineSettings = "engine-settings",
        EngineCli = "engine-cli",
        EngineBackend = "engine-backend",
        EngineRateLimit = "engine-rate-limit",
        EngineQuota = "engine-quota",
        EngineContentPolicy = "engine-content-policy",
        EngineTimeout = "engine-timeout",
        EngineBusy = "engine-busy",
        EngineThreadLocked = "engine-thread-locked",
        EngineIncomplete = "engine-incomplete",
        EngineToolInput = "engine-tool-input",
        EngineRequestRejected = "engine-request-rejected",
        FileWorkflow = "file-workflow",
        WorkflowState = "workflow-state",
        SessionState = "session-state",
        Unknown = "unknown",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusErrorSemantics {
    pub code: &'static str,
    pub retryable: bool,
}

/// `error: unknown`: an error, a message that lost its error on the way, or
/// any other JSON value.
#[derive(Clone, Copy)]
pub enum Failure<'a> {
    Error(&'a JsError),
    Text(&'a str),
    Value(&'a Value),
}

impl<'a> From<&'a JsError> for Failure<'a> {
    fn from(error: &'a JsError) -> Self {
        Self::Error(error)
    }
}

impl<'a> From<&'a str> for Failure<'a> {
    fn from(text: &'a str) -> Self {
        Self::Text(text)
    }
}

impl<'a> From<&'a String> for Failure<'a> {
    fn from(text: &'a String) -> Self {
        Self::Text(text)
    }
}

impl<'a> From<&'a Value> for Failure<'a> {
    fn from(value: &'a Value) -> Self {
        match value {
            Value::String(text) => Self::Text(text),
            value => Self::Value(value),
        }
    }
}

impl<'a> Failure<'a> {
    /// The error if it is an instance of `class`.
    fn instance(self, class: &str) -> Option<&'a JsError> {
        match self {
            Self::Error(error) if error.is(class) => Some(error),
            _ => None,
        }
    }

    /// `error instanceof Error ? error.message : typeof error === "string" ? error : ""`
    fn message(self) -> &'a str {
        match self {
            Self::Error(error) => error.message(),
            Self::Text(text) => text,
            Self::Value(_) => "",
        }
    }

    fn text(self) -> Cow<'a, str> {
        match self {
            Self::Error(error) => match (error.name(), error.message()) {
                (name, "") => Cow::Borrowed(name),
                ("", message) => Cow::Borrowed(message),
                (name, message) => Cow::Owned(format!("{name}\n{message}")),
            },
            Self::Text(text) => Cow::Borrowed(text),
            Self::Value(value) => Cow::Owned(json::stringify(value)),
        }
    }
}

/// Display-only. These provider diagnostics do not prove a full context or
/// authorize a replay. Keep more specific diagnoses (e.g. capacity) intact.
pub fn render_generation_failure<'a>(error: impl Into<Failure<'a>>, category: FailureCategory, locale: Locale) -> Option<String> {
    use FailureCategory::{EngineCli, EngineIncomplete, Unknown};
    if !matches!(category, Unknown | EngineCli | EngineIncomplete) {
        return None;
    }
    let text = error.into().text();
    if !re!(r"\bA response attempt was discarded due to a generation error\b|\bOutput retries exhausted after [1-9]\d{0,2} attempts?\b", "i").test(&text) {
        return None;
    }
    let mut parts = vec![host_t(locale, "模型未能生成完整回复。原对话已保留。", &[])];
    if category == EngineIncomplete {
        parts.push(host_t(locale, "请先核对已执行的操作，本轮未自动重发请求。", &[]));
    }
    parts.push(host_t(locale, "如果支持 `/compact`，可先用它压缩上下文。也可以切换模型或新建对话。", &[]));
    Some(parts.join(if locale == Locale::En { " " } else { "" }))
}

pub fn render_malformed_tool_input_error(locale: Locale) -> String {
    host_t(locale, "模型返回的工具调用参数格式有误，本轮已停止。请先核对已执行操作的结果，再继续未完成的任务；无需重启实例。", &[])
}

/// An Office-specific wait is not evidence that the user needs to remove all
/// runtime limits. Keep the recovery advice consistent across App and CLI.
pub fn render_deepseek_office_timeout<'a>(error: impl Into<Failure<'a>>, locale: Locale) -> Option<String> {
    let text = error.into().text();
    let found = re!(r"DeepSeek Harness turn timed out after (\d+) minutes? waiting for (?:office|document)_(?:render|convert|recalculate);", "").exec(&text)?;
    Some(host_t(
        locale,
        "Office 工具超过 {0} 分钟未返回，本轮已停止。请先检查运行 Bot 的 Mac 上是否有待处理的权限提示；若文件已经生成，可让 Bot 先发送文件，再重试预览或转换。",
        &[found.at(1)],
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelEffortMismatch {
    pub model: String,
    pub effort: String,
    pub available: Vec<String>,
}

pub fn extract_model_effort_mismatch<'a>(error: impl Into<Failure<'a>>) -> Option<ModelEffortMismatch> {
    let text = error.into().text();
    if !re!("invalid model selection", "i").test(&text) {
        return None;
    }
    // A concrete AGY preset encodes its only effort. Capture only the bounded
    // model identifier and known levels; never surface the surrounding stderr.
    if let Some(conflict) =
        re!(r"--model ([a-zA-Z0-9][a-zA-Z0-9._/-]{0,120}-(low|medium|high|xhigh|max|ultra)) conflicts with --effort=(low|medium|high|xhigh|max|ultra)\b", "i")
            .exec(&text)
    {
        return Some(ModelEffortMismatch {
            model: conflict.at(1).to_owned(),
            effort: conflict.at(3).to_lowercase(),
            available: vec![conflict.at(2).to_lowercase()],
        });
    }
    // Pi provider/model IDs may include escaped providers, tags and context
    // suffixes. Require the whole bounded identifier, never a partial path/tail.
    let found = re!(r#"invalid model selection(?: \([^\r\n]{1,512}\))?: ([a-zA-Z0-9][a-zA-Z0-9._/%:\[\]-]{0,511}|the current model) has no "(off|minimal|low|medium|high|xhigh|max|ultra|persistent)" effort \(available: ([a-z, ]{1,80})\)"#, "i").exec(&text)?;
    let available: Vec<_> = found
        .at(3)
        .split(',')
        .map(|level| trim(level).to_lowercase())
        .filter(|level| re!("^(off|minimal|low|medium|high|xhigh|max|ultra|persistent)$", "").test(level))
        .collect();
    (!available.is_empty()).then(|| ModelEffortMismatch { model: found.at(1).to_owned(), effort: found.at(2).to_owned(), available })
}

pub fn render_engine_settings_error<'a>(error: impl Into<Failure<'a>>, locale: Locale) -> String {
    let error = error.into();
    let say = |key: &str| host_t(locale, key, &[]);
    match error.message() {
        "antigravity_preset_catalog_unavailable" => return say("暂时无法确认 Antigravity 的模型预设。本轮未执行，请重新读取模型列表后重试。"),
        "antigravity_preset_unavailable" => return say("Antigravity 当前模型家族不提供所选强度。本轮未执行，请选择可用档位或恢复默认后重试。"),
        _ => {}
    }
    if error.instance(errors::CODEX_MODEL_UNAVAILABLE).is_some() {
        return say("所选 Codex 模型不可用。请检查主机上的 Codex 账号权限，或在 Bot 的模型设置中选择可用模型后重试。原会话已保留。");
    }
    if error.instance("PiRpcCommandError").is_some_and(|error| error.get_str("kind").as_deref() == Some("no-model")) {
        return say("Pi 尚无可用模型。请在运行 Bot 的主机上执行 `pi auth login` 或配置提供商凭据，然后重新读取模型列表并重试。");
    }
    if let Some(error) = error.instance("OmpRpcCommandError") {
        match omp_code(error).as_str() {
            "no_model" | "no-model" => {
                return say("omp 尚无可用模型。请在运行 Bot 的主机上运行 `omp` 并执行 `/login`（或配置提供商凭据），然后重新读取模型列表并重试。");
            }
            "goal_continuation_disabled" => {
                return say("此 omp 运行时未启用 RPC 目标自动续接，目标模式无法自动推进。请检查主机上的 omp 配置或更新 omp 后重试。");
            }
            "model_unavailable" | "model-unavailable" | "invalid_model" => {
                return say("所选模型在 omp 中不可用。请检查模型名称和供应商登录状态，或选择可用模型后重试。");
            }
            "invalid_thinking_level" => return say("所选模型不支持此思考强度。请在 Bot 的思考强度设置中调整，或选择跟随默认；无需重启。"),
            _ => {}
        }
    }
    let config = error.instance("EngineConfigError");
    let text = error.text();
    if config.is_some_and(|error| error.get_str("setting").as_deref() == Some("budget"))
        || text.contains(&format!("{ENGINE_CONFIG_ERROR_CODE}: Bot budget configuration is invalid"))
    {
        return say("无法确认 Bot 的预算配置，自动恢复已停止。请修复主机上此 Bot 的 config.json 后继续；原会话已保留。");
    }
    if config.is_some() || text.contains(&format!("{ENGINE_CONFIG_ERROR_CODE}:")) {
        return say("无法确认 Bot 的权限配置，本次执行已停止。请修复主机上此 Bot 的 config.json 后重试；不会自动切换为完全访问。");
    }
    match deepseek_selection_failure(error) {
        Some("model_unavailable") => {
            return say(
                "此 Bot 使用的模型不在主机当前的 DeepSeek Harness 目录中（可能已删除，或其供应商不可用）。请在 Bot 的模型设置中重新读取并选择可用模型，或检查 DSH 默认模型；不会自动换成其他模型，无需重启实例。",
            );
        }
        Some("model_id_invalid") => return say("此 Bot 保存的 DeepSeek 模型标识无效。请在 Bot 的模型设置中重新选择模型；不会自动换成其他模型，无需重启实例。"),
        Some("effort_incompatible") => {
            return say(
                "所选 DeepSeek 模型不支持此 Bot 的思考强度。请在 Bot 的思考强度设置中选择该模型提供的档位，或选择跟随默认；不会自动改用其他档位，无需重启实例。",
            );
        }
        Some("model_catalog_unavailable") => {
            return say(
                "DeepSeek Harness 暂未完整返回模型目录（有供应商读取失败），为避免用错模型，本轮未执行。请检查主机上的 DSH 供应商配置与授权后重试；不会自动换成其他模型，无需重启实例。",
            );
        }
        Some("selection_unconfirmed") => {
            return say(
                "DeepSeek Harness 未确认此 Bot 的模型选择，为避免用错模型，本轮未执行。请重试；若持续出现，请在 Bot 的模型设置中重新选择模型。不会自动换成其他模型。",
            );
        }
        _ => {}
    }
    if is_omp_model_unavailable(&text) {
        return say("所选模型在 omp 中不可用。请检查模型名称和供应商登录状态，或选择可用模型后重试。");
    }
    if is_opencode_model_unavailable(&text) {
        return say("所选模型在 OpenCode 中不可用。请检查模型名称和供应商登录状态，或选择可用模型后重试。");
    }
    if is_pi_model_unavailable(&text) {
        return say("所选模型在 Pi 中不可用。请检查模型名称和供应商登录状态，或选择可用模型后重试。");
    }
    let Some(mismatch) = extract_model_effort_mismatch(error) else {
        return say("模型与思考强度不兼容，请调整 Bot 的模型或 effort 后重试。");
    };
    let available = mismatch.available.join(if locale == Locale::En { ", " } else { "、" });
    host_t(
        locale,
        "模型 {0} 不支持 {1}。可用档位：{2}。请在 Bot 的思考强度设置中调整，或选择跟随默认；无需重启。",
        &[&mismatch.model, &mismatch.effort, &available],
    )
}

/// A CommonMark code span around one line of text: a fence longer than any
/// backtick run inside it.
pub fn code_span(text: &str) -> String {
    let longest = re!("`+", "g").find_iter(text).map(|run| run.at(0).len()).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let pad = if text.starts_with('`') || text.ends_with('`') { " " } else { "" };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// What Pi told about the provider's answer (`PiProviderFailure`).
struct Provider {
    status: Option<f64>,
    code: Option<String>,
    reason: Option<String>,
    connection: bool,
}

fn pi_provider(error: Failure) -> Option<Provider> {
    let provider = error.instance("PiRpcCommandError")?.get("provider").filter(ValueExt::truthy)?;
    Some(Provider {
        status: provider.f64_prop("status"),
        code: provider.str_prop("code").map(str::to_owned),
        reason: provider.str_prop("reason").map(str::to_owned),
        connection: provider.get("connection").is_some_and(ValueExt::truthy),
    })
}

/// The reply for a model request Pi reported as failed: what the provider said
/// (as read by `piProviderFailure`) and the step that can help. Quota,
/// rate-limit, content-policy and sign-in failures keep their own wording.
pub fn render_pi_provider_failure<'a>(error: impl Into<Failure<'a>>, category: FailureCategory, locale: Locale) -> Option<String> {
    use FailureCategory::{EngineBackend, EngineCli, EngineRequestRejected, Unknown};
    let Provider { status, code, reason, .. } = pi_provider(error.into())?;
    if !matches!(category, EngineRequestRejected | EngineBackend | EngineCli | Unknown) {
        return None;
    }
    let label = [status.map(|status| format!("HTTP {}", number_text(status))), code.clone()]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let label = match (label.as_str(), locale) {
        ("", _) => String::new(),
        (label, Locale::En) => format!(" ({label})"),
        (label, _) => format!("（{label}）"),
    };
    // The provider's own words in a code span, so no Markdown renderer reads them as markup.
    let said =
        reason.as_deref().filter(|reason| !reason.is_empty()).map(|reason| host_t(locale, "\n提供商说明：{0}", &[&code_span(reason)])).unwrap_or_default();
    let kept = host_t(locale, "原会话已保留，未自动重发请求。", &[]);
    let (head, step) = match category {
        EngineRequestRejected => {
            let subject = format!("{} {}", code.unwrap_or_default(), reason.unwrap_or_default());
            let refused = re!(
                r"\bmodel\b[^.]{0,80}\b(?:not (?:found|supported|available|allowed|enabled)|does not exist|unsupported|no access)|\b(?:unsupported|unknown|invalid) model\b|do(?:es)? not have access to (?:the )?model|model_not_found",
                "i"
            );
            let too_large = re!(r"too (?:long|large)|context(?:[ _-](?:length|window))|maximum context|token limit|payload", "i");
            let step = if status == Some(403.0) || status == Some(404.0) || refused.test(&subject) {
                "所选模型可能不适用于当前提供商账号或登录方式。请换一个模型（/model 或「Pi 对话设置」）后重试，或检查该提供商的账号权限；重启实例无效。"
            } else if status == Some(413.0) || too_large.test(&subject) {
                "请求内容超出了模型或服务的限制。请缩短输入、减少附件，或先用 /compact 压缩上下文后重试；重启实例无效。"
            } else {
                "请检查所选模型、思考强度和附件后重试；重启实例无效。"
            };
            ("错误：模型服务拒绝了本轮请求{0}。", step)
        }
        EngineBackend => ("错误：模型服务暂时出错或连接中断{0}。", "请稍后重试，或临时换一个模型；无需重启实例。"),
        _ => ("错误：Pi 的模型请求失败{0}。", "可以稍后重试；若反复出现，请换一个模型或检查提供商设置。"),
    };
    Some(format!("{}{said}\n{}{kept}", host_t(locale, head, &[&label]), host_t(locale, step, &[])))
}

fn is_deepseek_writer_held(error: Failure) -> bool {
    matches!(error, Failure::Error(error) if error.has_code("session/writer-held"))
}

/// Kimi answered at once with no output and no queue receipt: the prompt was
/// not processed. The adapter owns this exact message; model text never uses it.
pub const KIMI_PROMPT_NOT_PROCESSED_MESSAGE: &str = "Kimi did not process this message: the prompt ended at once with no output and no queue receipt";

fn is_kimi_prompt_not_processed(error: Failure) -> bool {
    error.text().contains(KIMI_PROMPT_NOT_PROCESSED_MESSAGE)
}

pub fn render_engine_busy_error(locale: Locale, error: Option<Failure>) -> String {
    let key = match error {
        Some(error) if error.instance(errors::KIMI_PROMPT_BUSY).is_some() => "Kimi 正在执行另一轮任务，未接收这条消息。请等待当前任务完成后再发送。",
        Some(error) if is_kimi_prompt_not_processed(error) => {
            "Kimi 没有处理这条消息：它立即结束了本轮，没有任何输出，可能正忙于自己的后台任务。请稍后重新发送。"
        }
        // Telegram passes the detail string only after classifying the typed error.
        Some(error)
            if is_deepseek_writer_held(error) || matches!(error, Failure::Text(text) if text.contains("is already owned by an active write handle")) =>
        {
            "DeepSeek 会话仍被占用，暂时无法接收这条消息。请稍后重试，无需清空对话。"
        }
        _ => "此 Bot 的当前任务或后台工作尚未结束。请等待完成后再重试，无需重启或清空对话。",
    };
    host_t(locale, key, &[])
}

pub fn extract_quota_reset_hint<'a>(error: impl Into<Failure<'a>>) -> Option<String> {
    let text = re!(r"\s+", "g").replace_all(&error.into().text(), " ");
    let found = re!(r"\b(?:resets?|will reset)\s+(?:in|at|on)\s+([^.;\n]{1,96})", "i").exec(trim(&text))?;
    Some(trim(found.at(0)).to_owned())
}

// A bare "pi" also means a number or a Raspberry Pi. Require a runtime label
// or one of our typed adapter error names before treating it as this engine.
fn has_typed_runtime_error(text: &str) -> bool {
    re!(r"(?:^|[\r\n])pi(?:startup|rpc(?:command|closed|timeout)|bridge(?:control|handshake)|nativebridgeunavailable)error(?:$|[\r\n:])", "").test(text)
        || re!(r"(?:^|[\r\n])omp(?:startup|protocolversion|frame|rpccommand)error(?:$|[\r\n:])", "").test(text)
}

fn has_named_engine_signal(text: &str) -> bool {
    re!(r"(?:^|[^a-z0-9_./-])(?:codex|claude|kimi|deepseek|dsh|antigravity|agy|opencode)(?=$|[^a-z0-9_./-])", "").test(text)
        || re!(r"(?:^|[^a-z0-9_./-])pi (?:cli|rpc|adapter|bridge)(?=$|[^a-z0-9_./-])", "").test(text)
        || re!(r"(?:^|[^a-z0-9_./-])(?:omp|oh-my-pi) (?:cli|rpc|adapter|bridge|session|worker)(?=$|[^a-z0-9_./-])", "").test(text)
        || has_typed_runtime_error(text)
}

// Exact messages thrown by the DeepSeek adapter while selecting the Bot's model before a
// prompt. Only the adapter's own bounded message matches; native or tool text is never scanned.
fn deepseek_selection_failure(error: Failure<'_>) -> Option<&str> {
    let found = re!("^DeepSeek Harness (model_unavailable|model_id_invalid|effort_incompatible|model_catalog_unavailable|selection_unconfirmed)$", "")
        .exec(error.message())?;
    found.get(1)
}

fn is_pi_model_unavailable(text: &str) -> bool {
    re!(r"invalid model selection: [^\r\n]{1,512} is not available in pi\.", "i").test(text)
}

fn is_omp_model_unavailable(text: &str) -> bool {
    re!(r"invalid model selection: [^\r\n]{1,512} is not available in omp\.", "i").test(text)
}

fn is_opencode_model_unavailable(text: &str) -> bool {
    re!(r"invalid model selection: [^\r\n]{1,512} is not available in opencode\.", "i").test(text)
}

fn has_engine_cli_signal(text: &str) -> bool {
    if text.contains("turn.failed") || text.contains("engine cli") {
        return true;
    }
    let failing = || {
        re!(r"\b(?:runtime|process|spawn|adapter|binary|cli|app-server|startup|start|starting|transport|stream|session|turn|exited|exit code)\b", "").test(text)
            || re!(r"\b(?:failed|failure|error|crash|crashed|timeout|timed out|disconnected)\b", "").test(text)
    };
    (re!(r"\bengine\b", "").test(text) && failing()) || has_typed_runtime_error(text) || (has_named_engine_signal(text) && failing())
}

fn omp_code(error: &JsError) -> String {
    error.code().unwrap_or_default().to_lowercase()
}

fn by_status(status: f64) -> FailureCategory {
    // 408: the provider gave up waiting for this request, which is not a refusal of its content.
    if status >= 500.0 || status == 408.0 { FailureCategory::EngineBackend } else { FailureCategory::EngineRequestRejected }
}

/// Category of a failed Pi model request by the provider's status; `None` when
/// nothing says which.
pub fn pi_provider_failure_category<'a>(error: impl Into<Failure<'a>>) -> Option<FailureCategory> {
    let provider = pi_provider(error.into())?;
    match provider.status {
        Some(status) => Some(by_status(status)),
        None => provider.connection.then_some(FailureCategory::EngineBackend),
    }
}

/// The category of an error whose class says it all.
fn classify_typed(error: &JsError) -> Option<FailureCategory> {
    use FailureCategory::*;
    if error.is("SessionHistoryPendingError") {
        return Some(WorkflowState);
    }
    // Repeating the request cannot bring the history back: the user restores it
    // or starts over.
    if error.is(errors::CODEX_THREAD_MISSING) || error.is(errors::CODEX_THREAD_ARCHIVED) {
        return Some(SessionState);
    }
    if error.is(errors::HISTORY_BUSY) || error.is(errors::KIMI_PROMPT_BUSY) {
        return Some(EngineBusy);
    }
    if error.is(errors::KIMI_PROMPT_FAILURE) {
        if error.get_str("nativeCode").as_deref() == Some("provider.rate_limit") {
            return Some(EngineRateLimit);
        }
        return Some(match error.cause().map(classify_failure) {
            Some(cause @ (Auth | EngineQuota | EngineRateLimit)) => cause,
            _ => EngineRequestRejected,
        });
    }
    if error.is(errors::CODEX_MODEL_UNAVAILABLE) || re!("^antigravity_preset_(?:catalog_)?unavailable$", "").test(error.message()) {
        return Some(EngineSettings);
    }
    if error.is(errors::START_FAILED) {
        // Only what its owner can settle at the provider is not a matter of the program.
        return Some(match classify_failure(error.message()) {
            owned @ (Auth | EngineQuota | EngineRateLimit) => owned,
            _ => EngineCli,
        });
    }
    if error.is("PiRpcCommandError") {
        match error.get_str("kind").as_deref() {
            Some("no-model" | "model-unavailable") => return Some(EngineSettings),
            Some("auth") => return Some(Auth),
            Some("busy" | "compacting") => return Some(EngineBusy),
            _ => {}
        }
    }
    if ["OmpProtocolVersionError", "OmpFrameError", "OmpStartupError"].iter().any(|class| error.is(class)) {
        return Some(EngineCli);
    }
    if error.is("OmpRpcCommandError") {
        let status = error.get("httpStatus").and_then(|status| status.as_f64());
        match omp_code(error).as_str() {
            "cost_cap" | "budget_exceeded" | "quota_exceeded" => return Some(EngineQuota),
            "no_model" | "no-model" | "model_unavailable" | "model-unavailable" | "invalid_model" | "invalid_thinking_level" | "goal_continuation_disabled" => {
                return Some(EngineSettings);
            }
            "auth" | "unauthorized" | "unauthenticated" => return Some(Auth),
            _ if status == Some(401.0) => return Some(Auth),
            "rate_limit" | "rate_limited" => return Some(EngineRateLimit),
            _ if status == Some(429.0) => return Some(EngineRateLimit),
            "session_busy" | "busy" | "compacting" => return Some(EngineBusy),
            _ => {}
        }
        if let Some(status) = status {
            return Some(by_status(status));
        }
    }
    match error.name() {
        "EngineRecoveryUnconfirmedError" | "EngineRecoveryExhaustedError" => return Some(EngineIncomplete),
        "EngineRecoveryBudgetError" => return Some(EngineQuota),
        _ => {}
    }
    error.is(errors::INCOMPLETE_RESPONSE).then_some(EngineIncomplete)
}

fn has_any(text: &str, parts: &[&str]) -> bool {
    parts.iter().any(|part| text.contains(part))
}

fn is_quota(text: &str) -> bool {
    has_any(
        text,
        &[
            "you've hit your usage limit",
            "you've hit your limit",
            "you've hit your fast limit",
            "you've hit your monthly spend limit",
            "you've hit your channel's monthly spend limit",
            "you've reached your usage limit",
            "you've reached your 5-hour usage limit",
            "quota exceeded",
            "usage limit exceeded",
            "usage limit reached",
            "spend limit reached",
            "usagelimitexceeded",
            "quota will reset when the current",
            "purchase extra usage",
            "insufficient_quota",
            "billing hard limit has been reached",
        ],
    ) || re!(r"\binsufficient[\s_-]+(?:quota|balance|credits?)\b", "").test(text)
        || re!(r"\b(?:balance|credits?)[\s_-]+(?:exhausted|depleted)\b", "").test(text)
        || re!(r"\bout[\s_-]+of[\s_-]+(?:credits?|budget)\b", "").test(text)
        || (has_named_engine_signal(text) && (text.contains("payment required") || re!(r"\b402\b", "").test(text)))
}

fn is_rate_limit(text: &str) -> bool {
    !re!(r"\b(?:telegram|lark|feishu)\b", "").test(text)
        && (re!(r"\bapi(?:_| )error(?:_| )status\s*[:=]\s*429\b", "").test(text)
            || re!(r"\bapi error\s*:\s*429\b", "").test(text)
            || re!(r"\brate[\s_-]*limit[\s_-]*(?:exceeded|reached)\b", "").test(text)
            || (re!(r"\b429\b", "").test(text) && re!(r"\b(?:rate limit(?:ed|ing)?|too many requests|resource[_ ]exhausted)\b", "").test(text))
            || (has_named_engine_signal(text) && re!(r"\b(?:http\s*)?(?:status(?: code)?\s*[:=]?\s*)?429\b", "").test(text)))
}

fn is_content_policy(text: &str) -> bool {
    has_any(text, &["content exists risk", "responsibleai policy violation"])
        || re!(r"\b(?:content|safety)[\s_-]*(?:filter|policy)[\s_-]*(?:blocked|violation|rejected|triggered)\b", "").test(text)
        || re!(r"\b(?:blocked|rejected)\b.{0,48}\b(?:content|safety)[\s_-]*(?:filter|policy)\b", "").test(text)
        || (has_named_engine_signal(text) && re!(r"\b(?:content_filter|policy_violation)\b", "").test(text))
}

fn is_auth(text: &str) -> bool {
    has_any(
        text,
        &[
            "not logged in",
            "unauthorized",
            "unauthorised",
            "missing bearer",
            "please run /login",
            "login required",
            "authentication required",
            "authentication failed",
            "not logged into antigravity",
            "failed to authenticate",
            "authentication_error",
            "invalid authentication credentials",
        ],
        // Digit-bounded: a bare substring match also hit token counts like
        // "84012 tokens" and misclassified unrelated failures as auth.
    ) || re!(r"\b401\b", "").test(text)
}

pub fn classify_failure<'a>(error: impl Into<Failure<'a>>) -> FailureCategory {
    use FailureCategory::*;
    let error = error.into();
    if let Failure::Error(error) = error
        && let Some(category) = classify_typed(error)
    {
        return category;
    }
    let raw = error.text();
    if is_deepseek_writer_held(error) || is_kimi_prompt_not_processed(error) {
        return EngineBusy;
    }
    if error.instance("EngineConfigError").is_some() || raw.contains(&format!("{ENGINE_CONFIG_ERROR_CODE}:")) {
        return EngineSettings;
    }
    if error.instance("FileWorkflowPreparationError").is_some() {
        return FileWorkflow;
    }

    // Harness rejects the provider's assembled tool arguments at message_stop.
    // Earlier tools may already have run; this is neither a CLI crash nor proof
    // that replay is safe. Do not match arbitrary JSON/config/tool-file failures.
    let message = error.message();
    if message == DEEPSEEK_INVALID_TOOL_ARGUMENTS_MESSAGE
        || re!(r"^(?:DeepSeek Harness agent failed: )?DeepSeek Messages stream: tool input is invalid JSON(?:\r?\n|$)", "i").test(message)
    {
        return EngineToolInput;
    }

    // Claude MCP startup warnings are appended to error text for DISPLAY; their
    // content (frequently "server x: 401 Unauthorized" style) must not steer
    // classification of the underlying failure — a misconfigured MCP server
    // would otherwise turn every failure on the instance into "auth" and
    // trigger a spurious full-turn auth retry (duplicating side effects).
    let warnings = re!("⚠️ MCP startup warnings?:", "u").search(&raw);
    let text = raw[..warnings.unwrap_or(raw.len())].to_lowercase();
    let text = text.as_str();

    // Native Pi labels can contain Unicode or spaces. Recognize that bounded
    // diagnostic as settings, while rendering only the safe identifier above.
    if deepseek_selection_failure(error).is_some()
        || extract_model_effort_mismatch(text).is_some()
        || re!(r#"invalid model selection: [^\r\n]{1,512} has no "(?:off|minimal|low|medium|high|xhigh|max|ultra|persistent)" effort \(available: [a-z, ]{1,80}\)"#, "").test(text)
        || is_pi_model_unavailable(text)
        || is_omp_model_unavailable(text)
        || is_opencode_model_unavailable(text)
        || re!(r"invalid model selection: \S{1,512} does not support effort", "").test(text)
    {
        return EngineSettings;
    }

    // A Codex thread whose writer lock is held elsewhere. The adapter appends an
    // actionable diagnosis naming the holder; keep it as its own category so the
    // channel renderers show that text instead of a generic "run failed".
    if text.contains("already has an active writer") {
        return EngineThreadLocked;
    }

    // This is the adapter's own same-process reservation, not a stale writer
    // lock held by another CLI. The active turn remains healthy and the caller
    // can retry once it settles.
    if has_any(text, &["already has an in-flight turn", "approval mode changed while busy"]) {
        return EngineBusy;
    }

    // Some CLIs wrap account quota exhaustion in an authentication-looking 403
    // (Kimi currently prefixes it with "Authentication required"). Detect the
    // actionable quota text first so users are not told to sign in again.
    if is_quota(text) {
        return EngineQuota;
    }
    if is_rate_limit(text) {
        return EngineRateLimit;
    }

    // Provider-side safety filters reject the content of a turn, not the engine
    // process. Retrying the same input or restarting the instance cannot help.
    // Keep the exact DeepSeek wording and common structured provider codes here,
    // before the generic "DeepSeek ... failed" engine-cli classification.
    if is_content_policy(text) {
        return EngineContentPolicy;
    }
    if is_auth(text) {
        return Auth;
    }

    // A model request Pi reported as failed, with the provider's own status. Quota, rate
    // limits, content policy and sign-in are recognised above from the same text; what is
    // left is the provider refusing this request (4xx) or failing to serve it (5xx, a lost
    // connection). Neither is the engine process failing, and a "permission denied" from a
    // provider is not the disk refusing a write.
    if let Some(category) = pi_provider_failure_category(error) {
        return category;
    }

    if has_any(text, &["read-only", "write access denied", "permission denied", "write permission", "read only"]) {
        return WritePermission;
    }
    if has_any(text, &["409 conflict", "telegram conflict", "another process is polling"]) {
        return TelegramConflict;
    }
    if has_any(
        text,
        &[
            "telegram attachment is too large to download via bot api",
            "telegram api request failed for getfile",
            "telegram api request failed for downloadfile",
            // Lark equivalent: an inbound Feishu attachment over the documented
            // download limit. Without this branch it fell through to "unknown" and the
            // user got the generic "failed to prepare this message" instead of a
            // message telling them to compress or split the file.
            "lark attachment is too large to download",
        ],
    ) {
        return FileWorkflow;
    }

    // The Codex engine reconnects to its model backend and surfaces
    // "Reconnecting... N/M" on its stderr; when those attempts are exhausted the
    // turn fails. This is a transient backend-connectivity fault (retry usually
    // works), distinct from a process/startup engine-cli failure — so it gets its
    // own category and a clearer "retry" message instead of the generic one.
    if re!(r"reconnecting\D{0,8}\d+\s*\/\s*\d+", "").test(text) {
        return EngineBackend;
    }
    if has_any(text, &["api error: 529", "api_error_status=529", "selected model is at capacity", "no capacity available for model"])
        || (text.contains("overloaded") && has_any(text, &["api error", "claude", "codex"]))
    {
        return EngineBackend;
    }

    // A long turn cut by the single-turn time cap ("... turn timed out after N
    // minutes") is NOT a crash — restarting won't help, it would just time out
    // again. Its own category gets an accurate message pointing at the /timeout
    // toggle that lifts the cap. Checked before the generic engine-cli signal,
    // which "timed out"+"turn" would otherwise match.
    if re!(r"\bturn (?:timed out|became inactive) after \d+\s*minute", "").test(text) {
        return EngineTimeout;
    }

    // The engine is healthy but busy: background tasks from an earlier turn are
    // still running, so a settings change (model/effort/approval/workspace) cannot
    // rebuild the session yet. Restarting the instance is exactly the wrong advice,
    // which is what the engine-cli branch below would have produced ("claude" +
    // "session" matches its signal) — so this is checked first.
    if text.contains("background task") && text.contains("still running") {
        return EngineBusy;
    }

    // AGY print and ACP describe the same missing session differently.
    // A server error number alone is not portable across JSON-RPC clients.
    if re!(
        r#"^(?:(?:antigravity|agy)(?: acp)?(?: error)?[: ]+)?(?:conversation "[a-z0-9_-]{1,128}" not found|session not found: [a-z0-9_-]{1,128})[.!]?$"#,
        "i"
    )
    .test(trim(message))
    {
        return SessionState;
    }

    if has_engine_cli_signal(text) {
        return EngineCli;
    }
    if has_any(
        text,
        &[
            "senddocument",
            "sendmessage",
            "editmessage",
            "message is too long",
            "telegram api",
            "telegram delivery",
            "message to edit not found",
            "bad request: chat not found",
        ],
    ) {
        return TelegramDelivery;
    }
    if has_any(text, &["invalid file workflow state", "file workflow state unreadable", "usage state is corrupt"]) {
        return WorkflowState;
    }
    if has_any(
        text,
        &[
            "archive summary",
            "archive extraction",
            "failed to extract archive",
            "attachment download",
            "failed to download attachment",
            "pdf text",
            "file workflow",
        ],
    ) {
        return FileWorkflow;
    }
    if has_any(
        text,
        &[
            "session binding",
            "session-bound",
            "session store",
            "session-state",
            "session state",
            "no conversation found",
            "session id not found",
            "no such session",
        ],
    ) {
        return SessionState;
    }
    Unknown
}

pub fn get_bus_error_semantics(category: FailureCategory) -> BusErrorSemantics {
    use FailureCategory::*;
    let (code, retryable) = match category {
        Auth => ("auth", false),
        WritePermission => ("write_permission", false),
        TelegramConflict => ("telegram_conflict", true),
        TelegramDelivery => ("telegram_delivery", true),
        EngineSettings => ("engine_settings", false),
        EngineCli => ("engine_cli", true),
        // A previous tool may have had effects; never invite blind replay.
        EngineIncomplete => ("engine_incomplete", false),
        EngineToolInput => ("engine_tool_input", false),
        // The provider refused this request as it is; repeating it unchanged gets the same answer.
        EngineRequestRejected => ("engine_request_rejected", false),
        EngineBackend => ("engine_backend", true),
        EngineRateLimit => ("engine_rate_limit", true),
        EngineQuota => ("engine_quota", false),
        // The user may retry after changing the request, but automatically
        // replaying the same turn would only trigger the same policy decision.
        EngineContentPolicy => ("engine_content_policy", false),
        // Re-running the same long task as-is just times out again; not auto-retryable.
        EngineTimeout => ("engine_timeout", false),
        // Transient: the same call succeeds once the in-flight background work ends.
        EngineBusy => ("engine_busy", true),
        // Another writer (often an external app) owns the thread; retrying the
        // same call just fails again until a human frees it or resets the thread.
        EngineThreadLocked => ("engine_thread_locked", false),
        FileWorkflow => ("file_workflow", false),
        WorkflowState => ("workflow_state", false),
        SessionState => ("session_state", false),
        Unknown => ("unknown", true),
    };
    BusErrorSemantics { code, retryable }
}
