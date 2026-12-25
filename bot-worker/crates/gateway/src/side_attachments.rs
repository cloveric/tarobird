//! `src/core/side-attachments.ts`
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::pin::Pin;
use std::rc::Rc;

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use tb_engine_api::SideAttachment;
use tb_js::fs::{io_error, mkdir_all, read_dir, rm_all, rm_all_retry, stat};
use tb_js::hash::Sha256Stream;
use tb_js::path::join;
use tb_js::promise::LocalFuture;
use tb_js::string::{head16, len16};
use tb_js::{AbortSignal, Res, blocking, re, time};
use tokio::sync::mpsc;

use crate::side_sessions::{SIDE_SESSION_ERROR, SideAttachmentRef, side_session_error};
use tb_media::image_media::{SupportedImageMediaType, detect_image_media_type};

/// Characters of attachment text inlined into one side question.
pub const SIDE_INLINE_TEXT_LIMIT: usize = 100_000;
const TEXT_PROBE_BYTES: u64 = SIDE_INLINE_TEXT_LIMIT as u64 * 4 + 4;
const NAME_CHARS: usize = 120;
const NAME_BYTES: usize = 180;

pub type ByteStream = Pin<Box<dyn Stream<Item = Res<Bytes>>>>;
/// The bytes of one Hub attachment.
pub type SideAttachmentDownload = Rc<dyn Fn(String, AbortSignal) -> LocalFuture<'static, Res<ByteStream>>>;

fn is_side_directory(name: &str) -> bool {
    re!("^side_[A-Za-z0-9]+$", "").test(name)
}

/// Keeps the tail (extension) on whole code points. A split surrogate pair makes
/// Codex drop the whole JSON-RPC request, and many filesystems cap a name at 255
/// UTF-8 bytes; the byte bound leaves room for the index prefix and `.part`.
fn file_name(index: usize, name: &str) -> String {
    let clean = re!(r"[\\/:\x00-\x1f\x7f]+", "").replace_all(name, "_");
    let mut start = clean.len();
    for (at, _) in clean.char_indices().rev().take(NAME_CHARS) {
        if clean.len() - at > NAME_BYTES {
            break;
        }
        start = at;
    }
    let leaf = &clean[start..];
    let leaf = if leaf.bytes().all(|byte| byte == b'.') { "attachment" } else { leaf };
    format!("{}-{leaf}", index + 1)
}

/// UTF-8 text without NUL bytes; a prefix may end inside a character.
fn decode_text(bytes: &[u8], prefix: bool) -> Option<String> {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if prefix && error.error_len().is_none() => std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?,
        Err(_) => return None,
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.contains('\0') {
        return None;
    }
    let control = text.bytes().filter(|byte| matches!(byte, 0x01..=0x08 | 0x0e..=0x1a | 0x1c..=0x1f)).count();
    (control as f64 <= (len16(text) as f64 / 100.0).max(8.0)).then(|| text.to_owned())
}

/// What a verified copy holds.
struct Copied {
    /// The media type by content.
    image: Option<&'static str>,
    text: Option<String>,
    /// The text is not the whole file.
    cut: bool,
}

/// Writes, verifies and classifies one copy. `Ok(None)`: the bytes could not
/// be written or are not those the Hub announced. Runs on a blocking thread.
/// `None` ends the chunks; without it the download has failed and even
/// complete bytes are no copy.
fn store(
    mut output: File,
    temporary: &str,
    file: &str,
    reference: &SideAttachmentRef,
    mut chunks: mpsc::Receiver<Option<Bytes>>,
) -> std::io::Result<Option<Copied>> {
    let mut hash = Sha256Stream::default();
    let mut size = 0;
    loop {
        let chunk = match chunks.blocking_recv() {
            Some(Some(chunk)) => chunk,
            Some(None) => break,
            None => return Ok(None),
        };
        hash.update(&chunk);
        if output.write_all(&chunk).is_err() {
            return Ok(None);
        }
        size += chunk.len() as u64;
    }
    drop(output);
    // Verify both the received stream and the bytes the engine will read.
    if size != reference.size || hash.hex() != reference.sha256 || digest(temporary)? != (reference.size, reference.sha256.clone()) {
        return Ok(None);
    }
    std::fs::rename(temporary, file)?;
    let mut head = Vec::new();
    File::open(file)?.take(size.min(TEXT_PROBE_BYTES)).read_to_end(&mut head)?;
    // Content decides the delivery; a declared MIME type is only a hint.
    let image = detect_image_media_type(&head[..head.len().min(12)]).map(SupportedImageMediaType::as_str);
    let cut = (head.len() as u64) < size;
    let text = if image.is_some() { None } else { decode_text(&head, cut) };
    Ok(Some(Copied { image, text, cut }))
}

