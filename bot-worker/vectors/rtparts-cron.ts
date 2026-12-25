// When croner's timers fire, for the cron scheduler of crates/runtime: with
// ticking time, a sleeping computer and a clock that is set.
// Run: npx tsx bot-worker/vectors/rtparts-cron.ts
import { writeFileSync } from "node:fs";

import { Cron } from "croner";

/** Timers go with `elapsed`; the clock is `elapsed` plus an offset that can be set. */
class Clock {
  static readonly RealDate = Date;
  static readonly real = { Date, setTimeout, clearTimeout };
  private elapsed = 0;
  private offset: number;
  private next = 1;
  private readonly timers = new Map<number, { at: number; run: () => void }>();
  constructor(start: number) {
    this.offset = start;
    const now = () => this.offset + this.elapsed;
    globalThis.Date = class extends Clock.RealDate {
      constructor(...args: unknown[]) { super(...(args.length ? args : [now()]) as [number]); }
      static override now = now;
    } as DateConstructor;
    globalThis.setTimeout = ((run: () => void, ms = 0) => {
      const id = this.next++;
      this.timers.set(id, { at: this.elapsed + Math.max(1, Math.trunc(ms)), run });
      return { id, unref() {} };
    }) as unknown as typeof setTimeout;
    globalThis.clearTimeout = ((timer?: { id: number }) => { if (timer) this.timers.delete(timer.id); }) as unknown as typeof clearTimeout;
  }
  private runUntil(end: number): void {
    for (;;) {
      const due = [...this.timers].filter(([, timer]) => timer.at <= end).sort(([a, x], [b, y]) => x.at - y.at || a - b)[0];
      if (!due) break;
      this.timers.delete(due[0]);
      this.elapsed = Math.max(this.elapsed, due[1].at);
      due[1].run();
    }
    this.elapsed = end;
  }
  tick(ms: number): void { this.runUntil(this.elapsed + ms); }
  /** The computer sleeps: every timer that became due fires at the end. */
  jump(ms: number): void { this.elapsed += ms; this.runUntil(this.elapsed); }
  set(ms: number): void { this.offset += ms; }
  uninstall(): void { Object.assign(globalThis, Clock.real); }
}

let state = 20261225;
const random = (limit: number) => {
  state = Math.imul(state ^ (state >>> 15), 0x2c1b3c6d) + 0x9e3779b9 | 0;
  return ((state ^ (state >>> 13)) >>> 0) % limit;
};
const pick = <T>(list: readonly T[]): T => list[random(list.length)]!;

const expressions = ["* * * * *", "*/5 * * * *", "0 * * * *", "30 9 * * *", "0 9 * * 1-5", "15,45 */2 * * *", "0 0 1 * *", "30 2 * * *", "30 1 * * *", "59 23 31 12 *"];
const zones = ["UTC", "Asia/Shanghai", "America/New_York", "Europe/Berlin", "Asia/Kolkata", "Australia/Lord_Howe"];
// Around the changes to and from summer time, a new year and ordinary days.
const starts = ["2026-12-24T23:58:30.123Z", "2026-03-08T06:40:00.000Z", "2026-11-01T05:20:00.001Z", "2026-03-29T00:50:00.500Z", "2026-10-25T00:10:00.000Z", "2026-12-31T23:59:59.999Z", "2026-07-06T12:00:00.000Z"];
const minute = 60_000, hour = 60 * minute;

const timers = [];
for (let index = 0; index < 240; index += 1) {
  const expr = pick(expressions), timezone = pick(zones), start = Date.parse(pick(starts)) + random(3) * random(90_000);
  const steps = Array.from({ length: 2 + random(6) }, () => {
    switch (random(6)) {
      case 0: return ["jump", pick([1_000, 45_000, 3 * minute, hour, 9 * hour, 3 * 24 * hour])] as const;
      case 1: return ["set", pick([-hour, -90_000, -1, 1, 20_000, 2 * hour, 26 * hour])] as const;
      default: return ["tick", pick([1, 999, 29_999, 30_000, 30_001, minute, 5 * minute + 7, 5 * minute, 20 * minute, hour])] as const;
    }
  });
  const clock = new Clock(start);
  try {
    const fired: number[] = [];
    const cron = new Cron(expr, { timezone }, () => { fired.push(Date.now()); });
    for (const [kind, ms] of steps) {
      clock[kind](ms);
    }
    cron.stop();
    timers.push({ expr, timezone, start, steps, fired });
  } finally {
    clock.uninstall();
  }
}
const output = new URL("./rtparts-cron.json", import.meta.url);
writeFileSync(output, JSON.stringify({ timers }) + "\n");
console.log(`${timers.length} timers, ${timers.reduce((sum, item) => sum + item.fired.length, 0)} runs`);
