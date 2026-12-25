import { randomBytes } from "node:crypto";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { SideCapability } from "../src/codex/adapter.js";
import { TITLE_SUMMARY_CAPABILITY, TITLE_SUMMARY_UNSUPPORTED_CAPABILITY } from "../src/client-protocol/conversation-title.js";
import { createCoreServiceRuntime } from "../src/core/runtime.js";
import type { CoreBridgeLike } from "../src/core/types.js";
import type { GatewayChannel } from "../src/gateway/channel.js";
import { attachGateway } from "../src/gateway/service.js";
import { GatewayTransport } from "../src/gateway/transport.js";
import { hashSecret } from "../src/hub/auth.js";
import { HubServer } from "../src/hub/server.js";

// The isolated Gateway only needs a stable owner for its own lock files.
// On Windows, avoid reading the physical machine ID via PowerShell. Keep
// the subprocess guard active and delegate other PID checks to the real reader.
vi.mock("../src/state/process-epoch.js", async importOriginal => {
  const epoch = await importOriginal<typeof import("../src/state/process-epoch.js")>();
  if (process.platform !== "win32") return epoch;
  return { ...epoch, readProcessEpoch: async (pid: number) => pid === process.pid
    ? { machineId: "win32:00000000-0000-0000-0000-000000000001", processBirth: "win32:1" }
    : epoch.readProcessEpoch(pid) };
});

let root: string, stateDir: string, hub: HubServer, channel: GatewayChannel | undefined;
const secret = randomBytes(32).toString("base64url");
const titles: SideCapability = { context: "native", concurrent: true, readOnly: "no-tools", residue: "none", seesInProgressTurn: false };
beforeEach(async () => {
  root = await mkdtemp(path.join(os.tmpdir(), "gateway-title-report-")); stateDir = path.join(root, "instance"); await mkdir(stateDir);
  await writeFile(path.join(stateDir, "config.json"), JSON.stringify({ engine: "codex", locale: "en" }));
  hub = await HubServer.start({ stateDir: path.join(root, "hub") });
  await hub.store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('alpha','Alpha',?)", [hashSecret(secret)]);
});
afterEach(async () => { vi.restoreAllMocks(); await channel?.disconnect(); channel = undefined; await hub.close(); await rm(root, { recursive: true, force: true }); });

async function hello(bridge: Partial<CoreBridgeLike>) {
  const prototype = GatewayTransport.prototype as unknown as { send(value: { type?: string; capabilities?: string[] }): void }, send = prototype.send;
  const sent: string[][] = [];
  vi.spyOn(prototype, "send").mockImplementation(function (this: GatewayTransport, value) {
    if (value?.type === "instance.hello") sent.push(value.capabilities ?? []);
    send.call(this, value);
  });
  channel = await attachGateway({ stateDir, url: hub.url.replace("http", "ws") + "/instance", botId: "alpha", secret, engine: "codex", runtime: createCoreServiceRuntime(),
    bridge: { handleAuthorizedMessage: vi.fn(), ...bridge } as CoreBridgeLike });
  await vi.waitFor(async () => expect((await hub.store.bots("owner"))[0]?.online).toBe(1), { timeout: 12_000, interval: 20 });
  const live = (hub as unknown as { bots: Map<string, { titleSummary?: boolean }> }).bots.get("alpha");
  return { capabilities: sent[0]!, titleSummary: live?.titleSummary };
}

it("reports an engine that answers alone, with no tools and nothing left behind", async () => {
  const openSideSession = vi.fn();
  const { capabilities, titleSummary } = await hello({ sideCapability: () => titles, openSideSession });
  expect(capabilities).toContain(TITLE_SUMMARY_CAPABILITY);
  expect(capabilities).not.toContain(TITLE_SUMMARY_UNSUPPORTED_CAPABILITY);
  expect(titleSummary).toBe(true);
  // Reporting the ability asks nothing of the engine.
  expect(openSideSession).not.toHaveBeenCalled();
});

it("reports an engine whose side keeps tools but which has its own tool-free title call", async () => {
  const openSideSession = vi.fn(), openTitleSession = vi.fn();
  const { capabilities, titleSummary } = await hello({
    sideCapability: () => ({ ...titles, readOnly: "advisory", toolAccess: "inherited", residue: "deleted-on-close" }), openSideSession,
    titleSessionSupported: () => true, openTitleSession,
  });
  expect(capabilities).toContain(TITLE_SUMMARY_CAPABILITY);
  expect(capabilities).not.toContain(TITLE_SUMMARY_UNSUPPORTED_CAPABILITY);
  expect(titleSummary).toBe(true);
  expect(openSideSession).not.toHaveBeenCalled();
  expect(openTitleSession).not.toHaveBeenCalled();
});

it.each<[string, Partial<CoreBridgeLike>]>([
  ["no side at all", {}],
  ["its own title call switched off", { titleSessionSupported: () => false, openTitleSession: vi.fn() }],
  ["a side that keeps tools", { sideCapability: () => ({ ...titles, readOnly: "advisory", toolAccess: "inherited" }), openSideSession: vi.fn() }],
  ["a side that stores and then deletes a session", { sideCapability: () => ({ ...titles, residue: "deleted-on-close" }), openSideSession: vi.fn() }],
  ["a side that cannot run beside a turn", { sideCapability: () => ({ ...titles, concurrent: false }), openSideSession: vi.fn() }],
])("reports that it cannot write titles for an engine with %s", async (_name, bridge) => {
  const { capabilities, titleSummary } = await hello(bridge);
  expect(capabilities).toContain(TITLE_SUMMARY_UNSUPPORTED_CAPABILITY);
  expect(capabilities).not.toContain(TITLE_SUMMARY_CAPABILITY);
  expect(titleSummary).toBe(false);
});
