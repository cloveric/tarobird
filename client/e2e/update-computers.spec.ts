import { expect, test } from "@playwright/test";
import type { ViteDevServer } from "vite";
import { waitForClientOnline } from "./fixtures/mobile.js";
import { closeSettings, openSettings } from "./fixtures/settings.js";
import { updateComputers, updatePage } from "./fixtures/update-computers.js";

let vite: ViteDevServer;
test.beforeAll(async () => { vite = await updatePage(); });
test.afterAll(async () => { await vite?.close(); });

test("one press updates every computer, this one last", async ({ page }) => {
  test.setTimeout(90_000); await page.setViewportSize({ width: 1280, height: 820 });
  const app = await updateComputers(page, vite, [{ name: "macmini" }, { name: "MacBook Pro" }, { name: "Windows PC", running: 2 }, { name: "Server", kind: "cli" }]);
  const [mini, book, pc] = app.hosts;
  try {
    await waitForClientOnline(page);
    const card = page.locator(".desktop-update-card");
    await expect(card).toContainText("你有 3 台电脑可以更新。任务做完才会重启，聊天记录都保留。");
    await expect(card.getByRole("button", { name: "只更新这台", exact: true })).toBeVisible();
    await card.getByRole("button", { name: "全部更新", exact: true }).click();
    await expect(card).toHaveCount(0);
    await expect.poll(async () => [!!await mini!.request(), !!await book!.request(), !!await pc!.request()]).toEqual([false, true, true]);
    await openSettings(page);
    await expect(app.list.locator("li")).toHaveCount(4);
    await expect(app.row("macmini")).toContainText("这台"); await expect(app.row("macmini")).toContainText("排队中"); await expect(app.row("Server")).toContainText("手动更新");
    await book!.report({ version: "1.16.2", phase: "downloading", nextVersion: "1.17.0", percent: 62 });
    await expect(app.row("MacBook Pro")).toContainText("正在下载 62%");
    await pc!.report({ version: "1.16.2", phase: "waiting", nextVersion: "1.17.0" });
    await expect(app.row("Windows PC")).toContainText("等 2 个任务做完再更新");
    await expect(page.locator(".update-computers-head")).toContainText("正在更新到 1.17.0 · 已完成 0 / 3");
    expect(await app.updater(f => f.calls)).not.toContain("download");
    await book!.done();
    await expect(app.row("MacBook Pro")).toContainText("已更新");
    // Now this computer: its own updater downloads, and installs without asking again.
    await expect.poll(() => app.updater(f => f.calls.includes("download"))).toBe(true);
    await app.updater(f => { f.emit({ event: "Started", data: { contentLength: 100 } }); f.emit({ event: "Progress", data: { chunkLength: 40 } }); });
    await expect(app.row("macmini")).toContainText("正在下载 40%");
    await app.updater(f => f.finishDownload());
    await expect.poll(() => app.updater(f => f.calls.includes("install"))).toBe(true);
    await app.row("Windows PC").getByRole("button", { name: "跳过 Windows PC" }).click();
    await expect.poll(() => pc!.request()).toBeUndefined(); await expect(app.row("Windows PC")).toContainText("可更新");
    expect(app.errors).toEqual([]);
  } finally { await app.close(); }
});

test("a computer that was asked waits for its tasks and can be skipped there", async ({ page }) => {
  test.setTimeout(90_000); await page.setViewportSize({ width: 1280, height: 820 });
  const app = await updateComputers(page, vite, [{ name: "macmini", running: 1 }, { name: "MacBook Pro", report: { version: "1.17.0", phase: "current" } }]);
  const mini = app.hosts[0]!, ask = () => mini.hub.appUpdate.command({ action: "start" }, { id: "phone", local: async () => false });
  try {
    await waitForClientOnline(page); await expect(page.locator(".desktop-update-card")).toBeVisible();
    await ask(); await expect.poll(() => app.updater(f => f.calls.includes("download"))).toBe(true); await app.updater(f => f.finishDownload());
    // In the sidebar, not over it: this can take long.
    const waiting = page.locator(".desktop-update-sidebar-status").filter({ visible: true });
    await expect(waiting).toContainText("等 1 个任务做完再更新"); await expect(page.locator(".desktop-update-toast")).toHaveCount(0); await expect(page.locator(".desktop-update-card")).toHaveCount(0);
    await waiting.getByRole("button", { name: "跳过这次更新", exact: true }).click();
    await expect.poll(() => mini.request()).toBeUndefined(); await expect(waiting).toHaveCount(0);
    expect(await app.updater(f => f.calls)).not.toContain("install");
    await ask(); await expect(waiting).toContainText("等 1 个任务做完"); mini.status.running = 0;
    await expect.poll(() => app.updater(f => f.calls.includes("install")), { timeout: 15_000 }).toBe(true);
    await expect.poll(async () => (await mini.hub.appUpdate.view()).app?.phase).toBe("waiting");
    await app.updater(f => f.finishInstall());
    await expect.poll(async () => { const view = await mini.hub.appUpdate.view(); return [view.app?.phase, view.request]; }).toEqual(["installing", null]);
    expect(app.errors).toEqual([]);
  } finally { await app.close(); }
});

