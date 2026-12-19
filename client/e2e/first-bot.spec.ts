import { expect, test, type Page } from "@playwright/test";
import path from "node:path";
import { clickAppAction } from "./fixtures/desktop-actions.js";
import { passCliCheck } from "./fixtures/first-run.js";
import { waitForClientOnline } from "./fixtures/mobile.js";
import { newBotEngine } from "./fixtures/new-bot-engine.js";
import { noviceNetworkFixture } from "./fixtures/novice-network.js";

test.use({ serviceWorkers: "block" });

const openForm = async (page: Page, width: number) => {
  if (width > 760) return clickAppAction(page, "新建 Bot");
  const list = page.getByRole("button", { name: "打开会话列表", exact: true }).filter({ visible: true });
  if (await list.count()) await list.click();
  await page.getByRole("button", { name: "新建", exact: true }).filter({ visible: true }).click();
  await page.getByRole("menuitem", { name: /^新建 Bot/ }).click();
};
const startHost = async (page: Page, width: number) => {
  const fixture = await noviceNetworkFixture({ entrypoint: path.resolve("../tests/fixtures/managed-bot-worker.mjs"), env: { ...process.env, CODEX_EXECUTABLE: process.execPath } });
  await page.setViewportSize({ width, height: 816 });
  await page.goto(fixture.origin + "__novice");
  await page.getByRole("button", { name: "将这台电脑设为主机", exact: true }).click();
  await waitForClientOnline(page);
  await passCliCheck(page);
  return fixture;
};
const firstCard = (page: Page) => page.getByRole("dialog", { name: "创建你的第一个 Bot", exact: true });

