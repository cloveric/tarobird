//! The constants of `pi-bridge-extension.ts`, the TaroBird bridge extension.
//! The extension itself is JavaScript: Pi loads it with `-e <path>` inside its
//! own process, so the packaged file is used as it is (see
//! `resolve_pi_bridge_extension_path`).
pub const PI_BRIDGE_ENDPOINT_ENV: &str = "TAROBIRD_PI_BRIDGE_ENDPOINT";
pub const PI_BRIDGE_TOKEN_ENV: &str = "TAROBIRD_PI_BRIDGE_TOKEN";
pub const PI_BRIDGE_COMMAND: &str = "tarobird-bridge";
pub const PI_BRIDGE_PROTOCOL: i32 = 1;
