//! `src/client-protocol/group-schedules.ts`
use tb_js::{schema, z};

use crate::index::id_schema;

/// Hub → worker (`instance.ready`): an agent-mode schedule in a group room or
/// topic may fire as a visible room input (`groupSchedule.fire`) instead of a
/// private engine run. Workers without it, and Hubs without it, keep the
/// legacy cron run.
pub const GROUP_SCHEDULES_CAPABILITY: &str = "groups.schedules.v1";
/// The Hub has no matching, enabled registration for this job: it was made
/// in chat or by an older Host, changed outside the App, or turned off.
pub const GROUP_SCHEDULE_UNREGISTERED: &str = "group_schedule_unregistered";

schema! {
    pub fn group_schedule_fire_result_schema() = z::object([("messageId", id_schema()), ("duplicate", z::boolean())]);
    /// Hub-stamped on the delivery of a scheduled room input to its own Bot only.
    /// Never derived from text or a client message ID.
    pub fn group_schedule_turn_schema() = z::object([("jobId", z::string().regex(r"^[a-f0-9]{8}$", "")), ("fireId", z::string().min(1).max(128))]);
}
