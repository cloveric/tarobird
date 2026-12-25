//! Delivery of answers to the App: `src/core/delivery.ts` and what belongs to
//! it. Built on `tb-core-api`; used by the message handler, the commands, the
//! card actions, the scheduler and the App connection.
//!
//! This program only serves the App, so the parts of the originals that need a
//! Feishu/Lark channel are left out: image keys, image cards, card splitting,
//! documents, mentions and permission cards. What the App shows instead is
//! kept exactly, including the messages for tools it does not offer.

pub mod app_delivery;
pub mod approval_hook;
pub mod background_task_delivery;
pub mod card_delivery;
pub mod delivery;
pub mod delivery_followup;
pub mod delivery_recovery;
pub mod engine_question;
pub mod errors;
pub mod files;
pub mod redaction;
pub mod shared;
pub mod stale_response_guard;
pub mod teamwork_background_answer;
pub mod video_delivery;
