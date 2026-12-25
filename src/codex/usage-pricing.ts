import { antigravityFamily } from "../client-protocol/antigravity-presets.js";
import type { AdapterUsage } from "./adapter.js";

/**
 * Public API list prices, for turns whose engine reports tokens but no amount. They are an estimate: a subscription
 * is billed differently. Rules: only the provider and model of that very turn, never a guess from part of a name,
 * never past aggregates, never `costUsd` (the budget ledger). See docs/client/usage-costs.md.
 */
export const PRICES_CHECKED = "2026-12-24";

/** USD per million tokens. Without `write`, cache writes have no published price of their own. */
type Rates = { input: number; cached: number; write?: number; output: number };

function amount(rates: Rates, input: number, cached: number, write: number, output: number): number | undefined {
  if (![input, cached, write, output].every(n => Number.isSafeInteger(n) && n >= 0) || !(input + cached + write + output)) return undefined;
  if (write && rates.write === undefined) return undefined;
  return (input * rates.input + cached * rates.cached + write * (rates.write ?? 0) + output * rates.output) / 1e6;
}
const withEstimate = (usage: AdapterUsage, estimatedCostUsd: number | undefined): AdapterUsage =>
  usage.costUsd !== undefined || estimatedCostUsd === undefined ? usage : { ...usage, estimatedCostUsd };

// https://developers.openai.com/api/docs/pricing and /api/docs/models/<model>. `write` is the 30-minute cache.
// `fast`, `flex` and `ultrafast` multiply every rate; a tier that is not listed for a model stays unpriced.
type OpenAiPrice = Rates & { fast?: number; flex?: number; ultrafast?: number | ((now: number) => number) };
const launchUltrafast = (now: number) => now < Date.UTC(2027, 2, 1, 8) ? 3 : 6;
const openAi: Readonly<Record<string, OpenAiPrice>> = {
  "gpt-6.3-astra": { input: 8, cached: 0.4, write: 10, output: 40, fast: 2 },
  "gpt-6.2-astra": { input: 8, cached: 0.4, write: 10, output: 40, fast: 2, ultrafast: launchUltrafast },
  "gpt-6.2-sol": { input: 2, cached: 0.1, write: 2.5, output: 10, fast: 2, ultrafast: launchUltrafast },
  "gpt-6.1-sol": { input: 2, cached: 0.1, write: 2.5, output: 10, fast: 2, flex: 0.5, ultrafast: 6 },
  "gpt-6.1-terra": { input: 1, cached: 0.05, write: 1.25, output: 5, fast: 2, flex: 0.5 },
  "gpt-6-astra": { input: 10, cached: 1, write: 12.5, output: 50, fast: 2, flex: 0.5, ultrafast: 6 },
  "gpt-6-sol": { input: 2, cached: 0.2, write: 2.5, output: 10, fast: 2, flex: 0.5 },
  "gpt-6-luna": { input: 0.1, cached: 0.01, write: 0.125, output: 0.5, fast: 2, flex: 0.5 },
  "gpt-5.6-sol": { input: 5, cached: 0.5, write: 6.25, output: 30, fast: 2, flex: 0.5 },
  "gpt-5.6-terra": { input: 2, cached: 0.2, write: 2.5, output: 12, fast: 2, flex: 0.5 },
  "gpt-5.6-luna": { input: 0.2, cached: 0.02, write: 0.25, output: 1.2, fast: 2, flex: 0.5 },
  "gpt-5.5": { input: 5, cached: 0.5, output: 30 },
  "gpt-5.4": { input: 2.5, cached: 0.25, output: 15 },
};
/** A request above this many input tokens, cache included, costs more as a whole. */
const LONG_CONTEXT = 272_000;

export type CodexPricing = { model?: string; tier?: string; provider?: string };
export type CodexTokens = { inputTokens: number; outputTokens: number; cachedTokens?: number; cacheWriteTokens?: number; costUsd?: number };

function openAiFactor(price: OpenAiPrice, tier: string | undefined, now: number): number | undefined {
  switch (tier ?? "default") {
    case "default": return 1;
    case "priority": case "fast": return price.fast;
    case "flex": return price.flex;
    case "ultrafast": return typeof price.ultrafast === "function" ? price.ultrafast(now) : price.ultrafast;
    default: return undefined;
  }
}

/**
 * Codex includes cache hits and cache writes in its input and reasoning in its output, while the ledger adds three
 * separate buckets. `oneRequest` says that the counts are those of a single model call: only then is it certain
 * whether a larger input crossed the long-context line.
 */
