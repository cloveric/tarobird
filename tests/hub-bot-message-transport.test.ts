import { createHash, randomBytes, randomUUID } from "node:crypto";
import { createServer, request, type Server } from "node:https";
import type { IncomingMessage, ServerResponse } from "node:http";
import type { PeerCertificate, TLSSocket } from "node:tls";
import { copyFile, mkdir, mkdtemp, rm } from "node:fs/promises";
import { networkInterfaces, tmpdir } from "node:os";
import path from "node:path";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { HubServer } from "../src/hub/server.js";
import { desktopTls } from "../src/hub/desktop-tls.js";
import { loadHubTls } from "../src/hub/tls.js";
import { messageHostId } from "../src/hub/bot-messages.js";
import { BOT_TRANSFER_BYTES, exchangeBotMessage } from "../src/hub/bot-message-transport.js";
import { forgetPeerPin } from "../src/hub/peer-tls.js";
import { deferred } from "./helpers/deferred.js";
import { networkId } from "../src/hub/private-network.js";
import type { NetworkHost, NetworkManifest } from "../src/client-protocol/private-network.js";
import type { BotPassport } from "../src/client-protocol/bot-messages.js";

let root: string, a: HubServer, b: HubServer, address: string, ca: string, tls: Awaited<ReturnType<typeof loadHubTls>>;
const servers: Server[] = [];
beforeEach(async () => {
  root = await mkdtemp(path.join(tmpdir(), "bot-peer-"));
  address = Object.values(networkInterfaces()).flat().find(a => a?.family === "IPv4" && !a.internal)!.address;
  const cert = await desktopTls(root, [address]); ca = cert.certificateAuthority; tls = await loadHubTls({ cert: cert.cert, key: cert.key });
  a = await HubServer.start({ stateDir: path.join(root, "a") });
  b = await HubServer.start({ stateDir: path.join(root, "b"), host: address, tls, exposure: "public" });
  const hosts = [a, b].map((h, i) => ({ publicKey: h.auth.publicKey, name: i ? "B" : "A", routes: i ? [{ name: "Direct" as const, url: b.url, certificateAuthority: ca }] : [], protocol: 2 as const, state: "active" as const, revoked: false }));
  const nonce = randomBytes(32).toString("base64url");
  const manifest: NetworkManifest = { v: 2, id: networkId(a.auth.publicKey, nonce), authorityKey: a.auth.publicKey, genesisNonce: nonce, name: "Test", revision: 1, hosts, devices: [], revokedMembers: [], blockedBindings: [] };
  for (const hub of [a, b]) {
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('sender','Sender','fixture'),('receiver','Receiver','fixture')");
    await hub.store.db.run("INSERT INTO meta(key,value) VALUES('private-network:v1',?)", [JSON.stringify({ v: 1, routes: hub === b ? hosts[1]!.routes : [], membership: { manifest, signature: a.auth.signNetworkManifest(manifest) }, imported: {}, revokedMembers: [], revokedHosts: [], retiredNetworks: [], admissions: [], peers: [], proofs: [], intents: {}, lastSyncedAt: Date.now(), waiting: false })]);
  }
  await b.botMessages.grant({ sourceHost: "A", sourceBot: "sender", targetBot: "receiver" }, async () => undefined);
});
afterEach(async () => { await Promise.all(servers.splice(0).map(s => new Promise<void>(r => s.close(() => r())))); await a?.close(); await b?.close(); await rm(root, { recursive: true, force: true }); });
const host = (url = b.url): NetworkHost => ({ publicKey: b.auth.publicKey, name: "B", state: "active", revoked: false, routes: [{ name: "Direct", url, certificateAuthority: ca }] });
/** A fixture peer answering as Hub B for the certificate on this connection. */
const identity = (req: IncomingMessage, res: ServerResponse, auth = b.auth) => {
  const nonce = new URL(req.url!, "https://fixture").searchParams.get("nonce")!;
  res.end(JSON.stringify(auth.tlsIdentity(nonce, ((req.socket as TLSSocket).getCertificate() as PeerCertificate).raw, "127.0.0.1")));
};
const caPem = () => `-----BEGIN CERTIFICATE-----\n${ca.match(/.{1,64}/g)!.join("\n")}\n-----END CERTIFICATE-----\n`;
const passport = (body: Buffer): BotPassport => ({ v: 1, sourceKey: a.auth.publicKey, targetKey: b.auth.publicKey, source: { hostId: messageHostId(a.auth.publicKey), hostName: "A", botId: "sender", botName: "Sender", hops: 1, requestId: randomUUID() }, targetBot: "receiver", method: "POST", path: "/api/bot-messages/conversations", digest: createHash("sha256").update(body).digest("hex"), expiresAt: Date.now() + 60_000, nonce: randomUUID() });

