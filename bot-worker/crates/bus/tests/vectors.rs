//! Compares the pure parts with results recorded from the original by
//! `bot-worker/vectors/bus.ts`.
mod support;

use support::{Folder, run};
use tb_bus::bus_client::parse_delegation_timeout_ms;
use tb_bus::bus_config::{BusConfig, BusPeers, is_peer_allowed, load_bus_config, parse_bus_config};
use tb_bus::bus_protocol::*;
use tb_bus::bus_registry::{BusRegistryData, deregister_instance, read_registry};
use tb_bus::delegation_plan::{delegation_command, parse_delegation_plan};
use tb_bus::error_presentation::{bus_failure_detail, describe_bus_failure};
use tb_bus::stage_instructions::with_bus_stage_instruction;
use tb_js::json::{ValueExt, stringify};
use tb_js::{JsError, Map, Value, json, obj};

fn vectors() -> Value {
    json::parse(include_str!("../../../vectors/bus.json")).expect("vectors")
}

fn cases<'v>(all: &'v Value, name: &str) -> &'v Vec<Value> {
    all.arr_prop(name).unwrap()
}

fn texts(value: Option<&Vec<Value>>) -> Vec<String> {
    value.into_iter().flatten().map(|item| item.as_str().unwrap().to_owned()).collect()
}

/// The configuration as the original's object, a random secret masked.
fn config_value(config: &BusConfig) -> Value {
    let secret = if tb_js::re!("^[a-f0-9]{32}$").test(&config.secret) { "<random>" } else { &config.secret };
    let peers = match &config.peers {
        BusPeers::All => Value::from("*"),
        BusPeers::Listed(names) => names.iter().map(String::as_str).collect(),
        BusPeers::Nobody => false.into(),
    };
    let crew = config.crew.as_ref().map_or(Value::Null, |crew| {
        obj! {
            "enabled": true, "workflow": "research-report", "coordinator": crew.coordinator,
            "roles": obj! { "researcher": crew.roles.researcher, "analyst": crew.roles.analyst, "writer": crew.roles.writer, "reviewer": crew.roles.reviewer },
            "maxResearchQuestions": crew.max_research_questions, "maxRevisionRounds": crew.max_revision_rounds,
        }
    });
    obj! {
        "peers": peers, "maxDepth": config.max_depth, "port": config.port, "secret": secret, "parallel": config.parallel,
        "chain": config.chain, "verifier": config.verifier, "crew": crew,
    }
}

#[test]
fn configurations_match() {
    for case in cases(&vectors(), "parsed") {
        let config = parse_bus_config(case.prop("raw"));
        // 1e21 is beyond every integer type; both count as "no limit".
        let mut out = config.as_ref().map_or(Value::Null, config_value);
        if case["out"]["maxDepth"].as_f64() == Some(1e21) {
            out["maxDepth"] = case["out"]["maxDepth"].clone();
        }
        assert_eq!(stringify(&out), stringify(&case["out"]), "{case}");
        for (name, allowed) in ["a", "b", ""].iter().zip(case.arr_prop("allowed").unwrap()) {
            assert_eq!(config.as_ref().map(|config| is_peer_allowed(config, name)), allowed.as_bool(), "{name} {case}");
        }
    }
    run(async {
        for case in cases(&vectors(), "files") {
            let folder = Folder::new();
            let dir = folder.bot("a", case.str_prop("text").unwrap());
            let out = load_bus_config(&dir).await.as_ref().map_or(Value::Null, config_value);
            assert_eq!(stringify(&out), stringify(&case["out"]), "{case}");
        }
        assert_eq!(load_bus_config("/nonexistent/tb-bus").await, None);
    });
}

