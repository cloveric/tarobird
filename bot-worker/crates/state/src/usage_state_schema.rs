use tb_js::schema;
use tb_js::z::{self, Schema};

use crate::dates::iso_timestamp;

fn count() -> Schema {
    z::number().int().nonnegative()
}

fn usage_timestamp() -> Schema {
    z::union([z::literal(""), iso_timestamp()])
}

schema! {
    pub fn usage_bucket_schema() = z::object([
        ("estimatedCostUsd", z::number().nonnegative().optional()),
        ("estimateRatesDate", z::string().optional()),
        ("estimatedRequestCount", count().optional()),
        ("reportedCostRequestCount", count().optional()),
        ("unpricedRequestCount", count().optional()),
        ("totalInputTokens", count()),
        ("totalOutputTokens", count()),
        ("totalCachedTokens", count()),
        ("totalCostUsd", z::number().nonnegative()),
        ("requestCount", count()),
        ("unmeteredRequestCount", count().optional()),
        ("lastUpdatedAt", usage_timestamp()),
    ]).passthrough();
    pub fn usage_record_schema() = usage_bucket_schema().extend([
        ("daily", z::record(z::string(), usage_bucket_schema()).optional()),
        ("monthly", z::record(z::string(), usage_bucket_schema()).optional()),
    ]);
}
