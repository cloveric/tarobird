import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { documentsVault, GOOGLE_SCOPES } from "../src/gdocs/auth.js";
import { readGoogleEvent } from "../src/google/calendar.js";
import { plainNotes } from "../src/ics/notes.js";
import { HubGoogleAccount } from "../src/hub/google-account.js";
import { deferred } from "./helpers/deferred.js";
import { failed, FakeGoogle } from "./fixtures/fake-google.js";

const at = (text: string) => Date.parse(text);
const id = (digit: string) => digit.repeat(32);
const week = [at("2026-12-20T00:00:00Z"), at("2026-12-27T00:00:00Z")] as const;
let root: string, google: FakeGoogle, changed: ReturnType<typeof vi.fn<() => void>>, account: HubGoogleAccount;
beforeEach(async () => {
  root = await mkdtemp(path.join(os.tmpdir(), "google-calendar-"));
  google = new FakeGoogle(root); changed = vi.fn<() => void>(); account = new HubGoogleAccount(google.open, changed);
});
afterEach(async () => { account.dispose(); await rm(root, { recursive: true, force: true }); });
const signedIn = async (scopes?: string[]) => { await google.configure(); google.signIn(scopes); };

describe("events", () => {
  it("reads single occurrences page by page and never asks who the guests are", async () => {
    await signedIn(); google.pageSize = 2;
    google.timed("Stand-up", at("2026-12-21T09:30:00Z"), at("2026-12-21T09:45:00Z"), { recurringEventId: "series" });
    google.allDay("Release", "2026-12-22", "2026-12-24");
    google.timed("With guests", at("2026-12-23T10:00:00Z"), at("2026-12-23T11:00:00Z"), { attendees: [{ self: true, email: "me@example.com" }, { email: "guest@example.com" }] });
    google.timed("Outside", at("2027-01-05T10:00:00Z"), at("2027-01-05T11:00:00Z"));
    google.timed("Invited", at("2026-12-24T10:00:00Z"), at("2026-12-24T11:00:00Z"), { organizer: { email: "boss@example.com" } });
    google.allDay("Birthday", "2026-12-25", "2026-12-25", { eventType: "birthday" });
    const { events, truncated } = await account.run(calendar => calendar.list(...week));
    expect(truncated).toBe(false);
    expect(events.map(event => [event.title, event.repeats, event.editable])).toEqual([["Stand-up", true, true], ["Release", false, true], ["With guests", false, false], ["Invited", false, false], ["Birthday", false, false]]);
    expect(events[1]!.time).toEqual({ allDay: true, from: "2026-12-22", to: "2026-12-24" });
    expect(JSON.stringify(events)).not.toContain("@example.com");
    const [first] = google.requests, query = first!.url.searchParams;
    expect([query.get("singleEvents"), query.get("orderBy"), query.get("timeMin"), query.get("timeMax")]).toEqual(["true", "startTime", "2026-12-20T00:00:00.000Z", "2026-12-27T00:00:00.000Z"]);
    expect(query.get("fields")).not.toMatch(/email|displayName|conference/);
    expect(google.requests).toHaveLength(3);
  });

  it("stops at a limit and says so", async () => {
    await signedIn();
    for (let index = 0; index < 1200; index++) google.timed(`Event ${index}`, week[0] + index * 60_000, week[0] + index * 60_000 + 30_000);
    const { events, truncated } = await account.run(calendar => calendar.list(...week));
    expect([events.length, truncated, google.requests.length]).toEqual([1000, true, 4]);
  });

  it("leaves out what it cannot show instead of failing", () => {
    const base = { id: "a", etag: "1", organizer: { self: true } };
    for (const value of [null, {}, { ...base }, { ...base, status: "cancelled", start: { date: "2026-12-24" }, end: { date: "2026-12-25" } }, { ...base, start: { dateTime: "never" }, end: {} }, { ...base, start: { date: "2026-13-41" }, end: { date: "2026-13-42" } }]) expect(readGoogleEvent(value)).toBeUndefined();
    expect(readGoogleEvent({ ...base, start: { date: "2026-12-24" }, end: { date: "2026-12-25" }, htmlLink: "javascript:alert(1)" })).toMatchObject({ title: "", link: "https://calendar.google.com/", time: { from: "2026-12-24", to: "2026-12-24" } });
    expect(readGoogleEvent({ ...base, start: { dateTime: "1965-03-04T10:00:00Z" }, end: { dateTime: "1965-03-04T11:00:00Z" } })?.time).toEqual({ allDay: false, from: at("1965-03-04T10:00:00Z"), to: at("1965-03-04T11:00:00Z") });
  });

  it("shows notes that contain HTML as text", () => {
    expect(plainNotes("<p>Agenda<br>1. Goals &amp; <b>dates</b></p><script>x</script>&lt;b&gt;")).toBe("Agenda\n1. Goals & dates\nx<b>");
    expect(plainNotes("a < b and c > d")).toBe("a < b and c > d");
    expect(plainNotes("&amp;lt;")).toBe("&lt;");
  });

  it("adds an event once, also when the first answer got lost", async () => {
    await signedIn(); google.loseAnswer = 1;
    const input = { id: id("a"), title: "Lunch", time: { allDay: false, from: at("2026-12-24T11:00:00Z"), to: at("2026-12-24T12:00:00Z") } as const, notes: "", timeZone: "Asia/Shanghai" };
    await expect(account.run(calendar => calendar.create(input))).rejects.toMatchObject({ code: "google_unreachable" });
    expect(await account.run(calendar => calendar.create(input))).toMatchObject({ id: id("a"), title: "Lunch" });
    expect(google.events.size).toBe(1);
  });

  it("changes only what was changed, and turns a meeting into whole days and back", async () => {
    await signedIn();
    const event = google.timed("Trip", at("2026-12-24T11:00:00Z"), at("2026-12-24T12:00:00Z"), { description: "<b>rich</b>" });
    const days = await account.run(calendar => calendar.update({ id: event.id, etag: event.etag, timeZone: "UTC", time: { allDay: true, from: "2026-12-30", to: "2027-01-02" } }));
    expect(days.time).toEqual({ allDay: true, from: "2026-12-30", to: "2027-01-02" });
    expect(google.events.get(event.id)).toMatchObject({ summary: "Trip", description: "<b>rich</b>", end: { date: "2027-01-03" } });
    const time = { allDay: false, from: at("2026-12-31T23:00:00Z"), to: at("2027-01-01T01:00:00Z") } as const;
    expect((await account.run(calendar => calendar.update({ id: event.id, etag: days.etag, timeZone: "UTC", time, title: "Party" })))).toMatchObject({ title: "Party", time });
    expect(google.requests.at(-1)!.body).not.toHaveProperty("description");
  });

  it("does not overwrite or delete what was changed in Google meanwhile", async () => {
    await signedIn();
    const event = google.timed("Call", week[0], week[0] + 60_000), seen = event.etag;
    google.edit(event.id, { summary: "Moved call" });
    await expect(account.run(calendar => calendar.update({ id: event.id, etag: seen, timeZone: "UTC", title: "Mine" }))).rejects.toMatchObject({ code: "google_event_changed", status: 409 });
    await expect(account.run(calendar => calendar.remove({ id: event.id, etag: seen }))).rejects.toMatchObject({ code: "google_event_changed" });
    expect(google.events.get(event.id)!.summary).toBe("Moved call");
    await account.run(calendar => calendar.remove({ id: event.id, etag: google.events.get(event.id)!.etag }));
    // Already gone is what was wanted.
    await account.run(calendar => calendar.remove({ id: event.id, etag: seen }));
    await expect(account.run(calendar => calendar.update({ id: event.id, etag: seen, timeZone: "UTC", title: "Mine" }))).rejects.toMatchObject({ code: "google_event_gone", status: 404 });
  });

  it("refuses to change an event with guests, whatever the device says", async () => {
    await signedIn();
    const event = google.timed("Meeting", week[0], week[0] + 60_000, { attendees: [{ email: "guest@example.com" }] });
    for (const work of [() => account.run(calendar => calendar.update({ id: event.id, etag: event.etag, timeZone: "UTC", title: "Mine" })), () => account.run(calendar => calendar.remove({ id: event.id, etag: event.etag }))])
      await expect(work()).rejects.toMatchObject({ code: "google_event_read_only" });
    expect(google.requests.every(request => request.method === "GET")).toBe(true);
  });

  it("renews an access token that ended early, and says when the sign-in itself has ended", async () => {
    await signedIn(); google.timed("Call", week[0], week[0] + 60_000);
    const list = () => account.run(calendar => calendar.list(...week));
    await list(); google.endAccess();
    expect((await list()).events).toHaveLength(1);
    google.revoked = true; google.endAccess();
    await expect(list()).rejects.toMatchObject({ code: "google_sign_in_expired" });
  });

  it("names what is wrong without passing on what Google said", async () => {
    await signedIn();
    const list = () => account.run(calendar => calendar.list(...week));
    await list();
    for (const [answer, code] of [[failed(403, "accessNotConfigured"), "google_calendar_api_disabled"], [failed(403, "rateLimitExceeded"), "google_busy"], [failed(403, "insufficientPermissions"), "google_sign_in_expired"], [failed(503, "backendError"), "google_unreachable"], [new Response("<html>secret</html>", { status: 400 }), "google_failed"], [new Response("not json"), "google_failed"]] as const) {
      google.next.push(() => answer);
      await expect(list()).rejects.toMatchObject({ code, message: code });
    }
    google.offline = true;
    await expect(list()).rejects.toMatchObject({ code: "google_unreachable" });
    google.offline = false;
    expect(await list()).toEqual({ events: [], truncated: false });
  });
});

