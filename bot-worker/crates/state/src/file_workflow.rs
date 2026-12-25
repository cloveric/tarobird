//! Turns attachments into a prompt, and archives into a summary that waits
//! for `/continue`.
use tb_js::hash::uuid;
use tb_js::promise::LocalFuture;
use tb_js::string::{head16, len16, locale_compare, slice16, trim, trim_end};
use tb_js::time::now_iso;
use tb_js::{JsError, Res, fs, path, re};

use crate::file_workflow_store::{ArchiveTarget, FileWorkflowKind, FileWorkflowRecord, FileWorkflowStatus, FileWorkflowStore};
use crate::files::join;
use crate::pdf_text::extract_pdf_text;
use crate::zip_archive::extract_zip_archive;
use tb_locale::host_t;

const MAX_DOCUMENT_TEXT_CHARS: usize = 12_000;
const MAX_TREE_LINES: usize = 40;
const ARCHIVE_CONTINUE_HINT: &str =
    "Reply \"继续分析\" or press Continue Analysis to continue this archive. Bare /continue resumes the latest waiting archive.";
const TARGETED_ARCHIVE_RETRY_HINT: &str =
    "Retry this specific archive from its original summary: press Continue Analysis again there or reply \"继续分析\" to that summary.";
pub const MAX_ARCHIVE_SUMMARY_DELIVERY_CHARS: usize = 3900;
const MAX_ACTIVE_WORKFLOWS_PER_CHAT: usize = 3;
const TOO_MANY: &str = "Too many active file tasks for this chat. Wait for current tasks to finish or use /reset.";

/// `CommandAttachment["kind"]` of `runtime/command-message.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentKind {
    Audio,
    Document,
    Photo,
    Video,
    Voice,
}

/// A file that has arrived. Nothing else of the attachment matters here.
#[derive(Clone, Debug)]
pub struct DownloadedAttachment {
    pub kind: AttachmentKind,
    pub local_path: String,
}

/// Structured archive summary, exposed alongside the plain text so a channel
/// can render a localized card instead of forwarding the English blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveSummaryData {
    pub archive_name: String,
    pub file_count: usize,
    pub key_files: Vec<String>,
    pub top_extensions: Vec<(String, usize)>,
    pub tree_lines: Vec<String>,
}

/// Outcome of preprocessing, so callers never conflate capacity/validation
/// rejections or awaiting-continue archive summaries with a completed engine
/// task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileWorkflowReplyStatus {
    AwaitingContinue,
    Rejected,
    Completed,
}

impl FileWorkflowReplyStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AwaitingContinue => "awaiting_continue",
            Self::Rejected => "rejected",
            Self::Completed => "completed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileWorkflowResult {
    /// Goes to the engine.
    Direct { text: String, files: Vec<String>, workflow_record_id: String, failure_hint: Option<&'static str>, suppress_reply_context: bool },
    /// Goes back to the chat. `archive` is present only for a new summary.
    Reply { text: String, status: FileWorkflowReplyStatus, workflow_record_id: Option<String>, archive: Option<ArchiveSummaryData> },
}

impl FileWorkflowResult {
    fn reply(status: FileWorkflowReplyStatus, text: &str) -> Self {
        Self::Reply { text: text.to_owned(), status, workflow_record_id: None, archive: None }
    }
}

/// `FileWorkflowPreparationError`: carries the id as `workflowRecordId` and
/// the reason as its cause.
fn preparation_error(upload_id: &str, cause: JsError) -> JsError {
    JsError::class(&["FileWorkflowPreparationError"], cause.message()).with("workflowRecordId", upload_id).with_cause(cause)
}

fn classify_attachment(downloaded: &DownloadedAttachment) -> FileWorkflowKind {
    let extension = path::extname(&downloaded.local_path).to_lowercase();
    match extension.as_str() {
        _ if downloaded.kind == AttachmentKind::Photo => FileWorkflowKind::Image,
        ".png" | ".jpg" | ".jpeg" | ".webp" => FileWorkflowKind::Image,
        ".zip" => FileWorkflowKind::Archive,
        _ => FileWorkflowKind::Document,
    }
}

async fn stage_attachment_files(uploads_dir: &str, upload_id: &str, files: &[DownloadedAttachment]) -> Res<Vec<String>> {
    let staged_root = path::join(&[uploads_dir, upload_id, "input"]);
    fs::mkdir_all(&staged_root, None).await?;
    let mut staged = Vec::new();
    for file in files {
        let destination = join(&staged_root, path::basename(&file.local_path));
        fs::copy(&file.local_path, &destination, false).await?;
        staged.push(destination);
    }
    Ok(staged)
}

