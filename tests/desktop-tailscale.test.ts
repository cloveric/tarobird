import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { X509Certificate } from "node:crypto";
import os from "node:os";
import path from "node:path";
import { parseManualTailscaleAddress } from "../src/client-protocol/network-candidates.js";
import * as tlsModule from "../src/hub/desktop-tls.js";
import { initializeHost } from "../src/host-cli/setup.js";
import { desktopHost, refreshDesktopHostNetworks } from "../src/hub/desktop.js";
import { freeDesktopPort, verifyNetworkRoute } from "../src/hub/desktop-network.js";
import { hubServiceCommand, inspectHubService } from "../src/hub/service.js";
import { connectionRoutes } from "../client/src/connection-routes.js";
import { repairRoutes } from "../client/src/RepairHostRoute.js";
import { parsePairingLink, pairingLink } from "../client/src/pairing-link.js";

vi.mock("../src/hub/service.js", async original => ({ ...await original<typeof import("../src/hub/service.js")>(), hubServiceCommand: vi.fn(), inspectHubService: vi.fn() }));
// These route/certificate fixtures use unassigned Tailscale addresses. Actual
// socket allocation and HTTPS reachability are covered by desktop-host.test.ts.
vi.mock("../src/hub/desktop-network.js", () => ({ freeDesktopPort: vi.fn(), verifyNetworkRoute: vi.fn() }));
let directory: string;
const lan = "192.168.10.20", tail = ["100", "101", "102", "103"].join("."), ipv6 = "fd7a:115c:a1e0::1234";
const key = `MCowBQYDK2VwAyEA${"h".repeat(44)}`;
const config = async () => JSON.parse(await readFile(path.join(directory, "config.json"), "utf8"));
beforeEach(async () => {
  directory = await mkdtemp(path.join(os.tmpdir(), "tb-tailscale-"));
  vi.mocked(inspectHubService).mockResolvedValue({ running: false });
  await initializeHost(directory, "Tailscale fixture");
  await writeFile(path.join(directory, "config.json"), JSON.stringify({ host: "127.0.0.1", port: 8788, instancePort: 8789 }));
  vi.mocked(inspectHubService).mockResolvedValue({ running: true, publicKey: key } as Awaited<ReturnType<typeof inspectHubService>>);
  vi.mocked(hubServiceCommand).mockResolvedValue(undefined);
  vi.mocked(freeDesktopPort).mockResolvedValue(49123);
  vi.mocked(verifyNetworkRoute).mockResolvedValue(undefined);
});
afterEach(async () => { vi.restoreAllMocks(); vi.clearAllMocks(); await rm(directory, { recursive: true, force: true }); });

it("discovers only assigned Tailscale-range addresses, deduplicated and IPv4 first", () => {
  const address = (address: string, family: "IPv4" | "IPv6" = "IPv4", internal = false) => ({ address, family, internal, netmask: "", mac: "", cidr: null });
  const interfaces = { utun: [address(ipv6, "IPv6"), address(tail), address(tail), address(["100", "63", "255", "255"].join(".")), address(["100", "128", "0", "1"].join(".")), address("100.64.0.1", "IPv4", true)], en0: [address(lan), address("203.0.113.1"), address("fd00::1", "IPv6")], otherVpn: [address(["100", "70", "0", "1"].join("."))] };
  expect(tlsModule.desktopTailscaleAddresses(interfaces)).toEqual([tail, ipv6]);
  expect(tlsModule.desktopTailscaleAddresses({ tailscale0: [address(tail)] })).toEqual([tail]);
});

