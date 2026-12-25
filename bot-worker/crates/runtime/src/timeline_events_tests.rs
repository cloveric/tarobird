//! From `tests/timeline-events.test.ts`, by the results of the original.
use tb_js::json::{self, Value};
use tb_js::obj;
use tb_state::timeline_log::parse_timeline_events;

use super::*;
use crate::testing::{Temp, assert_same, local, recorded};

#[test]
fn every_kind_of_event_is_kept_and_described_as_by_the_original() {
    for case in recorded("timeline") {
        let event: EngineStreamEvent = serde_json::from_value(case[0].clone()).unwrap_or_else(|error| panic!("{}: {error}", case[0]));
        assert_eq!(should_persist_engine_timeline_event(&event), case[1] == Value::Bool(true), "{}", case[0]);
        assert_same(&case[0], &json::stringify(&engine_event_timeline_metadata(&event)), &json::stringify(&case[2]));
    }
}

#[test]
fn an_event_of_the_old_channel_name_is_written_for_the_app() {
    local(async {
        let state = Temp::new();
        let event =
            |channel: &str| -> TimelineEvent { serde_json::from_value(obj! { "type": "turn.started", "channel": channel, "outcome": "success" }).unwrap() };
        for channel in ["lark", "gateway", "bus"] {
            append_timeline_event_best_effort(state.path(), event(channel), TIMELINE_EVENT).await;
        }
        let written: Vec<_> = parse_timeline_events(&state.read("timeline.log.jsonl")).into_iter().map(|event| event.channel).collect();
        assert_eq!(written, [Some(TimelineChannel::Gateway), Some(TimelineChannel::Gateway), Some(TimelineChannel::Bus)]);
    });
}

#[test]
fn a_failed_write_is_only_logged() {
    local(async {
        let state = Temp::new();
        // A file where the folder of the Bot should be.
        let file = state.write("file", "kept");
        let event = serde_json::from_value(obj! { "type": "turn.started" }).unwrap();
        append_timeline_event_best_effort(&file, event, TIMELINE_EVENT).await;
        assert_eq!(state.read("file"), "kept");
    });
}
