//! From `tests/bridge-turn.test.ts`; budgets and usage by the results of the
//! original.
use tb_engine_api::errors::with_failed_turn_usage;
use tb_js::json::{self, Value, ValueExt};
use tb_js::obj;

use super::*;
use crate::testing::{Temp, assert_same, local, recorded};

#[test]
fn reads_the_budget_like_the_original() {
    local(async {
        for case in recorded("budgets") {
            let state = Temp::new();
            if let Some(config) = case[0].as_str() {
                state.write("config.json", config);
            }
            assert_eq!(load_budget_usd(state.path()).await, case[1].as_f64(), "{}", case[0]);
        }
    });
}

#[test]
fn counts_turns_and_names_a_used_up_budget_like_the_original() {
    local(async {
        for (index, case) in recorded("usages").iter().enumerate() {
            let state = Temp::new();
            let budget = case.f64_prop("budget");
            for (turn, step) in case.arr_prop("turns").unwrap().iter().zip(case.arr_prop("steps").unwrap()) {
                let usage = turn.is_object().then(|| AdapterUsage {
                    input_tokens: turn.i64_prop("inputTokens").unwrap() as u64,
                    output_tokens: turn.i64_prop("outputTokens").unwrap() as u64,
                    cached_tokens: turn.i64_prop("cachedTokens").map(|tokens| tokens as u64),
                    cost_usd: turn.f64_prop("costUsd"),
                    estimated_cost_usd: turn.f64_prop("estimatedCostUsd"),
                    unpriced: turn.bool_prop("unpriced") == Some(true),
                });
                let recorded = record_bridge_turn_usage(state.path(), usage.as_ref(), budget).await.unwrap();
                let mut messages = Vec::new();
                for locale in [Locale::Zh, Locale::En] {
                    let exhausted = check_budget_availability(state.path(), budget, locale).await.unwrap();
                    if let Some(exhausted) = &exhausted {
                        assert_eq!((Some(exhausted.budget_usd), &exhausted.usage), (budget, &recorded.usage));
                    }
                    messages.push(exhausted.map(|exhausted| exhausted.message));
                }
                let mut totals = serde_json::to_value(&recorded.usage).unwrap();
                for key in ["lastUpdatedAt", "daily", "monthly"] {
                    totals.as_object_mut().unwrap().shift_remove(key);
                }
                let port = obj! { "totals": totals, "reached": recorded.reached_budget, "messages": messages };
                assert_same(format_args!("case {index}, {turn}"), &json::stringify(&port), &json::stringify(step));
            }
        }
    });
}

#[test]
fn a_failed_turn_is_recorded_only_with_its_usage_and_never_fails_itself() {
    local(async {
        let state = Temp::new();
        assert!(!record_failed_turn_usage(state.path(), &JsError::new("engine failed"), None).await);
        assert_eq!(state.read("usage.json"), "");
        let usage = AdapterUsage { input_tokens: 7, output_tokens: 3, cached_tokens: None, cost_usd: Some(0.25), ..AdapterUsage::default() };
        let error = with_failed_turn_usage(JsError::new("engine failed"), Some(&usage));
        assert!(record_failed_turn_usage(state.path(), &error, Some(1.0)).await);
        let stored = json::parse(&state.read("usage.json")).unwrap();
        assert_eq!((stored.f64_prop("totalInputTokens"), stored.f64_prop("totalCostUsd")), (Some(7.0), Some(0.25)));
        // A file where the folder of the Bot should be.
        let file = state.write("file", "kept");
        assert!(!record_failed_turn_usage(&file, &error, None).await);
        assert_eq!(Value::from(state.read("file")), "kept");
    });
}

#[test]
fn validates_the_live_budget_at_admission_even_when_the_snapshot_has_no_limit() {
    local(async {
        let state = Temp::new();
        assert_eq!(check_budget_availability(state.path(), None, Locale::En).await.unwrap(), None);
        let usage = tb_state::usage_store::TurnUsage { cost_usd: Some(12.0), ..Default::default() };
        UsageStore::new(state.path()).record(usage).await.unwrap();
        for raw in [r#"{"budgetUsd":"10"}"#, "null", "{", "[]", r#"{"budgetUsd":0}"#, r#"{"budgetUsd":null}"#, r#"{"budgetUsd":-1}"#] {
            state.write("config.json", raw);
            let error = check_budget_availability(state.path(), None, Locale::En).await.unwrap_err();
            assert!(error.is("EngineConfigError") && error.message().contains("budget configuration"));
        }
        state.write("config.json", r#"{"budgetUsd":10}"#);
        assert_eq!(check_budget_availability(state.path(), None, Locale::En).await.unwrap().unwrap().budget_usd, 10.0);
        state.write("config.json", r#"{"budgetUsd":20}"#);
        assert_eq!(check_budget_availability(state.path(), None, Locale::En).await.unwrap(), None);
        state.write("config.json", "{}");
        assert_eq!(check_budget_availability(state.path(), None, Locale::En).await.unwrap(), None);
    });
}
