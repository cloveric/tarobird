import { execFileSync } from "node:child_process";
import { mkdir, mkdtemp, readFile, realpath, rm, stat, writeFile } from "node:fs/promises";
import { request } from "node:https";
import { createServer, type Server } from "node:net";
import os from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { afterEach, describe, expect, it } from "vitest";
import { WebSocket } from "ws";
import { OWN_RELAY_CAPABILITY, OWN_RELAY_PATH, ownRelayAddress, ownRelayCommandSchema, ownRelayProofText, ownRelayViewSchema, type OwnRelayCommand } from "../src/client-protocol/own-relay.js";
import { SERVER_CAPABILITIES } from "../src/client-protocol/index.js";
import { hashSecret } from "../src/hub/auth.js";
import { acceptedOwnRelayChain, OWN_RELAY_STATE_DIR, ownRelayPortState, type OwnRelayPortState, type OwnRelayStatus } from "../src/hub/own-relay.js";
import { HubServer } from "../src/hub/server.js";
import { createOwnRelayKeys, ownRelayId, ownRelayLine } from "../src/relay/own-relay-setup.js";
import { RelayServer } from "../src/relay/server.js";
import type { Route } from "../src/client-protocol/routes.js";
import { signedDeviceAction } from "./helpers/device-actions.js";
import { deviceFields, enrollTrusted, loginFor, testDevice, type TestDevice } from "./helpers/pairing-invite.js";

const cleanups: Array<() => Promise<unknown>> = [];
afterEach(async () => { while (cleanups.length) await cleanups.pop()!(); });
async function until(condition: () => boolean | Promise<boolean>, what: string) {
  for (const deadline = Date.now() + 15_000; Date.now() < deadline;) { if (await condition()) return; await delay(20); }
  throw new Error(`Timed out: ${what}`);
}
async function folder() {
  const root = await realpath(await mkdtemp(path.join(os.tmpdir(), "tarobird-own-relay-")));
  cleanups.push(() => rm(root, { recursive: true, force: true }));
  return root;
}
const openssl = (cwd: string, ...args: string[]) => execFileSync("openssl", args, { cwd, stdio: ["ignore", "pipe", "ignore"] }).toString();

/** Stands in for the public certificate authority. */
async function authority(root: string, name = "ca") {
  openssl(root, "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-keyout", `${name}.key`, "-out", `${name}.pem`, "-days", "30", "-subj", `/CN=Public ${name}`, "-addext", "keyUsage=critical,keyCertSign");
  const certificate = await readFile(path.join(root, `${name}.pem`), "utf8");
  const sign = async (csr: string, names: string, days = 7) => {
    await writeFile(path.join(root, "hub.csr"), csr);
    await writeFile(path.join(root, "hub.ext"), `subjectAltName=${names}\nbasicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n`);
    return openssl(root, "x509", "-req", "-in", "hub.csr", "-CA", `${name}.pem`, "-CAkey", `${name}.key`, "-CAcreateserial", "-days", String(days), "-extfile", "hub.ext");
  };
  return { certificate, sign };
}

/** Does with the line what `deploy/setup.sh` does with it on the server. */
async function server(root: string, line: string, keepPorts?: { public: number; tunnel: number }) {
  const files = path.join(root, "server");
  await mkdir(files, { recursive: true });
  const archive = path.join(files, "code.tgz");
  await writeFile(archive, Buffer.from(line.split(" ").at(-1)!, "base64"));
  const names = ["id", "name", "relay.json", "tunnel-ca.pem", "tunnel-server.pem", "tunnel-server.key", "hub.csr"];
  execFileSync("tar", ["-xzf", archive, "-C", files, ...names]);
  const read = (name: string) => readFile(path.join(files, name), "utf8");
  const settings = JSON.parse(await read("relay.json"));
  const relay = await RelayServer.start({
    serverName: settings.serverName, clientFingerprint256: settings.clientFingerprint256, publicHost: "127.0.0.1", tunnelHost: "127.0.0.1",
    publicPort: keepPorts?.public ?? 0, tunnelPort: keepPorts?.tunnel ?? 0,
    tls: { ca: await read("tunnel-ca.pem"), cert: await read("tunnel-server.pem"), key: await read("tunnel-server.key") },
  });
  cleanups.push(() => relay.close());
  return { relay, id: (await read("id")).trim(), name: (await read("name")).trim(), csr: await read("hub.csr"), listing: execFileSync("tar", ["-tzf", archive]).toString().trim().split("\n"), all: (await Promise.all(names.map(read))).join("") };
}

