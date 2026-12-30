import { createHash, randomBytes } from "node:crypto";
import { EventEmitter } from "node:events";
import { mkdir, mkdtemp, readFile, realpath, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { PassThrough } from "node:stream";
import { setTimeout as delay } from "node:timers/promises";
import { afterEach, describe, expect, it, vi } from "vitest";
import { terminalConfigureText } from "../src/client-protocol/host-terminal.js";
import { conversationSchema, type Conversation } from "../src/client-protocol/index.js";
import {
  ASSISTANT_LEVELS, OUTSIDE_ASSISTANTS_PATH, assistantClientId, assistantDisplayName, assistantOrigin, outsideAssistantsCommandSchema, outsideAssistantsProofText, outsideAssistantsViewSchema, ownDomainOrigin, parseAssistantRequests, parseOutsideAssistantsView,
  type AssistantBots, type AssistantLevel, type OutsideAssistantsCommand, type OutsideAssistantsView,
} from "../src/client-protocol/outside-assistants.js";
import type { CoreBridgeLike } from "../src/core/types.js";
import { createCoreServiceRuntime } from "../src/core/runtime.js";
import { attachGateway } from "../src/gateway/service.js";
import { hashSecret } from "../src/hub/auth.js";
import { assistantIdentity, assistantRedirect, temporaryAddressExists, type OutsideAssistantsOptions } from "../src/hub/outside-assistants.js";
import { HubServer } from "../src/hub/server.js";
import { domainLeadsHere } from "../src/hub/own-domain.js";
import { signedDeviceAction } from "./helpers/device-actions.js";
import { deviceFields, enrollTrusted, loginFor, testDevice, type TestDevice } from "./helpers/pairing-invite.js";

const cleanups: Array<() => Promise<unknown>> = [];
afterEach(async () => { while (cleanups.length) await cleanups.pop()!(); vi.restoreAllMocks(); });
async function until<T>(read: () => Promise<T | undefined | false>, what: string): Promise<T> {
  for (const deadline = Date.now() + 15_000; Date.now() < deadline;) { const value = await read(); if (value) return value; await delay(10); }
  throw new Error(`Timed out: ${what}`);
}

const noFunnel: NonNullable<OutsideAssistantsOptions["funnel"]> = { status: async () => ({ state: "unavailable", problem: "not_installed" }), start: async () => ({ state: "failed", problem: "not_installed" }), stop: async () => undefined };
type Owner = { device: TestDevice; token: string; view(): Promise<OutsideAssistantsView>; run(command: OutsideAssistantsCommand): Promise<{ status: number; body: any }> };
type Host = { root: string; stateDir: string; hub: HubServer; owner: Owner; address: string; restart(): Promise<Host> };
async function ownerOf(hub: HubServer, device: TestDevice): Promise<Owner> {
  const { token } = await loginFor(hub.auth, device);
  const call = async (init?: RequestInit) => { const response = await fetch(hub.url + OUTSIDE_ASSISTANTS_PATH, { ...init, headers: { Authorization: `Bearer ${token}` } }); return { status: response.status, body: await response.json() as any }; };
  return {
    device, token, view: async () => outsideAssistantsViewSchema.parse((await call()).body),
    run: async command => call({ method: "POST", body: JSON.stringify({ command, proof: (await signedDeviceAction(hub.url, token, device.privateKey, { operation: "outside-assistants", target: hashSecret(outsideAssistantsProofText(command)) })).proof }) }),
  };
}
async function host(options: { on?: boolean; assistants?: Partial<OutsideAssistantsOptions> } = {}): Promise<Host> {
  const root = await realpath(await mkdtemp(path.join(os.tmpdir(), "tarobird-assistants-"))); cleanups.push(() => rm(root, { recursive: true, force: true }));
  const stateDir = path.join(root, "host"), device = testDevice("phone");
  const start = async (first: boolean): Promise<Host> => {
    const hub = await HubServer.start({ stateDir, outsideAssistants: { port: 0, funnel: noFunnel, cloudflare: { detect: async () => ({ installed: false }) }, ...options.assistants } });
    let closed = false; const close = async () => { if (!closed) { closed = true; await hub.close(); } }; cleanups.push(close);
    if (first) await enrollTrusted(hub.auth, device);
    const owner = await ownerOf(hub, device);
    if (first && options.on !== false) expect((await owner.run({ action: "enable", enabled: true })).status).toBe(200);
    const local = (await owner.view()).addresses.find(entry => entry.way === "local")?.url ?? "";
    return { root, stateDir, hub, owner, address: local.replace(/\/mcp$/, ""), restart: async () => { await close(); return start(false); } };
  };
  return start(true);
}

/** A Bot with the real worker connection and a scripted engine. */
async function bot(h: Host, id: string, engine: CoreBridgeLike["handleAuthorizedMessage"], more: Partial<CoreBridgeLike> = {}) {
  const secret = randomBytes(32).toString("base64url"), stateDir = path.join(h.root, `worker-${id}`);
  await mkdir(stateDir, { recursive: true }); await writeFile(path.join(stateDir, "config.json"), JSON.stringify({ engine: "claude", locale: "en" }));
  await h.hub.store.db.run("INSERT INTO bots(id,name,secret_hash,engine) VALUES(?,?,?,'claude')", [id, id.toUpperCase(), hashSecret(secret)]);
  const gateway = await attachGateway({ stateDir, botId: id, secret, engine: "claude", url: `${h.hub.instanceUrl.replace("http", "ws")}/instance`, runtime: createCoreServiceRuntime(), bridge: { handleAuthorizedMessage: engine, ...more } });
  cleanups.push(async () => gateway.disconnect());
  await until(async () => (await h.hub.store.bots("owner")).find(entry => entry.id === id)?.online, `${id} online`);
}
const plainBot = (h: Host, id: string) => h.hub.store.db.run("INSERT INTO bots(id,name,secret_hash,engine) VALUES(?,?,?,'claude')", [id, id.toUpperCase(), hashSecret(id)]);

const challengeOf = (verifier: string) => createHash("sha256").update(verifier).digest("base64url");
const form = (values: Record<string, string>) => ({ method: "POST", headers: { "Content-Type": "application/x-www-form-urlencoded" }, body: new URLSearchParams(values).toString() });
const register = (address: string, client: Record<string, unknown>) => fetch(`${address}/mcp/oauth/register`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(client) });
async function begin(h: Host, client: { name?: string; redirect?: string } = {}) {
  const redirect = client.redirect ?? "https://grok.com/connectors/callback", verifier = randomBytes(32).toString("base64url"), state = randomBytes(8).toString("hex");
  const registered = await (await register(h.address, { client_name: client.name ?? "Grok", redirect_uris: [redirect] })).json() as { client_id: string };
  const query = { response_type: "code", client_id: registered.client_id, redirect_uri: redirect, code_challenge: challengeOf(verifier), code_challenge_method: "S256", state, resource: `${h.address}/mcp` };
  const page = await fetch(`${h.address}/mcp/oauth/authorize?${new URLSearchParams(query)}`, { redirect: "manual" }), html = await page.text();
  const status = /"path":"([^"]+)","key":"([^"]+)"/.exec(html), code = /aria-label="(\d{6})"/.exec(html)?.[1];
  return { clientId: registered.client_id, redirect, verifier, state, query, page, html, code: code!, status: async () => await (await fetch(h.address + status![1]!, { headers: { "X-Request-Key": status![2]! } })).json() as { state: string; location?: string },
    exchange: async (code: string, more: Record<string, string> = {}) => fetch(`${h.address}/mcp/oauth/token`, form({ grant_type: "authorization_code", code, code_verifier: verifier, client_id: registered.client_id, redirect_uri: redirect, resource: `${h.address}/mcp`, ...more })) };
}
async function connect(h: Host, level: AssistantLevel = "work", bots: AssistantBots = "all", client: Parameters<typeof begin>[1] = {}) {
  const started = await begin(h, client), request = (await h.owner.view()).requests.find(entry => entry.code === started.code)!;
  expect((await h.owner.run({ action: "approve", requestId: request.id, code: started.code, level, bots })).status).toBe(200);
  const answer = await started.status(), location = new URL(answer.location!);
  expect([location.searchParams.get("state"), location.searchParams.get("iss")]).toEqual([started.state, h.address]);
  const response = await started.exchange(location.searchParams.get("code")!), { access_token: token } = await response.json() as { access_token: string };
  expect(response.status).toBe(200);
  return assistant(h, token);
}
function assistant(h: Host, token: string) {
  const post = (body: unknown, headers: Record<string, string> = {}) => fetch(`${h.address}/mcp`, { method: "POST", headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json", Accept: "application/json, text/event-stream", ...headers }, body: JSON.stringify(body) });
  const rpc = async (method: string, params: unknown = {}) => { const response = await post({ jsonrpc: "2.0", id: 1, method, params }); return { status: response.status, body: await response.json() as any }; };
  const raw = async (name: string, input: Record<string, unknown> = {}) => (await rpc("tools/call", { name, arguments: input })).body as { result?: { structuredContent?: any; content: { type: string; text?: string; data?: string }[]; isError?: true }; error?: { message: string } };
  const call = async (name: string, input: Record<string, unknown> = {}) => { const answer = await raw(name, input); if (answer.error || answer.result!.isError) throw new Error(answer.error?.message ?? answer.result!.content[0]!.text); return answer.result!.structuredContent; };
  const tools = async () => ((await rpc("tools/list")).body.result.tools as { name: string }[]).map(tool => tool.name);
  return { token, id: token.split(".")[0]!, post, rpc, raw, call, tools };
}
/** fetch() does not let a test choose the Host header. */
const withHost = (address: string, route: string, hostHeader: string) => new Promise<{ status: number; body: string }>((resolve, reject) => {
  const { port } = new URL(address);
  http.get({ host: "127.0.0.1", port, path: route, headers: { Host: hostHeader } }, response => { let body = ""; response.on("data", chunk => { body += String(chunk); }); response.on("end", () => resolve({ status: response.statusCode!, body })); }).on("error", reject);
});

const hostedAgents = { name: "Cursor", redirect: "https://www.cursor.com/agents/mcp/oauth/callback" };
const hostedIdentity = { kind: "other", name: "Grok Bot / Cursor", returnsTo: "www.cursor.com" };

describe("who an assistant is", () => {
  it("is known by where its sign-in returns to, not by the name it claims", () => {
    const of = (redirect: string, name = "Grok") => { const { kind, name: shown, returnsTo } = assistantIdentity(assistantRedirect(redirect)!, name); return [kind, shown, returnsTo]; };
    expect(of("https://grok.com/cb", "anything")).toEqual(["grok", "Grok Bot", "grok.com"]);
    expect(of("https://auth.x.ai/cb")).toEqual(["grok", "Grok Bot", "auth.x.ai"]);
    expect(of("https://chatgpt.com/connector/oauth/abc")).toEqual(["chatgpt", "ChatGPT", "chatgpt.com"]);
    expect(of("https://claude.ai/api/mcp/auth_callback")).toEqual(["claude", "Claude", "claude.ai"]);
    // Muse publishes the first one (https://muse.ai/oauth/client.json) and still uses the second.
    for (const host of ["muse.ai", "agent.meta.ai"]) expect(of(`https://${host}/api/hatch/oauth/callback`)).toEqual(["muse", "Muse", host]);
    expect(of("https://poke.com/cb")).toEqual(["poke", "Poke", "poke.com"]);
    expect(of("cursor://anysphere.cursor-mcp/oauth/callback", "Cursor")).toEqual(["cursor", "Cursor", "cursor"]);
    expect(of("http://localhost:3118/callback", "Claude Code (tarobird)")).toEqual(["claude-code", "Claude Code", "localhost"]);
    expect(of("http://127.0.0.1:1455/callback", "Codex")).toEqual(["codex", "Codex", "127.0.0.1"]);
    // Another site keeps its own address next to whatever it calls itself.
    expect(of("https://grok.com.evil.example/cb", "Grok Bot")).toEqual(["other", "Grok Bot", "grok.com.evil.example"]);
    expect(of("https://notgrok.com/cb", "")).toEqual(["other", "notgrok.com", "notgrok.com"]);
  });
  it("recognises only the shared hosted callback, independently of the registered name", () => {
    for (const claim of ["Cursor", "Grok Bot", "Anyone"]) expect(assistantIdentity(new URL(hostedAgents.redirect), claim)).toEqual(hostedIdentity);
    for (const other of ["https://www.cursor.com/cb", hostedAgents.redirect + "/other", hostedAgents.redirect + "?agent=grok", hostedAgents.redirect.replace("www.", "app."), hostedAgents.redirect.replace(".com/", ".com:444/")]) {
      expect(assistantIdentity(new URL(other), "Grok Bot").kind).toBe("cursor");
    }
    expect(assistantIdentity(new URL(hostedAgents.redirect.replace(".com/", ".com.example/")), "Cursor")).toEqual({ kind: "other", name: "Cursor", returnsTo: "www.cursor.com.example" });
  });
  it("cannot return to a script, a file or an address with extras", () => {
    for (const bad of ["javascript:alert(1)", "data:text/html,x", "file:///etc/passwd", "http://example.com/cb", "https://a.example/cb#x", "https://user@a.example/cb", "tarocub://pair", "nothing"]) expect(assistantRedirect(bad), bad).toBeUndefined();
    for (const good of ["https://a.example/cb", "http://localhost/cb", "http://[::1]:9/cb", "cursor://x/cb"]) expect(assistantRedirect(good), good).toBeDefined();
  });
  it("travels in the ID of what it sends, for any name", () => {
    for (const name of ["Grok Bot", "口袋助手 🦜 ".repeat(9), "a".repeat(300), "", "\u202eevil\n"]) {
      const id = assistantClientId({ kind: "other", name }, "0123456789abcdef0123");
      expect(id).toMatch(/^[A-Za-z0-9_-]{1,128}$/);
      expect(assistantOrigin(id)).toEqual({ kind: "other", name: assistantDisplayName(name) });
    }
    expect(assistantClientId({ kind: "claude-code", name: "Claude Code" }, "a".repeat(20))).toMatch(/^asst_claude-code_/);
    for (const other of [undefined, null, "", "msg_1", "asst_other_short_QQ", "asst_nobody_0123456789abcdef0123_QUI"]) expect(assistantOrigin(other)).toBeUndefined();
  });
  it("binds every field of an owner's decision to its signature", () => {
    const commands: OutsideAssistantsCommand[] = [
      { action: "enable", enabled: true }, { action: "enable", enabled: false }, { action: "address", way: "tailscale", on: true }, { action: "address", way: "cloudflare", on: true }, { action: "address", way: "cloudflare", on: false },
      { action: "approve", requestId: "r", code: "000001", level: "read", bots: "all" }, { action: "approve", requestId: "r", code: "000001", level: "work", bots: "all" }, { action: "approve", requestId: "r", code: "000002", level: "read", bots: "all" },
      { action: "approve", requestId: "r", code: "000001", level: "read", bots: ["a"] }, { action: "approve", requestId: "r", code: "000001", level: "read", bots: ["a", "b"] }, { action: "approve", requestId: "s", code: "000001", level: "read", bots: "all" },
      { action: "reject", requestId: "r" }, { action: "update", id: "r", level: "read", bots: "all" }, { action: "revoke", id: "r" },
    ];
    expect(new Set(commands.map(outsideAssistantsProofText)).size).toBe(commands.length);
    expect(outsideAssistantsCommandSchema.safeParse({ action: "approve", requestId: "r", code: "000001", level: "read", bots: [] }).success).toBe(false);
  });
});

describe("a device older than the Host", () => {
  it("leaves out what it cannot read instead of failing", () => {
    const request = { id: "one", name: "Grok Bot", kind: "grok", returnsTo: "grok.com", code: "123456", createdAt: 1, expiresAt: 2 };
    const local = { way: "local", state: "ready", url: "http://127.0.0.1:1/mcp", fixed: true, switchable: false };
    expect(parseOutsideAssistantsView({ v: 1, enabled: true, later: 1, addresses: [{ ...local, later: 1 }, { ...local, way: "satellite" }], assistants: [{ id: "x", level: "royal" }], requests: [request, { ...request, code: "12" }] }))
      .toEqual({ v: 1, enabled: true, addresses: [local], assistants: [], requests: [request] });
    expect(parseAssistantRequests({ requests: [{ ...request, later: 1 }, { ...request, kind: "later" }] })).toEqual([request]);
    const mark = conversationSchema.shape.assistant;
    expect([mark.parse({ kind: "later", name: "New", more: 1 }), mark.parse("later"), mark.parse(undefined)]).toEqual([{ kind: "other", name: "New" }, undefined, undefined]);
  });
});

it("can be signed for by the App on every platform", async () => {
  // Desktop, iPhone and Android sign outside the web view, each from its own list.
  for (const signer of ["src-tauri/src/device_actions.rs", "ios/App/App/DeviceIdentity.swift", "android/app/src/main/java/com/tarobot/client/DeviceIdentity.java"])
    expect(await readFile(path.join(import.meta.dirname, "../client", signer), "utf8"), signer).toContain("outside-assistants");
});

describe("the address", () => {
  it("does not exist until the owner turns it on, and is gone after turning it off", async () => {
    const h = await host({ on: false });
    expect(await h.owner.view()).toEqual({ v: 1, enabled: false, addresses: [], assistants: [], requests: [] });
    for (const route of ["/mcp", "/.well-known/oauth-authorization-server"]) expect((await fetch(h.hub.url + route, { method: route === "/mcp" ? "POST" : "GET" })).status).not.toBe(200);
    expect((await h.owner.run({ action: "address", way: "cloudflare", on: true })).body).toEqual({ error: "outside_assistants_off" });
    const on = await h.owner.run({ action: "enable", enabled: true });
    expect(on.body.addresses.map((entry: any) => [entry.way, entry.state, entry.problem])).toEqual([["relay", "unavailable", "no_relay"], ["own", "off", undefined], ["tailscale", "unavailable", "not_installed"], ["cloudflare", "unavailable", "not_installed"], ["local", "ready", undefined]]);
    h.address = on.body.addresses.at(-1).url.replace(/\/mcp$/, "");
    const grok = await connect(h);
    expect((await h.owner.run({ action: "enable", enabled: false })).body).toMatchObject({ enabled: false, assistants: [{ name: "Grok Bot" }] });
    await expect(fetch(`${h.address}/mcp`)).rejects.toThrow();
    const again = await h.owner.run({ action: "enable", enabled: true });
    // Turning it back on keeps the connections the owner approved before.
    expect(await assistant({ ...h, address: again.body.addresses.at(-1).url.replace(/\/mcp$/, "") }, grok.token).tools()).toContain("list_bots");
  });
  it("offers a temporary address only once its new name can be reached", async () => {
    const children: (EventEmitter & { kill(): boolean })[] = [], asked: string[] = []; let published = false;
    const spawnProcess = (() => {
      const child = Object.assign(new EventEmitter(), { stdout: new PassThrough(), stderr: new PassThrough(), exitCode: null as number | null, signalCode: null, killed: false, kill() { child.exitCode = 0; child.killed = true; child.emit("exit", 0); return true; } });
      children.push(child); setImmediate(() => child.stderr.write(`INF |  https://new-name-${children.length}.trycloudflare.com  |\n`));
      return child;
    }) as unknown as NonNullable<OutsideAssistantsOptions["cloudflare"]>["spawnProcess"];
    const h = await host({ assistants: { cloudflare: { detect: async () => ({ installed: true, path: "cloudflared" }), spawnProcess: spawnProcess! }, addressExists: async origin => { asked.push(origin); return published; }, nameCheckMs: 5 } });
    const address = async () => { const { state, url } = (await h.owner.view()).addresses.find(entry => entry.way === "cloudflare")!; return { state, url }; };
    await h.owner.run({ action: "address", way: "cloudflare", on: true });
    await until(async () => asked.length > 2, "the name was looked up");
    expect(await address()).toEqual({ state: "starting", url: undefined });
    // Cancelling while the name is missing ends the wait and the tunnel.
    await h.owner.run({ action: "address", way: "cloudflare", on: false });
    await until(async () => (await address()).state === "off", "cancelled");
    expect(children.map(child => (child as unknown as { killed: boolean }).killed)).toEqual([true]);
    await h.owner.run({ action: "address", way: "cloudflare", on: true });
    await until(async () => asked.includes("https://new-name-2.trycloudflare.com"), "the second name was looked up");
    published = true;
    await until(async () => (await address()).state === "ready", "ready");
    expect(await address()).toEqual({ state: "ready", url: "https://new-name-2.trycloudflare.com/mcp" });
  });
  it("knows a temporary address that nobody can reach yet", async () => {
    const answers = vi.spyOn(globalThis, "fetch"), names = vi.fn<(name: string) => Promise<string[]>>(), failed = (code: string) => Object.assign(new TypeError("fetch failed"), { cause: { code } });
    const exists = () => temporaryAddressExists("https://new-name.trycloudflare.com", new AbortController().signal, names);
    // The system would remember "does not exist" for a long time: it is not asked before the name is there.
    names.mockRejectedValueOnce(Object.assign(new Error(), { code: "ENOTFOUND" })); expect(await exists()).toBe(false);
    expect(names).toHaveBeenCalledWith("new-name.trycloudflare.com", expect.anything()); expect(answers).not.toHaveBeenCalled();
    names.mockResolvedValue(["203.0.113.7"]);
    answers.mockResolvedValueOnce(new Response("error code: 1033", { status: 530 })); expect(await exists()).toBe(false);
    answers.mockResolvedValueOnce(new Response("{}")); expect(await exists()).toBe(true);
    // This computer's own network must not hold back an address others can use.
    answers.mockRejectedValueOnce(failed("ECONNRESET")); expect(await exists()).toBe(true);
    answers.mockRejectedValueOnce(failed("ENOTFOUND")); expect(await exists()).toBe(true);
    // Name servers that cannot be asked directly: the system decides.
    names.mockRejectedValue(Object.assign(new Error(), { code: "ETIMEOUT" }));
    answers.mockRejectedValueOnce(failed("ENOTFOUND")); expect(await exists()).toBe(false);
    answers.mockResolvedValueOnce(new Response("{}")); expect(await exists()).toBe(true);
  });
  it("needs a fresh signature of an owner device for every change", async () => {
    const h = await host({ on: false }), command: OutsideAssistantsCommand = { action: "enable", enabled: true };
    const post = async (body: unknown, token = h.owner.token) => (await fetch(h.hub.url + OUTSIDE_ASSISTANTS_PATH, { method: "POST", headers: { Authorization: `Bearer ${token}` }, body: JSON.stringify(body) })).status;
    const proof = async (signed: OutsideAssistantsCommand) => (await signedDeviceAction(h.hub.url, h.owner.token, h.owner.device.privateKey, { operation: "outside-assistants", target: hashSecret(outsideAssistantsProofText(signed)) })).proof;
    expect(await post({ command })).toBeGreaterThanOrEqual(400);
    expect(await post({ command, proof: await proof({ action: "enable", enabled: false }) })).toBeGreaterThanOrEqual(400);
    expect(await post({ command, proof: await proof(command) }, "none")).toBe(401);
    const once = await proof(command);
    expect(await post({ command, proof: once })).toBe(200);
    expect(await post({ command, proof: once })).toBeGreaterThanOrEqual(400);
  });
  it("describes itself the way each assistant looks for it, only under names it really has", async () => {
    const h = await host(), get = async (route: string) => (await fetch(h.address + route)).json();
    for (const route of ["/.well-known/oauth-protected-resource", "/.well-known/oauth-protected-resource/mcp"]) expect(await get(route)).toMatchObject({ resource: `${h.address}/mcp`, authorization_servers: [h.address] });
    expect(await get("/.well-known/oauth-authorization-server")).toMatchObject({ issuer: h.address, authorization_endpoint: `${h.address}/mcp/oauth/authorize`, code_challenge_methods_supported: ["S256"], token_endpoint_auth_methods_supported: ["none"] });
    const { port } = new URL(h.address);
    expect(JSON.parse((await withHost(h.address, "/.well-known/oauth-authorization-server", `localhost:${port}`)).body).issuer).toBe(`http://localhost:${port}`);
    for (const name of ["evil.example", `evil.example:${port}`, "127.0.0.1:1"]) expect((await withHost(h.address, "/.well-known/oauth-authorization-server", name)).status, name).toBe(404);
    // Nothing else of the Host is behind this address.
    for (const route of ["/", "/api/bots", "/api/bootstrap", "/instance", OUTSIDE_ASSISTANTS_PATH]) expect((await fetch(h.address + route)).status, route).toBe(404);
  });
  it("asks for a sign-in, and never talks to web pages", async () => {
    const h = await host(), post = (headers: Record<string, string>) => fetch(`${h.address}/mcp`, { method: "POST", headers, body: "{}" });
    const unknown = await post({});
    expect([unknown.status, unknown.headers.get("www-authenticate")]).toEqual([401, `Bearer resource_metadata="${h.address}/.well-known/oauth-protected-resource/mcp"`]);
    expect((await post({ Authorization: `Bearer assistant_${"0".repeat(20)}.${"a".repeat(43)}` })).headers.get("www-authenticate")).toContain('error="invalid_token"');
    expect((await post({ Origin: "https://evil.example" })).status).toBe(403);
    expect((await fetch(`${h.address}/mcp`)).status).toBe(405);
    // The App's own session is not a way in either.
    expect((await post({ Authorization: `Bearer ${h.owner.token}` })).status).toBe(401);
  });
});

describe("signing in", () => {
  it("shows the shared name and actual destination on both sides, including a previous connection", async () => {
    const h = await host(), started = await begin(h, hostedAgents);
    expect(started.html).toContain("Connect Grok Bot / Cursor to TaroBird");
    expect(started.html).toContain("www.cursor.com");
    const [request] = (await h.owner.view()).requests;
    expect(request).toMatchObject({ ...hostedIdentity, code: started.code });
    await h.owner.run({ action: "reject", requestId: request!.id });

    const reader = await connect(h, "read", "all", hostedAgents);
    expect((await h.owner.view()).assistants[0]).toMatchObject(hostedIdentity);
    // Old Hosts stored the return host but not the path. Grok also registers localhost.
    const db = h.hub.store.db, key = "outside-assistant:" + reader.id;
    const row = JSON.parse((await db.get<{ value: string }>("SELECT value FROM meta WHERE key=?", [key]))!.value);
    const legacy = JSON.stringify({ ...row, kind: "cursor", name: "Cursor" });
    await db.run("UPDATE meta SET value=? WHERE key=?", [legacy, key]);
    const registration = "outside-assistant-client:" + row.clientId;
    const client = JSON.parse((await db.get<{ value: string }>("SELECT value FROM meta WHERE key=?", [registration]))!.value);
    client.redirectUris.push("http://localhost:8787");
    await db.run("UPDATE meta SET value=? WHERE key=?", [JSON.stringify(client), registration]);
    expect((await h.owner.view()).assistants[0]).toMatchObject({ ...hostedIdentity, id: reader.id, level: "read" });
    expect(await h.hub.outsideAssistants.granted(db, reader.id)).toMatchObject(hostedIdentity);
    expect(await reader.tools()).toContain("list_bots");
    expect(await reader.tools()).not.toContain("start_conversation");
    expect((await db.get<{ value: string }>("SELECT value FROM meta WHERE key=?", [key]))!.value).toBe(legacy);
    client.redirectUris.push("https://www.cursor.com/another-callback");
    await db.run("UPDATE meta SET value=? WHERE key=?", [JSON.stringify(client), registration]);
    expect((await h.owner.view()).assistants[0]).toMatchObject({ name: "Cursor", kind: "cursor" });
  });
  it("shows six digits on both sides and hands over one token after the owner allowed it", async () => {
    const h = await host(), started = await begin(h);
    expect(started.page.status).toBe(200);
    expect(started.html).toContain("Connect Grok Bot to TaroBird");
    expect(started.page.headers.get("content-security-policy")).toContain("frame-ancestors 'none'");
    const view = await h.owner.view();
    expect(view.requests).toEqual([expect.objectContaining({ name: "Grok Bot", kind: "grok", returnsTo: "grok.com", code: started.code })]);
    // Reloading keeps the digits; the page alone can approve nothing.
    expect(await (await fetch(`${h.address}/mcp/oauth/authorize?${new URLSearchParams(started.query)}`)).text()).toContain(`aria-label="${started.code}"`);
    expect((await h.owner.view()).requests).toHaveLength(1);
    // Every owner device asks for just this list when the Host says so.
    const waiting = (token: string) => fetch(`${h.hub.url}${OUTSIDE_ASSISTANTS_PATH}?requests=1`, { headers: { Authorization: `Bearer ${token}` } });
    expect(await (await waiting(h.owner.token)).json()).toEqual({ requests: view.requests });
    expect((await waiting("nobody")).status).toBe(401);
    expect(await started.status()).toEqual({ state: "waiting" });
    const wrong = started.code === "000000" ? "000001" : "000000", id = view.requests[0]!.id;
    expect((await h.owner.run({ action: "approve", requestId: id, code: wrong, level: "work", bots: "all" })).body).toEqual({ error: "assistant_code_mismatch" });
    expect((await h.owner.run({ action: "approve", requestId: id, code: started.code, level: "work", bots: ["nobody"] })).status).toBe(410);
    const allowed = await h.owner.run({ action: "approve", requestId: id, code: started.code, level: "work", bots: "all" });
    expect([allowed.status, allowed.body.requests, allowed.body.assistants]).toEqual([200, [], []]);
    const code = new URL((await started.status()).location!).searchParams.get("code")!;
    const answer = await started.exchange(code);
    expect(answer.headers.get("cache-control")).toBe("no-store");
    const { access_token: token, token_type } = await answer.json() as any;
    expect(token_type).toBe("Bearer");
    expect((await h.owner.view()).assistants).toEqual([expect.objectContaining({ name: "Grok Bot", kind: "grok", level: "work", bots: "all" })]);
    // One use: neither the code nor the page gives out a second one.
    expect((await started.exchange(code)).status).toBe(400);
    expect(await started.status()).toEqual({ state: "expired" });
    // Only a digest is stored.
    const stored = await h.hub.store.db.all<{ value: string }>("SELECT value FROM meta WHERE key GLOB 'outside-assistant*'");
    expect(JSON.stringify(stored)).not.toContain(token.split(".")[1]);
    expect(JSON.stringify(await h.hub.store.db.all("SELECT * FROM audit_log"))).not.toContain(token.split(".")[1]);
  });
  it("sends the assistant back without access when the owner refuses, and rests after repeated refusals", async () => {
    const h = await host();
    for (let round = 0; round < 3; round++) {
      const started = await begin(h), [request] = (await h.owner.view()).requests;
      expect((await h.owner.run({ action: "reject", requestId: request!.id })).body.requests).toEqual([]);
      const answer = await started.status();
      expect(answer.state).toBe("rejected");
      expect(new URL(answer.location!).searchParams.get("error")).toBe("access_denied");
      expect((await h.owner.run({ action: "approve", requestId: request!.id, code: started.code, level: "full", bots: "all" })).body).toEqual({ error: "assistant_request_expired" });
    }
    const blocked = await begin(h);
    expect([blocked.page.status, (await h.owner.view()).requests]).toEqual([429, []]);
    expect((await h.owner.view()).assistants).toEqual([]);
  });
  it("binds the code to the program, its key and its return address", async () => {
    const h = await host();
    const code = async (started: Awaited<ReturnType<typeof begin>>) => { const request = (await h.owner.view()).requests.find(entry => entry.code === started.code)!; await h.owner.run({ action: "approve", requestId: request.id, code: started.code, level: "read", bots: "all" }); return new URL((await started.status()).location!).searchParams.get("code")!; };
    for (const wrong of [{ code_verifier: "b".repeat(43) }, { client_id: `client_${"0".repeat(32)}` }, { redirect_uri: "https://grok.com/other" }] as Record<string, string>[]) {
      const started = await begin(h), secret = await code(started);
      expect((await started.exchange(secret, wrong)).status, JSON.stringify(wrong)).toBe(400);
      expect((await started.exchange(secret)).status).toBe(400);
    }
    const started = await begin(h);
    expect((await started.exchange(await code(started), { resource: "https://elsewhere.example/mcp" })).status).toBe(400);
    const other = await begin(h), ask = async (change: Record<string, string>) => fetch(`${h.address}/mcp/oauth/authorize?${new URLSearchParams({ ...other.query, ...change })}`, { redirect: "manual" });
    for (const change of [{ client_id: "client_unknown" }, { redirect_uri: "https://evil.example/cb" }] as Record<string, string>[]) expect((await ask(change)).status, JSON.stringify(change)).toBe(400);
    for (const [change, error] of [[{ code_challenge_method: "plain" }, "invalid_request"], [{ response_type: "token" }, "unsupported_response_type"], [{ resource: "https://elsewhere.example/mcp" }, "invalid_target"]] as const) {
      const response = await ask(change);
      expect([response.status, new URL(response.headers.get("location")!).searchParams.get("error")]).toEqual([302, error]);
    }
    for (const redirect of ["javascript:alert(1)", "http://example.com/cb"]) expect((await register(h.address, { redirect_uris: [redirect] })).status).toBe(400);
  });
  it("lets a program on this computer return to any free port, and replaces its token when it signs in again", async () => {
    const h = await host(), registered = await (await register(h.address, { client_name: "Claude Code (tarobird)", redirect_uris: ["http://localhost/callback"] })).json() as { client_id: string };
    const signIn = async (port: number) => {
      const verifier = randomBytes(32).toString("base64url"), redirect = `http://localhost:${port}/callback`;
      const html = await (await fetch(`${h.address}/mcp/oauth/authorize?${new URLSearchParams({ response_type: "code", client_id: registered.client_id, redirect_uri: redirect, code_challenge: challengeOf(verifier), code_challenge_method: "S256" })}`)).text();
      const code = /aria-label="(\d{6})"/.exec(html)![1]!, [, statusPath, key] = /"path":"([^"]+)","key":"([^"]+)"/.exec(html)!, [request] = (await h.owner.view()).requests;
      expect(request).toMatchObject({ kind: "claude-code", name: "Claude Code", returnsTo: "localhost" });
      await h.owner.run({ action: "approve", requestId: request!.id, code, level: "work", bots: "all" });
      const { location } = await (await fetch(h.address + statusPath, { headers: { "X-Request-Key": key! } })).json() as { location: string };
      expect(location.startsWith(redirect)).toBe(true);
      return (await (await fetch(`${h.address}/mcp/oauth/token`, form({ grant_type: "authorization_code", code: new URL(location).searchParams.get("code")!, code_verifier: verifier, client_id: registered.client_id, redirect_uri: redirect }))).json() as { access_token: string }).access_token;
    };
    const first = assistant(h, await signIn(41_001)), second = assistant(h, await signIn(41_002));
    expect((await h.owner.view()).assistants).toHaveLength(1);
    expect([(await first.post({})).status, (await second.rpc("ping")).status]).toEqual([401, 200]);
  });
});

describe("what a connected assistant may do", () => {
  it("offers exactly the tools of its level", async () => {
    const h = await host(), read = await (await connect(h, "read")).tools(), work = await (await connect(h, "work")).tools(), full = await (await connect(h, "full")).tools();
    expect(read).toEqual(["list_bots", "list_conversations", "read_conversation", "search_messages", "get_task", "list_pending_questions", "get_changes", "get_file", "get_usage"]);
    expect(work.filter(name => !read.includes(name))).toEqual(["start_conversation", "send_message", "steer", "stop", "answer_question"]);
    expect(full.filter(name => !work.includes(name))).toEqual(["list_engines", "create_bot", "create_group", "rename_conversation", "archive_conversation", "list_schedules", "create_schedule", "change_schedule", "list_teamworks", "get_teamwork", "run_teamwork", "stop_teamwork", "open_terminal", "list_terminals", "terminal_input", "terminal_output", "close_terminal"]);
    const reader = await connect(h, "read");
    expect((await reader.raw("start_conversation", { bot_id: "a", text: "x" })).error).toMatchObject({ code: -32602 });
  });
  it("loses access with the next request once revoked, changed or unreadable, and survives a restart", async () => {
    let h = await host(); const grok = await connect(h, "full"), claude = await connect(h, "read", "all", { redirect: "https://claude.ai/api/mcp/auth_callback" });
    h = await h.restart();
    const back = assistant(h, grok.token), other = assistant(h, claude.token);
    expect((await back.tools()).length).toBeGreaterThan((await other.tools()).length);
    await h.owner.run({ action: "update", id: back.id, level: "read", bots: "all" });
    expect(await back.tools()).toEqual(await other.tools());
    // A stored grant stays what was approved even if a level means more later.
    const key = `outside-assistant:${back.id}`, row = JSON.parse((await h.hub.store.db.get<{ value: string }>("SELECT value FROM meta WHERE key=?", [key]))!.value);
    expect(row.permissions).toEqual(ASSISTANT_LEVELS.read);
    await h.hub.store.db.run("UPDATE meta SET value=? WHERE key=?", [JSON.stringify({ ...row, level: "full", permissions: ["bots.read"] }), key]);
    expect(await back.tools()).toEqual(["list_bots"]);
    await h.hub.store.db.run("UPDATE meta SET value=? WHERE key=?", [JSON.stringify({ ...row, permissions: ["bots.read", "everything"] }), key]);
    expect((await back.post({})).status).toBe(401);
    const revoked = await h.owner.run({ action: "revoke", id: other.id });
    expect(revoked.body.assistants).toEqual([]);
    expect((await other.post({ jsonrpc: "2.0", id: 1, method: "ping" })).status).toBe(401);
    expect((await h.owner.run({ action: "revoke", id: other.id })).status).toBe(404);
  });
  it("sees only the Bots it was given, and nothing of the others' conversations", async () => {
    const h = await host(); for (const id of ["alpha", "beta"]) await plainBot(h, id);
    const { store } = h.hub, mine = await store.createConversation("owner", ["alpha"], "Alpha work", "c_alpha"), hidden = await store.createConversation("owner", ["beta"], "Beta secret", "c_beta"), both = await store.createConversation("owner", ["alpha", "beta"], "Both", "c_both", { type: "group" });
    const secret = await store.sendMessage("owner", { conversationId: hidden.id, clientMsgId: "m_beta", text: "needle in beta", attachments: [] });
    await store.sendMessage("owner", { conversationId: mine.id, clientMsgId: "m_alpha", text: "needle in alpha", attachments: [] });
    const grok = await connect(h, "full", ["alpha"]);
    expect((await grok.call("list_bots")).bots.map((entry: any) => entry.bot_id)).toEqual(["alpha"]);
    expect((await grok.call("list_conversations")).conversations.map((entry: any) => entry.conversation_id)).toEqual([mine.id]);
    expect((await grok.call("search_messages", { query: "needle" })).results.map((entry: any) => entry.conversation_id)).toEqual([mine.id]);
    for (const [tool, input] of [
      ["read_conversation", { conversation_id: hidden.id }], ["read_conversation", { conversation_id: both.id }], ["get_task", { conversation_id: hidden.id, message_id: secret.message.id }],
      ["start_conversation", { bot_id: "beta", text: "x" }], ["send_message", { conversation_id: hidden.id, text: "x" }], ["stop", { conversation_id: hidden.id }], ["get_changes", { conversation_id: hidden.id }],
      ["create_group", { title: "x", bot_ids: ["alpha", "beta"] }], ["create_bot", { name: "x", engine: "claude" }], ["list_schedules", { bot_id: "beta" }], ["rename_conversation", { conversation_id: both.id, title: "x" }], ["list_conversations", { bot_id: "beta" }],
    ] as const) await expect(grok.call(tool, input), tool).rejects.toThrow(/not open(?:ed)? (?:to|this Bot)|has not opened/);
    expect((await store.conversationForUser("owner", both.id))?.title).toBe("Both");
  });
  it("applies the actual grants before creating a chat or queuing a command, without a second approval", async () => {
    const h = await host(); await bot(h, "alpha", async () => ({ text: "ok" }));
    const { store } = h.hub, client = await connect(h, "work", ["alpha"]);
    const room = await store.createConversation("owner", ["alpha"], "Commands", "cmd_room");
    const send = (text: string) => client.call("send_message", { conversation_id: room.id, text });
    const before = await store.conversations("owner");
    await expect(client.call("start_conversation", { bot_id: "alpha", text: " /queue@Alpha  /YOLO unsafe" })).rejects.toThrow("assistant_command_forbidden");
    expect(await store.conversations("owner")).toEqual(before);
    for (const cmd of ["/yolo unsafe", "/q /model new", "/QUEUE\n/fast@alpha on", "/cron list", "/steer off", "/group"]) {
      await expect(send(cmd)).rejects.toThrow("assistant_command_forbidden");
    }
    await expect(send("/fan beta test")).rejects.toThrow("assistant_peers_forbidden");
    await store.db.run("UPDATE bots SET engine='pi' WHERE id='alpha'");
    await expect(send("/trust")).rejects.toThrow("assistant_command_forbidden");
    await store.db.run("UPDATE bots SET engine='claude' WHERE id='alpha'");
    for (const cmd of ["Explain /yolo", "/goal status", "/q /compact", "/btw advice", "/my-skill", "/import changes"]) {
      expect((await send(cmd)).message_id).toBeTruthy();
    }
    await h.owner.run({ action: "update", id: client.id, level: "full", bots: ["alpha"] });
    expect(await client.tools()).not.toContain("create_bot");
    expect((await send("/q /fast on")).message_id).toBeTruthy();
    expect((await client.call("start_conversation", { bot_id: "alpha", text: "/yolo on" })).message_id).toBeTruthy();
    await expect(send("/kanban show")).rejects.toThrow("assistant_peers_forbidden");
    await h.owner.run({ action: "update", id: client.id, level: "full", bots: "all" });
    expect(await client.tools()).toContain("create_bot");
    expect((await send("/board list")).message_id).toBeTruthy();
    await h.owner.run({ action: "update", id: client.id, level: "work", bots: "all" });
    await expect(send("/fast on")).rejects.toThrow("assistant_command_forbidden");
  });

  it("resolves both inherited and independent topic rosters before listing or accessing a conversation", async () => {
    const h = await host(); await plainBot(h, "alpha"); await plainBot(h, "beta");
    const { store } = h.hub, client = await connect(h, "full", ["alpha", "beta"]);
    const group = await store.createConversation("owner", ["alpha", "beta"], "Mixed", "mixed_group", { type: "group" });
    const topic = await store.createConversation("owner", [], "Test topic", "mixed_topic", { parentId: group.id });
    const read = () => client.call("read_conversation", { conversation_id: topic.id });
    const list = async () => (await client.call("list_conversations")).conversations.map((c: any) => c.conversation_id);
    const remote = (id: string, active: number) => store.db.run(
      `INSERT INTO group_session_members(conversation_id,group_id,member_key,kind,host_id,host_name,bot_id,session_id,session_title,
        name_snapshot,engine_snapshot,joined_at,joined_after_seq,history_visibility_json,active)
       VALUES(?,?,'remote_member','remote','peer_host','Peer host','qa','peer_session','Remote chat','QA','codex',?,0,'{"kind":"none"}',?)`,
      [id, group.id, Date.now(), active]);
    expect(await list()).toContain(topic.id);
    await remote(group.id, 1);
    expect(await list()).not.toContain(topic.id);
    await expect(read()).rejects.toThrow("conversation_forbidden");
    await remote(topic.id, 0);
    expect(await list()).toEqual([topic.id]);
    await read();
    await store.db.run("UPDATE group_session_members SET active=1 WHERE conversation_id=?", [topic.id]);
    await expect(read()).rejects.toThrow("conversation_forbidden");
    await h.owner.run({ action: "update", id: client.id, level: "full", bots: "all" });
    expect(await list()).toContain(topic.id);
    await read();
  });

  it("can neither see nor decide who is connected, and is no device of the owner", async () => {
    const h = await host(), grok = await connect(h, "full");
    for (const url of [h.hub.url, h.address]) for (const route of [OUTSIDE_ASSISTANTS_PATH, "/api/devices", "/api/bots"]) expect([401, 404]).toContain((await fetch(url + route, { headers: { Authorization: `Bearer ${grok.token}` } })).status);
    const session = h.hub.outsideAssistants.session((await h.hub.outsideAssistants.granted(h.hub.store.db, grok.id))!);
    await expect(h.hub.auth.consumeAssistantAction(session, "a".repeat(64), { nonce: "x", signature: "x" })).rejects.toThrow();
  });
  it("cannot widen itself through a Bot name, an ID or extra fields", async () => {
    const h = await host(), grok = await connect(h, "work");
    for (const input of [{ bot_id: "../x", text: "x" }, { bot_id: "alpha", text: "x", level: "full" }, { text: "x" }]) await expect(grok.call("start_conversation", input)).rejects.toThrow("Invalid input");
  });
});

describe("working with Bots", () => {
  it("starts a conversation, follows it to the answer and leaves its mark on both", async () => {
    const h = await host(); let finish!: (value: { text: string }) => void;
    const engine = vi.fn<CoreBridgeLike["handleAuthorizedMessage"]>(() => new Promise(resolve => { finish = resolve; }));
    await bot(h, "alpha", engine);
    const grok = await connect(h);
    expect((await grok.call("list_bots")).bots).toEqual([expect.objectContaining({ bot_id: "alpha", name: "ALPHA", engine: "claude", online: true })]);
    const task = await grok.call("start_conversation", { bot_id: "alpha", text: "Check the login page" });
    expect(["queued", "running"]).toContain(task.status);
    await until(async () => !!finish, "engine started");
    expect(engine.mock.calls[0]![0].text).toContain("Check the login page");
    expect((await grok.call("get_task", { conversation_id: task.conversation_id, message_id: task.message_id })).status).toBe("running");
    const waiting = grok.call("get_task", { conversation_id: task.conversation_id, message_id: task.message_id, wait_seconds: 20 });
    await new Promise(resolve => setTimeout(resolve, 300));
    const finished = Date.now();
    finish({ text: "The login page works." });
    // Only the answer: the card's own status line is not part of it.
    const done = await waiting;
    expect(done).toMatchObject({ status: "done", replies: [{ bot_id: "alpha", status: "done", text: "The login page works." }] });
    expect(Date.parse(done.replies[0].updated_at)).toBeGreaterThanOrEqual(finished);
    // An ordinary conversation of the owner that knows where it came from.
    const conversation = (await h.hub.store.conversations("owner")).find(entry => entry.id === task.conversation_id) as Conversation;
    expect(conversation.assistant).toEqual({ kind: "grok", name: "Grok Bot" });
    const { messages } = await h.hub.store.listMessages("owner", task.conversation_id), sent = messages.find(message => message.id === task.message_id)!;
    expect([sent.authorType, assistantOrigin(sent.clientMsgId)]).toEqual(["user", { kind: "grok", name: "Grok Bot" }]);
    expect((await grok.call("read_conversation", { conversation_id: task.conversation_id })).messages).toEqual([expect.objectContaining({ from: "user", text: "Check the login page" }), expect.objectContaining({ from: "ALPHA", text: "The login page works." })]);
    expect((await h.owner.view()).assistants[0]).toMatchObject({ lastTool: "read_conversation" });
  });
  it("hands files over and takes files back", async () => {
    const h = await host(), seen: string[] = [];
    await bot(h, "alpha", async input => { seen.push(input.text); return { text: "ok" }; });
    const grok = await connect(h);
    const task = await grok.call("start_conversation", { bot_id: "alpha", text: "Read this", title: "Notes", files: [{ name: "notes.md", text: "# Hello" }, { name: "dot.png", mime: "image/png", content_base64: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==" }] });
    const [message] = (await grok.call("read_conversation", { conversation_id: task.conversation_id })).messages;
    const files = Object.fromEntries(message.files.map((file: any) => [file.name, file.file_id]));
    expect(await grok.call("get_file", { file_id: files["notes.md"] })).toMatchObject({ name: "notes.md", text: "# Hello" });
    const picture = (await grok.raw("get_file", { file_id: files["dot.png"] })).result!;
    expect(picture.content[1]).toMatchObject({ type: "image", data: expect.stringMatching(/^iVBOR/) });
    await expect(grok.call("start_conversation", { bot_id: "alpha", text: "x", files: [{ name: "a", text: "x", content_base64: "eA==" }] })).rejects.toThrow("Invalid input");
    const other = await connect(h, "read", "all", { redirect: "https://claude.ai/api/mcp/auth_callback" });
    await plainBot(h, "beta"); await h.owner.run({ action: "update", id: other.id, level: "read", bots: ["beta"] });
    await expect(other.call("get_file", { file_id: files["notes.md"] })).rejects.toThrow("not open to you");
  });
  it("answers a question with an option or its own words", async () => {
    const h = await host(), received: unknown[] = [];
    await bot(h, "alpha", async input => { received.push(await input.onApprovalRequest!({ engine: "claude", toolName: "AskUserQuestion", toolInput: { questions: [{ question: "Which format?", header: "Format", options: [{ label: "Table" }, { label: "List" }] }, { question: "Anything else?", options: [{ label: "No" }, { label: "Yes" }] }] } })); return { text: "Formatted" }; });
    const grok = await connect(h), task = await grok.call("start_conversation", { bot_id: "alpha", text: "Format it" });
    const asked = await grok.call("get_task", { conversation_id: task.conversation_id, message_id: task.message_id, wait_seconds: 20 });
    expect(asked).toMatchObject({ status: "needs_input", waiting_for: [{ kind: "question", bot_id: "alpha", questions: [{ question: "Which format?", options: [{ option: 1, label: "Table" }, { option: 2, label: "List" }] }, { question: "Anything else?" }] }] });
    const [open] = (await grok.call("list_pending_questions")).waiting;
    await expect(grok.call("answer_question", { message_id: open.message_id, answers: [{ options: [3] }, { options: [1] }] })).rejects.toThrow("assistant_answer_invalid");
    await expect(grok.call("answer_question", { message_id: open.message_id, decision: "allow_once" })).rejects.toThrow("assistant_answer_invalid");
    expect(await grok.call("answer_question", { message_id: open.message_id, answers: [{ options: [2] }, { text: "Sort it by date" }] })).toMatchObject({ answered: true });
    // The question is not offered a second time while the Bot takes the answer.
    expect((await grok.call("list_pending_questions")).waiting).toEqual([]);
    expect(await grok.call("get_task", { conversation_id: task.conversation_id, message_id: task.message_id, wait_seconds: 20 })).toMatchObject({ status: "done" });
    expect(JSON.stringify(received)).toContain("List"); expect(JSON.stringify(received)).toContain("Sort it by date");
    await expect(grok.call("answer_question", { message_id: open.message_id, answers: [{ options: [1] }, { options: [1] }] })).rejects.toThrow(/already answered|Nothing is waiting/);
  });
  it("allows or refuses a permission request", async () => {
    const h = await host(), received: any[] = [];
    await bot(h, "alpha", async input => { received.push(await input.onApprovalRequest!({ engine: "claude", toolName: "Bash", toolInput: { command: "npm test" } })); return { text: "Finished" }; });
    const grok = await connect(h);
    for (const decision of ["allow_once", "deny"] as const) {
      const task = await grok.call("start_conversation", { bot_id: "alpha", text: "Run the tests" });
      const asked = await grok.call("get_task", { conversation_id: task.conversation_id, message_id: task.message_id, wait_seconds: 20 });
      expect(asked.waiting_for[0]).toMatchObject({ kind: "approval", detail: expect.stringContaining("npm test"), decisions: expect.arrayContaining(["allow_once", "deny"]) });
      await grok.call("answer_question", { message_id: asked.waiting_for[0].message_id, decision });
      await grok.call("get_task", { conversation_id: task.conversation_id, message_id: task.message_id, wait_seconds: 20 });
    }
    expect(received.map(entry => entry.behavior)).toEqual(["allow", "deny"]);
  });
  it("steers and stops the running task", async () => {
    const h = await host(); let signal: AbortSignal | undefined; const steered: unknown[] = [];
    await bot(h, "alpha", input => new Promise(resolve => { signal = input.abortSignal; signal!.addEventListener("abort", () => resolve({ text: "stopped" }), { once: true }); }), { supportsSteering: () => true, steerActiveTurn: vi.fn(async (...input: unknown[]) => { steered.push(input); return true; }) });
    const grok = await connect(h), task = await grok.call("start_conversation", { bot_id: "alpha", text: "Long work" });
    await until(async () => !!signal, "engine started");
    expect(await grok.call("steer", { conversation_id: task.conversation_id, text: "Skip the images" })).toMatchObject({ outcome: "delivered" });
    expect(JSON.stringify(steered)).toContain("Skip the images");
    expect(await grok.call("stop", { conversation_id: task.conversation_id })).toMatchObject({ stopped: true });
    expect(signal!.aborted).toBe(true);
    expect(["stopped", "done"]).toContain((await grok.call("get_task", { conversation_id: task.conversation_id, message_id: task.message_id, wait_seconds: 20 })).status);
    await expect(grok.call("steer", { conversation_id: task.conversation_id, text: "More" })).rejects.toThrow("steer_nothing_running");
  });
  it("ends a waiting call when the owner revokes the assistant", async () => {
    const h = await host(), stop = new AbortController(); await bot(h, "alpha", () => new Promise(resolve => stop.signal.addEventListener("abort", () => resolve({ text: "" }), { once: true })));
    const grok = await connect(h), task = await grok.call("start_conversation", { bot_id: "alpha", text: "Long work" });
    const waiting = grok.call("get_task", { conversation_id: task.conversation_id, message_id: task.message_id, wait_seconds: 40 }).then(() => "answered", error => String(error)), started = Date.now();
    await delay(200); await h.owner.run({ action: "revoke", id: grok.id });
    expect(await waiting).toContain("ended this connection");
    expect(Date.now() - started).toBeLessThan(10_000); stop.abort();
  });
  it("rechecks which assistants would gain terminal access when committing first open", async () => {
    const h = await host(), desktop = { ...testDevice("desktop"), platform: "macos" as const };
    await enrollTrusted(h.hub.auth, desktop);
    await h.hub.auth.markLocalDesktopController(deviceFields(desktop));
    const { session, token } = await loginFor(h.hub.auth, desktop);
    const prepare = async (expectedAssistantIds: string[]) => {
      const command = { expectedRevision: 0, enabled: true, expectedAssistantIds, requestId: randomBytes(16).toString("hex"),
        grants: [{ deviceId: desktop.deviceId, publicKey: desktop.publicKey }] };
      const { proof } = await signedDeviceAction(h.hub.url, token, desktop.privateKey, { operation: "terminal-grant", target: hashSecret(terminalConfigureText(command)) });
      return { command, proof };
    };
    const before = await prepare([]);
    const full = await connect(h, "full");
    await expect(h.hub.hostTerminal.configure(session, before.command, before.proof)).rejects.toMatchObject({ code: "terminal_policy_changed" });
    expect((await h.hub.hostTerminal.status(session)).enabled).toBe(false);
    const after = await prepare([full.id]);
    await expect(h.hub.hostTerminal.configure(session, after.command, after.proof)).resolves.toMatchObject({ enabled: true, revision: 1 });
  });

  it("opens a terminal only while the owner has terminals switched on", async () => {
    let h = await host(); await plainBot(h, "alpha");
    const conversation = await h.hub.store.createConversation("owner", ["alpha"], "Shell", "c_shell"), token = (await connect(h, "full")).token, input = { conversation_id: conversation.id };
    await expect(assistant(h, token).call("open_terminal", input)).rejects.toThrow("terminal_not_authorized");
    await h.hub.store.db.run("INSERT INTO meta(key,value) VALUES('terminal-policy:v1',?)", [JSON.stringify({ revision: 1, enabled: true, grants: [] })]);
    await mkdir(path.join(h.stateDir, "bots", "alpha", "workspace"), { recursive: true });
    h = await h.restart(); const full = assistant(h, token);
    const { terminal_id } = await full.call("open_terminal", input);
    const other = await connect(h, "full", "all", { redirect: "https://claude.ai/api/mcp/auth_callback" });
    expect((await other.call("list_terminals", input)).terminals).toEqual([]);
    const otherSession = h.hub.outsideAssistants.session((await h.hub.outsideAssistants.granted(h.hub.store.db, other.id))!);
    expect((await h.hub.hostTerminal.status(otherSession)).sessions).toEqual([]);
    await expect(other.call("terminal_output", { terminal_id })).rejects.toThrow("terminal_not_found");
    await expect(other.call("terminal_input", { terminal_id, text: "x" })).rejects.toThrow("terminal_not_found");
    await expect(other.call("close_terminal", { terminal_id })).rejects.toThrow("terminal_not_found");
    let { output, after } = await full.call("terminal_input", { terminal_id, text: process.platform === "win32" ? "echo out$(20+22)\r" : "echo out$((20+22))\n" });
    // The Host's regular check keeps a terminal its assistant may still use.
    await h.hub.hostTerminal.sweep();
    await until(async () => { const more = await full.call("terminal_output", { terminal_id, after, wait_seconds: 1 }); output += more.output; after = more.after; return output.includes("out42"); }, "terminal output");
    expect((await full.call("list_terminals", input)).terminals).toEqual([expect.objectContaining({ terminal_id, running: true })]);
    await h.owner.run({ action: "update", id: full.id, level: "work", bots: "all" });
    expect(await full.tools()).not.toContain("open_terminal");
    await h.owner.run({ action: "update", id: full.id, level: "full", bots: "all" });
    await until(async () => !(await full.call("list_terminals", input)).terminals.some((entry: any) => entry.running), "terminal closed");
  });
});

describe("both generations of the protocol", () => {
  const meta = (version: string) => ({ _meta: { "io.modelcontextprotocol/protocolVersion": version, "io.modelcontextprotocol/clientInfo": { name: "t", version: "1" }, "io.modelcontextprotocol/clientCapabilities": {} } });
  it("shakes hands with today's assistants", async () => {
    const h = await host(), grok = await connect(h);
    for (const [asked, answered] of [["2025-11-25", "2025-11-25"], ["2025-06-18", "2025-06-18"], ["2024-01-01", "2025-11-25"]]) expect((await grok.rpc("initialize", { protocolVersion: asked, capabilities: {}, clientInfo: { name: "t", version: "1" } })).body.result).toMatchObject({ protocolVersion: answered, serverInfo: { name: "tarobird" }, capabilities: { tools: {} }, instructions: expect.stringContaining("within the assigned task and granted access") });
    expect((await grok.post({ jsonrpc: "2.0", method: "notifications/initialized" })).status).toBe(202);
    expect((await grok.rpc("ping")).body.result).toEqual({});
    expect((await grok.rpc("resources/list")).body.error.code).toBe(-32601);
    const stream = await grok.post({ jsonrpc: "2.0", id: 7, method: "ping" }, { Accept: "text/event-stream" });
    expect([stream.headers.get("content-type"), await stream.text()]).toEqual(["text/event-stream", 'event: message\ndata: {"jsonrpc":"2.0","id":7,"result":{}}\n\n']);
    for (const body of [[{ jsonrpc: "2.0", id: 1, method: "ping" }], { id: 1, method: "ping" }, "x"]) expect((await grok.post(body)).status).toBe(400);
  });
  it("answers requests that carry their version themselves", async () => {
    const h = await host(), grok = await connect(h), version = "2026-07-28";
    const ask = async (method: string, params: Record<string, unknown> = {}, headers: Record<string, string> = {}) => { const response = await grok.post({ jsonrpc: "2.0", id: 1, method, params: { ...params, ...meta(version) } }, { "MCP-Protocol-Version": version, "Mcp-Method": method, ...(typeof params.name === "string" ? { "Mcp-Name": params.name } : {}), ...headers }); return { status: response.status, body: await response.json() as any }; };
    expect((await ask("server/discover")).body.result).toMatchObject({ resultType: "complete", supportedVersions: expect.arrayContaining([version]), cacheScope: "private" });
    expect((await ask("tools/list")).body.result).toMatchObject({ resultType: "complete", tools: expect.any(Array), ttlMs: expect.any(Number) });
    expect((await ask("tools/call", { name: "list_bots", arguments: {} })).body.result).toMatchObject({ resultType: "complete", structuredContent: { bots: [] } });
    expect((await ask("tools/call", { name: "list_bots", arguments: {} }, { "Mcp-Name": `=?base64?${Buffer.from("list_bots").toString("base64")}?=` })).status).toBe(200);
    expect(await ask("tools/call", { name: "list_bots", arguments: {} }, { "Mcp-Name": "stop" })).toMatchObject({ status: 400, body: { error: { code: -32020 } } });
    expect(await ask("initialize")).toMatchObject({ status: 404, body: { error: { code: -32601 } } });
    const old = await grok.post({ jsonrpc: "2.0", id: 1, method: "tools/list", params: meta("2027-01-01") }, { "MCP-Protocol-Version": "2027-01-01", "Mcp-Method": "tools/list" });
    expect([old.status, (await old.json() as any).error]).toEqual([400, { code: -32022, message: "Unsupported protocol version", data: { supported: expect.arrayContaining([version]), requested: "2027-01-01" } }]);
  });
});

describe("public addresses", () => {
  it("takes a domain the way people type it, and only one that every assistant can use", () => {
    for (const typed of ["mcp.example.com", " https://mcp.example.com ", "https://MCP.example.com/", "https://mcp.example.com:443/mcp", "mcp.example.com/mcp/"]) expect(ownDomainOrigin(typed)).toBe("https://mcp.example.com");
    expect(ownDomainOrigin("https://例子.com")).toBe("https://xn--fsqu00a.com");
    for (const typed of ["", "203.0.113.9", "https://203.0.113.9", "[::1]", "localhost", "http://mcp.example.com", "mcp.example.com:8443", "https://mcp.example.com/other", "https://a@mcp.example.com", "mcp.example.com?x=1", "mcp example.com", "mcp..example.com", "example.com.", "-a.example.com", "javascript:alert(1)"]) expect(ownDomainOrigin(typed), typed).toBeUndefined();
    for (const url of ["mcp.example.com", "https://mcp.example.com/mcp", "https://203.0.113.9", "https://mcp.example.com:8443"]) expect(outsideAssistantsCommandSchema.safeParse({ action: "own-domain", url }).success, url).toBe(false);
  });
  it("answers under the owner's own domain once it is entered, on both ways in, and keeps it", async () => {
    let leadsHere = false; const asked: string[] = [], own = async (h: Host) => (await h.owner.view()).addresses.find(entry => entry.way === "own");
    const h = await host({ assistants: { leadsHere: async origin => { asked.push(origin); return leadsHere; } } }), url = "https://mcp.example.com", route = "/.well-known/oauth-protected-resource/mcp";
    const names = async (address: string) => { const answer = await withHost(address, route, "mcp.example.com"); return answer.status === 200 ? (JSON.parse(answer.body) as { resource: string }).resource : undefined; };
    expect(await own(h)).toMatchObject({ way: "own", state: "off", fixed: true, switchable: false }); expect(asked).toEqual([]);
    expect(await names(h.address)).toBeUndefined(); expect(await names(h.hub.url)).toBeUndefined();
    expect((await h.owner.run({ action: "own-domain", url })).status).toBe(200);
    // Named at once: whoever forwards the domain here must find it before the check can pass.
    expect(await names(h.address)).toBe(`${url}/mcp`); expect(await names(h.hub.url)).toBe(`${url}/mcp`);
    await until(async () => (await own(h))?.state === "unavailable", "looked at");
    expect(await own(h)).toMatchObject({ url: `${url}/mcp`, problem: "unreachable" }); expect(asked).toEqual([url]);
    const again = await h.restart(); leadsHere = true;
    await until(async () => (await own(again))?.state === "ready", "ready after a restart");
    expect(await own(again)).toMatchObject({ way: "own", state: "ready", url: `${url}/mcp`, fixed: true, switchable: false }); expect((await own(again))?.problem).toBeUndefined();
    expect((await again.owner.run({ action: "own-domain", url: null })).status).toBe(200);
    expect((await own(again))?.state).toBe("off"); expect(await names(again.address)).toBeUndefined();
    await again.owner.run({ action: "enable", enabled: false });
    expect(await again.owner.run({ action: "own-domain", url })).toMatchObject({ status: 409 });
  });
  it("lists every way in, however many relays there are", async () => {
    const h = await host({ assistants: { fixedOrigins: async () => [...Array.from({ length: 9 }, (_, index) => ({ way: "relay" as const, url: `https://relay-${index}.example.com` })), { way: "cloudflare" as const, url: "https://fixed.example.com" }] } });
    expect((await h.owner.view()).addresses.map(entry => entry.way)).toEqual(["relay", "relay", "relay", "cloudflare", "own", "tailscale", "cloudflare", "local"]);
    // One that is not listed still answers.
    expect((await withHost(h.address, "/.well-known/oauth-protected-resource/mcp", "relay-8.example.com")).status).toBe(200);
  });
  it("shows the domain entered last, whatever an earlier look finds", async () => {
    let finish!: (found: boolean) => void; const own = async (h: Host) => (await h.owner.view()).addresses.find(entry => entry.way === "own");
    const h = await host({ assistants: { leadsHere: origin => origin.includes("first") ? new Promise(resolve => { finish = resolve; }) : Promise.resolve(false) } });
    await h.owner.run({ action: "own-domain", url: "https://first.example.com" }); expect((await own(h))?.state).toBe("starting");
    await h.owner.run({ action: "own-domain", url: "https://second.example.com" }); finish(true);
    await until(async () => (await own(h))?.state !== "starting", "second looked at");
    expect(await own(h)).toMatchObject({ state: "unavailable", url: "https://second.example.com/mcp" });
  });
  it("knows whether a domain ends at this Host", async () => {
    const answers = vi.spyOn(globalThis, "fetch"), url = "https://mcp.example.com", names = vi.fn(async () => ["203.0.113.7"]), look = () => domainLeadsHere(url, new AbortController().signal, names);
    names.mockRejectedValueOnce(Object.assign(new Error(), { code: "ENOTFOUND" })); expect(await look()).toBe(false); expect(answers).not.toHaveBeenCalled();
    answers.mockResolvedValueOnce(Response.json({ resource: `${url}/mcp` })); expect(await look()).toBe(true);
    answers.mockResolvedValueOnce(Response.json({ resource: "https://203.0.113.9:8443/mcp" })); expect(await look()).toBe(false);
    answers.mockResolvedValueOnce(new Response("<html>", { status: 200 })); expect(await look()).toBe(false);
    answers.mockResolvedValueOnce(new Response("", { status: 502 })); expect(await look()).toBe(false);
    answers.mockRejectedValueOnce(new TypeError("fetch failed")); expect(await look()).toBe(false);
    // Name servers that cannot be asked directly: the system decides.
    names.mockRejectedValueOnce(Object.assign(new Error(), { code: "ECANCELLED" })); answers.mockResolvedValueOnce(Response.json({ resource: `${url}/mcp` })); expect(await look()).toBe(true);
  });
  it("follows Tailscale Funnel from switching on to off, and answers under its name", async () => {
    let target: string | undefined; const url = "https://macmini.example.ts.example";
    const funnel = { status: vi.fn(async (own: string) => target === own ? { state: "ready" as const, url } : { state: "off" as const }), start: vi.fn(async (own: string) => { target = own; return { state: "ready" as const, url }; }), stop: vi.fn(async () => { target = undefined; }) };
    const h = await host({ assistants: { funnel } }), tailscale = async () => (await h.owner.view()).addresses.find(entry => entry.way === "tailscale")!;
    expect(await tailscale()).toMatchObject({ state: "off", switchable: true, fixed: true });
    await h.owner.run({ action: "address", way: "tailscale", on: true });
    expect(await until(async () => { const entry = await tailscale(); return entry.state === "ready" && entry; }, "funnel")).toMatchObject({ url: `${url}/mcp` });
    expect(funnel.start).toHaveBeenCalledWith(h.address);
    expect(JSON.parse((await withHost(h.address, "/.well-known/oauth-authorization-server", new URL(url).host)).body).issuer).toBe(url);
    await h.owner.run({ action: "address", way: "tailscale", on: false });
    expect([await tailscale(), target]).toEqual([expect.objectContaining({ state: "off" }), undefined]);
    expect((await withHost(h.address, "/.well-known/oauth-authorization-server", new URL(url).host)).status).toBe(404);
  });
  it("says what Tailscale still needs, and stops a tunnel together with the switch", async () => {
    const stop = vi.fn(async () => undefined), helpUrl = "https://login.tailscale.com/f/funnel?node=x";
    const h = await host({ assistants: { funnel: { status: async () => ({ state: "off" }), start: async () => ({ state: "failed", problem: "permission_needed", helpUrl }), stop } } });
    await h.owner.run({ action: "address", way: "tailscale", on: true });
    expect(await until(async () => { const entry = (await h.owner.view()).addresses.find(item => item.way === "tailscale")!; return entry.problem && entry; }, "problem")).toMatchObject({ state: "off", problem: "permission_needed", helpUrl });
    await h.owner.run({ action: "enable", enabled: false });
    expect(stop).toHaveBeenCalledWith(h.address);
  });
});