async fn summarize_document(file_path: &str) -> Res<String> {
    Ok(match path::extname(file_path).to_lowercase().as_str() {
        ".txt" | ".md" => head16(&fs::read_text(file_path).await?, MAX_DOCUMENT_TEXT_CHARS).to_owned(),
        ".pdf" => extract_pdf_text(file_path, MAX_DOCUMENT_TEXT_CHARS).await.unwrap_or_else(|| "[PDF text extraction unavailable for this file]".into()),
        _ => format!("[Unsupported document preview for {}]", path::basename(file_path)),
    })
}

#[derive(Debug, Default, PartialEq)]
struct ContinueCommand {
    extra_instructions: String,
    target_upload_id: Option<String>,
    malformed_target: bool,
    is_slash_command: bool,
}

fn parse_continue_command(text: &str) -> Option<ContinueCommand> {
    let trimmed = trim(text);
    let part = |found: Option<&str>| trim(found.unwrap_or_default()).to_owned();
    if let Some(slash) = re!(r"^\/continue(?:@\w+)?(?:\s+(.*))?$", "i").exec(trimmed) {
        let remainder = part(slash.get(1));
        let command = ContinueCommand { is_slash_command: true, ..ContinueCommand::default() };
        if let Some(targeted) = re!(r"^--upload\s+(\S+)(?:\s+(.*))?$", "i").exec(&remainder) {
            return Some(ContinueCommand { target_upload_id: targeted.get(1).map(str::to_owned), extra_instructions: part(targeted.get(2)), ..command });
        }
        if re!(r"^--upload(?:\s|$)", "i").test(&remainder) {
            return Some(ContinueCommand { malformed_target: true, ..command });
        }
        return Some(ContinueCommand { extra_instructions: remainder, ..command });
    }
    let phrase = re!(r"^(继续分析|分析这个|继续|分析压缩包)(?:[\s:：-]+(.*))?$", "i").exec(trimmed)?;
    Some(ContinueCommand { extra_instructions: part(phrase.get(2)), ..ContinueCommand::default() })
}

fn collect_tree_lines<'a>(directory: String, prefix: String, lines: &'a mut Vec<String>) -> LocalFuture<'a, Res> {
    Box::pin(async move {
        if lines.len() >= MAX_TREE_LINES {
            return Ok(());
        }
        let mut entries = fs::read_dir(&directory).await?;
        entries.sort_by(|left, right| locale_compare(&left.name, &right.name));
        for entry in entries {
            if lines.len() >= MAX_TREE_LINES {
                return Ok(());
            }
            lines.push(format!("{prefix}{}{}", entry.name, if entry.is_dir { "/" } else { "" }));
            if entry.is_dir {
                collect_tree_lines(join(&directory, &entry.name), format!("{prefix}  "), lines).await?;
            }
        }
        Ok(())
    })
}

#[derive(Default)]
struct Tally {
    files: usize,
    extensions: Vec<(String, usize)>,
    key_files: Vec<String>,
}

fn tally_files<'a>(directory: String, tally: &'a mut Tally) -> LocalFuture<'a, Res> {
    Box::pin(async move {
        for entry in fs::read_dir(&directory).await? {
            if entry.is_dir {
                tally_files(join(&directory, &entry.name), tally).await?;
                continue;
            }
            tally.files += 1;
            let extension = Some(path::extname(&entry.name).to_lowercase()).filter(|found| !found.is_empty()).unwrap_or_else(|| "[no extension]".into());
            match tally.extensions.iter_mut().find(|(known, _)| *known == extension) {
                Some((_, count)) => *count += 1,
                None => tally.extensions.push((extension, 1)),
            }
            if re!(r"^(package\.json|README\.md|tsconfig\.json|requirements\.txt)$", "i").test(&entry.name) && !tally.key_files.contains(&entry.name) {
                tally.key_files.push(entry.name);
            }
        }
        Ok(())
    })
}

async fn summarize_archive(archive_path: &str, extracted_root: &str) -> Res<(String, ArchiveSummaryData)> {
    extract_zip_archive(archive_path, extracted_root).await?;
    let mut tally = Tally::default();
    tally_files(extracted_root.to_owned(), &mut tally).await?;
    let mut tree_lines = Vec::new();
    collect_tree_lines(extracted_root.to_owned(), String::new(), &mut tree_lines).await?;
    let mut top_extensions = tally.extensions;
    top_extensions.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    top_extensions.truncate(5);
    let data = ArchiveSummaryData {
        archive_name: path::basename(archive_path).to_owned(),
        file_count: tally.files,
        key_files: tally.key_files,
        top_extensions,
        tree_lines,
    };
    let or_none = |list: String, none: &str| if list.is_empty() { none.to_owned() } else { list };
    let extensions: Vec<String> = data.top_extensions.iter().map(|(extension, count)| format!("{extension} ({count})")).collect();
    let mut summary = vec![
        format!("Archive summary: {}", data.archive_name),
        format!("Files: {}", data.file_count),
        format!("Key files: {}", or_none(data.key_files.join(", "), "none detected")),
        format!("Top extensions: {}", or_none(extensions.join(", "), "none")),
        String::new(),
        "Tree:".to_owned(),
    ];
    summary.extend(data.tree_lines.iter().cloned());
    summary.extend([String::new(), ARCHIVE_CONTINUE_HINT.to_owned()]);
    Ok((summary.join("\n"), data))
}

