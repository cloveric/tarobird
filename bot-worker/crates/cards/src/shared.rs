//! `src/core/shared`: the tags an engine writes into its answer and the texts
//! of command replies. They are in `tb_media`; `artifact-delivery.ts` serves
//! only Feishu and the tests.
pub use tb_media::shared::{approval_timeouts, cron_tags, delivery_tags, tool_tags};
