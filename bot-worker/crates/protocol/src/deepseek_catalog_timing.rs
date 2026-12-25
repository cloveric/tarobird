//! `src/client-protocol/deepseek-catalog-timing.ts`
/// The first Windows catalog read may need to mirror the installed profile before it can launch DSH.
pub const DEEPSEEK_CATALOG_PREPARATION_MS: u64 = 60_000;
pub const DEEPSEEK_CATALOG_QUERY_MS: u64 = 30_000;
pub const DEEPSEEK_CATALOG_REFRESH_DEADLINE_MS: u64 = 12_000;
