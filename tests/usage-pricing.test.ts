import { mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { addUsage, lacksAmount, readAcpUsage } from "../src/codex/adapter-usage.js";
import { copyEngineError, failedTurnUsage, withFailedTurnUsage, type AdapterUsage } from "../src/codex/adapter.js";
import { antigravityUsage, codexUsage, deepSeekUsage, PRICES_CHECKED } from "../src/codex/usage-pricing.js";
import { readDashboardUsage } from "../src/runtime/bot-dashboard.js";
import { recordBridgeTurnUsage, recordFailedTurnUsage } from "../src/runtime/bridge-turn.js";
import { renderCommandUsageCard } from "../src/core/command-cards.js";
import { renderUsageMessage } from "../src/runtime/message-renderer.js";
import { UsageStore } from "../src/state/usage-store.js";

it("preserves native abort errors while attaching a turn's own receipt", () => {
  const original = new DOMException("Stopped", "AbortError");
  const copied = withFailedTurnUsage(copyEngineError(original), { inputTokens: 1, outputTokens: 0 });
  expect(copied).toBeInstanceOf(DOMException);
  expect(copied).toMatchObject({ name: original.name, message: original.message, code: original.code, stack: original.stack });
  expect(failedTurnUsage(copied)?.inputTokens).toBe(1);
  expect(failedTurnUsage(original)).toBeUndefined();
});

it("keeps separate receipts when turns are cancelled by the same signal", () => {
  const signal = AbortSignal.abort();
  const errors = [12, 33, 0].map(inputTokens => withFailedTurnUsage(signal.reason, { inputTokens, outputTokens: 0 }));
  expect(errors.map(error => failedTurnUsage(error)?.inputTokens)).toEqual([12, 33, undefined]);
  expect(failedTurnUsage(signal.reason)).toBeUndefined();
});

const raw = { inputTokens: 1000, cachedTokens: 900, outputTokens: 100 };
const sol = { provider: "openai", model: "gpt-6.2-sol" };
const estimate = (usage: AdapterUsage) => usage.estimatedCostUsd;

async function inTempDir(run: (dir: string) => Promise<void>): Promise<void> {
  const dir = await mkdtemp(path.join(os.tmpdir(), "usage-price-"));
  try { await run(dir); } finally { await rm(dir, { recursive: true, force: true }); }
}

describe("API list price estimates", () => {
  it("splits Codex cache hits and cache writes out of the input without counting any token twice", () => {
    expect(codexUsage(raw, sol)).toEqual({ ...raw, inputTokens: 100, estimatedCostUsd: 0.00129 });
    // 100 uncached, 600 read, 300 written: 0.0002 + 0.00006 + 0.00075 + 0.001.
    const written = codexUsage({ ...raw, cachedTokens: 600, cacheWriteTokens: 300 }, sol);
    expect(written).toMatchObject({ inputTokens: 100, cachedTokens: 900, outputTokens: 100 });
    expect(estimate(written)).toBeCloseTo(0.00201, 10);
    // Cache-heavy: almost everything was read from the cache.
    expect(estimate(codexUsage({ inputTokens: 200_000, cachedTokens: 199_000, outputTokens: 500 }, sol))).toBeCloseTo(0.0269, 10);
    // Counts that contradict each other are kept as reported and get no estimate.
    expect(codexUsage({ ...raw, inputTokens: 1 }, sol)).toEqual({ ...raw, inputTokens: 1 });
    expect(codexUsage({ ...raw, cacheWriteTokens: 101 }, sol)).toEqual({ ...raw, inputTokens: 100 });
  });

  it("uses the price of the tier, and long-context prices only for the counts of a single request", () => {
    expect(estimate(codexUsage(raw, { ...sol, tier: "priority" }))).toBeCloseTo(0.00258, 10);
    expect(estimate(codexUsage({ ...raw, inputTokens: 272_000 }, sol))).toBeCloseTo(0.54329, 10);
    expect(estimate(codexUsage({ ...raw, inputTokens: 272_001 }, sol, { oneRequest: true }))).toBeCloseTo(1.086084, 10);
    expect(estimate(codexUsage({ ...raw, inputTokens: 272_001 }, sol))).toBeUndefined();
    const ultrafast = (now: string) => estimate(codexUsage(raw, { ...sol, tier: "ultrafast" }, { now: Date.parse(now) }));
    expect(ultrafast("2027-03-01T07:59:00Z")).toBeCloseTo(0.00387, 10);
    expect(ultrafast("2027-03-01T08:00:00Z")).toBeCloseTo(0.00774, 10);
    // This model has no published Flex price.
    expect(estimate(codexUsage(raw, { ...sol, tier: "flex" }))).toBeUndefined();
  });

  it("keeps a reported amount, zero included, and never guesses a provider or a model", () => {
    for (const costUsd of [0, 0.09]) expect(codexUsage({ ...raw, costUsd }, sol)).toEqual({ ...raw, inputTokens: 100, costUsd });
    for (const selection of [undefined, { model: sol.model }, { ...sol, model: "private/gpt-6.2-sol" }, { ...sol, provider: "proxy" }, { ...sol, tier: "unknown" }]) {
      expect(estimate(codexUsage(raw, selection))).toBeUndefined();
    }
  });

  it("prices known Gemini families at the rate of the day", () => {
    const at = (model: string, day: string, cacheWrites?: number) => estimate(antigravityUsage(raw, model, { now: Date.parse(day + "T12:00:00Z"), cacheWrites }));
    expect(at("gemini-4-hydrogen-xhigh", "2026-12-24")).toBeCloseTo(0.0023175, 10);
    expect(at("gemini-4-carbon", "2026-11-30")).toBeCloseTo(0.00309, 10);
    expect(at("gemini-4-carbon", "2026-12-01")).toBeCloseTo(0.00618, 10);
    expect(at("custom-gemini-4-neon", "2026-12-24")).toBeUndefined();
    // From 2027-01-12 cache writes have their own price, so they must be known to be zero.
    expect(at("gemini-4-neon", "2027-01-12")).toBeUndefined();
    expect(at("gemini-4-neon", "2027-01-12", 0)).toBeCloseTo(0.004635, 10);
    expect(at("gemini-4-neon", "2026-12-24", 5)).toBeUndefined();
  });

  it("applies the official provider's UTC peak windows and holiday exclusions", () => {
    const selection = { provider: "deepseek-official", model: "deepseek-flash" };
    const cost = (time: string) => estimate(deepSeekUsage(raw, selection, new Date(time + ":00Z")));
    const base = 0.0002127;
    for (const hour of ["01", "03", "06", "09"]) expect(cost("2026-12-22T" + hour + ":00")).toBeCloseTo(base * 2, 10);
    for (const time of ["2026-12-22T00:59", "2026-12-22T04:00", "2026-12-22T10:00", "2026-12-26T06:00", "2027-01-01T06:00"]) {
      expect(cost(time)).toBeCloseTo(base, 10);
    }
    expect(estimate(deepSeekUsage(raw, { ...selection, provider: "proxy" }))).toBeUndefined();
  });
});

describe("usage of a whole turn", () => {
  it("adds parts and marks the total when a part has tokens without an amount", () => {
    const counts = { inputTokens: 1, outputTokens: 2 };
    expect(addUsage(undefined, counts)).toBe(counts);
    expect(addUsage({ ...counts, costUsd: 0 }, { ...counts, costUsd: 0.5 })).toEqual({ inputTokens: 2, outputTokens: 4, costUsd: 0.5 });
    expect(addUsage({ ...counts, estimatedCostUsd: 0.1 }, { ...counts, costUsd: 0.5 })).toEqual({ inputTokens: 2, outputTokens: 4, costUsd: 0.5, estimatedCostUsd: 0.1 });
    const mixed = addUsage({ ...counts, estimatedCostUsd: 0.1 }, counts)!;
    expect(mixed).toEqual({ inputTokens: 2, outputTokens: 4, estimatedCostUsd: 0.1, unpriced: true });
    expect(addUsage(mixed, { ...counts, costUsd: 1 })).toMatchObject({ unpriced: true });
    // Without any amount the whole usage is unpriced anyway; a request without tokens lacks nothing.
    expect(addUsage(counts, counts)).toEqual({ inputTokens: 2, outputTokens: 4 });
    expect(addUsage({ inputTokens: 0, outputTokens: 0 }, { ...counts, costUsd: 1 })).toEqual({ ...counts, costUsd: 1 });
    expect([lacksAmount(counts), lacksAmount({ ...counts, costUsd: 0 }), lacksAmount(mixed)]).toEqual([true, false, true]);
  });

  it("moves ACP cache and thought tokens only when the reported total proves where they belong", () => {
    expect(readAcpUsage({ inputTokens: 50, outputTokens: 9, cachedReadTokens: 12, totalTokens: 59 }))
      .toEqual({ usage: { inputTokens: 38, outputTokens: 9, cachedTokens: 12 }, exact: true });
    expect(readAcpUsage({ inputTokens: 50, outputTokens: 9, cachedReadTokens: 12, cachedWriteTokens: 3, thoughtTokens: 4, totalTokens: 78 }))
      .toEqual({ usage: { inputTokens: 50, outputTokens: 13, cachedTokens: 15 }, cacheWrites: 3, exact: true });
    expect(readAcpUsage({ inputTokens: 50, outputTokens: 9, thoughtTokens: 4, totalTokens: 999 }))
      .toEqual({ usage: { inputTokens: 50, outputTokens: 9 }, exact: false });
    // Without a total it is open whether the input includes the cache.
    expect(readAcpUsage({ inputTokens: 50, outputTokens: 9, cachedReadTokens: 12 })?.exact).toBe(false);
    expect(readAcpUsage({ inputTokens: 50, outputTokens: 9 })?.exact).toBe(true);
    expect([readAcpUsage(undefined), readAcpUsage("x")]).toEqual([undefined, undefined]);
  });
});

describe("usage ledger coverage", () => {
  it("keeps reported, estimated and missing amounts apart, and the day, month and lifetime totals equal", () => inTempDir(async dir => {
    const store = new UsageStore(dir), now = new Date("2026-12-22T01:00:00Z");
    const priced = codexUsage(raw, sol);
    await store.record({ ...priced, estimateRatesDate: "2026-12-24" }, now);
    await store.record({ ...raw, costUsd: 0 }, now); // known zero
    await store.record({ ...raw, costUsd: 0.25 }, now);
    await store.record(raw, now); // no price
    await store.record({ ...priced, costUsd: 0.5, unpriced: true }, now); // all three in one turn
    await store.recordUnmetered(now);
    const data = (await readDashboardUsage(dir))!;
    expect(data.total).toMatchObject({
      requestCount: 5, reportedCostRequestCount: 2, estimatedRequestCount: 1, unpricedRequestCount: 2, unmeteredRequestCount: 1,
      totalCostUsd: 0.75, estimatedCostUsd: 0.00258, estimateRatesDate: "2026-12-24",
    });
    expect(data.daily["2026-12-22"]).toEqual(data.total);
    expect(data.monthly["2026-12"]).toEqual(data.total);
  }));

  it("sums a model change inside a period from the price of each turn, across days and months", () => inTempDir(async dir => {
    const store = new UsageStore(dir);
    const turns = [["2026-11-30", "gpt-6.2-sol"], ["2026-12-01", "gpt-6-luna"], ["2026-12-02", "gpt-5.5"], ["2026-12-02", "not-listed"]] as const;
    const costs = [0.00129, 0.000069, 0.00395];
    for (const [day, model] of turns) await store.record(codexUsage(raw, { provider: "openai", model }), new Date(day + "T12:00:00Z"));
    const data = (await readDashboardUsage(dir))!;
    expect(data.monthly["2026-11"]!.estimatedCostUsd).toBeCloseTo(costs[0]!, 10);
    expect(data.monthly["2026-12"]!.estimatedCostUsd).toBeCloseTo(costs[1]! + costs[2]!, 10);
    expect(data.daily["2026-12-02"]).toMatchObject({ requestCount: 2, estimatedRequestCount: 1, unpricedRequestCount: 1 });
    for (const buckets of [data.daily, data.monthly]) {
      const sum = (key: "estimatedCostUsd" | "requestCount" | "totalInputTokens" | "totalCachedTokens" | "totalOutputTokens") =>
        Object.values(buckets).reduce((total, bucket) => total + (bucket[key] ?? 0), 0);
      expect(sum("estimatedCostUsd")).toBeCloseTo(data.total.estimatedCostUsd!, 10);
      for (const key of ["requestCount", "totalInputTokens", "totalCachedTokens", "totalOutputTokens"] as const) expect(sum(key)).toBe(data.total[key]);
    }
  }));

  it("leaves the totals of an old file unpriced and shows them as earlier records", () => inTempDir(async dir => {
    const legacy = { totalInputTokens: 1, totalCachedTokens: 0, totalOutputTokens: 2, requestCount: 7, lastUpdatedAt: "", totalCostUsd: 0 };
    await writeFile(path.join(dir, "usage.json"), JSON.stringify(legacy));
    expect(renderUsageMessage(await new UsageStore(dir).load(), "en")).toContain("Reported cost: —");
    await recordBridgeTurnUsage(dir, codexUsage(raw, sol), undefined);
    const { total } = (await readDashboardUsage(dir))!;
    expect(total).toMatchObject({ requestCount: 8, estimatedRequestCount: 1, estimatedCostUsd: 0.00129, estimateRatesDate: PRICES_CHECKED });
    expect(total).not.toHaveProperty("unpricedRequestCount");
    for (const text of [renderUsageMessage(total, "en"), JSON.stringify(renderCommandUsageCard(total, "en"))]) {
      expect(text).toContain("$0.0013");
      expect(text).toContain("excluded from the budget");
      expect(text).toContain("7 earlier requests");
    }
  }));

  it("records a failed or cancelled turn with its estimate and never charges an estimate to the budget", () => inTempDir(async dir => {
    const priced = codexUsage(raw, sol);
    expect((await recordBridgeTurnUsage(dir, priced, 0.0001))?.reachedBudget).toBe(false);
    const failed = withFailedTurnUsage(new Error("stopped"), { ...priced, unpriced: true });
    expect(failedTurnUsage(failed)).toEqual({ ...priced, unpriced: true });
    expect(await recordFailedTurnUsage(dir, failed, 0.0001)).toBe(true);
    expect(await recordFailedTurnUsage(dir, withFailedTurnUsage(new Error("refused"), { inputTokens: 0, outputTokens: 0 }))).toBe(false);
    expect(await new UsageStore(dir).load()).toMatchObject({ requestCount: 2, estimatedRequestCount: 1, unpricedRequestCount: 1, estimatedCostUsd: 0.00258, totalCostUsd: 0 });
    expect((await recordBridgeTurnUsage(dir, { ...raw, costUsd: 0.01 }, 0.0001))?.reachedBudget).toBe(true);
  }));
});

it("rejects ACP measurements with fractional, negative or unsafe token counts", () => {
  for (const value of [0.5, -1, 2 ** 53, 1e100, Infinity]) {
    expect(readAcpUsage({ inputTokens: value, outputTokens: 0 })).toBeUndefined();
  }
  expect(readAcpUsage({ inputTokens: Number.MAX_SAFE_INTEGER, outputTokens: 1 })).toBeUndefined();
});
