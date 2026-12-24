import { createHash } from "node:crypto";
import { z } from "zod";
import { CALENDAR_FEED_EVENTS_LIMIT, CALENDAR_FEEDS_LIMIT, CALENDAR_LINK_CHARS, type CalendarFeed, type CalendarFeedEvents } from "../client-protocol/calendar-feeds.js";
import { IcsCalendar } from "../ics/calendar.js";
import type { HubDatabase } from "./database.js";
import { isPublicPreviewAddress, publicTransport, PublicWebError, readPublicResource, type PublicResource } from "./public-web.js";
import { HubError } from "./store.js";

const MAX_BYTES = 10 * 1024 * 1024, TIMEOUT_MS = 30_000;
/** How long an answer counts as new, and how soon the person can ask again. */
const FRESH_MS = 10 * 60_000, AGAIN_MS = 10_000;

const storedSchema = z.object({ version: z.literal(1), feeds: z.array(z.object({ id: z.string(), url: z.string(), name: z.string(), kind: z.enum(["outlook", "link"]), addedAt: z.number() })) });
type Stored = z.infer<typeof storedSchema>["feeds"][number];
type Known = { calendar?: IcsCalendar; digest?: string; readAt?: number; triedAt: number; error?: string };
export type CalendarLinkReader = (url: string, signal: AbortSignal) => Promise<PublicResource>;

const transport = publicTransport({ "User-Agent": "TaroBird-Calendar/1.0", Accept: "text/calendar, text/plain;q=0.8, */*;q=0.1" });
/** The owner chose the address, but it must still be a public one. Proxy tools on the Host's computer
 * answer every name from the reserved benchmark range 198.18/15, which is no network of anybody. */
const allowed = (address: string) => isPublicPreviewAddress(address) || /^198\.1[89]\./.test(address);
export const readCalendarLink: CalendarLinkReader = (url, signal) => readPublicResource(url, undefined, MAX_BYTES, signal, { request: transport, allowed, httpsOnly: true });

const MICROSOFT = /(?:^|\.)(?:outlook\.(?:com|office\.com|office365\.com|cn)|partner\.outlook\.cn|office365\.(?:com|us)|live\.com|cloud\.microsoft)$/i;
/** The address to read. Outlook offers a web page and a calendar file under the same name; either link is fine. */
export function calendarLink(raw: string): { url: string; host: string; outlook: boolean } {
  let url: URL;
  try { url = new URL(raw.trim().replace(/^webcals?:/i, "https:")); } catch { throw new HubError("calendar_link_invalid"); }
  if (url.protocol !== "https:" || url.username || url.password || url.port || url.href.length > CALENDAR_LINK_CHARS) throw new HubError("calendar_link_invalid");
  url.hash = "";
  const outlook = MICROSOFT.test(url.hostname);
  if (outlook) url.pathname = url.pathname.replace(/\.html$/i, ".ics");
  return { url: url.href, host: url.hostname, outlook };
}

function failure(error: unknown): string {
  if (error instanceof HubError) return error.code;
  if (error instanceof PublicWebError) {
    if ([401, 403, 404, 410].includes(error.status ?? 0)) return "calendar_link_gone";
    if (error.message === "preview_too_large") return "calendar_link_too_large";
    if (/^preview_(?:url|address)_blocked$/.test(error.message)) return "calendar_link_invalid";
  }
  return "calendar_link_unreachable";
}

/** Calendars the owner follows by link. Only their addresses are stored; what they contain stays in memory. */
export class HubCalendarFeeds {
  private readonly known = new Map<string, Known>();
  private readonly reading = new Map<string, Promise<Known>>();
  private readonly closing = new AbortController();

  constructor(private readonly db: HubDatabase, private readonly changed: () => void, private readonly read: CalendarLinkReader = readCalendarLink) {}