export function codexUsage(raw: CodexTokens, selection?: CodexPricing, { oneRequest = false, now = Date.now() } = {}): AdapterUsage {
  const { cacheWriteTokens = 0, ...counts } = raw, cached = raw.cachedTokens ?? 0;
  if (cached > raw.inputTokens) return counts;
  const uncached = raw.inputTokens - cached, contradictory = cacheWriteTokens > uncached, write = contradictory ? 0 : cacheWriteTokens;
  const usage = { ...counts, inputTokens: uncached - write, ...(write ? { cachedTokens: cached + write } : {}) };
  const price = selection?.provider === "openai" && selection.model && Object.hasOwn(openAi, selection.model) ? openAi[selection.model] : undefined;
  const factor = price && openAiFactor(price, selection?.tier, now), long = raw.inputTokens > LONG_CONTEXT;
  if (!price || factor === undefined || (long && !oneRequest) || contradictory) return usage;
  const inputFactor = factor * (long ? 2 : 1), outputFactor = factor * (long ? 1.5 : 1);
  return withEstimate(usage, amount({
    input: price.input * inputFactor, cached: price.cached * inputFactor, output: price.output * outputFactor,
    ...(price.write === undefined ? {} : { write: price.write * inputFactor }),
  }, usage.inputTokens, cached, write, raw.outputTokens));
}

// https://aistudio.google.com/docs/pricing. `from` is the first UTC day of a published price change.
type DatedRates = readonly (Rates & { from?: string })[];
const gemini4Halved: DatedRates = [{ input: 2, cached: 0.1, output: 10 }, { from: "2026-12-01", input: 4, cached: 0.2, output: 20 }];
const gemini: Readonly<Record<string, DatedRates>> = {
  "gemini-4-carbon": gemini4Halved,
  "gemini-4-argon": gemini4Halved,
  "gemini-4-neon": [{ input: 3, cached: 0.15, output: 15 }],
  "gemini-4-hydrogen": [{ input: 1.5, cached: 0.075, output: 7.5 }],
  "gemini-3.8-flash": [{ input: 0.75, cached: 0.075, output: 3.75 }, { from: "2027-01-01", input: 1.5, cached: 0.15, output: 7.5 }],
};
/** From this day Gemini 4 bills cache writes at a higher rate, so an estimate needs to know that there were none. */
const GEMINI_WRITES_BILLED = "2027-01-12";

export function antigravityUsage(usage: AdapterUsage, model?: string, { cacheWrites, now = Date.now() }: { cacheWrites?: number; now?: number } = {}): AdapterUsage {
  const family = model && antigravityFamily(model), day = new Date(now).toISOString().slice(0, 10);
  const rates = family && Object.hasOwn(gemini, family) ? gemini[family]!.filter(entry => !entry.from || entry.from <= day).at(-1) : undefined;
  if (!family || !rates || cacheWrites || (cacheWrites === undefined && family.startsWith("gemini-4-") && day >= GEMINI_WRITES_BILLED)) return usage;
  return withEstimate(usage, amount(rates, usage.inputTokens, usage.cachedTokens ?? 0, 0, usage.outputTokens));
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
const deepSeekFlash: Rates = { input: 0.15, cached: 0.003, output: 0.6 };
const deepSeek: Readonly<Record<string, Rates>> = {
  "deepseek-flash": deepSeekFlash,
  "deepseek-v4-flash": deepSeekFlash,
  "deepseek-v4-flash-vision-exp": deepSeekFlash,
  "deepseek-v4-pro": { input: 0.66, cached: 0.022, output: 1.98 },
};
export function deepSeekUsage(usage: AdapterUsage, selection?: { provider?: string; model?: string }, now = new Date()): AdapterUsage {
  const rates = selection?.provider === "deepseek-official" && selection.model && Object.hasOwn(deepSeek, selection.model) ? deepSeek[selection.model] : undefined;
  if (!rates) return usage;
  const h = now.getUTCHours();
  const peakWindow = now.getUTCDay() % 6 !== 0 && ((h >= 1 && h < 4) || (h >= 6 && h < 10));
  const dates = holidays.get(now.getUTCFullYear());
  if (peakWindow && !dates) return usage;
  const day = (now.getUTCMonth() + 1) * 100 + now.getUTCDate();
  const factor = peakWindow && !dates?.some(([start, end]) => day >= start && day <= end) ? 2 : 1;
  const base = amount(rates, usage.inputTokens, usage.cachedTokens ?? 0, 0, usage.outputTokens);
  return withEstimate(usage, base === undefined ? undefined : base * factor);
}
