import { test, expect } from "@playwright/test";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { HubServer } from "../../src/hub/server.js";
import { openGoogleDocs } from "../../src/gdocs/cli.js";
import { preparePairing } from "./fixtures/pairing-invite.js";
import { showDisconnectedBots, selectConversation, waitForClientOnline } from "./fixtures/mobile.js";
import { messageAction } from "./fixtures/message-actions.js";
import { openSettings } from "./fixtures/settings.js";

for (const device of ["desktop", "phone", "ios-wide", "android-wide"] as const) test(`a missing Google sign-in is named, and Settings leads to it (${device})`, async ({ page }, info) => {
  const phone = device === "phone", mobile = device !== "desktop";
  const root = await mkdtemp(path.join(os.tmpdir(), "gdocs-ui-"));
  const hub = await HubServer.start({ stateDir: root, clientDir: path.resolve("dist"), googleDocs: () => openGoogleDocs(root) });
  try {
    if (phone) await page.setViewportSize({ width: 390, height: 844 });
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('bot','助手','fixture')");
    const chat = await hub.store.createConversation("owner", ["bot"], "文档导出", "docs");
    const message = await hub.store.publishBotMessage("bot", { conversationId: chat.id, blocks: [{ type: "text", text: "Google 文档导出测试" }] });
    await page.goto(hub.url); await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
    await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" }); await waitForClientOnline(page); await showDisconnectedBots(page);
    await selectConversation(page, chat.title);
    const row = page.locator(`[data-message-id="${message.id}"]`);
    if (device === "desktop") {
      const action = row.getByRole("button", { name: "导出到 Google 文档", exact: true });
      await expect(action).toHaveAttribute("title", "导出到 Google 文档");
      await expect.poll(() => action.locator("img").evaluate(el => (el as HTMLImageElement).naturalWidth)).toBeGreaterThan(0);
    }
    await messageAction(page, row, "导出到 Google 文档");
    await expect(page.getByRole("alert")).toContainText("尚未配置 Google 文档");
    await expect(page.getByText("internal_error", { exact: true })).toHaveCount(0);
    if (phone) await page.getByRole("button", { name: "关闭消息操作", exact: true }).click();
    // Simulate native platform identity at a wide viewport: rotation/tablet
    // size must not expose terminal setup on iOS/Android. No native OAuth test.
    if (device.endsWith("-wide")) await page.evaluate(platform => {
      Object.assign((window as unknown as { Capacitor: object }).Capacitor, { getPlatform: () => platform, isNativePlatform: () => true });
    }, device.split("-")[0]!);
    await openSettings(page, "general");
    const panel = page.locator(".google-settings"), dialog = page.locator(".google-dialog");
    await expect(panel.getByRole("status")).toHaveText("在工作区查看日历，把消息导出为 Google 文档");
    await panel.getByRole("button", { name: "连接", exact: true }).click();
    // Google's page can only report back on the Host's computer: a browser there gets the steps, an App elsewhere the way.
    if (device.endsWith("-wide")) {
      await expect(dialog).toContainText("Google 要求在主机所在的电脑上登录");
      await expect(dialog.locator("ol, input")).toHaveCount(0);
    } else {
      await expect(dialog.locator(".connect-step")).toHaveCount(3);
      await expect(dialog.getByRole("link", { name: "创建客户端" })).toHaveAttribute("href", /^https:\/\/console\.developers\.google\.com\//);
      await expect(dialog.getByRole("button", { name: "选择文件" })).toBeVisible();
    }
    expect(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth + 1)).toBe(true);
    await dialog.screenshot({ path: info.outputPath(`google-account-${device}.png`) });
    await dialog.getByRole("button", { name: "关闭", exact: true }).click();
    await expect(panel.getByRole("button", { name: "连接", exact: true })).toBeFocused();
    // A simulated phone App has no device lock to ask when the page starts again.
    if (device.endsWith("-wide")) await page.evaluate(() => { Object.assign((window as unknown as { Capacitor: object }).Capacitor, { isNativePlatform: () => false }); });
    await page.getByLabel("语言", { exact: true }).selectOption("en");
    await expect(panel.getByRole("status")).toHaveText("See your calendar in the workspace and export messages as Google Docs");
  } finally { await page.close(); await hub.close(); await rm(root, { recursive: true, force: true }); }
});
