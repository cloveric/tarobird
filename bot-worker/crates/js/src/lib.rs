//! The parts of the JavaScript runtime that the TypeScript Bot background
//! depends on for its observable behaviour: UTF-16 string positions, JSON text,
//! ECMAScript regular expressions, promises on one thread, abort signals and
//! schema validation. Everything here runs on one thread, like the original.

pub mod abort;
pub mod context;
mod date_parser;
pub mod error;
pub mod fs;
pub mod hash;
pub mod html;
pub mod json;
mod json_error;
mod names;
pub mod number;
pub mod object_order;
pub mod path;
pub mod promise;
pub mod regex;
pub mod string;
pub mod time;
pub mod timer;
pub mod z;

pub use abort::{AbortController, AbortSignal};
pub use context::{AsyncLocal, Snapshot};
pub use error::{JsError, Res};
pub use json::{Map, Value, json};
pub use promise::{Deferred, Promise, blocking, next_turn, spawn};
pub use regex::Regex;
/// For `names!`.
#[doc(hidden)]
pub use serde;

/// Process log. The parent keeps a redacted tail of stderr; stdout carries the
/// control channel and must never receive text.
#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => { eprintln!($($arg)*) };
}
