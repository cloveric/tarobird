import { expect, test, type Page } from "@playwright/test";
import path from "node:path";
import { colorPalettes, monoAccents } from "../src/palettes.js";
import { clickAppAction } from "./fixtures/desktop-actions.js";
import { passCliCheck } from "./fixtures/first-run.js";
import { waitForClientOnline } from "./fixtures/mobile.js";
import { newBotEngine } from "./fixtures/new-bot-engine.js";
import { noviceNetworkFixture } from "./fixtures/novice-network.js";

test.use({ serviceWorkers: "block", viewport: { width: 1240, height: 816 } });

const composer = (page: Page) => page.getByRole("textbox", { name: "消息", exact: true });
const cards = (page: Page) => page.getByRole("region", { name: "推荐顺手开启", exact: true });

async function withFirstChat(page: Page, run: (local: Awaited<ReturnType<typeof noviceNetworkFixture>>["hubs"][number]) => Promise<void>) {
  const fixture = await noviceNetworkFixture({ entrypoint: path.resolve("../tests/fixtures/managed-bot-worker.mjs"), env: { ...process.env, CODEX_EXECUTABLE: process.execPath } });
  const errors: string[] = []; page.on("pageerror", error => errors.push(error.message));
  try {
    await page.goto(fixture.origin + "__novice");
    await page.getByRole("button", { name: "将这台电脑设为主机", exact: true }).click();
    await waitForClientOnline(page);
    await passCliCheck(page);
    const form = page.getByRole("dialog", { name: "创建你的第一个 Bot", exact: true });
    await form.getByLabel("Bot 名称", { exact: true }).fill("研究助手");
    await newBotEngine(form).selectOption("codex");
    await form.getByRole("button", { name: "创建并开始对话", exact: true }).click();
    await expect(page.getByRole("heading", { name: "与 研究助手 的新对话", exact: true })).toBeVisible();
    await run(fixture.hubs[1]!);
    expect(errors).toEqual([]);
  } finally { await page.close(); await fixture.close(); }
}

test("the first chat offers voice and search once, through their existing entries", async ({ page }, info) => {
  test.setTimeout(120_000);
  const asrReads: string[] = []; page.on("request", request => { if (request.url().includes("/api/integrations/asr")) asrReads.push(request.url()); });
  await withFirstChat(page, async local => {
    await expect(cards(page)).toBeVisible();
    await expect(page.getByRole("button", { name: "附加文件", exact: true }).first()).toBeVisible();
    await expect(composer(page)).toBeFocused();
    expect(await page.locator(".direct-empty-actions .first-chat-setup, .first-chat-setup .direct-empty-actions").count()).toBe(0);
    // Showing the card must not start the voice service's status polling.
    expect(asrReads).toEqual([]);
    await page.screenshot({ path: info.outputPath("first-chat.png"), animations: "disabled" });

    await cards(page).getByRole("button", { name: "前往部署", exact: true }).click();
    await expect(page.locator('[data-section="voice"]')).toHaveAttribute("aria-current", "page");
    await expect(page.locator(".local-asr-setup")).toBeVisible();
    await page.getByRole("button", { name: "关闭设置", exact: true }).click();

    await cards(page).getByRole("button", { name: "更多能力（通义听悟 · Skills 与 MCP）", exact: true }).click();
    await expect(page.locator(".capabilities-panel")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.locator(".capabilities-panel")).toHaveCount(0);

    await cards(page).getByRole("button", { name: "配置搜索", exact: true }).click();
    const preview = page.getByRole("textbox", { name: "配置消息", exact: true });
    await expect(preview).toHaveValue(/Tavily \+ Brave/);
    await expect(preview).not.toHaveValue(/Qwen3-ASR/);
    const draft = await preview.inputValue();
    expect(await local.store.conversations("owner")).toHaveLength(1);
    await page.getByRole("button", { name: "打开配置对话", exact: true }).click();
    await expect(page.getByRole("heading", { name: "能力设置 · 研究助手", exact: true })).toBeVisible();
    await expect(composer(page)).toHaveValue(draft);
    // The setup chat is an ordinary one: nothing was sent and it offers nothing.
    await expect(cards(page)).toHaveCount(0);
    const chats = await local.store.conversations("owner"); expect(chats).toHaveLength(2);
    for (const chat of chats) expect((await local.store.snapshot("owner", chat.id)).messages).toHaveLength(0);

    // Back in the first chat the cards remain until its first message.
    await page.getByRole("button", { name: /^与 研究助手 的新对话/ }).filter({ visible: true }).first().click();
    await expect(cards(page)).toBeVisible();
    await page.reload(); await waitForClientOnline(page);
    await expect(cards(page)).toBeVisible();
    await composer(page).fill("先看看这个项目");
    await page.getByRole("button", { name: "发送消息", exact: true }).click();
    await expect(cards(page)).toHaveCount(0);
    await expect.poll(() => page.evaluate(() => localStorage.getItem("tarobird:first-chat:v1"))).toBeNull();
  });
});

