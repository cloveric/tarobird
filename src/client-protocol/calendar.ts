import { z } from "zod";
import { mergeRecords, supersedesRecord } from "./records.js";

/** The Host keeps the owner's calendar and passes on what is in their Google Calendar. */
export const CALENDAR_CAPABILITY = "calendar.v1";
/** What a `calendar.changed` frame is about. */
export type CalendarPart = "own" | "google" | "feeds";
export const CALENDAR_EVENTS_LIMIT = 2000;
export const CALENDAR_BATCH_LIMIT = CALENDAR_EVENTS_LIMIT * 2;
export const CALENDAR_TITLE_LIMIT = 200;
export const CALENDAR_NOTES_LIMIT = 2000;
/** One Google read covers a month view or the coming weeks, never years. */
export const GOOGLE_CALENDAR_RANGE_MS = 200 * 86_400_000;
export const GOOGLE_CALENDAR_EVENTS_LIMIT = 1000;

const idSchema = z.string().min(1).max(128).regex(/^[A-Za-z0-9_-]+$/);
const timestamp = z.number().int().nonnegative().safe();
/** Any moment whose year has four digits, birthdays before 1970 included. */
const moment = z.number().int().min(Date.parse("0001-01-01T00:00:00Z")).max(Date.parse("9999-12-31T23:59:59Z"));

/** A day in the calendar, without a time zone: an all-day entry stays on its date everywhere. */
export const calendarDateSchema = z.string().regex(/^\d{4}-\d{2}-\d{2}$/).refine(value => {
  const date = new Date(`${value}T00:00:00Z`);
  return !Number.isNaN(date.getTime()) && date.toISOString().startsWith(value);
}, "Not a calendar date");

/** Whole days, both ends included; or two moments, the end not included. */
export const calendarTimeSchema = z.discriminatedUnion("allDay", [
  z.object({ allDay: z.literal(true), from: calendarDateSchema, to: calendarDateSchema }).strict(),
  z.object({ allDay: z.literal(false), from: moment, to: moment }).strict(),
]).refine(time => time.from <= time.to, "Ends before it starts");
export type CalendarTime = z.infer<typeof calendarTimeSchema>;

export const calendarEventSchema = z.object({
  id: idSchema,
  title: z.string().trim().min(1).max(CALENDAR_TITLE_LIMIT),
  time: calendarTimeSchema,
  notes: z.string().max(CALENDAR_NOTES_LIMIT),
  updatedAt: timestamp,
}).strict();
export type CalendarEvent = z.infer<typeof calendarEventSchema>;
export const removedCalendarEventSchema = z.object({ id: idSchema, removed: z.literal(true), updatedAt: timestamp }).strict();
export const calendarRecordSchema = z.union([removedCalendarEventSchema, calendarEventSchema]);
export type CalendarRecord = z.infer<typeof calendarRecordSchema>;

// Like projects: a device can hold the union of several Hosts, and removals never expire.
export const calendarStateSchema = z.object({ version: z.literal(1), events: z.array(calendarRecordSchema) });
export type CalendarState = z.infer<typeof calendarStateSchema>;
/** What can still be read of a stored calendar. One damaged entry must not hide the others, and an
 * entry that is lost here comes back from the person's other devices and Hosts. */
export function readStoredCalendar(raw: string): { state: CalendarState; damaged: boolean } {
  let value: unknown;
  try { value = JSON.parse(raw); } catch { value = undefined; }
  const whole = calendarStateSchema.safeParse(value).data;
  if (whole) return { state: whole, damaged: false };
  const list = typeof value === "object" && value !== null && "events" in value && Array.isArray(value.events) ? value.events as unknown[] : [];
  return { state: { version: 1, events: list.flatMap(item => calendarRecordSchema.safeParse(item).data ?? []) }, damaged: true };
}
export const calendarChangeSchema = z.object({ events: z.array(calendarRecordSchema).min(1).max(CALENDAR_BATCH_LIMIT) }).strict();

export function isCalendarEvent(record: CalendarRecord): record is CalendarEvent { return !("removed" in record); }
const content = (record: CalendarRecord) => JSON.stringify(isCalendarEvent(record)
  ? [record.title, record.time.allDay, record.time.from, record.time.to, record.notes] : ["", "removed"]);
export function supersedesCalendarRecord(known: CalendarRecord | undefined, next: CalendarRecord): boolean { return supersedesRecord(known, next, content); }
export function mergeCalendar(current: readonly CalendarRecord[], incoming: readonly CalendarRecord[]): { events: CalendarRecord[]; changed: boolean } {
  const { records, changed } = mergeRecords(current, incoming, content);
  return { events: records, changed };
}

const googleEventId = z.string().min(1).max(1024).regex(/^[A-Za-z0-9_@.-]+$/);
const etag = z.string().min(1).max(256);
export const googleCalendarEventSchema = z.object({
  id: googleEventId,
  etag,
  title: z.string(),
  time: calendarTimeSchema,
  notes: z.string(),
  place: z.string(),
  /** Where Google shows this event. */
  link: z.string().max(4096),
  /** One occurrence of a repeating event. */
  repeats: z.boolean(),
  /** False for invitations, events with guests and Google's own entries: those are changed in Google Calendar. */
  editable: z.boolean(),
});
export type GoogleCalendarEvent = z.infer<typeof googleCalendarEventSchema>;
export const googleCalendarEventsSchema = z.object({ events: z.array(googleCalendarEventSchema), truncated: z.boolean() });

export const googleCalendarRangeSchema = z.object({ from: z.coerce.number().pipe(moment), to: z.coerce.number().pipe(moment) }).strict()
  .refine(range => range.to > range.from && range.to - range.from <= GOOGLE_CALENDAR_RANGE_MS, "Range too long");
export const googleCalendarEventIdSchema = z.object({ id: googleEventId }).strict();
const timeZone = z.string().min(1).max(100).regex(/^[A-Za-z0-9_+\-/]+$/);
/** The ID comes from the device, so repeating a request whose answer got lost adds nothing twice. */
export const googleCalendarCreateSchema = z.object({
  id: z.string().regex(/^[0-9a-f]{32}$/),
  title: calendarEventSchema.shape.title, time: calendarTimeSchema, notes: calendarEventSchema.shape.notes, timeZone,
}).strict();
export type GoogleCalendarCreate = z.infer<typeof googleCalendarCreateSchema>;
/** Only what was changed. `etag` is the version that was on screen. */
export const googleCalendarUpdateSchema = z.object({
  id: googleEventId, etag, timeZone,
  title: calendarEventSchema.shape.title.optional(), time: calendarTimeSchema.optional(), notes: calendarEventSchema.shape.notes.optional(),
}).strict();
export type GoogleCalendarUpdate = z.infer<typeof googleCalendarUpdateSchema>;
export const googleCalendarRemoveSchema = z.object({ id: googleEventId, etag }).strict();
export type GoogleCalendarRemove = z.infer<typeof googleCalendarRemoveSchema>;
