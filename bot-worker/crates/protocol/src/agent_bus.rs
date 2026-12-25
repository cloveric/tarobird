//! `src/client-protocol/agent-bus.ts`
use std::collections::HashSet;

use tb_js::json::ValueExt;
use tb_js::z::Schema;
use tb_js::{re, schema, z};

use crate::index::id_schema;
use crate::{as_text, texts};

schema! {
    pub fn agent_bus_mode_schema() = z::choice(["ask", "fan", "chain", "verify", "crew"]);
}

pub const AGENT_BUS_INSTRUCTION_CHARS: usize = 8_000;

schema! {
    pub fn agent_bus_instruction_schema() = z::string().trim().max(AGENT_BUS_INSTRUCTION_CHARS as f64);
}

/// Whether a text shows anything beyond spaces and invisible characters.
pub fn has_visible_agent_bus_text(text: &str) -> bool {
    re!(r"[^\s\p{Default_Ignorable_Code_Point}]", "u").test(text)
}

/// Hub <-> worker contract. A worker without this capability never receives a
/// run input: older workers would strip the unknown frame field and execute the
/// prompt as an ordinary chat turn.
pub const AGENT_BUS_WORKER_CAPABILITY: &str = "agent-bus.runs.v3";
/// New workers also understand v2 Hubs. New Hubs require v3 before dispatching
/// any run, so an older strict parser never receives per-slot instruction fields.
pub const AGENT_BUS_LEGACY_WORKER_CAPABILITY: &str = "agent-bus.runs.v2";

schema! {
    fn stage_id_schema() = z::string().regex(r"^s[0-9]{1,4}$", "");
}

pub const AGENT_BUS_RECORD_TEXT_BYTES: usize = 120 * 1024;
pub const AGENT_BUS_RECORD_PROMPT_CHARS: usize = 16_000;

schema! {
    /// Crew members are always [researcher, analyst, writer, reviewer].
    pub fn agent_bus_dispatch_schema() = z::object([
        ("runId", id_schema()),
        ("workspaceId", id_schema()),
        ("mode", agent_bus_mode_schema()),
        ("members", z::array(id_schema()).min(1).max(11)),
        // Optional only for replaying pre-v2 inputs. New Hubs always send bindings.
        ("coordinatorConversationId", id_schema().optional()),
        ("conversations", z::array(id_schema()).min(1).max(11).optional()),
        ("instructions", z::array(agent_bus_instruction_schema()).min(1).max(11).optional()),
        ("coordinatorInstruction", agent_bus_instruction_schema().optional()),
        ("maxResearchQuestions", z::number().int().min(1).max(10)),
        ("maxRevisionRounds", z::number().int().min(0).max(3)),
        ("stopRequested", z::boolean().optional()),
    ])
    .strict()
    .super_refine(|value, context| {
        let count = |key| value.arr_prop(key).map(Vec::len);
        let members = count("members");
        let (coordinator, mode) = (value.str_prop("coordinatorConversationId"), value.str_prop("mode"));
        if count("instructions").is_some() && (count("conversations").is_none() || count("instructions") != members)
            || value.str_prop("coordinatorInstruction").is_some_and(|text| !text.is_empty())
                && (coordinator.is_none() || matches!(mode, Some("ask" | "chain")))
        {
            context.add(&[], "agent_bus_invalid_instructions");
        }
        let distinct = |ids: Vec<&str>| ids.iter().collect::<HashSet<_>>().len() == ids.len();
        let valid = if value.prop("conversations").is_some() || coordinator.is_some() {
            let ids = coordinator.into_iter().chain(texts(value.prop("conversations"))).collect();
            coordinator.is_some() && count("conversations") == members && distinct(ids)
        } else {
            distinct(texts(value.prop("members")).collect())
        };
        if !valid {
            context.add(&[], "agent_bus_invalid_bindings");
        }
    });
}

fn event_base() -> [(&'static str, Schema); 2] {
    [("runId", id_schema()), ("messageId", id_schema())]
}

schema! {
    pub fn agent_bus_event_schema() = z::tagged(
        "type",
        [
            z::object([("type", z::literal("run.started"))]).extend(event_base()).strict(),
            z::object([("type", z::literal("stage.started"))])
                .extend(event_base())
                .extend([
                    ("stageId", stage_id_schema()),
                    ("botId", id_schema()),
                    ("conversationId", id_schema().optional()),
                    ("prompt", z::string().max((AGENT_BUS_RECORD_PROMPT_CHARS + 64) as f64)),
                ])
                .strict(),
            z::object([("type", z::literal("stage.finished"))])
                .extend(event_base())
                .extend([
                    ("stageId", stage_id_schema()),
                    ("botId", id_schema()),
                    ("conversationId", id_schema().optional()),
                    ("status", z::choice(["completed", "failed", "cancelled"])),
                    (
                        "text",
                        z::string()
                            .refine_with(&[], "agent_bus_record_too_large", |text| {
                                as_text(text).len() <= AGENT_BUS_RECORD_TEXT_BYTES + 1024
                            })
                            .optional(),
                    ),
                    ("error", z::string().max(500).optional()),
                ])
                .strict(),
            z::object([("type", z::literal("run.finished"))])
                .extend(event_base())
                .extend([("status", z::choice(["completed", "failed", "cancelled"])), ("error", z::string().max(500).optional())])
                .strict(),
        ],
    );
}
