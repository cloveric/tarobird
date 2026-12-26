import { setListOption } from "./fixtures/mobile.js";
import { preparePairing } from "./fixtures/pairing-invite.js";
import { showDisconnectedBots } from "./fixtures/mobile.js";
import { test, expect, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import WebSocket from "ws";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { hashSecret } from "../../src/hub/auth.js";
import { HubServer } from "../../src/hub/server.js";
import { clickAppAction } from "./fixtures/desktop-actions.js";

test.use({ serviceWorkers: "block" });
const workspace = (page: Page) => page.locator(".host-workspace:not([hidden])");
const row = (page: Page, title: string) => workspace(page).locator(".conversation-row").filter({ has: page.locator("strong", { hasText: title }) });
async function pair(page: Page, hub: HubServer, name = "测试主机", add = false) {
  await hub.profile.update({ name, revision: (await hub.profile.read()).revision });
  if (add) await clickAppAction(page, "连接另一台主机", workspace(page).getByRole("button", { name: "连接另一台主机", exact: true })); else await page.goto(hub.url);
  await page.getByLabel("主机名称", { exact: true }).fill(name);
  await page.getByLabel("Hub 地址", { exact: true }).fill(hub.url);
  await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
  await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
  await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" }); await showDisconnectedBots(page);
  await expect(workspace(page).locator(".connection-pill.online")).toBeAttached();
}
async function seed(hub: HubServer) {
  await hub.store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('bot','测试助手','fixture')");
  await hub.store.db.run("INSERT INTO conversations(id,type,title,owner_id,created_at,client_action_id,session_id,binding_id) VALUES('same_chat','direct','原名称','owner',1,'same_action','existing_session','existing_binding')");
  await hub.store.db.run("INSERT INTO conversation_members VALUES('same_chat','user','owner',0)");
  await hub.store.db.run("INSERT INTO conversation_members VALUES('same_chat','bot','bot',0)");
}

test("right-click renames without switching chats, synchronizes and retains bindings; groups/topics support F2", async ({ page, browser }) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "rename-chat-"));
  const hub = await HubServer.start({ stateDir: root, clientDir: path.resolve("dist") });
  const observerContext = await browser.newContext(), observer = await observerContext.newPage();
  try {
    await seed(hub);
    const other = await hub.store.createConversation("owner", ["bot"], "正在编辑的对话", "other");
    const group = await hub.store.createConversation("owner", ["bot"], "研究群", "group", { type: "group" });
    const topic = await hub.store.createConversation("owner", ["bot"], "研究话题", "topic", { type: "group", parentId: group.id });
    await pair(page, hub); await pair(observer, hub);
    await row(page, "正在编辑的对话").click();
    await workspace(page).getByLabel("消息", { exact: true }).fill("保留我的草稿");
    await row(page, "原名称").click({ button: "right" });
    await expect(page.getByRole("menu", { name: "对话操作" })).toBeVisible();
    await expect(row(page, "正在编辑的对话")).toHaveAttribute("aria-current", "page");
    await page.getByRole("menuitem", { name: "重命名" }).click();
    const input = page.getByLabel("对话名称", { exact: true });
    await expect(input).toBeFocused();
    expect(await input.evaluate((node: HTMLInputElement) => [node.selectionStart, node.selectionEnd])).toEqual([0, 3]);
    await input.fill("  项目计划  ");
    // Pinyin confirmation must not submit the form, including WebKit's 229 key
    // after compositionend when isComposing has already become false.
    expect(await input.evaluate(node => [true, false].map(isComposing => node.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, key: "Enter", keyCode: 229, isComposing }))))).toEqual([false, false]);
    await expect(input).toBeVisible();
    expect((await hub.store.conversations("owner")).find(c => c.id === "same_chat")!.title).toBe("原名称");
    await input.press("Enter");
    await expect(page.getByRole("dialog", { name: "重命名对话", exact: true })).toHaveCount(0);
    await expect(row(page, "项目计划")).toBeVisible(); await expect(row(observer, "项目计划")).toBeVisible();
    await expect(row(page, "正在编辑的对话")).toHaveAttribute("aria-current", "page");
    await expect(workspace(page).getByLabel("消息", { exact: true })).toHaveValue("保留我的草稿");
    const saved = (await hub.store.conversations("owner")).find(c => c.id === "same_chat")!;
    expect(saved).toMatchObject({ title: "项目计划", sessionId: "existing_session", bindingId: "existing_binding", botIds: ["bot"] });
    expect((await hub.store.conversations("owner")).find(c => c.id === other.id)!.title).toBe("正在编辑的对话");
    for (const [before, after, id] of [["研究群", "产品讨论群", group.id], ["研究话题", "上线准备", topic.id]]) {
      await row(page, before!).focus(); await page.keyboard.press("F2");
      const rename = page.getByRole("dialog", { name: id === topic.id ? "重命名话题" : "重命名群组", exact: true });
      await expect(rename).toBeVisible();
      const field = rename.getByLabel(id === topic.id ? "话题名称" : "群组名称", { exact: true });
      await field.fill(after!); await field.press("Enter");
      await expect(rename).toHaveCount(0);
      await expect(row(observer, after!)).toBeVisible();
      expect((await hub.store.conversations("owner")).find(c => c.id === id)!.title).toBe(after);
    }
    await row(page, "项目计划").focus(); await page.keyboard.press("Shift+F10");
    await page.getByRole("menuitem", { name: "重命名" }).click();
    await input.fill("   "); await expect(page.getByRole("button", { name: "保存", exact: true })).toBeDisabled();
    await input.fill("取消的改动"); await page.keyboard.press("Escape");
    await expect(row(page, "项目计划")).toBeFocused();
    await page.reload(); await expect(row(page, "项目计划")).toBeVisible();
    expect((await hub.store.conversations("owner")).find(c => c.id === topic.id)!.parentId).toBe(group.id);
  } finally { await observerContext.close(); await hub.close(); await rm(root, { recursive: true, force: true }); }
});

