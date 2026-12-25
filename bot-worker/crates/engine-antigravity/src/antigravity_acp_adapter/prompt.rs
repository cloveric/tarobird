//! The blocks of a `session/prompt`: instructions, the message, attachments.
use tb_engine_api::UserMessageInput;
use tb_engine_kit::image_mime::image_mime;
use tb_engine_kit::paths::{HOST, path_to_file_url};
use tb_engine_kit::turn_instructions::render_private_turn_instructions;
use tb_js::json::ValueExt;
use tb_js::string::trim_start;
use tb_js::{Res, Value, fs, hash, json};

use super::parse::{is_slash_command, render_private_instructions};

const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_MEDIA_BYTES: u64 = MAX_IMAGE_BYTES;
/// Audio/PDF/video only (images keep their own per-file limit); larger totals are unmeasured, so they go path-only.
pub const MAX_TOTAL_INLINE_MEDIA_BYTES: u64 = 10 * 1024 * 1024;
const MAX_TEXT_ATTACHMENT_BYTES: u64 = 1024 * 1024;

/// Only formats probed against agy 1.5.28; others stay path-only.
fn audio_mime(extension: &str) -> Option<&'static str> {
    Some(match extension {
        ".mp3" => "audio/mpeg",
        ".m4a" => "audio/mp4",
        ".wav" => "audio/wav",
        ".ogg" => "audio/ogg",
        _ => return None,
    })
}

fn embedded_media_mime(extension: &str) -> Option<&'static str> {
    Some(match extension {
        ".pdf" => "application/pdf",
        ".mp4" => "video/mp4",
        ".mov" => "video/quicktime",
        _ => return None,
    })
}

/// The audio and PDF/video blob blocks the path-only fallback drops; images are sent exactly as before.
fn is_inline_media_content_block(block: &Value) -> bool {
    match block.str_prop("type") {
        Some("audio") => true,
        Some("resource") => block.prop("resource").is_some_and(|resource| resource.get("blob").is_some()),
        _ => false,
    }
}

#[derive(Default)]
struct Attached {
    blocks: Vec<Value>,
    /// Audio or PDF/video blob blocks were added (images do not count).
    has_inline_media: bool,
    /// Audio or PDF/video that could have been inlined went path-only because of the size limits.
    oversized_media: bool,
    inline_media_bytes: u64,
}

impl Attached {
    /// An unreadable attachment is still named by path.
    async fn add(&mut self, file: &str, capabilities: Option<&Value>) -> Res {
        let can = |name: &str| capabilities.and_then(|capabilities| capabilities.bool_prop(name));
        let uri = path_to_file_url(file);
        let extension = HOST.extname(file).to_lowercase();
        let info = fs::stat(file).await?;
        if !info.is_file {
            return Ok(());
        }
        let size = info.size;
        if let Some(mime) = image_mime(&extension) {
            if can("image") != Some(false) && size <= MAX_IMAGE_BYTES {
                let data = hash::base64(fs::read(file).await?);
                self.blocks.push(json!({ "type": "image", "mimeType": mime, "data": data, "uri": uri }));
            }
            return Ok(());
        }
        let audio = audio_mime(&extension);
        if let Some(mime) = audio.or_else(|| embedded_media_mime(&extension)) {
            if can(if audio.is_some() { "audio" } else { "embeddedContext" }) != Some(true) {
                return Ok(());
            }
            if size > MAX_MEDIA_BYTES || self.inline_media_bytes + size > MAX_TOTAL_INLINE_MEDIA_BYTES {
                self.oversized_media = true;
                return Ok(());
            }
            let data = hash::base64(fs::read(file).await?);
            self.blocks.push(if audio.is_some() {
                json!({ "type": "audio", "mimeType": mime, "data": data })
            } else {
                json!({ "type": "resource", "resource": { "uri": uri, "mimeType": mime, "blob": data } })
            });
            self.inline_media_bytes += size;
            self.has_inline_media = true;
            return Ok(());
        }
        if size <= MAX_TEXT_ATTACHMENT_BYTES {
            let bytes = fs::read(file).await?;
            // Not UTF-8 text: the model reads it by path with its own tools.
            if !bytes.contains(&0)
                && let Ok(text) = std::str::from_utf8(&bytes)
            {
                let text = text.strip_prefix('\u{feff}').unwrap_or(text);
                self.blocks.push(json!({ "type": "resource", "resource": { "uri": uri, "mimeType": "text/plain", "text": text } }));
            }
        }
        Ok(())
    }
}

pub struct BuiltPrompt {
    pub blocks: Vec<Value>,
    /// Without the inline media, when there is any.
    pub fallback_blocks: Option<Vec<Value>>,
    pub oversized_media: bool,
}

/// `capabilities` is `agentCapabilities.promptCapabilities`.
pub async fn build_prompt(input: &UserMessageInput, unwrap_worker_mention: bool, capabilities: Option<&Value>) -> BuiltPrompt {
    let text = |text: &str| json!({ "type": "text", "text": text });
    let mut blocks = Vec::new();
    // agy expands a native command (`/name args`) or `@worker message` only from
    // prompt text that starts with it, so it is sent unwrapped ahead of private context.
    let unwrapped = is_slash_command(&input.text) || unwrap_worker_mention;
    if unwrapped {
        blocks.push(text(trim_start(&input.text)));
    }
    blocks.extend(render_private_instructions(input.instructions.as_deref()).map(|instructions| text(&instructions)));
    blocks.extend(render_private_turn_instructions(input.turn_instructions.as_deref()).map(|instructions| text(&instructions)));
    if !unwrapped {
        blocks.push(text(&["<user_message>", &input.text, "</user_message>"].join("\n")));
    }
    let mut attached = Attached::default();
    if !input.files.is_empty() {
        let names: Vec<String> = input.files.iter().map(|file| format!("Attachment: {file}")).collect();
        blocks.push(text(&names.join("\n")));
        for file in &input.files {
            let _ = attached.add(file, capabilities).await;
        }
        blocks.append(&mut attached.blocks);
    }
    let fallback_blocks = attached.has_inline_media.then(|| blocks.iter().filter(|block| !is_inline_media_content_block(block)).cloned().collect());
    BuiltPrompt { blocks, fallback_blocks, oversized_media: attached.oversized_media }
}