function health(port: number, ca: string) {
  return new Promise<{ publicKey: string }>((resolve, reject) => {
    request({ host: "127.0.0.1", port, path: "/health", ca, agent: false }, response => {
      let body = ""; response.on("data", chunk => { body += String(chunk); }); response.on("end", () => resolve(JSON.parse(body)));
    }).on("error", reject).end();
  });
}

describe("address of the owner's server", () => {
  it("finds the public address in what was pasted", () => {
    for (const input of ["203.0.113.7", " 203.0.113.7 ", "https://203.0.113.7:8443/", "203.0.113.7:22"]) expect(ownRelayAddress(input)).toBe("203.0.113.7");
    expect(ownRelayAddress("https://Relay.Example.com/path?x=1")).toBe("relay.example.com");
    expect(ownRelayAddress("relay.example.com.")).toBe("relay.example.com");
  });
  it("refuses what no certificate authority can reach", () => {
    for (const input of ["", "localhost", "relay", "127.0.0.1", "10.0.0.2", "192.168.1.20", "172.20.0.1", "100.64.0.1", "169.254.1.1", "0.0.0.0", "224.0.0.1", "203.0.113.300", "203.0.113", "server.internal", "server.lan", "2001:db8::1", "a..b.com", "-a.example.com", "root@relay.example.com", "relay.example.com; reboot"])
      expect(ownRelayAddress(input), input).toBeUndefined();
    expect(() => ownRelayCommandSchema.parse({ action: "prepare", address: "https://relay.example.com" })).toThrow();
  });
});

describe("the line for the server", () => {
  it("carries the tunnel's server side and the request, never a key of this computer", async () => {
    const root = await folder(), keys = await createOwnRelayKeys("relay.example.com"), id = ownRelayId("some key");
    const line = ownRelayLine(id, "relay.example.com", keys);
    expect(line).toMatch(/^curl -fsSL https:\/\/raw\.githubusercontent\.com\/cloveric\/tarobird-relay\/main\/deploy\/setup\.sh \| sh -s -- [A-Za-z0-9+/]+={0,2}$/);
    // A terminal takes at least 4096 characters in one line.
    expect(line.length).toBeLessThan(3500);
    const unpacked = await server(root, line);
    expect(unpacked).toMatchObject({ id, name: "relay.example.com", csr: keys.hubRequest, listing: ["id", "name", "relay.json", "tunnel-ca.pem", "tunnel-server.pem", "tunnel-server.key", "hub.csr"] });
    expect(unpacked.all).not.toContain(keys.hubKey.split("\n")[1]);
    expect(unpacked.all).not.toContain(keys.clientKey.split("\n")[1]);
    expect(openssl(path.join(root, "server"), "req", "-in", "hub.csr", "-noout", "-text", "-verify")).toContain("DNS:relay.example.com");
  });
});

describe("a chain that came over plain HTTP", () => {
  it("is taken only for our key, this address, now, and a public authority", async () => {
    const root = await folder(), address = "203.0.113.7", now = Date.now();
    const keys = await createOwnRelayKeys(address), ca = await authority(root), other = await authority(root, "other");
    const good = await ca.sign(keys.hubRequest, `IP:${address}`);
    const accepted = (chain: string, at = now) => !!acceptedOwnRelayChain(chain, address, keys.hubKey, [ca.certificate], at);
    expect(accepted(good)).toBe(true);
    expect(accepted(good + ca.certificate)).toBe(true);
    expect(accepted(good + other.certificate)).toBe(false);
    expect(accepted(await other.sign(keys.hubRequest, `IP:${address}`))).toBe(false);
    expect(accepted(await ca.sign(keys.hubRequest, "IP:203.0.113.8"))).toBe(false);
    expect(accepted(await ca.sign((await createOwnRelayKeys(address)).hubRequest, `IP:${address}`))).toBe(false);
    expect(accepted(good, now + 8 * 86_400_000)).toBe(false);
    expect(accepted("")).toBe(false);
    expect(accepted("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----")).toBe(false);
  });
});

/** The relay of these tests is on loopback, which the list for devices refuses.
 * There it stands as a public address. */
