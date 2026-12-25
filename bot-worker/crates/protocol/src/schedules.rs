//! `src/client-protocol/schedules.ts`
use tb_js::z::Schema;
use tb_js::{schema, z};

use crate::index::id_schema;

schema! {
    pub fn schedule_timing_schema() = z::tagged(
        "kind",
        [
            z::object([("kind", z::literal("cron")), ("expression", z::string().trim().min(1).max(120))]).strict(),
            z::object([("kind", z::literal("once")), ("at", z::string().trim().min(1).max(120))]).strict(),
        ],
    );
    pub fn schedule_settings_schema() = z::object([
        ("title", z::string().trim().min(1).max(200)),
        ("prompt", z::string().trim().min(1).max(4000)),
        ("timezone", z::string().trim().min(1).max(100)),
        ("timing", schedule_timing_schema()),
        ("sessionMode", z::choice(["new_per_run", "reuse"])),
    ])
    .strict();
}

fn base() -> [(&'static str, Schema); 2] {
    [("requestId", id_schema()), ("conversationId", id_schema())]
}

fn existing() -> [(&'static str, Schema); 4] {
    let [request, conversation] = base();
    [request, conversation, ("id", z::string().regex(r"^[a-f0-9]{8}$", "")), ("expectedUpdatedAt", z::string().datetime(false))]
}

schema! {
    pub fn schedule_mutation_schema() = z::tagged(
        "action",
        [
            z::object(base()).extend([("action", z::literal("create")), ("settings", schedule_settings_schema())]).strict(),
            z::object(existing()).extend([("action", z::literal("update")), ("settings", schedule_settings_schema())]).strict(),
            z::object(existing()).extend([("action", z::literal("enabled")), ("enabled", z::boolean())]).strict(),
            z::object(existing()).extend([("action", z::literal("remove"))]).strict(),
        ],
    );
    pub fn scheduled_task_schema() = schedule_settings_schema().extend([
        // Legacy stores allow one-shot jobs without targetAt. Keep those visible for
        // repair/removal; the mutation schema above still requires a nonempty time.
        ("timing", z::union([schedule_timing_schema(), z::object([("kind", z::literal("once")), ("at", z::literal(""))]).strict()])),
        ("validationError", z::literal("missing_run_time").optional()),
        ("id", z::string()),
        ("conversationId", id_schema()),
        ("enabled", z::boolean()),
        ("updatedAt", z::string()),
        ("nextRunAt", z::string().nullable()),
        ("lastRunAt", z::string().nullable()),
        ("lastError", z::string().nullable()),
        ("deliveryMode", z::choice(["agent", "notify"])),
    ]);
}
