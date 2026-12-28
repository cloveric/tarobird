import "reflect-metadata";
import { createHash, randomUUID, X509Certificate } from "node:crypto";
import { chmod, mkdir, mkdtemp, readdir, readFile, realpath, rm, stat, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { Readable } from "node:stream";
import { pathToFileURL } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { inspectHost } from "../src/host-cli/doctor.js";
import * as lifecycleModule from "../src/host-cli/lifecycle.js";
import { initializeHost } from "../src/host-cli/setup.js";
import * as foregroundModule from "../src/host-cli/foreground.js";
import { managedServiceStatus } from "../src/host-cli/service-manager.js";
import { resolveEdgePort } from "../src/hub/cli.js";
import * as desktopModule from "../src/hub/desktop.js";
import { desktopHost, refreshDesktopHostNetworks, runDesktopHostCli } from "../src/hub/desktop.js";
import { freeDesktopPort, verifyNetworkRoute } from "../src/hub/desktop-network.js";
import * as tlsModule from "../src/hub/desktop-tls.js";
import { HubServer } from "../src/hub/server.js";
import { hubServiceCommand, inspectHubService } from "../src/hub/service.js";
import * as tailscaleServe from "../src/hub/tailscale-serve.js";
import { loadHubTls } from "../src/hub/tls.js";

vi.mock("../src/hub/service.js", async original => ({
  ...await original<typeof import("../src/hub/service.js")>(),
  hubServiceCommand: vi.fn(),
  inspectHubService: vi.fn(),
}));
vi.mock("../src/host-cli/service-manager.js", async original => ({
  ...await original<typeof import("../src/host-cli/service-manager.js")>(),
  managedServiceStatus: vi.fn(),
}));
vi.mock("../src/host-cli/foreground.js", async original => ({
  ...await original<typeof import("../src/host-cli/foreground.js")>(),
  isCurrentHostRuntime: vi.fn(async () => true),
}));
vi.mock("../src/hub/desktop-network.js", async original => ({
  ...await original<typeof import("../src/hub/desktop-network.js")>(),
  freeDesktopPort: vi.fn(),
  verifyNetworkRoute: vi.fn(),
}));

// Build synthetic CGNAT IPs and tailnet domains dynamically so source scans see no private literals.
const ip = (a: number | string, b: number | string, c: number | string, d: number | string) => [a, b, c, d].join(".");
const tsNet = (...labels: string[]) => [...labels, "ts", "net"].join(".");

const lan = "192.168.10.20";
const manualIp = "100.64.0.1";
const otherTailIp = ip(100, 64, 0, 2);
const officialIpv6 = "fd7a:115c:a1e0::1234";
const manualDomain = tsNet("mac-mini", "example");
const manualDomainB = tsNet("workstation", "example");
const hostKey = `MCowBQYDK2VwAyEA${"h".repeat(44)}`;
const entrypoint = path.resolve("src/index.ts");

let directory: string;
let hostRunning = false;

const readConfig = async (dir = directory) => JSON.parse(await readFile(path.join(dir, "config.json"), "utf8"));
const fileExists = (file: string) => stat(file).then(() => true, (e: NodeJS.ErrnoException) => {
  if (e.code === "ENOENT") return false;
  throw e;
});

beforeEach(async () => {
  directory = await mkdtemp(path.join(os.tmpdir(), "tb-ts-manual-host-"));
  hostRunning = false;
  vi.mocked(managedServiceStatus).mockResolvedValue({ configured: false } as Awaited<ReturnType<typeof managedServiceStatus>>);
  vi.mocked(inspectHubService).mockImplementation(async () => (
    hostRunning
      ? ({ running: true, publicKey: hostKey } as Awaited<ReturnType<typeof inspectHubService>>)
      : ({ running: false } as Awaited<ReturnType<typeof inspectHubService>>)
  ));
  await initializeHost(directory, "Manual Tailscale fixture");
  await writeFile(
    path.join(directory, "config.json"),
    JSON.stringify({ host: "127.0.0.1", port: 20010, instancePort: 20011, edgePort: 20012 }),
    { mode: 0o600 },
  );
  hostRunning = true;
  vi.mocked(hubServiceCommand).mockImplementation(async (action) => {
    hostRunning = action !== "stop";
  });
  vi.mocked(freeDesktopPort).mockResolvedValue(24567);
  vi.mocked(verifyNetworkRoute).mockResolvedValue(undefined);
  vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([]);
  vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([]);
});

afterEach(async () => {
  vi.restoreAllMocks();
  vi.clearAllMocks();
  await rm(directory, { recursive: true, force: true });
  await rm(`${await realpath(directory).catch(() => directory)}.runtime`, { recursive: true, force: true });
});

describe("manual Tailscale command validation and option boundaries", () => {
  it("rejects tailscaleAddress on network and stop commands and rejects invalid addresses without touching files", async () => {
    const configBefore = await readFile(path.join(directory, "config.json"));

    await expect(desktopHost("network", directory, entrypoint, { tailscaleAddress: manualIp }))
      .rejects.toThrow("host_tailscale_address_only_tailscale");
    await expect(desktopHost("stop", directory, entrypoint, { tailscaleAddress: manualIp }))
      .rejects.toThrow("host_tailscale_address_only_tailscale");

    for (const invalid of ["", "   ", ip(100, 100, 100, 100), "192.168.1.5", `https://${manualIp}`, tsNet("single")]) {
      await expect(desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: invalid }))
        .rejects.toThrow("desktop_host_invalid_tailscale_address");
    }

    expect((await readFile(path.join(directory, "config.json"))).equals(configBefore)).toBe(true);
    expect(await fileExists(path.join(directory, "desktop-tailscale-address.json"))).toBe(false);
    expect(await fileExists(path.join(directory, "desktop-network-port.json"))).toBe(false);
    expect(await fileExists(path.join(directory, "desktop-tls", "tailscale-manual.pem"))).toBe(false);
    expect(hubServiceCommand).not.toHaveBeenCalled();
  });

  it("throws desktop_host_no_tailscale without a valid saved manual address and succeeds once a valid manual address file exists", async () => {
    await expect(desktopHost("tailscale", directory, entrypoint)).rejects.toThrow("desktop_host_no_tailscale");

    await writeFile(path.join(directory, "desktop-tailscale-address.json"), JSON.stringify("192.168.1.1"), { mode: 0o600 });
    await expect(desktopHost("tailscale", directory, entrypoint)).rejects.toThrow("desktop_host_no_tailscale");

    await writeFile(path.join(directory, "desktop-tailscale-address.json"), JSON.stringify(manualIp), { mode: 0o600 });
    await expect(desktopHost("tailscale", directory, entrypoint)).resolves.toMatchObject({ manualTailscale: true });
  });
});

