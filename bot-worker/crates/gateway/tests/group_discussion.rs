//! Discussion turns read, hide and quote text like the TypeScript worker, for
//! the results recorded by bot-worker/vectors/group-discussion.ts.
use tb_engine_api::EngineStreamEvent;
use tb_gateway::group_discussion::{
    GroupDiscussionEventFilter, bounded_report_text, group_discussion_instructions, group_discussion_prompt, group_discussion_reference,
    is_group_discussion_prompt, parse_group_stance, split_group_discussion_output,
};
use tb_js::json::ValueExt;
use tb_js::string::index16;
use tb_js::{Value, json, obj};

fn recorded(kind: &str) -> Vec<Value> {
    let all = json::parse(include_str!("../../../vectors/group-discussion.json")).unwrap();
    all[kind].as_array().unwrap().clone()
}

fn event_value(event: &EngineStreamEvent) -> Value {
    json::parse(&serde_json::to_string(event).unwrap()).unwrap()
}

#[test]
fn reads_and_hides_positions() {
    for case in recorded("outputs") {
        let text = case.str_prop("text").unwrap();
        let split = split_group_discussion_output(text);
        let controls: Vec<Value> = split
            .controls
            .iter()
            .map(|block| {
                obj! { "start": index16(text, block.start), "body": block.body.as_str(), "canonical": block.canonical, "end" ?: block.end.map(|end| index16(text, end)) }
            })
            .collect();
        assert_eq!(split.text, case["split"]["text"], "{text:?}");
        assert_eq!(Value::from(controls), case["split"]["controls"], "{text:?}");
        let parsed = parse_group_stance(text);
        let shown = obj! { "text": parsed.text, "stance" ?: parsed.stance, "invalid" ?: parsed.invalid.then_some(true) };
        assert_eq!(shown, case["stance"], "{text:?}");
    }
}

#[test]
fn filters_streams_event_by_event() {
    for case in recorded("streams") {
        let mut filter = GroupDiscussionEventFilter::new();
        for (index, event) in case["input"].as_array().unwrap().iter().enumerate() {
            let event: EngineStreamEvent = serde_json::from_value(event.clone()).unwrap();
            let shown: Vec<Value> = filter.filter(event).iter().map(event_value).collect();
            assert_eq!(Value::from(shown), case["output"][index], "event {index} of {}", json::stringify(&case["input"]));
        }
    }
}

#[test]
fn quotes_other_members() {
    for case in recorded("prompts") {
        let input = &case["input"];
        assert_eq!(group_discussion_prompt(input), case["prompt"]);
        assert_eq!(group_discussion_reference(input), case["reference"]);
        assert_eq!(group_discussion_instructions(input), case["instructions"]);
    }
    for case in recorded("headers") {
        assert_eq!(is_group_discussion_prompt(case.str_prop("text").unwrap()), case["result"].as_bool().unwrap());
    }
    for case in recorded("reports") {
        let (text, truncated) = bounded_report_text(case.str_prop("text").unwrap());
        assert_eq!(obj! { "text": text, "truncated" ?: truncated.then_some(true) }, case["result"]);
    }
}
