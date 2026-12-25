import { generateKeyPairSync, randomBytes, sign } from "node:crypto";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { WebSocket } from "ws";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TITLE_SUMMARY_CAPABILITY, TITLE_SUMMARY_UNSUPPORTED_CAPABILITY } from "../src/client-protocol/conversation-title.js";
import { deviceProof, hashSecret } from "../src/hub/auth.js";
import { HubServer } from "../src/hub/server.js";

type Frame = Record<string, any>;
let root: string, hub: HubServer;
const sockets: WebSocket[] = [];
const secret = randomBytes(32).toString("base64url");
beforeEach(async () => {
  root = await mkdtemp(path.join(os.tmpdir(), "hub-title-report-"));
  hub = await HubServer.start({ stateDir: root });
  await hub.store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('alpha','Alpha',?)", [hashSecret(secret)]);
});
afterEach(async () => { sockets.splice(0).forEach(ws => ws.terminate()); await hub.close(); await rm(root, { recursive: true, force: true }); });

async function app(id: string) {
  const keys = generateKeyPairSync("ed25519"), nonce = randomBytes(32).toString("base64url");
  const pair = await hub.auth.pair({ deviceId: id, name: id, platform: "web", publicKey: keys.publicKey.export({ type: "spki", format: "der" }).toString("base64") }, id);
  await hub.auth.approve(pair.code, "local-owner");
  const ws = new WebSocket(hub.url.replace("http", "ws") + "/ws"); sockets.push(ws);
  const frames: Frame[] = [];
  ws.on("message", raw => frames.push(JSON.parse(raw.toString())));
  await new Promise<void>((resolve, reject) => { ws.once("open", resolve); ws.once("error", reject); });
  const send = (frame: object) => ws.send(JSON.stringify({ v: 1, ...frame }));
  send({ type: "hello", deviceId: id, nonce, protocolVersions: [1], capabilities: [], cursors: {} });
  await vi.waitFor(() => expect(frames.some(f => f.type === "challenge")).toBe(true));
  send({ type: "auth", signature: sign(null, deviceProof(id, frames.find(f => f.type === "challenge")!.nonce, nonce), keys.privateKey).toString("base64") });
  await vi.waitFor(() => expect(frames.some(f => f.type === "sync.complete")).toBe(true));
  return { frames, bot: () => frames.find(f => f.type === "ready")!.bots.find((bot: Frame) => bot.id === "alpha") as Frame };
}

async function worker(capabilities?: string[]) {
  const ws = new WebSocket(hub.instanceUrl.replace("http", "ws") + "/instance"); sockets.push(ws);
  await new Promise<void>((resolve, reject) => { ws.once("open", resolve); ws.once("error", reject); });
  const ready = new Promise<void>(resolve => ws.on("message", raw => { if (JSON.parse(raw.toString()).type === "instance.ready") resolve(); }));
  ws.send(JSON.stringify({ v: 1, type: "instance.hello", botId: "alpha", secret, engine: "codex", model: "fixture", effort: "", ...(capabilities ? { capabilities } : {}) }));
  await ready;
  return ws;
}

it.each([
  { capabilities: [TITLE_SUMMARY_CAPABILITY], titleGeneration: true },
  { capabilities: [TITLE_SUMMARY_UNSUPPORTED_CAPABILITY], titleGeneration: false },
])("tells the App whether the connected Bot's engine can write titles: $titleGeneration", async ({ capabilities, titleGeneration }) => {
  const before = await app("before");
  expect(before.bot()).not.toHaveProperty("titleGeneration");
  const ws = await worker(capabilities);
  await vi.waitFor(() => expect(before.frames.findLast(f => f.type === "bot.status")?.bot).toMatchObject({ id: "alpha", online: 1, titleGeneration }));
  expect((await app("after")).bot()).toMatchObject({ online: 1, titleGeneration });

  // The answer belongs to the live worker, not to the Bot's stored record.
  ws.close();
  await vi.waitFor(() => expect(before.frames.findLast(f => f.type === "bot.status")?.bot).toMatchObject({ id: "alpha", online: 0 }));
  expect(before.frames.findLast(f => f.type === "bot.status")!.bot).not.toHaveProperty("titleGeneration");
  expect((await app("offline")).bot()).not.toHaveProperty("titleGeneration");
});

it.each([undefined, [], ["bot-messages.v1"]])("says nothing for a worker that does not report it (%j)", async capabilities => {
  const before = await app("before");
  await worker(capabilities);
  await vi.waitFor(() => expect(before.frames.findLast(f => f.type === "bot.status")?.bot).toMatchObject({ id: "alpha", online: 1 }));
  expect(before.frames.findLast(f => f.type === "bot.status")!.bot).not.toHaveProperty("titleGeneration");
  expect((await app("after")).bot()).not.toHaveProperty("titleGeneration");
});