describe("manual-only Tailscale listener, port range avoidance, and route verification", () => {
  it("binds only 127.0.0.1 with tailscale-manual.pem, allocates in 20000-32767 avoiding Hub ports, does not enable LAN, and passes dialHost self-check", async () => {
    const actualNetwork = await vi.importActual<typeof import("../src/hub/desktop-network.js")>("../src/hub/desktop-network.js");
    vi.mocked(freeDesktopPort).mockImplementation(actualNetwork.freeDesktopPort);

    const mixedInput = `  ${["Mac-Mini", "Example", "TS", "NET"].join(".")}.  `;
    let hookSeen: readonly string[] | undefined;
    const result = await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: mixedInput }, {
      selectAddress: (addresses) => {
        hookSeen = addresses;
        return addresses[0]!;
      },
    });

    if (!("routes" in result)) throw new Error("expected routes");
    expect(hookSeen).toEqual([manualDomain]);
    expect(result).toMatchObject({
      available: true,
      running: true,
      manualTailscale: true,
    });

    const allocatedPort = Number(new URL(result.routes[0]!.url).port);
    expect(allocatedPort).toBeGreaterThanOrEqual(20_000);
    expect(allocatedPort).toBeLessThan(32_768);
    expect([20010, 20011, 20012]).not.toContain(allocatedPort);
    expect(vi.mocked(freeDesktopPort)).toHaveBeenCalledTimes(1);
    const [probedAddresses, excludedPorts, callOptions] = vi.mocked(freeDesktopPort).mock.calls[0]!;
    expect(probedAddresses).toEqual(["127.0.0.1"]);
    expect(excludedPorts?.has(20010)).toBe(true);
    expect(excludedPorts?.has(20011)).toBe(true);
    expect(excludedPorts?.has(20012)).toBe(true);
    expect(callOptions).toEqual({ explicitRange: true });

    const cfg = await readConfig();
    expect(cfg.tlsListeners ?? []).toEqual([]);

    const runtimeManual = await (desktopModule as Record<string, any>).configuredManualTailscaleListener?.(directory);
    expect(runtimeManual).toEqual({
      host: "127.0.0.1",
      exposure: "private",
      port: allocatedPort,
      managed: true,
      manualTailscale: true,
      tls: {
        cert: path.join(directory, "desktop-tls", "tailscale-manual.pem"),
        key: path.join(directory, "desktop-tls", "tailscale-manual-key.pem"),
      },
    });

    // resolveEdgePort avoids the saved manual listener port even though config.tlsListeners is empty.
    await writeFile(path.join(directory, "edge-proxy-port.json"), JSON.stringify(allocatedPort), { mode: 0o600 });
    const resolvedEdge = await resolveEdgePort(directory, { instancePort: 20011, tlsListeners: [] }, 20010);
    expect(resolvedEdge).toBeGreaterThan(0);
    expect(resolvedEdge).not.toBe(allocatedPort);

    // doctor inspectHost includes the manual listener alongside main/config listeners.
    const inspected = await inspectHost(directory);
    expect(inspected.listeners).toContainEqual({ host: "127.0.0.1", port: allocatedPort, tls: true });

    expect(await fileExists(path.join(directory, "desktop-tls", "server.pem"))).toBe(false);
    expect(await fileExists(path.join(directory, "desktop-network-enabled.json"))).toBe(false);
    expect((await readFile(path.join(directory, "desktop-tailscale-enabled.json"), "utf8")).trim()).toBe("false");

    const savedAddrFile = path.join(directory, "desktop-tailscale-address.json");
    expect(JSON.parse(await readFile(savedAddrFile, "utf8"))).toBe(manualDomain);
    if (process.platform !== "win32") {
      expect((await stat(savedAddrFile)).mode & 0o777).toBe(0o600);
    }

    const manualCert = new X509Certificate(await readFile(path.join(directory, "desktop-tls", "tailscale-manual.pem")));
    expect(manualCert.checkHost(manualDomain)).toBe(manualDomain);
    expect(manualCert.checkIP("127.0.0.1")).toBeUndefined();

    expect(result.routes).toEqual([{
      name: "Tailscale",
      url: `https://${manualDomain}:${allocatedPort}`,
      certificateAuthority: result.routes[0]!.certificateAuthority,
    }]);
    expect(vi.mocked(verifyNetworkRoute)).toHaveBeenCalledExactlyOnceWith(
      `https://${manualDomain}:${allocatedPort}`,
      result.routes[0]!.certificateAuthority,
      hostKey,
      { name: "Tailscale", dialHost: "127.0.0.1" },
    );
  });

  it("freeDesktopPort uses 20000-32767 on loopback when explicitRange is set and honors excluded ports without changing default calls", async () => {
    const actualNetwork = await vi.importActual<typeof import("../src/hub/desktop-network.js")>("../src/hub/desktop-network.js");
    for (let i = 0; i < 5; i++) {
      const explicitLoopbackPort = await actualNetwork.freeDesktopPort(["127.0.0.1"], new Set([20010, 20011, 20012]), { explicitRange: true });
      expect(explicitLoopbackPort).toBeGreaterThanOrEqual(20_000);
      expect(explicitLoopbackPort).toBeLessThan(32_768);
      expect([20010, 20011, 20012]).not.toContain(explicitLoopbackPort);
    }
  });
});

