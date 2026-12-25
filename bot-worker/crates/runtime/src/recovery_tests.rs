//! From `tests/core-recovery.test.ts`; the rest pins the bounded reading and
//! the pairing rules.
use tb_js::json::Value;
use tb_js::{json, obj};
use tb_state::timeline_log::parse_timeline_events;

use super::*;
use crate::testing::{Temp, local};

const LOG: &str = "timeline.log.jsonl";

/// One log line; `message` is left out of the metadata when empty.
fn line(at: &str, kind: &str, outcome: &str, key: &str, message: &str) -> String {
    let metadata = obj! {
        "attachments": 0, "bridgeChatType": "private", "extra": "not copied",
        "larkMessageId" ?: (!message.is_empty()).then_some(message), "larkChatId": "oc_chat",
    };
    let event = obj! {
        "timestamp": at, "type": kind, "channel": "gateway", "chatId": 1_085_422_826, "userId": 1_159_253_041,
        "conversationKey": key, "outcome": outcome, "metadata": metadata,
    };
    format!("{}\n", json::stringify(&event))
}
fn accepted(at: &str, key: &str, message: &str) -> String {
    line(at, "input.received", "accepted", key, message)
}
fn completed(at: &str, key: &str, message: &str) -> String {
    line(at, "turn.completed", "success", key, message)
}

/// The message ids recovery closed, in the order of the log.
fn closed(state: &Temp) -> Vec<String> {
    parse_timeline_events(&state.read(LOG))
        .into_iter()
        .filter(|event| event.outcome.as_deref() == Some("interrupted"))
        .filter_map(|event| core_message_id(&event).map(str::to_owned))
        .collect()
}

fn recover(state: &Temp) -> usize {
    local(recover_interrupted_core_turns(state.path(), "fixture")).unwrap()
}

#[test]
fn returns_nothing_without_a_log_and_joins_rotations_oldest_first() {
    let state = Temp::new();
    let path = state.join(LOG);
    let tail = |options| local(read_rotated_log_file_tail(&path, options)).unwrap();
    assert_eq!(tail(LogTailOptions::default()), None);
    assert_eq!(recover(&state), 0);
    assert!(!std::path::Path::new(&path).exists());

    state.write("timeline.log.jsonl.2", "oldest\n");
    state.write("timeline.log.jsonl.1", "older\n");
    state.write(LOG, "current\n");
    assert_eq!(tail(LogTailOptions::default()).as_deref(), Some("oldest\n\nolder\n\ncurrent\n"));
}

#[test]
fn recovers_an_input_that_rotated_out_of_the_current_timeline() {
    let state = Temp::new();
    // Both turns were accepted before the 10 MB rotation; only om_done got its
    // terminal event, which landed in the new current file after rotation.
    let rotated = accepted("2026-07-01T09:00:00.000Z", "lark:oc_chat", "om_done") + &accepted("2026-07-01T09:00:05.000Z", "lark:oc_chat", "om_orphan");
    state.write("timeline.log.jsonl.1", rotated);
    state.write(LOG, completed("2026-07-01T09:01:00.000Z", "lark:oc_chat", "om_done"));

    assert_eq!(recover(&state), 1);
    let log = state.read(LOG);
    let mut written = json::parse(log.lines().last().unwrap()).unwrap();
    let timestamp = written.as_object_mut().unwrap().shift_remove("timestamp");
    assert!(timestamp.and_then(|at| at.as_str().and_then(tb_js::time::parse)).is_some());
    let expected = r#"{"type":"turn.completed","instanceName":"fixture","channel":"gateway","chatId":1085422826,"userId":1159253041,"conversationKey":"lark:oc_chat","outcome":"interrupted","detail":"service restarted before accepted turn reached a terminal state","metadata":{"larkChatId":"oc_chat","larkMessageId":"om_orphan","bridgeChatType":"private","attachments":0,"phase":"startup-recovery","acceptedAt":"2026-07-01T09:00:05.000Z"}}"#;
    assert_eq!(written, json::parse(expected).unwrap());
    // The turn whose start rotated out but whose terminal event exists in the
    // current file must pair across files instead of being falsely recovered.
    assert_eq!(closed(&state), ["om_orphan"]);
    // The next start finds nothing to do.
    assert_eq!(recover(&state), 0);
}

#[test]
fn events_of_the_old_channel_name_are_closed_under_the_app_channel() {
    let state = Temp::new();
    state.write(LOG, accepted("2026-07-01T09:00:00.000Z", "lark:gw_a", "om_1").replace("\"gateway\"", "\"lark\""));
    assert_eq!(recover(&state), 1);
    let events = parse_timeline_events(&state.read(LOG));
    assert_eq!(events[1].channel, Some(TimelineChannel::Gateway));
}

#[test]
fn an_old_command_event_without_a_message_id_closes_the_oldest_input() {
    let state = Temp::new();
    let at = "2026-07-01T09:00:00.000Z";
    let handled = line(at, "command.handled", "success", "lark:a", "");
    // The second conversation has no terminal event; the third has one that
    // arrives before its input.
    state.write(
        LOG,
        accepted(at, "lark:a", "a1")
            + &accepted(at, "lark:a", "a2")
            + &handled
            + &accepted(at, "lark:b", "b1")
            + &completed(at, "lark:c", "c1")
            + &accepted(at, "lark:c", "c1"),
    );
    assert_eq!(recover(&state), 2);
    assert_eq!(closed(&state), ["a2", "b1"]);
}