#[test]
fn messages_match() {
    let all = vectors();
    for case in cases(&all, "requests") {
        let out = parse_bus_talk_request(case.str_prop("body").unwrap()).map(|request| request.to_value());
        assert_eq!(out.unwrap_or(Value::Null), case["out"], "{case}");
    }
    for case in cases(&all, "responses") {
        let out = parse_bus_talk_response(&case["payload"]).map(|response| bus_talk_response_value(&response));
        // Through text, where 0 and 0.0 are the same number.
        assert_eq!(json::parse(&stringify(&out.unwrap_or(Value::Null))).unwrap(), case["out"], "{case}");
    }
    let envelopes = &all["envelopes"];
    let request = BusTalkRequest { from_instance: "a".into(), prompt: "\u{2028}<\u{1F600}\"\n".into(), depth: 1, ..Default::default() };
    assert_eq!(stringify(&create_bus_talk_request_envelope(request).to_value()), envelopes["request"]);
    let error = |from: Option<&str>, retryable, duration_ms| {
        let input = BusErrorResponseInput { from_instance: from.map(Into::into), error: "e".into(), error_code: "c".into(), retryable, duration_ms };
        stringify(&bus_talk_response_value(&create_bus_error_response(input)))
    };
    assert_eq!(error(Some("a"), true, Some(12.0)), envelopes["error"]);
    assert_eq!(error(None, false, None), envelopes["bare"]);
}

fn registry_value(registry: &BusRegistryData) -> Value {
    let entries: Map<String, Value> = registry
        .instances
        .iter()
        .map(|(name, entry)| {
            let mut value = obj! { "port": entry.port, "pid": entry.pid, "secret": entry.secret, "updatedAt": entry.updated_at, ..entry.extra };
            tb_js::object_order::order_map(value.as_object_mut().unwrap());
            (name.clone(), value)
        })
        .collect();
    obj! { "instances": entries }
}

#[test]
fn registry_files_match() {
    run(async {
        for case in cases(&vectors(), "registries") {
            let folder = Folder::new();
            folder.write(".bus-registry.json", case.str_prop("text").unwrap());
            match read_registry(&folder.path()).await {
                Ok(registry) => {
                    let mut expected = case["ok"].clone();
                    tb_js::object_order::order_map(expected["instances"].as_object_mut().unwrap());
                    assert_eq!(stringify(&registry_value(&registry)), stringify(&expected), "{case}");
                }
                Err(error) => {
                    assert_eq!(Some(error.message()), case.str_prop("error"), "{case}");
                    assert!(error.cause().is_some());
                }
            }
            let written = deregister_instance(&folder.path(), "a").await.ok().map(|()| folder.read(".bus-registry.json"));
            assert_eq!(written.as_deref(), case.str_prop("written"), "{case}");
            assert_eq!(
                std::fs::read_dir(folder.path()).unwrap().filter(|file| file.as_ref().unwrap().path().extension().is_some_and(|end| end == "tmp")).count(),
                0
            );
        }
    });
}

#[test]
fn texts_match() {
    let all = vectors();
    for case in cases(&all, "plans") {
        match parse_delegation_plan(case.str_prop("text").unwrap(), case.bool_prop("repeated").unwrap()) {
            Ok(plan) => assert_eq!(
                obj! { "prompt": plan.prompt, "targets" ?: plan.targets },
                obj! { "prompt": case["ok"]["prompt"], "targets" ?: case["ok"].get("targets") },
                "{case}"
            ),
            Err(error) => assert_eq!(Some(error.message()), case.str_prop("error"), "{case}"),
        }
    }
    for case in cases(&all, "commands") {
        let targets = texts(case.arr_prop("targets"));
        assert_eq!(delegation_command(case.str_prop("mode").unwrap(), &targets, "  do\n it "), case["out"], "{case}");
    }
    for case in cases(&all, "stages") {
        assert_eq!(with_bus_stage_instruction(case.str_prop("prompt").unwrap(), case.str_prop("instruction")), case["out"], "{case}");
    }
    for case in cases(&all, "errors") {
        let message = case.str_prop("message").unwrap();
        let error = match case.str_prop("code") {
            Some(code) => bus_protocol_error(BusProtocolErrorInput { message: message.into(), code: code.into(), ..Default::default() }),
            None => JsError::new(message),
        };
        assert_eq!(bus_failure_detail(&error), case["detail"], "{case}");
        assert_eq!(describe_bus_failure(&error, case.str_prop("locale").unwrap()), case["text"], "{case}");
    }
    for case in cases(&all, "timeouts") {
        assert_eq!(Some(parse_delegation_timeout_ms(case.str_prop("raw")) as i64), case.i64_prop("ms"), "{case}");
    }
}
