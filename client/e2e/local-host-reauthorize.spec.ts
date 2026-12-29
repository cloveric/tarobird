import { test, expect, type Page } from "@playwright/test";
import type { ViteDevServer } from "vite";
import { createServer } from "./fixtures/vite.js";

// Issue report 2026-12-29: revoking this Mac from the phone left the Mac App on
// a page without any way back. Real registry and cache, fake native commands.
const KEY = `MCowBQYDK2VwAyEA${"a".repeat(42)}Y=`, FRESH = `MCowBQYDK2VwAyEA${"b".repeat(42)}Y=`;
const html = `<!doctype html><html lang="zh"><body><div id="root"></div><script type="module">
import {mockIPC} from '@tauri-apps/api/mocks';
Object.assign(globalThis,{isTauri:true});
const requests=window.nativeRequests=[];
mockIPC((command,args)=>{
  requests.push({command,action:args?.action,deviceId:args?.device?.deviceId,keyRef:args?.keyRef});
  if(command==='desktop_host') {
    if(args.action==='pair' && (args.device.deviceId==='device_revoked' || sessionStorage.getItem('refuse'))) throw 'desktop_host_operation_failed|exit=1|reason=controller_proof_rejected';
    return {available:true,running:true,publicKey:${JSON.stringify(KEY)},url:'http://127.0.0.1:9',directoryState:'ready'};
  }
  if(command==='device_create') return {deviceId:'device_fresh',keyRef:'device_fresh',publicKey:${JSON.stringify(FRESH)}};
  if(command==='device_forget') return null;
  if(command==='net_document') return 'fixture-document';
  throw 'fixture_unhandled_command';
});
const [{createElement},{createRoot},{HostApp},{HostRegistry}]=await Promise.all([
import('react'),import('react-dom/client'),import('/src/HostApp.tsx'),import('/src/host-registry.ts')]);
import '/src/styles.css';import '/src/brand-theme.css';import '/src/palette-tokens.css';
const registry=new HostRegistry();
if(!(await registry.list()).length) {
  const old={deviceId:'device_revoked',keyRef:'device_revoked',name:'Mac',platform:'macos',publicKey:${JSON.stringify(KEY)},hubPublicKey:${JSON.stringify(KEY)},deployment:'computer',routes:[{name:'Direct',url:'http://127.0.0.1:9'}]};
  const host=await registry.add(old,'Mac'); await registry.rememberNativeLocalHost(${JSON.stringify(KEY)});
  const {cache}=await registry.open(host.id);
  await cache.saveDraft('chat-text','plain draft');
  await cache.saveConversationDraft('chat-file',{text:'draft with a file',files:[new File(['kept'],'note.txt',{type:'text/plain'})]},old);
  await cache.saveShareDraft('share-1',{text:'shared text',bots:[],files:[]},old).catch(error=>{window.shareSkipped=String(error)});
  await cache.markIdentityRevoked(old); cache.close();
}
window.saved=async()=>{const [host]=await registry.list();const {cache,identity}=await registry.open(host.id);
  try{const {draft}=await cache.conversationDraft('chat-file',identity);
    return {host,deviceId:identity.deviceId,revoked:await cache.identityRevoked(identity),text:await cache.draft('chat-text'),fileText:draft?.text,file:draft?.files?.[0]&&await draft.files[0].text()};
  }finally{cache.close();}};
const {ClientCache}=await import('/src/storage.ts'), replace=ClientCache.prototype.replaceIdentity;
ClientCache.prototype.replaceIdentity=function(...args){ if(sessionStorage.getItem('interrupt')) throw new Error('interrupted'); return replace.apply(this,args); };
createRoot(document.getElementById('root')).render(createElement(HostApp,{Workspace:()=>createElement('div',null,'WORKSPACE'),Pairing:()=>createElement('h1',null,'PAIRING_READY')}));
</script></body></html>`;
let server: ViteDevServer, url: string;
test.beforeAll(async () => {
  server = await createServer({ plugins: [{ name: "reauthorize-fixture", configureServer(vite) {
    vite.middlewares.use(async (req, res, next) => { if (!req.url?.startsWith("/__reauthorize")) return next(); res.setHeader("Content-Type", "text/html"); res.end(await vite.transformIndexHtml("/__reauthorize", html)); });
  } }], server: { host: "127.0.0.1", port: 0, strictPort: false } });
  await server.listen(); url = server.resolvedUrls!.local[0]! + "__reauthorize";
});
test.afterAll(async () => { await server?.close(); });
test.use({ userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 Chrome/136.0.0.0 Safari/537.36", serviceWorkers: "block" });
const saved = (page: Page) => page.evaluate(() => (window as any).saved());
const native = (page: Page) => page.evaluate(() => (window as any).nativeRequests as { command: string; action?: string; deviceId?: string; keyRef?: string }[]);

test("a revoked computer reauthorizes itself in one click and keeps its unsent drafts", async ({ page }) => {
  await page.goto(url);
  const button = page.getByRole("button", { name: "重新授权这台电脑" });
  await expect(button).toBeVisible(); await expect(button).toHaveCount(1);
  await expect(page.getByRole("alert")).toHaveText("这台电脑的授权已失效，可能是在其他设备上被撤销了。Bot、对话和草稿都还在，重新授权后即可继续使用。");
  const before = await saved(page);
  expect(before).toMatchObject({ deviceId: "device_revoked", revoked: true, text: "plain draft" });
  await button.click();
  await expect(page.getByText("WORKSPACE")).toBeVisible(); await expect(button).toHaveCount(0);
  const after = await saved(page);
  // The same saved host and cache, so notes, whiteboards and layouts stay too.
  expect(after).toMatchObject({ deviceId: "device_fresh", revoked: false, text: "plain draft", fileText: "draft with a file", file: "kept",
    host: { id: before.host.id, registrationId: before.host.registrationId, databaseName: before.host.databaseName, state: "ready", deviceId: "device_fresh", keyRef: "device_fresh" } });
  expect((await native(page)).filter(item => item.command === "device_forget").map(item => item.keyRef)).toEqual(["device_revoked"]);
  await page.reload();
  await expect(page.getByText("WORKSPACE")).toBeVisible(); await expect(button).toHaveCount(0);
});

test("a refused reauthorization changes nothing and can be tried again", async ({ page }) => {
  await page.goto(url); await page.evaluate(() => sessionStorage.setItem("refuse", "1"));
  const button = page.getByRole("button", { name: "重新授权这台电脑" });
  await button.click();
  await expect(page.getByText("重新授权没有完成", { exact: false })).toBeVisible();
  expect(await saved(page)).toMatchObject({ deviceId: "device_revoked", text: "plain draft" });
  expect((await native(page)).filter(item => item.command === "device_forget").map(item => item.keyRef)).toEqual(["device_fresh"]);
  await page.evaluate(() => sessionStorage.removeItem("refuse"));
  await button.click();
  await expect(page.getByText("WORKSPACE")).toBeVisible();
  expect(await saved(page)).toMatchObject({ deviceId: "device_fresh", fileText: "draft with a file" });
});

for (const next of ["retry", "restart"] as const) test(`a reauthorization cut off halfway is finished by a ${next}`, async ({ page }) => {
  await page.goto(url); await page.evaluate(() => sessionStorage.setItem("interrupt", "1"));
  await page.getByRole("button", { name: "重新授权这台电脑" }).click();
  await expect(page.getByRole("button", { name: "重试" })).toBeVisible();
  // The Host already knows the new key, so it must not be thrown away.
  expect((await native(page)).filter(item => item.command === "device_forget")).toEqual([]);
  await page.evaluate(() => sessionStorage.removeItem("interrupt"));
  if (next === "retry") await page.getByRole("button", { name: "重试" }).click(); else await page.reload();
  await expect(page.getByText("WORKSPACE")).toBeVisible();
  expect(await saved(page)).toMatchObject({ deviceId: "device_fresh", revoked: false, text: "plain draft", fileText: "draft with a file", file: "kept", host: { state: "ready" } });
});

test("devices and network offers the same button for this computer", async ({ page }) => {
  await page.goto(url);
  await page.getByRole("button", { name: "设备与网络" }).click();
  const row = page.locator(".network-local-start");
  await expect(page.locator(".network-member").filter({ hasText: "授权已失效" })).toBeVisible();
  await expect(row.getByRole("button", { name: "重新授权这台电脑" })).toBeVisible();
  await row.getByRole("button", { name: "重新授权这台电脑" }).click();
  await expect(page.locator(".network-member").filter({ hasText: "授权已失效" })).toHaveCount(0);
  expect(await saved(page)).toMatchObject({ deviceId: "device_fresh" });
});
