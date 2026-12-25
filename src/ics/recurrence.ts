import { DAY, readWall, type WallTime } from "./wall.js";

const WEEKDAYS = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"];
type Frequency = "DAILY" | "WEEKLY" | "MONTHLY" | "YEARLY";
export type Rule = {
  frequency: Frequency; interval: number; count?: number; until?: WallTime;
  /** Weekdays from Sunday = 0; `nth` counts them within the month or year, from its end when negative. */
  weekdays: { day: number; nth: number }[]; monthDays: number[]; months: number[]; positions: number[]; weekStart: number;
};
/** Shared by everything that is worked out for one answer, so that no file can keep the Host busy. */
export type Budget = { left: number };

const numbers = (raw: string | undefined, low: number, high: number): number[] | undefined => {
  if (raw === undefined) return [];
  const list = raw.split(",").map(Number);
  return list.every(value => Number.isInteger(value) && value !== 0 && value >= low && value <= high) ? list : undefined;
};

/** Undefined for a rule that is damaged or repeats in a way no calendar App creates, such as every hour or by week number. */
export function readRule(raw: string): Rule | undefined {
  const parts = new Map(raw.trim().toUpperCase().split(";").filter(Boolean).map(part => { const [name, value = ""] = part.split("=", 2) as [string, string?]; return [name.trim(), value.trim()] as const; }));
  const frequency = parts.get("FREQ") as Frequency;
  if (!["DAILY", "WEEKLY", "MONTHLY", "YEARLY"].includes(frequency)) return undefined;
  if (["BYSECOND", "BYMINUTE", "BYHOUR", "BYYEARDAY", "BYWEEKNO"].some(name => parts.has(name))) return undefined;
  const weekdays = (parts.get("BYDAY")?.split(",") ?? []).map(value => /^([+-]?\d{1,2})?(SU|MO|TU|WE|TH|FR|SA)$/.exec(value.trim()));
  const monthDays = numbers(parts.get("BYMONTHDAY"), -31, 31), months = numbers(parts.get("BYMONTH"), 1, 12), positions = numbers(parts.get("BYSETPOS"), -366, 366);
  const interval = Number(parts.get("INTERVAL") ?? 1), count = parts.has("COUNT") ? Number(parts.get("COUNT")) : undefined;
  if (weekdays.includes(null) || !monthDays || !months || !positions || !Number.isInteger(interval) || interval < 1 || count !== undefined && (!Number.isInteger(count) || count < 1)) return undefined;
  const until = parts.has("UNTIL") ? readWall(parts.get("UNTIL")!) : undefined;
  if (parts.has("UNTIL") && !until) return undefined;
  return {
    frequency, interval, ...(count === undefined ? {} : { count }), ...(until ? { until } : {}),
    weekdays: weekdays.map(found => ({ nth: Number(found![1] ?? 0), day: WEEKDAYS.indexOf(found![2]!) })), monthDays, months, positions, weekStart: Math.max(0, WEEKDAYS.indexOf(parts.get("WKST") ?? "MO")),
  };
}

const at = (year: number, month: number, day: number) => new Date(0).setUTCFullYear(year, month, day);
const lengthOf = (year: number, month: number) => new Date(at(year, month + 1, 0)).getUTCDate();
const weekday = (day: number) => new Date(day).getUTCDay();

/** Days between two days (the last one included) that fall on the rule's weekdays, counted within them. */
function byWeekday(rule: Rule, from: number, to: number): Set<number> {
  const days = new Set<number>();
  for (const { day, nth } of rule.weekdays) {
    const start = from + (day - weekday(from) + 7) % 7 * DAY, all: number[] = [];
    for (let date = start; date <= to; date += 7 * DAY) all.push(date);
    for (const date of nth ? [all.at(nth > 0 ? nth - 1 : nth)] : all) if (date !== undefined) days.add(date);
  }
  return days;
}
function inMonth(rule: Rule, year: number, month: number, usual: number): number[] {
  const length = lengthOf(year, month), from = at(year, month, 1);
  const dates = rule.monthDays.length ? new Set(rule.monthDays.map(day => day > 0 ? day : length + 1 + day).filter(day => day >= 1 && day <= length).map(day => from + (day - 1) * DAY)) : undefined;
  if (rule.weekdays.length) { const days = byWeekday(rule, from, from + (length - 1) * DAY); return [...days].filter(day => !dates || dates.has(day)); }
  return dates ? [...dates] : usual <= length ? [from + (usual - 1) * DAY] : [];
}

