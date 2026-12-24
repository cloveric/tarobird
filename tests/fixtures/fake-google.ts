import { mkdir, writeFile } from "node:fs/promises";
import path from "node:path";
import { GoogleAuthorization, GOOGLE_SCOPES, type OAuthClient } from "../../src/gdocs/auth.js";
import { googleDocsClient } from "../../src/gdocs/settings.js";
import type { SecretVault } from "../../src/gdocs/keychain.js";
import { GoogleCalendar } from "../../src/google/calendar.js";

export class MemoryVault implements SecretVault {
  constructor(public value: string | null = null) {}
  async read() { return this.value; }
  async write(value: string) { this.value = value; }
  async remove() { this.value = null; }
}
type Moment = { date?: string | null; dateTime?: string | null; timeZone?: string | null };
export type FakeEvent = { id: string; etag: string; status: string; summary?: string; description?: string; location?: string; htmlLink: string; start: Moment; end: Moment; recurringEventId?: string; eventType: string; organizer: { self?: boolean; email: string }; attendees?: { self?: boolean; email: string }[] };
export const DESKTOP_CLIENT = { installed: { client_id: "example.apps.googleusercontent.com", client_secret: "example" } };
const ALL = Object.values(GOOGLE_SCOPES);
const DAY = 86_400_000;

/** Google's token and calendar service in memory, strict where the real one is: conditional changes, IDs that
 * exist already, one kind of time per event, a page at a time, and access that can end at any moment. */
export class FakeGoogle {
  readonly vault = new MemoryVault();
  readonly events = new Map<string, FakeEvent>();
  readonly requests: { method: string; url: URL; body?: Record<string, unknown>; etag?: string }[] = [];
  /** What the person allows on Google's page. */
  granted: string[] = ALL;
  /** Answers the next calendar requests instead of the service. */
  readonly next: ((method: string) => Response | Promise<Response> | undefined)[] = [];
  offline = false;
  /** Signs in with TaroBird's own client instead of one of the owner. */
  builtIn = false;
  delay = 0;
  /** The person removed TaroBird in their Google account. */
  revoked = false;
  pageSize = 250;
  /** Loses the answer to a change that did arrive. */
  loseAnswer = 0;
  private serial = 0;
  private access = "";

  constructor(private readonly stateDir: string) {}
  async configure(): Promise<void> { await mkdir(path.join(this.stateDir, "gdocs"), { recursive: true }); await writeFile(path.join(this.stateDir, "gdocs", "google-oauth-client.json"), JSON.stringify(DESKTOP_CLIENT), { mode: 0o600 }); }
  signIn(scopes = ALL): void { this.vault.value = JSON.stringify({ refreshToken: "refresh", scopes }); this.revoked = false; }
  private client = async (): Promise<OAuthClient> => this.builtIn ? { ...DESKTOP_CLIENT.installed, scopes: [GOOGLE_SCOPES.calendar] } : googleDocsClient(this.stateDir);
  open = async (): Promise<GoogleCalendar> => new GoogleCalendar(new GoogleAuthorization(await this.client(), this.vault, this.fetch), this.fetch);
  /** What a person does on Google's page: allow, or go back. */
  async consent(url: string, allow = true): Promise<number> {
    const query = new URL(url).searchParams, back = new URL(query.get("redirect_uri")!);
    back.searchParams.set("state", query.get("state")!);
    if (allow) back.searchParams.set("code", "code"); else back.searchParams.set("error", "access_denied");
    return (await fetch(back)).status;
  }
  /** Ends the current access token early, as Google may do. */
  endAccess(): void { this.access = ""; }

  private stamp(): string { return `"${++this.serial}"`; }
  add(event: Partial<FakeEvent> & Pick<FakeEvent, "start" | "end">): FakeEvent {
    const id = event.id ?? `event${++this.serial}`;
    const whole: FakeEvent = { status: "confirmed", eventType: "default", organizer: { self: true, email: "me@example.com" }, htmlLink: `https://www.google.com/calendar/event?eid=${id}`, ...event, id, etag: this.stamp() };
    this.events.set(id, whole);
    return whole;
  }
  timed(summary: string, from: number, to: number, more: Partial<FakeEvent> = {}): FakeEvent { return this.add({ summary, start: { dateTime: new Date(from).toISOString() }, end: { dateTime: new Date(to).toISOString() }, ...more }); }
  /** `to` is the last day, not the day after it as Google counts. */
  allDay(summary: string, from: string, to = from, more: Partial<FakeEvent> = {}): FakeEvent { return this.add({ summary, start: { date: from }, end: { date: new Date(Date.parse(`${to}T00:00:00Z`) + DAY).toISOString().slice(0, 10) }, ...more }); }
  /** A change made in Google Calendar itself. */
  edit(id: string, change: Partial<FakeEvent>): void { const event = this.events.get(id)!; Object.assign(event, change, { etag: this.stamp() }); }