function listOf(hub: () => HubServer, allowed: () => boolean = () => true) {
  const swap = (routes: readonly Route[], from: string, to: string) => routes.map(route => ({ ...route, url: route.url.replace(from, to) }));
  return {
    read: async () => swap(await hub().network.sharedRoutes(), "//203.0.113.7:", "//127.0.0.1:"),
    replace: async (expected: readonly Route[], next: readonly Route[]) => allowed() && hub().network.replaceManagedRoutes(swap(expected, "//127.0.0.1:", "//203.0.113.7:"), swap(next, "//127.0.0.1:", "//203.0.113.7:")),
  };
}
async function owner(hub: HubServer, device = testDevice("desktop_here")) {
  await hub.enrollLocalController(deviceFields(device));
  const { token } = await loginFor(hub.auth, device);
  const ask = (init: RequestInit = {}, bearer = token) => fetch(hub.url + OWN_RELAY_PATH, { ...init, headers: { Authorization: `Bearer ${bearer}` } });
  const sign = async (command: OwnRelayCommand, who: TestDevice = device, bearer = token) => (await signedDeviceAction(hub.url, bearer, who.privateKey, { operation: "network", target: hashSecret(ownRelayProofText(command)) })).proof;
  const run = async (command: OwnRelayCommand) => ask({ method: "POST", body: JSON.stringify({ command, proof: await sign(command) }) });
  const view = async () => { const response = await ask(), body = await response.json(); expect(body, JSON.stringify(body)).not.toHaveProperty("error"); return ownRelayViewSchema.parse(body); };
  return { device, token, ask, sign, run, view };
}

describe("a port of the server", () => {
  it("counts only when something answers, because a local proxy accepts every connection", async () => {
    const listen = async (server: Server) => { await new Promise<void>(done => server.listen(0, "127.0.0.1", done)); cleanups.push(async () => { server.close(); }); return (server.address() as { port: number }).port; };
    const state = (port: number, timeout?: number) => ownRelayPortState("127.0.0.1", port, new AbortController().signal, timeout);
    const silent = createServer(socket => { socket.on("error", () => {}); socket.resume(); });
    expect(await state(await listen(silent), 200)).toBe("blocked");
    expect(await state(await listen(createServer(socket => socket.destroy())))).toBe("closed");
    expect(await state(await listen(createServer(socket => { socket.on("error", () => {}); socket.end("HTTP/1.0 400 Bad Request\r\n\r\n"); })))).toBe("open");
    const gone = createServer(), port = await new Promise<number>(done => gone.listen(0, "127.0.0.1", () => done((gone.address() as { port: number }).port)));
    await new Promise(done => gone.close(done)); expect(await state(port)).toBe("closed");
    const abort = new AbortController(), waiting = ownRelayPortState("127.0.0.1", (silent.address() as { port: number }).port, abort.signal);
    abort.abort(); expect(await waiting).toBe("unknown");
  });
});

