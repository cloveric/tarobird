//! Files of an answer: which one is sent once, how it is sent, and what is
//! recorded and said about it.
use std::collections::HashSet;

use bytes::Bytes;
use tb_core_api::{MediaKind, SendInput};
use tb_engine_api::Locale;
use tb_engine_kit::env::Env;
use tb_js::path::{basename, extname, resolve};
use tb_js::string::trim;
use tb_js::{JsError, Res, fs, obj};
use tb_locale::host_t;
use tb_media::delivery_preflight::{
    CoreDeliveryPreflightInput, CoreFileRejectReason, CoreSendArtifact, CoreSendPathKind, RejectedFile, ResolvedCoreDeliveryRoots, canonical_path_key,
    group_delivery_folders, preflight_core_delivery_path, resolve_core_delivery_roots,
};
use tb_media::message_normalizer::stable_core_numeric_id;
use tb_runtime::timeline_events::append_timeline_event_best_effort;
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};

use super::images::UploadedImage;
use super::{Delivery, chat_type, object};

const MIB: u64 = 1024 * 1024;
/// Feishu's limits. The App's own limit is higher (`MAX_FILE_BYTES`), but the
/// texts of the original name these in every channel.
pub(super) const CORE_FILE_UPLOAD_MAX_BYTES: u64 = 26 * MIB;
pub(super) const CORE_BATCH_UPLOAD_MAX_BYTES: u64 = 120 * MIB;

pub(super) struct Rejection<'a> {
    pub path: &'a str,
    pub real_path: Option<&'a str>,
    pub reason: CoreFileRejectReason,
    pub detail: Option<String>,
    pub kind: CoreSendPathKind,
}

pub(super) fn media_kind(kind: CoreSendPathKind) -> MediaKind {
    match kind {
        CoreSendPathKind::File => MediaKind::File,
        CoreSendPathKind::Image => MediaKind::Image,
        CoreSendPathKind::Audio => MediaKind::Audio,
        CoreSendPathKind::Video => MediaKind::Video,
    }
}

/// Models still occasionally emit send.file or `[send-file:]` for videos, so
/// repair that unambiguous mismatch at the final delivery boundary.
pub(super) fn effective_core_send_path_kind(kind: CoreSendPathKind, path: &str) -> CoreSendPathKind {
    if kind == CoreSendPathKind::File && extname(path).to_lowercase() == ".mp4" { CoreSendPathKind::Video } else { kind }
}

/// `false`: this answer sends the same file already.
pub(super) async fn claim_core_artifact_path(claimed: &mut HashSet<String>, path: &str) -> bool {
    let trimmed = trim(path);
    if trimmed.is_empty() {
        return true;
    }
    let real = async {
        let real = fs::realpath(trimmed).await?;
        let stat = fs::stat(&real).await?;
        // dev + inode identifies the actual file across symlink, hard-link, and
        // case aliases. Fall back to canonical realpath where inode is unavailable.
        Ok::<_, JsError>(if stat.ino > 0 { format!("inode:{}:{}", stat.dev, stat.ino) } else { format!("path:{}", canonical_path_key(&real)) })
    };
    // Preflight reports missing/unreadable paths later. A stable path key still
    // prevents duplicate error notices for identical unresolved directives.
    let key = real.await.unwrap_or_else(|_| format!("path:{}", canonical_path_key(&resolve(&[trimmed]))));
    claimed.insert(key)
}

pub(super) fn reject_reason_from_error(error: &JsError) -> CoreFileRejectReason {
    match error.code() {
        Some("ENOENT") => CoreFileRejectReason::NotFound,
        Some("EACCES" | "EPERM") => CoreFileRejectReason::PermissionDenied,
        _ => CoreFileRejectReason::ReadError,
    }
}