it("creates a private Tailscale HTTPS invite and carries its trust through scan and LAN repair", async () => {
  vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([tail, ipv6]);
  vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
  const result = await desktopHost("tailscale", directory, "unused");
  if (!("routes" in result)) throw Error("missing routes");
  expect(result.routes.map(r => r.url)).toEqual([`https://${tail}:${new URL(result.routes[0]!.url).port}`, `https://[${ipv6}]:${new URL(result.routes[0]!.url).port}`]);
  expect((await config()).tlsListeners.map((l: { host: string; exposure: string }) => [l.host, l.exposure])).toEqual([[tail, "private"], [ipv6, "private"]]);
  const cert = new X509Certificate(await readFile(path.join(directory, "desktop-tls/server.pem")));
  expect(cert.checkIP(tail)).toBe(tail); expect(cert.checkIP(ipv6)).toBe(ipv6);
  const payload = parsePairingLink(pairingLink({ v: 1, kind: "connect", hubPublicKey: key, deployment: "computer", routes: [result.routes[0]!] }));
  if (payload.kind !== "connect") throw Error("invalid QR");
  expect(connectionRoutes(payload.deployment, payload.routes[0]!.url, [], payload.routes[0])).toEqual(payload.routes);
  const relay = { name: "VPS" as const, url: "https://relay.example.com" };
  expect(repairRoutes({ hubPublicKey: key, routes: [{ name: "Direct", url: `https://${lan}:8788` }, relay] }, payload)?.routes).toEqual([...payload.routes, { name: "Direct", url: `https://${lan}:8788` }, relay]);
  expect((await config()).tlsListeners.some((l: { host: string }) => l.host === lan)).toBe(false);
  expect(freeDesktopPort).toHaveBeenCalledWith([tail, ipv6]);
  for (const route of result.routes) expect(verifyNetworkRoute).toHaveBeenCalledWith(route.url, route.certificateAuthority, key);
});

it("rejects an unavailable Tailscale endpoint instead of returning an invite", async () => {
  vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([tail]);
  vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([]);
  vi.mocked(verifyNetworkRoute).mockRejectedValueOnce(new Error("ECONNREFUSED"));
  await expect(desktopHost("tailscale", directory, "unused")).rejects.toThrow("desktop_host_tailscale_not_listening");
  expect(JSON.parse(await readFile(path.join(directory, "desktop-network-port.json"), "utf8"))).toBe(49123);
});

it("keeps LAN and Tailscale listeners, port and CA when switching invites, without redundant restarts", async () => {
  vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([tail]);
  vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
  const unrelated = { host: "127.0.0.2", exposure: "private", port: 9898, tls: { cert: path.join(directory, "manual.pem"), key: path.join(directory, "manual-key.pem") } };
  await writeFile(path.join(directory, "config.json"), JSON.stringify({ ...await config(), tlsListeners: [unrelated] }));
  const first = await desktopHost("network", directory, "unused");
  const next = await desktopHost("tailscale", directory, "unused");
  const again = await desktopHost("network", directory, "unused");
  if (!("routes" in first) || !("routes" in next) || !("routes" in again)) throw Error("missing routes");
  expect(again).toEqual(first);
  expect(next.routes[0]!.certificateAuthority).toBe(first.routes[0]!.certificateAuthority);
  expect(new URL(next.routes[0]!.url).port).toBe(new URL(first.routes[0]!.url).port);
  expect((await config()).tlsListeners[0]).toEqual(unrelated);
  expect((await config()).tlsListeners.map((l: { host: string }) => l.host)).toEqual([unrelated.host, lan, tail]);
  expect(vi.mocked(hubServiceCommand).mock.calls.map(call => call[0])).toEqual(["restart", "restart", "start"]);
  const cert = new X509Certificate(await readFile(path.join(directory, "desktop-tls/server.pem")));
  expect(cert.checkIP(lan)).toBe(lan); expect(cert.checkIP(tail)).toBe(tail);
});

it("starts locally while Tailscale is disconnected and restores only the opted-in network with the same endpoint", async () => {
  const addresses = vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([tail]);
  vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
  const first = await desktopHost("tailscale", directory, "unused");
  const configuredListeners = (await config()).tlsListeners;
  addresses.mockReturnValue([]);
  vi.mocked(inspectHubService).mockResolvedValueOnce({ running: false } as Awaited<ReturnType<typeof inspectHubService>>);
  await desktopHost("start", directory, "unused");
  // Offline listeners remain configured so the live Hub can bind them when
  // the interface returns, without requiring another desktop start.
  expect((await config()).tlsListeners).toEqual(configuredListeners);
  addresses.mockReturnValue([tail]);
  vi.mocked(inspectHubService).mockResolvedValueOnce({ running: false } as Awaited<ReturnType<typeof inspectHubService>>);
  await desktopHost("start", directory, "unused");
  expect((await config()).tlsListeners.map((l: { host: string }) => l.host)).toEqual([tail]);
  expect(await desktopHost("tailscale", directory, "unused")).toEqual(first);
});

