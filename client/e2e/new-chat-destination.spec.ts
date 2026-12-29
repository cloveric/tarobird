import { expect, test, type Page } from "@playwright/test";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { HubServer } from "../../src/hub/server.js";
import type { SharedItem, ShareDelivery } from "../src/share-controller.js";
import { clickAppAction } from "./fixtures/desktop-actions.js";
import { messageAction } from "./fixtures/message-actions.js";
import { mobileHome, openMobileHome, openMobilePage, waitForClientOnline } from "./fixtures/mobile.js";
import { preparePairing } from "./fixtures/pairing-invite.js";

test.use({ serviceWorkers: "block" });
const workspace = (page: Page) => page.locator(".host-workspace:not([hidden])");

async function pair(page: Page, hub: HubServer, name: string, add: boolean, phone: boolean) {
  await hub.profile.update({ name, revision: (await hub.profile.read()).revision });
  if (!add) await page.goto(hub.url);
  else if (phone) {
    await mobileHome(page).getByRole("button", { name: "我的", exact: true }).click();
    await mobileHome(page).getByRole("button", { name: "设备与网络", exact: true }).click();
    await page.getByRole("button", { name: "连接另一台电脑", exact: true }).click();
  } else await clickAppAction(page, "连接另一台主机", workspace(page).getByRole("button", { name: "连接另一台主机", exact: true }));
  await page.getByLabel("主机名称", { exact: true }).fill(name);
  await page.getByLabel("Hub 地址", { exact: true }).fill(hub.url);
  await preparePairing(page, hub);
  await page.getByRole("button", { name: "配对此设备", exact: true }).click();
  await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
  await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" });
  if (phone) await openMobilePage(page, "chats"); else await waitForClientOnline(page);
}
async function openChat(page: Page, title: string, phone: boolean) {
  if (phone) {
    await openMobileHome(page); await openMobilePage(page, "chats");
    await mobileHome(page).locator(".mh-row").filter({ has: page.getByText(title, { exact: true }) }).click();
  } else await workspace(page).locator(".conversation-row").filter({ has: page.getByText(title, { exact: true }) }).click();
  await expect(workspace(page).getByRole("heading", { name: title, exact: true, level: 1 })).toBeVisible();
}
async function hubs() {
  const root = await mkdtemp(path.join(os.tmpdir(), "new-chat-"));
  const first = await HubServer.start({ stateDir: path.join(root, "first"), clientDir: path.resolve("dist") });
  const second = await HubServer.start({ stateDir: path.join(root, "second"), origins: [first.url] });
  await first.store.db.run("INSERT INTO bots(id,name,secret_hash,online) VALUES('alpha','研究助手','fixture',1),('beta','写作助手','fixture',1)");
  await second.store.db.run("INSERT INTO bots(id,name,secret_hash,online) VALUES('gamma','剪辑助手','fixture',1)");
  return { first, second, stop: async () => { await second.close(); await first.close(); await rm(root, { recursive: true, force: true }); } };
}
const chats = (hub: HubServer) => hub.store.db.all<{ id: string; title: string; title_pending: number }>("SELECT id,title,title_pending FROM conversations ORDER BY created_at,rowid");

