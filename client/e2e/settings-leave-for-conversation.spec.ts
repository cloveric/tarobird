import { test, expect } from "@playwright/test";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { HubServer } from "../../src/hub/server.js";
import { LEAVE_SETTINGS_EVENT } from "../src/leave-settings.js";
import { waitForClientOnline } from "./fixtures/mobile.js";
import { preparePairing } from "./fixtures/pairing-invite.js";
import { openQuietHours, openSettings } from "./fixtures/settings.js";

test.use({ serviceWorkers: "block" });
test("Settings makes room for a conversation opened from the island or tray and still protects a draft", async ({ page }) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "settings-leave-")), hub = await HubServer.start({ stateDir: root, clientDir: path.resolve("dist") });
  const settings = page.getByRole("navigation", { name: "设置分类" }), confirm = page.getByRole("dialog", { name: "放弃未保存的修改？", exact: true });
  // True while nobody took the event: the caller opens the conversation itself.
  const leave = () => page.evaluate(name => window.dispatchEvent(new CustomEvent(name, { cancelable: true, detail: () => { document.documentElement.dataset.opened = String(Number(document.documentElement.dataset.opened ?? 0) + 1); } })), LEAVE_SETTINGS_EVENT);
  const opened = () => page.evaluate(() => document.documentElement.dataset.opened);
  try {
    await page.goto(hub.url); await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
    await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" }); await waitForClientOnline(page);
    expect(await leave()).toBe(true); expect(await opened()).toBeUndefined();
    await openSettings(page, "notifications"); await expect(settings).toBeVisible();
    expect(await leave()).toBe(false); await expect(settings).toHaveCount(0); expect(await opened()).toBe("1");
    await openSettings(page, "notifications"); await openQuietHours(page); await page.getByLabel("勿扰开始", { exact: true }).fill("22:00");
    expect(await leave()).toBe(false); await expect(confirm).toBeVisible(); expect(await opened()).toBe("1");
    await confirm.getByRole("button", { name: "继续编辑", exact: true }).click(); await expect(page.getByLabel("勿扰开始", { exact: true })).toHaveValue("22:00"); expect(await opened()).toBe("1");
    await leave(); await confirm.getByRole("button", { name: "放弃修改", exact: true }).click(); await expect(settings).toHaveCount(0); expect(await opened()).toBe("2");
  } finally { await page.close(); await hub.close(); await rm(root, { recursive: true, force: true }); }
});
