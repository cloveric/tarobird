import { expect, test } from "@playwright/test";
import path from "node:path";
import { clickAppAction } from "./fixtures/desktop-actions.js";
import { waitForClientOnline } from "./fixtures/mobile.js";
import { newBotEngine } from "./fixtures/new-bot-engine.js";
import { noviceNetworkFixture } from "./fixtures/novice-network.js";

test.use({ serviceWorkers: "block" });

// 700 px is a dragged desktop window: it uses the workspace's own New Bot entry.
for (const width of [1240, 700]) test(`the first local Bot opens its chat from a form without a host column (${width}px)`, async ({ page }, info) => {
  test.setTimeout(120_000);
  const fixture = await noviceNetworkFixture({ entrypoint: path.resolve("../tests/fixtures/managed-bot-worker.mjs"), env: { ...process.env, CODEX_EXECUTABLE: process.execPath } });
  const local = fixture.hubs[1]!;
  const errors: string[] = []; page.on("pageerror", error => errors.push(error.message));
  const openForm = async () => {
    if (width > 760) return clickAppAction(page, "新建 Bot");
    const list = page.getByRole("button", { name: "打开会话列表", exact: true }).filter({ visible: true });
    if (await list.count()) await list.click();
    await page.getByRole("button", { name: "新建", exact: true }).filter({ visible: true }).click();
    await page.getByRole("menuitem", { name: /^新建 Bot/ }).click();
  };
  try {
    await page.goto(fixture.origin + "__novice");
    await page.getByRole("button", { name: "将这台电脑设为主机", exact: true }).click();
    await waitForClientOnline(page);
    await page.setViewportSize({ width, height: 816 });
    await openForm();
    const form = page.getByRole("dialog", { name: "新建 Bot", exact: true });
    await expect(form.locator(".creation-host-rail")).toHaveCount(0);
    await expect(form.locator(".runtime-host-label")).toBeVisible();
    const name = form.getByLabel("Bot 名称", { exact: true });
    await name.fill("研究助手");
    await newBotEngine(form).selectOption("codex");
    await expect(form.locator(".new-bot-footer button")).toHaveText([/创建并开始对话/]);
    await expect(form.locator(".new-bot-footer button")).toBeEnabled();
    expect(await form.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
    await page.screenshot({ path: info.outputPath("first-bot.png"), animations: "disabled" });
    // The wide form scrolls under its title, so both stay on screen at the button.
    await form.locator(".new-bot-footer").scrollIntoViewIfNeeded();
    if (width > 760) for (const item of [form.getByRole("heading", { name: "新建 Bot", exact: true }), form.locator(".new-bot-footer button")]) await expect(item).toBeInViewport({ ratio: 1 });
    if (width > 760) {
      // The engine menu closes once its button has scrolled under the title.
      const trigger = form.locator(".new-bot-engine-trigger"), menu = form.getByRole("menu", { name: "引擎", exact: true });
      await page.setViewportSize({ width, height: 420 });
      await trigger.click();
      await expect(menu).toBeVisible();
      await form.locator("form").evaluate(node => { node.scrollTop = node.scrollHeight; });
      await expect(menu).toBeHidden();
      await page.setViewportSize({ width, height: 816 });
    }
    await name.press("Enter");
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(page.getByRole("heading", { name: "与 研究助手 的新对话", exact: true })).toBeVisible();
    if (width > 760) await expect(page.getByRole("textbox", { name: "消息", exact: true })).toBeFocused();
    const bots = await local.store.bots("owner");
    expect(bots.map(bot => bot.name)).toEqual(["研究助手"]);
    expect((await local.store.conversations("owner")).map(item => item.botIds)).toEqual([[bots[0]!.id]]);

    // Later Bots keep Create Bot as the default and gain the chat beside it.
    await openForm();
    await expect(form.locator(".creation-host-rail")).toHaveCount(0);
    await name.fill("代码助手");
    await newBotEngine(form).selectOption("codex");
    await expect(form.locator(".new-bot-footer button")).toHaveText([/创建并对话/, /创建 Bot/]);
    await expect(form.locator(".new-bot-footer button").last()).toBeEnabled();
    await form.locator(".new-bot-footer").scrollIntoViewIfNeeded();
    await page.screenshot({ path: info.outputPath("second-bot.png"), animations: "disabled" });
    await name.press("Enter");
    await expect(form.getByText("代码助手 已创建", { exact: true })).toBeVisible();
    expect(await local.store.conversations("owner")).toHaveLength(1);
    await form.getByRole("button", { name: "关闭新建对话", exact: true }).click();

    await openForm();
    await name.fill("写作助手");
    await newBotEngine(form).selectOption("codex");
    await form.getByRole("button", { name: "创建并对话", exact: true }).click();
    await expect(page.getByRole("heading", { name: "与 写作助手 的新对话", exact: true })).toBeVisible();
    expect(await local.store.conversations("owner")).toHaveLength(2);
    expect(errors).toEqual([]);
  } finally { await page.close(); await fixture.close(); }
});
