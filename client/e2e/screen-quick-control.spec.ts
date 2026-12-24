import { test, expect, type Page } from "@playwright/test";
import type { ViteDevServer } from "vite";
import { createServer } from "./fixtures/vite.js";

let server: ViteDevServer;
test.beforeAll(async () => {
  server = await createServer({ server: { host: "127.0.0.1", port: 0 } });
  await server.listen();
});
test.afterAll(async () => { await server?.close(); });
const button = (page: Page, name: string) => page.getByRole("button", { name, exact: true });
async function fixture(page: Page, mobile = false, options = "") {
  const name = mobile ? "screen-mobile" : "remote-screen";
  await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/" + name + ".html?quick&locale=zh&" + options);
  await expect(button(page, "查看并控制")).toBeVisible();
}
const commands = (page: Page) => page.evaluate(() => {
  const w = window as any;
  const f = w.screenFixture || w.screenMobileFixture;
  return { opens: f.requests?.length ?? f.opens, actions: f.commands.map((c: any) => c.type as string) as string[] };
});
const controls = async (page: Page) => (await commands(page)).actions.filter(type => type === "control").length;

for (const platform of ["darwin", "win32", "ios", "android"]) {
  test(platform + " one click requests control only after a frame, Stop stays stopped", async ({ page }) => {
    const mobile = platform === "ios" || platform === "android";
    if (mobile) await page.setViewportSize({ width: 390, height: 844 });
    await fixture(page, mobile, mobile ? "platform=" + platform : "shell=" + platform);
    expect((await commands(page)).opens).toBe(0);
    await button(page, "查看并控制").click();
    await expect(button(page, "停止控制")).toBeVisible();
    const { opens, actions } = await commands(page);
    expect(opens).toBe(1);
    expect(actions).not.toContain("input");
    expect(actions.indexOf("ack")).toBeGreaterThanOrEqual(0);
    expect(actions.indexOf("control")).toBeGreaterThan(actions.indexOf("ack"));
    if (!mobile) {
      await page.keyboard.press("ArrowRight");
      await expect.poll(async () => (await commands(page)).actions).toContain("input");
    }
    await button(page, "停止控制").click();
    await expect(button(page, "开始控制")).toBeEnabled();
    await expect.poll(async () => (await commands(page)).actions.filter(x => x === "ack").length)
      .toBeGreaterThan(actions.filter(x => x === "ack").length + 1);
    expect(await controls(page)).toBe(1);
  });
}

test("view-only device can see frames without a control request", async ({ page }) => {
  await fixture(page, true, "platform=ios");
  await page.evaluate(() => { (window as any).screenMobileFixture.viewOnly = true; });
  await button(page, "查看并控制").click();
  await expect.poll(async () => (await commands(page)).actions).toContain("ack");
  expect(await controls(page)).toBe(0);
  await expect(button(page, "开始控制")).toHaveCount(0);
  await expect(button(page, "停止控制")).toHaveCount(0);
  await page.evaluate(() => {
    (window as any).screenMobileFixture.viewOnly = false;
    (window as any).screenExplicitReopen();
  });
  await expect(button(page, "停止控制")).toBeVisible();
  expect((await commands(page)).opens).toBe(2);
  expect(await controls(page)).toBe(1);
});

test("a rejected request returns to viewing and waits for a new click", async ({ page }) => {
  await fixture(page);
  await page.evaluate(() => { (window as any).screenFixture.refuseControl = true; });
  await button(page, "查看并控制").click();
  await expect.poll(() => controls(page)).toBe(1);
  await expect(button(page, "开始控制")).toBeEnabled();
  await page.evaluate(() => { (window as any).screenFixture.refuseControl = false; });
  await page.getByLabel("本地聊天草稿").fill("本地草稿");
  expect(await controls(page)).toBe(1);
  await button(page, "开始控制").click();
  await expect(button(page, "停止控制")).toBeVisible();
  expect(await controls(page)).toBe(2);
});

for (const again of [false, true]) {
  test(again ? "an explicit second click supersedes the delayed join" : "typing locally during a delayed join cancels control", async ({page}) => {
    await fixture(page);
    await page.evaluate(() => {
      const w = window as any, c = w.screenConnection, open = c.screenOpen.bind(c);
      c.screenOpen = (...args: any[]) => new Promise(resolve => {
        c.screenOpen = open;
        w.completeOpen = () => resolve(open(...args));
      });
    });
    await button(page, "查看并控制").click();
    await page.waitForFunction(() => !!(window as any).completeOpen);
    await page.getByLabel("本地聊天草稿").click();
    await page.keyboard.press("a");
    if (again) await page.evaluate(() => (window as any).screenExplicitReopen());
    await page.evaluate(() => (window as any).completeOpen());
    await expect(button(page, again ? "停止控制" : "开始控制")).toBeEnabled();
    expect(await controls(page)).toBe(again ? 1 : 0);
    expect((await commands(page)).opens).toBe(again ? 2 : 1);
  });
}

test("backgrounding while mobile connects never resumes a control request", async ({page}) => {
  await fixture(page, true, "platform=android");
  await page.evaluate(() => { (window as any).screenMobileFixture.delayOpen = true; });
  await button(page, "查看并控制").click();
  await page.waitForFunction(() => !!(window as any).screenMobileFixture.resumeOpen);
  await page.evaluate(() => (window as any).screenMobileActive(false));
  await expect(page.locator(".screen-mobile")).toBeHidden();
  await page.evaluate(() => {
    (window as any).screenMobileFixture.resumeOpen();
    (window as any).screenMobileActive(true);
  });
  await expect(button(page, "查看并控制")).toBeEnabled();
  expect((await commands(page)).opens).toBe(1);
  expect(await controls(page)).toBe(0);
});

for (const change of ["remount", "switch", "blur"]) {
  test("a pending click cannot start on " + change + " before the first status arrives", async ({ page }) => {
    await fixture(page);
    await page.evaluate(() => {
      const w = window as any, c = w.screenConnection, read = c.screenStatus.bind(c);
      c.screenStatus = () => new Promise(resolve => {
        c.screenStatus = read;
        w.continueStatus = () => resolve(read());
      });
    });
    await button(page, "查看并控制").click();
    await page.waitForFunction(() => !!(window as any).continueStatus);
    await page.evaluate((change) => {
      const w = window as any;
      if (change === "remount") w.screenRemount();
      else if (change === "switch") w.screenSwitchHost();
      else window.dispatchEvent(new Event("blur"));
    }, change);
    await page.evaluate(() => (window as any).continueStatus());
    await expect(page.locator(".remote-screen-panel").getByRole("button", { name: /查看并控制|连接屏幕/ })).toBeEnabled();
    expect((await commands(page)).opens).toBe(0);
    expect(await controls(page)).toBe(0);
  });
}

test("a missing target input permission never requests control", async ({ page }) => {
  await fixture(page);
  await page.evaluate(() => {
    const c = (window as any).screenConnection, read = c.screenStatus.bind(c);
    c.screenStatus = async () => {
      const s = await read();
      s.desktop.accessibility = false;
      return s;
    };
  });
  await button(page, "查看并控制").click();
  await expect.poll(async () => (await commands(page)).actions).toContain("ack");
  expect(await controls(page)).toBe(0);
});
