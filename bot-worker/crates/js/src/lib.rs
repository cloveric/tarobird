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
/// control channel and must never receive text. Like `console.error` this never
/// fails: `eprintln!` would panic once the Hub that read the log is gone, and
/// the worker could no longer stop its engines.
#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => { $crate::log_line(&mut ::std::io::stderr(), ::std::format_args!($($arg)*)) };
}

#[doc(hidden)]
pub fn log_line(log: &mut dyn std::io::Write, text: std::fmt::Arguments<'_>) {
    let _ = log.write_all(format!("{text}\n").as_bytes());
}

#[cfg(test)]
mod tests {
    struct Closed;
    impl std::io::Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_log_without_a_reader_ends_nothing() {
        super::log_line(&mut Closed, format_args!("{} lines", 2));
        let mut log = Vec::new();
        super::log_line(&mut log, format_args!("{} lines", 2));
        assert_eq!(log, b"2 lines\n");
    }
}