it("does not change config when no Tailscale address exists and rolls back failed network restarts", async () => {
  const addresses = vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([]);
  vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
  const original = await config();
  await expect(desktopHost("tailscale", directory, "unused")).rejects.toThrow("desktop_host_no_tailscale");
  expect(await config()).toEqual(original); expect(hubServiceCommand).not.toHaveBeenCalled();
  await desktopHost("network", directory, "unused");
  const previous = await config(), cert = await readFile(path.join(directory, "desktop-tls/server.pem"), "utf8");
  addresses.mockReturnValue([tail]);
  vi.mocked(hubServiceCommand).mockRejectedValueOnce(new Error("bind_failed"));
  await expect(desktopHost("tailscale", directory, "unused")).rejects.toThrow("bind_failed");
  expect(await config()).toEqual(previous);
  expect(await readFile(path.join(directory, "desktop-tls/server.pem"), "utf8")).toBe(cert);
  await expect(readFile(path.join(directory, "desktop-tailscale-enabled.json"))).rejects.toMatchObject({ code: "ENOENT" });
});

// Surge and userspace tailscaled: peers arrive on 127.0.0.1, no interface exists.
it("accepts only canonical peer IPv4 or a full MagicDNS name, never a URL, port or resolver", () => {
  const name = "host.example.ts.net";
  expect(parseManualTailscaleAddress("  Host.Example.TS.NET. ")).toBe(name);
  expect(parseManualTailscaleAddress(" 100.64.0.1 ")).toBe("100.64.0.1");
  const max = [63, 63, 63, 54].map(n => "a".repeat(n)).join(".") + ".ts.net";
  expect(parseManualTailscaleAddress(max + ".")).toBe(max);
  for (const invalid of ["100.064.0.1", Array(4).fill("100").join("."), "100.64.0.1.", "100.64.0.1%zone",
    "[100.64.0.1]", "::ffff:100.64.0.1", "100.64.0.256", "host.ts.net", "*.example.ts.net", "host..ts.net",
    "xn--a.example.ts.net", "-h.example.ts.net", "h-.example.ts.net", "K.example.ts.net", name + "..", name + ":8443", name + ".invalid",
    "https://" + name, "user@" + name, "a" + max, max.replace("a.ts.net", "aa.ts.net")]) {
    expect(parseManualTailscaleAddress(invalid), invalid).toBeUndefined();
  }
});

it("retains the remote classification of legacy IPv4 leaves and rejects ambiguous SANs", async () => {
  const legacy = Array(4).fill("100").join(".");
  const first = await tlsModule.desktopTls(directory, [legacy], "tailnet");
  expect(tlsModule.tailscaleAddressOf(await readFile(first.cert))).toBe(legacy);
  const several = await tlsModule.desktopTls(directory, [tail, "host.example.ts.net"]);
  expect(tlsModule.tailscaleAddressOf(await readFile(several.cert))).toBeUndefined();
});

