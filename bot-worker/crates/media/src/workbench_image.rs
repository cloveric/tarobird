use bytes::Bytes;
use tb_js::{JsError, Res, bail, blocking, path};

use crate::delivery_preflight::{CoreDeliveryPreflightInput, preflight_core_delivery_path, resolve_core_delivery_roots};
use crate::files_io::{open_no_follow, read_file, stat_file};
use tb_engine_kit::env::Env;

const MAX_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct WorkbenchImage {
    pub bytes: Bytes,
    pub mime: &'static str,
    pub name: String,
}

/// Reads an image with the permissions for App artifacts; local paths never
/// cross the Workbench wire. `operator` allows every absolute path. `env` is
/// `Env::current()`.
pub async fn read_workbench_image(file: &str, input: &CoreDeliveryPreflightInput, operator: bool, env: &Env) -> Res<WorkbenchImage> {
    if !path::is_absolute(file) {
        bail!("absolute_image_path_required");
    }
    let mut roots = resolve_core_delivery_roots(input, env).await;
    roots.allow_any_absolute_path |= operator;
    let safe = preflight_core_delivery_path(file, &roots).await.map_err(|rejected| JsError::new(format!("image_{}", rejected.reason.as_str())))?;
    if !(8..=MAX_BYTES).contains(&safe.file_bytes) {
        bail!("workbench_image_size");
    }
    let (real_path, size, identity) = (safe.real_path.clone(), safe.file_bytes, safe.file_identity);
    let bytes = blocking(move || read_unchanged(&real_path, size, &identity)).await?;
    let bytes = bytes.map_err(|(message, code)| match code {
        Some(code) => JsError::new(message).with_code(code),
        None => JsError::new(message),
    })?;
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        bail!("workbench_image_format")
    };
    Ok(WorkbenchImage { bytes: bytes.into(), mime, name: path::basename(&safe.real_path).to_owned() })
}

/// The file that was checked, whole and unchanged. Errors leave the blocking
/// thread as their message and code.
fn read_unchanged(real_path: &str, size: u64, identity: &str) -> Result<Vec<u8>, (String, Option<String>)> {
    let plain = |error: JsError| (error.message().to_owned(), error.code().map(str::to_owned));
    let changed = || ("image_file_changed".to_owned(), None);
    let mut file = open_no_follow(real_path).map_err(|error| plain(error.into()))?;
    let before = stat_file(&file).map_err(plain)?;
    if !before.is_file || before.size != size || before.ino > 0 && identity != format!("inode:{}:{}", before.dev, before.ino) {
        return Err(changed());
    }
    let bytes = read_file(&mut file).map_err(plain)?;
    let after = stat_file(&file).map_err(plain)?;
    if bytes.len() as u64 != before.size || after.mtime_ms != before.mtime_ms || after.size != before.size {
        return Err(changed());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Temp, local};

    #[test]
    fn only_allowed_pictures_leave_the_computer() {
        local(async {
            let temp = Temp::new();
            let picture = temp.write("bot/workspace/图.png", b"\x89PNG\r\n\x1a\nrest");
            let outside = temp.write("outside.webp", b"RIFF\0\0\0\0WEBPrest");
            let (text, short) = (temp.write("bot/workspace/a.png", "just some text"), temp.write("bot/workspace/b.jpg", b"\xff\xd8\xff"));
            let input = CoreDeliveryPreflightInput { state_dir: Some(temp.path("bot")), ..CoreDeliveryPreflightInput::default() };
            let read = async |file: &str, operator| match read_workbench_image(file, &input, operator, &Env::new()).await {
                Ok(image) => format!("{} {} {}", image.name, image.mime, image.bytes.len()),
                Err(error) => error.message().to_owned(),
            };
            assert_eq!(read(&picture, false).await, "图.png image/png 12");
            assert_eq!(read(&outside, false).await, "image_outside-workspace");
            assert_eq!(read(&outside, true).await, "outside.webp image/webp 16");
            assert_eq!(read("图.png", true).await, "absolute_image_path_required");
            assert_eq!(read(&text, false).await, "workbench_image_format");
            assert_eq!(read(&short, false).await, "workbench_image_size");
            assert_eq!(read(&temp.path("bot/workspace/c.png"), true).await, "image_not-found");
        });
    }
}
