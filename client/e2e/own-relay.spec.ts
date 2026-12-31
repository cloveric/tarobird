import { test, expect, type Page } from "@playwright/test";
import type { ViteDevServer } from "vite";
import { backToComputer, routeRow } from "./fixtures/settings.js";
import { createServer } from "./fixtures/vite.js";

let server: ViteDevServer;
test.beforeAll(async () => { server = await createServer({ server: { host: "127.0.0.1", port: 0 } }); await server.listen(); });
test.afterAll(async () => { await server?.close(); });
test.describe.configure({ mode: "parallel", timeout: 30_000 });
test.beforeEach(async ({ page }) => {
  await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/local-relay.html");
  await page.evaluate(() => (window as any).localRelayFixture.ownAvailable());
  await routeRow(page, "server").click();
});
const url = "https://203.0.113.7:8443";
const card = (page: Page) => page.locator(".own-relay");
const address = (page: Page) => page.getByLabel("服务器的公网 IP 或域名", { exact: true });
const step = (page: Page, relay: object) => page.evaluate(relay => (window as any).localRelayFixture.ownStep(relay), relay);
const state = (page: Page, key: string) => page.evaluate(key => (window as any).localRelayFixture.state[key], key);
async function prepare(page: Page) {
  await address(page).fill("https://203.0.113.7:8443/");
  await card(page).getByRole("button", { name: "下一步", exact: true }).click();
  await expect(card(page).getByRole("button", { name: "复制", exact: true })).toBeVisible();
}

test("one address and one line, then the page only follows the Host", async ({ page, context, browserName }) => {
  const next = card(page).getByRole("button", { name: "下一步", exact: true });
  await expect(next).toBeDisabled();
  await address(page).fill("192.168.1.20");
  await expect(card(page)).toContainText("不能是局域网地址"); await expect(next).toBeDisabled();
  await prepare(page);
  expect(await state(page, "ownCommands")).toEqual([{ action: "prepare", address: "203.0.113.7" }]);
  if (browserName === "chromium") {
    await context.grantPermissions(["clipboard-read", "clipboard-write"]);
    await card(page).getByRole("button", { name: "复制", exact: true }).click();
    await expect(card(page).getByRole("button", { name: "已复制", exact: true })).toBeVisible();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe((await state(page, "own")).relay.line);
  }
  const rows = card(page).getByRole("status").getByRole("listitem");
  await expect(rows.nth(0)).toContainText("等你运行命令");
  // The next computer on the same server gets its own ports, and the App names those still closed.
  await step(page, { step: "server", ports: { public: 8444, tunnel: 7444 }, blocked: [8444, 7444] });
  await expect(card(page)).toContainText("这台服务器已经接了别的电脑，这台要用新的端口。在云服务商的防火墙放行 TCP 80、8444、7444。");
  await expect(card(page).getByRole("alert")).toContainText("现在连不上 TCP 8444、7444");
  await step(page, { step: "server", ports: { public: 8443, tunnel: 7443 }, blocked: [80, 8443, 7443] });
  await expect(card(page).getByRole("alert")).toContainText("请检查 IP 是否填对");
  await step(page, { step: "certificate" });
  await expect(card(page).getByRole("alert")).toHaveCount(0);
  await expect(rows.nth(0)).toContainText("中转程序已在运行"); await expect(rows.nth(1)).toContainText("正在申请");
  await step(page, { step: "certificate", problem: "certificate_failed" });
  await expect(rows.nth(1)).toContainText("TCP 80");
  await step(page, { step: "connecting", url, problem: "tunnel_closed" });
  await expect(rows.nth(2)).toContainText("TCP 7443");
  await step(page, { step: "ready", url });
  await expect(card(page)).toContainText("自己的服务器 · 已接通");
  await expect(card(page)).toContainText("203.0.113.7:8443"); await expect(rows).toHaveCount(0);
  // The Host saved the address. The page neither writes it nor lists it twice.
  expect(await state(page, "writes")).toEqual([]);
  await expect(page.locator(".saved-routes")).toHaveCount(0);
  await card(page).getByRole("button", { name: "连接码", exact: true }).click();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await card(page).getByRole("button", { name: "收起连接码", exact: true }).click();
  await card(page).getByRole("button", { name: "更新", exact: true }).click();
  await expect(card(page)).toContainText("就会更新到最新版");
});