for (const width of [1360, 390]) test(`forwarding to a Bot starts one new conversation, here or on another Host (${width}px)`, async ({ browser }) => {
  test.setTimeout(90_000);
  const phone = width <= 760, { first, second, stop } = await hubs();
  const context = await browser.newContext({ viewport: { width, height: 844 }, locale: "zh-CN", ...(phone ? { isMobile: true, hasTouch: true } : {}) }), page = await context.newPage();
  try {
    const source = await first.store.createConversation("owner", ["alpha"], "项目进展", "source");
    const message = await first.store.publishBotMessage("alpha", { conversationId: source.id, blocks: [{ type: "text", text: "## **首页改版**的三个要点\n\n1. 首屏只留一张图" }] });
    await pair(page, first, "Studio", false, phone); await pair(page, second, "Laptop", true, phone);
    const dialog = page.getByRole("dialog", { name: "转发消息", exact: true }), confirm = dialog.getByRole("button", { name: "确认转发", exact: true });
    const bot = (name: string) => dialog.getByRole("button", { name: `新对话 · ${name}`, exact: true });
    const openDialog = async () => { await openChat(page, source.title, phone); await messageAction(page, workspace(page).locator(`[data-message-id="${message.id}"]`), "转发消息"); await expect(dialog).toBeVisible(); };

    await openDialog();
    // The Bot used last comes first; search also filters the row.
    await expect(dialog.locator(".new-chat-bot > span:not(.profile-avatar)")).toHaveText(["研究助手", "写作助手", "剪辑助手"]);
    await dialog.getByRole("textbox", { name: "搜索转发目标", exact: true }).fill("写作");
    await expect(dialog.locator(".new-chat-bot")).toHaveCount(1);
    await bot("写作助手 · Studio").click();
    await expect(dialog.locator(".forward-destination")).toContainText("发送到：新对话 · 写作助手");
    await expect(dialog.getByRole("checkbox", { name: "让 Bot 回复这条转发", exact: true })).toBeChecked();
    expect(await dialog.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
    // Choosing a Bot creates nothing, and neither does closing the dialog.
    await dialog.getByRole("button", { name: "关闭转发", exact: true }).click(); await expect(dialog).toHaveCount(0);
    expect(await chats(first)).toHaveLength(1);

    await openDialog(); await bot("写作助手 · Studio").click(); await confirm.click(); await expect(dialog).toHaveCount(0);
    await expect.poll(async () => (await chats(first)).length).toBe(2);
    const local = (await chats(first))[1]!;
    expect(local).toMatchObject({ title: "首页改版的三个要点", title_pending: 0 });
    await expect(workspace(page).getByRole("heading", { name: local.title, exact: true, level: 1 })).toBeVisible();
    await expect.poll(async () => (await first.store.snapshot("owner", local.id)).messages.map(m => [m.forwardedFrom?.messageId, m.mentions])).toEqual([[message.id, ["beta"]]]);

    // The Host creates the conversation but its reply is lost: confirming again
    // continues in that conversation.
    await openDialog(); await bot("剪辑助手 · Laptop").click();
    await expect(dialog.locator(".forward-destination")).toContainText("发送到：新对话 · 剪辑助手 · Laptop");
    let lost = 0;
    await page.route(`${new URL(second.url).origin}/api/conversations`, async route => {
      if (route.request().method() !== "POST" || lost++) return route.continue();
      await route.fetch(); await route.abort("connectionreset");
    });
    await confirm.click(); await expect(dialog.getByRole("alert")).toContainText("重试会继续同一次创建");
    await confirm.click(); await expect(dialog).toHaveCount(0);
    expect(lost).toBe(2);
    const remote = await chats(second); expect(remote).toHaveLength(1);
    expect(remote[0]).toMatchObject({ title: "首页改版的三个要点", title_pending: 0 });
    await expect.poll(async () => (await second.store.snapshot("owner", remote[0]!.id)).messages.map(m => [m.forwardedFrom?.crossHost, m.mentions])).toEqual([[true, ["gamma"]]]);
    await expect(workspace(page).getByRole("heading", { name: remote[0]!.title, exact: true, level: 1 })).toBeVisible();
    expect(await chats(first)).toHaveLength(2);
  } finally { await context.close(); await stop(); }
});

test("a phone share starts a new conversation with the chosen Bot of another Host", async ({ browser }) => {
  const { first, second, stop } = await hubs();
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, locale: "zh-CN" }), page = await context.newPage();
  try {
    await page.addInitScript(() => {
      const payload = "notes";
      let item: SharedItem | undefined = { id: "884b9026-9029-4a6b-ad36-cd40b6f9a241", createdAt: Date.now(), text: "帮我总结这份分镜的重点。先不要修改", files: [{ name: "video-notes.txt", type: "text/plain", size: payload.length }] };
      Object.assign(window, { Capacitor: {
        PluginHeaders: [{ name: "TaroCubShareInbox", methods: ["list", "prepare", "readChunk", "remove", "setMaxFileBytes", "pushTokenSnapshot"].map(name => ({ name, rtype: "promise" })) }],
        nativePromise: async (_plugin: string, method: string, params: { delivery: ShareDelivery; offset: number; length: number }) => {
          if (method === "list") return { items: item ? [structuredClone(item)] : [] };
          if (method === "prepare" && item) { item.delivery ??= structuredClone(params.delivery); return structuredClone(item); }
          if (method === "readChunk") return { data: btoa(payload.slice(params.offset, params.offset + params.length)) };
          if (method === "remove") item = undefined;
          return {};
        },
      } });
    });
    await pair(page, first, "Studio", false, true); await pair(page, second, "Laptop", true, true);
    await page.evaluate(() => { Object.assign(window, { androidBridge: {} }); document.documentElement.dataset.platform = "android"; });
    await openMobilePage(page, "bots");
    await page.getByRole("button", { name: "待发送分享 (1)", exact: true }).click();
    const target = page.getByLabel("分享目标会话"); await target.click();
    // No conversation exists on either Host yet; the Bots are still there to pick.
    await expect(page.locator(".share-option")).toHaveCount(0);
    await page.getByRole("button", { name: "新对话 · 剪辑助手 · Laptop", exact: true }).click();
    await expect(target).toContainText("新对话 · 剪辑助手"); await expect(target.locator('[data-avatar="bot:gamma"]')).toBeVisible();
    expect(await chats(second)).toEqual([]);
    await page.getByRole("button", { name: "发送分享", exact: true }).click();
    await expect.poll(() => second.store.db.get("SELECT COUNT(*) AS n FROM deliveries WHERE bot_id='gamma'")).toEqual({ n: 1 });
    const created = await chats(second); expect(created).toHaveLength(1);
    expect(created[0]).toMatchObject({ title: "帮我总结这份分镜的重点", title_pending: 0 });
    expect(await second.store.db.get("SELECT name, complete FROM attachments")).toEqual({ name: "video-notes.txt", complete: 1 });
    expect(await chats(first)).toEqual([]);
    await expect(page.locator(".share-inbox-button:visible")).toHaveCount(0);
  } finally { await context.close(); await stop(); }
});
