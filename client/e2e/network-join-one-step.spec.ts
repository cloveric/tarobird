import { expect, test, type Page } from "@playwright/test";
import { waitForClientOnline } from "./fixtures/mobile.js";
import { noviceNetworkFixture } from "./fixtures/novice-network.js";
import { preparePairing } from "./fixtures/pairing-invite.js";

// One confirmation opens this computer's connection and joins. Opening it
// restarts the host, so running work is asked about first, never interrupted.
test.use({ serviceWorkers: "block", viewport: { width: 1200, height: 860 } });

type Fixture = Awaited<ReturnType<typeof noviceNetworkFixture>>;
const dialog = (page: Page) => page.getByRole("dialog", { name: "将这台电脑加入同一网络", exact: true });
const go = (page: Page) => dialog(page).getByRole("button", { name: "开启连接并加入", exact: true });
const consent = (page: Page) => dialog(page).getByRole("checkbox");
const question = (page: Page) => page.getByRole("dialog", { name: "有 Bot 正在工作", exact: true });
const waiting = (page: Page) => page.getByRole("dialog", { name: "正在等手头任务跑完", exact: true });
const wait = (page: Page) => question(page).getByRole("button", { name: "等手头任务跑完再开启", exact: true });
const now = "不等了，现在就开启（会中断当前任务）";
const joined = async (fixture: Fixture) => (await fixture.hubs[1]!.network.view()).membership?.manifest.id;
const routes = async (fixture: Fixture) => (await fixture.hubs[1]!.network.view()).host.routes.length;
async function open(page: Page) {
  const fixture = await noviceNetworkFixture();
  await page.goto(fixture.origin + "__novice");
  await page.getByRole("button", { name: "连接另一台电脑", exact: true }).click();
  await preparePairing(page, fixture.hubs[0]!);
  await page.getByRole("button", { name: "配对此设备", exact: true }).click();
  await fixture.hubs[0]!.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
  await expect(dialog(page)).toBeVisible({ timeout: 20_000 });
  await expect(go(page)).toBeDisabled();
  const network = (await fixture.hubs[0]!.network.view()).membership!.manifest.id;
  return { fixture, network, close: async () => { await page.close(); await fixture.close(); } };
}
/** What the App reads to count working Bots on this computer. */
async function turns(page: Page) {
  const state = { bots: 0, reads: 0 };
  await page.route(/\/__novice\/proxy\/[12]\/api\/ops$/, route => { state.reads++; return route.fulfill({ json: { instances: Array.from({ length: state.bots }, () => ({ status: { activeTurns: 1 } })) } }); });
  return state;
}

test("one confirmation opens the connection and joins", async ({ page }) => {
  const { fixture, network, close } = await open(page);
  try {
    let release!: () => void; const held = new Promise<void>(resolve => { release = resolve; });
    await page.route("**/__novice/native", async route => { if (route.request().postDataJSON().args?.action === "network") await held; await route.continue(); });
    await expect(dialog(page).getByText(/^确认后会先开启本机连接线路（同一 Wi-Fi），再加入。/)).toBeVisible();
    expect(fixture.native.opened).toEqual([]);
    await consent(page).check();
    await go(page).click();
    await expect(dialog(page).getByRole("button", { name: "正在开启连接…", exact: true })).toBeDisabled();
    await expect(consent(page)).toBeDisabled();
    // Nothing else may give this host a network of its own during the restart.
    const claimed = (key: string) => page.evaluate(async host => { localStorage.removeItem("tarobot:desktop-join-intent:v1"); return (await import("/src/own-network.ts" as string)).networkJoinInProgress(host) as boolean; }, key);
    expect(await claimed(fixture.hubs[1]!.auth.publicKey)).toBe(true);
    release();
    await expect(dialog(page)).toHaveCount(0, { timeout: 30_000 });
    await expect(page.getByRole("status").filter({ hasText: "已加入" })).toBeVisible();
    expect(await joined(fixture)).toBe(network);
    expect(fixture.native.opened).toEqual([{ ifBusy: "report" }]);
    expect(await claimed(fixture.hubs[1]!.auth.publicKey)).toBe(false);
  } finally { await close(); }
});

test("running work is never interrupted without the user's choice, and cancelling changes nothing", async ({ page }) => {
  const { fixture, network, close } = await open(page);
  try {
    await turns(page); fixture.native.busy = { bots: 2, needsAnswer: true };
    await consent(page).check(); await go(page).click();
    await expect(question(page)).toContainText("2 个 Bot 正在工作。开启连接线路会短暂重启本机服务，它们手头的任务会被中断。");
    await expect(question(page)).toContainText("其中有提问或审批在等你处理。");
    await expect(question(page).locator("footer button")).toHaveText(["等手头任务跑完再开启", now]);
    await question(page).getByRole("button", { name: "返回", exact: true }).click();
    await expect(question(page)).toHaveCount(0);
    await expect(go(page)).toBeEnabled();
    expect([fixture.native.opened, await routes(fixture), await joined(fixture)]).toEqual([[], 0, undefined]);

    await go(page).click();
    await question(page).getByRole("button", { name: now, exact: true }).click();
    await expect(dialog(page)).toHaveCount(0, { timeout: 30_000 });
    expect(await joined(fixture)).toBe(network);
    // The interrupting request carries no condition; it is sent only here.
    expect(fixture.native.opened).toEqual([null]);
  } finally { await close(); }
});

