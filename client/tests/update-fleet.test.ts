import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { AppUpdateCommand, AppUpdateReport, AppUpdateView } from "../../src/client-protocol/app-update.js";
import { newerVersion, UpdateFleet, type FleetConnection, type FleetHost } from "../src/update-fleet.js";

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => { vi.useRealTimers(); });
const app = (more: Partial<AppUpdateReport> = {}): AppUpdateReport => ({ version: "1.16.2", phase: "available", nextVersion: "1.17.0", ...more });
/** A computer of the owner. `sent` are the commands it got. */
function computer(id: string, view: Partial<AppUpdateView> = {}, more: { local?: boolean; offline?: boolean; old?: boolean } = {}) {
  const listeners = new Set<() => void>(), sent: string[] = [];
  const state: FleetConnection["state"] = { status: more.offline ? "offline" : "online", appUpdateAvailable: !more.old, hostPlatform: "darwin",
    ...(more.old ? {} : { appUpdate: { v: 1, seq: 1, version: "1.16.2", kind: "app", appOpen: true, opening: false, running: 0, request: null, app: app(), ...view } as AppUpdateView }) };
  const tell = () => { for (const listener of listeners) listener(); };
  const set = (change: Partial<AppUpdateView>) => { state.appUpdate = { ...state.appUpdate!, ...change }; tell(); return state.appUpdate; };
  const connection: FleetConnection = {
    state, subscribe: listener => { listeners.add(listener); return () => { listeners.delete(listener); }; }, refreshAppUpdate: async () => state.appUpdate,
    appUpdateCommand: async (command: AppUpdateCommand) => { sent.push(command.action); return set(command.action === "start" ? { request: { id: `r-${id}` } } : { request: null }); },
  };
  return { host: { id, name: id, local: !!more.local, connection } satisfies FleetHost, sent, set, connection, status: (status: "online" | "offline") => { state.status = status; tell(); },
    done: () => set({ version: "1.17.0", request: null, app: { version: "1.17.0", phase: "current" } }) };
}
const fleetOf = (...computers: { host: FleetHost }[]) => { const fleet = new UpdateFleet(); fleet.setHosts(computers.map(item => item.host)); return fleet; };
const states = (fleet: UpdateFleet) => fleet.snapshot().rows.map(row => `${row.id}:${row.state}`);

it("compares versions by number", () => {
  expect([newerVersion("1.17.0", "1.16.2"), newerVersion("1.10.0", "1.9.9"), newerVersion("1.17.0", "1.17.0"), newerVersion("1.17.0", "1.17.0-rc.1"), newerVersion("1.17.0-rc.1", "1.17.0")]).toEqual([true, true, false, true, false]);
});

it("updates the others first and the computer in front of the owner last", async () => {
  const mini = computer("mini", {}, { local: true }), book = computer("book"), pc = computer("pc", { running: 2 });
  const fleet = fleetOf(mini, book, pc);
  expect(fleet.snapshot()).toMatchObject({ target: "1.17.0", updatable: 3, running: false });
  await fleet.startAll();
  expect([mini.sent, book.sent, pc.sent]).toEqual([[], ["start"], ["start"]]);
  expect(states(fleet)).toEqual(["mini:queued", "book:starting", "pc:starting"]);
  book.set({ app: app({ phase: "downloading", percent: 62 }) }); pc.set({ app: app({ phase: "waiting" }) });
  expect(fleet.snapshot()).toMatchObject({ running: true, done: 0, total: 3 });
  expect(fleet.snapshot().rows[1]).toMatchObject({ state: "downloading", percent: 62 });
  // The Host restarts with the App: that is part of the update, not a lost computer.
  book.set({ app: app({ phase: "installing" }) }); book.status("offline");
  expect(states(fleet)).toEqual(["mini:queued", "book:installing", "pc:waiting"]);
  book.status("online"); book.done();
  // The PC waits for its tasks and finishes by itself; this computer need not wait for that.
  await vi.waitFor(() => expect(mini.sent).toEqual(["start"]));
  expect(states(fleet)).toEqual(["mini:starting", "book:updated", "pc:waiting"]);
  expect(fleet.snapshot()).toMatchObject({ done: 1, total: 3 });
  mini.done(); pc.done();
  expect(fleet.snapshot()).toMatchObject({ running: false, done: 3, updatable: 0 }); expect(fleet.snapshot().target).toBeUndefined();
});

it("sends them all at once from a phone", async () => {
  const mini = computer("mini"), book = computer("book"), fleet = fleetOf(mini, book);
  await fleet.startAll();
  expect([mini.sent, book.sent]).toEqual([["start"], ["start"]]);
});

it("does not wait for ever for one that hangs", async () => {
  const mini = computer("mini", {}, { local: true }), book = computer("book"), fleet = fleetOf(mini, book);
  await fleet.startAll();
  await vi.advanceTimersByTimeAsync(14 * 60_000); expect(mini.sent).toEqual([]);
  await vi.advanceTimersByTimeAsync(2 * 60_000); expect(mini.sent).toEqual(["start"]);
});

