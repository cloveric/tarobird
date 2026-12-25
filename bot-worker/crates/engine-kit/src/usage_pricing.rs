//! `src/codex/usage-pricing.ts`: public API list prices, for turns whose engine
//! reports tokens but no amount.
//!
//! They are an estimate: a subscription is billed differently. Rules: only the
//! provider and model of that very turn, never a guess from part of a name,
//! never past aggregates, never `cost_usd` (the budget ledger). See
//! `docs/client/usage-costs.md`.
use tb_engine_api::AdapterUsage;
use tb_js::time;
use tb_protocol::antigravity_presets::antigravity_family;

pub const PRICES_CHECKED: &str = "2026-12-24";

/// USD per million tokens. Without `write`, cache writes have no published
/// price of their own.
#[derive(Clone, Copy)]
struct Rates {
    input: f64,
    cached: f64,
    write: Option<f64>,
    output: f64,
}

/// `Number.MAX_SAFE_INTEGER`
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

fn amount(rates: Rates, input: u64, cached: u64, write: u64, output: u64) -> Option<f64> {
    let counts = [input, cached, write, output];
    if counts.iter().any(|count| *count > MAX_SAFE_INTEGER) || counts.iter().all(|count| *count == 0) || (write > 0 && rates.write.is_none()) {
        return None;
    }
    let [input, cached, write, output] = counts.map(|count| count as f64);
    Some((input * rates.input + cached * rates.cached + write * rates.write.unwrap_or(0.0) + output * rates.output) / 1e6)
}

fn with_estimate(usage: AdapterUsage, estimate: Option<f64>) -> AdapterUsage {
    match estimate {
        Some(_) if usage.cost_usd.is_none() => AdapterUsage { estimated_cost_usd: estimate, ..usage },
        _ => usage,
    }
}

/// `fast`, `flex` and `ultrafast` multiply every rate; a tier that is not
/// listed for a model stays unpriced.
#[derive(Clone, Copy)]
struct OpenAiPrice {
    rates: Rates,
    fast: Option<f64>,
    flex: Option<f64>,
    ultrafast: Option<Ultrafast>,
}

#[derive(Clone, Copy)]
enum Ultrafast {
    Times(f64),
    /// 3 at launch, 6 from 2027-03-01T08:00Z.
    Launch,
}

const LAUNCH_ULTRAFAST_ENDS: i64 = 1_803_888_000_000;

/// <https://developers.openai.com/api/docs/pricing> and
/// `/api/docs/models/<model>`. `write` is the 30-minute cache.
fn open_ai(model: &str) -> Option<OpenAiPrice> {
    let price =
        |input, cached, write, output| OpenAiPrice { rates: Rates { input, cached, write: Some(write), output }, fast: Some(2.0), flex: None, ultrafast: None };
    let flex = |price: OpenAiPrice| OpenAiPrice { flex: Some(0.5), ..price };
    let six = |price: OpenAiPrice| OpenAiPrice { ultrafast: Some(Ultrafast::Times(6.0)), ..price };
    let launch = |price: OpenAiPrice| OpenAiPrice { ultrafast: Some(Ultrafast::Launch), ..price };
    let plain = |input, cached, output| OpenAiPrice { rates: Rates { input, cached, write: None, output }, fast: None, flex: None, ultrafast: None };
    Some(match model {
        "gpt-6.3-astra" => price(8.0, 0.4, 10.0, 40.0),
        "gpt-6.2-astra" => launch(price(8.0, 0.4, 10.0, 40.0)),
        "gpt-6.2-sol" => launch(price(2.0, 0.1, 2.5, 10.0)),
        "gpt-6.1-sol" => six(flex(price(2.0, 0.1, 2.5, 10.0))),
        "gpt-6.1-terra" => flex(price(1.0, 0.05, 1.25, 5.0)),
        "gpt-6-astra" => six(flex(price(10.0, 1.0, 12.5, 50.0))),
        "gpt-6-sol" => flex(price(2.0, 0.2, 2.5, 10.0)),
        "gpt-6-luna" => flex(price(0.1, 0.01, 0.125, 0.5)),
        "gpt-5.6-sol" => flex(price(5.0, 0.5, 6.25, 30.0)),
        "gpt-5.6-terra" => flex(price(2.0, 0.2, 2.5, 12.0)),
        "gpt-5.6-luna" => flex(price(0.2, 0.02, 0.25, 1.2)),
        "gpt-5.5" => plain(5.0, 0.5, 30.0),
        "gpt-5.4" => plain(2.5, 0.25, 15.0),
        _ => return None,
    })
}

