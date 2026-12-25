//! `src/client-protocol/group-discussion.ts`
use tb_js::json::ValueExt;
use tb_js::{schema, z};

use crate::field;
use crate::group_recipients::remote_group_recipient_key_schema;
use crate::index::id_schema;

pub const GROUP_DISCUSSION_WORKER_CAPABILITY: &str = "group-discussion.worker.v1";
pub const GROUP_DISCUSSION_REMOTE_WORKER_CAPABILITY: &str = "group-discussion.cross-host.worker.v1";
pub const GROUP_DISCUSSION_MAX_MEMBERS: usize = 8;
pub const GROUP_DISCUSSION_MAX_ROUNDS: usize = 5;
pub const GROUP_DISCUSSION_TEXT_LIMIT: usize = 24_000;
/// Every speaking turn, including explicit retries, of one run.
pub const GROUP_DISCUSSION_MAX_STEPS: usize = GROUP_DISCUSSION_MAX_MEMBERS * (GROUP_DISCUSSION_MAX_ROUNDS + 1);
pub const GROUP_DISCUSSION_PROPOSAL_LIMIT: usize = 4000;
pub const GROUP_DISCUSSION_SUMMARY_LIMIT: usize = 500;
/// Fence info string of the structured position at the end of a final reply.
pub const GROUP_STANCE_FENCE: &str = "group_stance";

schema! {
    pub fn group_discussion_speaker_schema() = z::union([id_schema(), remote_group_recipient_key_schema()]);
    /// A Bot's own structured position. Missing or malformed blocks are never agreement.
    pub fn group_stance_schema() = z::object([
        ("stance", z::choice(["propose", "agree", "disagree", "abstain"])),
        ("proposalId", z::string().regex(r"^P\d{1,3}$", "").optional()),
        ("proposal", z::string().trim().min(1).max(GROUP_DISCUSSION_PROPOSAL_LIMIT as f64).optional()),
        ("summary", z::string().trim().max(GROUP_DISCUSSION_SUMMARY_LIMIT as f64).default("")),
    ])
    .strict()
    .super_refine(|value, context| {
        let stance = value.str_prop("stance");
        let (proposal, proposal_id) = (value.str_prop("proposal"), value.str_prop("proposalId"));
        if stance == Some("propose") && proposal.unwrap_or("").is_empty() {
            context.add(&[], "proposal_required");
        }
        if stance != Some("propose") && proposal.is_some() {
            context.add(&[], "proposal_only_for_propose");
        }
        if stance == Some("agree") && proposal_id.unwrap_or("").is_empty() {
            context.add(&[], "proposal_id_required");
        }
    });
}

pub const GROUP_DISCUSSION_LATE_REPLY_CAPABILITY: &str = "groups.discussion.late-reply.v1";

schema! {
    /// Hub -> worker metadata for one discussion input. Built and frozen by the Hub
    /// when the turn is created; the worker never derives it from message text.
    fn reference_schema() = z::object([
        ("botId", group_discussion_speaker_schema()),
        ("name", z::string().max(256)),
        ("round", z::number().int().positive()),
        ("text", z::string().max(GROUP_DISCUSSION_TEXT_LIMIT as f64)),
        ("truncated", z::boolean().optional()),
    ])
    .strict();
    pub fn group_discussion_dispatch_schema() = z::object([
        ("v", z::literal(1)),
        ("runId", id_schema()),
        ("turnId", id_schema()),
        ("conversationId", id_schema()),
        ("mode", z::choice(["sequential", "independent"])),
        ("stage", z::choice(["blind", "discussion"])),
        ("round", z::number().int().positive()),
        ("maxRounds", z::number().int().positive()),
        ("position", z::number().int().nonnegative()),
        ("attempt", z::number().int().positive()),
        ("self", z::object([("botId", group_discussion_speaker_schema()), ("name", z::string().max(256))]).strict()),
        (
            "participants",
            z::array(z::object([("botId", group_discussion_speaker_schema()), ("name", z::string().max(256))]).strict())
                .min(1)
                .max(GROUP_DISCUSSION_MAX_MEMBERS as f64),
        ),
        ("topic", z::string().max(GROUP_DISCUSSION_TEXT_LIMIT as f64)),
        ("topicAttachments", z::array(z::string().max(256)).max(16)),
        ("references", z::array(reference_schema()).max(GROUP_DISCUSSION_MAX_STEPS as f64)),
        // Older unseen member texts left out to respect the context bound.
        ("omittedReferences", z::number().int().positive().optional()),
        (
            "positions",
            z::array(
                z::object([
                    ("botId", group_discussion_speaker_schema()),
                    ("name", z::string().max(256)),
                    ("stance", z::union([field(&group_stance_schema(), "stance"), z::literal("none")])),
                    ("proposalId", z::string().max(16).optional()),
                    ("summary", z::string().max(GROUP_DISCUSSION_SUMMARY_LIMIT as f64).optional()),
                ])
                .strict(),
            )
            .max(GROUP_DISCUSSION_MAX_MEMBERS as f64),
        ),
        (
            "proposal",
            z::object([
                ("id", z::string().max(16)),
                ("botId", group_discussion_speaker_schema()),
                ("name", z::string().max(256)),
                ("text", z::string().max(GROUP_DISCUSSION_PROPOSAL_LIMIT as f64)),
            ])
            .strict()
            .optional(),
        ),
        ("notes", z::array(z::string().max(2000)).max(10)),
        ("remainingRounds", z::number().int().nonnegative()),
        ("topicQuote", z::string().max(4000).optional()),
        (
            "roomHistory",
            z::array(z::object([("authorName", z::string().max(256)), ("text", z::string().max(4000))]).strict()).max(200).optional(),
        ),
        // Target Hub stamped: the exact direct session receives signed discussion mail.
        ("peer", z::literal(true).optional()),
    ])
    .strict();
}
