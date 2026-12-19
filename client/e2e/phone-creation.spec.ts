import { expect, test, type Locator, type Page } from "@playwright/test";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { HubServer } from "../../src/hub/server.js";
import type { RuntimeHost } from "../src/host-registry.js";
import { mobileHome, openMobileHome, showDisconnectedBots, waitForClientOnline } from "./fixtures/mobile.js";
import { preparePairing } from "./fixtures/pairing-invite.js";

test.use({ serviceWorkers: "block", hasTouch: true, viewport: { width: 344, height: 844 } });

async function pairHost(page: Page, hub: HubServer, name: string, add = false) {
  await hub.profile.update({ name, revision: (await hub.profile.read()).revision });
  if (add) {
    await mobileHome(page).getByRole("button", { name: "我的", exact: true }).click();
    await mobileHome(page).getByRole("button", { name: "设备与网络", exact: true }).click();
    await page.getByRole("dialog", { name: "设备与网络", exact: true })
      .getByRole("button", { name: /^此设备连接另一台主机/ }).click();
  } else {
    await page.goto(hub.url);
  }
  await page.getByLabel("主机名称", { exact: true }).fill(name);
  await page.getByLabel("Hub 地址", { exact: true }).fill(hub.url);
  await preparePairing(page, hub);
  await page.getByRole("button", { name: "配对此设备", exact: true }).click();
  await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
  await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" });
  await openMobileHome(page);
  await waitForClientOnline(page);
}

async function openCreation(page: Page, title: string) {
  await mobileHome(page).getByRole("button", { name: "新建", exact: true }).tap();
  await mobileHome(page).getByRole("menuitem", { name: title, exact: true }).tap();
  const dialog = page.getByRole("dialog", { name: title, exact: true });
  const host = dialog.locator("select.phone-creation-host");
  await expect(dialog).toBeVisible();
  await expect(host).toBeVisible();
  await expect(host).toHaveAccessibleName("运行主机");
  await expect(dialog.locator("header .phone-creation-host")).toBeVisible();
  await expect(dialog.getByRole("button", { name: "返回", exact: true })).toBeInViewport();
  await expect.poll(() => dialog.evaluate(node => {
    const bounds = node.getBoundingClientRect();
    return [bounds.left, bounds.top, bounds.right - innerWidth, bounds.bottom - innerHeight].every(offset => Math.abs(offset) <= 1)
      && node.scrollWidth <= node.clientWidth + 1 && getComputedStyle(node, "::before").content === "none";
  })).toBe(true);
  const textSizes = await dialog.evaluate(node => [...new Set(Array.from(
    node.querySelectorAll("h2, h3, label, legend, p, select, input, strong, small, summary, button, .phone-creation-control span"),
  ).filter(el => el.getClientRects().length && !el.matches("input[type=checkbox]")).map(el => getComputedStyle(el).fontSize))]);
  expect(textSizes).toEqual(["16px"]);
  return { dialog, host };
}

async function chooseHost(select: Locator, host: RuntimeHost) {
  await expect(select.locator("option").filter({ hasText: host.name })).toHaveAttribute("value", host.registrationId);
  await select.selectOption({ value: host.registrationId });
  await expect(select).toHaveValue(host.registrationId);
}

