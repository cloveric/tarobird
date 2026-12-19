import { expect, test, type Page } from "@playwright/test";
import path from "node:path";
import { waitForClientOnline } from "./fixtures/mobile.js";
import { noviceNetworkFixture } from "./fixtures/novice-network.js";
import { preparePairing } from "./fixtures/pairing-invite.js";
import { createServer } from "./fixtures/vite.js";

// A fresh installation prepares its bundled host behind the welcome page. The
// host's network is created only by 「开始使用」 or 「添加设备」.
test.use({ serviceWorkers: "block", viewport: { width: 1200, height: 820 } });

type Fixture = Awaited<ReturnType<typeof noviceNetworkFixture>>;
const bots = { entrypoint: path.resolve("../tests/fixtures/managed-bot-worker.mjs"), env: { ...process.env, CODEX_EXECUTABLE: process.execPath } };
const begin = (page: Page) => page.getByRole("button", { name: "开始使用", exact: true });
const welcome = (page: Page) => page.locator(".desktop-welcome-page");
const service = (page: Page) => page.locator(".desktop-welcome-service");
const membership = async (fixture: Fixture) => (await fixture.hubs[1]!.network.view()).membership?.manifest;
const onboarding = (page: Page) => page.evaluate(() => JSON.parse(localStorage.getItem("tarobird:onboarding:v1") ?? "null")?.step);
async function open(page: Page, options: { failStart?: boolean } = {}) {
  const fixture = await noviceNetworkFixture(bots, { fresh: true }), errors: string[] = [];
  fixture.native.failStart = !!options.failStart;
  page.on("pageerror", error => errors.push(error.message));
  await page.goto(fixture.origin + "__novice");
  return { fixture, errors, close: async () => { await page.close(); await fixture.close(); } };
}
/** Anything that could wake an automatic retry. */
const wake = (page: Page) => page.evaluate(() => { for (const type of ["focus", "online", "pageshow"]) window.dispatchEvent(new Event(type)); document.dispatchEvent(new Event("visibilitychange")); });

test("the host is prepared once; its network waits for 「开始使用」, also across a restart", async ({ page }, info) => {
  const { fixture, errors, close } = await open(page);
  try {
    await expect(service(page)).toContainText("本机服务已启动", { timeout: 20_000 });
    await expect.poll(() => onboarding(page)).toBe("welcome");
    await expect(begin(page)).toBeEnabled();
    await expect(page.getByRole("button", { name: "返回会话", exact: true })).toHaveCount(0);
    await page.screenshot({ path: info.outputPath("auto-started.png"), animations: "disabled" });
    await page.reload();
    await expect(service(page)).toContainText("本机服务已启动", { timeout: 20_000 });
    await wake(page);
    await expect(begin(page)).toBeEnabled();
    expect(fixture.native.starts).toBe(1);
    expect(await membership(fixture)).toBeUndefined();

    await begin(page).click();
    await expect(welcome(page)).toHaveCount(0);
    await waitForClientOnline(page);
    await expect.poll(async () => (await membership(fixture))?.hosts.length, { timeout: 20_000 }).toBe(1);
    await expect.poll(() => onboarding(page)).toBeUndefined();
    const id = (await membership(fixture))!.id;
    await page.reload();
    await waitForClientOnline(page);
    await expect(welcome(page)).toHaveCount(0);
    expect((await membership(fixture))!.id).toBe(id);
    expect(fixture.native.starts).toBe(1);
    expect(errors).toEqual([]);
  } finally { await close(); }
});

test("a click during the automatic start opens the host from that same start", async ({ page }) => {
  let release!: () => void; const held = new Promise<void>(resolve => { release = resolve; });
  await page.route("**/__novice/native", async route => { if (route.request().postDataJSON()?.args?.action === "start") await held; await route.continue(); });
  const { fixture, close } = await open(page);
  try {
    await expect(service(page)).toHaveText("正在启动本机服务…");
    await begin(page).click();
    await expect(page.getByRole("button", { name: "正在准备主机…", exact: true })).toBeDisabled();
    release();
    await waitForClientOnline(page);
    await expect(welcome(page)).toHaveCount(0);
    await expect.poll(async () => (await membership(fixture))?.hosts.length, { timeout: 20_000 }).toBe(1);
    expect(fixture.native.starts).toBe(1);
  } finally { release(); await close(); }
});

