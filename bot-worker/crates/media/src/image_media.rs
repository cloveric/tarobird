//! Image types by content.
use std::io::Read;

use tb_js::fs::io_error;
use tb_js::path::extname;
use tb_js::{Res, blocking};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupportedImageMediaType {
    Png,
    Jpeg,
    Webp,
    Gif,
}

use SupportedImageMediaType as Media;

impl SupportedImageMediaType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
        }
    }

    const fn preferred_extension(self) -> &'static str {
        match self {
            Self::Png => ".png",
            Self::Jpeg => ".jpg",
            Self::Webp => ".webp",
            Self::Gif => ".gif",
        }
    }

    fn from_extension(extension: &str) -> Option<Self> {
        match extension.to_lowercase().as_str() {
            ".png" => Some(Self::Png),
            ".jpg" | ".jpeg" => Some(Self::Jpeg),
            ".webp" => Some(Self::Webp),
            ".gif" => Some(Self::Gif),
            _ => None,
        }
    }
}

pub fn detect_image_media_type(bytes: &[u8]) -> Option<Media> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Media::Png)
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some(Media::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(Media::Gif)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some(Media::Webp)
    } else {
        None
    }
}

pub async fn detect_image_media_type_from_file(file_path: &str) -> Res<Option<Media>> {
    let path = file_path.to_owned();
    let read = move || {
        let mut header = Vec::new();
        let file = std::fs::File::open(&path).map_err(|error| ("open", error))?;
        file.take(12).read_to_end(&mut header).map_err(|error| ("read", error))?;
        Ok(header)
    };
    let header = blocking(read).await?;
    header.map(|header| detect_image_media_type(&header)).map_err(|(call, error)| io_error(&error, call, Some(file_path.as_ref())))
}

/// The name with an extension that fits the content.
pub fn normalize_image_file_name(file_name: &str, media_type: Media) -> String {
    let extension = extname(file_name);
    if Media::from_extension(extension) == Some(media_type) {
        return file_name.to_owned();
    }
    // The extension is cut off the end, although `a.png/` does not end in it.
    let stem = tb_js::string::slice16(file_name, 0, Some(tb_js::string::len16(file_name) as isize - tb_js::string::len16(extension) as isize));
    format!("{}{}", if stem.is_empty() { "image" } else { stem }, media_type.preferred_extension())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_known_by_its_first_bytes() {
        let temp = crate::testing::Temp::new();
        let (gif, short) = (temp.write("a.png", b"GIF89a and much more"), temp.write("b.png", b"\x89PN"));
        crate::testing::local(async {
            assert_eq!(detect_image_media_type_from_file(&gif).await.unwrap(), Some(Media::Gif));
            assert_eq!(detect_image_media_type_from_file(&short).await.unwrap(), None);
            assert!(detect_image_media_type_from_file(&temp.path("none")).await.unwrap_err().has_code("ENOENT"));
        });
    }
}
