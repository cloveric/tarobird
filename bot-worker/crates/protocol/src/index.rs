//! `src/client-protocol/index.ts`
use tb_js::json::ValueExt;
use tb_js::string::join_present;
use tb_js::{Value, schema, z};

use crate::as_text;
use crate::bot_messages::bot_source_schema;
use crate::conversation_history::{history_context_schema, history_origin_schema};
use crate::dispatch::conversation_ticket_schema;
use crate::effort::effort_value_schema;
use crate::group_members::{GROUP_AVATAR_LIMIT, remote_group_avatar_member_schema};
use crate::group_recipients::group_recipient_keys_schema;
use crate::group_workspaces::extra_workspace_paths_schema;
use crate::links::{link_preview_schema, link_preview_style_schema, link_url_schema};
use crate::model::model_value_schema;
use crate::native_input::native_input_progress_schema;
use crate::steering_outcome::steering_application_schema;

pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
pub const MAX_TEXT_BYTES: usize = 200 * 1024;
pub const CHUNK_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_FILE_BYTES: usize = 512 * 1024 * 1024;
pub const AUDIO_RECORDING_CAPABILITY: &str = "attachments.recording.v1";

schema! {
    pub fn id_schema() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
    pub fn text_schema() = z::string().refine_with(&[], "Text exceeds 200 KiB", |text| as_text(text).len() <= MAX_TEXT_BYTES);
    pub fn json_schema() = z::json();
    pub fn extra_schema() = z::record(z::string(), json_schema());
    fn card_element_object() = z::object([
        (
            "type",
            z::choice([
                "markdown",
                "button",
                "buttonGroup",
                "select",
                "input",
                "form",
                "collapsible",
                "divider",
                "columns",
                "column",
                "icon",
                "image",
            ]),
        ),
        ("id", z::string().optional()),
        ("text", z::string().optional()),
        ("children", z::array(card_element_schema()).optional()),
        ("actionId", z::string().optional()),
        ("value", json_schema().optional()),
        ("name", z::string().optional()),
        ("options", z::array(z::object([("label", z::string()), ("value", z::string())])).optional()),
        ("multiple", z::boolean().optional()),
        ("min", z::number().int().nonnegative().optional()),
        ("max", z::number().int().nonnegative().optional()),
        ("required", z::boolean().optional()),
        ("disabled", z::boolean().optional()),
        ("open", z::boolean().optional()),
        ("style", z::choice(["primary", "default", "danger"]).optional()),
        ("confirm", z::object([("title", z::string()), ("text", z::string())]).optional()),
        ("attachmentId", id_schema().optional()),
        ("url", z::string().optional()),
        ("layout", extra_schema().optional()),
        ("extra", extra_schema().optional()),
    ])
    .strict();
    /// Protocol names are deliberately independent of Feishu. Unrecognized source
    /// properties survive in extra, so a newer renderer can recover their meaning.
    pub fn card_element_schema() = z::lazy(card_element_object);
    pub fn block_schema() = z::tagged(
        "type",
        [
            z::object([("type", z::literal("text")), ("text", z::string())]),
            z::object([
                ("type", z::literal("image")),
                ("attachmentId", id_schema()),
                ("title", z::string().optional()),
                ("groupId", id_schema().optional()),
            ]),
            z::object([
                ("type", z::literal("file")),
                ("attachmentId", id_schema()),
                ("name", z::string()),
                ("size", z::number().nonnegative()),
                ("mime", z::string()),
            ]),
            z::object([
                ("type", z::literal("audio")),
                ("attachmentId", id_schema()),
                ("name", z::string().optional()),
                ("recording", z::boolean().optional()),
            ]),
            z::object([
                ("type", z::literal("card")),
                ("title", z::string().optional()),
                ("summary", z::string().optional()),
                ("template", z::string().optional()),
                ("elements", z::array(card_element_schema())),
                ("layout", extra_schema().optional()),
                ("extra", extra_schema().optional()),
            ]),
            z::object([
                ("type", z::literal("run")),
                ("phase", z::string()),
                ("elapsedMs", z::number().nonnegative()),
                ("thinking", z::string().optional()),
                (
                    "tools",
                    z::array(z::object([
                        ("id", z::string()),
                        ("name", z::string()),
                        ("status", z::string()),
                        ("detail", z::string().optional()),
                    ])),
                ),
                ("todos", z::array(z::object([("text", z::string()), ("done", z::boolean())]))),
            ]),
            z::object([
                ("type", z::literal("steering")),
                ("fromQueue", z::literal(true).optional()),
                ("botId", id_schema()),
                ("targetId", id_schema()),
                ("outcome", z::choice(["pending", "accepted", "rejected", "unknown"])),
                ("reason", z::string().optional()),
                ("sourceMessageId", id_schema().optional()),
                ("application", steering_application_schema().optional()),
                ("mode", z::literal("message").optional()),
                ("nativeInput", native_input_progress_schema().optional()),
            ]),
            z::object([
                ("type", z::literal("usage")),
                ("model", z::string().optional()),
                ("effort", z::string().optional()),
                ("contextPercent", z::number().optional()),
                ("inputTokens", z::number().optional()),
                ("outputTokens", z::number().optional()),
            ]),
        ],
    );
    pub fn forwarding_schema() = z::object([
        ("messageId", id_schema()),
        ("conversationId", id_schema()),
        ("conversationTitle", z::string().max(515)),
        ("authorName", z::string().max(256)),
        ("createdAt", z::number().int()),
        ("sourceHostName", z::string().max(128).optional()),
        ("sourceHostId", id_schema().optional()),
        ("crossHost", z::literal(true).optional()),
    ]);
    /// Hub-owned marker of a group-discussion topic or scheduler input. Written only
    /// by the Hub's discussion scheduler; client and Bot writes cannot set it.
    pub fn group_discussion_message_schema() = z::object([
        ("runId", id_schema()),
        ("role", z::choice(["topic", "input"])),
        ("mode", z::choice(["sequential", "independent"])),
        ("turnId", id_schema().optional()),
        ("botId", id_schema().optional()),
        ("round", z::number().int().positive().optional()),
        ("maxRounds", z::number().int().positive().optional()),
        ("position", z::number().int().nonnegative().optional()),
        ("participants", z::number().int().positive().optional()),
        ("attempt", z::number().int().positive().optional()),
        ("blind", z::boolean().optional()),
    ])
    .strict();
    pub fn message_schema() = z::object([
        ("historyContext", history_context_schema().optional()),
        ("groupDiscussion", group_discussion_message_schema().optional()),
        ("botSource", bot_source_schema().optional()),
        ("id", id_schema()),
        ("conversationId", id_schema()),
        ("authorId", id_schema()),
        ("authorType", z::choice(["user", "bot", "system"])),
        ("mentions", z::array(id_schema()).max(64).optional()),
        ("groupRecipientKeys", group_recipient_keys_schema().optional()),
        ("blocks", z::array(block_schema())),
        ("status", z::choice(["pending", "streaming", "complete", "error", "deleted"])),
        ("version", z::number().int().nonnegative()),
        ("clientMsgId", id_schema().optional()),
        ("replyTo", id_schema().optional()),
        ("forwardedFrom", forwarding_schema().optional()),
        ("previewUrl", link_url_schema().nullable().optional()),
        ("previewStyle", link_preview_style_schema().optional()),
        ("linkPreview", link_preview_schema().optional()),
        ("createdAt", z::number().int()),
    ]);
    pub fn conversation_schema() = z::object([
        ("historyOrigin", history_origin_schema().optional()),
        ("id", id_schema()),
        ("type", z::choice(["direct", "group"])),
        ("title", z::string().max(256)),
        ("ownerId", id_schema()),
        ("parentId", id_schema().optional()),
        ("botIds", z::array(id_schema())),
        ("archived", z::boolean()),
        ("sessionId", z::string().optional()),
        ("bindingId", id_schema().optional()),
        ("workspacePath", z::string().max(4096).optional()),
        ("extraWorkspacePaths", extra_workspace_paths_schema().optional()),
        ("createdAt", z::number().int()),
        // Present until the first prompt or an explicit rename settles the title.
        ("titleFromFirstPrompt", z::literal(true).optional()),
        // Display-only snapshots for the remaining slots in a root group's portrait.
        ("remoteMemberCount", z::number().int().nonnegative().optional()),
        ("remoteAvatarMembers", z::array(remote_group_avatar_member_schema()).max(GROUP_AVATAR_LIMIT as f64).optional()),
        // Per-Bot model overrides scoped strictly to this conversation (#343).
        ("modelOverrides", z::record(id_schema(), model_value_schema().refine(|value| value != "")).optional()),
        // Per-Bot reasoning effort overrides scoped strictly to this conversation (#343).
        ("effortOverrides", z::record(id_schema(), effort_value_schema().refine(|value| value != "")).optional()),
        // dispatch.v1: a dispatcher ticket's worker conversation, kept out of lists.
        ("hidden", z::literal(true).optional()),
        ("ticket", conversation_ticket_schema().optional()),
    ]);
}