/// Names the exact failure (which file, why) so the operator and the agent can
/// self-correct — a generic "read failed" hides not-found vs oversize vs a
/// platform rejection and sends the operator to the logs for every incident.
pub(super) fn render_core_file_delivery_error(
    reason: CoreFileRejectReason,
    locale: Locale,
    workspace_root: Option<&str>,
    name: Option<&str>,
    file_bytes: Option<u64>,
) -> String {
    let size_mb = || file_bytes.map_or_else(|| "?".to_owned(), |bytes| bytes.div_ceil(MIB).to_string());
    match reason {
        CoreFileRejectReason::OutsideWorkspace => {
            let dir = workspace_root.map_or_else(|| host_t!(locale, "当前工作区"), str::to_owned);
            host_t!(
                locale,
                "文件未发送：路径不在允许的目录内。请复制到 {0}，或在 Bot 设置 → 权限与批准中选择“完全访问”。完全访问默认允许外部路径；若仍被限制，请检查该 Bot 的 bot.env 是否显式设置了 TAROBOT_ALLOW_ANY_FILE_PATH=0。",
                dir
            )
        }
        CoreFileRejectReason::CredentialsFile => match name {
            Some(name) => host_t!(
                locale,
                "拒绝发送凭据类文件（{0}）：.env* / *.pem / *.key / id_rsa / id_ed25519 这类文件永远不会被发送——即使它在工作区内，也不受 TAROBOT_ALLOW_ANY_FILE_PATH=1 影响。如确需分享，请只把不涉密的内容单独写入普通文件。",
                name
            ),
            None => host_t!(
                locale,
                "拒绝发送凭据类文件：.env* / *.pem / *.key / id_rsa / id_ed25519 这类文件永远不会被发送——即使它在工作区内，也不受 TAROBOT_ALLOW_ANY_FILE_PATH=1 影响。如确需分享，请只把不涉密的内容单独写入普通文件。"
            ),
        },
        CoreFileRejectReason::NotFound => match name {
            Some(name) => host_t!(locale, "文件未发送：指定路径下的文件不存在（{0}）。请核对文件路径后重试。", name),
            None => host_t!(locale, "文件未发送：指定路径下的文件不存在。请核对文件路径后重试。"),
        },
        CoreFileRejectReason::PermissionDenied => match name {
            Some(name) => host_t!(locale, "文件未发送：没有读取权限（{0}）。", name),
            None => host_t!(locale, "文件未发送：没有读取权限。"),
        },
        CoreFileRejectReason::TooLarge => {
            let name = name.map_or_else(|| host_t!(locale, "该文件"), str::to_owned);
            host_t!(
                locale,
                "文件未发送：{0} 有 {1}MB，超过当前接口实测安全上限 {2}MB。请拆分成多个小包或进一步压缩后重发。",
                name,
                size_mb(),
                CORE_FILE_UPLOAD_MAX_BYTES / MIB
            )
        }
        CoreFileRejectReason::BatchTooLarge => {
            host_t!(locale, "文件未发送：本批次合计 {0}MB，超过 {1}MB 总量上限。请拆成多个批次后重发。", size_mb(), CORE_BATCH_UPLOAD_MAX_BYTES / MIB)
        }
        CoreFileRejectReason::UploadFailed => match name {
            Some(name) => host_t!(locale, "文件未发送：上传失败（{0}），详细原因已记录到日志。", name),
            None => host_t!(locale, "文件未发送：上传失败，详细原因已记录到日志。"),
        },
        CoreFileRejectReason::DeliveryUncertain => {
            host_t!(locale, "图片卡片的送达状态无法确认。为避免重复发送，未自动重试；如果没有收到，请让我重发。")
        }
        CoreFileRejectReason::ReadError => host_t!(locale, "文件未发送：读取文件失败，详细原因已记录到日志。"),
    }
}

