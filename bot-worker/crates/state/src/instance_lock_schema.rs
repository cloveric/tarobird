use tb_js::{Value, schema, z};

use crate::dates::is_date;

fn lower(value: Value) -> Value {
    match value {
        Value::String(text) => text.to_lowercase().into(),
        other => other,
    }
}

schema! {
    // An invalid optional identity must not make an otherwise live legacy lock
    // look corrupt and therefore recoverable.
    pub fn boot_id_schema() = z::string()
        .regex("^(?:linux|darwin):[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$", "i").transform(lower).optional().catch_undefined();
    pub fn process_birth_schema() = z::string().regex(r"^(?:win32|linux|darwin):\d{1,20}$", "").optional().catch_undefined();
    pub fn machine_id_schema() = z::string()
        .regex("^win32:[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$", "i").transform(lower).optional().catch_undefined();
    pub fn instance_lock_record_schema() = z::object([
        ("pid", z::number().int().positive()),
        ("token", z::string().min(1)),
        ("acquiredAt", z::string().refine_with(&[], "must be a valid ISO-8601 timestamp", |value| value.as_str().is_some_and(is_date))),
        ("bootId", boot_id_schema()),
        ("processBirth", process_birth_schema()),
        ("machineId", machine_id_schema()),
    ]).passthrough();
}
