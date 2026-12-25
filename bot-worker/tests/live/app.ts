/** A window of the App for a scenario: signed in as the owner, over the same
 * socket and HTTP interface the real one uses. */
import { generateKeyPairSync, randomBytes, sign } from "node:crypto";
import { WebSocket } from "ws";
import { nodeFrameReader } from "../../../src/client-protocol/fragments-node.js";
import { deviceProof } from "../../../src/hub/auth.js";
import { until, type LiveBot } from "./live.js";

export class App {
  readonly frames: any[] = [];
  private constructor(private readonly bot: LiveBot, readonly device: string, readonly ws: WebSocket, private readonly key: ReturnType<typeof generateKeyPairSync>["privateKey"]) {
    const reader = nodeFrameReader();
    ws.on("message", raw => { const frame = reader.read(raw.toString()); if (frame) this.frames.push(frame); });
    ws.on("error", () => undefined);
  }
  token = "";
  static async open(bot: LiveBot, device = "window", capabilities: string[] = []): Promise<App> {
    const { hub } = bot, keys = generateKeyPairSync("ed25519");
    const pair = await hub.auth.pair({ deviceId: device, name: device, platform: "web", publicKey: keys.publicKey.export({ type: "spki", format: "der" }).toString("base64") }, "127.0.0.1");
    await hub.auth.approve(pair.code, "local-owner");
    const ws = new WebSocket(hub.url.replace(/^http/u, "ws") + "/ws"), app = new App(bot, device, ws, keys.privateKey);
    await new Promise<void>((resolve, reject) => { ws.once("open", resolve); ws.once("error", reject); });
    const nonce = randomBytes(32).toString("base64url");
    app.send({ type: "hello", deviceId: device, nonce, protocolVersions: [1], capabilities, cursors: {} });
    const challenge = await app.next("challenge");
    app.send({ type: "auth", signature: sign(null, deviceProof(device, challenge.nonce, nonce), keys.privateKey).toString("base64") });
    app.token = (await app.next("ready")).sessionToken;
    await app.next("sync.complete");
    bot.closers.push(async () => ws.terminate());
    return app;
  }
  send(frame: object): void { this.ws.send(JSON.stringify({ v: 1, ...frame })); }
  next = (type: string, timeout = 15_000, matches: (frame: any) => boolean = () => true): Promise<any> => until(`a ${type} frame for the App`, () => {
    const index = this.frames.findIndex(frame => frame.type === type && matches(frame));
    return index < 0 ? undefined : this.frames.splice(index, 1)[0];
  }, timeout);
  /** The answer of the Hub's HTTP interface; a refusal is an answer too. */
  async api(route: string, body?: unknown, method = body === undefined ? "GET" : "POST"): Promise<any> {
    const response = await fetch(this.bot.hub.url + route, {
      method, headers: { Authorization: `Bearer ${this.token}`, "Content-Type": "application/json" }, ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    const text = await response.text();
    let value: unknown = text; try { value = JSON.parse(text); } catch { /* plain text */ }
    return response.ok ? value : { status: response.status, ...(typeof value === "object" ? value : { value }) };
  }
}
