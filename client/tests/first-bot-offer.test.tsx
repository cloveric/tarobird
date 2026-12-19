import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { parseHTML } from "linkedom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { HubConnection } from "../src/connection.js";
import { FirstBotOffer } from "../src/FirstBotOffer.js";

const detection = vi.hoisted(() => ({ usable: true, fail: false, rows: [] as { available: boolean }[] }));
vi.mock("../src/cli-setup.js", () => ({ detectClis: async () => { if (detection.fail) throw new Error("offline"); return { rows: detection.rows, usable: detection.usable }; } }));
vi.mock("../src/CliSetupPage.js", () => ({ CliSetupPage: ({ next, skip }: { next: () => void; skip: () => void }) => <main><button onClick={next}>next</button><button onClick={skip}>skip</button></main> }));

let root: Root, writable = true;
const saved = new Map<string, string>(), open = vi.fn(), cover = vi.fn();

beforeEach(() => {
  const dom = parseHTML("<html><body><div id='root'></div></body></html>");
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("window", dom.window);
  vi.stubGlobal("document", dom.document);
  vi.stubGlobal("HTMLElement", dom.HTMLElement);
  saved.clear(); open.mockReset(); cover.mockReset(); writable = true; Object.assign(detection, { usable: true, fail: false, rows: [] });
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => saved.get(key) ?? null,
    setItem: (key: string, value: string) => { if (!writable) throw new Error("blocked"); saved.set(key, value); },
  });
  root = createRoot(dom.document.getElementById("root") as unknown as HTMLElement);
});
afterEach(async () => { await act(async () => root.unmount()); vi.unstubAllGlobals(); });

function host(initial: object = {}, flags: object = {}) {
  const listeners = new Set<() => void>();
  let state = { status: "online", bots: [], engineSettingsAvailable: true, user: { id: "owner", role: "owner" }, ...initial };
  const connection = { get state() { return state; }, isReadOnly: false, ...flags, subscribe: (listener: () => void) => { listeners.add(listener); return () => listeners.delete(listener); } } as unknown as HubConnection;
  return { connection, change: (next: object) => act(async () => { state = { ...state, ...next }; for (const listener of listeners) listener(); }) };
}
const show = (connection?: HubConnection, hostKey = "host") => act(async () => root.render(connection ? <FirstBotOffer connection={connection} hostKey={hostKey} open={open} cover={cover}/> : null));

it("opens once the fresh host is online, then never again for that host", async () => {
  const fresh = host({ status: "connecting" });
  await show(fresh.connection);
  expect(open).not.toHaveBeenCalled();
  await fresh.change({ status: "online" });
  expect(open).toHaveBeenCalledTimes(1);
  // A closed card, a reconnect and a restart all leave the start page alone.
  await fresh.change({ status: "offline" }); await fresh.change({ status: "online" });
  await show(); await show(fresh.connection);
  expect(open).toHaveBeenCalledTimes(1);
  // This computer set up again as a new host is a first use again.
  await show(fresh.connection, "new-host");
  expect(open).toHaveBeenCalledTimes(2);
});

it.each([
  ["a Bot exists", { bots: [{ id: "bot_1" }] }, {}],
  ["a Bot was deleted", { deletedBots: [{ id: "bot_1" }] }, {}],
  ["the device is not the owner", { user: { id: "member", role: "member" } }, {}],
  ["the connection is read-only", {}, { isReadOnly: true }],
])("stays closed and keeps the offer when %s", async (_name, state, flags) => {
  await show(host(state, flags).connection);
  expect(open).not.toHaveBeenCalled();
  expect(saved.size).toBe(0);
});

it("stays closed when the device cannot remember the offer", async () => {
  writable = false;
  await show(host().connection);
  expect(open).not.toHaveBeenCalled();
});

const press = (text: string) => act(async () => { [...document.querySelectorAll("button")].find(node => node.textContent === text)!.dispatchEvent(new window.Event("click", { bubbles: true })); });

it.each([["no CLI", false, []], ["a CLI", true, [{ available: true }]]])("says first what a host with %s has, then offers the card", async (_name, usable, rows) => {
  Object.assign(detection, { usable, rows });
  const fresh = host();
  await show(fresh.connection);
  expect(document.querySelector("main")).not.toBeNull();
  expect(cover).toHaveBeenLastCalledWith(true);
  // Nothing is claimed yet: quitting to install a CLI continues here next time.
  expect(open).not.toHaveBeenCalled(); expect(saved.size).toBe(0);
  await press("next");
  expect(document.querySelector("main")).toBeNull();
  expect(cover).toHaveBeenLastCalledWith(false);
  expect(open).toHaveBeenCalledTimes(1);
});

it("skipping the setup page enters the app for good", async () => {
  detection.usable = false;
  const fresh = host();
  await show(fresh.connection); await press("skip");
  expect(document.querySelector("main")).toBeNull();
  await show(); await show(fresh.connection);
  expect(document.querySelector("main")).toBeNull();
  expect(open).not.toHaveBeenCalled();
});

it.each([["the detection fails", {}, true], ["the host cannot report its CLIs", { engineSettingsAvailable: false }, false]])("opens the card when %s", async (_name, state, fail) => {
  Object.assign(detection, { usable: false, fail });
  await show(host(state).connection);
  expect(open).toHaveBeenCalledTimes(1);
});
