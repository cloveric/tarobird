//! Ported from `tests/core-service-compat.test.ts`, `core-steer.test.ts`,
//! `core-audit-fixes.test.ts`, `core-audit3-fixes.test.ts`,
//! `core-history-boundaries.test.ts` and `audio-recording-vs-upload.test.ts`,
//! as far as they check what happens before a message's turn. The turn itself
//! is injected.
mod accept;
mod batch;
mod queue;
mod shared;
mod vectors;
