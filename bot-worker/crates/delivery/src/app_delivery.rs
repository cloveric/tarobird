//! `src/core/app-delivery.ts`: files that a native App tool already published
//! are not sent again by the directives of the answer.
use std::collections::{HashMap, HashSet};
use std::io::Read;

use tb_js::hash::{Sha256Stream, sha256_hex};
use tb_js::json::stringify;
use tb_js::path::normalize;
use tb_js::string::{byte_at16, len16, trim};
use tb_js::{fs, obj};
use tb_media::delivery_preflight::{CoreSendToolName, normalize_core_send_tool, resolve_reply_artifact_path};
use tb_media::shared::delivery_tags::extract_delivery_tag_matches;
use tb_media::shared::tool_tags::{extract_core_tool_tag_matches, parse_core_tool_tag_payload};
use tb_protocol::index::MAX_FILE_BYTES;

pub use tb_core_api::{AppDeliveryCache, AppDeliveryReceipt};

/// Names one file version in one conversation, for the publications of a turn.
pub fn app_artifact_key(conversation_id: &str, file_path: &str, sha256: &str, kind: &str, caption: Option<&str>) -> String {
    sha256_hex(stringify(&[conversation_id, file_path, sha256, kind, caption.unwrap_or("")]))
}

/// The digest of a regular file that stays the same while it is read. Never
/// follows a link in the last part of the path.
fn stable_digest(path: &str) -> std::io::Result<Option<String>> {
    let mut file = fs::open_no_follow(path)?;
    let before = fs::describe(&file.metadata()?);
    if !before.is_file || before.size > MAX_FILE_BYTES as u64 {
        return Ok(None);
    }
    let (mut hash, mut size, mut chunk) = (Sha256Stream::default(), 0, vec![0; 64 * 1024]);
    loop {
        let count = file.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        if size > MAX_FILE_BYTES as u64 {
            return Ok(None);
        }
        hash.update(&chunk[..count]);
    }
    let after = fs::describe(&file.metadata()?);
    let same = size == before.size && before.size == after.size && before.mtime_ms == after.mtime_ms;
    Ok(same.then(|| hash.hex()))
}

#[derive(Default)]
struct Delivered {
    /// Digests of the published versions, by path.
    versions: HashMap<String, HashSet<String>>,
    /// Files that a queued batch will publish.
    claimed: HashSet<String>,
    checked: HashMap<String, bool>,
}

impl Delivered {
    async fn includes(&mut self, value: &str) -> bool {
        // A marker echoing a deferred native intent must not retry a failed atomic batch piecemeal.
        if self.claimed.contains(&normalize(value)) {
            return true;
        }
        let file_path = resolve_reply_artifact_path(value).await;
        if file_path != value && self.claimed.contains(&normalize(&file_path)) {
            return true;
        }
        // Existing preflight owns missing/changed files.
        let Ok(canonical) = fs::realpath(&file_path).await else { return false };
        if self.claimed.contains(&canonical) {
            return true;
        }
        let Some(hashes) = self.versions.get(&canonical) else { return false };
        if let Some(known) = self.checked.get(&canonical) {
            return *known;
        }
        let path = canonical.clone();
        // Hashing may take a second for the largest files.
        match tokio::task::spawn_blocking(move || stable_digest(&path)).await {
            Ok(Ok(digest)) => {
                let same = digest.is_some_and(|digest| hashes.contains(&digest));
                self.checked.insert(canonical, same);
                same
            }
            _ => false,
        }
    }
}

struct Edit {
    index: usize,
    /// The directive as it stands in the text.
    tag: String,
    replacement: String,
}

/// Native delivery has already published these file versions. Suppress only duplicate
/// executable directives; preserve quoted examples and any unsent siblings.
pub async fn strip_already_delivered_app_artifacts(text: &str, delivered: &[AppDeliveryReceipt], queued_paths: &[String]) -> String {
    if delivered.is_empty() && queued_paths.is_empty() {
        return text.to_owned();
    }
    let mut known = Delivered::default();
    for receipt in delivered {
        known.versions.entry(receipt.path.clone()).or_default().insert(receipt.sha256.clone());
    }
    for path in queued_paths {
        known.claimed.insert(normalize(path));
        // The batch may contain a missing file.
        known.claimed.extend(fs::realpath(path).await.ok());
    }
    let mut edits = Vec::new();
    for found in extract_delivery_tag_matches(text) {
        if known.includes(&found.path).await {
            edits.push(Edit { index: found.index, tag: found.tag, replacement: String::new() });
        }
    }
    for found in extract_core_tool_tag_matches(text) {
        // Existing delivery validation owns malformed directives.
        let Ok(tool) = parse_core_tool_tag_payload(&found.payload) else { continue };
        let Some(name) = CoreSendToolName::from_name(&tool.name) else { continue };
        let Ok(request) = normalize_core_send_tool(name, &tool.payload) else { continue };
        let mut remaining = Vec::new();
        for artifact in &request.artifacts {
            if !known.includes(&artifact.path).await {
                remaining.push(artifact);
            }
        }
        if remaining.len() == request.artifacts.len() {
            continue;
        }
        let mut parts = vec![request.message.clone()];
        parts.extend(remaining.into_iter().map(|file| {
            let call = obj! {
                "name": format!("send.{}", file.kind.as_str()),
                "payload": obj! { "path": file.path.as_str(), "caption" ?: file.caption.as_deref().filter(|caption| !caption.is_empty()) }
            };
            format!("```tool-call\n{}\n```", stringify(&call))
        }));
        parts.retain(|part| !part.is_empty());
        edits.push(Edit { index: found.index, tag: found.tag, replacement: parts.join("\n") });
    }
    edits.sort_by_key(|edit| std::cmp::Reverse(edit.index));
    let (mut text, mut edited_from) = (text.to_owned(), text.len());
    for edit in edits {
        let mut end = edit.index + edit.tag.len();
        if end > edited_from {
            // A directive inside this one is already changed: count like the
            // original, in UTF-16 units of the changed text.
            end = byte_at16(&text, len16(&text[..edit.index]) + len16(&edit.tag));
        }
        text.replace_range(edit.index..end, &edit.replacement);
        edited_from = edit.index;
    }
    trim(&text).to_owned()
}