it("skips one, and stops the rest", async () => {
  const mini = computer("mini", {}, { local: true }), book = computer("book"), pc = computer("pc"), fleet = fleetOf(mini, book, pc);
  await fleet.startAll(); pc.set({ app: app({ phase: "waiting" }) });
  await fleet.skip("pc");
  expect(pc.sent).toEqual(["start", "cancel"]); expect(states(fleet)).toEqual(["mini:queued", "book:starting", "pc:available"]);
  await fleet.stop();
  expect([mini.sent, book.sent]).toEqual([[], ["start", "cancel"]]); expect(states(fleet)).toEqual(["mini:available", "book:available", "pc:available"]);
  expect(fleet.snapshot().running).toBe(false);
});

it("leaves alone what it cannot update and says why", async () => {
  const all = [
    computer("cli", { kind: "cli", appOpen: false, app: null }), computer("docker", { kind: "docker", appOpen: false, app: null }), computer("linux", { app: app({ phase: "manual" }) }),
    computer("old", {}, { old: true }), computer("away", {}, { offline: true }), computer("new", { version: "1.17.0", app: { version: "1.17.0", phase: "current" } }), computer("ready"),
  ], fleet = fleetOf(...all);
  expect(states(fleet)).toEqual(["cli:manual", "docker:manual", "linux:manual", "old:old", "away:offline", "new:latest", "ready:available"]);
  await fleet.startAll();
  expect(all.map(item => item.sent.length)).toEqual([0, 0, 0, 0, 0, 0, 1]);
  expect(fleet.snapshot()).toMatchObject({ done: 1, total: 2 });
});

it("shows an App that is closed, being opened or not coming", async () => {
  const pc = computer("pc", { appOpen: false, app: null }), fleet = fleetOf(computer("mini"), pc);
  expect(states(fleet)[1]).toBe("pc:available");
  pc.set({ request: { id: "r" }, opening: true }); expect(states(fleet)[1]).toBe("pc:opening");
  pc.set({ opening: false }); expect(states(fleet)[1]).toBe("pc:closed");
  pc.set({ appOpen: true, app: app({ phase: "checking" }) }); expect(states(fleet)[1]).toBe("pc:starting");
  pc.set({ request: null, app: app({ phase: "failed", error: "github_update_network" }) });
  expect(fleet.snapshot().rows[1]).toMatchObject({ state: "failed", error: "github_update_network", busy: false });
  expect(fleet.snapshot().updatable).toBe(2);
});

it("calls a computer offline when it does not come back from its installation", async () => {
  const pc = computer("pc", { request: { id: "r" }, app: app({ phase: "installing" }) }), fleet = fleetOf(computer("mini"), pc);
  pc.status("offline"); expect(states(fleet)[1]).toBe("pc:installing");
  await vi.advanceTimersByTimeAsync(6 * 60_000); expect(states(fleet)[1]).toBe("pc:offline");
});

it("offers a retry when a computer could not be asked", async () => {
  const pc = computer("pc"), fleet = fleetOf(computer("mini"), pc);
  pc.connection.appUpdateCommand = async () => { throw new Error("network"); };
  await fleet.startAll(); expect(states(fleet)).toEqual(["mini:starting", "pc:failed"]);
});

it("does nothing for the many changes of a connection that are not about updates", () => {
  const pc = computer("pc"), fleet = fleetOf(pc), heard = vi.fn(); fleet.subscribe(heard);
  for (let index = 0; index < 5; index++) pc.status("online");
  expect(heard).not.toHaveBeenCalled();
});

it("stops a slow computer even when its first update frame arrives after Stop and before the POST response", async () => {
  const mini = computer("mini", {}, { local: true }), book = computer("book"), pc = computer("pc");
  const fleet = fleetOf(mini, book, pc);
  const send = pc.connection.appUpdateCommand;
  let release!: () => void;
  const response = new Promise<void>(resolve => { release = resolve; });
  pc.connection.appUpdateCommand = async command => {
    if (command.action !== "start") return send(command);
    const view = await response.then(() => pc.connection.state.appUpdate!);
    return view;
  };
  const batch = fleet.startAll();
  expect(fleet.snapshot().running).toBe(true);
  const stopping = fleet.stop();
  pc.set({ request: { id: "late" } });
  expect(pc.sent).toEqual(["cancel"]);
  release();
  await Promise.all([batch, stopping]);
  expect(book.sent).toEqual(["start", "cancel"]);
  expect(pc.sent).toEqual(["cancel"]);
  expect(mini.sent).toEqual([]);
  expect(fleet.snapshot().running).toBe(false);
});

it("shows Stop on a phone as soon as it sends the request and avoids double starts", async () => {
  const pc = computer("pc"), fleet = fleetOf(pc), send = pc.connection.appUpdateCommand;
  let accept!: () => void;
  const request = new Promise<void>(resolve => { accept = resolve; });
  pc.connection.appUpdateCommand = async command => {
    if (command.action === "start") await request;
    return send(command);
  };
  const first = fleet.startAll(), second = fleet.startAll();
  expect(fleet.snapshot()).toMatchObject({ running: true, updatable: 0 });
  const stop = fleet.stop();
  accept(); await Promise.all([first, second, stop]);
  expect(pc.sent).toEqual(["start", "cancel"]);
  expect(pc.connection.state.appUpdate!.request).toBeNull();
});
