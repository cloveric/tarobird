//! Compares every operation with results recorded from the original by
//! `bot-worker/vectors/board.ts`.
mod support;

use support::{Folder, Stores, canonical, dump, mask, run};
use tb_board::board_plan::{parse_board_plan_output, render_board_plan_prompt};
use tb_board::board_store::{normalize_board_task_id, parse_board_store_state};
use tb_board::mini_bus_store::{normalize_mini_bus_crew_role, normalize_mini_bus_peer_name};
use tb_js::json::{Value, ValueExt, stringify};

fn vectors() -> Value {
    tb_js::json::parse(include_str!("../../../vectors/board.json")).expect("vectors")
}

fn cases<'v>(all: &'v Value, name: &str) -> &'v Vec<Value> {
    all.arr_prop(name).unwrap()
}

#[test]
fn plans_match() {
    let all = vectors();
    for case in cases(&all, "plans") {
        let text = case.str_prop("text").unwrap();
        match parse_board_plan_output(text) {
            Ok(tasks) => {
                let expected: Vec<_> = case.arr_prop("ok").unwrap_or_else(|| panic!("{case}")).iter().map(support::plan_task).collect();
                assert_eq!(tasks, expected, "{text}");
            }
            Err(error) => assert_eq!(Some(error.message()), case.str_prop("error"), "{text}"),
        }
    }
    for case in cases(&all, "prompts") {
        let out = render_board_plan_prompt(case.str_prop("goal").unwrap(), case.str_prop("locale").unwrap());
        assert_eq!(out, case.str_prop("out").unwrap(), "{case}");
    }
}

#[test]
fn names_match() {
    let all = vectors();
    for case in cases(&all, "names") {
        let text = case.str_prop("text").unwrap();
        assert_eq!(normalize_board_task_id(text).as_deref(), case.str_prop("task"), "{text}");
        assert_eq!(normalize_mini_bus_peer_name(text).as_deref(), case.str_prop("peer"), "{text}");
        assert_eq!(normalize_mini_bus_crew_role(text).map(|role| role.as_str()), case.str_prop("role"), "{text}");
    }
}

#[test]
fn board_states_match() {
    let all = vectors();
    for case in cases(&all, "states") {
        match parse_board_store_state(&case["input"]) {
            Ok(state) => assert_eq!(canonical(&state.to_value()), canonical(&case["ok"]), "{}", case["input"]),
            Err(error) => assert_eq!(Some(error.message()), case.str_prop("error"), "{}", case["input"]),
        }
    }
}

fn assert_same(name: &str, expected: &Value, actual: &Value) {
    let (expected_files, actual_files) = (&expected["files"], &actual["files"]);
    for key in expected_files.as_object().unwrap().keys().chain(actual_files.as_object().unwrap().keys()) {
        assert_eq!(expected_files.prop(key), actual_files.prop(key), "{name}: file {key}");
    }
    let (Some(expected), Some(actual)) = (expected["database"].as_object(), actual["database"].as_object()) else {
        assert_eq!(expected["database"], actual["database"], "{name}: database");
        return;
    };
    for key in expected.keys().chain(actual.keys()) {
        let (Some(expected), Some(actual)) = (expected.get(key), actual.get(key)) else { panic!("{name}: only one side has {key}") };
        match (expected.as_array(), actual.as_array()) {
            (Some(expected), Some(actual)) => {
                for (expected, actual) in expected.iter().zip(actual) {
                    assert_eq!(stringify(expected), stringify(actual), "{name}: {key}");
                }
                assert_eq!(expected.len(), actual.len(), "{name}: {key}");
            }
            _ => assert_eq!(expected, actual, "{name}: {key}"),
        }
    }
}

/// Runs the operations and compares each answer and then all that is stored.
fn replay(name: &str, folder: &Folder, case: &Value) {
    // Reads of files a user left there, and times the original takes itself.
    let visible = |value: &Value| {
        let text = canonical(value).replace(folder.path(), "<dir>");
        tb_js::re!(r#""(createdAt|updatedAt)":"20\d\d-\d\d-\d\dT[^"]*""#, "g").replace_all(&mask(&text), "\"$1\":\"*\"")
    };
    let keeps_time = name.starts_with("mini") || name.starts_with("crew");
    run(async {
        let stores = Stores::new(folder.path());
        for (index, (op, expected)) in cases(case, "ops").iter().zip(cases(case, "results")).enumerate() {
            let actual = stores.call(op).await;
            if keeps_time {
                assert_eq!(visible(&actual), visible(expected), "{name}: step {index} {op}");
            } else {
                let actual = mask(&canonical(&actual).replace(folder.path(), "<dir>"));
                assert_eq!(actual, mask(&canonical(expected)), "{name}: step {index} {op}");
            }
        }
        let after = stringify(&dump(folder.path())).replace(folder.path(), "<dir>");
        assert_same(name, &case["after"], &tb_js::json::parse(&after).unwrap());
    });
}

#[test]
fn sequences_match() {
    let all = vectors();
    for case in cases(&all, "sequences") {
        let folder = Folder::new("sequence");
        for (name, text) in case.obj_prop("files").unwrap() {
            folder.write(name, text.as_str().unwrap());
        }
        replay(case.str_prop("name").unwrap(), &folder, case);
    }
}

#[test]
fn continues_a_database_the_original_wrote() {
    let all = vectors();
    let folder = Folder::new("continued");
    folder.write("kanban.sqlite", tb_js::hash::from_base64(all["continued"].str_prop("bytes").unwrap()));
    replay("continued", &folder, &all["continued"]);
}
