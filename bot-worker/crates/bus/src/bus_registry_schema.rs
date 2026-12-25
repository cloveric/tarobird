//! `src/bus/bus-registry-schema.ts`
use tb_js::{schema, z};
use tb_state::dates::iso_timestamp;

schema! {
    pub fn bus_registry_entry_schema() = z::object([
        ("port", z::number().int().positive().max(65535)),
        ("pid", z::number().int().positive()),
        ("secret", z::string()),
        ("updatedAt", iso_timestamp()),
    ]).passthrough();
}
