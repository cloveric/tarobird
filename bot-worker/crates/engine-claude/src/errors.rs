//! `src/codex/claude-errors.ts`
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{JsError, Value, re};

/// CLI-generated API failures can use an assistant envelope. They are not
/// model output: publishing them makes an entirely failed turn look partial.
pub fn claude_assistant_error(frame: &Value) -> Option<String> {
    let error = frame.prop("error").filter(|error| error.truthy());
    if frame.str_prop("type") != Some("assistant")
        || !(error.is_some() || frame.bool_prop("isApiErrorMessage") == Some(true) || frame.bool_prop("is_error") == Some(true))
    {
        return None;
    }
    let text: String = frame
        .prop("message")
        .and_then(|message| message.arr_prop("content"))
        .into_iter()
        .flatten()
        .filter(|item| item.str_prop("type") == Some("text"))
        .filter_map(|item| item.str_prop("text"))
        .collect();
    let text = trim(&text);
    Some(if !text.is_empty() {
        text.to_owned()
    } else if matches!(error.and_then(Value::as_str), Some("authentication_failed" | "authentication_error")) {
        "Claude authentication failed".to_owned()
    } else {
        "Claude reported an API error".to_owned()
    })
}

/// Preserve engine provenance for actionable, transport-neutral errors.
pub fn claude_error(message: impl Into<String>) -> JsError {
    JsError::class(&["ClaudeError"], message)
}

pub fn claude_result_repeats_error(error: Option<&str>, result: Option<&str>) -> bool {
    let Some(error) = error.filter(|error| !error.is_empty()) else { return false };
    let normalize = |text: &str| trim(&re!(r"\s+", "u").replace_all(text, " ")).to_owned();
    result.is_none_or(|result| trim(result).is_empty() || normalize(result) == normalize(error))
}