test("phone creation keeps host, Bot and workspace on the same page", async ({ page }) => {
  test.setTimeout(85_000);
  const root = await mkdtemp(path.join(os.tmpdir(), "phone-creation-"));
  const hosts: HubServer[] = [];
  const start = async (name: string, origins?: string[]) => {
    const hub = await HubServer.start({ stateDir: path.join(root, name), clientDir: path.resolve("dist"), origins });
    hosts.push(hub);
    return hub;
  };
  try {
    const a = await start("a");
    const b = await start("b", [a.url]);
    const botId = "shared-bot";
    const botName = "共享助手";
    const modelA = "gpt-6.2-astra";
    const modelB = "claude-opus-4-8";
    const workspaceA = "甲机项目";
    const workspaceB = "乙机项目";
    for (const [hub, engine, model, workspace] of [
      [a, "codex", modelA, workspaceA],
      [b, "claude", modelB, workspaceB],
    ] as const) {
      await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine,model) VALUES(?,?,'fixture',1,?,?)",
        [botId, botName, engine, model]);
      await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine,model) VALUES('other-bot','资料整理','fixture',1,'codex','gpt-6.2-sol')");
      const folder = path.join(root, workspace);
      await mkdir(folder);
      await hub.savedWorkspaces.add("owner", { path: folder, name: workspace });
    }

    await pairHost(page, a, "测试工作站甲");
    await pairHost(page, b, "测试工作站乙", true);
    await showDisconnectedBots(page);
    const registered = await page.evaluate(async () => {
      const db = await new Promise<IDBDatabase>((resolve, reject) => {
        const request = indexedDB.open("tarocub-hosts-v1");
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
      });
      try {
        return await new Promise<RuntimeHost[]>((resolve, reject) => {
          const request = db.transaction("hosts").objectStore("hosts").getAll();
          request.onsuccess = () => resolve(request.result);
          request.onerror = () => reject(request.error);
        });
      } finally {
        db.close();
      }
    });
    const hostA = registered.find(host => host.publicKey === a.auth.publicKey)!;
    const hostB = registered.find(host => host.publicKey === b.auth.publicKey)!;
    expect(hostA).toMatchObject({ name: "测试工作站甲", state: "ready" });
    expect(hostB).toMatchObject({ name: "测试工作站乙", state: "ready" });
    const active = page.locator(".host-workspace:not([hidden])");

    await test.step("switch from the active host and create a direct conversation on the chosen host", async () => {
      const title = "跨主机对话";
      await expect(active).toHaveAttribute("data-active-host", hostB.id);
      const { dialog, host } = await openCreation(page, "新建对话");
      const search = dialog.getByRole("searchbox", { name: "搜索 Bot 名称或模型", exact: true });
      const bot = dialog.getByRole("checkbox", { name: botName, exact: true });
      const bots = dialog.getByRole("group", { name: "选择 Bot", exact: true }).getByRole("checkbox");
      const titleField = dialog.getByPlaceholder("为这段对话起个名字");
      const submit = dialog.getByRole("button", { name: "创建对话", exact: true });
      const workspace = (name: string) => dialog.getByRole("button", { name, exact: true });

      await chooseHost(host, hostB);
      await expect(bots).toHaveCount(2);
      await search.fill("OPUS");
      await expect(bots).toHaveCount(1);
      await expect(bot).toHaveAccessibleDescription(modelB);
      await bot.check();
      await titleField.fill(title);
      const folders = dialog.locator(".creation-workspace-toggle");
      await expect(folders).toHaveAttribute("aria-expanded", "false");
      await folders.click();
      await workspace(workspaceB).click();
      await expect(workspace(workspaceB)).toHaveAttribute("aria-pressed", "true");
      await folders.click();
      await expect(folders).toContainText(workspaceB);
      await expect(workspace(workspaceB)).toBeHidden();
      await expect(submit).toBeEnabled();

      await chooseHost(host, hostA);
      await expect(titleField).toHaveValue(title);
      await expect(folders).toContainText("跟随 Bot 默认");
      await folders.click();
      await expect(workspace(workspaceA)).toBeVisible();
      await expect(workspace(workspaceB)).toHaveCount(0);
      await expect(workspace("跟随 Bot 默认")).toHaveAttribute("aria-pressed", "true");
      await search.fill("OPUS");
      await expect(bots).toHaveCount(0);
      await search.fill("ASTRA");
      await expect(bots).toHaveCount(1);
      await expect(bot).toHaveAccessibleDescription(modelA);
      await expect(bot).not.toBeChecked();
      await expect(submit).toBeDisabled();

      await bot.check();
      await submit.click();
      await expect(dialog).toHaveCount(0);
      await expect(active).toHaveAttribute("data-active-host", hostA.id);
      await expect(active.getByRole("heading", { name: title, exact: true })).toBeVisible();
      const chats = await a.store.conversations("owner");
      expect(chats).toHaveLength(1);
      expect(chats[0]).toMatchObject({ title, type: "direct", botIds: [botId] });
      expect(chats[0]?.workspacePath).toBeUndefined();
      expect(await b.store.conversations("owner")).toEqual([]);
    });

    await test.step("switch hosts while editing a new Bot, then close without writing", async () => {
      await page.route(/\/api\/bots\/catalog\?/, route => route.fulfill({
        json: {
          workspacePathRoot: path.resolve(path.sep),
          engines: [{ id: "codex", available: true, models: [{ id: modelA, efforts: ["high"] }], defaultModel: modelA, defaultEffort: "high" }],
        },
      }));
      const writes: string[] = [];
      page.on("request", request => {
        const url = new URL(request.url());
        if (request.method() === "POST" && ["/api/bots", "/api/workspaces"].includes(url.pathname)) writes.push(url.href);
      });
      await openMobileHome(page);
      const { dialog, host } = await openCreation(page, "新建 Bot");
      const name = dialog.getByLabel("Bot 名称", { exact: true });
      const workspace = (label: string) => dialog.getByRole("button", { name: label, exact: true });
      await chooseHost(host, hostA);
      await name.fill("待创建的助手");
      const folders = dialog.locator(".creation-workspace-toggle");
      await expect(folders).toHaveAttribute("aria-expanded", "false");
      await folders.click();
      await workspace(workspaceA).click();
      await expect(workspace(workspaceA)).toHaveAttribute("aria-pressed", "true");

      await chooseHost(host, hostB);
      await expect(name).toHaveValue("待创建的助手");
      await expect(folders).toContainText("Bot 自带工作区");
      await folders.click();
      await expect(workspace(workspaceB)).toBeVisible();
      await expect(workspace(workspaceA)).toHaveCount(0);
      await expect(workspace("Bot 自带工作区")).toHaveAttribute("aria-pressed", "true");
      await expect(dialog.getByRole("button", { name: "仅创建", exact: true })).toBeEnabled();
      await expect(dialog.getByRole("button", { name: "创建并对话", exact: true })).toBeEnabled();
      await dialog.getByRole("button", { name: "返回", exact: true }).click();
      await expect(dialog).toHaveCount(0);
      await expect(active).toHaveAttribute("data-active-host", hostA.id);
      expect(writes).toEqual([]);
      expect(await a.store.bots("owner")).toHaveLength(2);
      expect(await b.store.bots("owner")).toHaveLength(2);
    });
  } finally {
    await Promise.all(hosts.map(hub => hub.close()));
    await rm(root, { recursive: true, force: true });
  }
});