test("a short interruption keeps the card, and removing takes the address off the list", async ({ page }) => {
  await prepare(page); await step(page, { step: "ready", url });
  await expect(card(page)).toContainText("已接通");
  await backToComputer(page).click(); await step(page, { step: "connecting", url });
  await routeRow(page, "server").click();
  await expect(card(page)).toContainText("自己的服务器 · 正在重新连接");
  await expect(card(page).locator("code")).toHaveCount(0); await expect(page.locator(".saved-routes")).toHaveCount(0);
  await step(page, { step: "connecting", url, blocked: [7443] });
  await expect(card(page).getByRole("alert")).toContainText("现在连不上 TCP 7443");
  await expect(card(page).locator("code")).toBeVisible();

  await page.evaluate(() => { (window as any).localRelayFixture.state.ownFail = true; });
  const remove = async () => {
    await card(page).getByRole("button", { name: "移除", exact: true }).click();
    await expect(card(page)).toContainText("服务器上的程序需要你自己删除");
    await card(page).getByRole("group").getByRole("button", { name: "移除", exact: true }).click();
  };
  await remove(); await expect(card(page).locator(".error-text")).toContainText("没有完成，请重试。");
  await page.evaluate(() => { (window as any).localRelayFixture.state.ownFail = false; });
  await remove(); await expect(address(page)).toBeVisible();
  await expect(page.locator(".saved-routes")).toHaveCount(0);
  expect((await state(page, "ownCommands")).at(-1)).toEqual({ action: "remove" });
});

test("adding another address by hand leaves the own server alone", async ({ page }) => {
  await prepare(page); await step(page, { step: "ready", url });
  await expect(card(page)).toContainText("已接通");
  await page.getByRole("button", { name: /让 Bot 帮你搭建/ }).click();
  await page.getByRole("button", { name: "添加 VPS 中转", exact: true }).click();
  await expect(page.getByLabel("中转地址", { exact: true })).toHaveValue("");
  await page.getByLabel("中转地址", { exact: true }).fill("https://relay.example.com:8445");
  await page.getByRole("button", { name: "验证并保存中转", exact: true }).click();
  await expect(page.locator(".saved-routes li")).toHaveCount(1);
  await expect(page.locator(".saved-routes li")).toContainText("https://relay.example.com:8445");
  await expect(card(page)).toContainText("已接通");
  const [write] = await state(page, "writes");
  expect(write.routes.filter((route: { name: string }) => route.name === "VPS").map((route: { url: string }) => route.url)).toEqual([url, "https://relay.example.com:8445"]);
  // Its own check already covers the own server.
  expect(await state(page, "health")).toEqual(["https://relay.example.com:8445/health"]);
});

for (const [locale, width] of [["en", 390], ["ja", 390], ["zh", 390], ["en", 1100]] as const) test(`nothing is cut off in ${locale} at ${width}px`, async ({ page }, info) => {
  await page.setViewportSize({ width, height: 900 });
  await page.evaluate(locale => (window as any).localRelayFixture.setLocale(locale), locale);
  const fits = async (name: string) => {
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
    expect(await card(page).evaluate(element => [...element.querySelectorAll("button,input,strong,p,small,li")].filter(item => { const box = item.getBoundingClientRect(), outer = element.getBoundingClientRect(); return box.width && (box.left < outer.left - 1 || box.right > outer.right + 1); }).map(item => item.textContent))).toEqual([]);
    expect(await card(page).locator(".own-relay-head :is(strong,small)").evaluateAll(items => items.filter(item => item.scrollWidth > item.clientWidth).map(item => item.textContent))).toEqual([]);
    await card(page).screenshot({ path: info.outputPath(`${name}.png`), animations: "disabled" });
  };
  await expect(card(page)).toBeVisible(); await fits("1-address");
  await card(page).locator("input").fill("203.0.113.7"); await card(page).locator("form button.primary").click();
  await expect(card(page).locator("code")).toBeVisible();
  await step(page, { step: "certificate", problem: "certificate_limited", ports: { public: 8444, tunnel: 7444 }, blocked: [8444, 7444] });
  await expect(card(page).locator("li.done")).toHaveCount(1, { timeout: 6_000 }); await fits("2-line");
  await step(page, { step: "ready", url });
  await expect(card(page).locator(".own-relay-ready")).toBeVisible({ timeout: 6_000 }); await fits("3-ready");
});