test("a network that could not be created is created on the next launch", async ({ page }) => {
  const manage = /\/__novice\/proxy\/[12]\/api\/network\/manage/; let refused = 0;
  await page.route(manage, route => { refused++; return route.fulfill({ status: 503, json: { error: "fixture_unavailable" } }); });
  const { fixture, close } = await open(page);
  try {
    await begin(page).click();
    await expect(page.getByRole("alert").filter({ hasText: "本机已准备好，网络尚未创建。" })).toBeVisible({ timeout: 20_000 });
    await expect(welcome(page)).toHaveCount(0);
    expect(refused).toBe(1);
    expect(await onboarding(page)).toBe("network");
    expect(await membership(fixture)).toBeUndefined();
    await page.unroute(manage);
    await page.reload();
    await expect.poll(async () => (await membership(fixture))?.hosts.length, { timeout: 20_000 }).toBe(1);
    await expect.poll(() => onboarding(page)).toBeUndefined();
    await expect(welcome(page)).toHaveCount(0);
  } finally { await close(); }
});

test("a failed start is reported and never repeated by itself; both buttons still work", async ({ page }, info) => {
  const { fixture, close } = await open(page, { failStart: true });
  try {
    await expect(welcome(page).getByRole("alert")).toHaveText("主机未能启动，请重试。已有数据不会被覆盖。", { timeout: 20_000 });
    await expect(service(page)).toHaveCount(0);
    await page.screenshot({ path: info.outputPath("auto-start-failed.png"), animations: "disabled" });
    await wake(page);
    await page.getByRole("button", { name: "先连接另一台电脑", exact: true }).click();
    await expect(page.getByRole("button", { name: "粘贴连接信息", exact: true })).toBeVisible();
    await page.getByRole("button", { name: "返回开始", exact: true }).click();
    await expect(begin(page)).toBeEnabled();
    expect(fixture.native.starts).toBe(1);
    fixture.native.failStart = false;
    await begin(page).click();
    await waitForClientOnline(page);
    await expect(welcome(page)).toHaveCount(0);
    expect(fixture.native.starts).toBe(2);
  } finally { await close(); }
});

test("connecting to another computer first joins its network, with none of its own in between", async ({ page }) => {
  const { fixture, close } = await open(page);
  const created: string[] = [];
  page.on("request", request => { if (/\/api\/network\/manage/.test(request.url())) created.push(request.postDataJSON()?.command?.operation); });
  try {
    await expect.poll(() => onboarding(page), { timeout: 20_000 }).toBe("welcome");
    await page.getByRole("button", { name: "连接另一台电脑", exact: true }).click();
    await preparePairing(page, fixture.hubs[0]!);
    await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await fixture.hubs[0]!.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
    const join = page.getByRole("dialog", { name: /加入同一网络$/ });
    await expect(join).toBeVisible({ timeout: 20_000 });
    expect(await onboarding(page)).toBe("later");
    // The offered join is enough to hold back a network of its own.
    await page.reload();
    await expect(page.getByRole("button", { name: "继续加入网络", exact: true })).toBeVisible({ timeout: 20_000 });
    expect(await membership(fixture)).toBeUndefined();
    expect(created).not.toContain("create");
    // Declining is final for this offer, also across a restart. The computer can
    // still get a network of its own, and nothing creates one by itself.
    await page.getByRole("button", { name: "继续加入网络", exact: true }).click();
    await join.getByRole("button", { name: /^暂不加入/ }).click();
    await expect(join).toHaveCount(0);
    await expect.poll(() => page.evaluate(() => localStorage.getItem("tarobot:desktop-join-intent:v1"))).toBeNull();
    const own = page.locator(".network-own-network");
    await expect(own).toContainText("不加入也可以，单独为这台电脑创建一个网络。");
    await own.getByRole("button", { name: "创建网络", exact: true }).click();
    await expect(page.getByRole("dialog", { name: "创建网络", exact: true }).getByLabel("网络名称", { exact: true })).toHaveValue("我的网络");
    await page.reload(); await waitForClientOnline(page);
    await expect(page.getByRole("button", { name: "继续加入网络", exact: true })).toHaveCount(0);
    expect(created).toEqual([]);
  } finally { await close(); }
});

