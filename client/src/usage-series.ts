import type { BotDashboard, DashboardUsageBucket } from "../../src/client-protocol/dashboard.js";
import {
  currentUtcDateKey,
  extractUsageBucketForRange,
  isDateRangeValid,
  isValidUtcDateKey,
  usageBotKey,
  type UsageBotSnapshot,
  type UsageOverviewRange,
} from "./usage-overview.js";

/** The columns of a usage chart. Keys are UTC days (YYYY-MM-DD) or months (YYYY-MM). */
export type UsageTimeline = {
  unit: "day" | "month";
  keys: string[];
  /** How many of the keys have begun; the days after them cannot have usage yet. */
  begun: number;
};

export type UsageMeasure = "tokens" | "amount";

export type UsageSeries = {
  id: string;
  label: string;
  color: string;
  /** Drawn together with the other series that have no colour of their own. */
  other?: boolean;
  values: number[];
};

export const USAGE_COLOR_COUNT = 7;
/** More day columns than this are too thin to read or to hit; months replace them. */
const MAX_DAY_COLUMNS = 62;
const MAX_MONTH_COLUMNS = 120;
const DAY_MS = 86_400_000;

type Ledger = BotDashboard["usage"];

const isMonthKey = (key: string) => /^\d{4}-(0[1-9]|1[0-2])$/.test(key);
const dayTime = (key: string) => Date.parse(`${key}T00:00:00.000Z`);
const lastDayOf = (month: string) =>
  new Date(Date.UTC(Number(month.slice(0, 4)), Number(month.slice(5, 7)), 0)).toISOString().slice(0, 10);

export function shiftUtcMonth(month: string, by: number): string {
  return new Date(Date.UTC(Number(month.slice(0, 4)), Number(month.slice(5, 7)) - 1 + by, 1)).toISOString().slice(0, 7);
}

function dayKeys(start: string, end: string): string[] {
  const keys: string[] = [];
  for (let time = dayTime(start); time <= dayTime(end); time += DAY_MS) keys.push(new Date(time).toISOString().slice(0, 10));
  return keys;
}

function monthKeys(start: string, end: string): string[] {
  const keys: string[] = [];
  for (let month = end; month >= start && keys.length < MAX_MONTH_COLUMNS; month = shiftUtcMonth(month, -1)) keys.unshift(month);
  return keys;
}

const fitsDays = (start: string, end: string) => (dayTime(end) - dayTime(start)) / DAY_MS < MAX_DAY_COLUMNS;

/** First and last day with a record, from the day and the month buckets of every ledger. */
function recordedSpan(ledgers: readonly Ledger[]): { first: string; last: string; firstDay?: string } | undefined {
  let first: string | undefined, last: string | undefined, firstDay: string | undefined;
  const see = (start: string, end: string) => {
    if (!first || start < first) first = start;
    if (!last || end > last) last = end;
  };
  for (const usage of ledgers) {
    for (const key of Object.keys(usage?.daily ?? {})) {
      if (!isValidUtcDateKey(key)) continue;
      see(key, key);
      if (!firstDay || key < firstDay) firstDay = key;
    }
    for (const key of Object.keys(usage?.monthly ?? {})) if (isMonthKey(key)) see(`${key}-01`, `${key}-01`);
  }
  return first && last ? { first, last, firstDay } : undefined;
}

/** The oldest month any of the ledgers knows about, or the current one. */
export function earliestUsageMonth(ledgers: readonly Ledger[], now: Date): string {
  const current = currentUtcDateKey(now).slice(0, 7), first = recordedSpan(ledgers)?.first.slice(0, 7);
  return first && first < current ? first : current;
}