#[test]
fn an_input_that_was_accepted_twice_is_closed_once() {
    let state = Temp::new();
    let at = "2026-07-01T09:00:00.000Z";
    state.write(
        LOG,
        accepted(at, "lark:a", "a1")
            + &accepted(at, "lark:a", "a1")
            + &accepted(at, "lark:b", "b1")
            + &accepted(at, "lark:b", "b1")
            + &completed(at, "lark:b", "b1"),
    );
    assert_eq!(recover(&state), 1);
    assert_eq!(closed(&state), ["a1"]);
}

#[test]
fn inputs_of_other_channels_and_inputs_without_an_id_are_left_alone() {
    let state = Temp::new();
    let at = "2026-07-01T09:00:00.000Z";
    let bus = accepted(at, "lark:a", "a1").replace("\"gateway\"", "\"bus\"");
    let blank = accepted(at, "lark:a", "   ");
    let null = accepted(at, "lark:a", "n1").replace("\"larkMessageId\":\"n1\"", "\"larkMessageId\":null,\"messageId\":\"plain\"");
    state.write(LOG, bus + &blank + &accepted(at, "lark:a", "") + "{broken input.received\n" + &null);
    assert_eq!(recover(&state), 1);
    assert_eq!(parse_timeline_events(&state.read(LOG)).last().unwrap().metadata.as_ref().unwrap()["messageId"], "plain");
}

#[test]
fn a_window_reads_back_until_it_is_covered_whatever_its_size() {
    let state = Temp::new();
    let path = state.join(LOG);
    let at = |hour: usize| format!("2026-07-01T{hour:02}:00:00.000Z");
    for (suffix, hour) in [("", 12), (".1", 9), (".2", 6), (".3", 3)] {
        state.write(&format!("{LOG}{suffix}"), format!("\n  \n{}", accepted(&at(hour), "lark:a", &format!("m{hour}"))));
    }
    let hours = |options: LogTailOptions| -> Vec<String> {
        let text = local(read_rotated_log_file_tail(&path, options)).unwrap().unwrap();
        parse_timeline_events(&text).iter().filter_map(|event| core_message_id(event).map(str::to_owned)).collect()
    };
    let since = |hour: usize| LogTailOptions { since_ms: tb_js::time::parse(&at(hour)), max_bytes: Some(1), ..LogTailOptions::default() };
    // Two files are always read, so a start that rotated out is still paired.
    assert_eq!(hours(since(12)), ["m9", "m12"]);
    assert_eq!(hours(since(9)), ["m9", "m12"]);
    assert_eq!(hours(since(8)), ["m6", "m9", "m12"]);
    assert_eq!(hours(since(1)), ["m3", "m6", "m9", "m12"]);
    // Without a window the budget decides.
    assert_eq!(hours(LogTailOptions { max_bytes: Some(1), ..LogTailOptions::default() }), ["m9", "m12"]);
    assert_eq!(hours(LogTailOptions { max_bytes: Some(1), min_files: Some(1), ..LogTailOptions::default() }), ["m12"]);
    assert_eq!(hours(LogTailOptions::default()).len(), 4);
    // A chunk whose first line cannot be read does not cover the window, even
    // when a later line would.
    state.write("timeline.log.jsonl.1", format!("cut off\n{}", accepted(&at(0), "lark:a", "m0")));
    assert_eq!(hours(since(8)), ["m6", "m0", "m12"]);
    // A rotation that is missing is skipped.
    std::fs::remove_file(state.join("timeline.log.jsonl.1")).unwrap();
    assert_eq!(hours(since(8)), ["m6", "m12"]);
}

#[test]
fn a_log_that_cannot_be_read_is_an_error() {
    let state = Temp::new();
    std::fs::create_dir(state.join(LOG)).unwrap();
    let error = local(recover_interrupted_core_turns(state.path(), "fixture")).unwrap_err();
    assert!(error.has_code("EISDIR"), "{error:?}");
}

#[test]
fn copies_only_the_delivery_fields_in_their_order() {
    let source = json::parse(r#"{"attachments":null,"messageId":"m","secret":"x","sourceChatId":"s"}"#).unwrap();
    let copied = copy_core_timeline_metadata(source.as_object());
    assert_eq!(json::stringify(&Value::Object(copied)), r#"{"sourceChatId":"s","messageId":"m","attachments":null}"#);
    assert!(copy_core_timeline_metadata(None).is_empty());
}

#[test]
fn closes_the_turns_the_original_closes_with_the_same_lines() {
    for (index, case) in crate::testing::recorded("recovery").iter().enumerate() {
        let state = Temp::of(case);
        let before = state.read(LOG).len();
        let recovered = recover(&state);
        let written: Vec<Value> = state.read(LOG)[before..]
            .lines()
            .map(|line| {
                let (time, rest) = line.split_once("\",").unwrap();
                assert!(time.starts_with("{\"timestamp\":\"2"), "{line}");
                format!("{{\"timestamp\":\"<now>\",{rest}").into()
            })
            .collect();
        let port = obj! { "recovered": recovered, "written": written };
        let original = obj! { "recovered": case["recovered"].clone(), "written": case["written"].clone() };
        crate::testing::assert_same(format_args!("case {index}"), &json::stringify(&port), &json::stringify(&original));
    }
}