test("phone engine path reads allow back and host switching while drafts and saves stay guarded", async ({ page }) => {
  test.setTimeout(85_000);
  const root = await mkdtemp(path.join(os.tmpdir(), "phone-engine-paths-"));
  const hosts: HubServer[] = [];
  const oldReads = Promise.withResolvers<void>(), put = Promise.withResolvers<void>(), verify = Promise.withResolvers<void>();
  const start = async (name: string, origins?: string[]) => {
    const stateDir = path.join(root, name);
    await mkdir(stateDir);
    const executable = path.join(stateDir, "Example CLI");
    await writeFile(executable, "#!/bin/sh\nexit 0\n", { mode: 0o700 });
    const hub = await HubServer.start({
      stateDir, clientDir: path.resolve("dist"), origins,
      managedBots: {
        entrypoint: path.resolve("../tests/fixtures/managed-bot-worker.mjs"),
        env: { HOME: stateDir, PATH: stateDir, TAROBOT_MODEL_DISCOVERY: "0" },
        cliWatch: { enabled: false },
      },
    });
    hosts.push(hub);
    await hub.engineSettings.update({ engine: "codex", path: executable, requestId: "seed", revision: "default" }, apply => apply());
    return { hub, executable };
  };
  try {
    const a = await start("alpha");
    const b = await start("beta", [a.hub.url]);
    const nameA = "测试工作站甲", nameB = "测试工作站乙";
    await pairHost(page, a.hub, nameA);
    await pairHost(page, b.hub, nameB, true);
    await mobileHome(page).getByRole("navigation", { name: "主导航" }).getByRole("button", { name: /^消息/ }).click();
    const match = (url: URL) => url.pathname === "/api/settings/engines";
    const hostIs = (url: URL, hub: HubServer) => url.origin === new URL(hub.url).origin;
    await page.route(match, async route => {
      const request = route.request(), url = new URL(request.url());
      if (hostIs(url, a.hub)) await oldReads.promise;
      else if (request.method() === "PUT") await put.promise;
      else if (url.searchParams.has("requestId")) await verify.promise;
      await route.continue();
    });

    const { dialog, host } = await openCreation(page, "新建 Bot");
    const botName = dialog.getByLabel("Bot 名称", { exact: true });
    const trigger = dialog.locator(".phone-engine-trigger");
    await host.selectOption({ label: nameA });
    await botName.fill("待创建的助手");
    const picker = page.getByRole("dialog", { name: "选择引擎", exact: true });
    const back = picker.getByRole("button", { name: "返回", exact: true });
    const pickerHost = picker.getByRole("combobox", { name: "运行主机", exact: true });
    const panel = picker.locator(".engine-settings");
    const openPaths = async () => {
      await trigger.click();
      await picker.getByText("检查 CLI 路径", { exact: true }).click();
    };
    const readA = () => page.waitForRequest(req => {
      const url = new URL(req.url());
      return req.method() === "GET" && match(url) && hostIs(url, a.hub);
    });

    const first = readA();
    await openPaths();
    await first;
    await expect(panel).toHaveAttribute("aria-busy", "true");
    await expect(back).toBeEnabled();
    await expect(pickerHost).toBeEnabled();
    await page.keyboard.press("Escape");
    await expect(picker).toHaveCount(0);
    await expect(trigger).toBeFocused();

    const second = readA();
    await openPaths();
    await second;
    await expect(panel).toHaveAttribute("aria-busy", "true");
    await pickerHost.selectOption({ label: nameB });
    await expect(picker).toHaveCount(0);
    await expect(host.locator("option:checked")).toHaveText(nameB);
    await expect(botName).toHaveValue("待创建的助手");
    await openPaths();
    const row = panel.getByRole("region", { name: "Codex", exact: true });
    await expect(row).toContainText(b.executable);
    oldReads.resolve();
    for (const read of [first, second]) {
      const response = await (await read).response();
      expect(response?.ok()).toBe(true);
      await response?.finished();
    }
    await expect(row).toContainText(b.executable);
    await expect(panel).not.toContainText(a.executable);

    await row.getByRole("button", { name: "指定路径", exact: true }).click();
    const draft = row.getByLabel("Codex CLI 程序路径", { exact: true });
    await draft.fill(b.executable + "-draft");
    await expect(back).toBeDisabled();
    await expect(pickerHost).toBeDisabled();
    await row.getByRole("button", { name: "取消", exact: true }).click();
    await expect(back).toBeEnabled();

    const receipt = page.waitForRequest(req => {
      const url = new URL(req.url());
      return match(url) && hostIs(url, b.hub) && url.searchParams.has("requestId");
    });
    await row.getByRole("button", { name: "清除手动路径", exact: true }).click();
    await expect(back).toBeDisabled();
    await expect(pickerHost).toBeDisabled();
    put.resolve();
    await receipt;
    await expect(back).toBeDisabled();
    await expect(pickerHost).toBeDisabled();
    verify.resolve();
    await expect(row.getByRole("status")).toContainText("已保存并核实");
    await expect(back).toBeEnabled();
    await expect(pickerHost).toBeEnabled();
    await back.click();
    await expect(picker).toHaveCount(0);
    expect(a.hub.engineSettings.status().engines.find(engine => engine.id === "codex")?.override).toBe(a.executable);
    expect(b.hub.engineSettings.status().engines.find(engine => engine.id === "codex")?.override).toBeNull();
  } finally {
    oldReads.resolve(); put.resolve(); verify.resolve();
    await page.close();
    await Promise.all(hosts.map(hub => hub.close()));
    await rm(root, { recursive: true, force: true });
  }
});

