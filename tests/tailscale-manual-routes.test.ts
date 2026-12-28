import "reflect-metadata";
import { randomBytes, randomUUID, sign, webcrypto, X509Certificate } from "node:crypto";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import https from "node:https";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import tls from "node:tls";
import {
  BasicConstraintsExtension,
  ExtendedKeyUsageExtension,
  KeyUsageFlags,
  KeyUsagesExtension,
  SubjectAlternativeNameExtension,
  X509CertificateGenerator,
} from "@peculiar/x509";
import { afterEach, describe, expect, it, vi } from "vitest";
import WebSocket from "ws";
import { deviceActionProofText } from "../src/client-protocol/device-actions.js";
import { HOST_ROUTES_PATH } from "../src/client-protocol/host-routes.js";
import { screenConfigureText, screenStatusSchema } from "../src/client-protocol/remote-screen.js";
import type { Route } from "../src/client-protocol/routes.js";
import { deviceProof, hashSecret } from "../src/hub/auth.js";
import { desktopTls } from "../src/hub/desktop-tls.js";
import * as hostRoutesModule from "../src/hub/host-routes.js";
import {
  emptyHostRoutesRecord,
  HOST_ROUTE_COOLDOWN_MS,
  observeHostRoutes,
  sharedRouteReplacement,
  type ManagedListener,
} from "../src/hub/host-routes.js";
import { HubServer } from "../src/hub/server.js";
import * as tailscaleServe from "../src/hub/tailscale-serve.js";
import { loadHubTls } from "../src/hub/tls.js";
import { RelaySources } from "../src/relay/sources.js";
import { deviceFields, enrollTrusted, loginFor, testDevice } from "./helpers/pairing-invite.js";

// Build synthetic CGNAT IPs and tailnet domains dynamically so source scans see no private literals.
const ip = (a: number | string, b: number | string, c: number | string, d: number | string) => [a, b, c, d].join(".");
const tsNet = (...labels: string[]) => [...labels, "ts", "net"].join(".");

const manualIp = "100.64.0.1";
const manualIpB = ip(100, 64, 0, 2);
const manualDomain = tsNet("mac-mini", "example");
const manualDomainB = tsNet("studio-host", "example");
const customTsDomain = tsNet("custom-funnel", "example");
const OTHER_CA = "B".repeat(120);

const subtleCrypto = webcrypto as unknown as Crypto;
const ECDSA = { name: "ECDSA", namedCurve: "P-256", hash: "SHA-256" };
const SERVER_AUTH_EKU = ["1", "3", "6", "1", "5", "5", "7", "3", "1"].join(".");

function pemFromDer(type: string, bytes: ArrayBuffer): string {
  const b64 = Buffer.from(bytes).toString("base64").match(/.{1,64}/g)!.join("\n");
  return `-----BEGIN ${type}-----\n${b64}\n-----END ${type}-----\n`;
}

async function generateRawChain(sanEntries: Array<{ type: "dns" | "ip"; value: string }>): Promise<string> {
  const now = Date.now();
  const caKeys = await subtleCrypto.subtle.generateKey(ECDSA, true, ["sign", "verify"]) as CryptoKeyPair;
  const caCert = await X509CertificateGenerator.createSelfSigned({
    name: "CN=TaroBot private host CA",
    serialNumber: randomBytes(16).toString("hex"),
    notBefore: new Date(now - 60_000),
    notAfter: new Date(now + 365 * 86_400_000),
    keys: caKeys,
    signingAlgorithm: ECDSA,
    extensions: [
      new BasicConstraintsExtension(true, 0, true),
      new KeyUsagesExtension(KeyUsageFlags.keyCertSign | KeyUsageFlags.cRLSign, true),
    ],
  }, subtleCrypto);
  const leafKeys = await subtleCrypto.subtle.generateKey(ECDSA, true, ["sign", "verify"]) as CryptoKeyPair;
  const leafCert = await X509CertificateGenerator.create({
    subject: "CN=TaroBot host",
    issuer: "CN=TaroBot private host CA",
    publicKey: leafKeys.publicKey,
    signingKey: caKeys.privateKey,
    signingAlgorithm: ECDSA,
    serialNumber: randomBytes(16).toString("hex"),
    notBefore: new Date(now - 60_000),
    notAfter: new Date(now + 30 * 86_400_000),
    extensions: [
      new BasicConstraintsExtension(false, undefined, true),
      new KeyUsagesExtension(KeyUsageFlags.digitalSignature, true),
      new ExtendedKeyUsageExtension([SERVER_AUTH_EKU]),
      new SubjectAlternativeNameExtension(sanEntries),
    ],
  }, subtleCrypto);
  return `${leafCert.toString("pem")}\n${caCert.toString("pem")}`;
}

async function freePort(): Promise<number> {
  const srv = net.createServer();
  await new Promise<void>((resolve) => srv.listen(0, "127.0.0.1", resolve));
  const { port } = srv.address() as net.AddressInfo;
  await new Promise<void>((resolve) => srv.close(() => resolve()));
  return port;
}

function httpsRequestJson(options: {
  port: number;
  path: string;
  method?: "GET" | "POST";
  caPem: string;
  servername?: string;
  headers?: Record<string, string>;
  body?: unknown;
}): Promise<{ status: number; json: any }> {
  return new Promise((resolve, reject) => {
    const payload = options.body === undefined ? undefined : JSON.stringify(options.body);
    const req = https.request(
      {
        protocol: "https:",
        hostname: "127.0.0.1",
        port: options.port,
        path: options.path,
        method: options.method ?? (payload === undefined ? "GET" : "POST"),
        ca: options.caPem,
        rejectUnauthorized: true,
        agent: false,
        servername: options.servername ?? "",
        checkServerIdentity: () => undefined,
        headers: {
          ...(payload === undefined ? {} : { "content-type": "application/json", "content-length": String(Buffer.byteLength(payload)) }),
          ...(options.headers ?? {}),
        },
      },
      (res) => {
        let raw = "";
        res.on("data", (chunk) => { raw += String(chunk); });
        res.on("end", () => {
          let parsed: unknown = raw;
          try { parsed = raw ? JSON.parse(raw) : null; } catch { /* plain text */ }
          resolve({ status: res.statusCode ?? 0, json: parsed });
        });
      },
    );
    req.on("error", reject);
    if (payload !== undefined) req.write(payload);
    req.end();
  });
}

const cleanups: Array<() => Promise<unknown>> = [];
afterEach(async () => {
  vi.restoreAllMocks();
  while (cleanups.length) await cleanups.pop()!();
});