test("only this one keeps working as before, from the card and from Settings", async ({ page }) => {
  test.setTimeout(90_000); await page.setViewportSize({ width: 1280, height: 820 });
  const app = await updateComputers(page, vite, [{ name: "macmini" }, { name: "MacBook Pro" }]);
  try {
    await waitForClientOnline(page);
    await page.locator(".desktop-update-card").getByRole("button", { name: "只更新这台", exact: true }).click();
    await expect.poll(() => app.updater(f => f.calls.includes("download"))).toBe(true);
    await openSettings(page); const row = app.row("macmini");
    await row.getByRole("button", { name: "取消下载", exact: true }).click();
    await expect(page.locator(".update-computers-head").getByRole("button", { name: "全部更新", exact: true })).toBeVisible();
    await closeSettings(page); await expect(page.locator(".desktop-update-card")).toHaveCount(0);
    expect(await app.hosts[1]!.request()).toBeUndefined(); expect(await app.updater(f => f.calls)).not.toContain("install");
    expect(app.errors).toEqual([]);
  } finally { await app.close(); }
});

test("a computer that only runs the App is in the list and updates last too", async ({ page }) => {
  test.setTimeout(90_000); await page.setViewportSize({ width: 1280, height: 820 });
  const app = await updateComputers(page, vite, [{ name: "macmini" }, { name: "Server", kind: "cli" }], { appOnly: true }), mini = app.hosts[0]!;
  try {
    await waitForClientOnline(page); await expect(page.locator(".desktop-update-card")).toContainText("你有 2 台电脑可以更新");
    await openSettings(page); await expect(app.list.locator("li")).toHaveCount(3);
    await expect(app.row("这台电脑")).toContainText("1.16.2"); await expect(app.row("这台电脑").getByRole("button", { name: "只更新这台", exact: true })).toBeVisible();
    await page.locator(".update-computers-head").getByRole("button", { name: "全部更新", exact: true }).click();
    await expect(app.row("这台电脑")).toContainText("排队中"); await expect.poll(() => mini.request()).toBeTruthy(); await mini.report({ version: "1.16.2", phase: "installing", nextVersion: "1.17.0" });
    await expect(app.row("macmini")).toContainText("正在安装"); expect(await app.updater(f => f.calls)).not.toContain("download");
    await mini.done(); await expect.poll(() => app.updater(f => f.calls.includes("download"))).toBe(true); await app.updater(f => f.finishDownload());
    await expect.poll(() => app.updater(f => f.calls.includes("install"))).toBe(true);
    expect(app.errors).toEqual([]);
  } finally { await app.close(); }
});

test("a phone starts all of them and sees how far they are", async ({ page }) => {
  test.setTimeout(90_000); await page.setViewportSize({ width: 390, height: 844 });
  const app = await updateComputers(page, vite, [{ name: "macmini" }, { name: "MacBook Pro" }], { phone: true });
  // Slow answers arrive after newer news from the Hosts and must not undo it.
  await page.route("**/api/app-update", async route => { const response = await route.fetch(); if (route.request().method() === "POST") await new Promise(resolve => setTimeout(resolve, 700)); await route.fulfill({ response }); });
  try {
    await waitForClientOnline(page); await openSettings(page);
    await expect(app.list.locator("li")).toHaveCount(2); await expect(app.list).not.toContainText("这台");
    const head = page.locator(".update-computers-head"); await head.getByRole("button", { name: "更新说明" }).click(); await expect(page.locator(".update-notes")).toContainText("Update every computer");
    await head.getByRole("button", { name: "全部更新", exact: true }).click();
    for (const host of app.hosts) await expect.poll(() => host.request()).toBeTruthy();
    await app.hosts[1]!.report({ version: "1.16.2", phase: "waiting", nextVersion: "1.17.0" }); await expect(app.row("MacBook Pro")).toContainText("等任务做完再更新");
    await page.waitForTimeout(900); await expect(app.row("MacBook Pro")).toContainText("等任务做完再更新");
    await app.hosts[0]!.done(); await expect(head).toContainText("已完成 1 / 2"); await head.getByRole("button", { name: "停止", exact: true }).click();
    await expect.poll(() => app.hosts[1]!.request()).toBeUndefined(); await expect(app.row("MacBook Pro")).toContainText("可更新");
    expect(app.errors).toEqual([]);
  } finally { await app.close(); }
});

test("Stop on a phone also cancels a computer whose start request is still on the way", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const app = await updateComputers(page, vite, [{ name: "Desktop" }, { name: "Laptop" }], { phone: true });
  let release!: () => void;
  const delayed = new Promise<void>(resolve => { release = resolve; });
  const starts: string[] = [], cancels: string[] = [];
  await page.route("**/api/app-update", async route => {
    const req = route.request();
    if (req.method() === "POST") {
      const { action } = req.postDataJSON();
      if (action === "start" && starts.push(req.url()) === 2) await delayed;
      if (action === "cancel") cancels.push(req.url());
    }
    await route.continue();
  });
  try {
    await waitForClientOnline(page); await openSettings(page);
    const head = page.locator(".update-computers-head");
    await head.getByRole("button", { name: "全部更新", exact: true }).click();
    await expect.poll(() => starts.length).toBe(2);
    await head.getByRole("button", { name: "停止", exact: true }).click();
    await expect.poll(() => cancels.length).toBe(1);
    release();
    await expect.poll(() => [...cancels].sort()).toEqual([...starts].sort());
    await expect(head.getByRole("button", { name: "全部更新", exact: true })).toBeVisible();
    for (const host of app.hosts) expect(await host.request()).toBeUndefined();
    expect(app.errors).toEqual([]);
  } finally { release(); await app.close(); }
});