test("context rename uses the clicked host even when another host has the same conversation ID", async ({ page }) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "rename-hosts-"));
  const a = await HubServer.start({ stateDir: path.join(root, "a"), clientDir: path.resolve("dist") });
  const b = await HubServer.start({ stateDir: path.join(root, "b"), origins: [a.url] });
  try {
    await seed(a); await seed(b); await pair(page, a, "主机甲"); await pair(page, b, "主机乙", true);
    await setListOption(page, '按主机分组', true);
    const target = workspace(page).getByRole("region", { name: "主机：主机甲", exact: true }).locator(".conversation-row");
    await target.click({ button: "right" }); await page.getByRole("menuitem", { name: "重命名" }).click();
    await expect(page.getByRole("dialog")).toContainText("运行于 主机甲");
    await page.getByLabel("对话名称", { exact: true }).fill("只改主机甲");
    await page.getByRole("button", { name: "保存", exact: true }).click();
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(target).toContainText("只改主机甲");
    expect((await a.store.conversations("owner"))[0]!.title).toBe("只改主机甲");
    expect((await b.store.conversations("owner"))[0]!.title).toBe("原名称");
    // A portalled menu must stay inside the viewport and disappear on resize.
    await target.dispatchEvent("contextmenu", { clientX: 1359, clientY: 899 });
    const menu = page.getByRole("menu", { name: "对话操作" }); await expect(menu).toBeVisible();
    const rect = (await menu.boundingBox())!; expect(rect.x + rect.width).toBeLessThanOrEqual(1360); expect(rect.y + rect.height).toBeLessThanOrEqual(900);
    await page.setViewportSize({ width: 1000, height: 740 }); await expect(menu).toHaveCount(0);
  } finally { await b.close(); await a.close(); await rm(root, { recursive: true, force: true }); }
});

