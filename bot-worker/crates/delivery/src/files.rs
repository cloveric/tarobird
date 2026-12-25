//! `src/core/files.ts`: files that come with a message.
//!
//! The App reads archives itself, so the archive summary with its card is left
//! out; `/continue` for summaries of an earlier version still works.
use std::collections::HashSet;

use tb_core_api::Channel;
use tb_engine_api::Locale;
use tb_engine_kit::env::Env;
use tb_js::json::number_text;
use tb_js::path::{basename, extname, join};
use tb_js::string::{head16, to_fixed, trim};
use tb_js::time::now_ms;
use tb_js::{JsError, Res, fs, number, re};
use tb_media::artifact_paths::{ArtifactKind, inbound_artifact_roots, workspace_artifact_root};
use tb_media::image_media::{detect_image_media_type, normalize_image_file_name};
use tb_media::message_normalizer::{AttachmentKind, NormalizedAttachment, NormalizedBridgeMessage};
use tb_protocol::index::MAX_FILE_BYTES;
use tb_state::file_workflow::{ArchiveContinueInput, FileWorkflowResult, prepare_archive_continue_workflow};

#[derive(Clone, Debug)]
pub struct DownloadedCoreAttachment {
    pub attachment: NormalizedAttachment,
    pub local_path: String,
}

pub const ATTACHMENT_TOO_LARGE_ERROR: &str = "LarkAttachmentTooLargeError";

/// The details of an attachment that is refused before or after its download.
/// It carries the numbers so that the user is told WHICH file and HOW big
/// instead of a generic prepare failure.
#[derive(Clone, Debug, PartialEq)]
pub struct AttachmentTooLarge {
    pub attachment_kind: AttachmentKind,
    pub attachment_bytes: f64,
    pub limit_bytes: f64,
    pub attachment_name: Option<String>,
}

pub fn attachment_too_large_error(details: AttachmentTooLarge) -> JsError {
    let name = details.attachment_name.as_deref().filter(|name| !name.is_empty()).map(|name| format!(" {name}")).unwrap_or_default();
    let message = format!(
        "Lark attachment is too large to download: {}{name} is {}, over the {} inbound limit",
        details.attachment_kind.as_str(),
        format_core_file_size(details.attachment_bytes),
        format_core_file_size(details.limit_bytes),
    );
    JsError::class(&[ATTACHMENT_TOO_LARGE_ERROR], message).with_data(details)
}

/// `isCoreAttachmentTooLargeError`, returning the details.
pub fn attachment_too_large(error: &JsError) -> Option<&AttachmentTooLarge> {
    error.data().filter(|_| error.is(ATTACHMENT_TOO_LARGE_ERROR))
}

pub fn format_core_file_size(bytes: f64) -> String {
    const KIB: f64 = 1024.0;
    let round = |value: f64| number_text(number::round(value));
    if bytes >= KIB * KIB * KIB {
        format!("{} GB", to_fixed(bytes / (KIB * KIB * KIB), 1))
    } else if bytes >= KIB * KIB {
        format!("{} MB", round(bytes / (KIB * KIB)))
    } else if bytes >= KIB {
        format!("{} KB", round(bytes / KIB))
    } else {
        format!("{} B", number_text(bytes))
    }
}

/// Refuse an oversize inbound attachment. Called twice: once with the
/// advertised size (no download at all) and once with the length of the body
/// (the backstop when no size was advertised).
pub fn assert_core_attachment_downloadable(attachment: &NormalizedAttachment, bytes: Option<f64>) -> Res {
    match bytes.filter(|bytes| *bytes > MAX_FILE_BYTES as f64) {
        Some(bytes) => Err(attachment_too_large_error(AttachmentTooLarge {
            attachment_kind: attachment.kind,
            attachment_bytes: bytes,
            limit_bytes: MAX_FILE_BYTES as f64,
            attachment_name: attachment.file_name.clone(),
        })),
        None => Ok(()),
    }
}

pub struct FileWorkflow<'a> {
    pub state_dir: &'a str,
    pub normalized: &'a NormalizedBridgeMessage,
    pub command_text: &'a str,
    pub locale: Option<Locale>,
    pub downloaded_attachments: &'a [DownloadedCoreAttachment],
}