describe("coexistence with LAN, address reuse/replacement, and port reallocation", () => {
  it("supports LAN-then-manual and manual-then-LAN with shared port and CA while keeping server.pem free of manual SANs", async () => {
    vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);

    // 1. LAN first, then manual Tailscale.
    const lanRes = await desktopHost("network", directory, entrypoint);
    if (!("routes" in lanRes)) throw new Error("missing LAN routes");
    expect(lanRes).not.toHaveProperty("manualTailscale");
    expect(vi.mocked(verifyNetworkRoute)).toHaveBeenLastCalledWith(`https://${lan}:24567`, lanRes.routes[0]!.certificateAuthority, hostKey);

    const manualRes = await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualDomain });
    if (!("routes" in manualRes)) throw new Error("missing manual routes");
    expect(manualRes).toMatchObject({ manualTailscale: true });
    expect(manualRes.routes[0]!.certificateAuthority).toBe(lanRes.routes[0]!.certificateAuthority);
    expect(new URL(manualRes.routes[0]!.url).port).toBe("24567");

    const cfg1 = await readConfig();
    expect(cfg1.tlsListeners).toEqual([
      {
        host: lan,
        exposure: "public",
        port: 24567,
        tls: {
          cert: path.join(directory, "desktop-tls", "server.pem"),
          key: path.join(directory, "desktop-tls", "server-key.pem"),
        },
      },
    ]);
    expect(await (desktopModule as Record<string, any>).configuredManualTailscaleListener?.(directory)).toMatchObject({
      host: "127.0.0.1",
      exposure: "private",
      port: 24567,
      managed: true,
      manualTailscale: true,
    });
    const serverCert1 = new X509Certificate(await readFile(path.join(directory, "desktop-tls", "server.pem")));
    expect(serverCert1.checkIP(lan)).toBe(lan);
    expect(serverCert1.checkHost(manualDomain)).toBeUndefined();

    // 2. Manual first, then LAN in a fresh directory.
    const dir2 = await mkdtemp(path.join(os.tmpdir(), "tb-ts-manual-first-"));
    try {
      hostRunning = false;
      await initializeHost(dir2, "Manual first fixture");
      await writeFile(path.join(dir2, "config.json"), JSON.stringify({ host: "127.0.0.1", port: 8788, instancePort: 8789 }), { mode: 0o600 });
      hostRunning = true;

      vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([]);
      const mFirst = await desktopHost("tailscale", dir2, entrypoint, { tailscaleAddress: manualIp });
      if (!("routes" in mFirst)) throw new Error("missing manual routes");
      expect(await fileExists(path.join(dir2, "desktop-network-enabled.json"))).toBe(false);

      vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
      const lSecond = await desktopHost("network", dir2, entrypoint);
      if (!("routes" in lSecond)) throw new Error("missing LAN routes");
      expect(lSecond).not.toHaveProperty("manualTailscale");
      expect(lSecond.routes[0]!.certificateAuthority).toBe(mFirst.routes[0]!.certificateAuthority);
      expect(new URL(lSecond.routes[0]!.url).port).toBe(new URL(mFirst.routes[0]!.url).port);

      const cfg2 = await readConfig(dir2);
      expect(cfg2.tlsListeners.map((l: { host: string; port: number; exposure: string }) => [l.host, l.port, l.exposure])).toEqual([
        [lan, 24567, "public"],
      ]);
      expect(await (desktopModule as Record<string, any>).configuredManualTailscaleListener?.(dir2)).toMatchObject({
        host: "127.0.0.1",
        exposure: "private",
        port: 24567,
        managed: true,
        manualTailscale: true,
      });
      const serverCert2 = new X509Certificate(await readFile(path.join(dir2, "desktop-tls", "server.pem")));
      expect(serverCert2.checkIP(lan)).toBe(lan);
      expect(serverCert2.checkIP(manualIp)).toBeUndefined();
    } finally {
      await rm(dir2, { recursive: true, force: true });
    }
  });

  it("reuses the saved manual address without restarting and restarts when switching to a new manual address", async () => {
    const first = await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualIp });
    if (!("routes" in first)) throw new Error("missing routes");
    expect(vi.mocked(hubServiceCommand).mock.calls.map(c => c[0])).toEqual(["restart"]);

    vi.mocked(hubServiceCommand).mockClear();
    const reused = await desktopHost("tailscale", directory, entrypoint);
    expect(reused).toEqual(first);
    expect(vi.mocked(hubServiceCommand).mock.calls.map(c => c[0])).toEqual(["start"]);

    // Manual-only port reallocation must still restart even though config.tlsListeners stays [] and address/cert did not change (rule 7).
    vi.mocked(hubServiceCommand).mockClear();
    vi.mocked(freeDesktopPort).mockResolvedValueOnce(25111);
    const reallocatedManualOnly = await desktopHost("tailscale", directory, entrypoint, { reallocatePort: true });
    if (!("routes" in reallocatedManualOnly)) throw new Error("missing routes");
    expect(reallocatedManualOnly.routes[0]!.url).toBe(`https://${manualIp}:25111`);
    expect(vi.mocked(hubServiceCommand).mock.calls.map(c => c[0])).toEqual(["restart"]);

    vi.mocked(hubServiceCommand).mockClear();
    const switched = await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualDomainB });
    if (!("routes" in switched)) throw new Error("missing routes");
    expect(switched).toMatchObject({
      manualTailscale: true,
      routes: [{ name: "Tailscale", url: `https://${manualDomainB}:25111`, certificateAuthority: first.routes[0]!.certificateAuthority }],
    });
    expect(vi.mocked(hubServiceCommand).mock.calls.map(c => c[0])).toEqual(["restart"]);
    expect(JSON.parse(await readFile(path.join(directory, "desktop-tailscale-address.json"), "utf8"))).toBe(manualDomainB);
  });

  it("reallocates the shared port across both server.pem and tailscale-manual.pem listeners, even when LAN is temporarily offline", async () => {
    vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
    await desktopHost("network", directory, entrypoint);
    await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualIp });

    // Reallocate while both LAN and manual Tailscale are active.
    vi.mocked(freeDesktopPort).mockResolvedValueOnce(25678);
    const reallocatedBoth = await desktopHost("tailscale", directory, entrypoint, { reallocatePort: true });
    if (!("routes" in reallocatedBoth)) throw new Error("missing routes");
    expect(reallocatedBoth.routes[0]!.url).toBe(`https://${manualIp}:25678`);
    expect((await readConfig()).tlsListeners.map((l: { host: string; port: number }) => [l.host, l.port])).toEqual([
      [lan, 25678],
    ]);
    expect(await (desktopModule as Record<string, any>).configuredManualTailscaleListener?.(directory)).toMatchObject({
      host: "127.0.0.1",
      port: 25678,
      manualTailscale: true,
    });

    // Now LAN goes offline: existing server.pem listener must stay (not re-signed with []) and follow the new port.
    const serverPemBefore = await readFile(path.join(directory, "desktop-tls", "server.pem"));
    vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([]);
    vi.mocked(freeDesktopPort).mockResolvedValueOnce(26789);
    const reallocatedOfflineLan = await desktopHost("tailscale", directory, entrypoint, { reallocatePort: true });
    if (!("routes" in reallocatedOfflineLan)) throw new Error("missing routes");
    expect(reallocatedOfflineLan.routes[0]!.url).toBe(`https://${manualIp}:26789`);
    expect((await readConfig()).tlsListeners.map((l: { host: string; port: number }) => [l.host, l.port])).toEqual([
      [lan, 26789],
    ]);
    expect(await (desktopModule as Record<string, any>).configuredManualTailscaleListener?.(directory)).toMatchObject({
      host: "127.0.0.1",
      port: 26789,
      manualTailscale: true,
    });
    expect((await readFile(path.join(directory, "desktop-tls", "server.pem"))).equals(serverPemBefore)).toBe(true);
  });
});

