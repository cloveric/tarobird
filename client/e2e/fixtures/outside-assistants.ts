import { expect, type Page } from "@playwright/test";
import { createHash, randomBytes } from "node:crypto";
import { mkdtemp, realpath, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { HOST_PROFILE_KEY } from "../../../src/hub/host-profile.js";
import type { OutsideAssistantsOptions } from "../../../src/hub/outside-assistants.js";
import { HubServer } from "../../../src/hub/server.js";
import { openWorkspacePage, showDisconnectedBots, waitForClientOnline } from "./mobile.js";
import { preparePairing } from "./pairing-invite.js";

export const TAILSCALE = "https://macmini.example.com";
/** The real App and Host. Only Tailscale, the tunnel and the Bots are stand-ins. */
export async function assistantsHost(page: Page, options: Partial<OutsideAssistantsOptions> = {}) {
  const root = await realpath(await mkdtemp(path.join(os.tmpdir(), "assistants-ui-"))), errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  let funnel = false;
  const bots = [["alpha", "小凤凰", "pastel-phoenix", "claude"], ["beta", "小狐", "pastel-fox", "codex"], ["gamma", "奶兔", "cream-bunny", "claude"]] as const;
  const hub = await HubServer.start({ stateDir: path.join(root, "host"), clientDir: path.resolve("dist"), outsideAssistants: {
    port: 0, cloudflare: { detect: async () => ({ installed: true }) },
    funnel: { status: async () => funnel ? { state: "ready", url: TAILSCALE } : { state: "off" }, start: async () => { funnel = true; return { state: "ready", url: TAILSCALE }; }, stop: async () => { funnel = false; } }, ...options } });
  Object.assign(hub, { botManager: { owns: async (id: string) => bots.some(bot => bot[0] === id), beginShutdown: () => undefined, close: async () => undefined, shutdownComplete: true } });
  await hub.store.db.run("INSERT INTO meta(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [HOST_PROFILE_KEY, JSON.stringify({ name: "macmini", revision: 1 })]);
  for (const [id, name, avatar, engine] of bots) {
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine) VALUES(?,?,'fixture',1,?)", [id, name, engine]);
    await hub.store.db.run("INSERT INTO meta(key,value) VALUES(?,?)", [`bot-avatar-default:v1:${id}`, avatar]);
  }
  await page.goto(hub.url); await preparePairing(page, hub);
  await page.getByRole("button", { name: "配对此设备", exact: true }).click();
  await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
  await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" }); await showDisconnectedBots(page); await waitForClientOnline(page);
  return {
    hub, errors, panel: page.locator(".outside-assistants"),
    open: async () => { await openWorkspacePage(page, "设置"); await page.locator('.settings-navigation [data-section="assistants"]').click(); await expect(page.getByRole("switch", { name: "外部助手", exact: true })).toBeVisible(); },
    /** The address for programs on this computer, as the page shows it. */
    local: async () => (await hub.outsideAssistants.view()).addresses.find(entry => entry.way === "local")!.url!.replace(/\/mcp$/, ""),
    close: async () => { await hub.close(); await rm(root, { recursive: true, force: true }); },
  };
}

/** An assistant that signs in like the real ones do: it opens the web page with
 * the digits, waits there for the owner and then calls tools. */
export async function signIn(address: string, client: { name: string; redirect: string }) {
  const post = (route: string, body: BodyInit, type: string) => fetch(address + route, { method: "POST", headers: { "Content-Type": type }, body });
  const verifier = randomBytes(32).toString("base64url");
  const { client_id } = await (await post("/mcp/oauth/register", JSON.stringify({ client_name: client.name, redirect_uris: [client.redirect] }), "application/json")).json() as { client_id: string };
  const html = await (await fetch(`${address}/mcp/oauth/authorize?${new URLSearchParams({ response_type: "code", client_id, redirect_uri: client.redirect, state: "state", code_challenge: createHash("sha256").update(verifier).digest("base64url"), code_challenge_method: "S256", resource: `${address}/mcp` })}`)).text();
  const [, route, key] = /"path":"([^"]+)","key":"([^"]+)"/.exec(html)!, code = /aria-label="(\d{6})"/.exec(html)![1]!;
  const status = async () => await (await fetch(address + route, { headers: { "X-Request-Key": key! } })).json() as { state: string; location?: string };
  return {
    code, status,
    token: async () => {
      let answer = await status();
      for (const deadline = Date.now() + 10_000; !answer.location && Date.now() < deadline; answer = await status()) await new Promise(resolve => setTimeout(resolve, 50));
      const body = new URLSearchParams({ grant_type: "authorization_code", code: new URL(answer.location!).searchParams.get("code")!, code_verifier: verifier, client_id, redirect_uri: client.redirect, resource: `${address}/mcp` });
      return (await (await post("/mcp/oauth/token", body.toString(), "application/x-www-form-urlencoded")).json() as { access_token: string }).access_token;
    },
  };
}
export async function callTool(address: string, token: string, name: string, input: Record<string, unknown> = {}) {
  const response = await fetch(`${address}/mcp`, { method: "POST", headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json", Accept: "application/json, text/event-stream" }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: input } }) });
  if (response.status !== 200) return { status: response.status, result: undefined };
  const body = await response.json() as { result?: { isError?: true; structuredContent?: any; content: { text?: string }[] }; error?: { message: string } };
  if (body.error || body.result!.isError) throw new Error(body.error?.message ?? body.result!.content[0]?.text);
  return { status: 200, result: body.result!.structuredContent };
}
