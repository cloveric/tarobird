//! Replays the results that bot-worker/vectors/gateway.ts recorded from the
//! TypeScript worker.
use tb_gateway::card_translator::translate_card;
use tb_js::json::ValueExt;
use tb_js::{Value, json, obj};

fn vectors() -> Value {
    json::parse(include_str!("../../../vectors/gateway.json")).unwrap()
}

/// The worker runs on a thread with this much stack, see `main.rs`.
#[test]
fn cards_translate_alike() {
    std::thread::Builder::new().stack_size(tb_gateway::STACK_BYTES).spawn(translate_all).unwrap().join().unwrap();
}

fn translate_all() {
    for case in vectors()["cards"].as_array().unwrap() {
        let input = if case["input"] == "20001 dividers" {
            obj! { "elements": vec![obj! { "tag": "hr" }; 20_001] }
        } else {
            case["input"].clone()
        };
        let mut warnings = Vec::new();
        let translated = translate_card(&input, |warning| warnings.push(obj! { "path": warning.path, "kind": warning.kind, "name": warning.name }));
        let shown = json::stringify(&input).chars().take(300).collect::<String>();
        match translated {
            Ok(block) => {
                assert_eq!(json::stringify(&block), json::stringify(&case["block"]), "{shown}");
                assert_eq!(Value::from(warnings), case["warnings"], "{shown}");
            }
            Err(error) => {
                let expected = case.str_prop("error").unwrap_or("translated");
                assert!(expected == "invalid" || error.message() == expected, "{shown}: {}", error.message());
            }
        }
    }
}
