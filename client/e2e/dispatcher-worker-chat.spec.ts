import { preparePairing } from "./fixtures/pairing-invite.js";
import { test, expect, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { createCoreServiceRuntime } from "../../src/core/runtime.js";
import type { GatewayChannel } from "../../src/gateway/channel.js";
import { attachGateway } from "../../src/gateway/service.js";
import { hashSecret } from "../../src/hub/auth.js";
import { HubServer } from "../../src/hub/server.js";
import { showDisconnectedBots, waitForClientOnline } from "./fixtures/mobile.js";

test.use({ serviceWorkers: "block" });
const clientDir = () => path.resolve(process.env.TAROBOT_E2E_CLIENT_DIR ?? "dist");
async function pair(page: Page, hub: HubServer) {
  await page.goto(hub.url); await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
  await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
  await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" });
}

test("a ticket's worker conversation offers no new chat with its hidden engine worker", async ({ page }) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "dispatcher-worker-chat-"));
  const hub = await HubServer.start({ stateDir: root, clientDir: clientDir() });
  try {
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,engine,role) VALUES('disp','调度员','fixture','claude','dispatcher'),('w_codex','调度员 · Codex','fixture','codex','worker')");
    const home = await hub.store.createConversation("owner", ["disp"], "调度台", "home");
    const worker = await hub.store.createConversation("owner", ["w_codex"], "工单：整理资料", "worker", { dispatchWorker: true });
    await hub.store.db.run("UPDATE conversations SET hidden=1,ticket_json=? WHERE id=?", [JSON.stringify({ id: "t_work", dispatcherBotId: "disp" }), worker.id]);
    const attempts = JSON.stringify([{ id: "a_work", botId: "w_codex", engine: "codex", model: "", effort: "", conversationId: worker.id, inputMessageId: "m_work", startedAt: Date.now() }]);
    await hub.store.db.run("INSERT INTO dispatch_tickets(id,dispatcher_bot_id,conversation_id,request_id,title,request,status,paused,attempts_json,created_at,updated_at) VALUES('t_work','disp',?,'r_work','整理资料','整理资料','working',0,?,?,?)", [home.id, attempts, Date.now(), Date.now()]);
    await pair(page, hub); await showDisconnectedBots(page); await waitForClientOnline(page);
    await page.getByRole("button", { name: "打开 调度员", exact: true }).click();
    await page.locator(".host-workspace:not([hidden]) .dispatch-tickets-trigger").click();
    await page.locator('[data-ticket-id="t_work"]').getByRole("button", { name: "打开", exact: true }).click();
    await expect(page.getByRole("heading", { name: "工单：整理资料", exact: true, level: 1 })).toBeVisible();
    await page.getByRole("button", { name: "更多聊天操作", exact: true }).filter({ visible: true }).click();
    await page.getByRole("button", { name: "对话详情", exact: true }).filter({ visible: true }).click();
    await page.getByRole("button", { name: "对话设置", exact: true }).click();
    const panel = page.getByRole("dialog", { name: "对话设置", exact: true });
    await expect(panel.getByRole("heading", { name: "聊天与上下文", exact: true })).toBeVisible();
    await expect(panel.getByRole("button", { name: "新建独立对话", exact: true })).toHaveCount(0);
  } finally { await hub.close(); await rm(root, { recursive: true, force: true }); }
});

test("the run of a ticket is only shown as disconnected when its worker is", async ({ page }) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "dispatcher-worker-waiting-"));
  const hub = await HubServer.start({ stateDir: path.join(root, "hub"), clientDir: clientDir() }), stateDir = path.join(root, "bot"), secret = randomBytes(32).toString("base64url");
  let gateway: GatewayChannel | undefined;
  try {
    await mkdir(stateDir); await writeFile(path.join(stateDir, "config.json"), JSON.stringify({ engine: "codex", locale: "zh" }));
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,engine,role) VALUES('disp','调度员','fixture','claude','dispatcher'),('w_codex','调度员 · Codex',?,'codex','worker')", [hashSecret(secret)]);
    const home = await hub.store.createConversation("owner", ["disp"], "调度台", "home");
    const worker = await hub.store.createConversation("owner", ["w_codex"], "工单：选一个", "worker", { dispatchWorker: true });
    await hub.store.db.run("UPDATE conversations SET hidden=1,ticket_json=? WHERE id=?", [JSON.stringify({ id: "t_ask", dispatcherBotId: "disp" }), worker.id]);
    const now = Date.now();
    const working = Promise.withResolvers<void>(), asked = Promise.withResolvers<void>();
    gateway = await attachGateway({ stateDir, url: hub.instanceUrl.replace("http", "ws") + "/instance", secret, botId: "w_codex", engine: "codex", runtime: createCoreServiceRuntime(), bridge: {
      handleAuthorizedMessage: async input => { await input.onEngineEvent?.({ type: "thinking", text: "先比较两个方案。" }); asked.resolve(); await working.promise; return { text: "选第一个。" }; } } });
    await hub.store.sendMessage("owner", { conversationId: worker.id, clientMsgId: "choose", text: "选一个", attachments: [] }); await asked.promise;
    const attempts = JSON.stringify([{ id: "a_ask", botId: "w_codex", engine: "codex", model: "", effort: "", conversationId: worker.id, inputMessageId: "m_ask", startedAt: now }]);
    await hub.store.db.run("INSERT INTO dispatch_tickets(id,dispatcher_bot_id,conversation_id,request_id,title,request,status,paused,attempts_json,created_at,updated_at) VALUES('t_ask','disp',?,'r_ask','选一个','选一个','working',0,?,?,?)", [home.id, attempts, now, now]);
    await pair(page, hub); await showDisconnectedBots(page); await waitForClientOnline(page);
    await page.getByRole("button", { name: "打开 调度员", exact: true }).click();
    await page.locator(".host-workspace:not([hidden]) .dispatch-tickets-trigger").click();
    await page.locator('[data-ticket-id="t_ask"]').getByRole("button", { name: "打开", exact: true }).click();
    await expect(page.getByRole("heading", { name: "工单：选一个", exact: true, level: 1 })).toBeVisible();
    const status = page.locator(".native-run-status");
    await expect(status).toContainText("正在思考"); await expect(status).not.toContainText("连接中断");
    await expect(page.locator(".native-run").getByRole("button", { name: "停止", exact: true })).toBeEnabled();
    void gateway.disconnect();
    await expect(status).toContainText("连接中断，当前状态待确认");
    working.resolve();
  } finally { await gateway?.disconnect(); await hub.close(); await rm(root, { recursive: true, force: true }); }
});