it("uses real TLS and the target's existing upload routes for text/file admission and reply retrieval", async () => {
  const invoke = (operation: any, data: Record<string, unknown> = {}, conversation?: string) => a.botMessages.local({ operation, host: messageHostId(b.auth.publicKey), bot: "receiver", requestId: randomUUID(), data, ...(conversation ? { conversation } : {}) }, "sender", async () => undefined, true) as Promise<any>;
  const c = await invoke("resolve"), data = Buffer.from("Real TLS file");
  const upload = await invoke("upload", { name: "file.txt", mime: "text/plain", size: data.length, sha256: createHash("sha256").update(data).digest("hex") }, c.conversationId);
  await invoke("chunk", { uploadId: upload.id, index: 0, bytes: data.toString("base64") }, c.conversationId);
  await invoke("complete", { uploadId: upload.id }, c.conversationId);
  const sent = await invoke("send", { text: "TLS task", attachments: [upload.id] }, c.conversationId);
  await b.store.publishBotMessage("receiver", { conversationId: c.conversationId, replyTo: sent.messageId, blocks: [{ type: "text", text: "TLS reply" }] });
  await b.store.acknowledgeDelivery("receiver", sent.messageId);
  expect(await invoke("wait", { messageId: sent.messageId }, c.conversationId)).toMatchObject({ status: "completed", text: "TLS reply" });
  expect((await b.store.messageForBot("receiver", sent.messageId)).botSource?.hostId).toBe(messageHostId(a.auth.publicKey));
});

it("rejects untrusted TLS before sending private content", async () => {
  const body = Buffer.from("{}"), p = passport(body), h = host(); delete h.routes[0]!.certificateAuthority;
  await expect(exchangeBotMessage(h, { passport: p, signature: a.auth.signBotPassport(p) }, body)).rejects.toThrow("unavailable_or_upgrade_required");
  expect(await b.store.db.all("SELECT * FROM audit_log WHERE kind='bot-message.send'")).toHaveLength(0);
});

it("allows a signed chunk exchange taking over five seconds without retransmitting", async () => {
  const body = Buffer.alloc(8 * 1024 * 1024, 42), p = passport(body);
  p.method = "PUT"; p.path = "/api/uploads/fixture/0";
  let requests = 0, received = 0;
  const server = createServer(tls, (req, res) => {
    if (req.method === "GET") { identity(req, res); return; }
    requests++;
    req.on("data", chunk => { received += chunk.length; });
    req.on("end", () => { const timer = setTimeout(() => {
      const result = { received };
      res.end(JSON.stringify({ result, signature: b.auth.signBotReply(p.nonce, result) }));
    }, 6_000); res.once("close", () => clearTimeout(timer)); });
  });
  servers.push(server); await new Promise<void>(r => server.listen(0, address, r));
  await expect(exchangeBotMessage(host(`https://${address}:${(server.address() as any).port}`),
    { passport: p, signature: a.auth.signBotPassport(p) }, body)).resolves.toEqual({ received: body.length });
  expect(requests).toBe(1);
}, 15_000);