export function usageTimeline(range: UsageOverviewRange, ledgers: readonly Ledger[], now: Date): UsageTimeline {
  const today = currentUtcDateKey(now);
  const days = (start: string, end: string): UsageTimeline => {
    const keys = dayKeys(start, end);
    return { unit: "day", keys, begun: keys.filter((key) => key <= today).length };
  };
  const months = (start: string, end: string): UsageTimeline => {
    const keys = monthKeys(start.slice(0, 7), end.slice(0, 7));
    return { unit: "month", keys, begun: keys.filter((key) => key <= today.slice(0, 7)).length };
  };
  if (range.kind === "month") return days(`${range.month}-01`, lastDayOf(range.month));
  const span = recordedSpan(ledgers);
  if (range.kind === "date_range") {
    if (!isDateRangeValid(range.startDate, range.endDate)) return { unit: "day", keys: [], begun: 0 };
    if (fitsDays(range.startDate, range.endDate)) return days(range.startDate, range.endDate);
    // A typed year such as 0002 must not produce thousands of empty columns.
    const first = span && span.first > range.startDate ? span.first : range.startDate;
    const until = span && span.last > today ? span.last : today;
    const last = until < range.endDate ? until : range.endDate;
    return first > last ? { unit: "month", keys: [], begun: 0 } : months(first, last);
  }
  if (!span) return { unit: "day", keys: [], begun: 0 };
  const last = span.last > today ? span.last : today;
  // Days can stand for the whole time only when no older month lacks its days.
  return span.firstDay && span.first.slice(0, 7) === span.firstDay.slice(0, 7) && fitsDays(span.firstDay, last)
    ? days(span.firstDay, last)
    : months(span.first, last);
}

/** What one ledger recorded in one column of the timeline. */
export function usageBucketAt(
  usage: Ledger,
  timeline: UsageTimeline,
  key: string,
  range: UsageOverviewRange,
): DashboardUsageBucket | undefined {
  if (timeline.unit === "day") return usage?.daily[key];
  if (range.kind !== "date_range") return usage?.monthly[key];
  const start = `${key}-01`, end = lastDayOf(key);
  return extractUsageBucketForRange(usage, {
    kind: "date_range",
    startDate: start > range.startDate ? start : range.startDate,
    endDate: end < range.endDate ? end : range.endDate,
  });
}

export function usageBucketTokens(bucket: DashboardUsageBucket | undefined): number {
  return bucket ? bucket.totalInputTokens + bucket.totalOutputTokens + bucket.totalCachedTokens : 0;
}

export function usageBucketAmount(bucket: DashboardUsageBucket | undefined): number {
  return bucket ? bucket.totalCostUsd + (bucket.estimatedCostUsd ?? 0) : 0;
}

/**
 * One colour per Bot. The Bots with the most tokens of all time own the colours,
 * so a Bot looks the same in every month and in every selection. A selection of
 * smaller Bots borrows the colours that none of its members owns.
 * Bots without an entry share the neutral colour.
 */
export function usageBotColors(
  snapshots: readonly UsageBotSnapshot[],
  selected: (key: string) => boolean,
): { order: string[]; colors: Map<string, number> } {
  const ranked = snapshots
    .map((snapshot, index) => ({ key: usageBotKey(snapshot.hostId, snapshot.botId), tokens: usageBucketTokens(snapshot.usage?.total), index }))
    .sort((a, b) => b.tokens - a.tokens || a.index - b.index)
    .map((item) => item.key);
  const order = ranked.filter(selected);
  const colors = new Map<string, number>();
  ranked.slice(0, USAGE_COLOR_COUNT).forEach((key, index) => { if (selected(key)) colors.set(key, index); });
  const free = Array.from({ length: USAGE_COLOR_COUNT }, (_, index) => index).filter((index) => ![...colors.values()].includes(index));
  for (const key of order) if (!colors.has(key) && free.length) colors.set(key, free.shift()!);
  return { order, colors };
}

/** Up to three round grid values above zero, and the height the chart ends at. */
export function usageTicks(max: number): { top: number; ticks: number[] } {
  if (!(max > 0)) return { top: 1, ticks: [] };
  const rough = max / 3, power = 10 ** Math.floor(Math.log10(rough));
  const step = [1, 2, 2.5, 5, 10].map((factor) => factor * power).find((value) => value * 3 >= max * 0.999999)!;
  const count = Math.max(1, Math.ceil(max / step - 1e-6));
  return { top: step * count, ticks: Array.from({ length: count }, (_, index) => step * (index + 1)) };
}

/** Two decimals, or four for amounts that two would show as nothing. */
export function formatUsageAmount(amount: number): string {
  const digits = amount > 0 && amount < 0.01 ? 4 : 2;
  return `$${amount.toLocaleString("en-US", { minimumFractionDigits: digits, maximumFractionDigits: digits })}`;
}

/** "0.0%" would read as nothing used. */
export function formatUsageShare(part: number, whole: number): string {
  if (!(whole > 0)) return "—";
  const percent = 100 * part / whole;
  return percent > 0 && percent < 0.1 ? "<0.1%" : `${percent.toFixed(1)}%`;
}
