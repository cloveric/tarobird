import { preparePairing } from "./fixtures/pairing-invite.js";
import { test, expect, type Locator, type Page } from "@playwright/test";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { HubServer } from "../../src/hub/server.js";
import { messageAction } from "./fixtures/message-actions.js";
import { showDisconnectedBots, selectConversation, waitForClientOnline } from "./fixtures/mobile.js";

test.use({ serviceWorkers: "block" });

/** The text of each painted line, top to bottom, read from glyph positions:
 * what a person sees, whatever markup produced it. */
const paintedLines = (target: Locator) => target.evaluate(element => {
  const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT), rows: { middle: number; text: string }[] = [];
  while (walker.nextNode()) {
    const node = walker.currentNode as Text;
    for (let index = 0; index < node.length; index++) {
      if (!node.data[index]!.trim()) continue;
      const range = document.createRange(); range.setStart(node, index); range.setEnd(node, index + 1);
      const box = range.getBoundingClientRect(), middle = box.top + box.height / 2;
      // Inline code and emphasis use other font sizes on the same line; a new
      // line is at least a line height further down.
      const row = rows.find(candidate => Math.abs(candidate.middle - middle) < 8);
      if (row) row.text += node.data[index]; else rows.push({ middle, text: node.data[index]! });
    }
  }
  return rows.sort((a, b) => a.middle - b.middle).map(row => row.text);
});

async function fixture(page: Page) {
  const root = await mkdtemp(path.join(os.tmpdir(), "message-line-breaks-"));
  const hub = await HubServer.start({ stateDir: root, clientDir: path.resolve("dist") });
  await hub.store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('alpha','换行自测','fixture')");
  const chat = await hub.store.createConversation("owner", ["alpha"], "排版测试", "chat");
  const other = await hub.store.createConversation("owner", ["alpha"], "另一对话", "other");
  await page.goto(hub.url); await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
  await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
  await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" }); await showDisconnectedBots(page);
  await waitForClientOnline(page); await selectConversation(page, chat.title);
  const input = page.getByRole("textbox", { name: "消息", exact: true });
  const sent = async () => (await hub.store.snapshot("owner", chat.id)).messages.filter(message => message.authorType === "user");
  /** Sends what is in the composer and returns the stored message with its bubble. */
  const send = async () => {
    const before = (await sent()).length;
    await input.press("Enter");
    await expect.poll(async () => (await sent()).length).toBe(before + 1);
    const message = (await sent()).at(-1)!;
    const row = page.locator(`[data-message-id="${message.id}"]`);
    const body = row.locator(".message-blocks > .markdown");
    await expect(body.locator(".markdown-chunk")).not.toHaveCount(0);
    return { message, row, body };
  };
  return { hub, chat, other, input, send, close: async () => { await page.close(); await hub.close(); await rm(root, { recursive: true, force: true }); } };
}

