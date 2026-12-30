import type { CalendarTime } from '../../src/client-protocol/calendar.js';

/** Days are `YYYY-MM-DD` in the person's own time zone; moments are milliseconds. Days are
 * counted with calendar arithmetic, so a day with 23 or 25 hours is still one day. */
const pad = (value: number, length = 2) => String(value).padStart(length, '0');
export const dayOf = (moment: number | Date): string => {
  const date = new Date(moment);
  return `${pad(date.getFullYear(), 4)}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
};
export const timeOf = (moment: number): string => { const date = new Date(moment); return `${pad(date.getHours())}:${pad(date.getMinutes())}`; };
const parts = (day: string) => day.split('-').map(Number) as [number, number, number];
/** Local midnight at the start of the day, or the first moment after it where clocks skip midnight. */
export const startOfDay = (day: string): number => { const [year, month, date] = parts(day); return new Date(year, month - 1, date).getTime(); };
export const momentOf = (day: string, time: string): number => {
  const [year, month, date] = parts(day), [hour, minute] = time.split(':').map(Number) as [number, number];
  return new Date(year, month - 1, date, hour, minute).getTime();
};
/** Counted without a time zone: some places have left out a whole day. */
export const addDays = (day: string, days: number): string => { const [year, month, date] = parts(day); return new Date(Date.UTC(year, month - 1, date + days)).toISOString().slice(0, 10); };
export const monthOf = (day: string): string => day.slice(0, 7);
export const addMonths = (month: string, months: number): string => {
  const [year, number] = month.split('-').map(Number) as [number, number];
  return monthOf(dayOf(new Date(year, number - 1 + months, 1)));
};
const lastOf = (month: string) => addDays(`${addMonths(month, 1)}-01`, -1);
/** The same date in another month, or that month's last day. */
export const sameDateIn = (day: string, month: string): string => { const date = `${month}-${day.slice(8)}`, last = lastOf(month); return date > last ? last : date; };
/** Where the person's region begins the week: 0 for Sunday, 1 for Monday, 6 for Saturday. */
export function firstWeekday(language: string, otherwise: number): number {
  try {
    const locale = new Intl.Locale(language) as Intl.Locale & { getWeekInfo?: () => { firstDay: number }; weekInfo?: { firstDay: number } };
    const first = (locale.getWeekInfo?.() ?? locale.weekInfo)?.firstDay;
    return first === undefined ? otherwise : first % 7;
  } catch { return otherwise; }
}
/** Six weeks that contain the month. `firstDay` counts from Sunday. */
export function monthGrid(month: string, firstDay: number): string[] {
  const first = `${month}-01`, weekday = new Date(startOfDay(first)).getDay();
  const start = addDays(first, -((weekday - firstDay + 7) % 7));
  return Array.from({ length: 42 }, (_, index) => addDays(start, index));
}

/** First and last day an entry covers. One that ends at midnight does not reach into the next day. */
export function coveredDays(time: CalendarTime): { from: string; to: string } {
  if (time.allDay) return { from: time.from, to: time.to };
  const from = dayOf(time.from), to = time.to > time.from ? dayOf(time.to - 1) : from;
  return { from, to };
}
export const covers = (time: CalendarTime, day: string): boolean => { const { from, to } = coveredDays(time); return from <= day && day <= to; };
/** What is left of an entry has not passed yet. */
export const isOver = (time: CalendarTime, now: number): boolean => time.allDay ? time.to < dayOf(now) : Math.max(time.to, time.from + 1) <= now;

const startsAt = (time: CalendarTime) => time.allDay ? startOfDay(time.from) : time.from;
type Entry = { id: string; title: string; time: CalendarTime };
/** All-day entries first, then by start, end and title; the ID keeps equal ones in place. */
export const inOrder = (a: Entry, b: Entry): number => Number(b.time.allDay) - Number(a.time.allDay) || byStart(a, b);
const byStart = (a: Entry, b: Entry): number => startsAt(a.time) - startsAt(b.time) || (a.time.allDay || b.time.allDay ? 0 : a.time.to - b.time.to) || a.title.localeCompare(b.title) || (a.id < b.id ? -1 : 1);
export const eventsOn = <T extends Entry>(events: readonly T[], day: string): T[] => events.filter(event => covers(event.time, day)).sort(inOrder);

/** On this day it has no hours of its own: a whole day, or one in the middle of a longer entry. */
export const fillsDay = (time: CalendarTime, day: string): boolean => { const { from, to } = coveredDays(time); return time.allDay || from < day && day < to; };
export type HourBlock<T> = { event: T; /** Hours since midnight, as the clock shows them. */ from: number; to: number; /** Its place among entries at the same time. */ column: number; columns: number };
export type HourGrid<T> = { first: number; last: number; now?: number; blocks: HourBlock<T>[] };
/** Shorter ones are drawn this long, so that their title can be read. */
const LEAST = .5;
/** The hours of a day that have something in them, by the clock on the wall. Entries at the same time stand side by side. */
export function hourGrid<T extends Entry>(events: readonly T[], day: string, now?: number): HourGrid<T> | undefined {
  const start = startOfDay(day), end = startOfDay(addDays(day, 1));
  const clock = (moment: number) => { if (moment < start) return 0; if (moment >= end) return 24; const date = new Date(moment); return date.getHours() + date.getMinutes() / 60; };
  const blocks: HourBlock<T>[] = [];
  let group: HourBlock<T>[] = [], ends: number[] = [];
  const close = () => { for (const block of group) block.columns = ends.length; group = []; ends = []; };
  for (const event of events.filter(({ time }) => covers(time, day) && !fillsDay(time, day)).sort(byStart)) {
    if (event.time.allDay) continue;
    const from = Math.min(clock(event.time.from), 24 - LEAST), to = Math.max(clock(event.time.to), from + LEAST);
    if (ends.every(until => until <= from)) close();
    const free = ends.findIndex(until => until <= from), column = free < 0 ? ends.length : free, block = { event, from, to, column, columns: 1 };
    ends[column] = to; group.push(block); blocks.push(block);
  }
  close();
  if (!blocks.length) return undefined;
  let first = Math.floor(Math.min(...blocks.map(block => block.from))), last = Math.ceil(Math.max(...blocks.map(block => block.to)));
  // The present moment is shown where it is near what is planned, not across an empty afternoon.
  const present = now === undefined || now < start || now >= end ? undefined : clock(now), near = present !== undefined && present >= first - 2 && present <= last + 2;
  if (near) { first = Math.min(first, Math.floor(present)); last = Math.max(last, Math.ceil(present)); }
  last = Math.min(24, Math.max(last, first + 4)); first = Math.min(first, last - 4);
  return { first, last, blocks, ...near ? { now: present } : {} };
}

/** What comes next, each entry once: under the day it starts, or under today if it has already begun. */
export function upcoming<T extends Entry>(events: readonly T[], now: number, days: number): { day: string; events: T[] }[] {
  const today = dayOf(now), last = addDays(today, days - 1), byDay = new Map<string, T[]>();
  for (const event of events) {
    const { from } = coveredDays(event.time);
    if (isOver(event.time, now) || from > last) continue;
    const day = from < today ? today : from;
    byDay.set(day, [...byDay.get(day) ?? [], event]);
  }
  return [...byDay].sort(([a], [b]) => a < b ? -1 : 1).map(([day, list]) => ({ day, events: list.sort(inOrder) }));
}
/** What stands on each of these days, which follow one another: how many entries, and which kinds of them. */
export function marksOf<T extends Entry, K extends string>(days: readonly string[], events: readonly T[], kindOf: (event: T) => K): { count: number; kinds: K[] }[] {
  const marks = days.map((): { count: number; kinds: K[] } => ({ count: 0, kinds: [] })), at = new Map(days.map((day, index) => [day, index])), last = days.at(-1)!;
  for (const event of [...events].sort(inOrder)) {
    const { from, to } = coveredDays(event.time);
    if (from > last || to < days[0]!) continue;
    const kind = kindOf(event);
    for (let index = at.get(from) ?? 0; index < days.length && days[index]! <= to; index++) {
      const mark = marks[index]!;
      mark.count++;
      if (!mark.kinds.includes(kind)) mark.kinds.push(kind);
    }
  }
  return marks;
}
/** A new entry starts at the next full hour today, and at nine on any other day. */
export function suggestedTime(day: string, now: number): CalendarTime {
  const next = new Date(now); next.setHours(next.getHours() + 1, 0, 0, 0);
  const from = day === dayOf(now) && dayOf(next) === day ? next.getTime() : momentOf(day, '09:00');
  return { allDay: false, from, to: from + 3_600_000 };
}
