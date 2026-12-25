import { z } from "zod";
import { calendarDateSchema, GOOGLE_CALENDAR_EVENTS_LIMIT, googleCalendarEventSchema, type CalendarTime, type GoogleCalendarCreate, type GoogleCalendarEvent, type GoogleCalendarRemove, type GoogleCalendarUpdate } from "../client-protocol/calendar.js";
import type { GoogleAuthorization } from "../gdocs/auth.js";
import { plainNotes } from "../ics/notes.js";
import { GoogleError } from "./errors.js";

const EVENTS = "https://www.googleapis.com/calendar/v3/calendars/primary/events";
// Whether there are guests matters, who they are does not: addresses are never requested.
const EVENT_FIELDS = "id,etag,status,summary,description,location,htmlLink,start,end,recurringEventId,eventType,locked,organizer/self,attendees/self";
const EVENT_TYPES = ["default", "fromGmail", "outOfOffice", "focusTime", "birthday"];
const PAGE = 250, TITLE_CHARS = 1000, NOTES_CHARS = 8000, PLACE_CHARS = 500;

const person = z.object({ self: z.boolean().optional() });
const point = z.object({ date: z.string().optional(), dateTime: z.string().optional() });
const eventSchema = z.object({
  id: z.string(), etag: z.string(), status: z.string().optional(), summary: z.string().optional(), description: z.string().optional(), location: z.string().optional(), htmlLink: z.string().optional(),
  start: point.optional(), end: point.optional(), recurringEventId: z.string().optional(), eventType: z.string().optional(), locked: z.boolean().optional(),
  organizer: person.optional(), attendees: z.array(person).optional(),
});
type RawEvent = z.infer<typeof eventSchema>;
const pageSchema = z.object({ nextPageToken: z.string().optional(), items: z.array(z.unknown()).optional() });
const failureSchema = z.object({ error: z.object({ errors: z.array(z.object({ reason: z.string().optional() })).optional(), details: z.array(z.object({ reason: z.string().optional() })).optional() }) });

const addDays = (date: string, days: number) => new Date(Date.parse(`${date}T00:00:00Z`) + days * 86_400_000).toISOString().slice(0, 10);

function readTime(raw: RawEvent): CalendarTime | undefined {
  if (raw.start?.date) {
    const after = calendarDateSchema.safeParse(raw.end?.date).data;
    // Google's end is the first day after the event.
    const last = after ? addDays(after, -1) : raw.start.date;
    return { allDay: true, from: raw.start.date, to: last < raw.start.date ? raw.start.date : last };
  }
  const from = Date.parse(raw.start?.dateTime ?? ""), to = Date.parse(raw.end?.dateTime ?? raw.start?.dateTime ?? "");
  return Number.isNaN(from) || Number.isNaN(to) ? undefined : { allDay: false, from, to: Math.max(from, to) };
}

/** An entry that TaroBird cannot show is left out instead of hiding all the others. */
export function readGoogleEvent(value: unknown): GoogleCalendarEvent | undefined {
  const raw = eventSchema.safeParse(value).data, time = raw && readTime(raw);
  if (!raw || !time || raw.status === "cancelled") return undefined;
  const event = googleCalendarEventSchema.safeParse({
    id: raw.id, etag: raw.etag, time, title: (raw.summary ?? "").trim().slice(0, TITLE_CHARS), notes: plainNotes(raw.description ?? "").slice(0, NOTES_CHARS), place: (raw.location ?? "").trim().slice(0, PLACE_CHARS),
    link: raw.htmlLink?.startsWith("https://") ? raw.htmlLink : "https://calendar.google.com/", repeats: !!raw.recurringEventId,
    // Changing a meeting would also change it for its guests, so that stays in Google Calendar.
    editable: (raw.eventType ?? "default") === "default" && raw.organizer?.self === true && !raw.locked && !raw.attendees?.some(guest => !guest.self),
  });
  return event.data;
}

const googleTime = (time: CalendarTime, timeZone: string) => time.allDay
  ? { start: { date: time.from }, end: { date: addDays(time.to, 1) } }
  : { start: { dateTime: new Date(time.from).toISOString(), timeZone }, end: { dateTime: new Date(time.to).toISOString(), timeZone } };
/** Clears the other kind of time, so that a meeting can become an all-day entry and back. */
const replaceTime = (time: CalendarTime, timeZone: string) => {
  const { start, end } = googleTime(time, timeZone), clear = time.allDay ? { dateTime: null, timeZone: null } : { date: null };
  return { start: { ...clear, ...start }, end: { ...clear, ...end } };
};