/// Cuts a summary for delivery and keeps the hint at its end. The usual limit
/// is `MAX_ARCHIVE_SUMMARY_DELIVERY_CHARS`.
pub fn bound_archive_summary(summary: &str, limit: usize) -> String {
    if len16(summary) <= limit {
        return summary.to_owned();
    }
    let suffix = format!("\n\n[Archive summary truncated for delivery.]\n{ARCHIVE_CONTINUE_HINT}");
    match limit.checked_sub(len16(&suffix)) {
        None | Some(0) => slice16(&suffix, (len16(&suffix) - limit) as isize, None).to_owned(),
        Some(room) => format!("{}{suffix}", trim_end(head16(summary, room))),
    }
}

pub struct AttachmentWorkflowInput<'a> {
    pub state_dir: &'a str,
    /// Supplied by the App; omitted by the optional Telegram adapter.
    pub uploads_dir: Option<&'a str>,
    pub chat_id: i64,
    pub user_id: i64,
    pub text: &'a str,
    pub downloaded_attachments: &'a [DownloadedAttachment],
}

/// `None` without attachments. An archive that cannot be summarized fails
/// with a `FileWorkflowPreparationError`.
pub async fn prepare_attachment_workflow(input: AttachmentWorkflowInput<'_>) -> Res<Option<FileWorkflowResult>> {
    if input.downloaded_attachments.is_empty() {
        return Ok(None);
    }
    let kinds: Vec<FileWorkflowKind> = input.downloaded_attachments.iter().map(classify_attachment).collect();
    let only_kind = kinds.iter().all(|kind| *kind == kinds[0]).then_some(kinds[0]);
    let upload_id = uuid();
    let store = FileWorkflowStore::new(input.state_dir);
    let uploads_dir = input.uploads_dir.map_or_else(|| path::join(&[input.state_dir, "workspace", ".telegram-files"]), str::to_owned);
    let staged_files = stage_attachment_files(&uploads_dir, &upload_id, input.downloaded_attachments).await?;
    let now = now_iso();
    let mut record = FileWorkflowRecord {
        upload_id: upload_id.clone(),
        chat_id: input.chat_id,
        user_id: input.user_id,
        kind: only_kind.unwrap_or(FileWorkflowKind::Document),
        status: FileWorkflowStatus::Processing,
        source_files: staged_files.clone(),
        derived_files: Vec::new(),
        summary: String::new(),
        extracted_path: None,
        summary_message_id: None,
        created_at: now.clone(),
        updated_at: now,
    };

    if let (Some(FileWorkflowKind::Archive), [archive]) = (only_kind, staged_files.as_slice()) {
        let extracted_root = path::join(&[&uploads_dir, &upload_id, "extracted"]);
        record.status = FileWorkflowStatus::Preparing;
        record.summary = format!("Preparing archive summary for {}", path::basename(archive));
        record.extracted_path = Some(extracted_root.clone());
        if !store.append_if_chat_below_active_limit(record, MAX_ACTIVE_WORKFLOWS_PER_CHAT).await? {
            return reject_for_capacity(&uploads_dir, &upload_id).await;
        }
        let prepared = async {
            let (summary, data) = summarize_archive(archive, &extracted_root).await?;
            let text = summary.clone();
            store
                .update(&upload_id, move |current| {
                    current.status = FileWorkflowStatus::AwaitingContinue;
                    current.summary = summary;
                })
                .await?;
            Ok::<_, JsError>((text, data))
        };
        return match prepared.await {
            Ok((text, data)) => Ok(Some(FileWorkflowResult::Reply {
                text,
                status: FileWorkflowReplyStatus::AwaitingContinue,
                workflow_record_id: Some(upload_id),
                archive: Some(data),
            })),
            Err(error) => {
                let _ = fs::rm_all(&extracted_root).await;
                let failure = format!("Archive summary failed: {}\nFailure: {}", path::basename(archive), error.message());
                // The preparation error counts, whether or not it can be recorded.
                let _ = store
                    .update(&upload_id, move |current| {
                        current.status = FileWorkflowStatus::Failed;
                        current.summary = failure;
                    })
                    .await;
                Err(preparation_error(&upload_id, error))
            }
        };
    }

    let (mut sections, mut images) = (Vec::new(), Vec::new());
    let request = trim(input.text);
    sections.push(if request.is_empty() { "Please analyze the uploaded files." } else { request }.to_owned());
    for (staged, kind) in staged_files.iter().zip(&kinds) {
        match kind {
            FileWorkflowKind::Document => {
                let summary = summarize_document(staged).await?;
                sections.push(format!("[Document Extract]\nFile: {}\nPath: {staged}\n{summary}", path::basename(staged)));
            }
            FileWorkflowKind::Image => images.push(format!("- {staged}")),
            FileWorkflowKind::Archive => {}
        }
    }
    if !images.is_empty() {
        sections
            .push(format!("[Image Uploads]\n{}\nAnalyze these uploaded images directly if your engine supports local image inspection.", images.join("\n")));
    }
    let text = sections.join("\n\n");
    record.summary.clone_from(&text);
    if !store.append_if_chat_below_active_limit(record, MAX_ACTIVE_WORKFLOWS_PER_CHAT).await? {
        return reject_for_capacity(&uploads_dir, &upload_id).await;
    }
    Ok(Some(FileWorkflowResult::Direct { text, files: staged_files, workflow_record_id: upload_id, failure_hint: None, suppress_reply_context: false }))
}