it("keeps a continuously progressing upload alive beyond the idle interval", async () => {
  const body = Buffer.alloc(8 * 1024 * 1024, 42), p = passport(body);
  p.method = "PUT"; p.path = "/api/uploads/slow/0";
  let requests = 0, received = 0, readTimer: ReturnType<typeof setTimeout> | undefined;
  const server = createServer(tls, (req, res) => {
    if (req.method === "GET") { identity(req, res); return; }
    requests++;
    req.on("data", chunk => {
      received += chunk.length; req.pause();
      readTimer = setTimeout(() => req.resume(), Math.ceil(chunk.length / (400 * 1024) * 1000));
    });
    res.on("close", () => clearTimeout(readTimer));
    req.on("end", () => { const result = { received }; res.end(JSON.stringify({ result, signature: b.auth.signBotReply(p.nonce, result) })); });
  });
  servers.push(server); await new Promise<void>(r => server.listen(0, address, r));
  const started = performance.now();
  await expect(exchangeBotMessage(host(`https://${address}:${(server.address() as any).port}`),
    { passport: p, signature: a.auth.signBotPassport(p) }, body)).resolves.toEqual({ received: body.length });
  expect(performance.now() - started).toBeGreaterThan(15_000); expect(requests).toBe(1);
}, 45_000);

