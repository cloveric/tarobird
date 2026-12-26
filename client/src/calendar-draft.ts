import { CALENDAR_NOTES_LIMIT, CALENDAR_TITLE_LIMIT, calendarTimeSchema, type CalendarTime, type GoogleCalendarEvent, type GoogleCalendarUpdate } from "../../src/client-protocol/calendar.js";
import type { CalendarFeedEvent } from "../../src/client-protocol/calendar-feeds.js";
import type { FollowedCalendar } from "./calendar-feeds.js";
import { addDays, coveredDays, dayOf, momentOf, startOfDay, suggestedTime, timeOf } from "./calendar-dates.js";

/** One entry on screen: from the owner's Hosts, from Google Calendar or from a calendar they follow by link. */
export type CalendarEntry = { id: string; title: string; time: CalendarTime; notes: string; place?: string; repeats?: boolean; google?: GoogleCalendarEvent; feed?: FollowedCalendar; privateSource?: { provider: string; account: string; name: string } };
export const googleEntry = (event: GoogleCalendarEvent): CalendarEntry => ({ id: `google:${event.id}`, title: event.title, time: event.time, notes: event.notes, place: event.place, repeats: event.repeats, google: event });
export const feedEntry = ({ event, feed }: { event: CalendarFeedEvent; feed: FollowedCalendar }): CalendarEntry => ({ id: event.id, title: event.title, time: event.time, notes: event.notes, place: event.place, repeats: event.repeats, feed });
/** Changed where it comes from, not here. */
export const isReadOnly = (entry: CalendarEntry): boolean => !!entry.privateSource || !!entry.feed || entry.google?.editable === false;

/** What stands in the form. Empty text in a date or time field means that it is not filled in. */
export type DraftFields = { title: string; allDay: boolean; fromDay: string; fromTime: string; toDay: string; toTime: string; notes: string };
export type CalendarDraft = { entry?: CalendarEntry; fields: DraftFields; /** Fields as they were opened. */ opened: DraftFields; google: boolean; /** Of a new entry; stays the same when saving is tried again. */ id: string };

export function fieldsOf(value: Pick<CalendarEntry, "title" | "time" | "notes">): DraftFields {
  const { time, title, notes } = value, days = coveredDays(time);
  return time.allDay ? { title, notes, allDay: true, fromDay: time.from, toDay: time.to, fromTime: "09:00", toTime: "10:00" }
    : { title, notes, allDay: false, fromDay: days.from, fromTime: timeOf(time.from), toDay: dayOf(time.to), toTime: timeOf(time.to) };
}
export function newDraft(day: string, now: number, google: boolean): CalendarDraft {
  const fields = fieldsOf({ title: "", notes: "", time: suggestedTime(day, now) });
  return { fields, opened: fields, google, id: crypto.randomUUID().replaceAll("-", "") };
}
export function editDraft(entry: CalendarEntry): CalendarDraft {
  const fields = fieldsOf(entry);
  return { entry, fields, opened: fields, google: !!entry.google, id: entry.id };
}

/** Undefined while a date or time is missing. The end may still lie before the start. */
export function draftTime(fields: DraftFields): CalendarTime | undefined {
  if (!fields.fromDay || !fields.toDay || !fields.allDay && (!fields.fromTime || !fields.toTime)) return undefined;
  return fields.allDay ? { allDay: true, from: fields.fromDay, to: fields.toDay }
    : { allDay: false, from: momentOf(fields.fromDay, fields.fromTime), to: momentOf(fields.toDay, fields.toTime) };
}
export type DraftProblem = "title" | "time" | "order";
export function draftProblem(fields: DraftFields): DraftProblem | undefined {
  const time = draftTime(fields);
  if (!fields.title.trim()) return "title";
  if (!time) return "time";
  // A year such as 20261 can be typed, but no calendar takes it.
  return time.from > time.to ? "order" : calendarTimeSchema.safeParse(time).success ? undefined : "time";
}

const dayCount = (from: string, to: string) => Math.round((startOfDay(to) - startOfDay(from)) / 86_400_000);
/** Moving the start keeps the length; the end only changes when the person changes it. */
export function changeDraft(fields: DraftFields, change: Partial<DraftFields>): DraftFields {
  const next = { ...fields, ...change }, before = draftTime(fields);
  if (change.allDay !== undefined && change.allDay !== fields.allDay) {
    if (change.allDay && before) return { ...next, toDay: before.from <= before.to ? coveredDays(before).to : next.fromDay };
    return next.fromDay === next.toDay && next.toTime <= next.fromTime ? { ...next, fromTime: "09:00", toTime: "10:00" } : next;
  }
  if (change.fromDay === undefined && change.fromTime === undefined || !before || before.from > before.to) return next;
  const moved = draftTime(next);
  if (!moved) return next;
  if (before.allDay) return { ...next, toDay: addDays(next.fromDay, dayCount(before.from, before.to)) };
  const to = (moved.from as number) + before.to - before.from;
  return { ...next, toDay: dayOf(to), toTime: timeOf(to) };
}

/** Only what the person changed, so that a change made elsewhere meanwhile stays. */
export function draftChanges(draft: CalendarDraft): Pick<GoogleCalendarUpdate, "title" | "notes" | "time"> | undefined {
  const { fields, opened } = draft, time = draftTime(fields), moved = JSON.stringify(time) !== JSON.stringify(draftTime(opened));
  const changes = { ...(fields.title.trim() === opened.title.trim() ? {} : { title: fields.title.trim() }), ...(fields.notes === opened.notes ? {} : { notes: fields.notes }), ...(moved ? { time } : {}) };
  return Object.keys(changes).length ? changes : undefined;
}
/** The form goes on from what the entry looks like now and keeps what the person has already changed in it. */
export function rebaseDraft(draft: CalendarDraft, entry: CalendarEntry): CalendarDraft {
  const { fields: mine } = draft, changed = draftChanges(draft) ?? {}, opened = fieldsOf(entry);
  const { title, notes, ...time } = mine;
  return { ...draft, entry, opened, fields: { ...opened, ...("title" in changed ? { title } : {}), ...("notes" in changed ? { notes } : {}), ...("time" in changed ? time : {}) } };
}
/** Choosing a day in the month sets the start; an entry keeps its length. */
export const moveDraft = (draft: CalendarDraft, day: string): CalendarDraft => ({ ...draft, fields: changeDraft(draft.fields, { fromDay: day }) });
export const tooLong = (fields: DraftFields, opened: DraftFields): boolean => fields.title !== opened.title && fields.title.trim().length > CALENDAR_TITLE_LIMIT || fields.notes !== opened.notes && fields.notes.length > CALENDAR_NOTES_LIMIT;