test("dismissing the cards is final and later Bots never bring them back", async ({ page }) => {
  test.setTimeout(120_000);
  await withFirstChat(page, async () => {
    await cards(page).getByRole("button", { name: "收起", exact: true }).click();
    await expect(cards(page)).toHaveCount(0);
    await expect(page.getByRole("heading", { name: "和 研究助手 开始这段对话", exact: true })).toBeVisible();
    await page.reload(); await waitForClientOnline(page);
    await expect(page.getByRole("heading", { name: "和 研究助手 开始这段对话", exact: true })).toBeVisible();
    await expect(cards(page)).toHaveCount(0);
    await clickAppAction(page, "新建 Bot");
    const form = page.getByRole("dialog", { name: "新建 Bot", exact: true });
    await form.getByLabel("Bot 名称", { exact: true }).fill("代码助手");
    await newBotEngine(form).selectOption("codex");
    await form.getByRole("button", { name: "创建并对话", exact: true }).click();
    await expect(page.getByRole("heading", { name: "和 代码助手 开始这段对话", exact: true })).toBeVisible();
    await expect(cards(page)).toHaveCount(0);
  });
});

test("card buttons keep the palette's primary fill in every accent and theme", async ({ page }, info) => {
  test.setTimeout(120_000);
  await withFirstChat(page, async () => {
    await page.addStyleTag({ content: "*{transition:none!important}" });
    const button = cards(page).getByRole("button", { name: "配置搜索", exact: true });
    const paint = () => button.evaluate(node => {
      const style = getComputedStyle(node), probe = document.createElement("i");
      const resolve = (value: string) => { probe.style.color = value; node.append(probe); const colour = getComputedStyle(probe).color; probe.remove(); return colour; };
      return { fill: style.backgroundColor, ink: style.color, primary: resolve("var(--primary-bg)"), on: resolve("var(--on-primary)") };
    });
    const set = (values: Record<string, string>) => page.evaluate(next => { Object.assign(document.documentElement.dataset, next); }, values);
    for (const scheme of ["light", "dark"] as const) for (const theme of ["light", "dark", "system"]) {
      await page.emulateMedia({ colorScheme: scheme });
      for (const accent of ["none", ...monoAccents.map(item => typeof item === "string" ? item : (item as { id: string }).id)]) {
        await set({ palette: "mono", monoAccent: accent, theme });
        expect(await paint(), `mono/${accent}/${theme}/${scheme}`).toMatchObject({ fill: "rgb(231, 226, 220)", ink: "rgb(23, 23, 23)" });
      }
      for (const palette of colorPalettes.map(item => typeof item === "string" ? item : (item as { id: string }).id).filter(id => id !== "mono")) {
        await set({ palette, theme });
        const { fill, ink, primary, on } = await paint();
        expect({ fill, ink }, `${palette}/${theme}/${scheme}`).toEqual({ fill: primary, ink: on });
        expect(fill, `${palette}/${theme}/${scheme}`).not.toBe("rgb(17, 17, 17)");
      }
    }
    await page.emulateMedia({ colorScheme: "dark" });
    await set({ palette: "mono", monoAccent: "warm-gray", theme: "dark" });
    await page.screenshot({ path: info.outputPath("first-chat-dark.png"), animations: "disabled" });
    await set({ theme: "light" });
    await page.setViewportSize({ width: 640, height: 816 });
    await expect(cards(page)).toBeVisible();
    expect(await cards(page).evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
    await page.screenshot({ path: info.outputPath("first-chat-narrow.png"), animations: "disabled" });
  });
});