it("admits a supported batch of 20 small files without exhausting the peer control bucket", async () => {
  const invoke = (operation: any, data: Record<string, unknown> = {}, conversation?: string) => a.botMessages.local({ operation, host: messageHostId(b.auth.publicKey), bot: "receiver", requestId: randomUUID(), data, ...(conversation ? { conversation } : {}) }, "sender", async () => undefined, true) as Promise<any>;
  const c = await invoke("resolve"), attachments: string[] = [];
  for (let i = 0; i < 20; i++) {
    const bytes = Buffer.from(`batch file ${i}`);
    const upload = await invoke("upload", { name: `file-${i}.txt`, mime: "text/plain", size: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") }, c.conversationId);
    await invoke("chunk", { uploadId: upload.id, index: 0, bytes: bytes.toString("base64") }, c.conversationId);
    await invoke("complete", { uploadId: upload.id }, c.conversationId);
    attachments.push(upload.id);
  }
  const sent = await invoke("send", { text: "Batch task", attachments }, c.conversationId);
  expect((await b.store.messageForBot("receiver", sent.messageId)).blocks.filter(block => block.type === "file")).toHaveLength(20);
}, 60_000);

it("never retries or falls back after a valid peer receives the POST and drops the response", async () => {
  let posts = 0, fallbackRequests = 0;
  const server = createServer(tls, (req, res) => {
    if (req.method === "GET") { identity(req, res); return; }
    posts++; req.resume(); req.on("end", () => res.destroy());
  }); servers.push(server);
  await new Promise<void>(r => server.listen(0, address, r));
  const fallback = createServer(tls, (_req, res) => { fallbackRequests++; res.end("{}"); }); servers.push(fallback); await new Promise<void>(r => fallback.listen(0, address, r));
  const h = host(`https://${address}:${(server.address() as any).port}`); h.routes.push({ name: "VPS", url: `https://${address}:${(fallback.address() as any).port}`, certificateAuthority: ca });
  const body = Buffer.from("{}"), p = passport(body);
  await expect(exchangeBotMessage(h, { passport: p, signature: a.auth.signBotPassport(p) }, body)).rejects.toThrow();
  expect(posts).toBe(1); expect(fallbackRequests).toBe(0);
});

async function fixtureRoute(handle: (req: IncomingMessage, res: ServerResponse) => void) {
  const server = createServer(tls, handle);
  servers.push(server);
  return new Promise<string>(resolve => server.listen(0, address, () => resolve(`https://${address}:${(server.address() as any).port}`)));
}
function operation(h: NetworkHost, beforeSend?: () => Promise<void>) {
  const body = Buffer.from("{}"), p = passport(body);
  p.targetKey = h.publicKey;
  return exchangeBotMessage(h, { passport: p, signature: a.auth.signBotPassport(p) }, body, beforeSend);
}
function reply(req: IncomingMessage, res: ServerResponse, auth = b.auth) {
  const { passport: p } = JSON.parse(Buffer.from(String(req.headers["x-tarobot-message-passport"]), "base64url").toString());
  const result = { ok: true };
  res.end(JSON.stringify({ result, signature: auth.signBotReply(p.nonce, result) }));
}

it.each(["timeout", "reset", "interrupted reply"])("prefers another route only on the next operation after %s even when identity still works", async failure => {
  const trace: string[] = [];
  let failPosts = false;
  const h = host(await fixtureRoute((req, res) => {
    trace.push(`first ${req.method}`);
    if (req.method === "GET") { identity(req, res); return; }
    req.resume(); req.on("end", () => {
      if (!failPosts) { reply(req, res); return; }
      if (failure === "reset") res.destroy();
      if (failure === "interrupted reply") res.write("{", () => res.destroy());
      // For a timeout, leave the request unanswered until the real deadline.
    });
  }));
  const fallback = await fixtureRoute((req, res) => {
    trace.push(`second ${req.method}`);
    if (req.method === "GET") identity(req, res); else reply(req, res);
  });
  h.routes.push({ name: "VPS", url: fallback, certificateAuthority: ca });
  await expect(operation(h)).resolves.toEqual({ ok: true });
  failPosts = true;
  const failed = operation(h);
  if (failure === "timeout") await expect(failed).rejects.toThrow("bot_message_transport_timeout");
  else if (failure === "interrupted reply") await expect(failed).rejects.toThrow("bot_message_reply_interrupted");
  else await expect(failed).rejects.toMatchObject({ code: "ECONNRESET" });
  expect(trace).toEqual(["first GET", "first POST", "first POST"]);
  await expect(operation(h)).resolves.toEqual({ ok: true });
  expect(trace.slice(3)).toEqual(["second GET", "second POST"]);
  // A demoted route is still eligible if it is the only option, with a fresh proof.
  failPosts = false;
  await expect(operation(host(h.routes[0]!.url))).resolves.toEqual({ ok: true });
  expect(trace.slice(5)).toEqual(["first GET", "first POST"]);
}, 45_000);

it("scopes a failed route to one peer and restores normal order after the short delay", async () => {
  const trace: string[] = [];
  let auth = b.auth, fail = true;
  const serve = (name: string) => fixtureRoute((req, res) => {
    trace.push(`${name} ${req.method}`);
    if (req.method === "GET") identity(req, res, auth);
    else if (fail) res.destroy();
    else reply(req, res, auth);
  });
  const h = host(await serve("A"));
  h.routes.push({ name: "VPS", url: await serve("B"), certificateAuthority: ca });
  await expect(operation(h)).rejects.toMatchObject({ code: "ECONNRESET" });
  fail = false;
  auth = a.auth;
  await expect(operation({ ...h, publicKey: auth.publicKey })).resolves.toEqual({ ok: true });
  auth = b.auth;
  await expect(operation(h)).resolves.toEqual({ ok: true });
  expect(trace).toEqual(["A GET", "A POST", "A GET", "A POST", "B GET", "B POST"]);
  const now = performance.now.bind(performance);
  const clock = vi.spyOn(performance, "now").mockImplementation(() => now() + 31_000);
  try { await expect(operation(h)).resolves.toEqual({ ok: true }); }
  finally { clock.mockRestore(); }
  expect(trace.slice(6)).toEqual(["A GET", "A POST"]);
});

it("tries the deferred route if an alternate fails its identity check, without disclosing a passport to it", async () => {
  const trace: string[] = [];
  let fail = true;
  const h = host(await fixtureRoute((req, res) => {
    trace.push(`A ${req.method}`);
    if (req.method === "GET") identity(req, res);
    else if (fail) res.destroy();
    else reply(req, res);
  }));
  const other = await fixtureRoute((req, res) => {
    trace.push(req.headers["x-tarobot-message-passport"] ? "unexpected passport" : `B ${req.method}`);
    identity(req, res, a.auth);
  });
  h.routes.push({ name: "VPS", url: other, certificateAuthority: ca });
  await expect(operation(h)).rejects.toMatchObject({ code: "ECONNRESET" });
  fail = false;
  await expect(operation(h)).resolves.toEqual({ ok: true });
  expect(trace).toEqual(["A GET", "A POST", "B GET", "A GET", "A POST"]);
});

it("keeps the proof and priority for caller cancellation, peer errors and local reply validation failures", async () => {
  let proofs = 0, posts = 0;
  const h = host(await fixtureRoute((req, res) => {
    if (req.method === "GET") { proofs++; identity(req, res); return; }
    posts++;
    if (posts === 1) res.writeHead(403).end(JSON.stringify({ error: "bot_message_not_authorized_or_revoked" }));
    else if (posts === 2) res.writeHead(504).end(JSON.stringify({ error: "bot_message_transport_timeout" }));
    else if (posts === 3) res.end(JSON.stringify({ result: {}, signature: "" }));
    else if (posts === 4) res.end(Buffer.alloc(BOT_TRANSFER_BYTES + 1));
    else if (posts === 5) res.writeHead(503).end(JSON.stringify({ error: "ECONNRESET" }));
    else reply(req, res);
  }));
  h.routes.push({ name: "VPS", url: b.url, certificateAuthority: ca });
  await expect(operation(h, async () => { throw Object.assign(new Error("cancelled"), { code: "ECONNRESET" }); })).rejects.toThrow("cancelled");
  await expect(operation(h)).rejects.toThrow("bot_message_not_authorized_or_revoked");
  await expect(operation(h)).rejects.toThrow("bot_message_transport_timeout");
  await expect(operation(h)).rejects.toThrow("bot_message_reply_signature_invalid");
  await expect(operation(h)).rejects.toThrow(/bot_message_reply_(interrupted|too_large)/);
  await expect(operation(h)).rejects.toThrow("ECONNRESET");
  await expect(operation(h)).resolves.toEqual({ ok: true });
  expect({ proofs, posts }).toEqual({ proofs: 1, posts: 6 });
});

it("keeps a newer proof and its priority when an older request fails late on the same certificate", async () => {
  const pending = deferred<ServerResponse>();
  let proofs = 0;
  const h = host(await fixtureRoute((req, res) => {
    if (req.method === "GET") { proofs++; identity(req, res); return; }
    if (proofs === 1) pending.resolve(res); else reply(req, res);
  }));
  h.routes.push({ name: "VPS", url: b.url, certificateAuthority: ca });
  const first = operation(h);
  const response = await pending.promise;
  forgetPeerPin(h.publicKey, h.routes[0]!);
  await expect(operation(h)).resolves.toEqual({ ok: true });
  response.destroy();
  await expect(first).rejects.toThrow();
  await expect(operation(h)).resolves.toEqual({ ok: true });
  expect(proofs).toBe(2);
});

// Another leaf for the same address from the same private CA: as valid for TLS
// as the Hub's own, like a relay that obtains its own public certificate.
async function siblingTls() {
  const other = path.join(root, "intermediary"); await mkdir(path.join(other, "desktop-tls"), { recursive: true });
  await copyFile(path.join(root, "desktop-tls", "authority.json"), path.join(other, "desktop-tls", "authority.json"));
  const cert = await desktopTls(other, [address]);
  return loadHubTls({ cert: cert.cert, key: cert.key });
}
/** Terminates TLS with its own certificate and forwards everything to the real Hub. */
function intermediary(credentials: Awaited<ReturnType<typeof loadHubTls>>, port = 0) {
  const seen: Array<{ method: string; path: string; passport: boolean; body: string }> = [];
  const server = createServer(credentials, (req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", chunk => chunks.push(chunk)); req.on("end", () => {
      const body = Buffer.concat(chunks);
      seen.push({ method: req.method!, path: req.url!, passport: !!req.headers["x-tarobot-message-passport"], body: body.toString("utf8") });
      const upstream = request(new URL(req.url!, b.url), { method: req.method, headers: { ...req.headers, host: new URL(b.url).host }, ca: caPem(), agent: false }, up => { res.writeHead(up.statusCode!, up.headers); up.pipe(res); });
      upstream.on("error", () => res.destroy()); upstream.end(body);
    });
  });
  servers.push(server);
  return { seen, listening: new Promise<string>(r => server.listen(port, address, () => r(`https://${address}:${(server.address() as any).port}`))) };
}

