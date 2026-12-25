//! `routeAlertSchema` of `src/hub/route-monitor.ts`: the Hub reports a remote
//! address of the Host that stopped answering.
use tb_js::{schema, z};
use tb_protocol::index::id_schema;
use tb_protocol::routes::route_name_schema;

schema! {
    pub fn route_alert_schema() = z::object([
        ("id", id_schema()),
        ("route", route_name_schema()),
        ("label", z::string().max(40).optional()),
        ("url", z::string().url().optional()),
        ("since", z::number().int().nonnegative()),
        ("text", z::string().max(1000)),
    ])
    .strict();
}
