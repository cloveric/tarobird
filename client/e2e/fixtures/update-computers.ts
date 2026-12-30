import type { Page } from "@playwright/test";
import { mkdtemp, realpath, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import type { ViteDevServer } from "vite";
import type { AppUpdateKind, AppUpdateReport } from "../../../src/client-protocol/app-update.js";
import { HOST_PROFILE_KEY } from "../../../src/hub/host-profile.js";
import { HubServer } from "../../../src/hub/server.js";
import { fixtureInvitation } from "./pairing-invite.js";
import type { multipleHosts } from "./multiple-hosts.js";
import { createServer } from "./vite.js";

const ROUTE = "/__update-computers";
const HTML = `<!doctype html><html><head><meta charset="utf-8"/><meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover"/></head><body><div id="root"></div><script type="module">
  import '/e2e/fixtures/multiple-hosts.ts';
  window.mountApp = async () => { window.enableDesktop?.(); await import('/src/main.tsx'); };
</script></body></html>`;
export const updatePage = () => createServer({
  plugins: [{ name: "update-computers", configureServer(vite) {
    vite.middlewares.use(async (req, res, next) => {
      if (req.url?.split("?")[0] !== ROUTE) return next();
      res.setHeader("Content-Type", "text/html; charset=utf-8"); res.end(await vite.transformIndexHtml(ROUTE, HTML));
    });
  } }],
  server: { host: "127.0.0.1", port: 0, strictPort: false },
}).then(async server => { await server.listen(); return server; });

export const NOTES = "- Update every computer from one of them\n- Fixes";
const available: AppUpdateReport = { version: "1.16.2", phase: "available", nextVersion: "1.17.0", notes: NOTES };
export interface Computer { name: string; kind?: AppUpdateKind; running?: number; report?: AppUpdateReport | null }

/** Real Hosts and the real App. Stand-ins: the native updater of this App, and
 * the Apps on the other computers, which answer what the test tells them. */
export async function updateComputers(page: Page, vite: ViteDevServer, computers: Computer[], options: { phone?: boolean; /** The App on a computer that runs no Host. */ appOnly?: boolean; next?: string | null } = {}) {
  const root = await realpath(await mkdtemp(path.join(os.tmpdir(), "update-computers-"))), base = vite.resolvedUrls!.local[0]!, errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  const hosts = await Promise.all(computers.map(async (computer, index) => {
    const local = index === 0 && !options.phone && !options.appOnly, status = { running: computer.running ?? 0, open: !!computer.report || computer.report === undefined };
    const hub = await HubServer.start({ stateDir: path.join(root, String(index)), origins: [new URL(base).origin], outsideAssistants: { port: 0 },
      appUpdate: { kind: computer.kind ?? "app", version: async () => "1.16.2", openApp: undefined, running: async () => status.running, ...(local ? {} : { connected: () => status.open }) } });
    await hub.store.db.run("INSERT INTO meta(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [HOST_PROFILE_KEY, JSON.stringify({ name: computer.name, revision: 1 })]);
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine) VALUES(?,?,'fixture',1,'claude')", [`bot${index}`, ["小凤凰", "奶兔", "小狐", "小鲸"][index % 4]!]);
    await hub.store.db.run("INSERT INTO meta(key,value) VALUES(?,?)", [`bot-avatar-default:v1:bot${index}`, ["pastel-phoenix", "cream-bunny", "pastel-fox", "mini-whale"][index % 4]!]);
    const report = (value: AppUpdateReport, finished?: string) => hub.appUpdate.command({ action: "report", report: value, ...(finished ? { finished } : {}) }, { id: "app-there", local: async () => true });
    if (!local && computer.report !== null && (computer.kind ?? "app") === "app") await report(computer.report ?? available);
    return { hub, status, report, request: async () => (await hub.appUpdate.view()).request?.id,
      done: async () => { await report({ version: "1.17.0", phase: "current" }, (await hub.appUpdate.view()).request?.id); } };
  }));
  await page.addInitScript(({ key, next, notes, desktop }) => {
    const browser = window as any, listeners = new Map<string, Set<(payload: unknown) => void>>();
    const f = browser.updater = { calls: [] as string[], staged: false, version: "1.16.2", emit: (event: unknown) => { for (const listener of listeners.get("github-update-progress") ?? []) listener({ offerId: "offer", event }); } } as any;
    if (!desktop) return;
    const bridge = { version: 1, engine: "electron", platform: "darwin", openSocket: async () => undefined,
      on(event: string, receive: (payload: unknown) => void) { const set = listeners.get(event) ?? new Set(); set.add(receive); listeners.set(event, set); return () => { set.delete(receive); }; },
      invoke: async (command: string) => {
        if (command.startsWith("github_update_")) f.calls.push(command.slice(14));
        const offer = { offerId: "offer", version: next, body: notes, staged: f.staged };
        switch (command) {
          case "github_update_info": return { configured: true, version: f.version, provider: "github", public: true, ...(f.staged ? { staged: offer } : {}) };
          case "github_update_check": return next ? offer : null;
          case "github_update_download": return new Promise((resolve, reject) => { f.finishDownload = () => { f.staged = true; resolve(offer); }; f.fail = (code: string) => reject(new Error(code)); });
          case "github_update_install": return new Promise((resolve, reject) => { f.finishInstall = () => resolve(null); f.fail = (code: string) => reject(new Error(code)); });
          case "github_update_close": f.fail?.("github_update_cancelled"); return null;
          case "desktop_host": return key ? { available: true, running: true, publicKey: key, directoryState: "ready" } : { available: true, running: false, directoryState: "missing" };
          case "desktop_migration_inspect": return { state: "profile" };
          case "desktop_native_state": return { status: "ready" };
          case "desktop_migration_complete": case "desktop_window_caption": case "restart_client": case "desktop_open_url": case "net_document": return null;
          default: (f.unknown ??= []).push(command); throw new Error(`Unexpected command: ${command}`);
        }
      } };
    browser.enableDesktop = () => { browser.tarobotDesktop = bridge; };
  }, { key: options.appOnly ? "" : hosts[0]!.hub.auth.publicKey, next: options.next === undefined ? "1.17.0" : options.next, notes: NOTES, desktop: !options.phone });
  await page.goto(base + ROUTE.slice(1)); await page.waitForFunction(() => typeof (window as any).mountApp === "function");
  let first = "";
  for (const [index, { hub }] of hosts.entries()) {
    const name = computers[index]!.name;
    if (index === 0 && !options.phone && !options.appOnly) {
      // This computer: enrolled by the native App, never by an invitation.
      const device = await page.evaluate(async ({ url, name, key }) => {
        const { createIdentity, registry } = (window as unknown as { multipleHosts: typeof multipleHosts }).multipleHosts, identity = await createIdentity(name, [{ name: "Direct", url }]);
        identity.hubPublicKey = key; const host = await registry.add(identity, name);
        return { id: host.id, fields: { deviceId: identity.deviceId, name, platform: "web" as const, publicKey: identity.publicKey } };
      }, { url: hub.url, name, key: hub.auth.publicKey });
      await hub.enrollLocalController(device.fields); first = device.id; continue;
    }
    const { invite } = await fixtureInvitation(hub);
    const paired = await page.evaluate(({ url, name, invite }) => (window as unknown as { multipleHosts: typeof multipleHosts }).multipleHosts.pair(url, name, invite), { url: hub.url, name, invite });
    await hub.auth.approve(paired.code, "local-owner"); first ||= paired.host.id;
  }
  await page.evaluate(async ({ id }) => {
    const { registry } = (window as unknown as { multipleHosts: typeof multipleHosts }).multipleHosts;
    await registry.selectHost(id); await (window as any).mountApp();
  }, { id: first });
  const updater = <T>(run: (f: any) => T) => page.evaluate(`(${run.toString()})(window.updater)`) as Promise<T>;
  return { hosts, errors, updater, list: page.locator(".update-computers"), row: (name: string) => page.locator(".update-computers > li").filter({ hasText: name }),
    close: async () => { await Promise.all(hosts.map(({ hub }) => hub.close())); await rm(root, { recursive: true, force: true }); } };
}