/// A request above this many input tokens, cache included, costs more as a
/// whole.
const LONG_CONTEXT: u64 = 272_000;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodexPricing {
    pub model: Option<String>,
    pub tier: Option<String>,
    pub provider: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CodexTokens {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: Option<u64>,
    pub cache_write_tokens: u64,
    pub cost_usd: Option<f64>,
}

fn open_ai_factor(price: &OpenAiPrice, tier: Option<&str>, now_ms: i64) -> Option<f64> {
    match tier.unwrap_or("default") {
        "default" => Some(1.0),
        "priority" | "fast" => price.fast,
        "flex" => price.flex,
        "ultrafast" => price.ultrafast.map(|factor| match factor {
            Ultrafast::Times(factor) => factor,
            Ultrafast::Launch if now_ms < LAUNCH_ULTRAFAST_ENDS => 3.0,
            Ultrafast::Launch => 6.0,
        }),
        _ => None,
    }
}

/// Codex includes cache hits and cache writes in its input and reasoning in its
/// output, while the ledger adds three separate counters. `one_request` says
/// that the counts are those of a single model call: only then is it certain
/// whether a larger input crossed the long-context line.
pub fn codex_usage(raw: CodexTokens, selection: Option<&CodexPricing>, one_request: bool) -> AdapterUsage {
    codex_usage_at(raw, selection, one_request, time::now_ms())
}

pub fn codex_usage_at(raw: CodexTokens, selection: Option<&CodexPricing>, one_request: bool, now_ms: i64) -> AdapterUsage {
    let counts = AdapterUsage {
        input_tokens: raw.input_tokens,
        output_tokens: raw.output_tokens,
        cached_tokens: raw.cached_tokens,
        cost_usd: raw.cost_usd,
        ..AdapterUsage::default()
    };
    let cached = raw.cached_tokens.unwrap_or(0);
    let Some(uncached) = raw.input_tokens.checked_sub(cached) else { return counts };
    let contradictory = raw.cache_write_tokens > uncached;
    let write = if contradictory { 0 } else { raw.cache_write_tokens };
    let cached_tokens = if write > 0 { Some(cached + write) } else { raw.cached_tokens };
    let usage = AdapterUsage { input_tokens: uncached - write, cached_tokens, ..counts };
    let Some(selection) = selection.filter(|selection| selection.provider.as_deref() == Some("openai")) else { return usage };
    let Some(price) = selection.model.as_deref().and_then(open_ai) else { return usage };
    let long = raw.input_tokens > LONG_CONTEXT;
    let Some(factor) = open_ai_factor(&price, selection.tier.as_deref(), now_ms).filter(|_| !(long && !one_request) && !contradictory) else {
        return usage;
    };
    let (input_factor, output_factor) = if long { (factor * 2.0, factor * 1.5) } else { (factor, factor) };
    let rates = Rates {
        input: price.rates.input * input_factor,
        cached: price.rates.cached * input_factor,
        write: price.rates.write.map(|write| write * input_factor),
        output: price.rates.output * output_factor,
    };
    let estimate = amount(rates, usage.input_tokens, cached, write, raw.output_tokens);
    with_estimate(usage, estimate)
}

/// <https://aistudio.google.com/docs/pricing>. The rates of one UTC day; prices
/// with a published change have a first day.
fn gemini(family: &str, day: &str) -> Option<Rates> {
    let rates = |input, cached, output| Rates { input, cached, write: None, output };
    Some(match family {
        "gemini-4-carbon" | "gemini-4-argon" if day >= "2026-12-01" => rates(4.0, 0.2, 20.0),
        "gemini-4-carbon" | "gemini-4-argon" => rates(2.0, 0.1, 10.0),
        "gemini-4-neon" => rates(3.0, 0.15, 15.0),
        "gemini-4-hydrogen" => rates(1.5, 0.075, 7.5),
        "gemini-3.8-flash" if day >= "2027-01-01" => rates(1.5, 0.15, 7.5),
        "gemini-3.8-flash" => rates(0.75, 0.075, 3.75),
        _ => return None,
    })
}

/// From this day Gemini 4 bills cache writes at a higher rate, so an estimate
/// needs to know that there were none.
const GEMINI_WRITES_BILLED: &str = "2027-01-12";

pub fn antigravity_usage(usage: AdapterUsage, model: Option<&str>, cache_writes: Option<u64>) -> AdapterUsage {
    antigravity_usage_at(usage, model, cache_writes, time::now_ms())
}

pub fn antigravity_usage_at(usage: AdapterUsage, model: Option<&str>, cache_writes: Option<u64>, now_ms: i64) -> AdapterUsage {
    let Some(family) = model.map(antigravity_family) else { return usage };
    let day = &time::iso(now_ms)[..10];
    let Some(rates) = gemini(family, day) else { return usage };
    let writes = match cache_writes {
        Some(count) => count > 0,
        None => family.starts_with("gemini-4-") && day >= GEMINI_WRITES_BILLED,
    };
    if writes {
        return usage;
    }
    let estimate = amount(rates, usage.input_tokens, usage.cached_tokens.unwrap_or(0), 0, usage.output_tokens);
    with_estimate(usage, estimate)
}

/// Chinese public holidays as ranges of `month * 100 + day`.
/// <https://www.gov.cn/zhengce/zhengceku/202511/content_7047091.htm>
/// <https://www.gov.cn/zhengce/content/202611/content_7085101.htm>
fn holidays(year: i32) -> Option<&'static [(u32, u32)]> {
    match year {
        2026 => Some(&[(101, 103), (215, 223), (404, 406), (501, 505), (619, 621), (925, 927), (1001, 1007)]),
        2027 => Some(&[(101, 103), (205, 213), (403, 405), (501, 505), (609, 609), (915, 915), (1001, 1007)]),
        _ => None,
    }
}

