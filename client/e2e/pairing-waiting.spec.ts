import { test, expect, type Page } from "@playwright/test";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { HubServer } from "../../src/hub/server.js";
import { createServer } from "./fixtures/vite.js";
import { preparePairing } from "./fixtures/pairing-invite.js";
import { clickAppAction } from "./fixtures/desktop-actions.js";
import { waitForClientOnline } from "./fixtures/mobile.js";

test.use({ serviceWorkers: "block" });
let server: Awaited<ReturnType<typeof createServer>>;
test.beforeAll(async () => { server = await createServer({ server: { host: "127.0.0.1", port: 0 } }); await server.listen(); });
test.afterAll(async () => { await server?.close(); });

const code = (page: Page) => page.getByLabel("配对码", { exact: true });
const fact = (page: Page, name: string) => page.locator(".pairing-waiting-card dl>div").filter({ has: page.getByText(name, { exact: true }) }).locator("dd");
async function withHub(run: (hub: HubServer) => Promise<void>) {
  const root = await mkdtemp(path.join(os.tmpdir(), "pair-waiting-"));
  const hub = await HubServer.start({ stateDir: root, clientDir: path.resolve("dist") });
  try { await hub.profile.update({ name: "书房电脑", revision: (await hub.profile.read()).revision }); await run(hub); } finally { await hub.close().catch(() => undefined); await rm(root, { recursive: true, force: true }); }
}

test("one card shows the code in two groups, and what is known about the connection", async ({ page }) => {
  await withHub(async hub => {
    await page.setViewportSize({ width: 320, height: 800 });
    await page.goto(hub.url); await page.getByLabel("设备名称", { exact: true }).fill("书房平板");
    await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await expect(code(page)).toBeVisible();
    // Two groups to read, but eight contiguous digits to copy or read aloud.
    expect(await code(page).innerText()).toMatch(/^\d{8}$/);
    const [first, second] = await code(page).locator("span").evaluateAll(nodes => nodes.map(node => node.getBoundingClientRect()).map(box => [box.left, box.right, box.top]));
    expect(second![0]! - first![1]!).toBeGreaterThan(8); expect(second![2]).toBe(first![2]);
    await expect(fact(page, "新设备")).toHaveText("书房平板");
    await expect(fact(page, "目标主机")).toContainText(`…${hub.auth.publicKey.slice(-8)}`);
    // The check after the code arrived starts at once, not after a retry pause.
    await expect(fact(page, "连接方式")).toHaveText("本机", { timeout: 3_000 });
    await expect(fact(page, "传输保护")).toHaveText("只在本机内，不经过网络");
    await expect(page.getByRole("status").filter({ hasText: "等待已配对设备确认…" })).toBeVisible();
    // The clock ticks next to the live region, never inside it.
    await expect(page.locator(".pairing-countdown")).toHaveText(/^剩余 [45]:\d\d$/);
    expect(await page.locator("[role=status] .pairing-countdown").count()).toBe(0);
    expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)).toBeLessThanOrEqual(0);
    await page.close();
  });
});

test("the page stops claiming to wait for approval once the host is gone", async ({ page }) => {
  await withHub(async hub => {
    await page.goto(hub.url); await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await expect(page.getByRole("status").filter({ hasText: "等待已配对设备确认…" })).toBeVisible();
    const { url } = hub; await hub.close();
    await page.getByRole("button", { name: "重新检查连接", exact: true }).click();
    await expect(page.getByRole("status").filter({ hasText: "正在连接主机…" })).toBeVisible({ timeout: 30_000 });
    await expect(page.getByText("等待已配对设备确认…", { exact: true })).toHaveCount(0);
    await expect(fact(page, "传输保护")).toHaveText("连接后显示");
    // The code stays: the request itself is still on the host.
    await expect(code(page)).toBeVisible();
    await page.getByText("连不上？排查或更新主机地址", { exact: true }).click();
    await expect(page.getByText("主机醒着吗，换过网络吗？", { exact: true })).toBeVisible();
    await page.getByText("连接记录", { exact: true }).click();
    const report = page.locator(".pairing-log pre");
    await expect(report).toContainText("waiting for approval"); await expect(report).toContainText("(Direct/loopback)");
    for (const secret of [new URL(url).port, "127.0.0.1", hub.auth.publicKey, hub.auth.publicKey.slice(-8), await code(page).innerText()]) await expect(report).not.toContainText(secret);
    await page.close();
  });
});

