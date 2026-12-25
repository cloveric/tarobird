//! How the settings of engine programs are written.
use tb_js::re;
use tb_js::string::trim;

/// `value.trim().replace(/^"(.*)"$/, "$1")`
pub(crate) fn unquote(value: &str) -> String {
    re!(r#"^"(.*)"$"#).replace(trim(value), "$1")
}