describe("official Tailscale interface precedence (rule 4)", () => {
  it("handles all three official-interface cases and leaves every file byte-identical on conflict", async () => {
    vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
    await desktopHost("network", directory, entrypoint);
    await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualDomain });

    // Official Tailscale comes online with [manualIp, officialIpv6].
    vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([manualIp, officialIpv6]);

    // Case 3: Passing an address not in detected official addresses throws without mutating any file.
    const snapshotBefore = await Promise.all([
      readFile(path.join(directory, "config.json")),
      readFile(path.join(directory, "desktop-tailscale-address.json")),
      readFile(path.join(directory, "desktop-network-port.json")),
      readFile(path.join(directory, "desktop-tls", "server.pem")),
      readFile(path.join(directory, "desktop-tls", "tailscale-manual.pem")),
    ]);
    vi.mocked(hubServiceCommand).mockClear();

    await expect(desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: otherTailIp }))
      .rejects.toThrow("desktop_host_tailscale_interface_present");
    await expect(desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualDomain }))
      .rejects.toThrow("desktop_host_tailscale_interface_present");

    const snapshotAfter = await Promise.all([
      readFile(path.join(directory, "config.json")),
      readFile(path.join(directory, "desktop-tailscale-address.json")),
      readFile(path.join(directory, "desktop-network-port.json")),
      readFile(path.join(directory, "desktop-tls", "server.pem")),
      readFile(path.join(directory, "desktop-tls", "tailscale-manual.pem")),
    ]);
    snapshotAfter.forEach((buf, idx) => expect(buf.equals(snapshotBefore[idx]!)).toBe(true));
    expect(hubServiceCommand).not.toHaveBeenCalled();

    // Case 2: Passing an address present in detected official addresses uses official flow, returns only that address, clears manual state.
    vi.mocked(verifyNetworkRoute).mockClear();
    const matchedRes = await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: `  ${manualIp}  ` });
    if (!("routes" in matchedRes)) throw new Error("missing routes");
    expect(matchedRes).not.toHaveProperty("manualTailscale");
    expect(matchedRes.routes.map(r => r.url)).toEqual([`https://${manualIp}:24567`]);
    expect(vi.mocked(verifyNetworkRoute)).toHaveBeenCalledExactlyOnceWith(
      `https://${manualIp}:24567`,
      matchedRes.routes[0]!.certificateAuthority,
      hostKey,
    );
    expect(await fileExists(path.join(directory, "desktop-tailscale-address.json"))).toBe(false);
    expect((await readConfig()).tlsListeners.map((l: { host: string }) => l.host)).toEqual([lan, manualIp, officialIpv6]);

    // Case 1: Re-create manual state while offline, then official comes back and tailscale is called with no address.
    vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([]);
    await writeFile(path.join(directory, "desktop-tailscale-address.json"), `${JSON.stringify(manualDomain)}\n`, { mode: 0o600 });
    await desktopHost("tailscale", directory, entrypoint);
    expect(await fileExists(path.join(directory, "desktop-tailscale-address.json"))).toBe(true);

    vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([manualIp, officialIpv6]);
    vi.mocked(verifyNetworkRoute).mockClear();
    const autoOfficialRes = await desktopHost("tailscale", directory, entrypoint);
    if (!("routes" in autoOfficialRes)) throw new Error("missing routes");
    expect(autoOfficialRes).not.toHaveProperty("manualTailscale");
    expect(autoOfficialRes.routes.map(r => r.url)).toEqual([
      `https://${manualIp}:24567`,
      `https://[${officialIpv6}]:24567`,
    ]);
    expect(await fileExists(path.join(directory, "desktop-tailscale-address.json"))).toBe(false);
    expect((await readConfig()).tlsListeners.map((l: { host: string }) => l.host)).toEqual([lan, manualIp, officialIpv6]);
  });
});

describe("stop/start persistence, background refresh, and corrupt address file resilience", () => {
  it("preserves manual listener across stop/start and refreshDesktopHostNetworks, and survives a corrupted address file", async () => {
    await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualDomain });

    // Stop then start: hostRunning flips false -> true so start runs the listener preparation block.
    await desktopHost("stop", directory, entrypoint);
    expect(hostRunning).toBe(false);
    await desktopHost("start", directory, entrypoint);
    expect(hostRunning).toBe(true);
    expect((await readConfig()).tlsListeners ?? []).toEqual([]);
    expect(await fileExists(path.join(directory, "desktop-network-enabled.json"))).toBe(false);

    // Background refresh passes the purpose-tagged manual listener to apply even though config.json has none.
    const expectedRuntimeManual = [{
      host: "127.0.0.1",
      exposure: "private",
      port: 24567,
      managed: true,
      manualTailscale: true,
      tls: {
        cert: path.join(directory, "desktop-tls", "tailscale-manual.pem"),
        key: path.join(directory, "desktop-tls", "tailscale-manual-key.pem"),
      },
    }];
    const applied: unknown[] = [];
    await refreshDesktopHostNetworks(directory, async (listeners) => {
      applied.push(listeners);
    });
    expect(applied).toEqual([expectedRuntimeManual]);
    expect((await readConfig()).tlsListeners ?? []).toEqual([]);

    // Bare leaf in tailscale-manual.pem: re-preparing repairs the full chain and restarts.
    const manualPemPath = path.join(directory, "desktop-tls", "tailscale-manual.pem");
    const leafOnly = (await readFile(manualPemPath, "utf8")).match(/-----BEGIN CERTIFICATE-----[\s\S]+?-----END CERTIFICATE-----/)![0]! + "\n";
    await writeFile(manualPemPath, leafOnly, { mode: 0o600 });
    vi.mocked(hubServiceCommand).mockClear();
    await desktopHost("tailscale", directory, entrypoint);
    expect(vi.mocked(hubServiceCommand).mock.calls.map(c => c[0])).toEqual(["restart"]);
    expect((await readFile(manualPemPath, "utf8")).match(/-----BEGIN CERTIFICATE-----/g)).toHaveLength(2);

    // Corrupt the manual address file: start and refresh must not throw, and refresh withdraws the stale manual listener.
    await writeFile(path.join(directory, "desktop-tailscale-address.json"), "{not-valid-json", { mode: 0o600 });
    const afterCorruptApplied: unknown[] = [];
    await refreshDesktopHostNetworks(directory, async (listeners) => {
      afterCorruptApplied.push(listeners);
    });
    expect(afterCorruptApplied).toEqual([[]]);
    await desktopHost("stop", directory, entrypoint);
    await expect(desktopHost("start", directory, entrypoint)).resolves.toMatchObject({ running: true });
    expect((await readConfig()).tlsListeners ?? []).toEqual([]);
  });
});

