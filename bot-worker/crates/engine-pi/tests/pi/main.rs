//! The Pi engine against fake Pi processes, ported from `tests/pi-*.test.ts`.
#![cfg(unix)]
mod adapter_bridge;
mod adapter_lifecycle;
mod adapter_live;
mod adapter_models;
mod adapter_native;
mod adapter_regressions;
mod adapter_steer;
mod adapter_turns;
mod bridge;
mod calls;
mod client;
mod commands;
mod common;
mod defaults;
mod fake_pi;
mod history;
mod literal;
mod prompt;
mod races;
mod search;
mod store;
mod title;
