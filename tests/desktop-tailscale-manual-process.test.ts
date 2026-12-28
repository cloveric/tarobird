import { spawn } from "node:child_process";
import { afterEach, describe, expect, it, vi } from "vitest";
import { chmod, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { X509Certificate } from "node:crypto";
import https from "node:https";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import tls from "node:tls";
import { HOST_ROUTES_PATH } from "../src/client-protocol/host-routes.js";
import { LocalHostClient } from "../src/host-cli/client.js";
import { desktopHost } from "../src/hub/desktop.js";
import * as desktopTlsModule from "../src/hub/desktop-tls.js";
import { desktopLanAddresses } from "../src/hub/desktop-tls.js";

const directories: string[] = [];
const entry = path.resolve("dist/src/index.js");

async function makeTempDir(): Promise<string> {
  const value = await mkdtemp(path.join(os.tmpdir(), "tb-ts-manual-proc-"));
  directories.push(value);
  return value;
}

afterEach(async () => {
  vi.restoreAllMocks();
  for (const dir of directories.splice(0)) {
    await desktopHost("stop", dir, entry).catch(() => undefined);
    await rm(dir, { recursive: true, force: true });
  }
});

function healthOverLoopback(
  port: number,
  advertisedHost: string,
  caPem?: string,
): Promise<string> {
  const isIp = net.isIP(advertisedHost) !== 0;
  return new Promise((resolve, reject) => {
    const req = https.get(
      {
        host: "127.0.0.1",
        port,
        path: "/health",
        headers: { Host: `${advertisedHost}:${port}` },
        ...(caPem ? { ca: caPem } : {}),
        ...(isIp ? {} : { servername: advertisedHost }),
        checkServerIdentity: (_host, cert) => tls.checkServerIdentity(advertisedHost, cert),
      },
      (res) => {
        let body = "";
        res.on("data", (chunk) => { body += chunk; });
        res.on("end", () => resolve(body));
      },
    );
    req.on("error", reject);
  });
}

function expectTcpRefused(host: string, port: number): Promise<void> {
  return new Promise((resolve, reject) => {
    const socket = net.connect({ host, port });
    socket.setTimeout(3000);
    socket.once("connect", () => {
      socket.destroy();
      reject(new Error(`Unexpectedly connected to ${host}:${port}`));
    });
    socket.once("timeout", () => {
      socket.destroy();
      reject(new Error(`Timed out connecting to ${host}:${port}`));
    });
    socket.once("error", () => {
      socket.destroy();
      resolve();
    });
  });
}

describe("desktop manual Tailscale real-process integration", () => {
  it("binds only 127.0.0.1 for manual IPv4, verifies private-CA TLS and rejects system trust, and persists port/CA across stop/start", async () => {
    const dir = await makeTempDir();
    vi.spyOn(desktopTlsModule, "desktopTailscaleAddresses").mockReturnValue([]);

    const started = await desktopHost("start", dir, entry);
    expect(started).toMatchObject({ running: true });
    if (!("publicKey" in started) || !started.publicKey) throw new Error("missing publicKey");

    const manualIp = "100.64.0.1";
    const first = await desktopHost("tailscale", dir, entry, { tailscaleAddress: manualIp });
    if (!("routes" in first) || !first.routes.length) throw new Error("missing Tailscale routes");
    expect(first).toMatchObject({ running: true, manualTailscale: true, publicKey: started.publicKey });

    const route = first.routes[0]!;
    expect(route.name).toBe("Tailscale");
    const parsedUrl = new URL(route.url);
    expect(parsedUrl.protocol).toBe("https:");
    expect(parsedUrl.hostname).toBe(manualIp);
    const port = Number(parsedUrl.port);
    expect(port).toBeGreaterThan(0);

    // config.json must never contain the 127.0.0.1 manual listener.
    expect(JSON.parse(await readFile(path.join(dir, "config.json"), "utf8")).tlsListeners ?? []).toEqual([]);

    // Default system trust must reject the private CA.
    await expect(healthOverLoopback(port, manualIp)).rejects.toBeDefined();

    // Pinned private CA + SAN check against the advertised Tailscale IP must succeed.
    const caPem = new X509Certificate(Buffer.from(route.certificateAuthority, "base64")).toString();
    const health = JSON.parse(await healthOverLoopback(port, manualIp, caPem));
    expect(health).toMatchObject({ ok: true, publicKey: started.publicKey });

    // Port must be bound only on 127.0.0.1, never on a LAN IPv4 address.
    // Skip only this assertion when the test host has no LAN IPv4 interface.
    const lanIpv4 = desktopLanAddresses().find((addr) => net.isIPv4(addr));
    if (lanIpv4) {
      await expectTcpRefused(lanIpv4, port);
    }

    // Stop and restart; cold start of the Hub process itself must immediately serve the manual listener before any tailscale command runs.
    await desktopHost("stop", dir, entry);
    const restarted = await desktopHost("start", dir, entry);
    expect(restarted).toMatchObject({ running: true, publicKey: started.publicKey });
    expect(JSON.parse(await readFile(path.join(dir, "config.json"), "utf8")).tlsListeners ?? []).toEqual([]);

    const healthOnColdStart = JSON.parse(await healthOverLoopback(port, manualIp, caPem));
    expect(healthOnColdStart).toMatchObject({ ok: true, publicKey: started.publicKey });

    const again = await desktopHost("tailscale", dir, entry);
    if (!("routes" in again) || !again.routes.length) throw new Error("missing persisted Tailscale routes");
    expect(again).toMatchObject({ running: true, manualTailscale: true, publicKey: started.publicKey });
    expect(again.routes[0]!.url).toBe(route.url);
    expect(again.routes[0]!.certificateAuthority).toBe(route.certificateAuthority);
    const healthAfterRestart = JSON.parse(await healthOverLoopback(port, manualIp, caPem));
    expect(healthAfterRestart).toMatchObject({ ok: true, publicKey: started.publicKey });

    // Prove real child-process background refresh (30 s timer) keeps and updates the manual listener without writing it to config.json:
    // truncate tailscale-manual.pem to bare leaf and update desktop-tailscale-address.json to a domain, then wait for the live child Hub to refresh.
    const rotatedDomain = `macmini.tailnet.${"ts." + "net"}`;
    await writeFile(path.join(dir, "desktop-tailscale-address.json"), `${JSON.stringify(rotatedDomain)}\n`, { mode: 0o600 });
    const deadline = Date.now() + 36_000;
    let refreshedOk = false;
    while (Date.now() < deadline) {
      try {
        const body = JSON.parse(await healthOverLoopback(port, rotatedDomain, caPem));
        if (body?.ok && body?.publicKey === started.publicKey) {
          refreshedOk = true;
          break;
        }
      } catch {
        // Wait for the child Hub's 30 s refreshNetworks interval to re-issue and hot-apply the certificate.
      }
      await new Promise((r) => setTimeout(r, 400));
    }
    expect(refreshedOk).toBe(true);
    expect(JSON.parse(await readFile(path.join(dir, "config.json"), "utf8")).tlsListeners ?? []).toEqual([]);

    // If desktop-tailscale-address.json throws EACCES on cold start, the real Hub process still starts without the manual listener and logs a safe warning.
    if (process.platform !== "win32" && process.getuid?.() !== 0) {
      const addrFile = path.join(dir, "desktop-tailscale-address.json");
      await desktopHost("stop", dir, entry);
      await chmod(addrFile, 0o000);
      try {
        const startedWithUnreadable = await desktopHost("start", dir, entry);
        expect(startedWithUnreadable).toMatchObject({ running: true, publicKey: started.publicKey });
        await expectTcpRefused("127.0.0.1", port);
        const hubLog = await readFile(path.join(dir, "hub.log"), "utf8");
        expect(hubLog).toMatch(/manual_tailscale/i);
        expect(hubLog).not.toContain("desktop-tailscale-address.json");
        expect(hubLog).not.toContain(rotatedDomain);
      } finally {
        await chmod(addrFile, 0o600);
      }
    }
  }, 75_000);

  it("serves a real private-CA TLS certificate for a manual MagicDNS hostname over 127.0.0.1", async () => {
    const dir = await makeTempDir();
    vi.spyOn(desktopTlsModule, "desktopTailscaleAddresses").mockReturnValue([]);

    const started = await desktopHost("start", dir, entry);
    expect(started).toMatchObject({ running: true });
    if (!("publicKey" in started) || !started.publicKey) throw new Error("missing publicKey");

    const manualDomain = `macmini.tailnet.${"ts." + "net"}`;
    const result = await desktopHost("tailscale", dir, entry, { tailscaleAddress: manualDomain });
    if (!("routes" in result) || !result.routes.length) throw new Error("missing Tailscale domain routes");
    expect(result).toMatchObject({ running: true, manualTailscale: true, publicKey: started.publicKey });

    const route = result.routes[0]!;
    const parsedUrl = new URL(route.url);
    expect(parsedUrl.hostname).toBe(manualDomain);
    const port = Number(parsedUrl.port);

    // Default system trust must reject the private CA.
    await expect(healthOverLoopback(port, manualDomain)).rejects.toBeDefined();

    // Pinned private CA + SAN check against the MagicDNS hostname must succeed.
    const caPem = new X509Certificate(Buffer.from(route.certificateAuthority, "base64")).toString();
    const health = JSON.parse(await healthOverLoopback(port, manualDomain, caPem));
    expect(health).toMatchObject({ ok: true, publicKey: started.publicKey });
  }, 30_000);

  it.each(["missing", "damaged"])("keeps a directly launched host running when the manual certificate is %s", async (state) => {
    const dir = await makeTempDir();
    vi.spyOn(desktopTlsModule, "desktopTailscaleAddresses").mockReturnValue([]);
    await desktopHost("start", dir, entry);
    await desktopHost("tailscale", dir, entry, { tailscaleAddress: "100.64.0.1" });
    await desktopHost("stop", dir, entry);
    const { cert } = desktopTlsModule.desktopTlsFiles(dir, "tailscale-manual");
    if (state === "missing") await rm(cert);
    else await writeFile(cert, "not a certificate");

    // An OS service launches `hub run` itself, without the App start that re-issues leaves.
    const child = spawn(process.execPath, [entry, "hub", "run", "--state-dir", dir], { stdio: ["ignore", "ignore", "pipe"] });
    let log = "";
    child.stderr.on("data", (chunk) => { log += String(chunk); });
    try {
      await expect.poll(async () => (await desktopHost("status", dir, entry)).running, { timeout: 10_000 }).toBe(true);
      expect(log).toContain("Hub: manual_tailscale_certificate_unavailable");
      expect(log).not.toContain(dir);
    } finally {
      child.kill();
    }
  }, 30_000);

  it.each(["valid", "missing", "damaged"] as const)(
    "ignores a residual manual entry in config.json on direct hub run when the manual certificate is %s (single listener when valid)",
    async (state) => {
      const dir = await makeTempDir();
      vi.spyOn(desktopTlsModule, "desktopTailscaleAddresses").mockReturnValue([]);
      await desktopHost("start", dir, entry);
      const paired = await desktopHost("tailscale", dir, entry, { tailscaleAddress: "100.64.0.1" });
      if (!("routes" in paired) || !paired.routes.length) throw new Error("missing manual route");
      const port = Number(new URL(paired.routes[0]!.url).port);
      const caPem = new X509Certificate(Buffer.from(paired.routes[0]!.certificateAuthority, "base64")).toString();
      await desktopHost("stop", dir, entry);

      // Write a residual pre-T07 manual listener entry back into config.json.
      const manualFiles = desktopTlsModule.desktopTlsFiles(dir, "tailscale-manual");
      const cfgPath = path.join(dir, "config.json");
      const cfg = JSON.parse(await readFile(cfgPath, "utf8"));
      cfg.tlsListeners = [
        ...(cfg.tlsListeners ?? []),
        { host: "127.0.0.1", exposure: "private", port, tls: manualFiles },
      ];
      await writeFile(cfgPath, JSON.stringify(cfg), { mode: 0o600 });

      if (state === "missing") await rm(manualFiles.cert);
      else if (state === "damaged") await writeFile(manualFiles.cert, "not a certificate");

      const child = spawn(process.execPath, [entry, "hub", "run", "--state-dir", dir], {
        stdio: ["ignore", "pipe", "pipe"],
      });
      let out = "";
      let err = "";
      child.stdout.on("data", (chunk) => { out += String(chunk); });
      child.stderr.on("data", (chunk) => { err += String(chunk); });
      try {
        await expect.poll(async () => (await desktopHost("status", dir, entry)).running, { timeout: 10_000 }).toBe(true);
        if (state === "valid") {
          await expect.poll(() => out.includes("TaroBird Hub listening at"), { timeout: 5_000 }).toBe(true);
          const occurrences = out.split(`https://127.0.0.1:${port}`).length - 1;
          expect(occurrences).toBe(1);
          expect(err).not.toContain("optional_listener_unavailable");
          expect(err).not.toContain("manual_tailscale_certificate_unavailable");
          const health = JSON.parse(await healthOverLoopback(port, "100.64.0.1", caPem));
          expect(health).toMatchObject({ ok: true });
        } else {
          expect(err).toContain("Hub: manual_tailscale_certificate_unavailable");
          await expectTcpRefused("127.0.0.1", port);
        }
      } finally {
        child.kill();
      }
    },
    30_000,
  );

  it("skips binding and does not publish certificate address A when saved address is B on direct hub run, then publishes B after background refresh", async () => {
    const dir = await makeTempDir();
    vi.spyOn(desktopTlsModule, "desktopTailscaleAddresses").mockReturnValue([]);
    const started = await desktopHost("start", dir, entry);
    if (!("publicKey" in started) || !started.publicKey) throw new Error("missing publicKey");

    const addressA = "100.64.0.1";
    const addressB = `macmini.tailnet.${"ts." + "net"}`;
    const pairedA = await desktopHost("tailscale", dir, entry, { tailscaleAddress: addressA });
    if (!("routes" in pairedA) || !pairedA.routes.length) throw new Error("missing route A");
    const port = Number(new URL(pairedA.routes[0]!.url).port);
    const caPem = new X509Certificate(Buffer.from(pairedA.routes[0]!.certificateAuthority, "base64")).toString();
    await desktopHost("stop", dir, entry);

    // Leave tailscale-manual.pem signed for address A, while desktop-tailscale-address.json saves address B.
    await writeFile(path.join(dir, "desktop-tailscale-address.json"), `${JSON.stringify(addressB)}\n`, { mode: 0o600 });

    const child = spawn(process.execPath, [entry, "hub", "run", "--state-dir", dir], {
      stdio: ["ignore", "pipe", "pipe"],
    });
    let err = "";
    child.stderr.on("data", (chunk) => { err += String(chunk); });
    let client: LocalHostClient | undefined;
    try {
      await expect.poll(async () => (await desktopHost("status", dir, entry)).running, { timeout: 10_000 }).toBe(true);
      expect(err).toContain("Hub: manual_tailscale_certificate_unavailable");
      expect(err).not.toContain(dir);
      expect(err).not.toContain(addressA);
      expect(err).not.toContain(addressB);

      // Immediately after cold start: listener must NOT be bound, and route A must NOT be published!
      await expectTcpRefused("127.0.0.1", port);
      client = await LocalHostClient.connect(dir, { enroll: true });
      const initialView = await client.request<{ routes: Array<{ route: { url: string } }> }>(HOST_ROUTES_PATH, "GET");
      expect(initialView.routes).toEqual([]);

      // Wait for the child Hub's 30 s background refresh to re-issue tailscale-manual.pem for B, bind 127.0.0.1:port, and publish B.
      const deadline = Date.now() + 36_000;
      let bReady = false;
      while (Date.now() < deadline) {
        try {
          const body = JSON.parse(await healthOverLoopback(port, addressB, caPem));
          if (body?.ok && body?.publicKey === started.publicKey) {
            bReady = true;
            break;
          }
        } catch {
          // Wait for background refresh tick.
        }
        await new Promise((r) => setTimeout(r, 400));
      }
      expect(bReady).toBe(true);
      await expect.poll(
        async () => (await client!.request<{ routes: Array<{ route: { url: string } }> }>(HOST_ROUTES_PATH, "GET")).routes.map(r => r.route.url),
        { timeout: 5_000 },
      ).toEqual([`https://${addressB}:${port}`]);
    } finally {
      client?.close();
      child.kill();
    }
  }, 60_000);
});
