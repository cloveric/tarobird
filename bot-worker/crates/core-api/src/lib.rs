//! What the App connection (`tb-gateway`), the message core (`tb-core`) and the
//! engine bridge (`tb-runtime`) need to know about each other:
//! `src/core/types.ts`, `src/core/runtime.ts` and the input types of
//! `src/runtime/bridge.ts`.
//!
//! This program only serves the App. Parts of the originals that exist for
//! other channels are left out: `managedCards`, `resolveMentions`,
//! `fetchCardContent`, `appInfo`, `meetingSupport` and `commentClient` are
//! never set by the App connection, and `createChat`, `createDocument` and
//! `detectLarkCli` always report that they are unavailable. Code behind them
//! cannot run here.

pub mod bridge;
pub mod card;
pub mod channel;
pub mod runtime;
pub mod shared_map;

pub use bridge::*;
pub use card::*;
pub use channel::*;
pub use runtime::*;
pub use shared_map::SharedMap;