test("phone shortcuts reuse the same request after a lost reply and never send a message", async ({ page }) => {
  test.setTimeout(85_000);
  const root = await mkdtemp(path.join(os.tmpdir(), "phone-shortcuts-"));
  const hub = await HubServer.start({
    stateDir: root, clientDir: path.resolve("dist"),
    managedBots: {
      entrypoint: path.resolve("../tests/fixtures/managed-bot-worker.mjs"),
      env: { HOME: root, PATH: root, CODEX_EXECUTABLE: process.execPath, TAROBOT_MODEL_DISCOVERY: "0" },
      cliWatch: { enabled: false },
    },
  });
  try {
    await pairHost(page, hub, "测试工作站");
    const botRequests: string[] = [], chats: string[] = [];
    await page.route(/\/api\/(bots|conversations)$/, async route => {
      const request = route.request();
      if (request.method() !== "POST") return route.continue();
      const isBot = request.url().endsWith("/bots");
      const receipts = isBot ? botRequests : chats;
      receipts.push(request.postData()!);
      // The server has committed the write, but the first response never
      // reaches the client. The next click must recover that exact result.
      const drop = isBot ? receipts.length === 1 : receipts.length % 2 === 1;
      const response = await route.fetch();
      expect(response.ok()).toBe(true);
      if (drop) return route.fulfill({ status: 503, json: { error: "fixture_lost_response" } });
      await route.fulfill({ response });
    });
    const { dialog, host } = await openCreation(page, "新建 Bot");
    await dialog.getByLabel("Bot 名称", { exact: true }).fill("排版助手");
    const go = dialog.getByRole("button", { name: "创建并对话", exact: true });
    await expect(go).toBeEnabled();
    await expect(dialog.getByRole("checkbox", { name: "作为幕僚长", exact: true })).not.toBeChecked();
    await go.dblclick();
    await expect(host).toBeDisabled();
    await expect(dialog.getByRole("button", { name: "重试创建", exact: true })).toBeEnabled();
    expect(botRequests).toHaveLength(1);
    expect(chats).toHaveLength(0);
    await dialog.getByRole("button", { name: "重试创建", exact: true }).click();
    const retry = dialog.getByRole("button", { name: "重试打开对话", exact: true });
    await expect(retry).toBeVisible();
    expect(botRequests).toHaveLength(2);
    expect(botRequests[1]).toEqual(botRequests[0]);
    expect(chats).toHaveLength(1);
    await retry.click();
    const active = page.locator(".host-workspace:not([hidden])");
    const composer = active.getByRole("textbox", { name: "消息", exact: true });
    await expect(composer).toBeVisible();
    await expect(composer).toHaveValue("");
    await expect(composer).toBeFocused();
    await expect(page.locator(".direct-empty")).toBeVisible();
    await expect(page.locator(".direct-empty-actions")).toHaveCount(0);
    expect(chats).toHaveLength(2);
    expect(chats[1]).toEqual(chats[0]);
    await active.getByRole("button", { name: "打开会话列表", exact: true }).click();
    await mobileHome(page).getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "Bot", exact: true }).click();
    await mobileHome(page).getByRole("button", { name: "与 排版助手 新建对话", exact: true }).click();
    const recover = page.getByRole("dialog", { name: "与 排版助手 的新对话", exact: true });
    await recover.getByRole("button", { name: "重试", exact: true }).click();
    await expect(composer).toBeVisible();
    await expect(composer).toHaveValue("");
    expect(chats).toHaveLength(4);
    expect(chats[3]).toEqual(chats[2]);
    expect(chats[2]).not.toEqual(chats[0]);
    expect(botRequests).toHaveLength(2);
    const bots = await hub.store.bots("owner");
    expect(bots).toHaveLength(1);
    const sessions = await hub.store.conversations("owner");
    expect(sessions).toHaveLength(2);
    for (const session of sessions) {
      expect(session.botIds).toEqual([bots[0]!.id]);
      expect(await hub.store.db.get("SELECT COUNT(*) AS n FROM messages WHERE conversation_id=?", [session.id])).toEqual({ n: 0 });
    }
  } finally {
    await hub.close();
    await rm(root, { recursive: true, force: true });
  }
});