  private async stored(userId: string): Promise<Stored[]> {
    const row = await this.db.get<{ value: string }>("SELECT value FROM meta WHERE key=?", [`calendar-feeds:${userId}`]);
    if (!row) return [];
    try { return storedSchema.parse(JSON.parse(row.value)).feeds; } catch { return []; }
  }
  private async write(userId: string, feeds: readonly Stored[]): Promise<void> {
    await this.db.run("INSERT INTO meta(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [`calendar-feeds:${userId}`, JSON.stringify({ version: 1, feeds })]);
  }
  private view(feed: Stored): CalendarFeed {
    const known = this.known.get(feed.id);
    return { id: feed.id, name: feed.name || known?.calendar?.name || "", kind: feed.kind, host: new URL(feed.url).hostname, ...(known?.readAt === undefined ? {} : { readAt: known.readAt }), ...(known?.error ? { error: known.error } : {}) };
  }

  /** Reads one calendar. When that fails, what was read before stays in use. */
  private load(id: string, url: string): Promise<Known> {
    let work = this.reading.get(id);
    if (!work) {
      work = (async () => {
        const before = this.known.get(id);
        let next: Known;
        try {
          const { body } = await this.read(url, AbortSignal.any([this.closing.signal, AbortSignal.timeout(TIMEOUT_MS)]));
          const digest = createHash("sha256").update(body).digest("hex");
          const calendar = before?.calendar && before.digest === digest ? before.calendar : IcsCalendar.read(body.toString("utf8"), Intl.DateTimeFormat().resolvedOptions().timeZone);
          if (!calendar) throw new HubError(/^\s*(?:\uFEFF)?\s*<(?:!doctype|html|\?xml)/i.test(body.subarray(0, 200).toString("utf8")) ? "calendar_link_page" : "calendar_link_not_calendar");
          next = { calendar, digest, readAt: Date.now(), triedAt: Date.now() };
        } catch (error) { next = { ...before, triedAt: Date.now(), error: failure(error) }; }
        this.known.set(id, next);
        return next;
      })().finally(() => this.reading.delete(id));
      this.reading.set(id, work);
    }
    return work;
  }

  async add(userId: string, input: { url: string; name: string }, validate: () => Promise<unknown>): Promise<CalendarFeed> {
    const { url, outlook } = calendarLink(input.url), id = createHash("sha256").update(url).digest("hex").slice(0, 24);
    const room = (feeds: readonly Stored[]) => {
      if (feeds.some(feed => feed.id === id)) throw new HubError("calendar_link_known", 409);
      if (feeds.length >= CALENDAR_FEEDS_LIMIT) throw new HubError("calendar_feeds_limit", 409);
    };
    room(await this.stored(userId));
    // Only a link that really leads to a calendar is kept.
    const { calendar, error } = await this.load(id, url);
    if (!calendar || error) { this.known.delete(id); throw new HubError(error ?? "calendar_link_unreachable", 422); }
    const feed: Stored = { id, url, name: input.name, kind: outlook || calendar.outlook ? "outlook" : "link", addedAt: Date.now() };
    await this.db.transaction(async () => { await validate(); const feeds = await this.stored(userId); room(feeds); await this.write(userId, [...feeds, feed]); });
    this.changed();
    return this.view(feed);
  }

  async remove(userId: string, id: string, validate: () => Promise<unknown>): Promise<void> {
    await this.db.transaction(async () => { await validate(); await this.write(userId, (await this.stored(userId)).filter(feed => feed.id !== id)); });
    this.known.delete(id);
    this.changed();
  }

  /** `again`: the person asked for the newest state. Otherwise an older answer is shown at once and renewed behind it. */
  async events(userId: string, from: number, to: number, again: boolean): Promise<CalendarFeedEvents> {
    const feeds = await this.stored(userId), now = Date.now();
    await Promise.all(feeds.map(async ({ id, url }) => {
      const known = this.known.get(id), age = known ? now - known.triedAt : Infinity;
      if (!known || again && age > AGAIN_MS) { await this.load(id, url); return; }
      if (age > FRESH_MS) void this.load(id, url).then(next => { if (next.digest !== known.digest || next.error !== known.error) this.changed(); });
    }));
    const events: CalendarFeedEvents["events"] = [];
    let truncated = false;
    for (const { id } of feeds) {
      const list = this.known.get(id)?.calendar?.list(from, to, CALENDAR_FEED_EVENTS_LIMIT - events.length);
      if (!list) continue;
      truncated ||= list.truncated;
      for (const { key, ...event } of list.events) events.push({ id: `${id}:${key}`, feed: id, ...event });
    }
    return { feeds: feeds.map(feed => this.view(feed)), events, truncated };
  }

  dispose(): void { this.closing.abort(); }
}