test("waiting watches the Bots without disturbing the host, then opens and joins by itself", async ({ page }) => {
  const { fixture, network, close } = await open(page);
  try {
    const ops = await turns(page); ops.bots = 2; fixture.native.busy = { bots: 2, needsAnswer: false };
    await consent(page).check(); await go(page).click(); await wait(page).click();
    await expect(waiting(page).getByRole("status")).toHaveText("还有 2 个 Bot 在工作，做完后会自动开启并加入。请让这个窗口开着。");
    ops.bots = 1;
    await expect(waiting(page).getByRole("status")).toContainText("还有 1 个 Bot 在工作", { timeout: 10_000 });
    const reads = ops.reads; await expect.poll(() => ops.reads, { timeout: 10_000 }).toBeGreaterThan(reads);
    expect(fixture.native.asked).toBe(1);

    await waiting(page).getByRole("button", { name: "取消等待", exact: true }).click();
    await expect(waiting(page)).toHaveCount(0);
    await go(page).click(); await wait(page).click();
    ops.bots = 0; fixture.native.busy = undefined;
    await expect(dialog(page)).toHaveCount(0, { timeout: 30_000 });
    expect(await joined(fixture)).toBe(network);
    expect(fixture.native).toMatchObject({ asked: 2, opened: [{ ifBusy: "report" }] });
  } finally { await close(); }
});

test("members that changed while waiting need another look before anything is requested", async ({ page }) => {
  const { fixture, network, close } = await open(page);
  try {
    const ops = await turns(page); ops.bots = 1; fixture.native.busy = { bots: 1, needsAnswer: false };
    await consent(page).check(); await go(page).click(); await wait(page).click();
    const direct = (await fixture.hubs[0]!.network.view()).host.routes;
    await fixture.mutate(0, { operation: "routes", networkId: network, routes: [...direct, { name: "VPS", url: "https://relay.example.com" }] });
    ops.bots = 0; fixture.native.busy = undefined;
    await expect(dialog(page).getByRole("alert")).toContainText("网络成员已变化", { timeout: 30_000 });
    await expect(consent(page)).not.toBeChecked();
    expect([await routes(fixture), await joined(fixture)]).toEqual([1, undefined]);
    await consent(page).check();
    await dialog(page).getByRole("button", { name: /^确认加入/ }).click();
    await expect(dialog(page)).toHaveCount(0, { timeout: 30_000 });
    expect(await joined(fixture)).toBe(network);
  } finally { await close(); }
});

for (const [name, look] of [
  ["an address to choose", async (page: Page, fixture: Fixture) => {
    await expect(dialog(page).getByRole("button", { name: "请先选择上方的连接地址", exact: true })).toBeDisabled();
    await dialog(page).getByRole("combobox").selectOption({ index: 2 });
    await expect.poll(() => routes(fixture)).toBe(1);
  }],
  ["a firewall warning", async (page: Page) => { await expect(dialog(page).locator(".windows-firewall-notice")).toBeVisible(); }],
] as const) test(`${name} stops before joining`, async ({ page }) => {
  const { fixture, network, close } = await open(page);
  try {
    const route = { name: "Direct", url: fixture.hubs[1]!.url, certificateAuthority: (await fixture.hubs[0]!.network.view()).host.routes[0]!.certificateAuthority };
    fixture.native.extra = name === "a firewall warning"
      ? { windowsFirewall: { supported: true, port: 8788, networkCategory: "private", privateFirewallEnabled: true, ruleAllowed: false, blockingRuleDetected: false, inspectionAvailable: true } }
      : { routes: [{ ...route, url: "https://192.168.10.20:8788" }, route] };
    await consent(page).check(); await go(page).click();
    await look(page, fixture);
    const confirm = dialog(page).getByRole("button", { name: "确认加入（共 2 台主机）", exact: true });
    await expect(confirm).toBeEnabled({ timeout: 20_000 });
    expect(await joined(fixture)).toBeUndefined();
    await confirm.click();
    await expect(dialog(page)).toHaveCount(0, { timeout: 30_000 });
    expect(await joined(fixture)).toBe(network);
    await waitForClientOnline(page);
  } finally { await close(); }
});