impl Delivery<'_> {
    pub(super) async fn roots(&self) -> ResolvedCoreDeliveryRoots {
        let input = self.input;
        let folders = input.channel.group_workspaces(&input.chat_id).await;
        let roots = CoreDeliveryPreflightInput {
            state_dir: Some(input.state_dir.clone()),
            request_output_dir: input.request_output_dir.clone(),
            workspace_override: input.workspace_override.clone(),
            group_workspaces: group_delivery_folders(Some(folders), input.workspace_override.as_deref()),
            explicit_allowed_roots: Vec::new(),
        };
        resolve_core_delivery_roots(&roots, &Env::current()).await
    }

    fn file_event(&self, kind: TimelineEventType) -> TimelineEvent {
        let input = self.input;
        let conversation_key = input.conversation_key.clone().unwrap_or_else(|| format!("lark:{}", input.chat_id));
        TimelineEvent {
            channel: Some(TimelineChannel::Gateway),
            chat_id: Some(input.bridge_chat_id.unwrap_or_else(|| stable_core_numeric_id(&conversation_key))),
            user_id: input.bridge_user_id,
            conversation_key: Some(conversation_key),
            ..TimelineEvent::new(kind)
        }
    }

    pub(super) async fn accepted(&self, file_name: &str, bytes: usize, kind: CoreSendPathKind, fallback_from: Option<CoreSendPathKind>) {
        let input = self.input;
        let metadata = obj! {
            "fileName": file_name,
            "bytes": bytes,
            "kind": kind.as_str(),
            "via": "post-turn",
            "fallbackFrom" ?: fallback_from.map(CoreSendPathKind::as_str),
            "larkChatId": input.chat_id.as_str(),
            "larkMessageId" ?: self.message_id(),
            "bridgeChatType" ?: chat_type(input.group),
        };
        let event = TimelineEvent { outcome: Some("accepted".to_owned()), metadata: object(metadata), ..self.file_event(TimelineEventType::FileAccepted) };
        append_timeline_event_best_effort(&input.state_dir, event, "Lark file delivery timeline event").await;
    }

    pub(super) async fn rejected(&self, rejection: Rejection<'_>) {
        let input = self.input;
        let metadata = obj! {
            "path": rejection.path,
            "reason": rejection.reason.as_str(),
            "kind": rejection.kind.as_str(),
            "via": "post-turn",
            "larkChatId": input.chat_id.as_str(),
            "larkMessageId" ?: self.message_id(),
            "realPath" ?: rejection.real_path.filter(|path| !path.is_empty()),
            "detail" ?: rejection.detail.filter(|detail| !detail.is_empty()),
            "bridgeChatType" ?: chat_type(input.group),
        };
        let event = TimelineEvent {
            outcome: Some("rejected".to_owned()),
            detail: Some(rejection.reason.as_str().to_owned()),
            metadata: object(metadata),
            ..self.file_event(TimelineEventType::FileRejected)
        };
        append_timeline_event_best_effort(&input.state_dir, event, "Lark file delivery rejection timeline event").await;
    }

    /// Records a file that the local checks refused and returns the notice.
    pub(super) async fn refused(&self, path: &str, kind: CoreSendPathKind, refused: RejectedFile) -> String {
        let RejectedFile { reason, real_path, detail, file_bytes, workspace_root } = refused;
        self.rejected(Rejection { path, real_path: real_path.as_deref(), reason, detail, kind }).await;
        render_core_file_delivery_error(reason, self.locale, workspace_root.as_deref(), Some(basename(path)), file_bytes)
    }

    /// Reads a checked file, or records and reports why it cannot be read.
    pub(super) async fn read(&self, path: &str, real_path: &str, kind: CoreSendPathKind) -> Res<Option<Bytes>> {
        match fs::read(real_path).await {
            Ok(body) => Ok(Some(Bytes::from(body))),
            Err(error) => {
                let (reason, detail) = (reject_reason_from_error(&error), Some(error.message().to_owned()));
                self.rejected(Rejection { path, real_path: Some(real_path), reason, detail, kind }).await;
                self.notice(render_core_file_delivery_error(reason, self.locale, None, Some(basename(real_path)), None)).await?;
                Ok(None)
            }
        }
    }

    /// `sendCorePath`
    pub(super) async fn send_path(&self, artifact: &CoreSendArtifact) -> Res<bool> {
        let path = artifact.path.as_str();
        let kind = effective_core_send_path_kind(artifact.kind, path);
        let file = match preflight_core_delivery_path(path, &self.roots().await).await {
            Ok(file) => file,
            Err(refused) => {
                let text = self.refused(path, kind, refused).await;
                self.notice(text).await?;
                return Ok(false);
            }
        };
        let real_path = file.real_path.as_str();
        let Some(source) = self.read(path, real_path, kind).await? else { return Ok(false) };
        if kind == CoreSendPathKind::Image {
            // A picture with a title is one card with both, so that a titled
            // series stays legible.
            if let Some(caption) = artifact.caption.as_deref().filter(|caption| !caption.is_empty())
                && let Some(key) = self.upload_image(&source).await
            {
                let image = UploadedImage { path, real_path, caption: Some(caption), key, bytes: source.len(), body: Some(source) };
                return Ok(self.send_image_card(&[image]).await);
            }
            return Ok(self.send_bare_image(source, path, real_path).await);
        }
        let (bytes, file_name) = (source.len(), basename(real_path));
        // The App supports mixed blocks in one message. The caption stays with
        // the attachment.
        let message = SendInput::Media { kind: media_kind(kind), source, file_name: Some(file_name.to_owned()), caption: artifact.caption.clone() };
        if let Err(error) = self.send(message).await {
            // The payload was read fine: the App rejected the upload, so report
            // "upload-failed" (with the file's name), not "read failed".
            let (reason, detail) = (CoreFileRejectReason::UploadFailed, Some(error.message().to_owned()));
            self.rejected(Rejection { path, real_path: Some(real_path), reason, detail, kind }).await;
            self.notice(render_core_file_delivery_error(reason, self.locale, None, Some(file_name), None)).await?;
            return Ok(false);
        }
        self.accepted(file_name, bytes, kind, None).await;
        Ok(true)
    }
}
