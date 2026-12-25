//! `src/client-protocol/teamwork.ts`
use serde::{Deserialize, Serialize};
use tb_js::{json, names, schema, z};

use crate::index::id_schema;

/// Fixed marker a Bot puts at the start of a question card's header (or of the question text when the
/// tool has no header) when the card needs the owner's own answer. Marked cards are never auto-answered.
pub const TEAMWORK_OWNER_CONFIRMATION_MARKER: &str = "[本人确认]";

schema! {
    pub fn teamwork_question_policy_schema() = z::choice(["auto_resolve", "upstream_resolve", "pause_branch"]);
    pub fn teamwork_resolved_question_schema() = z::object([
        ("id", z::string().min(1).max(128)),
        ("nodeId", id_schema()),
        ("nodeLabel", z::string().max(160)),
        ("conversationId", id_schema().optional()),
        ("header", z::string().max(160).default("")),
        ("question", z::string().max(4_000)),
        ("chosenAnswer", z::string().max(4_000)),
        ("rationale", z::string().max(1_000).default("")),
        ("assumptions", z::array(z::string().max(1_000)).max(12).default(json!([]))),
        ("strategy", z::choice(["recommended_option", "default_option", "contextual_synthesis", "upstream_answer"])),
        ("resolvedAt", z::number().int()),
    ])
    .strict();
}

names! {
    TeamworkQuestionPolicy { AutoResolve = "auto_resolve", UpstreamResolve = "upstream_resolve", PauseBranch = "pause_branch" }
    ResolutionStrategy {
        RecommendedOption = "recommended_option", DefaultOption = "default_option",
        ContextualSynthesis = "contextual_synthesis", UpstreamAnswer = "upstream_answer",
    }
}

/// An answer picked without the owner; `teamwork_resolved_question_schema`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamworkResolvedQuestion {
    pub id: String,
    pub node_id: String,
    pub node_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    pub header: String,
    pub question: String,
    pub chosen_answer: String,
    pub rationale: String,
    pub assumptions: Vec<String>,
    pub strategy: ResolutionStrategy,
    pub resolved_at: i64,
}
