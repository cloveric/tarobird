import { z } from "zod";
import { calendarTimeSchema } from "./calendar.js";

/** Calendars the owner follows by link, for example the one their company keeps in Outlook. The Host reads
 * them; the link itself never leaves it again, because whoever has it can read the calendar. */
export const CALENDAR_FEEDS_LIMIT = 10;
export const CALENDAR_FEED_EVENTS_LIMIT = 2000;
export const CALENDAR_LINK_CHARS = 2048;
export const CALENDAR_FEED_NAME_CHARS = 60;

const feedId = z.string().regex(/^[a-f0-9]{24}$/);
export const calendarFeedSchema = z.object({
  id: feedId,
  /** Empty when neither the person nor the calendar gave one. */
  name: z.string().max(100),
  kind: z.enum(["outlook", "link"]),
  /** Where it comes from, without the secret part of the link. */
  host: z.string().max(255),
  /** When it was read last. */
  readAt: z.number().int().nonnegative().optional(),
  error: z.string().max(100).optional(),
});
export type CalendarFeed = z.infer<typeof calendarFeedSchema>;
export const calendarFeedEventSchema = z.object({
  id: z.string().min(1).max(200), feed: feedId, title: z.string(), time: calendarTimeSchema, notes: z.string(), place: z.string(), repeats: z.boolean(),
});
export type CalendarFeedEvent = z.infer<typeof calendarFeedEventSchema>;
export const calendarFeedEventsSchema = z.object({ feeds: z.array(calendarFeedSchema), events: z.array(calendarFeedEventSchema), truncated: z.boolean() });
export type CalendarFeedEvents = z.infer<typeof calendarFeedEventsSchema>;

export const calendarFeedAddSchema = z.object({ url: z.string().trim().min(1).max(CALENDAR_LINK_CHARS), name: z.string().trim().max(CALENDAR_FEED_NAME_CHARS) }).strict();
export const calendarFeedRemoveSchema = z.object({ id: feedId }).strict();
