use tb_js::JsError;

/// `new CronAccessDeniedError(message)`. Test for it with `error.is("CronAccessDeniedError")`.
pub fn cron_access_denied_error(message: Option<&str>) -> JsError {
    JsError::class(&["CronAccessDeniedError"], message.unwrap_or("cron access denied"))
}

pub fn is_cron_access_denied_error(error: &JsError) -> bool {
    error.name() == "CronAccessDeniedError"
}
