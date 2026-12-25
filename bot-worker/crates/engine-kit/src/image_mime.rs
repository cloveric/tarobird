//! `imageMime`: which images an engine takes inline.

/// By an extension in small letters, with its dot.
pub fn image_mime(extension: &str) -> Option<&'static str> {
    Some(match extension {
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".webp" => "image/webp",
        _ => return None,
    })
}