it.each(["100.64.0.1", "host.example.ts.net"])("serves %s on loopback only, remembers it and keeps LAN access apart", async typed => {
  const detected = vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([]);
  const lanAddresses = vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([lan]);
  const listeners = async () => (await config()).tlsListeners.map((l: { host: string; exposure: string; tls: { cert: string } }) => [l.host, l.exposure, path.basename(l.tls.cert)]);
  const dns = typed.endsWith(".ts.net");
  const result = await desktopHost("tailscale", directory, "unused", { tailscaleAddress: dns ? typed.toUpperCase() + "." : typed });
  if (!("routes" in result)) throw Error("missing routes");
  expect(result.routes).toEqual([{ name: "Tailscale", url: `https://${typed}:49123`, certificateAuthority: expect.any(String) }]);
  expect(await listeners()).toEqual([["127.0.0.1", "private", "tailnet.pem"]]);
  const cert = new X509Certificate(await readFile(path.join(directory, "desktop-tls/tailnet.pem")));
  expect(cert.subjectAltName).toBe(`${dns ? "DNS" : "IP Address"}:${typed}`);
  expect(freeDesktopPort).toHaveBeenCalledWith(dns ? ["127.0.0.1"] : ["127.0.0.1", typed]);
  expect(verifyNetworkRoute).toHaveBeenCalledWith(result.routes[0]!.url, result.routes[0]!.certificateAuthority, key, { name: "Tailscale", dialAddress: "127.0.0.1" });
  // Not typed again: neither for a new code nor after a restart, and never as LAN.
  expect(await desktopHost("tailscale", directory, "unused")).toEqual(result);
  vi.mocked(inspectHubService).mockResolvedValueOnce({ running: false } as Awaited<ReturnType<typeof inspectHubService>>);
  await desktopHost("start", directory, "unused");
  expect(await listeners()).toEqual([["127.0.0.1", "private", "tailnet.pem"]]);
  // LAN access joins on the same port and CA; its certificate does not name the tailnet.
  const wifi = await desktopHost("network", directory, "unused");
  if (!("routes" in wifi)) throw Error("missing routes");
  expect(wifi.routes).toEqual([{ name: "Direct", url: `https://${lan}:49123`, certificateAuthority: result.routes[0]!.certificateAuthority }]);
  expect(await listeners()).toEqual([[lan, "public", "server.pem"], ["127.0.0.1", "private", "tailnet.pem"]]);
  const lanLeaf = new X509Certificate(await readFile(path.join(directory, "desktop-tls/server.pem")));
  expect(dns ? lanLeaf.checkHost(typed) : lanLeaf.checkIP(typed)).toBeUndefined();
  // Background maintenance keeps it through a lost Wi-Fi, and corrects nothing by itself.
  lanAddresses.mockReturnValue([]);
  const apply = vi.fn(async () => {});
  await refreshDesktopHostNetworks(directory, apply);
  expect(await listeners()).toEqual([["127.0.0.1", "private", "tailnet.pem"]]);
  // An installed Tailscale client is found from now on, so it replaces the typed one.
  detected.mockReturnValue([tail]);
  await refreshDesktopHostNetworks(directory, apply);
  expect(await listeners()).toEqual([[tail, "private", "server.pem"], ["127.0.0.1", "private", "tailnet.pem"]]);
  const official = await desktopHost("tailscale", directory, "unused", { tailscaleAddress: typed });
  if (!("routes" in official)) throw Error("missing routes");
  expect(official.routes.map(route => route.url)).toEqual([`https://${tail}:49123`]);
  expect(await listeners()).toEqual([[tail, "private", "server.pem"]]);
  detected.mockReturnValue([]);
  await expect(desktopHost("tailscale", directory, "unused")).rejects.toThrow("desktop_host_no_tailscale");
});

it("replaces a typed address, restores the previous one when the restart fails, and rejects non-peer addresses", async () => {
  vi.spyOn(tlsModule, "desktopTailscaleAddresses").mockReturnValue([]);
  vi.spyOn(tlsModule, "desktopLanAddresses").mockReturnValue([]);
  const before = await config(), other = ["100", "64", "0", "2"].join(".");
  for (const tailscaleAddress of ["192.168.10.20", "203.0.113.1", ["100", "128", "0", "1"].join("."), "127.0.0.1", "0.0.0.0", ipv6, "host.example.com", ""])
    await expect(desktopHost("tailscale", directory, "unused", { tailscaleAddress })).rejects.toThrow("desktop_host_invalid_tailscale_address");
  await expect(desktopHost("network", directory, "unused", { tailscaleAddress: "100.64.0.1" })).rejects.toThrow("host_tailscale_address_only_tailscale");
  expect(await config()).toEqual(before); expect(hubServiceCommand).not.toHaveBeenCalled();
  await desktopHost("tailscale", directory, "unused", { tailscaleAddress: "100.64.0.1" });
  const leaf = () => readFile(path.join(directory, "desktop-tls/tailnet.pem"), "utf8"), saved = await config(), previous = await leaf();
  vi.mocked(hubServiceCommand).mockRejectedValueOnce(new Error("bind_failed"));
  await expect(desktopHost("tailscale", directory, "unused", { tailscaleAddress: other })).rejects.toThrow("bind_failed");
  expect(await config()).toEqual(saved); expect(await leaf()).toBe(previous);
  // An official client that detection did not recognize holds the address itself.
  vi.spyOn(tlsModule, "holdsAddress").mockReturnValue(true);
  const changed = await desktopHost("tailscale", directory, "unused", { tailscaleAddress: other });
  if (!("routes" in changed)) throw Error("missing routes");
  expect(changed.routes.map(route => route.url)).toEqual([`https://${other}:49123`]);
  expect(new X509Certificate(await leaf()).subjectAltName).toBe(`IP Address:${other}`);
  expect((await config()).tlsListeners.map((l: { host: string; exposure: string }) => [l.host, l.exposure])).toEqual([["127.0.0.1", "private"], [other, "private"]]);
});