async function failure(response: Response): Promise<GoogleError> {
  const body = failureSchema.safeParse(await response.json().catch(() => undefined)).data?.error;
  const reasons = [...body?.errors ?? [], ...body?.details ?? []].map(item => item.reason ?? "");
  const reason = (pattern: RegExp) => reasons.some(value => pattern.test(value));
  return new GoogleError(response.status === 401 || reason(/insufficient/i) ? "google_sign_in_expired"
    : response.status === 404 || response.status === 410 ? "google_event_gone"
      : response.status === 409 ? "google_event_exists"
        : response.status === 412 ? "google_event_changed"
          : reason(/^(?:accessNotConfigured|SERVICE_DISABLED)$/) ? "google_calendar_api_disabled"
            : response.status === 429 || reason(/rateLimitExceeded|quotaExceeded/i) ? "google_busy"
              : response.status >= 500 ? "google_unreachable" : "google_failed");
}

/** The person's own Google Calendar, read and changed in place. TaroBird keeps no copy of it. */
export class GoogleCalendar {
  constructor(readonly authorization: GoogleAuthorization, private readonly fetcher: typeof fetch = fetch) {}

  private async request(path: string, options: { method?: string; body?: unknown; etag?: string } = {}, again = true): Promise<Response> {
    const response = await this.fetcher(`${EVENTS}${path}`, {
      method: options.method ?? "GET", redirect: "error", signal: AbortSignal.timeout(20_000),
      headers: { Authorization: `Bearer ${await this.authorization.token("calendar")}`, ...(options.body ? { "Content-Type": "application/json" } : {}), ...(options.etag ? { "If-Match": options.etag } : {}) },
      ...(options.body ? { body: JSON.stringify(options.body) } : {}),
    });
    if (response.status === 401) {
      // Google can end an access token early. A new one either works or shows that the sign-in itself has ended.
      this.authorization.forgetAccess();
      if (again) return this.request(path, options, false);
    }
    if (!response.ok) throw await failure(response);
    return response;
  }
  private async event(response: Response): Promise<GoogleCalendarEvent> {
    const event = readGoogleEvent(await response.json());
    if (!event) throw new GoogleError("google_event_gone");
    return event;
  }
  private one(id: string): string { return `/${encodeURIComponent(id)}?fields=${encodeURIComponent(EVENT_FIELDS)}`; }

  /** Everything that touches the time between two moments; repeating events as single occurrences. */
  async list(from: number, to: number): Promise<{ events: GoogleCalendarEvent[]; truncated: boolean }> {
    const query = new URLSearchParams({ singleEvents: "true", orderBy: "startTime", maxResults: String(PAGE), timeMin: new Date(from).toISOString(), timeMax: new Date(to).toISOString(), fields: `nextPageToken,items(${EVENT_FIELDS})` });
    for (const type of EVENT_TYPES) query.append("eventTypes", type);
    const events: GoogleCalendarEvent[] = [];
    for (let read = 0; read < GOOGLE_CALENDAR_EVENTS_LIMIT; read += PAGE) {
      const page = pageSchema.parse(await (await this.request(`?${query}`)).json());
      events.push(...(page.items ?? []).flatMap(item => readGoogleEvent(item) ?? []));
      if (!page.nextPageToken) return { events, truncated: false };
      query.set("pageToken", page.nextPageToken);
    }
    return { events, truncated: true };
  }

  async read(id: string): Promise<GoogleCalendarEvent> { return this.event(await this.request(this.one(id))); }

  async create(input: GoogleCalendarCreate): Promise<GoogleCalendarEvent> {
    const body = { id: input.id, summary: input.title, description: input.notes, ...googleTime(input.time, input.timeZone) };
    try { return await this.event(await this.request(`?fields=${encodeURIComponent(EVENT_FIELDS)}`, { method: "POST", body })); }
    catch (error) {
      // The first request arrived and only its answer was lost.
      if (!(error instanceof GoogleError) || error.code !== "google_event_exists") throw error;
      return this.read(input.id);
    }
  }

  async update(input: GoogleCalendarUpdate): Promise<GoogleCalendarEvent> {
    await this.requireEditable(input.id);
    const body = { ...(input.title === undefined ? {} : { summary: input.title }), ...(input.notes === undefined ? {} : { description: input.notes }), ...(input.time ? replaceTime(input.time, input.timeZone) : {}) };
    return this.event(await this.request(this.one(input.id), { method: "PATCH", body, etag: input.etag }));
  }

  async remove(input: GoogleCalendarRemove): Promise<void> {
    try {
      await this.requireEditable(input.id);
      await this.request(`/${encodeURIComponent(input.id)}`, { method: "DELETE", etag: input.etag });
    } catch (error) {
      if (!(error instanceof GoogleError) || error.code !== "google_event_gone") throw error;
    }
  }

  /** The device shows which events it may change; the Host does not take its word for it. */
  private async requireEditable(id: string): Promise<void> {
    if (!(await this.read(id)).editable) throw new GoogleError("google_event_read_only");
  }
}