// 700 px is a dragged desktop window: it uses the workspace's own New Bot entry.
for (const width of [1240, 700]) test(`the first local Bot opens its chat from a short card (${width}px)`, async ({ page }, info) => {
  test.setTimeout(120_000);
  const errors: string[] = []; page.on("pageerror", error => errors.push(error.message));
  const fixture = await startHost(page, width), local = fixture.hubs[1]!;
  try {
    // A fresh host with no Bot opens the card by itself.
    const card = firstCard(page), form = page.getByRole("dialog", { name: "新建 Bot", exact: true });
    await expect(card.locator(".creation-host-rail, .runtime-host-label")).toHaveCount(0);
    const cardName = card.getByLabel("Bot 名称", { exact: true }), name = form.getByLabel("Bot 名称", { exact: true });
    await expect(cardName).toBeFocused();
    await expect(cardName).toHaveValue("");
    // Permissions are never folded away; only these four wait in the full form.
    await expect(card.getByRole("combobox", { name: "权限与批准", exact: true })).toHaveValue("bypass", { timeout: 20_000 }); // after the model catalog
    await expect(card.getByRole("combobox", { name: "推理强度（effort）", exact: true })).toBeVisible();
    await expect(card.locator(".new-bot-directory, .new-bot-role, .new-bot-engine-settings, .bot-fields > details")).toHaveCount(0);
    await cardName.fill("研究助手");
    await newBotEngine(card).selectOption("codex");
    await expect(card.locator(".creation-intro > img")).toHaveAttribute("src", /pastel-phoenix/);
    await expect.poll(() => card.locator(".creation-intro > img").evaluate(node => (node as HTMLImageElement).naturalWidth)).toBe(256);
    await expect(card.locator(".new-bot-cli")).toHaveText("已检测到 Codex。第一次对话前，请先在终端里登录。");
    await expect(card.locator(".permission-select > p")).toHaveText(["跳过工具权限确认，并允许工作区以外的访问。想更严格可在上面改。"]);
    // Both widths draw the coloured engine marks.
    await expect(card.locator(".new-bot-engine-trigger [data-model-brand]")).toBeVisible();
    await expect(card.locator(".new-bot-footer .primary")).toHaveText([/创建并开始对话/]);
    await expect(card.locator(".new-bot-footer .primary")).toBeEnabled();
    await expect(card.locator(".new-bot-footer .primary")).toBeInViewport({ ratio: 1 });
    expect(await card.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
    await page.screenshot({ path: info.outputPath("first-bot.png"), animations: "disabled" });
    // The engine menu already says what is missing; the card does not repeat it.
    await expect(card.locator(".new-bot-unavailable")).toHaveCount(0);
    if (width > 760) {
      // The window of a small laptop screen, then one lower than the card itself.
      for (const height of [624, 440]) {
        await page.setViewportSize({ width: 1120, height });
        await card.locator("form").evaluate(node => { node.scrollTop = 0; });
        await expect(card.locator(".new-bot-footer .primary")).toBeInViewport({ ratio: 1 });
        await page.screenshot({ path: info.outputPath(`first-bot-${height}.png`), animations: "disabled" });
        await card.locator("form").evaluate(node => { node.scrollTop = node.scrollHeight; });
        const [permissions, footer] = await Promise.all([card.getByRole("combobox", { name: "权限与批准", exact: true }).boundingBox(), card.locator(".new-bot-footer").boundingBox()]);
        expect(permissions!.y + permissions!.height, `permissions stay reachable at ${height}px`).toBeLessThanOrEqual(footer!.y);
      }
      // Longer labels keep the link and the button on one row.
      for (const locale of ["en", "ja", "zh"]) {
        await page.setViewportSize({ width: 1120, height: 624 });
        await page.evaluate(async value => { const module = "/src/i18n.ts"; (await import(module)).setLocale(value); }, locale);
        const submit = page.locator(".first-bot-card .new-bot-footer .primary");
        const [link, button] = await Promise.all([page.locator(".first-bot-card .first-bot-full").boundingBox(), submit.boundingBox()]);
        expect(link!.x + link!.width, `${locale} actions`).toBeLessThanOrEqual(button!.x);
        await expect(submit).toBeInViewport({ ratio: 1 });
        expect((await page.locator(".first-bot-card .permission-select > p").boundingBox())!.height, `${locale} permission note on one line`).toBeLessThan(24);
        await page.screenshot({ path: info.outputPath(`first-bot-${locale}.png`), animations: "disabled" });
      }
      await page.setViewportSize({ width, height: 816 });
    }
    await cardName.press("Enter");
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(page.getByRole("heading", { name: "与 研究助手 的新对话", exact: true })).toBeVisible();
    if (width > 760) await expect(page.getByRole("textbox", { name: "消息", exact: true })).toBeFocused();
    const bots = await local.store.bots("owner");
    expect(bots.map(bot => bot.name)).toEqual(["研究助手"]);
    expect((await local.store.conversations("owner")).map(item => item.botIds)).toEqual([[bots[0]!.id]]);

    // Later Bots get the full form, keep Create Bot as the default and gain the chat beside it.
    await openForm(page, width);
    await expect(form.locator(".creation-host-rail")).toHaveCount(0);
    await expect(form.locator(".runtime-host-label")).toBeVisible();
    await expect(form.locator(".new-bot-directory")).toBeVisible();
    await name.fill("代码助手");
    await newBotEngine(form).selectOption("codex");
    await expect(form.locator(".new-bot-footer button")).toHaveText([/创建并对话/, /创建 Bot/]);
    await expect(form.locator(".new-bot-footer button").last()).toBeEnabled();
    await form.locator(".new-bot-footer").scrollIntoViewIfNeeded();
    await page.screenshot({ path: info.outputPath("second-bot.png"), animations: "disabled" });
    if (width > 760) {
      // The wide form scrolls under its title, so both stay on screen at the button.
      for (const item of [form.getByRole("heading", { name: "新建 Bot", exact: true }), form.locator(".new-bot-submit")]) await expect(item).toBeInViewport({ ratio: 1 });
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
    await expect(form.getByText("代码助手 已创建", { exact: true })).toBeVisible();
    expect(await local.store.conversations("owner")).toHaveLength(1);
    await form.getByRole("button", { name: "关闭新建对话", exact: true }).click();

    await openForm(page, width);
    await name.fill("写作助手");
    await newBotEngine(form).selectOption("codex");
    await form.getByRole("button", { name: "创建并对话", exact: true }).click();
    await expect(page.getByRole("heading", { name: "与 写作助手 的新对话", exact: true })).toBeVisible();
    expect(await local.store.conversations("owner")).toHaveLength(2);
    expect(errors).toEqual([]);
  } finally { await page.close(); await fixture.close(); }
});

test("the short card grows into the full form without losing the draft", async ({ page }, info) => {
  test.setTimeout(120_000);
  const fixture = await startHost(page, 1240), local = fixture.hubs[1]!;
  try {
    const card = firstCard(page), form = page.getByRole("dialog", { name: "新建 Bot", exact: true });
    await card.getByLabel("Bot 名称", { exact: true }).fill("研究助手");
    await newBotEngine(card).selectOption("codex");
    await card.getByRole("combobox", { name: "权限与批准", exact: true }).selectOption("normal");
    for (const theme of ["dark", "light"]) {
      await page.evaluate(value => { document.documentElement.dataset.theme = value; }, theme);
      await page.screenshot({ path: info.outputPath(`card-${theme}.png`), animations: "disabled" });
    }
    await card.getByRole("button", { name: /^切换到完整设置/ }).click();
    await expect(form.getByLabel("Bot 名称", { exact: true })).toHaveValue("研究助手");
    await newBotEngine(form).expectValue("codex");
    await expect(form.getByRole("combobox", { name: "权限与批准", exact: true })).toHaveValue("normal");
    await expect(form.locator(".new-bot-directory")).toBeVisible();
    await expect(form.locator(".new-bot-engine-settings")).toBeVisible();
    await expect(form.getByRole("checkbox", { name: "作为幕僚长", exact: true })).toBeVisible();
    await expect(form.getByRole("button", { name: /^切换到完整设置/ })).toHaveCount(0);
    await form.getByRole("button", { name: "创建并开始对话", exact: true }).click();
    await expect(page.getByRole("heading", { name: "与 研究助手 的新对话", exact: true })).toBeVisible();
    expect(await local.store.conversations("owner")).toHaveLength(1);
  } finally { await page.close(); await fixture.close(); }
});

for (const width of [1240, 700]) test(`closing the first-Bot card leaves the start page and never reopens it (${width}px)`, async ({ page }) => {
  test.setTimeout(120_000);
  const fixture = await startHost(page, width);
  try {
    const card = firstCard(page);
    await expect(card).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.getByRole("dialog")).toHaveCount(0);
    if (width > 760) await expect(page.locator(".welcome-actions")).toBeVisible();
    await page.reload();
    await waitForClientOnline(page);
    await expect(page.locator(".startup-updating, .loading-screen")).toHaveCount(0);
    // The manual entry still leads to the same card.
    await expect(card).toHaveCount(0);
    await openForm(page, width);
    await expect(card).toBeVisible();
  } finally { await page.close(); await fixture.close(); }
});
