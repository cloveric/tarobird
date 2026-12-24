import { generateKeyPairSync, randomBytes, sign } from "node:crypto";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { WebSocket } from "ws";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CALENDAR_CAPABILITY, CALENDAR_EVENTS_LIMIT, mergeCalendar, type CalendarEvent, type CalendarRecord, type CalendarState } from "../src/client-protocol/calendar.js";
import { GOOGLE_ACCOUNT_CAPABILITY } from "../src/client-protocol/google-account.js";
import { deviceProof } from "../src/hub/auth.js";
import { HubServer } from "../src/hub/server.js";
import type { CalendarFeedEvents } from "../src/client-protocol/calendar-feeds.js";
import { calendarLink, readCalendarLink } from "../src/hub/calendar-feeds.js";
import { DESKTOP_CLIENT, FakeGoogle } from "./fixtures/fake-google.js";
import { FakeLinks, vcalendar, vevent } from "./fixtures/ics.js";

const event = (id: string, updatedAt: number, fields: Partial<CalendarEvent> = {}): CalendarEvent => ({ id, title: id, time: { allDay: true, from: "2026-12-24", to: "2026-12-24" }, notes: "", updatedAt, ...fields });

it("ends up equal on every Host, whatever order the versions arrive in", () => {
  const versions: CalendarRecord[] = [event("a", 1), event("a", 3, { title: "newest" }), { id: "b", removed: true, updatedAt: 5 }, event("b", 900), event("c", 2, { title: "x" }), event("c", 2, { title: "y" }), event("c", 2, { title: "x", notes: "same moment" })];
  const reach = (list: CalendarRecord[]) => list.reduce<CalendarRecord[]>((state, record) => mergeCalendar(state, [record]).events, []).sort((x, y) => x.id < y.id ? -1 : 1);
  const [first, ...others] = [versions, [...versions].reverse(), [...versions.slice(3), ...versions.slice(0, 3)]].map(reach);
  for (const other of others) expect(other).toEqual(first);
  expect(first!.slice(0, 2)).toEqual([event("a", 3, { title: "newest" }), { id: "b", removed: true, updatedAt: 5 }]);
  expect(mergeCalendar(first!, versions).changed).toBe(false);
});

const LINK = "https://outlook.office365.com/owa/calendar/private-part@example.com/secret/calendar.ics";
it("takes the links people copy, and only public ones", async () => {
  expect(calendarLink(" webcal://p1-caldav.example.com/published/2/abc ")).toMatchObject({ url: "https://p1-caldav.example.com/published/2/abc", outlook: false });
  // Outlook shows the web page's link right beside the calendar's.
  expect(calendarLink(LINK.replace(".ics", ".html#x"))).toEqual({ url: LINK, host: "outlook.office365.com", outlook: true });
  for (const bad of ["", "hello", "http://example.com/a.ics", "file:///etc/passwd", "https://me:pass@example.com/a.ics", "https://example.com:8443/a.ics", `https://example.com/${"x".repeat(2100)}`]) expect(() => calendarLink(bad)).toThrow("calendar_link_invalid");
  for (const local of ["https://127.0.0.1/a.ics", "https://192.168.1.1/a.ics", "https://localhost/a.ics", "https://[::1]/a.ics", "https://169.254.169.254/latest"]) await expect(readCalendarLink(local, AbortSignal.timeout(2000))).rejects.toThrow("preview_address_blocked");
});

