//! What an answer still has to deliver, and the answer that a restart may
//! deliver again.
use tb_js::json::stringify;
use tb_js::string::{join_present, len16, trim};
use tb_js::{Value, obj, re};
use tb_media::delivery_preflight::{CoreSendArtifact, CoreSendPathKind, CoreSendToolName, extract_whole_response_file_block, normalize_core_send_tool};
use tb_media::shared::cron_tags::{extract_cron_add_tag_matches, strip_cron_add_tags};
use tb_media::shared::delivery_tags::{extract_delivery_tag_matches, extract_invalid_delivery_pseudo_tag_matches, strip_delivery_tags};
use tb_media::shared::tool_tags::{extract_core_tool_tag_matches, parse_core_tool_tag_payload, strip_core_tool_tags};

const LARK_IMAGE_CAPTION_MAX: usize = 80;

/// Whether a response carries work that must finish after the engine result.
pub fn has_core_post_turn_delivery(text: &str) -> bool {
    extract_whole_response_file_block(text).is_some()
        || !extract_delivery_tag_matches(text).is_empty()
        || !extract_invalid_delivery_pseudo_tag_matches(text).is_empty()
        || !extract_core_tool_tag_matches(text).is_empty()
        || !extract_cron_add_tag_matches(text).is_empty()
}

/// Convert a persisted response into a replay-safe response. Delivery artifacts
/// are rebuilt as one guarded send.batch call; cron and other side-effect tools
/// are never re-executed during boot recovery.
pub fn build_core_recovery_response(text: &str) -> String {
    if extract_whole_response_file_block(text).is_some() {
        return text.to_owned();
    }
    let (mut artifacts, mut messages) = (Vec::new(), Vec::new());
    for found in extract_core_tool_tag_matches(text) {
        // Persisted malformed tools are intentionally not replayed.
        let Ok(tool) = parse_core_tool_tag_payload(&found.payload) else { continue };
        let Some(name) = CoreSendToolName::from_name(&tool.name) else { continue };
        let Ok(request) = normalize_core_send_tool(name, &tool.payload) else { continue };
        artifacts.extend(request.artifacts);
        messages.push(trim(&request.message).to_owned());
    }
    let messages = join_present(messages, "\n\n");
    let legacy: Vec<String> = extract_delivery_tag_matches(text)
        .into_iter()
        .map(|found| {
            if !found.prefer_photo {
                return format!("[send-file:{}]", found.path);
            }
            let caption = caption_for_core_image(text, found.index).map(|caption| caption + "\n").unwrap_or_default();
            format!("{caption}[send-image:{}]", found.path)
        })
        .collect();
    let cleaned = strip_cron_add_tags(&strip_core_tool_tags(&strip_delivery_tags(text)));
    if artifacts.is_empty() {
        return join_present([cleaned.as_str(), &messages, &legacy.join("\n")], "\n\n");
    }

    let entries = |kind: CoreSendPathKind| {
        let entries: Vec<Value> = artifacts.iter().filter(|artifact| artifact.kind == kind).map(entry).collect();
        (!entries.is_empty()).then_some(entries)
    };
    let payload = obj! {
        "images" ?: entries(CoreSendPathKind::Image),
        "files" ?: entries(CoreSendPathKind::File),
        "audios" ?: entries(CoreSendPathKind::Audio),
        "videos" ?: entries(CoreSendPathKind::Video),
        "message" ?: Some(messages).filter(|messages| !messages.is_empty()),
    };
    let call = format!("```tool-call\n{}\n```", stringify(&obj! { "name": "send.batch", "payload": payload }));
    join_present([cleaned.as_str(), &call, &legacy.join("\n")], "\n\n")
}

fn entry(artifact: &CoreSendArtifact) -> Value {
    let captioned = matches!(artifact.kind, CoreSendPathKind::Image | CoreSendPathKind::File);
    match artifact.caption.as_deref().filter(|_| captioned) {
        Some(caption) => obj! { "path": artifact.path.as_str(), "caption": caption },
        None => artifact.path.as_str().into(),
    }
}

/// The caption for an image is the title line that sits directly above its
/// `[send-image:…]` tag — Claude's natural shape for a captioned series
/// ("P1 标题\n[send-image:…]"), and what the agent instructions ask for. Returns
/// `None` when a blank line separates the prose from the tag, the preceding
/// line is itself a delivery tag (the image has no caption), or it is too long
/// to be a title (likely prose, not a label).
/// `tag_index` is the byte offset of the tag in the same text.
pub fn caption_for_core_image(text: &str, tag_index: usize) -> Option<String> {
    let mut lines = text[..tag_index].rsplit('\n').map(trim);
    // A tag at the start of a line leaves one trailing empty segment. Remove only
    // that segment; another empty line is a real paragraph boundary and must stop
    // prose above it from being repeated as the image caption.
    let line = lines.next().filter(|line| !line.is_empty()).or_else(|| lines.next())?;
    if line.is_empty() || re!(r"\[send-(?:file|image):[^\]]+\]").test(line) || len16(line) > LARK_IMAGE_CAPTION_MAX {
        return None;
    }
    // Drop a leading markdown heading marker so it renders at normal body size.
    Some(trim(&re!(r"^#{1,6}\s+").replace(line, "")).to_owned()).filter(|caption| !caption.is_empty())
}
