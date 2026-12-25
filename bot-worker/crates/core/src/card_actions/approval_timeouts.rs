//! `src/core/shared/approval-timeouts.ts`: the approval window and the waits
//! that depend on it.

/// How long a pending approval waits for someone.
pub use tb_media::shared::approval_timeouts::CORE_APPROVAL_TIMEOUT_MS;

/// A client that waits for the decision over a connection must outlast it.
pub const APPROVAL_BRIDGE_FETCH_TIMEOUT_MS: u64 = 31 * 60 * 1000;