test("a line started with Shift+Enter stays on its own line after sending", async ({ page }) => {
  const f = await fixture(page);
  try {
    await f.input.fill("第一行"); await f.input.press("Shift+Enter"); await f.input.pressSequentially("第二行");
    expect(await f.input.inputValue()).toBe("第一行\n第二行");
    const single = await f.send();
    // The Host keeps exactly what was typed; only its display changed.
    expect(single.message.blocks).toEqual([{ type: "text", text: "第一行\n第二行" }]);
    expect(await paintedLines(single.body)).toEqual(["第一行", "第二行"]);
    await expect(single.body.locator("p")).toHaveCount(1);

    await f.input.fill("Alpha"); await f.input.press("Shift+Enter"); await f.input.press("Shift+Enter"); await f.input.pressSequentially("Beta");
    const paragraphs = await f.send();
    expect(paragraphs.message.blocks).toEqual([{ type: "text", text: "Alpha\n\nBeta" }]);
    // An empty line is still a paragraph boundary, not two breaks.
    await expect(paragraphs.body.locator("p")).toHaveCount(2);
    await expect(paragraphs.body.locator("br")).toHaveCount(0);
    expect(await paintedLines(paragraphs.body)).toEqual(["Alpha", "Beta"]);

    await f.input.fill("**加粗一"); await f.input.press("Shift+Enter"); await f.input.pressSequentially("加粗二** 和 `代码`");
    const rich = await f.send();
    // One emphasis spanning both lines: the formatting is not cut at the break.
    await expect(rich.body.locator("strong")).toHaveCount(1);
    expect(await paintedLines(rich.body.locator("strong"))).toEqual(["加粗一", "加粗二"]);
    await expect(rich.body.locator("code")).toHaveText("代码");
    expect(await paintedLines(rich.body)).toEqual(["加粗一", "加粗二和代码"]);

    // A remounted bubble reuses its finished parse: same lines, no flash of the other reading.
    await selectConversation(page, f.other.title); await selectConversation(page, f.chat.title);
    expect(await paintedLines(single.body)).toEqual(["第一行", "第二行"]);
    await page.reload(); await waitForClientOnline(page); await selectConversation(page, f.chat.title);
    await expect(single.body.locator("br")).toHaveCount(1);
    expect(await paintedLines(single.body)).toEqual(["第一行", "第二行"]);
    expect(await paintedLines(rich.body)).toEqual(["加粗一", "加粗二和代码"]);
  } finally { await f.close(); }
});

test("lists, code and Bot replies keep their layout", async ({ page }) => {
  const f = await fixture(page);
  try {
    await f.input.fill("清单：\n- 一\n- 二\n\n```\nx = 1\ny = 2\n```\n> 引用一\n> 引用二");
    const sent = await f.send();
    await expect(sent.body.locator("ul > li")).toHaveText(["一", "二"]);
    expect(await sent.body.locator("pre code").evaluate(code => code.textContent)).toBe("x = 1\ny = 2\n");
    await expect(sent.body.locator("pre br")).toHaveCount(0);
    await expect(sent.body.locator("li br")).toHaveCount(0);
    expect(await paintedLines(sent.body.locator("blockquote"))).toEqual(["引用一", "引用二"]);
    const list = await sent.body.locator("ul").evaluate(element => [...element.children].map(item => Math.round(item.getBoundingClientRect().height)));
    expect(list[0]).toBe(list[1]);

    // The same text from a Bot goes through its reply typography, untouched by the typed-text reading.
    const reply = await f.hub.store.publishBotMessage("alpha", { conversationId: f.chat.id, blocks: [{ type: "text", text: "回复一\n回复二\n\n- 甲\n续行\n- 乙\n\n```\nx = 1\ny = 2\n```" }] });
    const bot = page.locator(`[data-message-id="${reply.id}"] .markdown`);
    await expect(bot.locator(".markdown-chunk")).not.toHaveCount(0);
    await expect(bot.locator("br")).toHaveCount(0);
    await expect(bot.locator("p").first()).toHaveCSS("white-space", "pre-line");
    expect(await bot.locator("p").first().evaluate(element => element.textContent)).toBe("回复一\n回复二");
    expect(await bot.locator("li").first().evaluate(element => element.textContent)).toBe("甲\n续行");
    expect(await bot.locator("pre code").evaluate(code => code.textContent)).toBe("x = 1\ny = 2\n");
  } finally { await f.close(); }
});

test("a quoted message of one's own keeps its lines in the preview", async ({ page }) => {
  const f = await fixture(page);
  try {
    await f.input.fill("原话一"); await f.input.press("Shift+Enter"); await f.input.pressSequentially("原话二");
    const original = await f.send();
    await messageAction(page, original.row, "引用回复");
    await f.input.fill("回应");
    const reply = await f.send();
    expect(reply.message.replyTo).toBe(original.message.id);
    const preview = reply.row.locator(".quoted-message .rich-preview-content");
    await expect(preview.locator(".markdown-chunk")).not.toHaveCount(0);
    expect(await paintedLines(preview)).toEqual(["原话一", "原话二"]);
  } finally { await f.close(); }
});
