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
export type DayMarks = { bars: ({ starts: boolean; ends: boolean } | undefined)[]; dots: number };
const LANES = 2, DOTS = 3;
/** Small marks under the days of one week: whole days as bars that run through every day they
 * cover and keep their row all week, entries within a day as dots. */
export function weekMarks(week: readonly string[], events: readonly Entry[]): DayMarks[] {
  const marks = week.map((): DayMarks => ({ bars: Array.from({ length: LANES }, () => undefined), dots: 0 })), first = week[0]!, last = week.at(-1)!;
  const spans = events.map(event => ({ event, ...coveredDays(event.time) })).filter(({ from, to }) => from <= last && to >= first)
    .sort((a, b) => a.from === b.from ? (a.to === b.to ? inOrder(a.event, b.event) : a.to > b.to ? -1 : 1) : a.from < b.from ? -1 : 1);
  for (const { event, from, to } of spans) {
    const at = Math.max(0, week.indexOf(from)), until = to > last ? week.length - 1 : week.indexOf(to);
    const days = marks.slice(at, until + 1);
    const lane = event.time.allDay || from !== to ? Array.from({ length: LANES }, (_, index) => index).find(index => days.every(day => !day.bars[index])) : undefined;
    days.forEach((day, index) => {
      if (lane === undefined) day.dots = Math.min(DOTS, day.dots + 1);
      else day.bars[lane] = { starts: from === week[at + index], ends: to === week[at + index] };
    });
  }
  return marks;
}
/** The entry with a time that is running or starts next today. */
export function nextToday<T extends Entry>(events: readonly T[], now: number): T | undefined {
  return events.filter(event => !event.time.allDay && covers(event.time, dayOf(now)) && !isOver(event.time, now)).sort(byStart)[0];
}

/** A new entry starts at the next full hour today, and at nine on any other day. */
export function suggestedTime(day: string, now: number): CalendarTime {
  const next = new Date(now); next.setHours(next.getHours() + 1, 0, 0, 0);
  const from = day === dayOf(now) && dayOf(next) === day ? next.getTime() : momentOf(day, '09:00');
  return { allDay: false, from, to: from + 3_600_000 };
}