fn digest(file: &str) -> std::io::Result<(u64, String)> {
    let (mut input, mut hash, mut size) = (File::open(file)?, Sha256Stream::default(), 0);
    let mut buffer = vec![0; 256 * 1024];
    loop {
        match input.read(&mut buffer) {
            Ok(0) => return Ok((size, hash.hex())),
            Ok(count) => {
                hash.update(&buffer[..count]);
                size += count as u64;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn create(path: &str) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Where the copies of one question go.
pub struct MaterializeInput {
    pub directory: String,
    pub refs: Vec<SideAttachmentRef>,
    pub download: SideAttachmentDownload,
    pub signal: AbortSignal,
}

/// Writes host-verified private copies of Hub-authorized uploads. The caller
/// supplies the download; ids, sizes and hashes come only from the Hub.
pub async fn materialize_side_attachments(input: MaterializeInput) -> Res<Vec<SideAttachment>> {
    let MaterializeInput { directory, refs, download, signal } = input;
    mkdir_all(&directory, Some(0o700)).await?;
    let mut files = Vec::new();
    let mut budget = SIDE_INLINE_TEXT_LIMIT;
    for (index, reference) in refs.into_iter().enumerate() {
        signal.throw_if_aborted()?;
        let path = join(&[&directory, &file_name(index, &reference.name)]);
        let copied = match copy(&path, &reference, &download, &signal).await? {
            Ok(copied) => copied,
            Err(error) => {
                signal.throw_if_aborted()?;
                return Err(if error.is(SIDE_SESSION_ERROR) { error } else { side_session_error("attachment_unavailable") });
            }
        };
        let SideAttachmentRef { id, name, mime, size, .. } = reference;
        let base = SideAttachment { attachment_id: id, path, name, mime, size, kind: "binary", text: None, partial: false };
        files.push(match copied {
            Copied { image: Some(image), .. } => SideAttachment { mime: image.to_owned(), kind: "image", ..base },
            Copied { text: Some(decoded), cut, .. } => {
                let text = head16(&decoded, budget).to_owned();
                budget -= len16(&text);
                SideAttachment { kind: "text", partial: text.len() < decoded.len() || cut, text: Some(text), ..base }
            }
            _ => base,
        });
    }
    Ok(files)
}

/// The outer error is one of this computer, the inner one of the download.
/// Neither leaves an unfinished copy behind once the file was created.
async fn copy(path: &str, reference: &SideAttachmentRef, download: &SideAttachmentDownload, signal: &AbortSignal) -> Res<Res<Copied>> {
    let temporary = format!("{path}.part");
    let output = {
        let temporary = temporary.clone();
        blocking(move || create(&temporary)).await?
    }
    .map_err(|error| io_error(&error, "open", Some(temporary.as_ref())))?;
    let (sender, chunks) = mpsc::channel(8);
    // Hashing and writing up to 64 MiB stay off the event loop; the bounded
    // channel holds the download back when the disk is slower.
    let writer = {
        let (temporary, file, reference) = (temporary.clone(), path.to_owned(), reference.clone());
        blocking(move || store(output, &temporary, &file, &reference, chunks))
    };
    let receive = async move {
        let received = signal.race(async {
            let mut body = download(reference.id.clone(), signal.clone()).await?;
            let mut size = 0;
            while let Some(chunk) = body.next().await {
                let chunk = chunk?;
                size += chunk.len() as u64;
                if size > reference.size {
                    return Err(side_session_error("attachment_unavailable"));
                }
                if sender.send(Some(chunk)).await.is_err() {
                    // The writer could not go on.
                    return Ok(());
                }
            }
            let _ = sender.send(None).await;
            Ok(())
        });
        received.await
    };
    let (received, stored) = tokio::join!(receive, writer);
    let result = match received {
        Err(error) => Err(error),
        Ok(()) => match stored?.map_err(|error| io_error(&error, "", None))? {
            Some(copied) => Ok(copied),
            None => Err(side_session_error("attachment_unavailable")),
        },
    };
    if result.is_err() {
        rm_all(&temporary).await?;
    }
    Ok(result)
}

/// Removes one handle's copies, or one request's. Never touches Hub attachment
/// storage.
pub async fn release_side_attachments(root: &str, side_id: &str, request_id: Option<&str>) -> Res {
    if !is_side_directory(side_id) || request_id.is_some_and(|id| !re!("^[A-Za-z0-9_-]+$", "").test(id)) {
        return Ok(());
    }
    let mut path = join(&[root, side_id]);
    if let Some(request_id) = request_id {
        path = join(&[&path, request_id]);
    }
    rm_all_retry(path, 3, 20).await
}

/// A worker restart loses every handle; copies older than the hard handle
/// lifetime can no longer belong to a live side conversation.
pub async fn sweep_side_attachments(root: &str, older_than_ms: i64, now: Option<i64>) {
    let now = now.unwrap_or_else(time::now_ms);
    for entry in read_dir(root).await.unwrap_or_default() {
        if !entry.is_dir || !is_side_directory(&entry.name) {
            continue;
        }
        if stat(&entry.path).await.is_ok_and(|info| info.mtime_ms < (now - older_than_ms) as f64) {
            let _ = release_side_attachments(root, &entry.name, None).await;
        }
    }
}