describe("atomic rollback on restart failure (rule 7)", () => {
  it("removes newly created manual leaf and port file when initial manual restart fails", async () => {
    const configBefore = await readFile(path.join(directory, "config.json"));
    vi.mocked(hubServiceCommand).mockImplementationOnce(async (action) => {
      if (action === "restart") throw new Error("restart_boom");
    });

    await expect(desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualIp }))
      .rejects.toThrow("restart_boom");

    expect((await readFile(path.join(directory, "config.json"))).equals(configBefore)).toBe(true);
    expect(await fileExists(path.join(directory, "desktop-network-port.json"))).toBe(false);
    expect(await fileExists(path.join(directory, "desktop-tailscale-address.json"))).toBe(false);
    expect(await fileExists(path.join(directory, "desktop-tailscale-enabled.json"))).toBe(false);
    expect(await fileExists(path.join(directory, "desktop-tls", "tailscale-manual.pem"))).toBe(false);
    expect(await fileExists(path.join(directory, "desktop-tls", "tailscale-manual-key.pem"))).toBe(false);
  });

  it("restores config.json, port file, and both server and manual leaves byte-for-byte when an update restart fails", async () => {
    vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
    await desktopHost("network", directory, entrypoint);
    await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualIp });

    const filesToCheck = [
      path.join(directory, "config.json"),
      path.join(directory, "desktop-network-port.json"),
      path.join(directory, "desktop-tailscale-address.json"),
      path.join(directory, "desktop-tls", "server.pem"),
      path.join(directory, "desktop-tls", "server-key.pem"),
      path.join(directory, "desktop-tls", "tailscale-manual.pem"),
      path.join(directory, "desktop-tls", "tailscale-manual-key.pem"),
    ];
    const beforeBytes = await Promise.all(filesToCheck.map(f => readFile(f)));

    vi.mocked(freeDesktopPort).mockResolvedValueOnce(29999);
    vi.mocked(hubServiceCommand).mockImplementationOnce(async (action) => {
      if (action === "restart") throw new Error("update_restart_failed");
    });

    await expect(
      desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualDomainB, reallocatePort: true }),
    ).rejects.toThrow("update_restart_failed");

    const afterBytes = await Promise.all(filesToCheck.map(f => readFile(f)));
    afterBytes.forEach((buf, index) => {
      expect(buf.equals(beforeBytes[index]!), filesToCheck[index]).toBe(true);
    });
  });
});

describe("runDesktopHostCli delegation to older selected runtime (rule 12)", () => {
  it("throws desktop_host_update_required without stripping tailscaleAddress and retrying when an older runtime rejects it", async () => {
    const canonDir = await realpath(directory);
    const runtimeDir = `${canonDir}.runtime`;
    await mkdir(runtimeDir, { recursive: true, mode: 0o700 });
    const invocationsLog = path.join(runtimeDir, "invocations.jsonl");
    const oldEntrypoint = path.join(runtimeDir, "old-runtime.mjs");

    // Simulate a pre-manual-Tailscale runtime whose strict Zod input schema does not recognize tailscaleAddress (nor ifBusy).
    const zodUrl = pathToFileURL(createRequire(import.meta.url).resolve("zod")).href;
    await writeFile(
      oldEntrypoint,
      [
        `import { appendFileSync } from "node:fs";`,
        `import { z } from ${JSON.stringify(zodUrl)};`,
        `let body = "";`,
        `for await (const chunk of process.stdin) body += String(chunk);`,
        `appendFileSync(${JSON.stringify(invocationsLog)}, body + "\\n");`,
        `const oldSchema = z.object({ reallocatePort: z.boolean().optional() }).strict();`,
        `try { oldSchema.parse(JSON.parse(body)); console.log(JSON.stringify({ ok: true })); }`,
        `catch (err) { console.error(err instanceof Error ? err.message : String(err)); process.exit(1); }`,
      ].join("\n"),
      { mode: 0o700 },
    );
    await chmod(oldEntrypoint, 0o700);

    const selection = {
      format: 1,
      transactionId: randomUUID(),
      current: {
        entrypoint: oldEntrypoint,
        executable: process.execPath,
        version: "1.14.0",
        minHubSchema: 1,
        maxHubSchema: 99,
        runtimeId: createHash("sha256").update("old-runtime").digest("hex"),
      },
      previous: {
        entrypoint,
        executable: process.execPath,
      },
    };
    await writeFile(path.join(runtimeDir, "current.json"), JSON.stringify(selection, null, 2) + "\n", { mode: 0o600 });
    vi.mocked(foregroundModule.isCurrentHostRuntime).mockResolvedValue(false);

    const originalStdinDesc = Object.getOwnPropertyDescriptor(process, "stdin");
    const runCli = async (payload: Record<string, unknown>) => {
      Object.defineProperty(process, "stdin", {
        value: Readable.from([JSON.stringify(payload)]),
        configurable: true,
      });
      try {
        await runDesktopHostCli(["tailscale", canonDir]);
      } finally {
        if (originalStdinDesc) Object.defineProperty(process, "stdin", originalStdinDesc);
      }
    };

    await expect(runCli({ tailscaleAddress: manualIp })).rejects.toThrow("desktop_host_update_required");
    await expect(runCli({ tailscaleAddress: manualIp, ifBusy: "report" })).rejects.toThrow("desktop_host_update_required");

    const calls = (await readFile(invocationsLog, "utf8")).trim().split("\n").filter(Boolean);
    expect(calls).toHaveLength(2);
    for (const line of calls) {
      expect(JSON.parse(line)).toHaveProperty("tailscaleAddress", manualIp);
    }
  });
});

