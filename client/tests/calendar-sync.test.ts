import { beforeEach, expect, it, vi } from "vitest";
import { mergeCalendar, type CalendarEvent, type CalendarPart, type CalendarRecord } from "../../src/client-protocol/calendar.js";
import { acceptCalendar, CalendarSync, liveCalendarEvents, readCalendar, removeCalendarEvent, resetCalendar, saveCalendarEvent, type CalendarConnection } from "../src/calendar-store.js";
import type { HubConnection } from "../src/connection.js";
import { errorCode, GoogleAccount, googleErrorText } from "../src/google-account.js";

const event = (id: string, updatedAt: number, title = id): CalendarEvent => ({ id, title, time: { allDay: true, from: "2026-12-24", to: "2026-12-24" }, notes: "", updatedAt });
class FakeHost {
  records: CalendarRecord[] = [];
  calendarAvailable = true; sessionEpoch = 1; saves = 0;
  /** The answer to a change that arrived is lost, as when the Host's process ends right after writing. */
  dies = false;
  private changed = new Set<() => void>(); private pushed = new Set<(part: CalendarPart) => void>();
  calendar = async () => { if (!this.calendarAvailable) throw new Error("offline"); return { version: 1 as const, events: this.records }; };
  saveCalendar = async (records: readonly CalendarRecord[]) => {
    if (!this.calendarAvailable) throw new Error("offline");
    this.saves++; this.records = mergeCalendar(this.records, records).events;
    if (this.dies) { this.dies = false; this.calendarAvailable = false; throw new TypeError("terminated"); }
    return { version: 1 as const, events: this.records };
  };
  subscribe = (listener: () => void) => { this.changed.add(listener); return () => { this.changed.delete(listener); }; };
  subscribeCalendar = (listener: (part: CalendarPart) => void) => { this.pushed.add(listener); return () => { this.pushed.delete(listener); }; };
  online(value: boolean) { this.calendarAvailable = value; if (value) this.sessionEpoch++; for (const listener of this.changed) listener(); }
  push(part: CalendarPart = "own") { for (const listener of this.pushed) listener(part); }
}
const sync = (...hosts: FakeHost[]) => new CalendarSync(hosts as unknown as CalendarConnection[]);
const titles = (records: readonly CalendarRecord[]) => records.map(record => "removed" in record ? `-${record.id}` : record.title).sort();
let kept: Map<string, string>;
beforeEach(() => {
  kept = new Map();
  vi.stubGlobal("localStorage", { getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => { kept.set(key, value); } });
  resetCalendar();
});

it("saves without a Host, after closing the App too, and passes it on once one is back", async () => {
  const host = new FakeHost(); host.calendarAvailable = false;
  const first = sync(host), { updatedAt: _, ...plain } = event("one", 0);
  saveCalendarEvent(plain);
  first.close(); resetCalendar();
  expect(titles(readCalendar())).toEqual(["one"]);
  const second = sync(host); host.online(true);
  await vi.waitFor(() => expect(titles(host.records)).toEqual(["one"]));
  second.close();
});

it("adds nothing twice when the Host ends right after writing", async () => {
  const host = new FakeHost(), running = sync(host), { updatedAt: _, ...plain } = event("one", 0);
  await vi.waitFor(() => expect(host.sessionEpoch).toBe(1));
  host.dies = true; saveCalendarEvent(plain);
  await vi.waitFor(() => expect(host.calendarAvailable).toBe(false));
  saveCalendarEvent({ ...plain, title: "renamed while away" });
  host.online(true);
  await vi.waitFor(() => expect(titles(host.records)).toEqual(["renamed while away"]));
  expect(titles(readCalendar())).toEqual(["renamed while away"]);
  running.close();
});

it("brings two Hosts together that were changed apart, and a removal wins over a later rename", async () => {
  const a = new FakeHost(), b = new FakeHost();
  a.records = [event("both", 5, "from a"), event("gone", 1), event("only a", 1)];
  b.records = [event("both", 9, "from b"), { id: "gone", removed: true, updatedAt: 3 }];
  acceptCalendar([event("gone", 900, "renamed here")]);
  const running = sync(a, b);
  for (const host of [a, b]) await vi.waitFor(() => expect(titles(host.records)).toEqual(["-gone", "from b", "only a"]));
  // A device whose clock runs far behind can still change what another one saved.
  a.records = a.records.map(record => record.id === "both" ? event("both", Date.now() + 90_000_000, "from the future") : record); a.push();
  await vi.waitFor(() => expect(titles(readCalendar())).toContain("from the future"));
  saveCalendarEvent({ id: "both", title: "from here", time: { allDay: true, from: "2026-12-24", to: "2026-12-24" }, notes: "" });
  for (const host of [a, b]) await vi.waitFor(() => expect(titles(host.records)).toContain("from here"));
  removeCalendarEvent("both");
  for (const host of [a, b]) await vi.waitFor(() => expect(titles(host.records)).toContain("-both"));
  const saves = a.saves + b.saves;
  a.push(); b.push("google");
  await new Promise(resolve => setTimeout(resolve, 20));
  expect(a.saves + b.saves).toBe(saves);
  running.close();
});