/// App turns already have the original files and caption. Only the text-only
/// continuation is kept, for cards created before the upgrade.
pub async fn prepare_core_file_workflow(input: FileWorkflow<'_>) -> Res<Option<FileWorkflowResult>> {
    if !input.downloaded_attachments.is_empty() {
        return Ok(None);
    }
    prepare_archive_continue_workflow(ArchiveContinueInput {
        state_dir: input.state_dir,
        chat_id: input.normalized.bridge_chat_id,
        text: input.command_text,
        locale: input.locale.map(Locale::as_str),
        reply_message_id: None,
    })
    .await
}

pub struct DownloadAttachments<'a> {
    pub channel: &'a Channel,
    pub state_dir: &'a str,
    pub message_id: &'a str,
    pub attachments: &'a [NormalizedAttachment],
}

pub async fn download_core_attachments(input: DownloadAttachments<'_>) -> Res<Vec<DownloadedCoreAttachment>> {
    if input.attachments.is_empty() {
        return Ok(Vec::new());
    }
    let dir = join(&[&workspace_artifact_root(input.state_dir, ArtifactKind::Input), &safe_segment(input.message_id), "input"]);
    fs::mkdir_all(&dir, None).await?;
    let (mut files, mut used_names) = (Vec::new(), HashSet::new());
    for (index, attachment) in input.attachments.iter().enumerate() {
        // Never spend a download (and a full in-memory buffer) on a file that
        // is refused anyway.
        let advertised = attachment.file_size.filter(|size| size.is_finite() && *size >= 0.0);
        assert_core_attachment_downloadable(attachment, advertised)?;
        let carrier = attachment.source_message_id.as_deref().unwrap_or(input.message_id);
        let body = match input.channel.download_message_resource(carrier, &attachment.file_key).await {
            Ok(body) => body,
            Err(error) if attachment_too_large(&error).is_some() => return Err(error),
            // Name the failure so that it classifies as file-workflow and the
            // user is told to try a different/smaller file.
            Err(error) => {
                let name = attachment.file_name.as_deref().filter(|name| !name.is_empty()).map(|name| format!(" {name}")).unwrap_or_default();
                return Err(JsError::new(format!("Lark attachment download failed for {}{name}: {}", attachment.kind.as_str(), error.message())));
            }
        };
        // Refuse before it is persisted and handed downstream.
        assert_core_attachment_downloadable(attachment, Some(body.len() as f64))?;
        let image = attachment.kind == AttachmentKind::Image;
        let detected = if image { detect_image_media_type(&body) } else { None };
        let fallback_name = attachment.file_name.clone().unwrap_or_else(|| {
            let extension = if image && detected.is_none() { ".bin" } else { default_extension(attachment.kind) };
            format!("{}-{}{extension}", attachment.kind.as_str(), index + 1)
        });
        let file_name = match detected {
            Some(media_type) => normalize_image_file_name(&fallback_name, media_type),
            None if image => neutralize_unknown_image_file_name(&fallback_name),
            None => fallback_name,
        };
        // A merged attachment burst downloads several messages' files into ONE
        // directory — same-named files (e.g. two cameras' IMG_001.jpg) would
        // silently overwrite each other. Suffix duplicates instead.
        let mut safe_name = safe_file_name(&file_name);
        if used_names.contains(&safe_name) {
            let extension = extname(&safe_name);
            let stem = &safe_name[..safe_name.len() - extension.len()];
            let free = (2..).map(|counter: usize| format!("{stem}-{counter}{extension}")).find(|name| !used_names.contains(name));
            safe_name = free.unwrap_or_default();
        }
        used_names.insert(safe_name.clone());
        let local_path = join(&[&dir, &safe_name]);
        fs::write(&local_path, &body, None, fs::Flag::Replace).await?;
        files.push(DownloadedCoreAttachment { attachment: attachment.clone(), local_path });
    }
    Ok(files)
}

/// Inbound attachments used to be deleted the moment their turn finished, which
/// broke the operator's actual usage: send a file, let the bot handle it, then
/// refer back to it a turn later ("用刚才那个文件…") — the recorded path was
/// already gone. Downloads now live for a retention window instead, so
/// cross-turn references keep working, and expired ones are swept here.
/// `retention_days` 0 restores the old delete-immediately behaviour.
pub const DEFAULT_CORE_INBOUND_RETENTION_DAYS: f64 = 3.0;

