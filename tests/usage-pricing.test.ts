import { mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { antigravityUsage, codexUsage, deepSeekUsage } from "../src/codex/usage-pricing.js";
import { readDashboardUsage } from "../src/runtime/bot-dashboard.js";
import { recordBridgeTurnUsage } from "../src/runtime/bridge-turn.js";
import { renderCommandUsageCard } from "../src/core/command-cards.js";
import { renderUsageMessage } from "../src/runtime/message-renderer.js";
import { UsageStore } from "../src/state/usage-store.js";

const raw = { inputTokens: 1000, cachedTokens: 900, outputTokens: 100 };

describe("usage pricing", () => {
  it("keeps cache distinct, respects explicit zeroes, tiers and the per-request long-context cutoff", () => {
    const sol = { model: "gpt-6.2-sol" };
    expect(codexUsage(raw, sol)).toEqual({ ...raw, inputTokens: 100, estimatedCostUsd: 0.00129 });
    expect(codexUsage(raw, { ...sol, tier: "priority" }).estimatedCostUsd).toBeCloseTo(0.00258, 10);
    expect(codexUsage({ ...raw, inputTokens: 272000 }, sol).estimatedCostUsd).toBeCloseTo(0.54329, 10);
    expect(codexUsage({ ...raw, inputTokens: 272001 }, sol).estimatedCostUsd).toBeCloseTo(1.086084, 10);
    for (const costUsd of [0, 0.09]) {
      expect(codexUsage({ ...raw, costUsd }, sol)).toEqual({ ...raw, inputTokens: 100, costUsd });
    }
    for (const selection of [undefined, { model: "private/gpt-6.2-sol" }, { ...sol, provider: "proxy" }, { ...sol, tier: "unknown" }]) {
      expect(codexUsage(raw, selection).estimatedCostUsd).toBeUndefined();
    }
    expect(codexUsage({ ...raw, inputTokens: 1 }, sol).estimatedCostUsd).toBeUndefined();
  });

  it("prices only known Gemini families including effort presets", () => {
    expect(antigravityUsage(raw, "gemini-4-hydrogen-xhigh").estimatedCostUsd).toBeCloseTo(0.0023175, 10);
    expect(antigravityUsage(raw, "custom-gemini-4-neon").estimatedCostUsd).toBeUndefined();
  });

  it("applies the official provider's UTC peak windows and holiday exclusions", () => {
    const selection = { provider: "deepseek-official", model: "deepseek-flash" };
    const cost = (time: string) => deepSeekUsage(raw, selection, new Date(time + ":00Z")).estimatedCostUsd;
    const base = 0.0002127;
    for (const hour of ["01", "03", "06", "09"]) expect(cost("2026-12-22T" + hour + ":00")).toBeCloseTo(base * 2, 10);
    for (const time of ["2026-12-22T00:59", "2026-12-22T04:00", "2026-12-22T10:00", "2026-12-26T06:00", "2027-01-01T06:00"]) {
      expect(cost(time)).toBeCloseTo(base, 10);
    }
    expect(deepSeekUsage(raw, { ...selection, provider: "proxy" }).estimatedCostUsd).toBeUndefined();
  });

  it("keeps estimates outside the budget, preserves legacy totals and exposes mixed coverage across all periods", async () => {
    const dir = await mkdtemp(path.join(os.tmpdir(), "usage-price-"));
    try {
      const legacy = { totalInputTokens: 1, totalCachedTokens: 0, totalOutputTokens: 2, requestCount: 1, lastUpdatedAt: "", totalCostUsd: 0 };
      await writeFile(path.join(dir, "usage.json"), JSON.stringify(legacy));
      const store = new UsageStore(dir);
      const now = new Date("2026-12-22T01:00:00Z");
      const priced = codexUsage(raw, { model: "gpt-6.2-sol" });
      await store.record(priced, now);
      await store.record({ ...priced, costUsd: 0 }, now);
      await store.record(raw, now);
      await store.recordUnmetered(now);
      const data = (await readDashboardUsage(dir))!;
      const counts = { reportedCostRequestCount: 1, estimatedRequestCount: 1, estimatedCostUsd: 0.00129,
        unpricedRequestCount: 1, unmeteredRequestCount: 1, totalCostUsd: 0 };
      expect(data.daily["2026-12-22"]).toMatchObject({ ...counts, requestCount: 3 });
      expect(data.monthly["2026-12"]).toEqual(data.daily["2026-12-22"]);
      expect(data.total).toMatchObject({ ...counts, requestCount: 4 });
      for (const text of [renderUsageMessage(data.total, "en"), JSON.stringify(renderCommandUsageCard(data.total, "en"))]) {
        expect(text).toContain("$0.0000");
        expect(text).toContain("$0.0013");
        expect(text).toContain("excluded from the budget");
      }
      expect(renderUsageMessage(legacy, "en")).toContain("Reported cost: —");
      const result = await recordBridgeTurnUsage(dir, priced, 0.0001);
      expect(result?.reachedBudget).toBe(false);
      expect(result?.usage.estimatedCostUsd).toBeCloseTo(0.00258, 10);
      expect((await recordBridgeTurnUsage(dir, { ...raw, costUsd: 0.01 }, 0.0001))?.reachedBudget).toBe(true);
    } finally { await rm(dir, { recursive: true, force: true }); }
  });
});