async fn reject_for_capacity(uploads_dir: &str, upload_id: &str) -> Res<Option<FileWorkflowResult>> {
    fs::rm_all(join(uploads_dir, upload_id)).await?;
    Ok(Some(FileWorkflowResult::reply(FileWorkflowReplyStatus::Rejected, TOO_MANY)))
}

pub struct ArchiveContinueInput<'a> {
    pub state_dir: &'a str,
    pub chat_id: i64,
    pub text: &'a str,
    /// English when absent.
    pub locale: Option<&'a str>,
    /// The message this one replies to.
    pub reply_message_id: Option<i64>,
}

/// `None` when the text is ordinary conversation.
pub async fn prepare_archive_continue_workflow(input: ArchiveContinueInput<'_>) -> Res<Option<FileWorkflowResult>> {
    use FileWorkflowReplyStatus::{Completed, Rejected};
    let locale = input.locale.unwrap_or("en");
    let Some(command) = parse_continue_command(input.text) else { return Ok(None) };
    let reply = |status, message| Ok(Some(FileWorkflowResult::reply(status, &host_t(locale, message, &[]))));
    if command.malformed_target {
        return reply(Rejected, "继续分析命令格式不正确。请使用 /continue、点击“继续分析”，或回复压缩包摘要并输入“继续分析”。");
    }
    let store = FileWorkflowStore::new(input.state_dir);
    let explicit_target = command.target_upload_id.is_some() || input.reply_message_id.is_some();
    let target = ArchiveTarget {
        chat_id: input.chat_id,
        summary_message_id: input.reply_message_id.filter(|_| command.target_upload_id.is_none()),
        upload_id: command.target_upload_id,
    };
    let Some(archive) = store.begin_archive_continuation(target.clone()).await? else {
        if explicit_target {
            match store.get_archive_continuation_target(&target).await?.map(|record| record.status) {
                Some(FileWorkflowStatus::Processing) => return reply(Rejected, "这个压缩包正在当前聊天中继续分析。"),
                Some(FileWorkflowStatus::Completed) => return reply(Completed, "这个压缩包已经在当前聊天中完成继续分析。"),
                _ => return reply(Rejected, "这个压缩包已不在当前聊天中等待继续分析。"),
            }
        }
        // A bare Chinese phrase ("继续" / "继续分析") with no pending archive
        // is almost certainly normal conversation, not a bridge command —
        // passthrough so Claude / Codex can respond. Slash commands are kept
        // intercepted: /continue is an explicit request for bridge behavior
        // and deserves a clear "nothing waiting" reply rather than being
        // forwarded to the engine as a literal prompt.
        return if command.is_slash_command { reply(Rejected, "当前聊天中没有等待继续分析的压缩包。") } else { Ok(None) };
    };
    let instructions = if command.extra_instructions.is_empty() { "Continue analyzing the uploaded archive." } else { &command.extra_instructions };
    let text = format!(
        "{instructions}\n\n[Archive Analysis Context]\nExtracted files live under: {}\n\n{}",
        archive.extracted_path.as_deref().unwrap_or("undefined"),
        archive.summary
    );
    Ok(Some(FileWorkflowResult::Direct {
        text,
        files: Vec::new(),
        workflow_record_id: archive.upload_id,
        failure_hint: explicit_target.then_some(TARGETED_ARCHIVE_RETRY_HINT),
        suppress_reply_context: input.reply_message_id.is_some(),
    }))
}

#[cfg(test)]
#[path = "file_workflow_tests.rs"]
mod tests;
