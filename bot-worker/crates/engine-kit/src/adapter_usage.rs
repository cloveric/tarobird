//! `src/codex/adapter-usage.ts`: the tokens and amounts of one turn.
use tb_engine_api::AdapterUsage;
use tb_js::Value;
use tb_js::json::ValueExt;

fn tokens(usage: &AdapterUsage) -> u64 {
    usage.input_tokens.saturating_add(usage.output_tokens).saturating_add(usage.cached_tokens.unwrap_or(0))
}

/// Whether some tokens of this usage have neither a reported amount nor an
/// estimate.
pub fn lacks_amount(usage: &AdapterUsage) -> bool {
    usage.unpriced || (usage.cost_usd.is_none() && usage.estimated_cost_usd.is_none() && tokens(usage) > 0)
}

/// One usage for two separate parts of a turn. A part without an amount is
/// marked instead of counting as free.
pub fn add_usage(first: Option<AdapterUsage>, second: Option<AdapterUsage>) -> Option<AdapterUsage> {
    let (first, second) = match (first, second) {
        (Some(first), Some(second)) => (first, second),
        (first, second) => return first.or(second),
    };
    let sum = |a: Option<f64>, b: Option<f64>| (a.is_some() || b.is_some()).then(|| a.unwrap_or(0.0) + b.unwrap_or(0.0));
    let cached = first.cached_tokens.is_some() || second.cached_tokens.is_some();
    let total = AdapterUsage {
        input_tokens: first.input_tokens.saturating_add(second.input_tokens),
        output_tokens: first.output_tokens.saturating_add(second.output_tokens),
        cached_tokens: cached.then(|| first.cached_tokens.unwrap_or(0).saturating_add(second.cached_tokens.unwrap_or(0))),
        cost_usd: sum(first.cost_usd, second.cost_usd),
        estimated_cost_usd: sum(first.estimated_cost_usd, second.estimated_cost_usd),
        unpriced: false,
    };
    let amount = total.cost_usd.is_some() || total.estimated_cost_usd.is_some();
    Some(AdapterUsage { unpriced: amount && (lacks_amount(&first) || lacks_amount(&second)), ..total })
}

#[derive(Clone, Debug, PartialEq)]
pub struct AcpUsage {
    pub usage: AdapterUsage,
    pub cache_writes: Option<u64>,
    /// Nothing about the split between the counters was left open.
    pub exact: bool,
}

/// The `usage` of an ACP `session/prompt` answer. Agents disagree on whether
/// cache hits are part of the input and thoughts part of the output, so tokens
/// only move between the counters when the reported total proves it.
pub fn read_acp_usage(value: Option<&Value>) -> Option<AcpUsage> {
    let raw = value.filter(|value| value.is_object() || value.is_array())?;
    let keys = ["inputTokens", "outputTokens", "cachedReadTokens", "cachedWriteTokens", "thoughtTokens", "totalTokens"];
    if keys.iter().filter_map(|key| raw.prop(key)).filter(|v| v.is_number()).any(|v| tb_js::json::safe_integer(v).is_none_or(|n| n < 0)) {
        return None;
    }
    let known = |key: &str| raw.f64_prop(key);
    let number = |key: &str| known(key).unwrap_or(0.0);
    let (input, output, thoughts, total) = (number("inputTokens"), number("outputTokens"), number("thoughtTokens"), number("totalTokens"));
    let cache_writes = known("cachedWriteTokens").map(|count| count as u64);
    let cached = number("cachedReadTokens") + number("cachedWriteTokens");
    let separate_thoughts = thoughts > 0.0 && total == input + output + cached + thoughts;
    let included_cache = cached > 0.0 && cached <= input && total == input + output;
    let input = if included_cache { input - cached } else { input };
    let output = if separate_thoughts { output + thoughts } else { output };
    let cached_tokens = (known("cachedReadTokens").is_some() || cache_writes.is_some()).then_some(cached);
    if input + output + cached > ((1_u64 << 53) - 1) as f64 {
        return None;
    }
    let split = if total != 0.0 { total == input + output + cached_tokens.unwrap_or(0.0) } else { cached == 0.0 && thoughts == 0.0 };
    Some(AcpUsage {
        usage: AdapterUsage {
            input_tokens: input as u64,
            output_tokens: output as u64,
            cached_tokens: cached_tokens.map(|count| count as u64),
            ..AdapterUsage::default()
        },
        cache_writes,
        exact: known("inputTokens").is_some() && known("outputTokens").is_some() && split,
    })
}
