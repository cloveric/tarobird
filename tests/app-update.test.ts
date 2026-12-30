import { EventEmitter } from "node:events";
import { mkdtemp, realpath, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import { APP_UPDATE_PATH, appUpdateViewSchema, type AppUpdateCommand, type AppUpdateReport } from "../src/client-protocol/app-update.js";
import { HubAppUpdate, installedApp, openInstalledApp, runningConversations, type AppUpdateOptions } from "../src/hub/app-update.js";
import { HubServer } from "../src/hub/server.js";
import { deviceFields, enrollTrusted, loginFor, testDevice, type TestDevice } from "./helpers/pairing-invite.js";

const cleanups: Array<() => Promise<unknown>> = [];
afterEach(async () => { while (cleanups.length) await cleanups.pop()!(); });
const report = (more: Partial<AppUpdateReport> = {}): AppUpdateReport => ({ version: "1.16.2", phase: "available", nextVersion: "1.17.0", ...more });
const service = (options: Partial<AppUpdateOptions> = {}) => {
  const views: unknown[] = [], open = new Set<string>(["app"]);
  const updates = new HubAppUpdate({ stateDir: "/tmp/host", version: async () => "1.16.2", running: async () => 0, connected: id => open.has(id), changed: view => views.push(view), kind: "app", openApp: undefined, ...options });
  cleanups.push(async () => updates.close());
  return { updates, views, open, app: { id: "app", local: async () => true }, phone: { id: "phone", local: async () => false } };
};

async function host() {
  const root = await realpath(await mkdtemp(path.join(os.tmpdir(), "tarobird-app-update-"))); cleanups.push(() => rm(root, { recursive: true, force: true }));
  const hub = await HubServer.start({ stateDir: path.join(root, "host"), outsideAssistants: { port: 0 }, appUpdate: { kind: "app", openApp: undefined } }); cleanups.push(() => hub.close());
  const app = testDevice("app"), phone = testDevice("phone");
  await hub.enrollLocalController(deviceFields(app)); await enrollTrusted(hub.auth, phone);
  const as = async (device: TestDevice) => {
    const { token } = await loginFor(hub.auth, device);
    return async (command?: AppUpdateCommand | Record<string, unknown>) => {
      const response = await fetch(hub.url + APP_UPDATE_PATH, { headers: { Authorization: `Bearer ${token}` }, ...(command ? { method: "POST", body: JSON.stringify(command) } : {}) });
      return { status: response.status, body: await response.json() as any };
    };
  };
  return { hub, app: await as(app), phone: await as(phone) };
}

it("passes the owner's request to the App on this computer and its answers back", async () => {
  const { app, phone } = await host();
  expect((await phone()).body).toMatchObject({ kind: "app", appOpen: false, running: 0, request: null, app: null });
  // Only the App here may say what it is doing, from whatever device the owner asks.
  expect((await phone({ action: "report", report: report() })).status).toBe(403);
  expect((await app({ action: "report", report: report({ notes: "New" }) })).status).toBe(200);
  const started = appUpdateViewSchema.parse((await phone({ action: "start" })).body);
  expect([started.request?.id.length, started.app?.phase, started.app?.notes]).toEqual([36, "available", "New"]);
  // Pressed twice, or on two devices: still one update.
  expect((await phone({ action: "start" })).body.request).toEqual(started.request);
  await app({ action: "report", report: report({ phase: "waiting" }), finished: "another" });
  expect((await phone()).body.request).toEqual(started.request);
  await app({ action: "report", report: report({ version: "1.17.0", phase: "current", nextVersion: undefined }), finished: started.request!.id });
  expect((await phone()).body).toMatchObject({ request: null, app: { version: "1.17.0", phase: "current" } });
  // Nothing about what to install is ever taken from the device that asks.
  for (const extra of [{ version: "9.9.9" }, { url: "https://example.com/App.dmg" }]) expect((await phone({ action: "start", ...extra })).status).toBe(400);
});

it("numbers its states in the order they are sent, also when counting tasks takes long", async () => {
  let release = () => {}; let slow = true;
  const { updates, views, app } = service({ running: () => slow ? (slow = false, new Promise<number>(resolve => { release = () => resolve(0); })) : Promise.resolve(0) });
  const first = updates.command({ action: "report", report: report() }, app), second = updates.command({ action: "report", report: report({ phase: "downloading", percent: 10 }) }, app);
  await second; release(); await first;
  const sent = views.map(view => appUpdateViewSchema.parse(view));
  expect(sent.map(view => view.app?.phase)).toEqual(["downloading", "downloading"]); expect(sent[1]!.seq).toBeGreaterThan(sent[0]!.seq);
});

it("refuses devices of other people", async () => {
  const { hub } = await host(), guest = testDevice("guest");
  await hub.store.db.run("INSERT INTO users(id,name,role) VALUES('friend','Friend','member')");
  await enrollTrusted(hub.auth, guest, "friend");
  const { token } = await loginFor(hub.auth, guest), headers = { Authorization: `Bearer ${token}` };
  expect((await fetch(hub.url + APP_UPDATE_PATH, { headers })).status).toBe(403);
  expect((await fetch(hub.url + APP_UPDATE_PATH, { headers, method: "POST", body: JSON.stringify({ action: "start" }) })).status).toBe(403);
});

it("tells the owner's devices about changes, without the long release notes", async () => {
  const { updates, views, app, phone, open } = service();
  await updates.command({ action: "report", report: report({ notes: "Long" }) }, app);
  expect(views).toEqual([expect.objectContaining({ appOpen: true, app: report() })]);
  await updates.command({ action: "start" }, phone);
  expect(views.at(-1)).toMatchObject({ request: { id: expect.any(String) } });
  await updates.command({ action: "cancel" }, phone);
  expect(views.at(-1)).toMatchObject({ request: null });
  open.delete("app"); updates.disconnected("someone"); updates.disconnected("app");
  await vi.waitFor(() => expect(views.at(-1)).toMatchObject({ appOpen: false }));
  expect(views).toHaveLength(4);
});

it("tells them the new number of running tasks while an update waits", async () => {
  let running = 2;
  const { updates, views, app, phone } = service({ running: async () => running });
  await updates.command({ action: "report", report: report() }, app); await updates.read();
  expect(views).toHaveLength(1);
  await updates.command({ action: "start" }, phone); await updates.read();
  expect(views).toHaveLength(2);
  running = 1; await updates.read();
  expect(views.at(-1)).toMatchObject({ running: 1 });
});

it("starts the App when only the Host is running", async () => {
  let now = 1_000_000, opened = 0;
  const { updates, phone, app } = service({ now: () => now, connected: () => false, openApp: async () => { opened++; return true; } });
  expect(await updates.command({ action: "start" }, phone)).toMatchObject({ appOpen: false, opening: true });
  await updates.command({ action: "start" }, phone);
  expect(opened).toBe(1);
  now += 61_000;
  expect(await updates.view()).toMatchObject({ opening: false, request: { id: expect.any(String) } });
  await updates.command({ action: "start" }, phone);
  expect(opened).toBe(2);
  expect(await updates.command({ action: "report", report: report() }, app)).toMatchObject({ opening: false });
  // Nobody opened it for a day: it must not update out of the blue next week.
  now += 24 * 60 * 60_000;
  expect((await updates.view()).request).toBeNull();
});

it("says so when the App cannot be started, and leaves CLI and Docker alone", async () => {
  const closed = service({ connected: () => false, openApp: async () => { throw new Error("no"); } });
  expect(await closed.updates.command({ action: "start" }, closed.phone)).toMatchObject({ opening: false, request: { id: expect.any(String) } });
  for (const kind of ["cli", "docker"] as const) {
    const { updates, phone } = service({ kind });
    await expect(updates.command({ action: "start" }, phone)).rejects.toThrow("app_update_by_hand");
  }
});

it("finds the App around its Host and starts it like the desktop does", async () => {
  expect(installedApp("/Applications/TaroBird.app/Contents/Resources/host/dist/src/hub/app-update.js")).toEqual({ platform: "darwin", target: "/Applications/TaroBird.app" });
  expect(installedApp("C:\\Users\\example\\AppData\\Local\\TaroBot\\resources\\host\\dist\\src\\hub\\app-update.js")).toEqual({ platform: "win32", target: "C:\\Users\\example\\AppData\\Local\\TaroBot\\tarocub-client.exe" });
  expect(installedApp("/usr/local/lib/node_modules/tarobot/dist/src/hub/app-update.js")).toBeUndefined();
  const calls: unknown[][] = [], run = (code: number) => ((...args: unknown[]) => { calls.push(args); const child = new EventEmitter(); setImmediate(() => child.emit("close", code)); return child; }) as never;
  expect(await openInstalledApp({ platform: "darwin", target: "/Applications/TaroBird.app" }, run(0))).toBe(true);
  expect(await openInstalledApp({ platform: "darwin", target: "/Applications/TaroBird.app" }, run(1))).toBe(false);
  expect(await openInstalledApp({ platform: "win32", target: "C:\\App\\tarocub-client.exe" }, run(1))).toBe(true);
  expect(calls.map(call => [path.win32.basename(String(call[0])), call[1]])).toEqual([["open", ["-g", "-j", "/Applications/TaroBird.app"]], ["open", ["-g", "-j", "/Applications/TaroBird.app"]], ["explorer.exe", ["C:\\App\\tarocub-client.exe"]]]);
});

it("counts conversations in which a Bot is working", async () => {
  const { hub } = await host(), db = hub.store.db, chats = ["one", "two", "three", "four", "five"];
  await db.run("INSERT INTO bots(id,name,secret_hash,online,engine) VALUES('a','A','x',1,'claude'),('b','B','y',0,'claude')");
  for (const id of chats) await db.run("INSERT INTO conversations(id,type,title,owner_id,created_at) VALUES(?,'direct',?,'owner',1)", [id, id]);
  const add = (id: string, chat: number, author: string, type: string, status: string, blocks: unknown = []) =>
    db.run("INSERT INTO messages(id,conversation_id,author_id,author_type,blocks_json,status,version,created_at) VALUES(?,?,?,?,?,?,1,?)", [id, chats[chat]!, author, type, JSON.stringify(blocks), status, Date.now()]);
  const card = (phase: string) => [{ type: "card", card: {}, extra: { nativeRun: { phase } } }];
  await add("q1", 0, "owner", "user", "complete"); await db.run("INSERT INTO deliveries(message_id,bot_id,status,dispatched) VALUES('q1','a','pending',1)");
  await add("r1", 0, "a", "bot", "streaming", card("working")); // the same task
  await add("q2", 1, "owner", "user", "complete"); await db.run("INSERT INTO deliveries(message_id,bot_id,status,dispatched) VALUES('q2','a','pending',0)"); // still queued
  await add("r3", 2, "a", "bot", "complete", card("waiting_answer")); // background work or a question
  await add("r4", 3, "a", "bot", "complete", card("done"));
  await add("r5", 4, "b", "bot", "streaming"); // its Bot is not running
  expect(await runningConversations(db)).toBe(2);
});

it("a delayed cancel for one update cannot stop the owner's next request", async () => {
  const { updates, phone } = service();
  const first = await updates.command({ action: "start" }, phone);
  const cancel = { action: "cancel", requestId: first.request!.id };
  expect((await updates.command(cancel, phone)).request).toBeNull();
  const next = await updates.command({ action: "start" }, phone);
  expect(next.request?.id).not.toBe(first.request?.id);
  expect((await updates.command(cancel, phone)).request).toEqual(next.request);
});
