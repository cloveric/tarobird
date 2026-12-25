//! `src/client-protocol/dashboard.ts`
use tb_js::{schema, z};

schema! {
    fn count() = z::number().int().nonnegative();
    fn text() = z::string();
    fn nullable_text() = text().nullable();
    pub fn dashboard_usage_bucket_schema() = z::object([
        ("estimatedCostUsd", z::number().nonnegative().optional()),
        ("estimateRatesDate", z::string().max(10).optional()),
        ("estimatedRequestCount", count().optional()),
        ("reportedCostRequestCount", count().optional()),
        ("unpricedRequestCount", count().optional()),
        ("totalInputTokens", count()),
        ("totalOutputTokens", count()),
        ("totalCachedTokens", count()),
        ("totalCostUsd", z::number().nonnegative()),
        ("requestCount", count()),
        ("unmeteredRequestCount", count()),
        ("lastUpdatedAt", text()),
    ]);
    fn live_schema() = z::object([
        ("sampledAt", z::iso_datetime()),
        ("activeCount", count()),
        ("active", z::array(z::object([("conversation", text()), ("startedAt", nullable_text())]))),
        ("queued", count()),
        ("approvals", count()),
        ("choices", count()),
        ("batches", count()),
        ("schedulerAvailable", z::boolean()),
    ]);
    pub fn bot_dashboard_schema() = z::object([
        ("generatedAt", z::iso_datetime()),
        ("live", live_schema().nullable()),
        (
            "config",
            z::object([
                ("engine", nullable_text()),
                ("model", nullable_text()),
                ("effort", nullable_text()),
                ("approvalMode", nullable_text()),
                ("permissionLabel", z::string().optional()),
                ("budgetUsd", z::number().positive().nullable()),
            ])
            .nullable(),
        ),
        ("sessions", count().nullable()),
        (
            "usage",
            z::object([
                ("source", z::choice(["current", "last-good"])),
                ("total", dashboard_usage_bucket_schema()),
                ("daily", z::record(text(), dashboard_usage_bucket_schema())),
                ("monthly", z::record(text(), dashboard_usage_bucket_schema())),
            ])
            .nullable(),
        ),
        (
            "cron",
            z::array(z::object([
                ("id", text()),
                ("title", text()),
                ("channel", text()),
                ("conversation", text()),
                ("kind", z::choice(["once", "recurring"])),
                ("enabled", z::boolean()),
                ("schedule", text()),
                ("timezone", nullable_text()),
                ("nextRunAt", nullable_text()),
                ("lastRunAt", nullable_text()),
                ("lastSuccessAt", nullable_text()),
                ("lastError", nullable_text()),
                ("failureCount", count()),
                ("maxFailures", count()),
                ("prompt", text()),
                ("sessionMode", text()),
                ("deliveryMode", text()),
                ("mute", z::boolean()),
                ("silent", z::boolean()),
                ("timeoutMins", count()),
                ("history", z::array(z::object([("ranAt", text()), ("success", z::boolean()), ("error", nullable_text())]))),
            ]))
            .nullable(),
        ),
        (
            "crew",
            z::object([
                ("runId", text()),
                ("workflow", text()),
                ("status", text()),
                ("currentStage", text()),
                ("coordinator", text()),
                ("chatId", text()),
                ("prompt", text()),
                ("updatedAt", text()),
                ("lastError", nullable_text()),
                (
                    "stages",
                    z::array(z::object([
                        ("stage", text()),
                        ("status", text()),
                        ("updatedAt", text()),
                        ("detail", nullable_text()),
                        ("verdict", nullable_text()),
                        ("revisionCount", count().nullable()),
                    ])),
                ),
            ])
            .nullable(),
        ),
        ("warnings", z::array(text())),
    ]);
}
