//! `src/client-protocol/diagnostics.ts`
use tb_js::json::ValueExt;
use tb_js::{schema, time, z};

schema! {
    pub fn diagnostic_query_schema() = z::object([
        ("source", z::choice(["audit", "timeline"]).default("timeline")),
        ("type", z::string().trim().max(160).optional()),
        ("outcome", z::string().trim().max(80).optional()),
        ("channel", z::choice(["gateway", "lark", "telegram", "bus", "hub"]).optional()),
        ("chat", z::string().trim().max(200).optional()),
        ("search", z::string().trim().max(200).optional()),
        ("from", z::iso_datetime().optional()),
        ("to", z::iso_datetime().optional()),
        ("before", z::string().regex(r"^[a-f0-9]{32}$|^hub_[0-9]+$", "").optional()),
        ("limit", z::coerce_number().int().min(1).max(50).default(30)),
    ])
    .strict()
    .refine_with(&[], "invalid date range", |query| match (query.str_prop("from"), query.str_prop("to")) {
        (Some(from), Some(to)) => time::parse(from).zip(time::parse(to)).is_some_and(|(from, to)| from <= to),
        _ => true,
    });
    pub fn diagnostic_event_schema() = z::object([
        ("id", z::string()),
        ("timestamp", z::string()),
        ("type", z::string()),
        ("outcome", z::string()),
        ("channel", z::string()),
        ("conversation", z::string()),
        ("chatId", z::string().default("")),
        ("actor", z::string()),
        ("detail", z::string()),
        ("metadata", z::string()),
        ("truncated", z::boolean()),
    ]);
    pub fn diagnostic_page_schema() = z::object([
        ("events", z::array(diagnostic_event_schema()).max(50)),
        ("next", z::string().nullable()),
        ("generatedAt", z::iso_datetime()),
        ("total", z::number().int().nonnegative()),
        ("matched", z::number().int().nonnegative()),
        ("counts", z::record(z::string(), z::number().int().nonnegative())),
        ("lastSuccessAt", z::string().optional()),
        ("lastErrorAt", z::string().optional()),
        ("types", z::array(z::string())),
        ("outcomes", z::array(z::string())),
        ("channels", z::array(z::string())),
        ("warnings", z::array(z::string())),
        ("missing", z::boolean()),
        ("cursorExpired", z::boolean()),
    ]);
}