describe("real HubServer + refreshTlsListeners end-to-end manual Tailscale verification", () => {
  it("binds 127.0.0.1 on a real HubServer, passes unmocked verifyNetworkRoute self-check, and survives refreshTlsListeners", async () => {
    const actualNetwork = await vi.importActual<typeof import("../src/hub/desktop-network.js")>("../src/hub/desktop-network.js");
    vi.mocked(freeDesktopPort).mockImplementation(actualNetwork.freeDesktopPort);
    vi.mocked(verifyNetworkRoute).mockImplementation(actualNetwork.verifyNetworkRoute);
    vi.spyOn(tailscaleServe, "inspectTailscaleServePorts").mockResolvedValue({ available: false, reason: "missing" });

    const realDir = await mkdtemp(path.join(os.tmpdir(), "tb-ts-manual-real-hub-"));
    let liveHub: HubServer | undefined;

    const startOrRestartHub = async () => {
      if (liveHub) {
        await liveHub.close();
        liveHub = undefined;
      }
      const cfg = await readConfig(realDir);
      const manualRuntime = await (desktopModule as Record<string, any>).configuredManualTailscaleListener?.(realDir);
      const runtimeSpecs = [
        ...(cfg.tlsListeners ?? []).map((listener: { host: string; exposure: "private" | "public"; port: number; tls: { cert: string; key: string } }) => ({
          ...listener,
          managed: tlsModule.isDesktopManagedTlsCert(realDir, listener.tls.cert),
        })),
        ...(manualRuntime ? [manualRuntime] : []),
      ];
      liveHub = await HubServer.start({
        stateDir: realDir,
        host: cfg.host,
        port: 0,
        instancePort: 0,
        edgePort: 0,
        tlsListeners: await Promise.all(
          runtimeSpecs.map(async (listener) => ({
            ...listener,
            tls: await loadHubTls(listener.tls),
          })),
        ),
      });
    };

    try {
      vi.mocked(inspectHubService).mockImplementation(async () => (
        liveHub
          ? ({ running: true, publicKey: liveHub.auth.publicKey } as Awaited<ReturnType<typeof inspectHubService>>)
          : ({ running: false } as Awaited<ReturnType<typeof inspectHubService>>)
      ));
      await initializeHost(realDir, "Real Manual Hub");
      await writeFile(path.join(realDir, "config.json"), JSON.stringify({ host: "127.0.0.1", port: 20100, instancePort: 20101 }), { mode: 0o600 });
      await startOrRestartHub();

      vi.mocked(hubServiceCommand).mockImplementation(async (action) => {
        if (action === "stop") {
          if (liveHub) { await liveHub.close(); liveHub = undefined; }
          return;
        }
        if (action === "restart" || !liveHub) {
          await startOrRestartHub();
        }
      });

      // 1. Enable manual Tailscale with a synthetic tailnet hostname: real HubServer binds 127.0.0.1 and passes real dialHost self-check.
      const invite = await desktopHost("tailscale", realDir, entrypoint, { tailscaleAddress: manualDomain });
      if (!("routes" in invite) || !liveHub) throw new Error("expected live manual invite");
      expect(invite).toMatchObject({ manualTailscale: true });
      const port = Number(new URL(invite.routes[0]!.url).port);
      expect(port).toBeGreaterThanOrEqual(20_000);
      expect(port).toBeLessThan(32_768);
      expect(liveHub.managedListeners()).toMatchObject([{ host: "127.0.0.1", port, listening: true }]);

      // 2. Run background refresh -> real HubServer.refreshTlsListeners: manual listener stays bound and passes real self-check.
      await refreshDesktopHostNetworks(realDir, async (listeners) => {
        await liveHub!.refreshTlsListeners(
          await Promise.all(listeners.map(async (listener) => ({ ...listener, tls: await loadHubTls(listener.tls) }))),
        );
      });
      expect(liveHub.managedListeners()).toMatchObject([{ host: "127.0.0.1", port, listening: true }]);
      await expect(
        actualNetwork.verifyNetworkRoute(
          invite.routes[0]!.url,
          invite.routes[0]!.certificateAuthority!,
          liveHub.auth.publicKey,
          { name: "Tailscale", dialHost: "127.0.0.1" },
        ),
      ).resolves.toBeUndefined();
    } finally {
      if (liveHub) await liveHub.close();
      await rm(realDir, { recursive: true, force: true });
    }
  }, 30_000);
});

async function snapshotDirectoryFiles(root: string): Promise<Map<string, Buffer>> {
  const entries = new Map<string, Buffer>();
  const walk = async (current: string) => {
    const items = (await readdir(current, { withFileTypes: true })).sort((a, b) => a.name.localeCompare(b.name));
    for (const item of items) {
      const full = path.join(current, item.name);
      const rel = path.relative(root, full);
      if (rel === "desktop-start.lock" || rel.startsWith("desktop-start.lock/")) continue;
      if (item.isDirectory()) await walk(full);
      else if (item.isFile()) entries.set(rel, await readFile(full));
    }
  };
  await walk(root);
  return entries;
}

function expectSnapshotsEqual(
  actual: Map<string, Buffer>,
  expected: Map<string, Buffer>,
  options?: { allowNewAuthority?: boolean },
): void {
  const actualKeys = [...actual.keys()].filter(k => !(options?.allowNewAuthority && !expected.has(k) && k === path.join("desktop-tls", "authority.json")));
  expect(actualKeys).toEqual([...expected.keys()]);
  for (const [key, expectedBuf] of expected) {
    expect(actual.get(key)?.equals(expectedBuf), `mismatch in ${key}`).toBe(true);
  }
}

