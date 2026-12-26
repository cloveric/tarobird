//! Replays the results that bot-worker/vectors/kit-usage.ts recorded from the
//! TypeScript original.
mod common;

use common::{Check, vectors};
use tb_engine_api::AdapterUsage;
use tb_engine_kit::adapter_usage::{add_usage, lacks_amount, read_acp_usage};
use tb_engine_kit::usage_pricing::{CodexPricing, CodexTokens, PRICES_CHECKED, antigravity_usage_at, codex_usage_at, deep_seek_usage_at};
use tb_js::json::ValueExt;
use tb_js::{Value, obj};

/// Counts are whole numbers here, and every amount is compared to the last bit.
fn usage(value: &Value) -> Option<AdapterUsage> {
    serde_json::from_value(value.clone()).unwrap()
}

fn shown(usage: Option<AdapterUsage>) -> Value {
    serde_json::to_value(usage).unwrap()
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.str_prop(key).map(str::to_owned)
}

/// The order of the fields says nothing.
fn sorted(value: &Value) -> Value {
    let Some(fields) = value.as_object() else { return value.clone() };
    let mut fields: Vec<_> = fields.iter().map(|(key, value)| (key.clone(), sorted(value))).collect();
    fields.sort_by(|a, b| a.0.cmp(&b.0));
    Value::Object(fields.into_iter().collect())
}

fn replay(check: &mut Check, recorded: &Value, name: &str, run: impl Fn(&[Value]) -> Value) {
    let cases = recorded[name].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let actual = run(case["in"].as_array().unwrap());
        check.same(&format!("{name} {}", case["in"]), sorted(&actual), &sorted(&case["out"]));
    }
}

#[test]
fn counts_and_prices_tokens_like_the_original() {
    let recorded = vectors("kit-usage");
    let mut all = Check::default();
    let check = &mut all;
    assert_eq!(recorded["pricesChecked"], PRICES_CHECKED);
    replay(check, &recorded, "sums", |case| shown(add_usage(usage(&case[0]), usage(&case[1]))));
    replay(check, &recorded, "lacking", |case| lacks_amount(&usage(&case[0]).unwrap()).into());
    replay(check, &recorded, "read", |case| {
        read_acp_usage(Some(&case[0]))
            .map_or(Value::Null, |read| obj! { "usage": shown(Some(read.usage)), "cacheWrites" ?: read.cache_writes, "exact": read.exact })
    });
    replay(check, &recorded, "codex", |case| {
        let count = |key: &str| case[0].get(key).map(|count| count.as_u64().unwrap());
        let tokens = CodexTokens {
            input_tokens: count("inputTokens").unwrap(),
            output_tokens: count("outputTokens").unwrap(),
            cached_tokens: count("cachedTokens"),
            cache_write_tokens: count("cacheWriteTokens").unwrap_or(0),
            cost_usd: case[0].f64_prop("costUsd"),
        };
        let pricing =
            case[1].is_object().then(|| CodexPricing { model: text(&case[1], "model"), tier: text(&case[1], "tier"), provider: text(&case[1], "provider") });
        shown(Some(codex_usage_at(tokens, pricing.as_ref(), case[2].as_bool().unwrap(), case[3].as_i64().unwrap())))
    });
    replay(check, &recorded, "antigravity", |case| {
        shown(Some(antigravity_usage_at(usage(&case[0]).unwrap(), case[1].as_str(), case[2].as_u64(), case[3].as_i64().unwrap())))
    });
    replay(check, &recorded, "deepseek", |case| {
        shown(Some(deep_seek_usage_at(usage(&case[0]).unwrap(), case[1].str_prop("provider"), case[1].str_prop("model"), case[2].as_i64().unwrap())))
    });
    all.finish(3_000);
}

#[test]
fn rejects_fractional_negative_or_unsafe_acp_tokens() {
    for n in [0.5, -1.0, (1_u64 << 53) as f64, 1e100] {
        assert!(read_acp_usage(Some(&tb_js::json!({ "inputTokens": n, "outputTokens": 0 }))).is_none());
    }
    assert!(read_acp_usage(Some(&tb_js::json!({ "inputTokens": (1_u64 << 53) - 1, "outputTokens": 1 }))).is_none());
}
