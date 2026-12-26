import { expect, test } from "@playwright/test";
import path from "node:path";
import { HubServer } from "../../src/hub/server.js";
import { preparePairing } from "./fixtures/pairing-invite.js";
import { openWorkspacePage } from "./fixtures/mobile.js";
import { openStartPage } from "./fixtures/side-panel.js";

test("desktop plugin tabs keep separate guest sessions when switching conversations", async ({ page }, info) => {
  const hub = await HubServer.start({ stateDir: info.outputPath("hub"), clientDir: path.resolve("dist") });
  try {
    await hub.profile.update({ name: "会话测试主机", revision: 0 });
    const ids = new Map<string, string>();
    for (const id of ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"]) {
      await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online) VALUES(?,?,?,1)", [id, id, "fixture"]);
      const chat = await hub.store.createConversation("owner", [id], "测试 " + id, "plugin-" + id);
      ids.set(id, chat.id);
    }
    await page.goto(hub.url);
    await preparePairing(page, hub);
    await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
    await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" });
    const select = async (id: string) => {
      await page.locator(`.conversation-row[data-conversation-id="${ids.get(id)}"]`).filter({ visible: true }).click();
      await expect(page.getByRole("heading", { name: "测试 " + id, level: 1 })).toBeVisible();
    };
    const open = async () => {
      const start = await openStartPage(page);
      await start.getByRole("button", { name: "速记面板", exact: true }).click();
    };
    await select("alpha");
    await openWorkspacePage(page, "插件市场");
    const modal = page.locator(".settings-content > section:not([hidden]):has(> .plugins-view)");
    const card = modal.locator('[data-plugin-id="tarobird.quick-scratchpad"]').first();
    await card.getByRole("button", { name: "安装", exact: true }).click();
    await modal.getByRole("button", { name: "确认并安装" }).click();
    await expect(card.getByRole("button", { name: "打开", exact: true })).toBeVisible();
    await page.getByRole("button", { name: "关闭设置", exact: true }).click();
    const shown = page.locator("aside.plugin-side-panel").filter({ visible: true });
    const start = await openStartPage(page);
    const installed = start.getByRole("button", { name: "速记面板", exact: true });
    const pinned = page.locator(".host-workspace:not([hidden]) .desktop-nav-rail").getByRole("button", { name: "速记面板", exact: true });
    const shortcutMenu = page.getByRole("menu", { name: "快捷方式操作", exact: true });
    await installed.click({ button: "right" });
    await shortcutMenu.getByRole("menuitem", { name: "固定到左侧栏", exact: true }).click();
    await expect(pinned.locator("svg")).toHaveCSS("width", "18px");
    await expect(shown).toHaveCount(0);
    await pinned.click();
    const pad = shown.frameLocator(".plugin-sandbox-frame").frameLocator("iframe").locator("#pad");
    await pad.fill("alpha draft");
    // Only the live guest can retain this marker. A restored storage value
    // alone would not catch a lost game, upload, or in-flight Bot turn.
    await pad.evaluate(el => { el.dataset.session = "first"; });
    const workspace = page.locator(".host-workspace:not([hidden])");
    const mainDraft = workspace.locator(".composer textarea");
    const board = page.locator(`.adhd-card[data-pane-conversation="${ids.get("alpha")}"]`);
    const boardDraft = board.locator(".composer textarea");
    const enterBoard = async () => {
      await page.getByRole("button", { name: "打开 ADHD 模式", exact: true }).click();
      await expect(shown).toHaveCount(0);
      const toggle = page.getByRole("checkbox", { name: /加入面板：.*测试 alpha/ });
      // Wait for saved panel membership before deciding whether to click.
      await expect(toggle).toBeEnabled();
      await toggle.check();
    };
    const leaveBoard = async () => {
      await page.locator(".adhd-exit").click();
      await expect(pad).toHaveAttribute("data-session", "first");
      await expect(workspace.getByRole("heading", { name: "测试 alpha", exact: true, level: 1 })).toBeVisible();
    };
    await mainDraft.fill("早期草稿");
    await enterBoard();
    await expect(boardDraft).toHaveValue("早期草稿");
    await boardDraft.fill("ADHD 面板更新后的草稿");
    await board.locator('input.attachment-picker-input').setInputFiles({
      name: "fixture.txt", mimeType: "text/plain", buffer: Buffer.from("panes share saved draft files"),
    });
    await leaveBoard();
    await expect(mainDraft).toHaveValue("ADHD 面板更新后的草稿");
    await expect(workspace.getByRole("button", { name: /移除.*fixture\.txt/ })).toBeVisible();

    await enterBoard();
    await expect(boardDraft).toHaveValue("ADHD 面板更新后的草稿");
    await board.getByRole("button", { name: /移除.*fixture\.txt/ }).click();
    await board.getByRole("button", { name: "发送到 会话测试主机 · 测试 alpha", exact: true }).click();
    await expect(boardDraft).toHaveValue("");
    await leaveBoard();
    await expect(mainDraft).toHaveValue("");
    await expect(workspace.getByRole("button", { name: /移除.*fixture\.txt/ })).toHaveCount(0);
    await mainDraft.press("Enter");
    await expect(workspace.locator("article.message.user").getByText("ADHD 面板更新后的草稿", { exact: true })).toHaveCount(1);
    await page.setViewportSize({ width: 700, height: 790 });
    await expect(shown).toHaveCount(0);
    await page.setViewportSize({ width: 1360, height: 800 });
    await expect(pad).toHaveAttribute("data-session", "first");
    await select("beta");
    await expect(shown).toHaveCount(0);
    const hiddenPanel = page.locator("aside.plugin-side-panel[hidden][inert]");
    await expect(hiddenPanel).toHaveCount(1);
    const hiddenPad = hiddenPanel.frameLocator(".plugin-sandbox-frame").frameLocator("iframe").locator("#pad");
    await expect.poll(() => hiddenPad.evaluate(() => document.hidden)).toBe(true);
    const denied = await hiddenPad.evaluate(() => new Promise<string>(resolve => {
      const id = "hidden_copy";
      const result = (event: MessageEvent) => {
        if (event.source !== window.parent || event.data?.id !== id) return;
        window.removeEventListener("message", result);
        resolve(event.data.error);
      };
      window.addEventListener("message", result);
      window.parent.postMessage({ protocol: "tarobird.plugin.v1", id, method: "clipboard.write", text: "inactive" }, "*");
    }));
    expect(denied).toBe("user_consent_required");
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await select("alpha");
    await expect(pad).toHaveAttribute("data-session", "first");
    await select("beta");
    await pinned.click();
    await expect(pad).toBeVisible();
    await expect(pad).not.toHaveAttribute("data-session", "first");
    await pad.evaluate(el => { el.dataset.session = "second"; });
    await select("alpha");
    await expect(pad).toHaveAttribute("data-session", "first");
    await select("beta");
    await expect(pad).toHaveAttribute("data-session", "second");
    await shown.getByRole("button", { name: "关闭插件面板", exact: true }).click();
    await expect(shown).toHaveCount(0);
    await expect(page.locator(".plugin-side-panel .plugin-sandbox-frame")).toHaveCount(1);
    await select("alpha");
    await expect(pad).toHaveAttribute("data-session", "first");
    // Five live guests at most. Use a different draft in every conversation
    // so reading only the shared device storage cannot pass the restore check.
    for (const id of ["beta", "gamma", "delta", "epsilon", "zeta"]) {
      await select(id);
      await open();
      await expect(pad).toBeVisible();
      await pad.fill(id + " draft");
    }
    const guests = page.locator(".plugin-side-panel .plugin-sandbox-frame");
    await expect(guests).toHaveCount(5);
    await select("alpha");
    await expect(pad).toHaveValue("alpha draft");
    await expect(pad).not.toHaveAttribute("data-session", "first");
    await expect(guests).toHaveCount(5);
    await select("beta");
    await expect(pad).toHaveValue("beta draft");
    await select("zeta");
    await expect(pad).toHaveValue("zeta draft");
    await openWorkspacePage(page, "插件市场");
    await card.locator(".plugin-card-open-link").click();
    await modal.locator(".plugin-detail-actions").getByRole("button", { name: "停用", exact: true }).click();
    await page.getByRole("button", { name: "关闭设置", exact: true }).click();
    await expect(pinned).toBeDisabled();
    await expect(shown).toHaveCount(0);
    await pinned.press("Enter");
    await expect(shown).toHaveCount(0);
    await pinned.press("Shift+F10");
    await shortcutMenu.getByRole("menuitem", { name: "取消固定", exact: true }).click();
    await expect(pinned).toHaveCount(0);
  } finally {
    await page.close();
    await hub.close();
  }
});
