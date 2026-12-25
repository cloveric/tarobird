use tb_js::schema;
use tb_js::z;

use crate::dates::iso_timestamp;

schema! {
    pub fn paired_user_schema() = z::object([
        ("telegramUserId", z::number().int()),
        ("telegramChatId", z::number().int()),
        ("pairedAt", iso_timestamp()),
    ]).passthrough();
    pub fn pending_pair_schema() = z::object([
        ("code", z::string()),
        ("telegramUserId", z::number().int()),
        ("telegramChatId", z::number().int()),
        ("expiresAt", iso_timestamp()),
    ]).passthrough();
    pub fn access_state_schema() = z::object([
        ("schemaVersion", z::number().int().optional()),
        ("multiChat", z::boolean().optional().default(false)),
        ("policy", z::choice(["pairing", "allowlist"])),
        ("pairedUsers", z::array(paired_user_schema())),
        ("allowlist", z::array(z::number().int())),
        ("pendingPairs", z::array(pending_pair_schema())),
    ]).passthrough();
}
