import { describe, expect, it } from "vitest";
import type { BotDashboard, DashboardUsageBucket } from "../../src/client-protocol/dashboard.js";
import { usageBotKey, type UsageBotSnapshot } from "../src/usage-overview.js";
import { earliestUsageMonth, formatUsageAmount, formatUsageShare, shiftUtcMonth, usageBotColors, usageBucketAt, usageBucketTokens, usageTicks, usageTimeline } from "../src/usage-series.js";

const now = new Date("2026-12-24T23:30:00.000Z");
const bucket = (input: number): DashboardUsageBucket => ({ totalInputTokens: input, totalOutputTokens: 0, totalCachedTokens: 0, totalCostUsd: 0, requestCount: 1, unmeteredRequestCount: 0, lastUpdatedAt: "" });
const ledger = (daily: Record<string, number>, monthly: Record<string, number> = {}): BotDashboard["usage"] => ({
  source: "current", total: bucket(0),
  daily: Object.fromEntries(Object.entries(daily).map(([key, value]) => [key, bucket(value)])),
  monthly: Object.fromEntries(Object.entries(monthly).map(([key, value]) => [key, bucket(value)])),
});

describe("usage timeline", () => {
  it("shows every UTC day of a month and knows which have begun", () => {
    const december = usageTimeline({ kind: "month", month: "2026-12" }, [], now);
    expect([december.unit, december.keys.length, december.keys[0], december.keys.at(-1), december.begun]).toEqual(["day", 31, "2026-12-01", "2026-12-31", 24]);
    expect(usageTimeline({ kind: "month", month: "2028-02" }, [], now).keys).toHaveLength(29);
    expect(usageTimeline({ kind: "month", month: "2026-02" }, [], now).keys).toHaveLength(28);
  });

  it("uses days for short ranges, months for long ones, and survives absurd dates", () => {
    const usage = ledger({ "2026-10-30": 5, "2026-12-02": 7 }, { "2026-10": 5, "2026-12": 7 });
    expect(usageTimeline({ kind: "date_range", startDate: "2026-11-28", endDate: "2026-12-03" }, [usage], now).keys).toHaveLength(6);
    const long = usageTimeline({ kind: "date_range", startDate: "0002-01-01", endDate: "9999-12-31" }, [usage], now);
    expect(long).toEqual({ unit: "month", keys: ["2026-10", "2026-11", "2026-12"], begun: 3 });
    expect(usageTimeline({ kind: "date_range", startDate: "2026-12-02", endDate: "2026-12-01" }, [usage], now).keys).toEqual([]);
    expect(usageTimeline({ kind: "date_range", startDate: "2027-02-01", endDate: "2027-12-01" }, [usage], now).keys).toEqual([]);
  });

  it("cuts the first and last month of a long range to the chosen days", () => {
    const usage = ledger({ "2026-09-01": 1, "2026-09-30": 2, "2026-10-10": 4, "2026-12-20": 8, "2026-12-24": 16 });
    const range = { kind: "date_range", startDate: "2026-09-02", endDate: "2026-12-20" } as const;
    const timeline = usageTimeline(range, [usage], now);
    expect(timeline.keys).toEqual(["2026-09", "2026-10", "2026-11", "2026-12"]);
    expect(timeline.keys.map((key) => usageBucketTokens(usageBucketAt(usage, timeline, key, range)))).toEqual([2, 4, 0, 8]);
  });

  it("shows all time by day only while the days cover it", () => {
    expect(usageTimeline({ kind: "all_time" }, [ledger({ "2026-12-20": 1 }, { "2026-12": 1 })], now)).toMatchObject({ unit: "day", begun: 5 });
    // A month from before the days were kept.
    expect(usageTimeline({ kind: "all_time" }, [ledger({ "2026-12-20": 1 }, { "2026-11": 9, "2026-12": 1 })], now)).toMatchObject({ unit: "month", keys: ["2026-11", "2026-12"] });
    expect(usageTimeline({ kind: "all_time" }, [ledger({}), null], now).keys).toEqual([]);
    expect(usageTimeline({ kind: "all_time" }, [ledger({ junk: 1 }, { "1990-13": 1, "1900-01": 1 })], now).keys).toHaveLength(120);
  });

  it("finds the oldest month and steps over the new year", () => {
    expect(earliestUsageMonth([ledger({ "2026-10-30": 1 }), ledger({}, { "2026-09": 1 }), null], now)).toBe("2026-09");
    expect(earliestUsageMonth([ledger({}, { "2027-05": 1 })], now)).toBe("2026-12");
    expect([shiftUtcMonth("2026-01", -1), shiftUtcMonth("2026-12", 1)]).toEqual(["2025-12", "2027-01"]);
  });
});

describe("usage colours", () => {
  const snapshot = (index: number): UsageBotSnapshot => ({ hostId: "h", hostName: "macmini", hostOnline: true, botId: `b${index}`, botName: `B${index}`, engine: "", model: "", status: "ready",
    usage: { source: "current", total: bucket(100 - index), daily: {}, monthly: {} }, warnings: [] });
  const bots = Array.from({ length: 10 }, (_, index) => snapshot(index)), key = (index: number) => usageBotKey("h", `b${index}`);

  it("gives the seven largest Bots a colour and leaves the rest neutral", () => {
    const { order, colors } = usageBotColors([...bots].reverse(), () => true);
    expect(order).toEqual(bots.map((_, index) => key(index)));
    expect(order.map((item) => colors.get(item))).toEqual([0, 1, 2, 3, 4, 5, 6, undefined, undefined, undefined]);
  });

  it("keeps a Bot's colour in every selection and lends the free ones to smaller Bots", () => {
    const chosen = new Set([key(2), key(5), key(8), key(9)]), { colors } = usageBotColors(bots, (item) => chosen.has(item));
    expect([colors.get(key(2)), colors.get(key(5))]).toEqual([2, 5]);
    expect([colors.get(key(8)), colors.get(key(9))]).toEqual([0, 1]);
  });
});

describe("usage numbers", () => {
  it.each([[1_500_000, 1_500_000, [500_000, 1_000_000, 1_500_000]], [1_510_000, 2_000_000, [1_000_000, 2_000_000]], [7, 7.5, [2.5, 5, 7.5]], [0.004, 0.004, [0.002, 0.004]]])("puts at most three round lines under %d", (max, top, ticks) => {
    const result = usageTicks(max);
    expect(result.top).toBeCloseTo(top, 9);
    result.ticks.forEach((value, index) => expect(value).toBeCloseTo(ticks[index]!, 9));
    expect(result.ticks).toHaveLength(ticks.length);
  });

  it("has no lines without data", () => expect(usageTicks(0)).toEqual({ top: 1, ticks: [] }));

  it("never rounds something down to nothing", () => {
    expect([0, 0.0042, 0.01, 12.345, 1234.5].map(formatUsageAmount)).toEqual(["$0.00", "$0.0042", "$0.01", "$12.35", "$1,234.50"]);
    expect([formatUsageShare(1, 5000), formatUsageShare(0, 5), formatUsageShare(1, 3), formatUsageShare(1, 0)]).toEqual(["<0.1%", "0.0%", "33.3%", "—"]);
  });
});