test("「添加设备」 creates the missing network, but not while a join is waiting", async ({ page }) => {
  const manage = /\/__novice\/proxy\/[12]\/api\/network\/manage/, sent: string[] = []; let refuse = true;
  await page.route(manage, route => { sent.push(route.request().postDataJSON()?.command?.operation); return refuse ? route.fulfill({ status: 503, json: { error: "fixture_unavailable" } }) : route.continue(); });
  const { fixture, close } = await open(page);
  const join = JSON.stringify({ sourceKey: fixture.hubs[1]!.auth.publicKey, targetKey: fixture.hubs[0]!.auth.publicKey }), intent = "tarobot:desktop-join-intent:v1";
  const wizard = page.getByRole("dialog", { name: "添加设备", exact: true });
  const add = async () => { await page.getByRole("button", { name: "添加设备 · 显示二维码", exact: true }).click(); await expect(wizard.getByText("让新手机或电脑扫描二维码", { exact: true })).toBeVisible(); };
  try {
    await begin(page).click();
    await expect(page.getByRole("alert").filter({ hasText: "本机已准备好，网络尚未创建。" })).toBeVisible({ timeout: 20_000 });
    await page.getByRole("button", { name: "先跳过", exact: true }).click();
    refuse = false; sent.length = 0;
    await page.evaluate(([key, value]) => localStorage.setItem(key!, value!), [intent, join]);
    await add(); await page.waitForLoadState("networkidle");
    expect(sent).toEqual([]); expect(await membership(fixture)).toBeUndefined();
    await page.keyboard.press("Escape"); await expect(wizard).toHaveCount(0);
    await page.evaluate(key => localStorage.removeItem(key), intent);
    await add();
    await expect.poll(async () => (await membership(fixture))?.hosts.length, { timeout: 20_000 }).toBe(1);
    expect(sent).toEqual(["create"]);
    await expect.poll(() => onboarding(page)).toBeUndefined();
  } finally { await close(); }
});

test("until 「开始使用」 the App tells Quit that its new host is unused", async ({ page }) => {
  const html = `<!doctype html><html lang="zh"><body><div id="root"></div><script type="module">
const key=n=>btoa(String.fromCharCode(...[48,42,48,5,6,3,43,101,112,3,33,0,...Array(32).fill(n)]));
const held=new Promise(resolve=>{window.release=resolve;});let running=false;
const invoke=async(command,args={})=>{
  if(command==='desktop_host'){
    if(args.action==='start'){await held;running=true;}
    return running?{available:true,running,publicKey:key(1),url:'https://127.0.0.1:1',hostName:'macmini'}:{available:true,running,hostEnabled:false,directoryState:'empty'};
  }
  if(command==='device_create')return {deviceId:'device_fixture',keyRef:'device_fixture',publicKey:key(2)};
  if(command==='desktop_launch_links')return [];
  if(command==='desktop_quit_host_launch')return {startHost:false};
  if(command==='desktop_notifications_supported')return false;
  if(command==='net_document')return 'fixture-document';
  return null;
};
window.tarobotDesktop={version:1,engine:'electron',platform:'darwin',invoke,on:()=>()=>{},openSocket:async()=>{throw Error('unexpected_socket');}};
window.unused=()=>{const detail={pending:[],unused:false};window.dispatchEvent(new CustomEvent('tarobot:quit-host-status',{detail}));return detail.unused;};
const [{createElement},{createRoot},{HostApp},{Pairing},{HubConnection}]=await Promise.all([import('react'),import('react-dom/client'),import('/src/HostApp.tsx'),import('/src/Pairing.tsx'),import('/src/connection.ts')]);
import '/src/styles.css';
HubConnection.prototype.start=async function(){window.connection=this;};
// The host's network now exists, as after a completed 「开始使用」.
window.joinOwnNetwork=()=>window.connection.update({network:{sync:'synced',membership:{manifest:{id:'net_fixture',name:'macmini',revision:1,hosts:[{id:'hub_fixture',name:'macmini',publicKey:key(1),state:'active',revoked:false}]}}}});
createRoot(document.getElementById('root')).render(createElement(HostApp,{Workspace:()=>createElement('p',null,'WORKSPACE'),Pairing}));
</script></body></html>`;
  const server = await createServer({ server: { host: "127.0.0.1", port: 0 }, plugins: [{ name: "quit-unused-fixture", configureServer(vite) {
    vite.middlewares.use(async (request, response, next) => { if (request.url !== "/__quit-unused") return next(); response.setHeader("Content-Type", "text/html"); response.end(await vite.transformIndexHtml(request.url, html)); });
  } }] });
  const unused = () => page.evaluate(() => (window as unknown as { unused: () => boolean }).unused());
  try {
    await server.listen();
    await page.goto(server.resolvedUrls!.local[0]! + "__quit-unused");
    await expect(service(page)).toHaveText("正在启动本机服务…", { timeout: 20_000 });
    expect(await unused()).toBe(true);
    await page.evaluate(() => (window as unknown as { release: () => void }).release());
    await expect.poll(() => onboarding(page)).toBe("welcome");
    expect(await unused()).toBe(true);
    await begin(page).click();
    await expect(page.getByText("WORKSPACE", { exact: true })).toBeVisible();
    expect(await onboarding(page)).toBe("network");
    // Offline and no longer certain: Quit asks as before.
    expect(await unused()).toBe(false);
    // Also once the network exists and the setup state is gone: a phone can
    // use this host before its first Bot.
    await page.evaluate(() => (window as unknown as { joinOwnNetwork: () => void }).joinOwnNetwork());
    await expect.poll(() => onboarding(page)).toBeUndefined();
    expect(await unused()).toBe(false);
  } finally { await server.close(); }
});
