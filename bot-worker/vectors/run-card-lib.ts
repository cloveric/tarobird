// A clock and a channel for driving the real TypeScript controller: time moves
// only when nothing else is left to run, so a script gives the same calls at
// the same milliseconds every time. Import before anything that uses timers.
import { AsyncResource } from "node:async_hooks";
import { createHash } from "node:crypto";

type Timer = { due: number; seq: number; run: () => void };
const immediate = globalThis.setImmediate;
let timers: Timer[] = [], seq = 0;
export const clock = { now: 0, tie: false };
export const WALL = 1_800_000_000_000;
Object.defineProperty(performance, "now", { value: () => clock.now });
Date.now = () => WALL;
globalThis.setTimeout = ((fn: (...args: unknown[]) => void, ms = 0, ...args: unknown[]) => {
  const timer: Timer = { due: clock.now + Math.max(1, Math.trunc(ms)), seq: seq++, run: AsyncResource.bind(() => fn(...args)) };
  timers.push(timer);
  return { timer, unref() { return this; }, ref() { return this; } };
}) as unknown as typeof setTimeout;
globalThis.clearTimeout = ((handle?: { timer: Timer }) => { timers = timers.filter((timer) => timer !== handle?.timer); }) as unknown as typeof clearTimeout;
process.on("unhandledRejection", () => undefined);

export const sleep = (ms: number): Promise<void> => new Promise((resolve) => { setTimeout(resolve, ms); });
const quiet = (): Promise<void> => new Promise((resolve) => { immediate(resolve); });
/** Runs until no timer is left. Two timers due in the same millisecond make the order a matter of taste: noted as a tie. */
export async function runClock(until = Number.POSITIVE_INFINITY): Promise<void> {
  for (await quiet(); timers.length; await quiet()) {
    const due = Math.min(...timers.map((timer) => timer.due));
    if (due > until) return;
    const [first, ...others] = timers.filter((timer) => timer.due === due).sort((a, b) => a.seq - b.seq);
    if (others.length) clock.tie = true;
    clock.now = due;
    timers = timers.filter((timer) => timer !== first);
    first!.run();
  }
}
export const resetClock = (): void => { timers = []; clock.now = 1000; clock.tie = false; };

export type Next = () => number;
export function random(seed: number): Next {
  let state = seed >>> 0;
  return () => { state = (state + 0x6d2b79f5) >>> 0; let t = state; t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
}
export const pick = <T>(next: Next, list: readonly T[]): T => list[Math.floor(next() * list.length)]!;
export const int = (next: Next, from: number, to: number): number => from + Math.floor(next() * (to - from + 1));

/** Rust text has no half characters: where JavaScript cuts one in two, the port drops the half. */
const whole = (text: string): string => text.replace(/[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g, "");
export function clean(value: unknown, sort = false): unknown {
  if (typeof value === "string") return whole(value);
  if (Array.isArray(value)) return value.map((item) => clean(item, sort));
  if (!value || typeof value !== "object") return value;
  const entries = Object.entries(value).filter(([, item]) => item !== undefined).map(([key, item]) => [key, clean(item, sort)] as const);
  return Object.fromEntries(sort ? entries.sort(([a], [b]) => (a < b ? -1 : 1)) : entries);
}
const full = process.env.RUN_CARD_FULL === "1";
export const digest = (text: string): string => (full ? text : createHash("sha256").update(text).digest("hex").slice(0, 10));
/** The card without the random id of its run. */
export function cardText(card: Record<string, unknown>): string {
  const { appRun, ...body } = card as { appRun?: { summary?: Record<string, unknown> } };
  const run = appRun && { ...appRun, summary: { ...appRun.summary, id: undefined } };
  return `${JSON.stringify(clean(body))}\n${JSON.stringify(clean(run, true))}`;
}
/** An accepted input can split an emoji when a citation before it changes its length; the port keeps it whole. */
export const splitsCharacter = (card: Record<string, unknown>): boolean => { const { appRun: _, ...body } = card; return /"\\ud[c-f]|\\ud[89ab][0-9a-f]{2}"/.test(JSON.stringify(body)); };