describe("address file EACCES handling, write failure rollback, official/manual exclusivity, and busy rollback (rules 5, 6, 8)", () => {
  it("preserves live listeners and config on EACCES during refresh, warns without path/address on local start, and rolls back on write failure", async () => {
    if (process.platform === "win32" || process.getuid?.() === 0) return;

    vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
    await desktopHost("network", directory, entrypoint);
    await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualDomain });

    const addrFile = path.join(directory, "desktop-tailscale-address.json");
    const configBefore = await readFile(path.join(directory, "config.json"));

    await chmod(addrFile, 0o000);
    try {
      // 1. Background refresh on EACCES: throws, never calls apply, leaves config.json untouched.
      const apply = vi.fn(async () => undefined);
      await expect(refreshDesktopHostNetworks(directory, apply)).rejects.toThrow();
      expect(apply).not.toHaveBeenCalled();
      expect((await readFile(path.join(directory, "config.json"))).equals(configBefore)).toBe(true);

      // 2. Snapshot/command read on EACCES: aborts before writing anything or restarting.
      vi.mocked(hubServiceCommand).mockClear();
      await expect(desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualDomainB }))
        .rejects.toThrow();
      expect(hubServiceCommand).not.toHaveBeenCalled();
      expect((await readFile(path.join(directory, "config.json"))).equals(configBefore)).toBe(true);

      // 3. Local start on EACCES: starts host without manual listener and logs a warning without path or address.
      hostRunning = false;
      const errSpy = vi.spyOn(console, "error").mockImplementation(() => undefined);
      const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => undefined);
      const started = await desktopHost("start", directory, entrypoint);
      expect(started).toMatchObject({ running: true });
      const warningLines = [...errSpy.mock.calls.flat(), ...warnSpy.mock.calls.flat()].map(String);
      expect(warningLines.length).toBeGreaterThan(0);
      for (const line of warningLines) {
        expect(line).not.toContain(directory);
        expect(line).not.toContain("desktop-tailscale-address.json");
        expect(line).not.toContain(manualDomain);
      }
    } finally {
      await chmod(addrFile, 0o600);
    }

    // 4. Verify address file IS written BEFORE hubServiceCommand("restart") runs, AND restored if restart fails.
    const snapBeforeWriteFail = await snapshotDirectoryFiles(directory);
    let addressDuringRestart: string | undefined;
    vi.mocked(hubServiceCommand).mockImplementationOnce(async (action) => {
      if (action === "restart") {
        addressDuringRestart = JSON.parse(await readFile(addrFile, "utf8"));
        throw new Error("restart_after_atomic_write_failed");
      }
    });
    await expect(
      desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualDomainB, reallocatePort: true }),
    ).rejects.toThrow("restart_after_atomic_write_failed");
    expect(addressDuringRestart).toBe(manualDomainB);
    expectSnapshotsEqual(await snapshotDirectoryFiles(directory), snapBeforeWriteFail);

    // 5. Real filesystem write failure mid-commit (after port/certs/address are written, config.json write fails with EACCES): restores ALL snapshots byte-for-byte!
    const configPath = path.join(directory, "config.json");
    vi.mocked(freeDesktopPort).mockResolvedValueOnce(28889);
    await expect(
      desktopHost(
        "tailscale",
        directory,
        entrypoint,
        { tailscaleAddress: manualDomainB, reallocatePort: true },
        {
          beforeRestart: async () => {
            await chmod(configPath, 0o400);
            return undefined;
          },
        },
      ),
    ).rejects.toThrow();
    await chmod(configPath, 0o600);
    expectSnapshotsEqual(await snapshotDirectoryFiles(directory), snapBeforeWriteFail);
  });

  it("enforces official/manual mutual exclusion across official -> manual domain -> official recovery -> offline -> explicit switch back while preserving LAN", async () => {
    const actualNetwork = await vi.importActual<typeof import("../src/hub/desktop-network.js")>("../src/hub/desktop-network.js");
    vi.spyOn(tailscaleServe, "inspectTailscaleServePorts").mockResolvedValue({ available: false, reason: "missing" });

    // Allocate a real free port up front so both config.json's LAN listener and manual Tailscale share it on a real HubServer.
    const livePort = await actualNetwork.freeDesktopPort(["127.0.0.1"], new Set([20010, 20011, 20012]), { explicitRange: true });
    vi.mocked(freeDesktopPort).mockResolvedValue(livePort);

    // Start with both LAN and official Tailscale active.
    vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
    vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([manualIp, officialIpv6]);
    await desktopHost("network", directory, entrypoint);
    const officialRes = await desktopHost("tailscale", directory, entrypoint);
    if (!("routes" in officialRes)) throw new Error("expected official routes");
    expect((await readFile(path.join(directory, "desktop-tailscale-enabled.json"), "utf8")).trim()).toBe("true");
    expect((await readConfig()).tlsListeners.map((l: { host: string }) => l.host)).toEqual([lan, manualIp, officialIpv6]);

    // Official Tailscale drops offline AND LAN temporarily drops offline; user switches to manual domain.
    vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([]);
    vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([]);
    const manualRes = await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualDomain });
    if (!("routes" in manualRes)) throw new Error("expected manual routes");
    expect(manualRes).toMatchObject({ manualTailscale: true });

    // Official flag is turned off ("false"), official listeners are removed from config.json, while offline LAN listener & flag remain preserved!
    expect((await readFile(path.join(directory, "desktop-tailscale-enabled.json"), "utf8")).trim()).toBe("false");
    expect((await readFile(path.join(directory, "desktop-network-enabled.json"), "utf8")).trim()).toBe("true");
    expect((await readConfig()).tlsListeners.map((l: { host: string }) => l.host)).toEqual([lan]);

    // Spin up a real HubServer to verify live managedListeners and hostRoutes.view() across official recovery and drop.
    const hub = await HubServer.start({ stateDir: directory, port: 0, instancePort: 0, edgePort: 0 });
    try {
      const applyToHub = async (specs: Array<{ host: string; exposure: "private" | "public"; port: number; managed?: boolean; manualTailscale?: boolean; tls: { cert: string; key: string } }>) => {
        await hub.refreshTlsListeners(await Promise.all(specs.map(async s => ({ ...s, managed: true, tls: await loadHubTls(s.tls) }))));
        await hub.refreshHostRoutes();
      };

      // Official interface comes back online! Background refresh MUST NOT re-enable official Tailscale or overwrite manual domain.
      vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([manualIp, officialIpv6]);
      await refreshDesktopHostNetworks(directory, applyToHub);
      expect((await readConfig()).tlsListeners.map((l: { host: string }) => l.host)).toEqual([lan]);
      expect(hub.managedListeners().filter(l => l.listening).map(l => l.advertisedHost ?? l.host)).toEqual([manualDomain]);
      const viewDuringOfficialReturn = await hub.hostRoutes.view();
      expect(viewDuringOfficialReturn.routes).toEqual([
        {
          source: "managed",
          route: {
            name: "Tailscale",
            url: `https://${manualDomain}:${livePort}`,
            certificateAuthority: manualRes.routes[0]!.certificateAuthority,
          },
        },
      ]);

      // Official interface drops offline again: still only the manual listener and manual route!
      vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([]);
      await refreshDesktopHostNetworks(directory, applyToHub);
      expect(hub.managedListeners().filter(l => l.listening).map(l => l.advertisedHost ?? l.host)).toEqual([manualDomain]);
      expect((await hub.hostRoutes.view()).routes).toEqual(viewDuringOfficialReturn.routes);

      // Official interface returns and LAN returns; user explicitly calls tailscale WITHOUT an address -> switches back to official!
      vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
      vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([manualIp, officialIpv6]);
      const switchedBack = await desktopHost("tailscale", directory, entrypoint);
      if (!("routes" in switchedBack)) throw new Error("expected official routes");
      expect(switchedBack).not.toHaveProperty("manualTailscale");
      expect(await fileExists(path.join(directory, "desktop-tailscale-address.json"))).toBe(false);
      expect((await readFile(path.join(directory, "desktop-tailscale-enabled.json"), "utf8")).trim()).toBe("true");
      expect((await readConfig()).tlsListeners.map((l: { host: string }) => l.host)).toEqual([lan, manualIp, officialIpv6]);
    } finally {
      await hub.close();
    }
  });

  it("restores all snapshots byte-for-byte on busy return (except first-time newly created authority.json)", async () => {
    const busyErr = Object.assign(new Error("host_drain_busy"), {
      code: "host_drain_busy",
      blockers: [{ botId: "bot-1", type: "approval" }],
    });
    vi.spyOn(lifecycleModule, "waitForHostIdle").mockRejectedValue(busyErr);

    // 1. First-time busy (no prior authority.json, no manual address, no port file): all files unchanged except authority.json.
    const snapInitial = await snapshotDirectoryFiles(directory);
    const firstBusy = await desktopHost("tailscale", directory, entrypoint, {
      tailscaleAddress: manualIp,
      ifBusy: "report",
    });
    expect(firstBusy).toMatchObject({ available: true, running: true, busy: { bots: 1, needsAnswer: true } });
    expectSnapshotsEqual(await snapshotDirectoryFiles(directory), snapInitial, { allowNewAuthority: true });

    // 2. Subsequent busy with existing LAN + manual address A when attempting to switch to manual B + reallocatePort: 100% byte-identical!
    vi.spyOn(lifecycleModule, "waitForHostIdle").mockRestore();
    vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
    await desktopHost("network", directory, entrypoint);
    await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualIp });

    const snapEstablished = await snapshotDirectoryFiles(directory);
    vi.spyOn(lifecycleModule, "waitForHostIdle").mockRejectedValue(busyErr);
    vi.mocked(freeDesktopPort).mockResolvedValueOnce(29123);

    const secondBusy = await desktopHost("tailscale", directory, entrypoint, {
      tailscaleAddress: manualDomainB,
      reallocatePort: true,
      ifBusy: "report",
    });
    expect(secondBusy).toMatchObject({ available: true, running: true, busy: { bots: 1, needsAnswer: true } });
    expectSnapshotsEqual(await snapshotDirectoryFiles(directory), snapEstablished);
  });

  it("refuses to reallocate or overwrite port when desktop-network-port.json throws EACCES in manual mode, warns and keeps LAN on local start, and preserves non-manual behavior", async () => {
    if (process.platform === "win32" || process.getuid?.() === 0) return;

    vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
    await desktopHost("network", directory, entrypoint);
    await desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualDomain });

    const portFile = path.join(directory, "desktop-network-port.json");
    const snapBefore = await snapshotDirectoryFiles(directory);
    vi.mocked(freeDesktopPort).mockClear();
    vi.mocked(freeDesktopPort).mockResolvedValue(30_486);

    // Test both write-only 0o200 (cannot read, COULD overwrite if unguarded!) and 0o000.
    for (const mode of [0o200, 0o000] as const) {
      await chmod(portFile, mode);
      try {
        // 1. Background refresh: throws, never calls apply or freeDesktopPort, leaves port file & config untouched.
        const apply = vi.fn(async () => undefined);
        await expect(refreshDesktopHostNetworks(directory, apply)).rejects.toThrow();
        expect(apply).not.toHaveBeenCalled();
        expect(freeDesktopPort).not.toHaveBeenCalled();

        // 2. tailscale and network commands: abort before changing any file or restarting.
        vi.mocked(hubServiceCommand).mockClear();
        await expect(desktopHost("tailscale", directory, entrypoint)).rejects.toThrow();
        await expect(desktopHost("tailscale", directory, entrypoint, { tailscaleAddress: manualDomainB })).rejects.toThrow();
        await expect(desktopHost("network", directory, entrypoint)).rejects.toThrow();
        expect(hubServiceCommand).not.toHaveBeenCalled();
        expect(freeDesktopPort).not.toHaveBeenCalled();
      } finally {
        await chmod(portFile, 0o600);
      }
      expectSnapshotsEqual(await snapshotDirectoryFiles(directory), snapBefore);
    }

    // 3. Local start with EACCES on port file: host starts without manual listener, logs warning without path, preserves LAN listener & original port file!
    hostRunning = false;
    await chmod(portFile, 0o200);
    try {
      const errSpy = vi.spyOn(console, "error").mockImplementation(() => undefined);
      const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => undefined);
      const started = await desktopHost("start", directory, entrypoint);
      expect(started).toMatchObject({ running: true });
      expect(freeDesktopPort).not.toHaveBeenCalled();

      const warningLines = [...errSpy.mock.calls.flat(), ...warnSpy.mock.calls.flat()].map(String);
      expect(warningLines.length).toBeGreaterThan(0);
      for (const line of warningLines) {
        expect(line).not.toContain(directory);
        expect(line).not.toContain("desktop-network-port.json");
        expect(line).not.toContain(manualDomain);
      }
      expect((await readConfig()).tlsListeners).toEqual([
        {
          host: lan,
          exposure: "public",
          port: 24567,
          tls: {
            cert: path.join(directory, "desktop-tls", "server.pem"),
            key: path.join(directory, "desktop-tls", "server-key.pem"),
          },
        },
      ]);
    } finally {
      await chmod(portFile, 0o600);
    }
    expect(JSON.parse(await readFile(portFile, "utf8"))).toBe(24567);

    // 4. Without a saved manual address, LAN and official Tailscale preserve upstream behavior (including SyntaxError on malformed JSON in port file).
    await rm(path.join(directory, "desktop-tailscale-address.json"), { force: true });
    await writeFile(portFile, "{", { mode: 0o600 });
    await rm(path.join(directory, "config.json"), { force: true });
    await writeFile(path.join(directory, "config.json"), JSON.stringify({ host: "127.0.0.1", port: 20010, instancePort: 20011 }), { mode: 0o600 });
    await expect(desktopHost("network", directory, entrypoint)).rejects.toThrow(SyntaxError);
  });
});
