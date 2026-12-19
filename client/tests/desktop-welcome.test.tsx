import "fake-indexeddb/auto";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { parseHTML } from "linkedom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { HubConnection } from "../src/connection.js";
import { hostEngineSchema } from "../../src/client-protocol/engine-settings.js";

const mocks = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("../src/desktop-bridge.js", async load => ({ ...await load<object>(), invoke: mocks.invoke }));
vi.mock("../src/native.js", async load => ({ ...await load<object>(), nativePlatform: () => "windows" }));
vi.mock("../src/CloudMembershipSettings.js", () => ({ CloudAccountEntry: () => null }));
const { DesktopWelcome } = await import("../src/DesktopWelcome.js");

let root: Root, container: HTMLElement;
beforeEach(() => {
  const dom = parseHTML("<html><body><div id='root'></div></body></html>");
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("window", dom.window); vi.stubGlobal("document", dom.document); vi.stubGlobal("HTMLElement", dom.HTMLElement);
  container = dom.document.getElementById("root") as unknown as HTMLElement; root = createRoot(container);
});
afterEach(async () => { await act(async () => root.unmount()); vi.unstubAllGlobals(); mocks.invoke.mockReset(); });

function host(found: string[], state: object = {}) {
  const http = vi.fn(async (path: string) => path.startsWith("/api/settings/custom-agents") ? { revision: "1", receipt: null, agents: [] }
    : { revision: "1", platform: "win32", searchPaths: [], receipt: null, engines: hostEngineSchema.options.map(id => ({ id, override: null, source: "auto", command: id, executable: null, available: found.includes(id) })) });
  return { http, state: { status: "online", user: { role: "owner" }, engineSettingsAvailable: true, customAgentsAvailable: true, ...state }, subscribe: () => () => undefined } as unknown as HubConnection;
}
async function service(running: boolean, localHost?: HubConnection) {
  mocks.invoke.mockResolvedValue({ available: true, running, hostName: "macmini" });
  await act(async () => root.render(<DesktopWelcome remote={() => undefined} connected={() => undefined} localHost={localHost}/>));
  return container.querySelector(".desktop-welcome-service")?.textContent;
}

it("says nothing about a service that does not run", async () => { expect(await service(false)).toBeUndefined(); });
it("names no CLI before the host has reported one", async () => {
  expect(await service(true)).toBe("本机服务已启动");
  expect(await service(true, host(["claude"], { status: "connecting" }))).toBe("本机服务已启动");
  expect(await service(true, host([]))).toBe("本机服务已启动");
});
it("lists the CLIs the host found, and shortens a long list", async () => {
  expect(await service(true, host(["claude", "codex"]))).toMatch(/^本机服务已启动 · 已检测到 (Codex、Claude Code|Claude Code、Codex)$/);
  expect(await service(true, host([...hostEngineSchema.options]))).toMatch(/^本机服务已启动 · 已检测到 [^、]+、[^、]+、[^、，]+，另有 \d+ 款$/);
});

const click = (label: string) => act(async () => { [...container.querySelectorAll("button")].find(button => button.textContent === label)!.dispatchEvent(new window.Event("click", { bubbles: true })); });
it("opens a host prepared in the background through the same button, and returns to one already in use", async () => {
  mocks.invoke.mockResolvedValue({ available: true, running: true, hostName: "macmini" });
  const connected = vi.fn(), cancel = vi.fn(), identity = { deviceId: "device" }, localHost = Object.assign(host([]), { identity });
  await act(async () => root.render(<DesktopWelcome remote={() => undefined} connected={connected} localHost={localHost} localHostReady firstUse/>));
  await click("开始使用");
  expect(connected).toHaveBeenCalledExactlyOnceWith(identity);
  await act(async () => root.render(<DesktopWelcome remote={() => undefined} connected={connected} localHost={localHost} localHostReady cancel={cancel}/>));
  await click("返回本机");
  expect(cancel).toHaveBeenCalledOnce(); expect(connected).toHaveBeenCalledOnce();
  expect(mocks.invoke.mock.calls.every(([, args]) => args.action === "status")).toBe(true);
});