test("a phone connected to a host without Bots offers the first one", async ({ page }) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "phone-first-bot-"));
  let hub: HubServer | undefined = await HubServer.start({ stateDir: path.join(root, "hub"), clientDir: path.resolve("dist") });
  const { store } = hub;
  const home = mobileHome(page);
  const tab = (name: string | RegExp) => home.getByRole("navigation", { name: "主导航" }).getByRole("button", { name }).click();
  const first = home.getByRole("button", { name: "创建第一个 Bot", exact: true });
  try {
    await pairHost(page, hub, "测试工作站");
    await expect(home.getByText("还没有 Bot。先创建一个，就能开始对话。", { exact: true })).toBeVisible();
    // Without a Bot there is nobody to start a conversation with.
    await expect(home.getByRole("button", { name: "新建对话", exact: true })).toHaveCount(0);
    for (const name of [/^消息/, "Bot"]) {
      await tab(name);
      await expect(first).toHaveCount(1);
      await first.tap();
      const dialog = page.getByRole("dialog", { name: "新建 Bot", exact: true });
      await expect(dialog.locator("select.phone-creation-host option:checked")).toHaveText(/测试工作站/);
      await dialog.getByRole("button", { name: "返回", exact: true }).tap();
      await expect(dialog).toBeHidden();
    }

    // Creating a Bot is the owner's action.
    await store.db.run("UPDATE users SET role='member' WHERE id='owner'");
    await page.reload(); await waitForClientOnline(page);
    await expect(home.getByRole("button", { name: "新建对话", exact: true })).toBeVisible();
    await expect(first).toHaveCount(0);
    await tab("Bot");
    await expect(home.getByText("此主机暂无 Bot", { exact: true })).toBeVisible();
    await expect(first).toHaveCount(0);

    // A Bot that is only hidden as disconnected is not "no Bots".
    await store.db.run("UPDATE users SET role='owner' WHERE id='owner'");
    await store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine,model) VALUES('away','离线助手','fixture',0,'codex','gpt-6.2-sol')");
    await page.reload(); await waitForClientOnline(page);
    for (const name of [/^消息/, "Bot"]) { await tab(name); await expect(home).toBeVisible(); await expect(first).toHaveCount(0); }

    // Nor can a host that is out of reach take one.
    await store.db.run("DELETE FROM bots WHERE id='away'");
    await page.reload(); await waitForClientOnline(page);
    await expect(first).toBeVisible();
    await hub.close(); hub = undefined;
    await expect(first).toHaveCount(0);
  } finally {
    await hub?.close();
    await rm(root, { recursive: true, force: true });
  }
});