test("a Bot whose engine cannot write titles shows why, keeps manual rename, and each refusal names its cause", async ({ page }, info) => {
  const hub = await HubServer.start({ stateDir: info.outputPath("hub"), clientDir: path.resolve("dist") });
  const secret = randomBytes(32).toString("base64url");
  let worker: WebSocket | undefined;
  // What a real worker says at hello: whether its engine can write a title.
  const connect = async (capabilities: string[]) => {
    worker = new WebSocket(hub.instanceUrl.replace(/^http/, "ws") + "/instance");
    await new Promise<void>((resolve, reject) => {
      worker!.once("open", () => worker!.send(JSON.stringify({ v: 1, type: "instance.hello", botId: "bot", secret, engine: "codex", model: "", effort: "", capabilities })));
      worker!.on("message", value => { if (JSON.parse(String(value)).type === "instance.ready") resolve(); });
      worker!.once("error", reject);
    });
  };
  const online = async (value: 0 | 1) => expect.poll(async () => (await hub.store.bots("owner")).find(bot => bot.id === "bot")?.online).toBe(value);
  const requests: string[] = [];
  try {
    await seed(hub);
    await hub.store.db.run("UPDATE bots SET secret_hash=? WHERE id='bot'", [hashSecret(secret)]);
    page.on("request", request => { if (request.url().endsWith("/regenerate-title")) requests.push(request.method()); });
    await connect(["conversations.title-summary.none.v1"]);
    await pair(page, hub);
    const menu = page.getByRole("menu", { name: "对话操作", exact: true });
    const regenerate = menu.getByRole("menuitem", { name: "重新生成标题", exact: true });
    const note = "此 Bot 的引擎暂不支持，可手动重命名";

    await row(page, "原名称").click({ button: "right" });
    await expect(regenerate).toBeDisabled();
    await expect(regenerate).toHaveAccessibleDescription(note);
    await expect(regenerate.getByText(note, { exact: true })).toBeVisible();
    await regenerate.click({ force: true });
    await menu.screenshot({ path: info.outputPath("title-unsupported-menu.png") });
    // Renaming by hand is a separate action and works whatever the engine.
    await expect(menu.getByRole("menuitem", { name: /^重命名/ })).toBeEnabled();
    await page.keyboard.press("Escape");
    await row(page, "原名称").press("F2");
    await page.getByLabel("对话名称", { exact: true }).fill("手动改的名称");
    await page.getByLabel("对话名称", { exact: true }).press("Enter");
    await expect(row(page, "手动改的名称")).toBeVisible();
    expect(requests).toEqual([]);

    // A worker that can write titles: the item is offered again, with no note.
    worker!.close(); await online(0);
    await connect(["conversations.title-summary.v1"]); await online(1);
    await row(page, "手动改的名称").click({ button: "right" });
    await expect(regenerate).toBeEnabled();
    await expect(regenerate).toHaveText("重新生成标题");
    // The Host's own answer for a chat with no finished exchange.
    await regenerate.click();
    await expect(page.getByRole("alert").filter({ hasText: "这个对话还没有可总结的问答，请等 Bot 完成一次回复后重试。" })).toBeVisible();

    const { message } = await hub.store.sendMessage("owner", { conversationId: "same_chat", clientMsgId: "title-reasons", text: "排查每日备份失败", attachments: [] });
    await hub.store.publishBotMessage("bot", { conversationId: "same_chat", replyTo: message.id, status: "complete", blocks: [{ type: "text", text: "目标卷已经卸载。" }] });
    await hub.store.acknowledgeDelivery("bot", message.id, { outcome: "completed" });
    const api = hub as unknown as { callBot: (botId: string, method: string, input: unknown, timeout: number) => Promise<unknown> };
    const callBot = api.callBot.bind(hub);
    let answer: unknown;
    api.callBot = (botId, method, input, timeout) => method === "conversation.summarizeTitle" ? Promise.resolve(answer) : callBot(botId, method, input, timeout);
    for (const [result, sentence] of [
      [{ title: null, reason: "engine_unsupported" }, "此 Bot 的引擎暂不支持自动生成标题，可用「重命名」手动修改。"],
      [{ title: null, reason: "budget" }, "此 Bot 设置了费用预算，不会用它自动生成标题，可用「重命名」手动修改。"],
      [{ title: null, reason: "turn_limit" }, "此主机限制了同时运行的任务数，不会自动生成标题，可用「重命名」手动修改。"],
      [{ title: null, reason: "no_session" }, "这个对话还没有可用的 Bot 会话，请等 Bot 完成一次回复后重试。"],
      [{ title: null, reason: "no_title" }, "Bot 没有给出可用的标题，可稍后重试或用「重命名」手动修改。"],
      [{ title: null, reason: "failed" }, "Bot 未能完成标题生成，请稍后重试。"],
      [{ title: null, deferred: true }, "Bot 或标题生成操作正在忙，请稍后重试。"],
      [{ title: null }, "当前主机或 Bot 暂时无法生成标题。"],
    ] as const) {
      answer = result;
      await row(page, "手动改的名称").click({ button: "right" });
      await regenerate.click();
      await expect(page.getByRole("alert").filter({ hasText: sentence })).toBeVisible();
    }
    await expect(row(page, "手动改的名称")).toBeVisible();

    // An offline Bot stays askable, and the Host says that it is offline.
    api.callBot = callBot;
    worker!.close(); await online(0);
    await row(page, "手动改的名称").click({ button: "right" });
    await expect(regenerate).toBeEnabled();
    await regenerate.click();
    await expect(page.getByRole("alert").filter({ hasText: "Bot 未连接，暂时无法生成标题，可用「重命名」手动修改。" })).toBeVisible();

    answer = { title: "备份目标卷离线" };
    api.callBot = (botId, method, input, timeout) => method === "conversation.summarizeTitle" ? Promise.resolve(answer) : callBot(botId, method, input, timeout);
    await row(page, "手动改的名称").click({ button: "right" });
    await regenerate.click();
    await expect(row(page, "备份目标卷离线")).toBeVisible();
    expect(requests).toHaveLength(11);
  } finally {
    worker?.terminate();
    await page.close(); await hub.close();
  }
});

