//! `src/client-protocol/bot-restart.ts`
use tb_js::{schema, z};

schema! {
    pub fn restart_blocker_schema() = z::object([
        (
            "type",
            z::choice([
                "run",
                "approval",
                "async_question",
                "native_choice",
                "batch",
                "queue",
                "cron",
                "bus",
                "transport",
                "native_work",
            ]),
        ),
        ("count", z::number().int().positive().int()),
    ])
    .strict();
}