describe("calendar routes", () => {
  let root: string, hub: HubServer, google: FakeGoogle, links: FakeLinks;
  const start = async () => { hub = await HubServer.start({ stateDir: root, googleCalendar: google.open, calendarLink: links.read }); };
  async function session(userId: string, device: string) {
    const { publicKey, privateKey } = generateKeyPairSync("ed25519");
    await hub.store.db.run("INSERT INTO devices(id,user_id,name,platform,public_key,revoked,created_at,last_seen) VALUES(?,?,?,'web',?,0,?,?)", [device, userId, device, publicKey.export({ format: "der", type: "spki" }).toString("base64"), Date.now(), Date.now()]);
    const nonce = randomBytes(32).toString("base64url"), challenge = await hub.auth.challenge(device, device, nonce, "test");
    return { token: (await hub.auth.authenticate(device, sign(null, deviceProof(device, challenge.nonce, nonce), privateKey).toString("base64"))).token, privateKey };
  }
  const call = (token: string, method: string, route: string, body?: unknown) => fetch(`${hub.url}${route}`, { method, headers: { authorization: `Bearer ${token}`, "content-type": "application/json", origin: hub.url }, ...(body === undefined ? {} : { body: JSON.stringify(body) }) });
  const save = (token: string, ...events: CalendarRecord[]) => call(token, "PATCH", "/api/calendar", { events });
  const read = async (token: string) => (await (await call(token, "GET", "/api/calendar")).json() as CalendarState).events;
  const stored = (key = "calendar:owner") => hub.store.db.get<{ value: string }>("SELECT value FROM meta WHERE key=?", [key]).then(row => row?.value);

  beforeEach(async () => {
    root = await mkdtemp(path.join(os.tmpdir(), "hub-calendar-")); google = new FakeGoogle(root); links = new FakeLinks(); await start();
    await hub.store.db.run("INSERT INTO users(id,name,role) VALUES('guest','Guest','member')");
  });
  afterEach(async () => { await hub.close(); await rm(root, { recursive: true, force: true }); });

  it("keeps the newest version, tells the owner's other devices and survives a restart", async () => {
    const { token } = await session("owner", "desk"), { privateKey } = await session("owner", "phone"), nonce = randomBytes(32).toString("base64url");
    const socket = new WebSocket(hub.url.replace("http", "ws") + "/ws"), frames: Record<string, any>[] = [];
    socket.on("message", data => frames.push(JSON.parse(String(data)) as Record<string, any>));
    await new Promise<void>((resolve, reject) => { socket.once("open", resolve); socket.once("error", reject); });
    const frame = (type: string) => vi.waitFor(() => { const found = frames.find(item => item.type === type); expect(found).toBeDefined(); return found!; });
    socket.send(JSON.stringify({ v: 1, type: "hello", deviceId: "phone", nonce, protocolVersions: [1], capabilities: [], cursors: {} }));
    socket.send(JSON.stringify({ v: 1, type: "auth", signature: sign(null, deviceProof("phone", (await frame("challenge")).nonce, nonce), privateKey).toString("base64") }));
    for (const capability of [CALENDAR_CAPABILITY, GOOGLE_ACCOUNT_CAPABILITY]) expect(JSON.stringify(await frame("ready"))).toContain(capability);
    expect((await save(token, event("a", 5))).status).toBe(200);
    // An older copy from a device that was away changes nothing; the answer brings it up to date.
    expect(await (await save(token, event("a", 4, { title: "old" }))).json()).toEqual({ version: 1, events: [event("a", 5)] });
    // The frame only says that something changed: entries never travel to a device that did not ask.
    expect(await frame("calendar.changed")).toEqual({ v: 1, type: "calendar.changed" });
    expect(frames.filter(item => item.type === "calendar.changed")).toHaveLength(1);
    socket.close(); await hub.close(); await start();
    expect(await read((await session("owner", "again")).token)).toEqual([event("a", 5)]);
  });

  it("belongs to the owner alone, Google included", async () => {
    await google.configure(); google.signIn();
    const { token } = await session("guest", "guest-phone"), item = google.allDay("Private", "2026-12-24");
    const range = `/api/calendar/google/events?from=${Date.parse("2026-12-20")}&to=${Date.parse("2026-12-30")}`;
    for (const [method, route, body] of [["GET", "/api/calendar"], ["PATCH", "/api/calendar", { events: [event("a", 1)] }], ["GET", "/api/google"], ["DELETE", "/api/google"], ["PUT", "/api/google/client", DESKTOP_CLIENT], ["POST", "/api/google/connect"], ["DELETE", "/api/google/connect"], ["GET", range], ["GET", `/api/calendar/google/events?id=${item.id}`], ["DELETE", "/api/calendar/google/events", { id: item.id, etag: item.etag }], ["POST", "/api/calendar/feeds", { url: LINK, name: "" }], ["DELETE", "/api/calendar/feeds", { id: "0".repeat(24) }], ["GET", "/api/calendar/feeds/events?from=1&to=2"]] as [string, string, unknown?][]) {
      const answer = await call(token, method, route, body);
      expect([method, route, answer.status]).toEqual([method, route, 403]);
      expect(await answer.text()).not.toContain("Private");
      expect((await fetch(`${hub.url}${route}`, { method, headers: { origin: hub.url, "content-type": "application/json" }, ...(body ? { body: JSON.stringify(body) } : {}) })).status).toBe(401);
    }
    expect([google.requests.length, google.vault.value === null, links.reads.length]).toEqual([0, false, 0]);
  });

  it("refuses what is not a calendar entry and changes nothing", async () => {
    const { token } = await session("owner", "desk");
    await save(token, event("a", 1));
    const bad: unknown[] = [event("b", 1, { title: " " }), event("b", 1, { title: "x".repeat(201) }), event("b", 1, { notes: "x".repeat(2001) }), event("../b", 1), { ...event("b", 1), more: 1 },
      event("b", 1, { time: { allDay: true, from: "2026-02-30", to: "2026-03-01" } }), event("b", 1, { time: { allDay: true, from: "2026-12-25", to: "2026-12-24" } }), event("b", 1, { time: { allDay: false, from: 2, to: 1 } }), event("b", 1, { time: { allDay: false, from: 1.5, to: 2 } }), null];
    for (const item of bad) expect((await call(token, "PATCH", "/api/calendar", { events: [event("good", 1), item] })).status).toBe(400);
    for (const body of [{}, { events: [] }, [], "x"]) expect((await call(token, "PATCH", "/api/calendar", body)).status).toBe(400);
    expect(await read(token)).toEqual([event("a", 1)]);
    // Before 1970 is a valid moment.
    expect((await save(token, event("born", 1, { time: { allDay: false, from: Date.parse("1965-03-04T10:00:00Z"), to: Date.parse("1965-03-04T11:00:00Z") } }))).status).toBe(200);
  });

  it("loses nothing when many devices write at once, and ends equal", async () => {
    const { token } = await session("owner", "desk");
    const answers = await Promise.all(Array.from({ length: 40 }, (_, index) => save(token, event(`own${index}`, 10), event("shared", index + 1, { title: `version ${index}` }), ...(index === 7 ? [{ id: "own3", removed: true, updatedAt: 1 } as const] : []))));
    expect(answers.every(answer => answer.status === 200)).toBe(true);
    const events = await read(token);
    expect(events).toHaveLength(41);
    expect(events.find(item => item.id === "shared")).toMatchObject({ title: "version 39" });
    expect(events.find(item => item.id === "own3")).toEqual({ id: "own3", removed: true, updatedAt: 1 });
  });

  it("holds its limit, and removing makes room again", async () => {
    const { token } = await session("owner", "desk"), full = Array.from({ length: CALENDAR_EVENTS_LIMIT }, (_, index) => event(`e${index}`, 1));
    expect((await save(token, ...full)).status).toBe(200);
    const refused = await save(token, event("more", 1));
    expect([refused.status, await refused.text()]).toEqual([409, expect.stringContaining("calendar_limit")]);
    expect((await save(token, { id: "e0", removed: true, updatedAt: 2 }, event("more", 1))).status).toBe(200);
    expect((await read(token)).filter(item => !("removed" in item))).toHaveLength(CALENDAR_EVENTS_LIMIT);
  });

  it("goes on with what is left of a damaged calendar and keeps the damaged copy", async () => {
    const { token } = await session("owner", "desk");
    const damage = (value: string) => hub.store.db.run("INSERT INTO meta(key,value) VALUES('calendar:owner',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [value]);
    const partly = JSON.stringify({ version: 1, events: [event("a", 1), { id: "b", title: 5 }, null, { id: "c", removed: true, updatedAt: 3 }] });
    await damage(partly);
    expect(await read(token)).toEqual([event("a", 1), { id: "c", removed: true, updatedAt: 3 }]);
    // Reading alone does not touch what is stored.
    expect(await stored()).toBe(partly);
    expect((await save(token, event("b", 4))).status).toBe(200);
    expect((await read(token)).map(item => item.id)).toEqual(["a", "c", "b"]);
    expect(await stored("calendar-damaged:owner")).toBe(partly);
    for (const broken of ["", "{\"version\":1,\"events\":[{\"id\"", "null", "[]", "{\"version\":2,\"events\":7}"]) {
      await damage(broken);
      expect(await read(token)).toEqual([]);
      expect((await save(token, event("again", 1))).status).toBe(200);
      expect(await read(token)).toEqual([event("again", 1)]);
    }
  });

  it("passes on the owner's Google events and their changes, and stores nothing of them", async () => {
    await google.configure(); google.signIn();
    const { token } = await session("owner", "desk"), item = google.timed("Dentist", Date.parse("2026-12-24T10:00:00Z"), Date.parse("2026-12-24T11:00:00Z"), { description: "Tooth" });
    const route = "/api/calendar/google/events", range = `${route}?from=${Date.parse("2026-12-20")}&to=${Date.parse("2026-12-30")}`;
    const listed = await (await call(token, "GET", range)).json() as { events: { title: string; etag: string }[] };
    expect(listed.events.map(entry => entry.title)).toEqual(["Dentist"]);
    expect(await (await call(token, "GET", `${route}?id=${item.id}`)).json()).toMatchObject({ title: "Dentist", notes: "Tooth" });
    expect(await (await call(token, "PATCH", route, { id: item.id, etag: item.etag, timeZone: "Asia/Shanghai", title: "Dentist, moved" })).json()).toMatchObject({ title: "Dentist, moved" });
    const conflict = await call(token, "PATCH", route, { id: item.id, etag: "\"0\"", timeZone: "UTC", title: "x" });
    expect([conflict.status, await conflict.text()]).toEqual([409, expect.stringContaining("google_event_changed")]);
    for (const query of ["", "?from=5", "?from=9&to=5", `?from=0&to=${400 * 86_400_000}`, "?from=a&to=b", "?id=..%2F..%2Fusers", "?id=a&from=1&to=2"]) expect([query, (await call(token, "GET", `${route}${query}`)).status]).toEqual([query, 400]);
    expect((await call(token, "PUT", "/api/google/client", { installed: { client_id: "x".repeat(20_000) } })).status).toBeGreaterThanOrEqual(400);
    const rows = await hub.store.db.all<{ value: string }>("SELECT value FROM meta");
    expect(JSON.stringify(rows)).not.toMatch(/Dentist|Tooth|refresh/);
  });

  const range = (from: string, to: string, more = "") => `/api/calendar/feeds/events?from=${Date.parse(from)}&to=${Date.parse(to)}${more}`;
  const day = (uid: string, title: string) => vevent(uid, "DTSTART;VALUE=DATE:20261224", `SUMMARY:${title}`);

  it("follows a calendar by its link, keeps the link to itself and shows what it last knew while the server is away", async () => {
    const { token } = await session("owner", "desk"), december = range("2026-12-01", "2026-12-31");
    const list = async (query = december) => await (await call(token, "GET", query)).json() as CalendarFeedEvents;
    links.files.set(LINK, vcalendar(...day("a", "Board meeting"), ...vevent("w", "DTSTART:20261201T010000Z", "RRULE:FREQ=WEEKLY", "SUMMARY:Weekly", "LOCATION:Room 3")));
    const added = await call(token, "POST", "/api/calendar/feeds", { url: LINK.replace(".ics", ".html"), name: "Work" }), feed = await added.json() as { id: string };
    expect([added.status, feed]).toEqual([200, { id: expect.stringMatching(/^[a-f0-9]{24}$/), name: "Work", kind: "outlook", host: "outlook.office365.com", readAt: expect.any(Number) }]);
    const first = await list();
    expect(first).toMatchObject({ truncated: false, feeds: [{ id: feed.id, name: "Work" }] });
    expect(first.events.map(event => event.title).sort()).toEqual(["Board meeting", "Weekly", "Weekly", "Weekly", "Weekly", "Weekly"]);
    expect(first.events.find(event => event.title === "Weekly")).toMatchObject({ feed: feed.id, place: "Room 3", repeats: true });
    expect(JSON.stringify([first, feed])).not.toMatch(/secret|private-part/);
    // Another month needs no new answer from Outlook.
    expect((await list(range("2027-01-01", "2027-02-01"))).events).toHaveLength(4); expect(links.reads).toEqual([LINK]);
    const again = await call(token, "POST", "/api/calendar/feeds", { url: LINK, name: "" });
    expect([again.status, await again.text()]).toEqual([409, expect.stringContaining("calendar_link_known")]);

    // A changed calendar arrives when the person asks, not more often than every ten seconds.
    links.files.set(LINK, vcalendar(...day("a", "Board meeting, moved")));
    expect((await list(`${december}&again=1`)).events).toHaveLength(6);
    const clock = vi.spyOn(Date, "now"), later = (ms: number) => clock.mockReturnValue(Number(new Date()) + ms);
    try {
      later(11_000); expect((await list(`${december}&again=1`)).events.map(event => event.title)).toEqual(["Board meeting, moved"]);
      links.files.delete(LINK); later(30_000);
      expect(await list(`${december}&again=1`)).toMatchObject({ feeds: [{ error: "calendar_link_gone", readAt: expect.any(Number) }], events: [{ title: "Board meeting, moved" }] });
      // Later the old answer is shown at once and renewed behind it.
      links.files.set(LINK, vcalendar(...day("a", "Back"))); links.delay = 20; later(20 * 60_000);
      expect((await list()).events[0]).toMatchObject({ title: "Board meeting, moved" });
      await vi.waitFor(async () => expect((await list()).events[0]).toMatchObject({ title: "Back" }));
    } finally { clock.mockRestore(); }

    // Only the address survives a restart, nothing of what is in the calendar.
    expect(JSON.stringify(await hub.store.db.all("SELECT value FROM meta"))).not.toMatch(/Board meeting|Back/);
    await hub.close(); await start();
    const next = (await session("owner", "again")).token;
    expect((await (await call(next, "GET", december)).json() as CalendarFeedEvents).events).toMatchObject([{ title: "Back" }]);
    expect((await call(next, "DELETE", "/api/calendar/feeds", { id: feed.id })).status).toBe(200);
    expect(await (await call(next, "GET", december)).json()).toEqual({ feeds: [], events: [], truncated: false });
    expect(await stored("calendar-feeds:owner")).toBe("{\"version\":1,\"feeds\":[]}");
  });

  it("says what is wrong with a link and keeps none that leads nowhere", async () => {
    const { token } = await session("owner", "desk"), file = (name: string) => `https://calendar.example.com/${name}.ics`;
    links.files.set(file("page"), "<!DOCTYPE html><html><body>Sign in</body></html>"); links.files.set(file("text"), "hello"); links.files.set(file("off"), () => { throw new TypeError("fetch failed"); });
    for (const [url, code] of [["http://example.com/a.ics", "calendar_link_invalid"], [file("page"), "calendar_link_page"], [file("text"), "calendar_link_not_calendar"], [file("off"), "calendar_link_unreachable"], [file("missing"), "calendar_link_gone"]] as const) {
      const answer = await call(token, "POST", "/api/calendar/feeds", { url, name: "" });
      expect([url, answer.ok, await answer.text()]).toEqual([url, false, expect.stringContaining(code)]);
    }
    for (const body of [{}, { url: "" , name: "" }, { url: LINK }, { url: LINK, name: "x".repeat(61) }, { url: LINK, name: "", id: "a" }, null]) expect((await call(token, "POST", "/api/calendar/feeds", body)).status).toBe(400);
    for (const query of ["", "?from=5", "?from=9&to=5", `?from=0&to=${400 * 86_400_000}`, "?from=1&to=2&id=x"]) expect([query, (await call(token, "GET", `/api/calendar/feeds/events${query}`)).status]).toEqual([query, 400]);
    expect(await stored("calendar-feeds:owner")).toBeUndefined();
    // Two devices adding the same link at once keep it once; ten links are the limit.
    links.files.set(LINK, vcalendar()); links.delay = 20;
    expect((await Promise.all([1, 2, 3].map(async () => (await call(token, "POST", "/api/calendar/feeds", { url: LINK, name: "" })).status))).sort()).toEqual([200, 409, 409]);
    links.delay = 0;
    for (let index = 0; index < 9; index++) { links.files.set(file(`f${index}`), vcalendar()); expect((await call(token, "POST", "/api/calendar/feeds", { url: file(`f${index}`), name: "" })).status).toBe(200); }
    links.files.set(file("more"), vcalendar());
    expect(await (await call(token, "POST", "/api/calendar/feeds", { url: file("more"), name: "" })).text()).toContain("calendar_feeds_limit");
  });
});