pub fn core_inbound_retention_days(env: &Env) -> f64 {
    let raw = env.get("TAROBOT_INBOUND_FILE_RETENTION_DAYS").or_else(|| env.get("LARK_INBOUND_FILE_RETENTION_DAYS"));
    // `Number.parseFloat`: the number at the start, whatever follows it.
    let number = raw.and_then(|raw| re!(r"^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?").exec(trim(raw)).and_then(|found| found.at(0).parse::<f64>().ok()));
    number.filter(|days| days.is_finite() && *days >= 0.0).unwrap_or(DEFAULT_CORE_INBOUND_RETENTION_DAYS)
}

pub async fn cleanup_core_message_artifacts(state_dir: &str, message_id: &str, retention_days: f64) -> Res {
    for root in inbound_artifact_roots(state_dir) {
        if retention_days <= 0.0 {
            fs::rm_all_retry(join(&[&root, &safe_segment(message_id)]), 5, 20).await?;
        } else {
            prune_core_inbound_file_dirs(&root, retention_days).await;
        }
    }
    Ok(())
}

/// Best-effort sweep of expired attachment `<message_id>/` dirs, run at each
/// turn end (same self-maintaining pattern as pruneCloudAsrJobDirs). Never
/// fails: an undeletable dir must not fail the turn that triggered the sweep.
pub async fn prune_core_inbound_file_dirs(root_dir: &str, retention_days: f64) -> usize {
    let cutoff = now_ms() as f64 - retention_days * 24.0 * 60.0 * 60_000.0;
    let mut pruned = 0;
    // No downloads yet, or an unreadable root — nothing to sweep.
    for entry in fs::read_dir(root_dir).await.unwrap_or_default() {
        if !entry.is_dir {
            continue;
        }
        let expired = fs::stat(&entry.path).await.is_ok_and(|stat| stat.mtime_ms < cutoff);
        // One undeletable dir must never block the rest.
        if expired && fs::rm_all_retry(&entry.path, 3, 20).await.is_ok() {
            pruned += 1;
        }
    }
    pruned
}

pub fn safe_segment(value: &str) -> String {
    let cleaned = re!(r"[^A-Za-z0-9._-]+").replace_all(value, "_");
    let cleaned = head16(&cleaned, 80);
    // Neutralize "." / ".." (and all-dot names): the char class above keeps dots,
    // so without this a segment of ".." would escape the intended directory when
    // it is joined. This is the filesystem-egress sandbox primitive — keep it tight.
    if cleaned.bytes().all(|byte| byte == b'.') { "message".to_owned() } else { cleaned.to_owned() }
}

fn safe_file_name(value: &str) -> String {
    // A name taken from a download link keeps its query ("clip.mp4?sign=…&t=…").
    // The query is never part of the file name, so drop it before sanitising.
    let unqueried = re!(r"^(.*\.[A-Za-z0-9]{1,8})\?[^?]*=.*$", "s").replace(value, "$1");
    // Windows refuses <>:"|?* and control characters in a name, a trailing dot
    // or space, and device names (CON, NUL, COM1…). One such character used to
    // fail the whole turn with ENOENT on a Windows Host (#842).
    let base = re!(r#"[/\\:<>"|?*\u0000-\u001f]"#).replace_all(basename(&unqueried), "_");
    let mut base = base.trim_end_matches(['.', ' ']).to_owned();
    if re!(r"^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\..*)?$", "i").test(&base) {
        base.insert(0, '_');
    }
    // An all-dot name has lost its dots above, so a file name of ".."/"." can't
    // traverse out of input/.
    if base.is_empty() { "attachment".to_owned() } else { base }
}

fn default_extension(kind: AttachmentKind) -> &'static str {
    match kind {
        AttachmentKind::Image => ".png",
        AttachmentKind::Audio => ".ogg",
        AttachmentKind::Video => ".mp4",
        AttachmentKind::File => ".bin",
    }
}

fn neutralize_unknown_image_file_name(file_name: &str) -> String {
    let extension = extname(file_name);
    if !re!(r"^\.(?:png|jpe?g|webp|gif)$", "i").test(extension) {
        return file_name.to_owned();
    }
    let stem = &file_name[..file_name.len() - extension.len()];
    format!("{}.bin", if stem.is_empty() { "image" } else { stem })
}
