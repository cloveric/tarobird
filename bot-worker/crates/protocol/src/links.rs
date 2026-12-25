//! `src/client-protocol/links.ts`
use tb_js::string::len16;
use tb_js::{schema, z};
use url::Url;

use crate::as_text;

/// The address as a browser writes it, or `None` unless it is a plain web
/// link: http(s), without credentials, at most 2048 characters.
pub fn normalized_link(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let plain = matches!(url.scheme(), "http" | "https") && url.username().is_empty() && url.password().unwrap_or("").is_empty();
    (plain && len16(raw) <= 2048 && url.as_str().len() <= 2048).then(|| url.into())
}

schema! {
    pub fn link_url_schema() = z::string().max(2048).refine_with(&[], "invalid_link_url", |url| normalized_link(as_text(url)).is_some());
    pub fn link_preview_style_schema() = z::choice(["card", "inline"]);
    pub fn link_preview_schema() = z::object([
        ("url", link_url_schema()),
        ("status", z::choice(["ready", "unavailable"])),
        ("title", z::string().max(300)),
        ("siteName", z::string().max(100)),
        ("description", z::string().max(500).optional()),
        ("imageAttachmentId", z::string().regex(r"^[A-Za-z0-9_-]{1,128}$", "").optional()),
    ]);
}
