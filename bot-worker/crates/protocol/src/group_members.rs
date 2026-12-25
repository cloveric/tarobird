//! `src/client-protocol/group-members.ts`
use tb_js::{schema, z};

schema! {
    fn id() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
    fn member_key() = z::string().min(1).max(260).regex(r"^[A-Za-z0-9_.:-]+$", "");
}

pub const GROUP_MAX_TOTAL_MEMBERS: usize = 32;
pub const GROUP_AVATAR_LIMIT: usize = 9;

schema! {
    pub fn remote_group_avatar_member_schema() = z::object([
        ("memberKey", z::string().regex(r"^remote:[A-Za-z0-9_-]{1,128}:[A-Za-z0-9_-]{1,128}$", "")),
        ("preset", z::string().max(64).optional()),
        ("profile", z::object([("hostId", z::string().regex(r"^hub_[a-f0-9]{64}$", "")), ("botId", id())]).strict().optional()),
    ])
    .strict();
    pub fn group_local_session_dispatch_schema() = z::object([
        ("projectAssignments", z::literal(true).optional()),
        ("roomMembers", z::array(z::string().max(256)).max(GROUP_MAX_TOTAL_MEMBERS as f64).optional()),
        (
            "roomMember",
            z::object([
                ("name", z::string().max(256)),
                ("hostName", z::string().max(256)),
                ("memberKey", member_key().optional()),
                ("botId", id().optional()),
            ])
            .strict()
            .optional(),
        ),
        ("sessionId", id()),
        ("taskId", z::string().regex(r"^gho_[a-f0-9]{32}$", "").optional()),
        ("peerTask", z::literal(true).optional()),
        ("sessionTitle", z::string().max(256)),
        ("groupTitle", z::string().max(256)),
        ("workspacePath", z::string().max(4096).optional()),
        (
            "contextMessages",
            z::array(
                z::object([
                    ("seq", z::number().int().nonnegative()),
                    ("authorName", z::string().max(256)),
                    ("text", z::string().max(32_000)),
                    ("createdAt", z::number().int()),
                ])
                .strict(),
            )
            .max(200)
            .optional(),
        ),
    ])
    .strict();
}