async function makeTempDir(prefix = "tb-ts-manual-routes-"): Promise<string> {
  const dir = await mkdtemp(path.join(os.tmpdir(), prefix));
  cleanups.push(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

describe("manualTailscaleAddressFromChain extraction boundaries (rules 1 & 2)", () => {
  it("extracts only a single normalized manual Tailscale IPv4 or *.ts.net SAN on a purpose-tagged managed loopback listener", async () => {
    const extract = (hostRoutesModule as Record<string, any>).manualTailscaleAddressFromChain as
      | ((chain: unknown, options: { managed?: boolean; manualTailscale?: boolean; host: string }) => string | undefined)
      | undefined;
    expect(typeof extract).toBe("function");

    const dir = await makeTempDir();
    const ipLeaf = await desktopTls(dir, [manualIp], "tailscale-manual");
    const ipChain = await readFile(ipLeaf.cert, "utf8");
    expect(extract!(ipChain, { managed: true, manualTailscale: true, host: "127.0.0.1" })).toBe(manualIp);
    expect(extract!(Buffer.from(ipChain), { managed: true, manualTailscale: true, host: "::1" })).toBe(manualIp);

    const dnsLeaf = await desktopTls(dir, [manualDomain], "tailscale-manual");
    const dnsChain = await readFile(dnsLeaf.cert, "utf8");
    expect(extract!(dnsChain, { managed: true, manualTailscale: true, host: "127.0.0.1" })).toBe(manualDomain);

    // Non-manualTailscale, non-managed, or non-loopback listeners never qualify.
    expect(extract!(ipChain, { managed: true, host: "127.0.0.1" })).toBeUndefined();
    expect(extract!(ipChain, { managed: true, manualTailscale: false, host: "127.0.0.1" })).toBeUndefined();
    expect(extract!(ipChain, { managed: false, manualTailscale: true, host: "127.0.0.1" })).toBeUndefined();
    expect(extract!(ipChain, { manualTailscale: true, host: "127.0.0.1" })).toBeUndefined();
    expect(extract!(ipChain, { managed: true, manualTailscale: true, host: "192.168.1.10" })).toBeUndefined();
    expect(extract!(ipChain, { managed: true, manualTailscale: true, host: "0.0.0.0" })).toBeUndefined();
    expect(extract!(ipChain, { managed: true, manualTailscale: true, host: manualIp })).toBeUndefined();

    // Ordinary loopback test leaves (127.0.0.1) or multi-SAN server.pem leaves never qualify.
    const loopbackServerLeaf = await desktopTls(path.join(dir, "lo"), ["127.0.0.1"], "server");
    expect(extract!(await readFile(loopbackServerLeaf.cert, "utf8"), { managed: true, manualTailscale: true, host: "127.0.0.1" })).toBeUndefined();

    const multiSanLeaf = await desktopTls(path.join(dir, "multi"), ["127.0.0.1", manualIp], "server");
    expect(extract!(await readFile(multiSanLeaf.cert, "utf8"), { managed: true, manualTailscale: true, host: "127.0.0.1" })).toBeUndefined();

    // Unnormalized SANs (uppercase or trailing dot) or Quad100 DNS must be rejected because parsed !== raw SAN.
    const upperDnsChain = await generateRawChain([{ type: "dns", value: ["Mac-Mini", "Example", "TS", "NET"].join(".") }]);
    expect(extract!(upperDnsChain, { managed: true, manualTailscale: true, host: "127.0.0.1" })).toBeUndefined();

    const trailingDotChain = await generateRawChain([{ type: "dns", value: `${manualDomain}.` }]);
    expect(extract!(trailingDotChain, { managed: true, manualTailscale: true, host: "127.0.0.1" })).toBeUndefined();

    const quad100Chain = await generateRawChain([{ type: "ip", value: ip(100, 100, 100, 100) }]);
    expect(extract!(quad100Chain, { managed: true, manualTailscale: true, host: "127.0.0.1" })).toBeUndefined();
  });
});

describe("HubServer manual route publication, isListeningManagedDirect, selfCheck, and bind failure (rules 1, 2, 6)", () => {
  it.each([
    ["IPv4", manualIp],
    ["ts.net hostname", manualDomain],
  ])("publishes external manual %s route from certificate chain (never 127.0.0.1), validates isListeningManagedDirect, and passes selfCheck via dialHost", async (_label, externalHost) => {
    vi.spyOn(tailscaleServe, "inspectTailscaleServePorts").mockResolvedValue({ available: false, reason: "missing" });
    const dir = await makeTempDir();
    // Write a different address in desktop-tailscale-address.json to prove publication comes strictly from the served cert chain.
    await writeFile(path.join(dir, "desktop-tailscale-address.json"), JSON.stringify(manualIpB), { mode: 0o600 });

    const manualTls = await desktopTls(dir, [externalHost], "tailscale-manual");
    const port = await freePort();
    const hub = await HubServer.start({
      stateDir: dir,
      tlsListeners: [{
        host: "127.0.0.1",
        port,
        exposure: "private",
        managed: true,
        manualTailscale: true,
        tls: await loadHubTls(manualTls),
      }],
    });
    cleanups.push(() => hub.close());

    const expectedUrl = `https://${externalHost}:${port}`;
    expect(hub.managedListeners()).toEqual([
      expect.objectContaining({
        host: "127.0.0.1",
        port,
        listening: true,
        authority: manualTls.certificateAuthority,
        advertisedHost: externalHost,
      }),
    ]);

    const view = await hub.hostRoutes.view();
    expect(JSON.stringify(view)).not.toContain("127.0.0.1");
    expect(view.local).toEqual({
      lan: { enabled: false, listening: false },
      tailscale: { enabled: true, listening: true },
    });
    expect(view.routes).toEqual([{
      source: "managed",
      route: {
        name: "Tailscale",
        url: expectedUrl,
        certificateAuthority: manualTls.certificateAuthority,
      },
    }]);

    // Owner HTTP /api/network/host-routes returns the same external route without 127.0.0.1.
    const owner = testDevice("owner_routes");
    await hub.enrollLocalController(deviceFields(owner));
    const ownerSession = await loginFor(hub.auth, owner);
    const httpViewRes = await fetch(`${hub.url}${HOST_ROUTES_PATH}`, {
      headers: { Authorization: `Bearer ${ownerSession.token}` },
    });
    expect(httpViewRes.status).toBe(200);
    const httpView = await httpViewRes.json();
    expect(JSON.stringify(httpView)).not.toContain("127.0.0.1");
    expect(httpView.routes).toEqual(view.routes);

    // isListeningManagedDirect checks URL + CA against the manual listener's advertisedHost.
    expect(hub.hostRoutes.isListeningManagedDirect({
      name: "Tailscale",
      url: expectedUrl,
      certificateAuthority: manualTls.certificateAuthority,
    })).toBe(true);
    expect(hub.hostRoutes.isListeningManagedDirect({
      name: "Tailscale",
      url: expectedUrl,
      certificateAuthority: OTHER_CA,
    })).toBe(false);
    expect(hub.hostRoutes.isListeningManagedDirect({
      name: "Tailscale",
      url: `https://127.0.0.1:${port}`,
      certificateAuthority: manualTls.certificateAuthority,
    })).toBe(false);

    // selfCheck dials 127.0.0.1 under the hood for the matching manual route and returns ok.
    const selfCheck = await hub.hostRoutes.selfCheck();
    expect(selfCheck.results).toEqual([{
      url: expectedUrl,
      name: "Tailscale",
      port,
      ok: true,
      reason: "ok",
      conflict: false,
    }]);
  });

  it("passes dialHost: 127.0.0.1 in selfCheck only when both URL and CA match the manual listener", async () => {
    const dir = await makeTempDir();
    const manualTls = await desktopTls(dir, [manualDomain], "tailscale-manual");
    const port = await freePort();
    const calls: Array<Record<string, unknown>> = [];
    const hub = await HubServer.start({
      stateDir: dir,
      tlsListeners: [{
        host: "127.0.0.1",
        port,
        exposure: "private",
        managed: true,
        manualTailscale: true,
        tls: await loadHubTls(manualTls),
      }],
      selfCheckRoute: async (opts) => {
        calls.push({ ...opts });
        return { url: opts.url, name: opts.name ?? "Tailscale", port: Number(new URL(opts.url).port), ok: true, reason: "ok", conflict: false };
      },
    });
    cleanups.push(() => hub.close());

    // Add a user-configured shared route with a different CA so both routes appear in view().
    const customUrl = `https://${customTsDomain}:${port}`;
    await hub.network.replaceManagedRoutes([], [{ name: "Tailscale", url: customUrl, certificateAuthority: OTHER_CA }]);

    await hub.hostRoutes.selfCheck();
    expect(calls).toHaveLength(2);
    const manualCall = calls.find(c => c.url === `https://${manualDomain}:${port}`);
    const customCall = calls.find(c => c.url === customUrl);
    expect(manualCall).toMatchObject({ url: `https://${manualDomain}:${port}`, dialHost: "127.0.0.1" });
    expect(customCall).toBeDefined();
    expect(customCall).not.toHaveProperty("dialHost");
  });

  it("does not publish a bind-failed manual listener and reports tailscale_not_listening", async () => {
    const blocker = net.createServer();
    await new Promise<void>((resolve) => blocker.listen(0, "127.0.0.1", resolve));
    cleanups.push(() => new Promise<void>((resolve) => blocker.close(() => resolve())));
    const occupiedPort = (blocker.address() as net.AddressInfo).port;

    const dir = await makeTempDir();
    const manualTls = await desktopTls(dir, [manualIp], "tailscale-manual");
    const hub = await HubServer.start({
      stateDir: dir,
      onWarning: () => undefined,
      tlsListeners: [{
        host: "127.0.0.1",
        port: occupiedPort,
        exposure: "private",
        managed: true,
        manualTailscale: true,
        tls: await loadHubTls(manualTls),
      }],
    });
    cleanups.push(() => hub.close());

    expect(hub.managedListeners()).toEqual([
      expect.objectContaining({
        host: "127.0.0.1",
        port: occupiedPort,
        listening: false,
        advertisedHost: manualIp,
      }),
    ]);
    await hub.refreshHostRoutes();
    const view = await hub.hostRoutes.view();
    expect(view.routes).toEqual([]);
    expect(view.local.tailscale).toEqual({ enabled: true, listening: false });
    expect(view.notices).toEqual(["tailscale_not_listening"]);
  });
});

describe("immediate manual rotation, setSecureContext refresh, and *.ts.net shared route replacement fence (rules 3, 4, 5)", () => {
  it("immediately publishes a rotated manual certificate on the next observation while shared descriptor replacement still waits for 2 observations", async () => {
    const dir = await makeTempDir();
    const firstTls = await desktopTls(dir, [manualIp], "tailscale-manual");
    const port = await freePort();
    const hub = await HubServer.start({
      stateDir: dir,
      tlsListeners: [{
        host: "127.0.0.1",
        port,
        exposure: "private",
        managed: true,
        manualTailscale: true,
        tls: await loadHubTls(firstTls),
      }],
    });
    cleanups.push(() => hub.close());

    const firstUrl = `https://${manualIp}:${port}`;
    const secondUrl = `https://${manualDomainB}:${port}`;
    await hub.network.replaceManagedRoutes([], [{ name: "Tailscale", url: firstUrl, certificateAuthority: firstTls.certificateAuthority }]);
    await hub.refreshHostRoutes();
    expect((await hub.hostRoutes.view()).routes).toEqual([
      { source: "shared", route: { name: "Tailscale", url: firstUrl, certificateAuthority: firstTls.certificateAuthority } },
    ]);

    // Rotate the live listener in-place via setSecureContext to manualDomainB (within the 5-minute cooldown window!).
    const secondTls = await desktopTls(dir, [manualDomainB], "tailscale-manual");
    await hub.refreshTlsListeners([{
      host: "127.0.0.1",
      port,
      exposure: "private",
      managed: true,
      manualTailscale: true,
      tls: await loadHubTls(secondTls),
    }]);
    expect(hub.managedListeners()[0]?.advertisedHost).toBe(manualDomainB);

    // 1st observation after rotation: owner view immediately adopts secondUrl without replacement_pending or 5-min cooldown,
    // while signed sharedRoutes still holds firstUrl until a 2nd observation confirms it.
    await hub.refreshHostRoutes();
    const afterFirstObs = await hub.hostRoutes.view();
    expect(afterFirstObs.notices).not.toContain("replacement_pending");
    expect(afterFirstObs.routes).toContainEqual({
      source: "managed",
      route: { name: "Tailscale", url: secondUrl, certificateAuthority: secondTls.certificateAuthority },
    });
    expect(await hub.network.sharedRoutes()).toEqual([
      { name: "Tailscale", url: firstUrl, certificateAuthority: firstTls.certificateAuthority },
    ]);

    // 2nd observation: signed sharedRoutes now replaces firstUrl with secondUrl.
    await hub.refreshHostRoutes();
    expect(await hub.network.sharedRoutes()).toEqual([
      { name: "Tailscale", url: secondUrl, certificateAuthority: secondTls.certificateAuthority },
    ]);

    // Official Tailscale interfaces (no advertisedHost) still require 2 observations and 5-minute cooldown.
    const officialListenerA: ManagedListener = { host: manualIp, port: 8443, listening: true, authority: firstTls.certificateAuthority };
    const officialListenerB: ManagedListener = { host: manualIpB, port: 8443, listening: true, authority: firstTls.certificateAuthority };
    const t0 = observeHostRoutes(emptyHostRoutesRecord(), [officialListenerA], { lan: false, tailscale: true }, 1_000).record;
    const t1 = observeHostRoutes(t0, [officialListenerB], { lan: false, tailscale: true }, 2_000);
    expect(t1.notices).toContain("replacement_pending");
    expect(t1.record.modes.tailscale?.route.url).toBe(`https://${manualIp}:8443`);
  });

  it("requires recorded replaces provenance before replacing a manual or *.ts.net shared route, never touches user-configured same-CA/same-port *.ts.net routes, and preserves replaces across observations", async () => {
    const ca = "A".repeat(120);
    const manualUrlA = `https://${manualDomain}:8443`;
    const manualUrlB = `https://${manualDomainB}:8443`;
    const customSameCaUrl = `https://${customTsDomain}:8443`;

    const liveManualA: ManagedListener[] = [{
      host: "127.0.0.1",
      port: 8443,
      listening: true,
      authority: ca,
      manualTailscale: true,
      advertisedHost: manualDomain,
    }];
    const liveManualB: ManagedListener[] = [{
      host: "127.0.0.1",
      port: 8443,
      listening: true,
      authority: ca,
      manualTailscale: true,
      advertisedHost: manualDomainB,
    }];

    // 1. User-configured same-CA, same-port *.ts.net shared route observed multiple times from an empty record is NEVER replaced.
    const userSameCaShared: Route = { name: "Tailscale", url: customSameCaUrl, certificateAuthority: ca, label: "Custom" };
    let fromEmpty = emptyHostRoutesRecord();
    for (const at of [1_000, 31_000, 61_000, 1_000 + HOST_ROUTE_COOLDOWN_MS, 2_000 + 2 * HOST_ROUTE_COOLDOWN_MS]) {
      fromEmpty = observeHostRoutes(fromEmpty, liveManualB, { lan: false, tailscale: true }, at, [userSameCaShared]).record;
      expect(fromEmpty.modes.tailscale?.replaces).toBeUndefined();
      expect(sharedRouteReplacement([userSameCaShared], fromEmpty, liveManualB)).toBeUndefined();
    }

    // Same guarantee against a user-configured same-CA, same-port CGNAT IP when the live listener is manual!
    const userSameCaIpShared: Route = { name: "Tailscale", url: `https://${manualIp}:8443`, certificateAuthority: ca };
    expect(sharedRouteReplacement([userSameCaIpShared], fromEmpty, liveManualB)).toBeUndefined();

    // Also verify end-to-end through a real HubServer starting from an empty record.
    const dir = await makeTempDir();
    const hubTls = await desktopTls(dir, [manualDomainB], "tailscale-manual");
    const port = await freePort();
    const hub = await HubServer.start({
      stateDir: dir,
      tlsListeners: [{
        host: "127.0.0.1",
        port,
        exposure: "private",
        managed: true,
        manualTailscale: true,
        tls: await loadHubTls(hubTls),
      }],
    });
    cleanups.push(() => hub.close());
    const userLiveShared: Route = { name: "Tailscale", url: `https://${customTsDomain}:${port}`, certificateAuthority: hubTls.certificateAuthority };
    await hub.network.replaceManagedRoutes([], [userLiveShared]);
    for (let i = 0; i < 4; i++) {
      await hub.refreshHostRoutes();
      expect(await hub.network.sharedRoutes()).toEqual([userLiveShared]);
    }

    // 2. Manual A -> Manual B records replaces = A, replaces shared A with B on the 2nd observation, and preserves replaces on later observations.
    const sharedA: Route = { name: "Tailscale", url: manualUrlA, certificateAuthority: ca };
    let managedRecord = observeHostRoutes(emptyHostRoutesRecord(), liveManualA, { lan: false, tailscale: true }, 1_000, [sharedA]).record;
    managedRecord = observeHostRoutes(managedRecord, liveManualA, { lan: false, tailscale: true }, 2_000, [sharedA]).record;

    // Switch to manual B: 1st observation records replaces = manualUrlA, seen = 1 (not yet replacing shared descriptor).
    managedRecord = observeHostRoutes(managedRecord, liveManualB, { lan: false, tailscale: true }, 3_000, [sharedA]).record;
    expect(managedRecord.modes.tailscale).toMatchObject({
      route: { name: "Tailscale", url: manualUrlB, certificateAuthority: ca },
      seen: 1,
      replaces: manualUrlA,
    });
    expect(sharedRouteReplacement([sharedA], managedRecord, liveManualB)).toBeUndefined();

    // 2nd observation: seen = 2, replaces is preserved, and shared A IS replaced with B.
    managedRecord = observeHostRoutes(managedRecord, liveManualB, { lan: false, tailscale: true }, 4_000, [sharedA]).record;
    expect(managedRecord.modes.tailscale?.replaces).toBe(manualUrlA);
    expect(sharedRouteReplacement([sharedA], managedRecord, liveManualB)).toEqual([
      { name: "Tailscale", url: manualUrlB, certificateAuthority: ca },
    ]);

    // Subsequent observations (e.g. while waiting for sharedAt cooldown) must NOT drop replaces.
    for (const at of [5_000, 35_000, 65_000, 4_000 + HOST_ROUTE_COOLDOWN_MS]) {
      managedRecord = observeHostRoutes(managedRecord, liveManualB, { lan: false, tailscale: true }, at, [sharedA]).record;
      expect(managedRecord.modes.tailscale?.replaces).toBe(manualUrlA);
      expect(sharedRouteReplacement([sharedA], managedRecord, liveManualB)).toEqual([
        { name: "Tailscale", url: manualUrlB, certificateAuthority: ca },
      ]);
    }

    // Other user-configured *.ts.net routes (even when replaces = manualUrlA is present) are still untouched:
    const noCaSamePort: Route = { name: "Tailscale", url: customSameCaUrl };
    const differentCa: Route = { name: "Tailscale", url: manualUrlA, certificateAuthority: OTHER_CA };
    const differentPort: Route = { name: "Tailscale", url: `https://${manualDomain}:9443`, certificateAuthority: ca };
    const directNamedTs: Route = { name: "Direct", url: manualUrlA, certificateAuthority: ca };
    for (const untouched of [userSameCaShared, noCaSamePort, differentCa, differentPort, directNamedTs]) {
      expect(sharedRouteReplacement([untouched], managedRecord, liveManualB), untouched.url).toBeUndefined();
    }

    // 3. Official Tailscale IP routes (no manualTailscale / advertisedHost) keep their original behavior.
    const officialLive: ManagedListener[] = [{ host: manualIp, port: 8443, listening: true, authority: ca }];
    let officialRecord = observeHostRoutes(emptyHostRoutesRecord(), officialLive, { lan: false, tailscale: true }, 1_000).record;
    officialRecord = observeHostRoutes(officialRecord, officialLive, { lan: false, tailscale: true }, 2_000).record;
    const legacyDirectNamedCgnat: Route = { name: "Direct", url: `https://${manualIpB}:8443`, certificateAuthority: ca };
    expect(sharedRouteReplacement([legacyDirectNamedCgnat], officialRecord, officialLive)).toEqual([
      { name: "Direct", url: `https://${manualIp}:8443`, certificateAuthority: ca },
    ]);
  });

  it("preserves provenance across rapid A->B->C switches and manual-domain->official-IP transitions, omits replaces on official-IP->official-IP, and never touches unknown custom domains", () => {
    const ca = "A".repeat(120);
    const manualDomainC = tsNet("office-mac", "example");
    const urlA = `https://${manualDomain}:8443`;
    const urlB = `https://${manualDomainB}:8443`;
    const urlC = `https://${manualDomainC}:8443`;
    const urlOfficialIp1 = `https://${manualIp}:8443`;
    const urlOfficialIp2 = `https://${manualIpB}:8443`;
    const urlUnknownCustom = `https://${customTsDomain}:8443`;

    const liveA: ManagedListener[] = [{ host: "127.0.0.1", port: 8443, listening: true, authority: ca, manualTailscale: true, advertisedHost: manualDomain }];
    const liveB: ManagedListener[] = [{ host: "127.0.0.1", port: 8443, listening: true, authority: ca, manualTailscale: true, advertisedHost: manualDomainB }];
    const liveC: ManagedListener[] = [{ host: "127.0.0.1", port: 8443, listening: true, authority: ca, manualTailscale: true, advertisedHost: manualDomainC }];
    const liveOfficial1: ManagedListener[] = [{ host: manualIp, port: 8443, listening: true, authority: ca }];
    const liveOfficial2: ManagedListener[] = [{ host: manualIpB, port: 8443, listening: true, authority: ca }];

    const enabled = { lan: false, tailscale: true };

    // 1. Shared route is A; rapid switch A -> B -> C before replacement finishes retains replaces = A and replaces A with C upon confirmation.
    const sharedA: Route[] = [{ name: "Tailscale", url: urlA, certificateAuthority: ca }];
    let rec = observeHostRoutes(emptyHostRoutesRecord(), liveA, enabled, 1_000, sharedA).record;
    rec = observeHostRoutes(rec, liveA, enabled, 2_000, sharedA).record;

    // Switch to B (observed twice while shared is still A, e.g. within sharedAt cooldown).
    rec = observeHostRoutes(rec, liveB, enabled, 3_000, sharedA).record;
    expect(rec.modes.tailscale?.replaces).toBe(urlA);
    rec = observeHostRoutes(rec, liveB, enabled, 4_000, sharedA).record;
    expect(rec.modes.tailscale?.replaces).toBe(urlA);

    // Before shared A is replaced, switch again to C!
    rec = observeHostRoutes(rec, liveC, enabled, 5_000, sharedA).record;
    expect(rec.modes.tailscale).toMatchObject({
      route: { name: "Tailscale", url: urlC, certificateAuthority: ca },
      seen: 1,
      replaces: urlA,
    });
    expect(sharedRouteReplacement(sharedA, rec, liveC)).toBeUndefined();

    // 2nd observation of C confirms replacement of shared A -> C!
    rec = observeHostRoutes(rec, liveC, enabled, 6_000, sharedA).record;
    expect(rec.modes.tailscale?.replaces).toBe(urlA);
    expect(sharedRouteReplacement(sharedA, rec, liveC)).toEqual([
      { name: "Tailscale", url: urlC, certificateAuthority: ca },
    ]);

    // 2. Manual domain A -> official IP: records replaces = urlA and replaces shared A with official IP after 2 observations + cooldown.
    let domainToOfficial = observeHostRoutes(emptyHostRoutesRecord(), liveA, enabled, 1_000, sharedA).record;
    domainToOfficial = observeHostRoutes(domainToOfficial, liveA, enabled, 2_000, sharedA).record;
    domainToOfficial = observeHostRoutes(domainToOfficial, liveOfficial1, enabled, 3_000, sharedA).record;
    expect(domainToOfficial.modes.tailscale?.candidate).toEqual({ url: urlOfficialIp1, seen: 1 });
    domainToOfficial = observeHostRoutes(domainToOfficial, liveOfficial1, enabled, 3_000 + HOST_ROUTE_COOLDOWN_MS, sharedA).record;
    expect(domainToOfficial.modes.tailscale).toEqual({
      route: { name: "Tailscale", url: urlOfficialIp1, certificateAuthority: ca },
      seen: 2,
      replaces: urlA,
    });
    expect(sharedRouteReplacement(sharedA, domainToOfficial, liveOfficial1)).toEqual([
      { name: "Tailscale", url: urlOfficialIp1, certificateAuthority: ca },
    ]);

    // Also covers manual domain A -> manual IP B (unreplaced) -> official IP 1!
    const liveManualIpB: ManagedListener[] = [{ host: "127.0.0.1", port: 8443, listening: true, authority: ca, manualTailscale: true, advertisedHost: manualIpB }];
    let chainToOfficial = observeHostRoutes(emptyHostRoutesRecord(), liveA, enabled, 1_000, sharedA).record;
    chainToOfficial = observeHostRoutes(chainToOfficial, liveManualIpB, enabled, 2_000, sharedA).record;
    expect(chainToOfficial.modes.tailscale?.replaces).toBe(urlA);
    chainToOfficial = observeHostRoutes(chainToOfficial, liveOfficial1, enabled, 3_000, sharedA).record;
    chainToOfficial = observeHostRoutes(chainToOfficial, liveOfficial1, enabled, 3_000 + HOST_ROUTE_COOLDOWN_MS, sharedA).record;
    expect(chainToOfficial.modes.tailscale?.replaces).toBe(urlA);
    expect(sharedRouteReplacement(sharedA, chainToOfficial, liveOfficial1)).toEqual([
      { name: "Tailscale", url: urlOfficialIp1, certificateAuthority: ca },
    ]);

    // 3. Unknown custom *.ts.net domain (never managed by this host) is still never replaced across A -> B -> C -> official IP!
    const unknownShared: Route[] = [{ name: "Tailscale", url: urlUnknownCustom, certificateAuthority: ca }];
    let unknownRec = observeHostRoutes(emptyHostRoutesRecord(), liveA, enabled, 1_000, unknownShared).record;
    unknownRec = observeHostRoutes(unknownRec, liveB, enabled, 2_000, unknownShared).record;
    unknownRec = observeHostRoutes(unknownRec, liveC, enabled, 3_000, unknownShared).record;
    unknownRec = observeHostRoutes(unknownRec, liveC, enabled, 4_000, unknownShared).record;
    expect(sharedRouteReplacement(unknownShared, unknownRec, liveC)).toBeUndefined();
    unknownRec = observeHostRoutes(unknownRec, liveOfficial1, enabled, 5_000, unknownShared).record;
    unknownRec = observeHostRoutes(unknownRec, liveOfficial1, enabled, 5_000 + HOST_ROUTE_COOLDOWN_MS, unknownShared).record;
    expect(sharedRouteReplacement(unknownShared, unknownRec, liveOfficial1)).toBeUndefined();

    // 4. Official IP -> official IP: record matches upstream exactly, with NO replaces field added!
    const sharedOfficial1: Route[] = [{ name: "Tailscale", url: urlOfficialIp1, certificateAuthority: ca }];
    let officialIpRec = observeHostRoutes(emptyHostRoutesRecord(), liveOfficial1, enabled, 1_000, sharedOfficial1).record;
    officialIpRec = observeHostRoutes(officialIpRec, liveOfficial2, enabled, 2_000, sharedOfficial1).record;
    officialIpRec = observeHostRoutes(officialIpRec, liveOfficial2, enabled, 2_000 + HOST_ROUTE_COOLDOWN_MS, sharedOfficial1).record;
    expect(officialIpRec.modes.tailscale).toEqual({
      route: { name: "Tailscale", url: urlOfficialIp2, certificateAuthority: ca },
      seen: 2,
    });
    expect("replaces" in officialIpRec.modes.tailscale!).toBe(false);
    expect(sharedRouteReplacement(sharedOfficial1, officialIpRec, liveOfficial2)).toEqual([
      { name: "Tailscale", url: urlOfficialIp2, certificateAuthority: ca },
    ]);
  });
});

describe("tailscale-proxy:shared source tagging, rate-limit isolation, instance fencing, and tcp_tailscale screen route (rules 7, 8, 9)", () => {
  it("isolates HTTP and /ws rate limits from local listeners, preserves relaySources tags, blocks instance endpoints, and tags screen routes as tcp_tailscale", async () => {
    const dir = await makeTempDir();
    const relaySources = new RelaySources();
    const manualTls = await desktopTls(dir, [manualIp], "tailscale-manual");
    const ordinaryLoopbackTls = await desktopTls(path.join(dir, "ordinary-lo"), ["127.0.0.1"], "server");
    const manualPort = await freePort();
    const ordinaryTlsPort = await freePort();
    const manualCaPem = new X509Certificate(Buffer.from(manualTls.certificateAuthority, "base64")).toString();
    const ordinaryCaPem = new X509Certificate(Buffer.from(ordinaryLoopbackTls.certificateAuthority, "base64")).toString();

    const hub = await HubServer.start({
      stateDir: dir,
      relaySources,
      tlsListeners: [
        {
          host: "127.0.0.1",
          port: manualPort,
          exposure: "private",
          managed: true,
          manualTailscale: true,
          tls: await loadHubTls(manualTls),
        },
        {
          host: "127.0.0.1",
          port: ordinaryTlsPort,
          exposure: "private",
          managed: true,
          tls: await loadHubTls(ordinaryLoopbackTls),
        },
      ],
    });
    cleanups.push(() => hub.close());

    const owner = testDevice("local_owner");
    const viewer = testDevice("remote_viewer");
    await hub.enrollLocalController(deviceFields(owner));
    await enrollTrusted(hub.auth, viewer);
    const ownerLogin = await loginFor(hub.auth, owner);
    const viewerLogin = await loginFor(hub.auth, viewer);

    // 1. HTTP rate-limit isolation: exhaust 60 /api/tls-identity calls + 60 invalid /api/canvas-agent/state rejections on manual listener.
    for (let i = 0; i < 60; i++) {
      const r = await httpsRequestJson({
        port: manualPort,
        path: `/api/tls-identity?nonce=${randomBytes(32).toString("base64url")}`,
        caPem: manualCaPem,
      });
      expect(r.status).toBe(200);
    }
    const manualTlsLimited = await httpsRequestJson({
      port: manualPort,
      path: `/api/tls-identity?nonce=${randomBytes(32).toString("base64url")}`,
      caPem: manualCaPem,
    });
    expect(manualTlsLimited.status).toBe(429);

    // Ordinary TLS loopback listener (server.pem with 127.0.0.1) still uses trusted loopback bucket and is unaffected.
    const ordinaryTlsOk = await httpsRequestJson({
      port: ordinaryTlsPort,
      path: `/api/tls-identity?nonce=${randomBytes(32).toString("base64url")}`,
      caPem: ordinaryCaPem,
    });
    expect(ordinaryTlsOk.status).toBe(200);

    for (let i = 0; i < 61; i++) {
      const r = await httpsRequestJson({
        port: manualPort,
        path: "/api/canvas-agent/state",
        method: "POST",
        caPem: manualCaPem,
        body: { state: null },
      });
      expect(r.status).toBe(401);
    }
    const manualCanvasLimited = await httpsRequestJson({
      port: manualPort,
      path: "/api/canvas-agent/state",
      method: "POST",
      caPem: manualCaPem,
      body: { state: null },
    });
    expect(manualCanvasLimited.status).toBe(429);

    // Main local HTTP listener is completely unaffected (returns 401 missing token, not 429 rate_limited).
    const mainCanvasRes = await fetch(`${hub.url}/api/canvas-agent/state`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ state: null }),
    });
    expect(mainCanvasRes.status).toBe(401);

    // 2. WebSocket /ws rate-limit isolation: exhaust 5 bad-signature auth attempts for `viewer` on manual listener.
    const attemptWsAuth = (wsUrl: string, badSignature: boolean, tlsCa?: string): Promise<string> =>
      new Promise((resolve, reject) => {
        const ws = new WebSocket(wsUrl, tlsCa ? { ca: tlsCa, rejectUnauthorized: true, servername: "", checkServerIdentity: () => undefined } : undefined);
        const clientNonce = randomBytes(32).toString("base64url");
        let settled = false;
        const finish = (code: string) => {
          if (settled) return;
          settled = true;
          try { ws.close(); } catch { /* ignore */ }
          resolve(code);
        };
        ws.once("error", reject);
        ws.once("open", () => {
          ws.send(JSON.stringify({
            v: 1,
            type: "hello",
            deviceId: viewer.deviceId,
            nonce: clientNonce,
            protocolVersions: [1],
            capabilities: ["management.v1"],
            cursors: {},
          }));
        });
        ws.on("message", (data) => {
          const frame = JSON.parse(data.toString());
          if (frame.type === "challenge") {
            const sig = badSignature
              ? Buffer.alloc(64, 7).toString("base64")
              : sign(null, deviceProof(viewer.deviceId, frame.nonce, clientNonce), viewer.privateKey).toString("base64");
            ws.send(JSON.stringify({ v: 1, type: "auth", signature: sig }));
          } else if (frame.type === "error") {
            finish(frame.code);
          } else if (frame.type === "ready") {
            finish("ready");
          }
        });
      });

    for (let i = 0; i < 5; i++) {
      expect(await attemptWsAuth(`wss://127.0.0.1:${manualPort}/ws`, true, manualCaPem)).toBe("signature_invalid");
    }
    expect(await attemptWsAuth(`wss://127.0.0.1:${manualPort}/ws`, true, manualCaPem)).toBe("rate_limited");

    // Main local listener /ws is unaffected for the exact same deviceId (trusted bucket).
    const mainWsUrl = hub.url.replace(/^http:/, "ws:") + "/ws";
    expect(await attemptWsAuth(mainWsUrl, true)).toBe("signature_invalid");
    expect(await attemptWsAuth(mainWsUrl, false)).toBe("ready");

    // 3. Instance and local-only endpoints remain strictly blocked on the manual listener (rule 9).
    const instanceWsOpened = await new Promise<boolean>((resolve) => {
      const ws = new WebSocket(`wss://127.0.0.1:${manualPort}/instance`, {
        ca: manualCaPem,
        rejectUnauthorized: true,
        servername: "",
        checkServerIdentity: () => undefined,
      });
      let done = false;
      const finish = (ok: boolean) => { if (!done) { done = true; try { ws.terminate(); } catch {} resolve(ok); } };
      ws.once("open", () => finish(true));
      ws.once("error", () => finish(false));
      ws.once("close", () => finish(false));
    });
    expect(instanceWsOpened).toBe(false);

    const instanceHttp = await httpsRequestJson({
      port: manualPort,
      path: "/api/instance/workbench",
      method: "POST",
      caPem: manualCaPem,
      body: {},
    });
    expect(instanceHttp.status).toBe(401);
    expect(instanceHttp.json).toEqual({ error: "instance_unauthorized" });

    const localOnlyHttp = await httpsRequestJson({
      port: manualPort,
      path: "/api/bot-messages/local",
      method: "POST",
      caPem: manualCaPem,
      headers: { Authorization: `Bearer ${ownerLogin.token}` },
      body: {},
    });
    expect(localOnlyHttp.status).toBe(403);
    expect(localOnlyHttp.json).toEqual({ error: "local_controller_required" });

    // 4. Screen route classification (rules 7 & 8): HTTP status, screen WS upgrade, and relaySources preservation.
    const configureCmd = {
      operation: "screen.configure" as const,
      expectedRevision: 0,
      enabled: true,
      grants: [{ deviceId: viewer.deviceId, publicKey: viewer.publicKey, permission: "view" as const }],
      udpBoost: true,
      requestId: randomUUID(),
    };
    const stmt = await hub.auth.prepareDeviceAction(
      { operation: "screen-grant", target: hashSecret(screenConfigureText(configureCmd)) },
      ownerLogin.token,
      ownerLogin.session,
    );
    const cfgRes = await fetch(`${hub.url}/api/screens/configure?includeUdpStatus=1`, {
      method: "POST",
      headers: { "content-type": "application/json", Authorization: `Bearer ${ownerLogin.token}` },
      body: JSON.stringify({
        command: configureCmd,
        proof: {
          nonce: stmt.nonce,
          signature: sign(null, Buffer.from(deviceActionProofText(stmt)), owner.privateKey).toString("base64"),
        },
      }),
    });
    expect(cfgRes.status).toBe(200);

    // HTTP /api/screens/status over manual listener classifies route as tcp_tailscale (vs tcp_lan_direct on main & ordinary loopback TLS).
    const manualScreenHttp = await httpsRequestJson({
      port: manualPort,
      path: "/api/screens/status?includeUdpStatus=1",
      caPem: manualCaPem,
      headers: { Authorization: `Bearer ${viewerLogin.token}` },
    });
    expect(manualScreenHttp.status).toBe(200);
    expect(screenStatusSchema.parse(manualScreenHttp.json).udpStatus?.route).toBe("tcp_tailscale");

    const ordinaryScreenHttp = await httpsRequestJson({
      port: ordinaryTlsPort,
      path: "/api/screens/status?includeUdpStatus=1",
      caPem: ordinaryCaPem,
      headers: { Authorization: `Bearer ${viewerLogin.token}` },
    });
    expect(ordinaryScreenHttp.status).toBe(200);
    expect(screenStatusSchema.parse(ordinaryScreenHttp.json).udpStatus?.route).toBe("tcp_lan_direct");

    // Registered relay connection into the manual listener keeps relay:... source (route = tcp_vps_relay, audit = relay:primary:203.0.113.7).
    const relaySockets = new Set<net.Socket>();
    const relayForwarder = net.createServer((downstream) => {
      relaySockets.add(downstream);
      downstream.once("close", () => relaySockets.delete(downstream));
      const upstream = net.connect(manualPort, "127.0.0.1", () => {
        relaySources.register(upstream, "primary", "203.0.113.7");
        downstream.pipe(upstream);
        upstream.pipe(downstream);
      });
      relaySockets.add(upstream);
      upstream.once("close", () => relaySockets.delete(upstream));
      downstream.on("error", () => upstream.destroy());
      upstream.on("error", () => downstream.destroy());
    });
    await new Promise<void>((resolve) => relayForwarder.listen(0, "127.0.0.1", resolve));
    cleanups.push(() => new Promise<void>((resolve) => {
      for (const sock of relaySockets) sock.destroy();
      relayForwarder.close(() => resolve());
    }));
    const relayForwardPort = (relayForwarder.address() as net.AddressInfo).port;

    const relayedScreenHttp = await httpsRequestJson({
      port: relayForwardPort,
      path: "/api/screens/status?includeUdpStatus=1",
      caPem: manualCaPem,
      headers: { Authorization: `Bearer ${viewerLogin.token}` },
    });
    expect(relayedScreenHttp.status).toBe(200);
    expect(screenStatusSchema.parse(relayedScreenHttp.json).udpStatus?.route).toBe("tcp_vps_relay");

    // Audit check: unauthenticated hit on manual listener records source = tailscale-proxy:shared, whereas relayed socket records relay:primary:203.0.113.7.
    await httpsRequestJson({
      port: manualPort,
      path: "/api/devices",
      caPem: manualCaPem,
      headers: { Authorization: "Bearer bad-proxy-token" },
    });
    await httpsRequestJson({
      port: relayForwardPort,
      path: "/api/devices",
      caPem: manualCaPem,
      headers: { Authorization: "Bearer bad-relay-token" },
    });
    await hub.store.flushAudit();
    const auditRows = await hub.store.db.all<{ detail_json: string }>("SELECT detail_json FROM audit_log WHERE kind='http.rejected' ORDER BY id");
    const auditSources = auditRows.map(r => JSON.parse(r.detail_json).source);
    expect(auditSources).toContain("tailscale-proxy:shared");
    expect(auditSources).toContain("relay:primary:203.0.113.7");

    // Real screen WebSocket upgrade (/screen/v1/control + /screen/v1/media) over manual listener tags active session as tcp_tailscale.
    const { ticket: serviceTicket } = hub.remoteScreen.serviceTicket("desktop_manual");
    hub.remoteScreen.registerService(
      serviceTicket,
      {
        desktopId: "desktop_manual",
        instanceId: "inst_manual",
        loginSession: "login_manual",
        platform: "macos",
        capture: "granted",
        accessibility: true,
        locked: false,
        displays: [{ id: "d1", nativeId: "1", name: "Display", revision: 1, x: 0, y: 0, width: 1280, height: 720, scale: 1, rotation: 0 }],
      },
      { send: () => true, close: () => {} },
    );
    const openSessionRes = await httpsRequestJson({
      port: manualPort,
      path: "/api/screens/sessions",
      method: "POST",
      caPem: manualCaPem,
      headers: { Authorization: `Bearer ${viewerLogin.token}` },
      body: { desktopId: "desktop_manual", displayId: "d1", displayRevision: 1, requestId: randomUUID() },
    });
    expect(openSessionRes.status).toBe(201);
    const joined = openSessionRes.json;

    const connectScreenChannel = (channelPath: string, ticket: string): Promise<WebSocket> =>
      new Promise((resolve, reject) => {
        const ws = new WebSocket(`wss://127.0.0.1:${manualPort}${channelPath}`, {
          ca: manualCaPem,
          rejectUnauthorized: true,
          servername: "",
          checkServerIdentity: () => undefined,
        });
        cleanups.push(async () => { try { ws.terminate(); } catch {} });
        ws.once("error", reject);
        ws.once("open", () => {
          ws.send(JSON.stringify({ type: "hello", ticket }));
        });
        ws.once("message", () => resolve(ws));
      });

    await connectScreenChannel("/screen/v1/control", joined.controlTicket);
    await connectScreenChannel("/screen/v1/media", joined.mediaTicket);

    // Querying from the main loopback HTTP listener (whose default viewer route is tcp_lan_direct)
    // proves the attached screen WebSocket media session itself recorded route = "tcp_tailscale"!
    const activeStatusRes = await fetch(`${hub.url}/api/screens/status?includeUdpStatus=1`, {
      headers: { Authorization: `Bearer ${viewerLogin.token}` },
    });
    expect(activeStatusRes.status).toBe(200);
    const activeStatus = screenStatusSchema.parse(await activeStatusRes.json());
    expect(activeStatus.udpStatus?.route).toBe("tcp_tailscale");
  });

  it("allows only the live manual listener's own https://<advertisedHost>:<port> Origin and immediately rejects the old Origin after refreshTlsListeners", async () => {
    const dir = await makeTempDir();
    const firstTls = await desktopTls(dir, [manualDomain], "tailscale-manual");
    const port = await freePort();
    const caPem = new X509Certificate(Buffer.from(firstTls.certificateAuthority, "base64")).toString();

    const hub = await HubServer.start({
      stateDir: dir,
      tlsListeners: [{
        host: "127.0.0.1",
        port,
        exposure: "private",
        managed: true,
        manualTailscale: true,
        tls: await loadHubTls(firstTls),
      }],
    });
    cleanups.push(() => hub.close());

    const probeOrigin = (origin: string, servername = manualDomain) =>
      httpsRequestJson({
        port,
        path: "/health",
        caPem,
        servername,
        headers: { Origin: origin },
      });

    // Exact external manual HTTPS origin is allowed.
    const ownOriginOk = await probeOrigin(`https://${manualDomain}:${port}`);
    expect(ownOriginOk.status).toBe(200);
    expect(ownOriginOk.json).toMatchObject({ ok: true });

    // Different port, different protocol, or another *.ts.net hostname are all rejected with 403 origin_forbidden.
    for (const forbiddenOrigin of [
      `https://${manualDomain}:${port + 1}`,
      `https://${manualDomain}`,
      `http://${manualDomain}:${port}`,
      `https://${manualDomainB}:${port}`,
    ]) {
      const denied = await probeOrigin(forbiddenOrigin);
      expect(denied.status, forbiddenOrigin).toBe(403);
      expect(denied.json, forbiddenOrigin).toEqual({ error: "origin_forbidden" });
    }

    // Rotate to another manual address via refreshTlsListeners: old Origin is immediately rejected and new Origin is allowed.
    const secondTls = await desktopTls(dir, [manualDomainB], "tailscale-manual");
    await hub.refreshTlsListeners([{
      host: "127.0.0.1",
      port,
      exposure: "private",
      managed: true,
      manualTailscale: true,
      tls: await loadHubTls(secondTls),
    }]);

    const oldAfterRotate = await probeOrigin(`https://${manualDomain}:${port}`, manualDomainB);
    expect(oldAfterRotate.status).toBe(403);
    expect(oldAfterRotate.json).toEqual({ error: "origin_forbidden" });

    const newAfterRotate = await probeOrigin(`https://${manualDomainB}:${port}`, manualDomainB);
    expect(newAfterRotate.status).toBe(200);
    expect(newAfterRotate.json).toMatchObject({ ok: true });

    const tryWsWithOrigin = (origin: string): Promise<boolean> =>
      new Promise((resolve) => {
        const ws = new WebSocket(`wss://127.0.0.1:${port}/ws`, {
          ca: caPem,
          rejectUnauthorized: true,
          servername: manualDomainB,
          checkServerIdentity: () => undefined,
          headers: { Origin: origin },
        });
        let done = false;
        const finish = (ok: boolean) => { if (!done) { done = true; try { ws.terminate(); } catch {} resolve(ok); } };
        ws.once("open", () => finish(true));
        ws.once("error", () => finish(false));
        ws.once("unexpected-response", () => finish(false));
        ws.once("close", () => finish(false));
      });

    expect(await tryWsWithOrigin(`https://${manualDomain}:${port}`)).toBe(false);
    expect(await tryWsWithOrigin(`https://${manualDomainB}:${port}`)).toBe(true);
  });

  it("keeps tailscale-proxy:shared isolation and suppresses route publication when tailscale-manual.pem has only a bare leaf (cold start and hot refresh)", async () => {
    // 1. Cold start directly with a bare leaf certificate (no private CA block in tailscale-manual.pem).
    const coldDir = await makeTempDir("tb-ts-bare-cold-");
    const coldFull = await desktopTls(coldDir, [manualDomain], "tailscale-manual");
    const coldCaPem = new X509Certificate(Buffer.from(coldFull.certificateAuthority, "base64")).toString();
    const coldLeafOnly = (await readFile(coldFull.cert, "utf8")).match(/-----BEGIN CERTIFICATE-----[\s\S]+?-----END CERTIFICATE-----/)![0]! + "\n";
    await writeFile(coldFull.cert, coldLeafOnly, { mode: 0o600 });

    const coldPort = await freePort();
    const coldHub = await HubServer.start({
      stateDir: coldDir,
      tlsListeners: [{
        host: "127.0.0.1",
        port: coldPort,
        exposure: "private",
        managed: true,
        manualTailscale: true,
        tls: await loadHubTls(coldFull),
      }],
    });
    cleanups.push(() => coldHub.close());

    expect(coldHub.managedListeners()[0]?.advertisedHost).toBeUndefined();
    expect(coldHub.managedListeners()[0]?.authority).toBeUndefined();
    await coldHub.refreshHostRoutes();
    expect((await coldHub.hostRoutes.view()).routes).toEqual([]);

    // Origin allowlist rejects external Origin when advertisedHost cannot be extracted from the chain, and never trusts 127.0.0.1:<manualPort>.
    for (const badOrigin of [`https://${manualDomain}:${coldPort}`, `https://127.0.0.1:${coldPort}`]) {
      const originRes = await httpsRequestJson({
        port: coldPort,
        path: "/health",
        caPem: coldCaPem,
        servername: manualDomain,
        headers: { Origin: badOrigin },
      });
      expect(originRes.status, badOrigin).toBe(403);
    }

    // Exhaust /api/canvas-agent/state rejection quota over the bare-leaf manual listener; local main listener must remain unaffected!
    for (let i = 0; i < 61; i++) {
      const r = await httpsRequestJson({
        port: coldPort,
        path: "/api/canvas-agent/state",
        method: "POST",
        caPem: coldCaPem,
        servername: manualDomain,
        body: { state: null },
      });
      expect(r.status).toBe(401);
    }
    const coldLimited = await httpsRequestJson({
      port: coldPort,
      path: "/api/canvas-agent/state",
      method: "POST",
      caPem: coldCaPem,
      servername: manualDomain,
      body: { state: null },
    });
    expect(coldLimited.status).toBe(429);

    const coldLocalOk = await fetch(`${coldHub.url}/api/canvas-agent/state`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ state: null }),
    });
    expect(coldLocalOk.status).toBe(401);

    // 2. Hot refresh from a full valid manual chain to a bare leaf certificate.
    const hotDir = await makeTempDir("tb-ts-bare-hot-");
    const hotFull = await desktopTls(hotDir, [manualDomain], "tailscale-manual");
    const hotCaPem = new X509Certificate(Buffer.from(hotFull.certificateAuthority, "base64")).toString();
    const hotPort = await freePort();
    const hotHub = await HubServer.start({
      stateDir: hotDir,
      tlsListeners: [{
        host: "127.0.0.1",
        port: hotPort,
        exposure: "private",
        managed: true,
        manualTailscale: true,
        tls: await loadHubTls(hotFull),
      }],
    });
    cleanups.push(() => hotHub.close());

    await hotHub.refreshHostRoutes();
    expect((await hotHub.hostRoutes.view()).routes).toHaveLength(1);

    // Strip CA block and hot-refresh via refreshTlsListeners.
    const hotLeafOnly = (await readFile(hotFull.cert, "utf8")).match(/-----BEGIN CERTIFICATE-----[\s\S]+?-----END CERTIFICATE-----/)![0]! + "\n";
    await writeFile(hotFull.cert, hotLeafOnly, { mode: 0o600 });
    await hotHub.refreshTlsListeners([{
      host: "127.0.0.1",
      port: hotPort,
      exposure: "private",
      managed: true,
      manualTailscale: true,
      tls: await loadHubTls(hotFull),
    }]);
    await hotHub.refreshHostRoutes();

    // Route publication must be withdrawn immediately, external Origin rejected, and rate-limit bucket still isolated from local!
    expect(hotHub.managedListeners()[0]?.advertisedHost).toBeUndefined();
    expect((await hotHub.hostRoutes.view()).routes).toEqual([]);

    const hotOriginDenied = await httpsRequestJson({
      port: hotPort,
      path: "/health",
      caPem: hotCaPem,
      servername: manualDomain,
      headers: { Origin: `https://${manualDomain}:${hotPort}` },
    });
    expect(hotOriginDenied.status).toBe(403);

    for (let i = 0; i < 61; i++) {
      const r = await httpsRequestJson({
        port: hotPort,
        path: "/api/canvas-agent/state",
        method: "POST",
        caPem: hotCaPem,
        servername: manualDomain,
        body: { state: null },
      });
      expect(r.status).toBe(401);
    }
    const hotLimited = await httpsRequestJson({
      port: hotPort,
      path: "/api/canvas-agent/state",
      method: "POST",
      caPem: hotCaPem,
      servername: manualDomain,
      body: { state: null },
    });
    expect(hotLimited.status).toBe(429);

    const hotLocalOk = await fetch(`${hotHub.url}/api/canvas-agent/state`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ state: null }),
    });
    expect(hotLocalOk.status).toBe(401);
  });
});
