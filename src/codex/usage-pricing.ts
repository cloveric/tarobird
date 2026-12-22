import { antigravityFamily } from "../client-protocol/antigravity-presets.js";
import type { AdapterUsage } from "./adapter.js";

// Public text API reference prices checked 2026-12-22. USD per million tokens.
// Never infer a provider from a substring, apply these to past aggregates, or
// add them to costUsd (the budget ledger). A subscription is not an API bill.
type Rates = readonly [uncachedInput: number, cachedInput: number, output: number];

function priced(usage: AdapterUsage, rates: Rates, factor = 1): AdapterUsage {
  if (usage.costUsd !== undefined) return usage;
  const { inputTokens: input, outputTokens: output, cachedTokens: cache = 0 } = usage;
  if (![input, output, cache].every(n => Number.isSafeInteger(n) && n >= 0) || !(input + output + cache)) return usage;
  return { ...usage, estimatedCostUsd: (input * rates[0] + cache * rates[1] + output * rates[2]) * factor / 1e6 };
}

// https://developers.openai.com/api/docs/pricing/
// https://developers.openai.com/api/docs/models/gpt-5.4
// https://developers.openai.com/api/docs/models/gpt-5.5
const openai = new Map<string, Rates>([
  ["gpt-6.3-astra", [8, 0.4, 40]],
  ["gpt-6.2-sol", [2, 0.1, 10]],
  ["gpt-6.1-terra", [1, 0.05, 5]],
  ["gpt-6-luna", [0.1, 0.01, 0.5]],
  ["gpt-5.5", [5, 0.5, 30]],
  ["gpt-5.4", [2.5, 0.25, 15]],
]);
export type CodexPricing = { model?: string; tier?: string; provider?: string };

export function codexUsage(raw: AdapterUsage, selection?: CodexPricing): AdapterUsage {
  // Codex includes cache hits in input and reasoning in output. The dashboard
  // sums three disjoint buckets. Never subtract twice or alter context gauges.
  const cached = raw.cachedTokens ?? 0;
  if (cached > raw.inputTokens) return raw;
  const usage = { ...raw, inputTokens: raw.inputTokens - cached };
  if (!selection?.model || (selection.provider && selection.provider !== "openai")) return usage;
  const { model, tier = "default" } = selection;
  const rates = openai.get(model);
  if (!rates) return usage;
  let factor = 1;
  if (tier !== "default") {
    if (tier === "priority" && model.startsWith("gpt-6")) factor = 2;
    else if (tier === "flex" && (model === "gpt-6-luna" || model === "gpt-6.1-terra")) factor = 0.5;
    else if (tier === "ultrafast" && model === "gpt-6.2-sol") factor = Date.now() < Date.UTC(2027, 2, 1, 8) ? 3 : 6;
    else return usage;
  }
  return priced(usage, raw.inputTokens > 272_000 ? [rates[0] * 2, rates[1] * 2, rates[2] * 1.5] : rates, factor);
}

// https://aistudio.google.com/docs/pricing
const gemini = new Map<string, Rates>([
  ["gemini-4-neon", [3, 0.15, 15]],
  ["gemini-4-hydrogen", [1.5, 0.075, 7.5]],
]);
export function antigravityUsage(usage: AdapterUsage, model?: string): AdapterUsage {
  const rates = model && gemini.get(antigravityFamily(model));
  return rates ? priced(usage, rates) : usage;
}

// https://api-docs.deepseek.com/quick_start/pricing/
// Peak hours are UTC weekdays excluding Chinese public holidays. The two
// windows fall entirely within the same calendar day in Beijing.
// https://www.gov.cn/zhengce/zhengceku/202511/content_7047091.htm
// https://www.gov.cn/zhengce/content/202611/content_7085101.htm
const holidays = new Map<number, [number, number][]>([
  [2026, [[101, 103], [215, 223], [404, 406], [501, 505], [619, 621], [925, 927], [1001, 1007]]],
  [2027, [[101, 103], [205, 213], [403, 405], [501, 505], [609, 609], [915, 915], [1001, 1007]]],
]);
const deepSeek = new Map<string, Rates>([
  ["deepseek-flash", [0.15, 0.003, 0.6]],
  ["deepseek-v4-flash", [0.15, 0.003, 0.6]],
  ["deepseek-v4-flash-vision-exp", [0.15, 0.003, 0.6]],
  ["deepseek-v4-pro", [0.66, 0.022, 1.98]],
]);
export function deepSeekUsage(usage: AdapterUsage, selection?: { provider?: string; model?: string }, now = new Date()): AdapterUsage {
  if (selection?.provider !== "deepseek-official" || !selection.model) return usage;
  const rates = deepSeek.get(selection.model);
  if (!rates) return usage;
  const h = now.getUTCHours();
  const peakWindow = now.getUTCDay() % 6 !== 0 && ((h >= 1 && h < 4) || (h >= 6 && h < 10));
  const dates = holidays.get(now.getUTCFullYear());
  if (peakWindow && !dates) return usage;
  const day = (now.getUTCMonth() + 1) * 100 + now.getUTCDate();
  const peak = peakWindow && !dates?.some(([start, end]) => day >= start && day <= end);
  return priced(usage, rates, peak ? 2 : 1);
}
