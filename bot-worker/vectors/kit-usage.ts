// Expected results of the counting and pricing of tokens, for
// crates/engine-kit/tests/usage.rs. Run: npx tsx bot-worker/vectors/kit-usage.ts
import { writeFileSync } from "node:fs";
import { addUsage, lacksAmount, readAcpUsage } from "../../src/codex/adapter-usage.ts";
import type { AdapterUsage } from "../../src/codex/adapter.ts";
import { antigravityUsage, codexUsage, deepSeekUsage, PRICES_CHECKED } from "../../src/codex/usage-pricing.ts";

const DAY = 86_400_000, HOUR = 3_600_000;
const record = <Input extends unknown[], Out>(cases: readonly Input[], run: (...input: Input) => Out) => cases.map(input => ({ in: input, out: run(...input) ?? null }));

// ---- two parts of a turn
const counts = [{ inputTokens: 0, outputTokens: 0 }, { inputTokens: 1, outputTokens: 2 }, { inputTokens: 0, outputTokens: 0, cachedTokens: 0 }, { inputTokens: 0, outputTokens: 0, cachedTokens: 7 }];
const amounts: Partial<AdapterUsage>[] = [
  {}, { costUsd: 0 }, { costUsd: 0.1 }, { estimatedCostUsd: 0 }, { estimatedCostUsd: 0.2 }, { costUsd: 0.1, estimatedCostUsd: 0.2 }, { costUsd: 0.3, unpriced: true }, { estimatedCostUsd: 0.7, unpriced: true }, { unpriced: true },
];
const parts: (AdapterUsage | null)[] = [null, ...counts.flatMap(count => amounts.map(amount => ({ ...count, ...amount })))];
const sums = record(parts.flatMap(first => parts.map((second): [AdapterUsage | null, AdapterUsage | null] => [first, second])), (first, second) => addUsage(first ?? undefined, second ?? undefined));
const lacking = record(parts.filter(part => part !== null).map((part): [AdapterUsage] => [part]), lacksAmount);

// ---- ACP: every combination of what an agent leaves out and of what its total covers
const acp: unknown[] = [null, 0, "x", true, [], {}, { inputTokens: "1", outputTokens: null }, { inputTokens: -1, outputTokens: 2, totalTokens: 2 }, { inputTokens: 1, outputTokens: 2, cachedReadTokens: -3, totalTokens: -1 },
  { inputTokens: 5, outputTokens: 2, cachedReadTokens: 6, totalTokens: 7 }, { inputTokens: 6, outputTokens: 2, cachedReadTokens: 6, totalTokens: 8 }];
for (const inputTokens of [undefined, 0, 50]) for (const outputTokens of [undefined, 9]) for (const cachedReadTokens of [undefined, 0, 12]) for (const cachedWriteTokens of [undefined, 0, 3]) for (const thoughtTokens of [undefined, 0, 4]) {
  const count = (inputTokens ?? 0) + (outputTokens ?? 0), cached = (cachedReadTokens ?? 0) + (cachedWriteTokens ?? 0);
  for (const totalTokens of new Set([undefined, 0, count, count + cached, count + cached + (thoughtTokens ?? 0), count + (thoughtTokens ?? 0), 999]))
    acp.push(JSON.parse(JSON.stringify({ inputTokens, outputTokens, cachedReadTokens, cachedWriteTokens, thoughtTokens, totalTokens })));
}
const read = record(acp.map((value): [unknown] => [value]), readAcpUsage);