describe("signing in", () => {
  it("goes from nothing to connected and back", async () => {
    expect(await account.status()).toEqual({ configured: false, connecting: false, asksDocs: false, docs: false, calendar: false });
    await expect(account.connect()).rejects.toMatchObject({ code: "google_not_configured" });
    await google.configure();
    const { url } = await account.connect();
    expect(new URL(url).searchParams.get("scope")).toBe(Object.values(GOOGLE_SCOPES).join(" "));
    expect((await account.status()).connecting).toBe(true);
    changed.mockClear();
    expect(await google.consent(url)).toBe(200);
    await vi.waitFor(() => expect(changed).toHaveBeenCalled());
    expect(await account.status()).toEqual({ configured: true, connecting: false, asksDocs: true, docs: true, calendar: true });
    await account.disconnect();
    expect([google.vault.value, google.revoked]).toEqual([null, true]);
    expect(await account.status()).toEqual({ configured: true, connecting: false, asksDocs: true, docs: false, calendar: false });
  });

  it("keeps an earlier sign-in for documents and asks once more for the calendar", async () => {
    await google.configure(); google.vault.value = JSON.stringify({ refreshToken: "refresh" });
    expect(await account.status()).toMatchObject({ docs: true, calendar: false });
    await expect(account.run(calendar => calendar.list(...week))).rejects.toMatchObject({ code: "google_sign_in_required" });
    await google.consent((await account.connect()).url);
    await vi.waitFor(async () => expect(await account.status()).toMatchObject({ docs: true, calendar: true }));
  });

  it("asks for the calendar alone with TaroBird's own client", async () => {
    google.builtIn = true;
    const { url } = await account.connect();
    expect(new URL(url).searchParams.get("scope")).toBe(GOOGLE_SCOPES.calendar);
    await google.consent(url);
    await vi.waitFor(async () => expect(await account.status()).toEqual({ configured: true, connecting: false, asksDocs: false, docs: false, calendar: true }));
  });

  it("respects a person who allows only one of the two, or nothing", async () => {
    await google.configure(); google.granted = [GOOGLE_SCOPES.calendar];
    await google.consent((await account.connect()).url);
    await vi.waitFor(async () => expect(await account.status()).toMatchObject({ docs: false, calendar: true }));
    google.granted = ["openid"]; google.vault.value = null;
    await google.consent((await account.connect()).url);
    await vi.waitFor(async () => expect(await account.status()).toMatchObject({ connecting: false, docs: false, calendar: false, error: "google_sign_in_failed" }));
  });

  it("finishes an in-progress Docs keychain commit before disconnecting", async () => {
    await google.configure();
    const docs = HubGoogleAccount.documents(google.open, () => {});
    const entered = deferred<void>(), release = deferred<void>();
    google.vault.write = async value => { entered.resolve(); await release.promise; google.vault.value = value; };
    const { url } = await docs.connect();
    expect(new URL(url).searchParams.get("scope")).toBe(GOOGLE_SCOPES.docs);
    const consent = google.consent(url);
    await entered.promise;
    const leaving = docs.disconnect();
    await new Promise(resolve => setTimeout(resolve, 20));
    release.resolve();
    await Promise.all([leaving, consent]);
    expect(google.vault.value).toBeNull();
    expect(google.revoked).toBe(true);
  });

  it("keeps a legacy Calendar-only grant when signing in to Docs and removing Docs", async () => {
    const other = new FakeGoogle(root);
    google.signIn([GOOGLE_SCOPES.calendar]);
    const initial = google.vault.value;
    other.signIn([GOOGLE_SCOPES.docs]);
    const doc = other.vault.value!;
    other.vault.value = null;
    const vault = documentsVault(google.vault, other.vault);
    expect(await vault.read()).toBeNull();
    await vault.write(doc);
    expect(await vault.read()).toBe(doc);
    expect(google.vault.value).toBe(initial);
    google.vault.value = null;
    expect(await vault.read()).toBe(doc);
    google.vault.value = initial;
    await vault.remove();
    expect(google.vault.value).toBe(initial);
    expect(await vault.read()).toBeNull();
  });

  it("gives up cleanly when the person goes back, cancels or starts again", async () => {
    await google.configure();
    await google.consent((await account.connect()).url, false);
    await vi.waitFor(async () => expect(await account.status()).toMatchObject({ connecting: false, error: "google_sign_in_unfinished" }));
    const first = await account.connect(), second = await account.connect();
    // The page of an earlier attempt no longer leads anywhere.
    await expect(google.consent(first.url)).rejects.toThrow();
    await account.cancel();
    expect(await account.status()).toEqual({ configured: true, connecting: false, asksDocs: true, docs: false, calendar: false });
    await expect(google.consent(second.url)).rejects.toThrow();
    expect(google.vault.value).toBeNull();
  });

  it("survives a damaged credential, a locked keychain and Google being away while disconnecting", async () => {
    await google.configure(); google.vault.value = "{broken";
    expect(await account.status()).toMatchObject({ configured: true, calendar: false, error: "google_sign_in_expired" });
    await google.consent((await account.connect()).url);
    await vi.waitFor(async () => expect(await account.status()).toMatchObject({ calendar: true }));
    google.offline = true;
    await expect(account.disconnect()).rejects.toMatchObject({ code: "google_unreachable" });
    // Still connected: the access at Google was not ended.
    google.offline = false;
    expect(await account.status()).toMatchObject({ calendar: true });
    google.vault.read = async () => { throw new Error("system_keychain_read_failed"); };
    expect(await account.status()).toMatchObject({ calendar: false, error: "google_keychain_unavailable" });
    await expect(account.connect()).rejects.toMatchObject({ code: "google_keychain_unavailable" });
  });
});