/** When an entry that starts at `start` takes place between two times (`from` included, `to` not), all on the same wall
 * clock. A rule without a count begins right before the range, however long ago the entry started. */
export function* occurrences(rule: Rule, start: number, from: number, to: number, budget: Budget): Generator<number> {
  const first = Math.floor(start / DAY) * DAY, time = start - first, begin = new Date(first), year = begin.getUTCFullYear(), month = begin.getUTCMonth(), date = begin.getUTCDate();
  const allowed = (day: number) => (!rule.months.length || rule.months.includes(new Date(day).getUTCMonth() + 1));
  const firstWeek = first - (weekday(first) - rule.weekStart + 7) % 7 * DAY;
  const span = { DAILY: DAY, WEEKLY: 7 * DAY, MONTHLY: 28 * DAY, YEARLY: 365 * DAY }[rule.frequency];
  const far = { DAILY: DAY, WEEKLY: 7 * DAY, MONTHLY: 31 * DAY, YEARLY: 366 * DAY }[rule.frequency];
  /** Beginning of a period, and the days in it that the rule names. */
  const period = (index: number): { begins: number; days: () => number[] } => {
    const step = index * rule.interval;
    if (rule.frequency === "DAILY") {
      const day = first + step * DAY, length = () => { const value = new Date(day); return lengthOf(value.getUTCFullYear(), value.getUTCMonth()); };
      return { begins: day, days: () => allowed(day) && (!rule.weekdays.length || rule.weekdays.some(item => item.day === weekday(day))) && (!rule.monthDays.length || rule.monthDays.some(item => (item > 0 ? item : length() + 1 + item) === new Date(day).getUTCDate())) ? [day] : [] };
    }
    if (rule.frequency === "WEEKLY") {
      const week = firstWeek + step * 7 * DAY, days = rule.weekdays.length ? rule.weekdays.map(item => item.day) : [weekday(first)];
      return { begins: week, days: () => [...new Set(days)].map(day => week + (day - rule.weekStart + 7) % 7 * DAY).filter(allowed) };
    }
    if (rule.frequency === "MONTHLY") { const day = at(year, month + step, 1), value = new Date(day); return { begins: day, days: () => allowed(day) ? inMonth(rule, value.getUTCFullYear(), value.getUTCMonth(), date) : [] }; }
    const now = year + step;
    return { begins: at(now, 0, 1), days: () => {
      if (rule.weekdays.length && !rule.months.length && !rule.monthDays.length) return [...byWeekday(rule, at(now, 0, 1), at(now, 11, 31))];
      const months = rule.months.length ? rule.months.map(value => value - 1) : rule.monthDays.length ? Array.from({ length: 12 }, (_, index) => index) : [month];
      return months.flatMap(value => inMonth(rule, now, value, date));
    } };
  };
  let found = 0;
  // Counting has to begin at the first one; otherwise a period or two before the range is early enough.
  for (let index = rule.count === undefined ? Math.max(0, Math.floor((from - first) / (far * rule.interval)) - 2) : 0; ; index++) {
    const { begins, days } = period(index);
    if (begins >= to || !Number.isFinite(begins) || budget.left-- <= 0) return;
    // Nothing of this period can reach into the range.
    if (rule.count === undefined && begins + span + 32 * DAY < from) continue;
    let list = days().sort((a, b) => a - b);
    if (rule.positions.length) list = [...new Set(rule.positions.map(position => list.at(position > 0 ? position - 1 : position)).filter(day => day !== undefined))].sort((a, b) => a - b);
    for (const day of list) {
      const moment = day + time;
      if (moment < start) continue;
      if (rule.count !== undefined && ++found > rule.count || moment >= to) return;
      if (moment >= from) yield moment;
    }
  }
}