describe("setup from the App", () => {
  it("names the ports of a further computer and the ones the firewall holds back", async () => {
    let status: OwnRelayStatus | undefined, blocked = [80, 8443, 7443];
    const hub = await HubServer.start({ stateDir: await folder(), ownRelay: { watchedMs: 30, readStatus: async () => status, portState: async (_host, port): Promise<OwnRelayPortState> => blocked.includes(port) ? "blocked" : "closed" } });
    cleanups.push(() => hub.close());
    const { run, view } = await owner(hub), relay = async () => (await view()).relay!;
    await run({ action: "prepare", address: "203.0.113.7" });
    await until(async () => (await relay()).blocked?.length === 3, "firewall noticed before the line ran");
    expect(await relay()).toMatchObject({ step: "server", ports: { public: 8443, tunnel: 7443 }, blocked: [80, 8443, 7443] });
    // Another computer uses this server already: its ports are open, the next ones are not.
    blocked = [8444, 7444]; status = { v: 1, publicPort: 8444, tunnelPort: 7444, chain: null, problem: null, installed: false };
    await until(async () => (await relay()).blocked?.join() === "8444,7444", "ports of the further computer");
    expect(await relay()).toMatchObject({ step: "server", ports: { public: 8444, tunnel: 7444 } });
    blocked = []; status = { ...status, installed: true };
    await until(async () => (await relay()).step === "certificate" && !(await relay()).blocked, "opened ports noticed");
  });

  it("is for the owner on this computer, with a signature for exactly this command", async () => {
    const stateDir = await folder();
    const hub = await HubServer.start({ stateDir, ownRelay: { readStatus: async () => undefined } }); cleanups.push(() => hub.close());
    expect(SERVER_CAPABILITIES).toContain(OWN_RELAY_CAPABILITY);
    const { ask, sign, run, view } = await owner(hub), command: OwnRelayCommand = { action: "prepare", address: "203.0.113.7" };
    expect(await view()).toEqual({ v: 1 });

    const phone = testDevice("phone_1"); await enrollTrusted(hub.auth, phone);
    const phoneToken = (await loginFor(hub.auth, phone)).token;
    expect((await ask({}, phoneToken)).status).toBe(403);
    expect((await ask({ method: "POST", body: JSON.stringify({ command, proof: await sign(command, phone, phoneToken) }) }, phoneToken)).status).toBe(403);
    expect((await ask({ method: "POST", body: JSON.stringify({ command }) })).status).toBe(403);
    expect((await ask({ method: "POST", body: JSON.stringify({ command, proof: await sign({ action: "prepare", address: "203.0.113.8" }) }) })).status).toBe(403);
    expect(await view()).toEqual({ v: 1 });

    expect((await run(command)).status).toBe(200);
    const first = (await view()).relay!;
    expect(first).toMatchObject({ address: "203.0.113.7", step: "server", ports: { public: 8443, tunnel: 7443 } });
    expect(first.problem).toBeUndefined(); expect(first.url).toBeUndefined();
    if (process.platform !== "win32") expect((await stat(path.join(stateDir, OWN_RELAY_STATE_DIR, "relay.json"))).mode & 0o077).toBe(0);
    // The same address keeps its line: it may already be running on the server.
    await run(command); expect((await view()).relay!.line).toBe(first.line);
    await run({ action: "prepare", address: "relay.example.com" });
    expect((await view()).relay).toMatchObject({ address: "relay.example.com" });
    expect((await view()).relay!.line).not.toBe(first.line);

    expect((await run({ action: "remove" })).status).toBe(200);
    expect(await view()).toEqual({ v: 1 });
    await expect(stat(path.join(stateDir, OWN_RELAY_STATE_DIR))).rejects.toThrow();
  });

  it.each([false, true])("collects the certificate, opens the way in and keeps it current (same manual route: %s)", async (manual) => {
    const root = await folder(), stateDir = path.join(root, "host"), address = "127.0.0.1";
    const ca = await authority(root), keys = await createOwnRelayKeys(address);
    await mkdir(path.join(stateDir, OWN_RELAY_STATE_DIR), { recursive: true, mode: 0o700 });
    await writeFile(path.join(stateDir, OWN_RELAY_STATE_DIR, "relay.json"), JSON.stringify({ address, keys }), { mode: 0o600 });
    let status: OwnRelayStatus | undefined, reachable = false;
    const desktop = testDevice("desktop_here");
    let saves = true, dropped = false;
    const portState = async (): Promise<OwnRelayPortState> => dropped ? "blocked" : "open";
    const start = async (readStatus: () => Promise<OwnRelayStatus | undefined> = async () => status) => {
      const hub: HubServer = await HubServer.start({ stateDir, ownRelay: {
        watchedMs: 30, authorities: [ca.certificate], readStatus, portState,
        routes: listOf(() => hub, () => saves),
        probe: async url => { if (!reachable) throw new Error("closed"); expect((await health(Number(url.port), ca.certificate)).publicKey).toBe(hub.auth.publicKey); },
      } });
      let open = true; const close = async () => { if (open) { open = false; await hub.close(); } }; cleanups.push(close);
      return { hub, close, ...await owner(hub, desktop) };
    };
    const first = await start(), relayView = async () => (await first.view()).relay!;
    const vps = await server(root, (await relayView()).line);
    expect(vps.id).toBe(ownRelayId(first.hub.auth.publicKey));
    expect((await relayView()).step).toBe("server");

    status = { v: 1, publicPort: vps.relay.status.publicPort, tunnelPort: vps.relay.status.tunnelPort, chain: null, problem: null };
    await until(async () => (await relayView()).step === "certificate", "server found");
    status = { ...status, problem: "limited" };
    await until(async () => (await relayView()).problem === "certificate_limited", "limit shown");
    // A chain nobody trusts is what somebody on the way could offer.
    const wrong = await authority(root, "wrong");
    status = { ...status, problem: null, chain: await wrong.sign(vps.csr, `IP:${address}`) };
    await delay(150); expect((await relayView()).url).toBeUndefined();

    status = { ...status, chain: await ca.sign(vps.csr, `IP:${address}`, 7) };
    await until(async () => (await relayView()).problem === "public_closed", "outside check");
    dropped = true;
    await until(async () => (await relayView()).blocked?.includes(vps.relay.status.publicPort) ?? false, "blocked public port");
    expect((await relayView()).problem).toBeUndefined(); dropped = false;
    await until(async () => (await relayView()).problem === "public_closed", "outside check again");
    expect(await relayView()).toMatchObject({ step: "connecting", url: `https://${address}:${vps.relay.status.publicPort}`, ports: { public: vps.relay.status.publicPort, tunnel: vps.relay.status.tunnelPort } });
    // Devices get the address only once it works. An address of the owner stays.
    const other: Route = { name: "VPS", url: "https://relay.example.com" }, own: Route = { name: "VPS", url: `https://203.0.113.7:${vps.relay.status.publicPort}` };
    expect(await first.hub.network.sharedRoutes()).toEqual([]);
    const original = manual ? [other, own] : [other];
    await first.hub.network.replaceManagedRoutes([], original);
    saves = manual; reachable = true;
    if (!manual) {
      await until(async () => (await relayView()).problem === "not_saved", "address not saved");
      expect((await relayView()).step).toBe("connecting");
      saves = true;
    }
    await until(async () => (await relayView()).step === "ready", "ready");
    expect((await relayView()).problem).toBeUndefined();
    expect(await first.hub.network.sharedRoutes()).toEqual([other, own]);

    // Browsers may open the App at this address, and at no other name.
    const socket = (origin: string) => new Promise<boolean>(resolve => {
      const ws = new WebSocket(`wss://${address}:${vps.relay.status.publicPort}/ws`, { ca: ca.certificate, origin });
      ws.once("open", () => { ws.close(); resolve(true); }); ws.once("error", () => resolve(false));
    });
    expect(await socket(`https://${address}:${vps.relay.status.publicPort}`)).toBe(true);
    expect(await socket("https://relay.example.com")).toBe(false);
    await first.close();
    await expect(health(vps.relay.status.publicPort, ca.certificate)).rejects.toThrow();

    // After a restart it comes back by itself, without waiting for port 80.
    let answer: (value: undefined) => void = () => {};
    const second = await start(() => new Promise(resolve => { answer = resolve; }));
    expect((await second.view()).relay!.step).toBe("connecting");
    await until(async () => (await health(vps.relay.status.publicPort, ca.certificate).catch(() => undefined))?.publicKey === second.hub.auth.publicKey, "way in after restart");
    await until(async () => { answer(undefined); return (await second.view()).relay!.step === "ready"; }, "ready after restart");
    expect(await second.hub.network.sharedRoutes()).toEqual([other, own]);
    expect((await second.run({ action: "remove" })).status).toBe(200);
    expect(await second.hub.network.sharedRoutes()).toEqual(original);
    await expect(health(vps.relay.status.publicPort, ca.certificate)).rejects.toThrow();
  }, 40_000);

  it("finishes while nobody looks, and says so when the certificate ran out", async () => {
    const root = await folder(), stateDir = path.join(root, "host"), address = "127.0.0.1", ca = await authority(root), keys = await createOwnRelayKeys(address);
    const vps = await server(root, ownRelayLine("00ff", address, keys)), file = path.join(stateDir, OWN_RELAY_STATE_DIR, "relay.json");
    const chain = await ca.sign(keys.hubRequest, `IP:${address}`), ports = { public: vps.relay.status.publicPort, tunnel: vps.relay.status.tunnelPort };
    await mkdir(path.dirname(file), { recursive: true, mode: 0o700 });
    await writeFile(file, JSON.stringify({ address, keys }), { mode: 0o600 });
    const hub: HubServer = await HubServer.start({ stateDir, ownRelay: {
      authorities: [ca.certificate], probe: async () => undefined, routes: listOf(() => hub),
      readStatus: async () => ({ v: 1, publicPort: ports.public, tunnelPort: ports.tunnel, chain, problem: null }),
    } }); cleanups.push(() => hub.close());
    const url = `https://${address}:${ports.public}`;
    await until(async () => (await hub.network.sharedRoutes()).some(route => route.url === `https://203.0.113.7:${ports.public}`), "address on the list without a page");
    await until(async () => JSON.parse(await readFile(file, "utf8")).listed === url, "address remembered");
    const { view } = await owner(hub);
    expect((await view()).relay).toMatchObject({ step: "ready", url });
    const now = Date.now;
    try { Date.now = () => now() + 8 * 86_400_000; expect(hub["ownRelay"].view().relay!.step).toBe("certificate"); }
    finally { Date.now = now; }
  }, 40_000);
});