it("refuses a TLS-terminating intermediary with its own valid certificate before sending the passport or body", async () => {
  const mitm = intermediary(await siblingTls()), url = await mitm.listening;
  const body = Buffer.from(JSON.stringify({ secret: "cross-host task text" })), p = passport(body);
  await expect(exchangeBotMessage(host(url), { passport: p, signature: a.auth.signBotPassport(p) }, body)).rejects.toThrow("unavailable_or_upgrade_required");
  expect(mitm.seen.filter(request => request.passport || request.body.includes("cross-host task text"))).toEqual([]);
  expect(await b.store.db.all("SELECT * FROM audit_log WHERE kind IN ('bot-message.send','bot-message.rejected')")).toHaveLength(0);
});

it("re-proves a rotated certificate once and still sends exactly once", async () => {
  let posts = 0;
  const serve = (credentials: Awaited<ReturnType<typeof loadHubTls>>, port = 0) => {
    const server = createServer(credentials, (req, res) => {
      if (req.method === "GET") { identity(req, res); return; }
      posts++; req.resume(); req.on("end", () => { const result = { ok: true }; res.end(JSON.stringify({ result, signature: b.auth.signBotReply(p.nonce, result) })); });
    }); servers.push(server);
    return new Promise<Server>(r => server.listen(port, address, () => r(server)));
  };
  const body = Buffer.from("{}"), p = passport(body), signed = () => ({ passport: p, signature: a.auth.signBotPassport(p) });
  const first = await serve(tls), port = (first.address() as any).port, h = host(`https://${address}:${port}`);
  await expect(exchangeBotMessage(h, signed(), body)).resolves.toEqual({ ok: true });
  first.closeAllConnections(); await new Promise<void>(r => first.close(() => r()));
  await serve(await siblingTls(), port);
  await expect(exchangeBotMessage(h, signed(), body)).resolves.toEqual({ ok: true });
  expect(posts).toBe(2);
});

it("rejects an intermediary that replaces a previously proved endpoint, without transmitting", async () => {
  const body = Buffer.from(JSON.stringify({ secret: "cached route task" })), p = passport(body);
  // Prove Hub B on this origin first, so a pin is cached for it.
  const real = createServer(tls, (req, res) => { if (req.method === "GET") identity(req, res); else reply(req, res); }); servers.push(real);
  const port = await new Promise<number>(r => real.listen(0, address, () => r((real.address() as any).port)));
  const h = host(`https://${address}:${port}`);
  await expect(operation(h)).resolves.toEqual({ ok: true });
  real.closeAllConnections(); await new Promise<void>(r => real.close(() => r()));
  const mitm = intermediary(await siblingTls(), port); await mitm.listening;
  await expect(exchangeBotMessage(h, { passport: p, signature: a.auth.signBotPassport(p) }, body)).rejects.toThrow("unavailable_or_upgrade_required");
  expect(mitm.seen.filter(request => request.passport || request.body.includes("cached route task"))).toEqual([]);
});