test("a code of a host already in use offers to switch to it", async ({ page }) => {
  await withHub(async hub => {
    await page.goto(hub.url); await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await hub.auth.approve(await code(page).innerText(), "local-owner"); await expect(code(page)).toHaveCount(0, { timeout: 15_000 }); await waitForClientOnline(page);
    await clickAppAction(page, "连接另一台主机"); await preparePairing(page, hub);
    await expect(page.getByRole("status").filter({ hasText: "这台设备已经连接过「书房电脑」" })).toBeVisible();
    await page.getByRole("button", { name: "切换到「书房电脑」", exact: true }).click();
    await expect(page.locator(".pairing-page")).toHaveCount(0); await waitForClientOnline(page);
    expect((await hub.store.devices("owner")).filter(device => device.id !== "pairing_fixture_owner")).toHaveLength(1);
    await page.close();
  });
});

const HUB_KEY = "MCowBQYDK2VwAyEAAAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
async function paste(page: Page, text: string) {
  await page.getByLabel("配对信息", { exact: true }).fill(text);
  await page.getByRole("button", { name: "使用配对信息", exact: true }).click();
}

test("a failed connection lists likely reasons and retries the way used last", async ({ page }) => {
  await page.goto(`${server.resolvedUrls!.local[0]}e2e/fixtures/native-transport.html`);
  await page.waitForFunction(() => !!window.nativeTransportFixture);
  await page.evaluate(() => {
    const fixture = window.nativeTransportFixture; let id = 0;
    fixture.mockIPC(command => {
      if (command === "net_allocate") return `wait-${++id}`;
      if (command === "net_http_open") throw new Error("native_request_timeout");
      if (command === "desktop_host") return { available: true, running: true, hostName: "Fixture host" };
    });
    fixture.renderPairing({ localHostReady: true });
  });
  await page.getByRole("button", { name: "连接另一台电脑", exact: true }).click();
  await page.getByRole("button", { name: "粘贴连接信息", exact: true }).click();
  // Wrong codes first: each says what it is, and the field stays open.
  const alert = page.getByRole("dialog").getByRole("alert");
  await paste(page, "https://github.com/cloveric/tarobird/releases"); await expect(alert).toContainText("这是下载 App 的二维码，不是连接码。");
  await paste(page, `tarocub://pair?data=${encodeURIComponent(JSON.stringify({ v: 1, kind: "approve", code: "12345678", hubPublicKey: HUB_KEY }))}`); await expect(alert).toContainText("这是确认新设备用的配对码，不是连接二维码。");
  await paste(page, `tarocub://pair?data=${encodeURIComponent(JSON.stringify({ v: 1, kind: "connect", hubPublicKey: HUB_KEY, routes: [{ name: "Direct", url: "https://192.168.10.20:8788" }, { name: "VPS", url: "https://relay.invalid" }] }))}&invite=${"i".repeat(43)}`);
  await page.getByRole("button", { name: "配对此设备", exact: true }).click();
  await expect(page.getByText("连不上？按常见原因排查", { exact: true })).toBeVisible();
  const reasons = page.locator(".pairing-troubleshooting li strong");
  await expect(reasons).toHaveText(["两台设备在同一个网络吗？", "主机是 Windows 电脑吗？", "主机醒着吗，换过网络吗？"]);
  await page.getByText("连接记录", { exact: true }).click();
  const report = page.locator(".pairing-log pre");
  await expect(report).toContainText("check route 1 (Direct/lan): timeout"); await expect(report).toContainText("check route 2 (VPS): timeout");
  for (const secret of ["192.168.10.20", "relay.invalid", HUB_KEY.slice(0, 12), "iiiiiiii"]) await expect(report).not.toContainText(secret);
  await expect(page.locator(".pairing-retry button")).toHaveText(["再粘贴一次", "改用扫码"]);
  await page.getByRole("button", { name: "再粘贴一次", exact: true }).click();
  await expect(page.getByRole("dialog", { name: "粘贴配对信息", exact: true })).toBeVisible();
});