test("regenerate title respects Host capability, keeps the draft and follows ordered title updates", async ({ page, browser }, info) => {
  const hub = await HubServer.start({ stateDir: info.outputPath("hub"), clientDir: path.resolve("dist") });
  const peerContext = await browser.newContext(), peer = await peerContext.newPage();
  const titleCapability = "conversations.title-regeneration.v1";
  type Conversation = Awaited<ReturnType<typeof hub.store.updateConversation>>;
  type Reply = { status: number; json: { conversation: Conversation } | { error: string } };
  type FixtureHub = { broadcastConversation(conversation: Conversation, recipients: (client: { conversationIds: Set<string> }) => boolean): Promise<void> };
  const setTitle = async (title: string) => {
    const conversation = await hub.store.updateConversation("owner", "same_chat", { title });
    await (hub as unknown as FixtureHub).broadcastConversation(conversation, client => client.conversationIds.has(conversation.id));
    return conversation;
  };
  const capability = (view: Page, available: boolean) => view.routeWebSocket("**/ws", socket => {
    const server = socket.connectToServer();
    server.onMessage(message => {
      try {
        const frame = JSON.parse(String(message));
        if (frame.type === "ready") {
          frame.serverCapabilities = (frame.serverCapabilities ?? []).filter((entry: string) => entry !== titleCapability);
          if (available) frame.serverCapabilities.push(titleCapability);
          socket.send(JSON.stringify(frame));
          return;
        }
      } catch { /* Pass through protocol frames that are not plain JSON. */ }
      socket.send(message);
    });
  });
  let resolveReply: ((reply: Reply) => void) | undefined;
  let releaseTitleWrite: (() => void) | undefined;
  const requests: unknown[] = [], titleWrites: unknown[] = [];
  try {
    await seed(hub);
    await hub.store.createConversation("owner", ["bot"], "当前会话", "title-draft");
    await hub.store.createConversation("owner", ["bot"], "保持群名", "title-group", { type: "group" });
    await capability(page, true);
    await capability(peer, false);
    await page.route("**/api/conversations/same_chat/regenerate-title", async route => {
      requests.push([route.request().method(), route.request().postDataJSON()]);
      const reply = await new Promise<Reply>(resolve => { resolveReply = resolve; });
      resolveReply = undefined;
      await route.fulfill(reply);
    });
    await page.route("**/api/conversations/same_chat/title", async route => {
      titleWrites.push([route.request().method(), route.request().postDataJSON()]);
      await new Promise<void>(resolve => { releaseTitleWrite = resolve; });
      await route.continue();
    });
    await pair(page, hub); await pair(peer, hub);
    const menu = page.getByRole("menu", { name: "对话操作", exact: true });
    const regenerate = menu.getByRole("menuitem", { name: "重新生成标题", exact: true });
    const start = async (title: string) => {
      await row(page, title).click({ button: "right" });
      const names = await menu.getByRole("menuitem").allTextContents();
      const renameIndex = names.findIndex(name => name.includes("重命名"));
      expect(renameIndex).toBeGreaterThanOrEqual(0);
      expect(names[renameIndex + 1]).toBe("重新生成标题");
      await regenerate.click();
      await expect.poll(() => typeof resolveReply).toBe("function");
    };

    await row(peer, "原名称").press("Shift+F10");
    await expect(peer.getByRole("menuitem", { name: /^重命名/ })).toBeVisible();
    await expect(peer.getByRole("menuitem", { name: "重新生成标题", exact: true })).toHaveCount(0);
    await peer.keyboard.press("Escape");
    await row(page, "保持群名").press("Shift+F10");
    await expect(page.getByRole("menuitem", { name: /^重命名群组/ })).toBeVisible();
    await expect(page.getByRole("menuitem", { name: "重新生成标题", exact: true })).toHaveCount(0);
    await page.keyboard.press("Escape");

    await row(page, "当前会话").click();
    const draft = workspace(page).getByRole("textbox", { name: "消息", exact: true });
    await draft.fill("保留正在编辑的草稿");
    await start("原名称");
    await expect(page.getByRole("status").filter({ hasText: /^正在生成标题…$/ })).toBeVisible();
    await expect(row(page, "原名称")).toBeVisible();
    await row(page, "原名称").press("Shift+F10");
    await expect(regenerate).toBeDisabled();
    await expect(menu.getByRole("menuitem", { name: /^重命名/ })).toBeEnabled();
    await page.keyboard.press("Escape");
    expect(requests).toEqual([["POST", {}]]);

    const generated = await setTitle("更新后的项目标题");
    resolveReply!({ status: 200, json: { conversation: generated } });
    await expect(row(page, "更新后的项目标题")).toBeVisible();
    await expect(row(peer, "更新后的项目标题")).toBeVisible();
    await expect(row(page, "当前会话")).toHaveAttribute("aria-current", "page");
    await expect(draft).toHaveValue("保留正在编辑的草稿");

    for (const [code, status, message] of [
      ["conversation_title_busy", 409, "Bot 或标题生成操作正在忙，请稍后重试。"],
      ["conversation_title_unavailable", 503, "当前主机或 Bot 暂时无法生成标题。"],
    ] as const) {
      await start("更新后的项目标题");
      resolveReply!({ status, json: { error: code } });
      await expect(page.getByRole("alert").filter({ hasText: message })).toBeVisible();
      await expect(row(page, "更新后的项目标题")).toBeVisible();
    }

    await start("更新后的项目标题");
    await hub.store.db.run("UPDATE conversations SET title_generation='fixture-pending' WHERE id='same_chat'");
    await row(page, "更新后的项目标题").press("F2");
    const sameTitle = page.getByLabel("对话名称", { exact: true });
    await expect(sameTitle).toHaveValue("更新后的项目标题");
    await sameTitle.press("Enter");
    await expect.poll(() => titleWrites).toEqual([["PUT", { title: "更新后的项目标题" }]]);
    const fixtureHub = hub as unknown as FixtureHub;
    await fixtureHub.broadcastConversation(generated, client => client.conversationIds.has(generated.id));
    const currentChat = (await hub.store.conversations("owner")).find(chat => chat.title === "当前会话")!;
    const syncMarker = await hub.store.updateConversation("owner", currentChat.id, { title: "当前会话已同步" });
    await fixtureHub.broadcastConversation(syncMarker, client => client.conversationIds.has(syncMarker.id));
    await expect(row(page, "当前会话已同步")).toBeVisible();
    const renameDialog = page.getByRole("dialog", { name: "重命名对话", exact: true });
    await expect(renameDialog.getByRole("button", { name: "正在保存…", exact: true })).toBeDisabled();
    releaseTitleWrite!();
    await expect(renameDialog).toHaveCount(0);
    expect(await hub.store.db.get("SELECT title_generation FROM conversations WHERE id='same_chat'")).toEqual({ title_generation: null });
    resolveReply!({ status: 409, json: { error: "conversation_title_stale" } });
    await expect(page.getByRole("alert").filter({ hasText: "对话已更新，请核对当前标题后重试。" })).toBeVisible();
    await expect(row(page, "更新后的项目标题")).toBeVisible();

    await start("更新后的项目标题");
    const earlier = await setTitle("先保存的摘要");
    await expect(row(page, "先保存的摘要")).toBeVisible();
    await row(peer, "先保存的摘要").press("F2");
    const rename = peer.getByLabel("对话名称", { exact: true });
    await rename.fill("另一个设备保存的标题");
    await rename.press("Enter");
    await expect(row(page, "另一个设备保存的标题")).toBeVisible();
    resolveReply!({ status: 200, json: { conversation: earlier } });
    await expect(page.getByText("正在生成标题…", { exact: true })).toHaveCount(0);
    await expect(row(page, "另一个设备保存的标题")).toBeVisible();
    expect(requests).toHaveLength(5);
    expect((await hub.store.conversations("owner")).find(chat => chat.id === "same_chat")).toMatchObject({
      title: "另一个设备保存的标题", sessionId: "existing_session", bindingId: "existing_binding",
    });
    await expect(draft).toHaveValue("保留正在编辑的草稿");
    await page.reload();
    await expect(row(page, "另一个设备保存的标题")).toBeVisible();
    expect(requests).toHaveLength(5);
  } finally {
    releaseTitleWrite?.();
    resolveReply?.({ status: 503, json: { error: "conversation_title_unavailable" } });
    await page.close(); await peerContext.close(); await hub.close();
  }
});
