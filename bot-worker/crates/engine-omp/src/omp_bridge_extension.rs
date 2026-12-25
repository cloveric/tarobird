//! `src/codex/omp-bridge-extension.ts`: the names the Host shares with the
//! approval bridge extension for oh-my-pi (`omp --extension <path>`).
//!
//! The extension itself runs inside omp's own process and stays the packaged
//! JavaScript file. It connects once to the Host's private local socket,
//! authenticates with a one-time token, and enforces fail-closed `tool_call`
//! approval gating when the Host policy has `gate === true`
//! (`approvalMode === "normal"`).

pub const OMP_BRIDGE_ENDPOINT_ENV: &str = "TAROBIRD_OMP_BRIDGE_ENDPOINT";
pub const OMP_BRIDGE_TOKEN_ENV: &str = "TAROBIRD_OMP_BRIDGE_TOKEN";
pub const OMP_BRIDGE_PROTOCOL: u32 = 1;

/// `builtin`: implemented by omp itself under its canonical `builtin:<name>`
/// path; `other`: anything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OmpBridgeToolOrigin {
    Builtin,
    Other,
}
