import { X509Certificate } from "node:crypto";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import https from "node:https";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import tls from "node:tls";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import WebSocket from "ws";
import * as desktopTls from "../src/hub/desktop-tls.js";
import { isDesktopListener, refreshDesktopHostNetworks } from "../src/hub/desktop.js";
import { selfCheckNetworkRoute } from "../src/hub/desktop-network.js";
import { HubServer } from "../src/hub/server.js";
import { loadHubTls } from "../src/hub/tls.js";

// A real Hub, its real listener and certificate. Only the other app is a
// stand-in: like Surge or userspace tailscaled, it accepts a peer's connection
// and opens its own one to the same service on 127.0.0.1. No tailnet is involved.
describe.each([
  ["100.64.0.1", ["100", "64", "0", "2"].join(".")],
  ["host.example.ts.net", "other.example.ts.net"],
] as const)("userspace peer %s", (typed, other) => {
  let root: string, hub: HubServer, port: number, certificateAuthority: string, tunnel: net.Server;
  const open = new Set<net.Socket>();
  const listen = (server: net.Server) => new Promise<number>(resolve => server.listen(0, "127.0.0.1", () => resolve((server.address() as net.AddressInfo).port)));
  async function apply(listeners: Parameters<Parameters<typeof refreshDesktopHostNetworks>[1]>[0]) {
    await hub.refreshTlsListeners(await Promise.all(listeners.map(async listener => ({ ...listener, managed: isDesktopListener(root, listener), tls: await loadHubTls(listener.tls) }))));
  }
  beforeEach(async () => {
    vi.spyOn(desktopTls, "desktopTailscaleAddresses").mockReturnValue([]);
    vi.spyOn(desktopTls, "desktopLanAddresses").mockReturnValue([]);
    root = await mkdtemp(path.join(os.tmpdir(), "tb-typed-tailscale-"));
    hub = await HubServer.start({ stateDir: root });
    const files = await desktopTls.desktopTls(root, [typed], "tailnet");
    certificateAuthority = files.certificateAuthority;
    for (let attempt = 0; attempt < 4; attempt++) {
      const probe = net.createServer(); port = await listen(probe); await new Promise(resolve => probe.close(resolve));
      await writeFile(path.join(root, "config.json"), JSON.stringify({ host: "127.0.0.1", port: 8788, tlsListeners: [{ host: "127.0.0.1", exposure: "private", port, tls: { cert: files.cert, key: files.key } }] }));
      await rm(path.join(root, "desktop-network-port.json"), { force: true });
      await refreshDesktopHostNetworks(root, apply); await hub.refreshHostRoutes();
      if (hub.managedListeners()[0]?.listening) break;
    }
    tunnel = net.createServer(peer => {
      const local = net.connect(port, "127.0.0.1");
      for (const socket of [peer, local]) { open.add(socket); socket.on("error", () => undefined); socket.on("close", () => { peer.destroy(); local.destroy(); open.delete(socket); }); }
      peer.pipe(local).pipe(peer);
    });
  });
  afterEach(async () => {
    vi.restoreAllMocks(); for (const socket of open) socket.destroy();
    await new Promise(resolve => tunnel.close(resolve)); await hub.close(); await rm(root, { recursive: true, force: true });
  });
  /** What a phone does: dial the typed address, trust only the CA from the code. */
  const asPeer = (at: number, address: string = typed) => ({ host: "127.0.0.1", port: at, agent: false as const, ca: new X509Certificate(Buffer.from(certificateAuthority, "base64")).toString(), timeout: 5000,
    checkServerIdentity: (_host: string, peer: tls.PeerCertificate) => tls.checkServerIdentity(address, peer) });
  function request(send: typeof https.request | typeof http.request, options: https.RequestOptions, body?: unknown): Promise<{ status: number; body: any }> {
    return new Promise((resolve, reject) => {
      const call = send({ ...options, method: body ? "POST" : "GET", headers: body ? { "Content-Type": "application/json" } : {} }, response => {
        let text = ""; response.on("data", chunk => { text += chunk; }); response.on("end", () => resolve({ status: response.statusCode!, body: JSON.parse(text) }));
      });
      call.on("error", reject); call.on("timeout", () => call.destroy(new Error("fixture_timeout"))); call.end(body && JSON.stringify(body));
    });
  }

  it("lets a peer that arrives through the other app reach the Hub under the typed address", async () => {
    const at = await listen(tunnel);
    expect(await request(https.request, { ...asPeer(at), path: "/health" })).toMatchObject({ status: 200, body: { ok: true, publicKey: hub.auth.publicKey } });
    await expect(request(https.request, { ...asPeer(at, other), path: "/health" })).rejects.toMatchObject({ code: "ERR_TLS_CERT_ALTNAME_INVALID" });
    // Bound on loopback, published as the typed address, checked where it is served.
    expect(JSON.parse(await readFile(path.join(root, "config.json"), "utf8")).tlsListeners.map((listener: { host: string }) => listener.host)).toEqual(["127.0.0.1"]);
    const url = `https://${typed}:${port}`, view = await hub.hostRoutes.view();
    expect(view.routes).toEqual([{ source: "managed", route: { name: "Tailscale", url, certificateAuthority } }]);
    expect(hub.hostRoutes.isListeningManagedDirect(view.routes[0]!.route)).toBe(true);
    expect(view.local).toEqual({ lan: { enabled: false, listening: false }, tailscale: { enabled: true, listening: true } });
    expect((await hub.hostRoutes.selfCheck()).results).toEqual([{ url, name: "Tailscale", port, ok: true, reason: "ok", conflict: false }]);
    expect(await selfCheckNetworkRoute({ url: `https://${other}:${port}`, certificateAuthority, publicKey: hub.auth.publicKey, dialAddress: "127.0.0.1", inspectTailscaleServe: async () => ({ available: false, reason: "missing" }) }))
      .toMatchObject({ ok: false, reason: "certificate_san_mismatch" });
  });

  it("treats those peers as remote callers although they arrive from 127.0.0.1", async () => {
    const at = await listen(tunnel), pair = vi.spyOn(hub.auth, "pairInvited"), identity = vi.spyOn(hub.auth, "tlsIdentity");
    const sources = (spy: { mock: { calls: unknown[][] } }) => spy.mock.calls.map(call => call.at(-1));
    await request(https.request, { ...asPeer(at), path: `/api/tls-identity?nonce=${"n".repeat(43)}` });
    await request(https.request, { ...asPeer(at), path: "/api/pair" }, {});
    // This computer's own App keeps its own, separate allowance.
    await request(http.request, { host: "127.0.0.1", port: Number(new URL(hub.url).port), agent: false, path: "/api/pair" }, {});
    expect(sources(identity)).toEqual(["tailnet:shared"]);
    expect(sources(pair)).toEqual(["tailnet:shared", "127.0.0.1"]);
    // The local instance API stays closed on this listener.
    const socket = new WebSocket(`wss://127.0.0.1:${at}/instance`, asPeer(at));
    await expect(new Promise((resolve, reject) => { socket.on("open", resolve); socket.on("error", reject); })).rejects.toThrow();
  });
});