// ---- Codex
const now = Date.parse("2026-12-26T12:00:00Z"), launch = Date.UTC(2027, 2, 1, 8);
const openAi = ["gpt-6.3-astra", "gpt-6.2-astra", "gpt-6.2-sol", "gpt-6.1-sol", "gpt-6.1-terra", "gpt-6-astra", "gpt-6-sol", "gpt-6-luna", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna", "gpt-5.5", "gpt-5.4"];
const tiers = [undefined, "default", "priority", "fast", "flex", "ultrafast", "unknown", ""];
const raw = { inputTokens: 1000, cachedTokens: 900, outputTokens: 100 };
type Codex = [Parameters<typeof codexUsage>[0], Parameters<typeof codexUsage>[1] | null, boolean, number];
const codex: Codex[] = [];
for (const model of openAi) for (const tier of tiers) for (const tokens of [raw, { ...raw, cachedTokens: 600, cacheWriteTokens: 300 }]) for (const at of tier === "ultrafast" ? [now, launch - 1, launch] : [now])
  codex.push([tokens, { provider: "openai", model, ...(tier === undefined ? {} : { tier }) }, false, at]);
for (const model of ["gpt-6.2-sol", "gpt-6.1-sol", "gpt-5.5"]) for (const tier of ["default", "flex", "ultrafast"]) for (const inputTokens of [271_999, 272_000, 272_001, 1_000_000]) for (const cacheWriteTokens of [0, 5]) for (const oneRequest of [false, true])
  codex.push([{ inputTokens, outputTokens: 1000, cachedTokens: 200_000, cacheWriteTokens }, { provider: "openai", model, tier }, oneRequest, now]);
const sol = { provider: "openai", model: "gpt-6.2-sol" };
for (const tokens of [
  { inputTokens: 0, outputTokens: 0 }, { inputTokens: 0, outputTokens: 0, cachedTokens: 0 }, { inputTokens: 5, outputTokens: 0 }, { inputTokens: 0, outputTokens: 5 }, { inputTokens: 9, outputTokens: 1, cachedTokens: 9 },
  // Counts that contradict each other.
  { ...raw, inputTokens: 1 }, { ...raw, inputTokens: 1, cacheWriteTokens: 4 }, { ...raw, cacheWriteTokens: 100 }, { ...raw, cacheWriteTokens: 101 }, { inputTokens: 5, outputTokens: 1, cacheWriteTokens: 6 }, { inputTokens: 5, outputTokens: 1, cacheWriteTokens: 5 },
  // Reported amounts, zero included.
  { ...raw, costUsd: 0 }, { ...raw, costUsd: 0.09 }, { ...raw, inputTokens: 1, costUsd: 0.09 }, { ...raw, inputTokens: 2 ** 53 - 1 }, { ...raw, outputTokens: 2 ** 53 },
]) for (const oneRequest of [false, true]) codex.push([tokens, sol, oneRequest, now]);
for (const selection of [null, {}, { model: sol.model }, { provider: "openai" }, { ...sol, model: "" }, { ...sol, model: "private/gpt-6.2-sol" }, { ...sol, model: "gpt-6.2-sol-mini" }, { ...sol, model: "GPT-6.2-SOL" }, { ...sol, model: "toString" }, { ...sol, provider: "proxy" }, { ...sol, provider: "OpenAI" }])
  codex.push([raw, selection, false, now]);

// ---- Antigravity
const families = ["gemini-4-carbon", "gemini-4-argon", "gemini-4-neon", "gemini-4-hydrogen", "gemini-3.8-flash"];
const models = [null, "", ...families, "gemini-4-hydrogen-xhigh", "gemini-4-carbon-low", "gemini-3.8-flash-high", "gemini-3.8-flash-minimal", "custom-gemini-4-neon", "gemini-4-neon-custom", "gemini-3.1-pro", "claude-opus-4-6-thinking", "constructor", "Gemini 4 Neon"];
const days = ["2026-11-30T23:59:59.999Z", "2026-12-01T00:00:00Z", "2026-12-26T12:00:00Z", "2026-12-31T23:59:59Z", "2027-01-01T00:00:00Z", "2027-01-11T23:59:59Z", "2027-01-12T00:00:00Z", "2028-06-01T00:00:00Z"].map(day => Date.parse(day));
const usages: AdapterUsage[] = [raw, { inputTokens: 5, outputTokens: 0 }, { inputTokens: 0, outputTokens: 0, cachedTokens: 0 }, { ...raw, costUsd: 0 }, { ...raw, costUsd: 0.5 }, { ...raw, inputTokens: 2 ** 53 }];
const antigravity: [AdapterUsage, string | null, number | null, number][] = [];
for (const model of models) for (const day of days) for (const writes of [null, 0, 5]) antigravity.push([raw, model, writes, day]);
for (const usage of usages) antigravity.push([usage, "gemini-4-neon", 0, days[2]!]);

// ---- DeepSeek: every hour of a work day, the edges of every window, and noon-time peaks of every day of the known years
const deepseek: [AdapterUsage, { provider?: string; model?: string } | null, number][] = [];
const flash = { provider: "deepseek-official", model: "deepseek-flash" }, tuesday = Date.parse("2026-12-22T00:00:00Z");
for (let hour = 0; hour < 24; hour += 1) for (const offset of [0, HOUR - 1]) deepseek.push([raw, flash, tuesday + hour * HOUR + offset]);
for (let day = Date.UTC(2026, 0, 1); day < Date.UTC(2028, 0, 1); day += DAY) deepseek.push([{ inputTokens: 1, outputTokens: 0 }, flash, day + 6 * HOUR]);
// A year without a published calendar: Thursday in and out of the windows, then Saturday.
for (const year of [Date.UTC(2025, 11, 4), Date.UTC(2028, 0, 6), Date.UTC(2028, 0, 8)]) for (const hour of [0, 1, 5, 9, 10]) deepseek.push([raw, flash, year + hour * HOUR]);
for (const model of ["deepseek-v4-flash", "deepseek-v4-flash-vision-exp", "deepseek-v4-pro", "deepseek-v4", "", "valueOf"]) for (const hour of [0, 7]) deepseek.push([raw, { ...flash, model }, tuesday + hour * HOUR]);
for (const selection of [null, {}, { provider: flash.provider }, { model: flash.model }, { ...flash, provider: "proxy" }]) deepseek.push([raw, selection, tuesday]);
for (const usage of usages) deepseek.push([usage, flash, tuesday + 7 * HOUR]);

writeFileSync(new URL("kit-usage.json", import.meta.url), JSON.stringify({
  pricesChecked: PRICES_CHECKED, sums, lacking, read,
  codex: record(codex, (tokens, selection, oneRequest, at) => codexUsage(tokens, selection ?? undefined, { oneRequest, now: at })),
  antigravity: record(antigravity, (usage, model, writes, at) => antigravityUsage(usage, model ?? undefined, { ...(writes === null ? {} : { cacheWrites: writes }), now: at })),
  deepseek: record(deepseek, (usage, selection, at) => deepSeekUsage(usage, selection ?? undefined, new Date(at))),
}));
