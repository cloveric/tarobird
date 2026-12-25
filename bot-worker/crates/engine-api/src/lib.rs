//! The contract every engine adapter follows, ported from
//! `src/codex/adapter.ts`. The comments there explain the product rules; this
//! crate keeps the same names in Rust spelling.

mod adapter;
pub mod errors;
mod events;
mod types;

pub use adapter::*;
pub use events::*;
pub use types::*;