/// The text of a message, as copied, searched, quoted and sent to engines.
pub fn blocks_text(blocks: &[Value]) -> String {
    let own = |value: &Value, key: &str| value.str_prop(key).unwrap_or("").to_owned();
    fn element_text(element: &Value) -> String {
        let options = element.arr_prop("options").into_iter().flatten().enumerate();
        let options = options.map(|(index, option)| format!("{}. {}", index + 1, option.str_prop("label").unwrap_or("")));
        let children = element.arr_prop("children").into_iter().flatten().map(element_text);
        join_present([element.str_prop("text").unwrap_or("").to_owned()].into_iter().chain(options).chain(children), "\n")
    }
    // Delivery status is not part of the user's prompt. Keep the legacy card
    // fallback in history without adding it to copy, search or quoted text.
    let queued = |block: &Value| block.prop("extra").and_then(|extra| extra.prop("promptQueue")).is_some_and(ValueExt::truthy);
    let texts = blocks.iter().filter_map(|block| match block.str_prop("type") {
        Some("steering") => None,
        Some("card") if queued(block) => None,
        Some("card") => {
            let elements = block.arr_prop("elements").into_iter().flatten().map(element_text);
            Some(join_present([own(block, "title")].into_iter().chain(elements), "\n"))
        }
        Some("text") => Some(own(block, "text")),
        Some("file") => Some(own(block, "name")),
        Some("image") => Some(block.str_prop("title").unwrap_or("[image]").to_owned()),
        _ => Some(String::new()),
    });
    texts.collect::<Vec<_>>().join("\n")
}