  fetch: typeof fetch = async (input, init) => {
    const url = new URL(String(input)), method = init?.method ?? "GET";
    if (this.delay) await new Promise(resolve => setTimeout(resolve, this.delay));
    init?.signal?.throwIfAborted();
    if (this.offline) throw new TypeError("fetch failed");
    if (url.hostname === "oauth2.googleapis.com") return this.oauth(url, init!.body as URLSearchParams);
    const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : undefined, headers = init?.headers as Record<string, string>;
    this.requests.push({ method, url, body, etag: headers["If-Match"] });
    const instead = this.next.shift()?.(method);
    if (instead) return instead;
    if (!this.access || headers.Authorization !== `Bearer ${this.access}`) return failed(401, "authError");
    const answer = this.calendar(method, url, body, headers["If-Match"]);
    if (method !== "GET" && this.loseAnswer > 0) { this.loseAnswer--; throw new TypeError("terminated"); }
    return answer;
  };
  private oauth(url: URL, body: URLSearchParams): Response {
    if (url.pathname === "/revoke") { this.revoked = true; this.access = ""; return Response.json({}); }
    if (body.get("grant_type") === "refresh_token" && this.revoked) return Response.json({ error: "invalid_grant" }, { status: 400 });
    this.access = `access${++this.serial}`;
    if (body.get("grant_type") === "refresh_token") return Response.json({ access_token: this.access, expires_in: 3600 });
    this.revoked = false;
    return Response.json({ access_token: this.access, refresh_token: "refresh", expires_in: 3600, scope: this.granted.join(" ") });
  }
  private calendar(method: string, url: URL, body: Record<string, unknown> | undefined, match: string | undefined): Response {
    const id = decodeURIComponent(url.pathname.split("/events/")[1] ?? ""), event = this.events.get(id);
    if (!id && method === "GET") {
      const from = Date.parse(url.searchParams.get("timeMin")!), to = Date.parse(url.searchParams.get("timeMax")!), offset = Number(url.searchParams.get("pageToken") ?? 0);
      const size = Math.min(this.pageSize, Number(url.searchParams.get("maxResults")));
      const found = [...this.events.values()].filter(item => moment(item.end) > from && moment(item.start) < to).sort((a, b) => moment(a.start) - moment(b.start));
      return Response.json({ items: found.slice(offset, offset + size), ...(offset + size < found.length ? { nextPageToken: String(offset + size) } : {}) });
    }
    if (!id) {
      if (!/^[0-9a-v]{5,1024}$/.test(String(body!.id))) return failed(400, "invalid");
      if (this.events.has(String(body!.id))) return failed(409, "duplicate");
      return this.answer(this.add(body as unknown as FakeEvent));
    }
    if (!event || event.status === "cancelled" && method !== "GET") return failed(event ? 410 : 404, event ? "deleted" : "notFound");
    if (method === "GET") return Response.json(event);
    if (match && match !== event.etag) return failed(412, "conditionNotMet");
    if (method === "DELETE") { this.events.delete(id); return new Response(null, { status: 204 }); }
    const change = { ...body } as Partial<FakeEvent>;
    for (const side of ["start", "end"] as const) if (change[side]) change[side] = Object.fromEntries(Object.entries({ ...event[side], ...change[side] }).filter(([, value]) => value !== null)) as Moment;
    const next = { ...event, ...change };
    if (!oneKind(next)) return failed(400, "invalid");
    this.edit(id, change);
    return this.answer(this.events.get(id)!);
  }
  private answer(event: FakeEvent): Response { return oneKind(event) ? Response.json(event) : failed(400, "invalid"); }
}
const moment = (at: Moment) => at.date ? Date.parse(`${at.date}T00:00:00Z`) : Date.parse(at.dateTime!);
/** Google refuses an event whose ends are of different kinds, or that ends before it starts. */
const oneKind = ({ start, end }: Pick<FakeEvent, "start" | "end">) => !!start.date === !!end.date && !!start.dateTime === !!end.dateTime && !!start.date !== !!start.dateTime && (start.date ? moment(end) > moment(start) : moment(end) >= moment(start));
export const failed = (status: number, reason: string): Response => Response.json({ error: { code: status, errors: [{ reason }] } }, { status });
