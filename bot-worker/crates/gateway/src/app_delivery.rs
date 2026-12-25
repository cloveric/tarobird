//! `src/gateway/app-delivery.ts`, which only passes on what the core has, and
//! the guarded reading of files that the App tools share.
use std::io::Read;

use bytes::Bytes;
use tb_js::fs::{describe_file, io_error, open_no_follow};
use tb_js::hash::sha256_hex;
use tb_js::{AbortSignal, Res};
use tb_protocol::index::MAX_FILE_BYTES;

pub use tb_delivery::app_delivery::{AppDeliveryCache, AppDeliveryReceipt, app_artifact_key, strip_already_delivered_app_artifacts};

/// Hashing and reading may take a second for the largest files; the thread
/// that serves everything else must not wait for that.
async fn blocking<T: Send + 'static>(path: &str, work: impl FnOnce() -> std::io::Result<T> + Send + 'static) -> Res<T> {
    tb_js::blocking(work).await?.map_err(|error| io_error(&error, "read", Some(path.as_ref())))
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileContent {
    pub bytes: Bytes,
    pub sha256: String,
}

/// Reads and hashes the file that passed the preflight as `identity` with
/// `size` bytes. `None` when it is another file by now, or changes while it is
/// read: nothing is sent then.
pub async fn read_unchanged(path: &str, size: u64, identity: &str, signal: Option<&AbortSignal>) -> Res<Option<FileContent>> {
    let opened = path.to_owned();
    let (mut file, before) = blocking(path, move || {
        let file = open_no_follow(&opened)?;
        let stat = describe_file(&file)?;
        Ok((file, stat))
    })
    .await?;
    let replaced = before.ino > 0 && identity != format!("inode:{}:{}", before.dev, before.ino);
    if !before.is_file || before.size != size || before.size > MAX_FILE_BYTES as u64 || replaced {
        return Ok(None);
    }
    if let Some(signal) = signal {
        signal.throw_if_aborted()?;
    }
    blocking(path, move || {
        let mut bytes = Vec::with_capacity(before.size as usize + 1);
        // One byte more than expected is enough to see that the file grew.
        Read::by_ref(&mut file).take(before.size + 1).read_to_end(&mut bytes)?;
        let after = describe_file(&file)?;
        if bytes.len() as u64 != before.size || after.size != before.size || after.mtime_ms != before.mtime_ms {
            return Ok(None);
        }
        let sha256 = sha256_hex(&bytes);
        Ok(Some(FileContent { bytes: bytes.into(), sha256 }))
    })
    .await
}
