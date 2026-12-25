//! `src/client-protocol/instance.ts`
use tb_js::json::ValueExt;
use tb_js::string::len16;
use tb_js::{schema, z};

pub const EXTERNAL_ROUTE_ALERT_UNCONFIGURED: &str = "route-alert.external-unconfigured.v1";

schema! {
    pub fn bot_runtime_status_schema() = z::object([
        ("engine", z::string().max(64)),
        ("model", z::string().max(512)),
        ("effort", z::string().max(32)),
        ("workspacePath", z::string().max(4096).optional()),
    ])
    .refine_with(&["model"], "Invalid input", |value| {
        matches!(value.str_prop("engine"), Some("pi" | "omp" | "opencode" | "deepseek"))
            || len16(value.str_prop("model").unwrap_or("")) <= 128
    });
}

/// Live acknowledgement that one dispatched input never crossed Gateway admission.
pub const DEFERRED_DELIVERY_CAPABILITY: &str = "deliveries.defer.v1";