/// <https://api-docs.deepseek.com/quick_start/pricing/>
fn deep_seek(model: &str) -> Option<Rates> {
    match model {
        "deepseek-flash" | "deepseek-v4-flash" | "deepseek-v4-flash-vision-exp" => Some(Rates { input: 0.15, cached: 0.003, write: None, output: 0.6 }),
        "deepseek-v4-pro" => Some(Rates { input: 0.66, cached: 0.022, write: None, output: 1.98 }),
        _ => None,
    }
}

pub fn deep_seek_usage_at(usage: AdapterUsage, provider: Option<&str>, model: Option<&str>, now_ms: i64) -> AdapterUsage {
    let Some(rates) = model.filter(|_| provider == Some("deepseek-official")).and_then(deep_seek) else { return usage };
    // Peak hours are UTC weekdays excluding Chinese public holidays. The two
    // windows fall entirely within the same calendar day in Beijing.
    let Some(now) = time::parts_in(now_ms, "UTC") else { return usage };
    let peak_window = now.weekday % 6 != 0 && ((1..4).contains(&now.hour) || (6..10).contains(&now.hour));
    let (dates, day) = (holidays(now.year), now.month * 100 + now.day);
    if peak_window && dates.is_none() {
        return usage;
    }
    let holiday = dates.is_some_and(|dates| dates.iter().any(|(start, end)| (*start..=*end).contains(&day)));
    let factor = if peak_window && !holiday { 2.0 } else { 1.0 };
    let estimate = amount(rates, usage.input_tokens, usage.cached_tokens.unwrap_or(0), 0, usage.output_tokens);
    with_estimate(usage, estimate.map(|base| base * factor))
}