it("reads what is left of damaged storage and works without any", async () => {
  for (const [broken, left] of [["{oops", []], ["null", []], [JSON.stringify({ version: 1, events: [event("a", 1), { id: 7 }] }), ["a"]], [JSON.stringify({ version: 9 }), []]] as const) {
    kept.set("tarobird-calendar-v1", broken); resetCalendar();
    expect(titles(readCalendar())).toEqual(left);
  }
  vi.stubGlobal("localStorage", { getItem: () => { throw new Error("denied"); }, setItem: () => { throw new Error("full"); } }); resetCalendar();
  const host = new FakeHost(); host.records = [event("from host", 1)];
  const running = sync(host);
  await vi.waitFor(() => expect(titles(liveCalendarEvents(readCalendar()))).toEqual(["from host"]));
  saveCalendarEvent({ id: "new", title: "new", time: { allDay: true, from: "2026-12-24", to: "2026-12-24" }, notes: "" });
  await vi.waitFor(() => expect(titles(host.records)).toEqual(["from host", "new"]));
  running.close();
});

function connection(answers: Record<string, unknown>) {
  const pushed = new Set<(part: CalendarPart) => void>(), calls: string[] = [];
  const fake = {
    state: { status: "online", user: { role: "owner" }, hostCapabilities: ["google-account.v1"] }, isClosed: false, isReadOnly: false, sessionEpoch: 1,
    subscribe: () => () => undefined, subscribeCalendar: (listener: (part: CalendarPart) => void) => { pushed.add(listener); return () => { pushed.delete(listener); }; },
    http: async (route: string, init?: RequestInit) => { const key = `${init?.method ?? "GET"} ${route}`; calls.push(key); const answer = answers[key]; if (answer instanceof Error) throw answer; return answer; },
  };
  return { fake: fake as unknown as HubConnection, calls, push: () => { for (const listener of pushed) listener("google"); } };
}
it("never falls back to Calendar authorization when an older Host lacks the Docs capability", async () => {
  const { fake, calls } = connection({});
  const docs = new GoogleAccount(fake, "docs"), open = vi.fn();
  expect(new GoogleAccount(fake).available).toBe(true);
  expect(docs.available).toBe(false);
  await docs.refresh();
  expect(await docs.connect(open)).toBe(false);
  expect(await docs.disconnect()).toBe(false);
  expect(open).not.toHaveBeenCalled();
  expect(calls).toEqual([]);
});

it("follows the sign-in to its end and keeps the link when no browser opened", async () => {
  const waiting = { configured: true, connecting: false, asksDocs: false, docs: false, calendar: false }, answers: Record<string, unknown> = { "GET /api/google": waiting, "POST /api/google/connect": { url: "https://accounts.google.com/o/oauth2/v2/auth?x=1" } };
  const { fake, push } = connection(answers), account = new GoogleAccount(fake), off = account.subscribe(() => undefined);
  await vi.waitFor(() => expect(account.snapshot().status).toEqual(waiting));
  expect(await account.connect(async () => { throw new Error("no browser"); })).toBe(true);
  expect(account.snapshot()).toMatchObject({ url: "https://accounts.google.com/o/oauth2/v2/auth?x=1", status: { connecting: true } });
  answers["GET /api/google"] = { ...waiting, docs: true, calendar: true }; push();
  await vi.waitFor(() => expect(account.snapshot()).toMatchObject({ url: undefined, status: { connecting: false, calendar: true } }));
  // A page anywhere else is never opened.
  answers["POST /api/google/connect"] = { url: "https://accounts.google.com.example.com/" };
  const open = vi.fn(async () => undefined);
  expect(await account.connect(open)).toBe(false);
  expect(open).not.toHaveBeenCalled();
  off();
});

it("discards delayed Google sign-in links and status after leaving the Host", async () => {
  const status = { configured: true, connecting: false, asksDocs: false, docs: false, calendar: false };
  let finish!: (value: object) => void;
  const pending = new Promise<object>(resolve => { finish = resolve; });
  const { fake } = connection({ "GET /api/google": status, "POST /api/google/connect": pending });
  const account = new GoogleAccount(fake), off = account.subscribe(() => undefined);
  await vi.waitFor(() => expect(account.snapshot().status).toEqual(status));
  const open = vi.fn(async () => undefined);
  const attempt = account.connect(open);
  off();
  finish({ url: "https://accounts.google.com/o/oauth2/v2/auth?x=1" });
  expect(await attempt).toBe(false);
  expect(open).not.toHaveBeenCalled();
  expect(account.snapshot()).toEqual({});
});

it("drops late feed reads and rejects writes when a session ends or the calendar is removed", async () => {
  const { CalendarSource } = await import("../src/calendar-range.js");
  type Answer = { events: { id: string }[]; truncated: boolean };
  const source = new CalendarSource<{ id: string }, Answer>("/feeds", { parse: value => value as Answer }, "feeds");
  let resolve!: (value: Answer) => void;
  const host = { calendarAvailable: true, sessionEpoch: 1, state: { user: { id: "owner" } },
    http: () => new Promise<Answer>(done => { resolve = done; }) };
  const client = host as unknown as HubConnection;
  for (const change of [() => host.sessionEpoch++, () => source.clear(client), () => { host.state.user.id = "other"; }]) {
    const guard = source.guard(client), read = source.load(client, 0, 1, false);
    change();
    resolve({ events: [{ id: "removed" }], truncated: false });
    await read;
    expect(source.ranges(client).size).toBe(0);
    expect(guard).toThrow();
  }
});
