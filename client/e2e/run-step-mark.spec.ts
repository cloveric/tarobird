import { preparePairing } from "./fixtures/pairing-invite.js";
import { test, expect } from "@playwright/test";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import type { RunSummary } from "../../src/client-protocol/run.js";
import { HubPromptQueue } from "../../src/hub/prompt-queue.js";
import { HubServer } from "../../src/hub/server.js";
import { showDisconnectedBots, selectConversation, waitForClientOnline } from "./fixtures/mobile.js";

for (const [width, theme] of [[1360, "light"], [390, "dark"]] as const) test(`the status line draws the current step and never moves (${width}, ${theme})`, async ({ page }, info) => {
  await page.setViewportSize({ width, height: 860 });
  await page.emulateMedia({ reducedMotion: "reduce" });
  const root = await mkdtemp(path.join(os.tmpdir(), "run-step-"));
  const hub = await HubServer.start({ stateDir: root, clientDir: path.resolve("dist") });
  const errors: string[] = []; page.on("pageerror", error => errors.push(error.message));
  try {
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online) VALUES('alpha','GG1','fixture',1)");
    const chat = await hub.store.createConversation("owner", ["alpha"], "步骤图标", "chat");
    const prompt = (await hub.store.sendMessage("owner", { conversationId: chat.id, clientMsgId: "prompt", text: "请调整登录页", attachments: [] })).message;
    const startedAt = Date.now(); let revision = 0;
    const publish = (phase: RunSummary["phase"], name?: string, input: unknown = {}) => {
      revision++;
      const done = phase === "done";
      return hub.store.publishBotMessage("alpha", { id: "reply", conversationId: chat.id, replyTo: prompt.id, status: done ? "complete" : "streaming", blocks: [{ type: "card", elements: [{ type: "markdown", text: "运行状态" }, { type: "markdown", text: "我先看一下登录页现在的写法。" }], extra: { nativeRun: {
        id: "run", version: 1, revision, phase, startedAt, updatedAt: startedAt + 1000, ...(done ? { endedAt: startedAt + 1000 } : {}), count: revision, completed: 0, failed: 0, truncated: false,
        ...(name ? { current: { seq: revision, revision: 1, kind: "tool", status: "running", at: startedAt, name, input: JSON.stringify(input) } } : {}),
      } } }] });
    };
    await publish("thinking");
    await page.goto(hub.url); await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
    await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" }); await showDisconnectedBots(page);
    await waitForClientOnline(page); await selectConversation(page, chat.title);
    await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, theme);

    const status = page.locator('[data-message-id="reply"] .native-run-status'), mark = status.locator(".step-mark");
    const layout = () => status.evaluate(node => {
      const box = node.getBoundingClientRect(), label = node.querySelector(":scope>span")!.getBoundingClientRect();
      return { height: box.height, label: Math.round((label.x - box.x) * 10) / 10 };
    });
    await expect(status.locator(".busy-mark")).toBeVisible(); await expect(mark).toHaveCount(0);
    const still = await layout();
    for (const [step, name, input] of [
      ["read", "Read", { file_path: "login-page.tsx" }], ["web", "WebFetch", {}], ["write", "Edit", { file_path: "login-page.css" }],
      ["run", "Bash", { description: "运行登录页测试" }], ["paint", "generate_image", {}],
    ] as const) {
      await publish("working", name, input);
      await expect(mark).toHaveAttribute("data-step", step);
      await expect(status.locator(".busy-mark")).toHaveCount(0);
      expect(await layout()).toEqual(still);
      // It says that work goes on, so it moves with less motion asked for too.
      expect(await mark.evaluate(node => node.getAnimations({ subtree: true }).filter(animation => animation.effect?.getTiming().iterations === Infinity).length)).toBeGreaterThan(0);
      await status.screenshot({ path: info.outputPath(`${step}.png`) });
    }
    await publish("answering"); await expect(mark).toHaveAttribute("data-step", "write"); expect(await layout()).toEqual(still);
    await publish("thinking"); await expect(status.locator(".busy-mark")).toBeVisible(); await expect(mark).toHaveCount(0);
    await publish("working", "Bash"); await expect(mark).toHaveAttribute("data-step", "run");
    await publish("done"); await expect(status.locator(".step-mark,.busy-mark")).toHaveCount(0);
    expect(errors).toEqual([]);
  } finally { await page.close(); await hub.close(); await rm(root, { recursive: true, force: true }); }
});

for (const width of [1360, 360]) test(`goal stays compact without hiding messages or stop controls at ${width}px`, async ({page}, info) => {
  await page.setViewportSize({ width, height: 820 });
  const root = await mkdtemp(path.join(os.tmpdir(), "goal-presentation-"));
  const hub = await HubServer.start({ stateDir: root, clientDir: path.resolve("dist") });
  try {
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,engine,online) VALUES('alpha','目标助手','fixture','codex',1)");
    Object.assign(hub, { supportsGoalStop: () => true });
    const chat = await hub.store.createConversation("owner", ["alpha"], "目标样例", "goals");
    const prompt = (await hub.store.sendMessage("owner", { conversationId: chat.id, clientMsgId: "prompt", text: "/goal resume", attachments: [] })).message;
    await new HubPromptQueue(hub.store).registerWorker("alpha", true);
    await hub.store.db.run("UPDATE deliveries SET dispatched=1 WHERE message_id=?", [prompt.id]);
    const queued = async (id: string, text: string) => (await hub.store.sendMessage("owner", { conversationId: chat.id, clientMsgId: id, text, attachments: [] })).message;
    await queued("one", "检查侧边栏的间距");
    const paused = await queued("two", "整理验收记录");
    await hub.store.db.run("UPDATE deliveries SET queue_paused=1 WHERE message_id=?", [paused.id]);
    const startedAt = Date.now() - 140000;
    const objective = "检查桌面版与手机版的排版和交互，逐项确认各个窗口尺寸下的阅读体验。".repeat(width === 1360 ? 3 : 1);
    let revision = 0;
    const publish = (phase: RunSummary["phase"], answer = "") => hub.store.publishBotMessage("alpha", {
      id: "goal-reply", conversationId: chat.id, replyTo: prompt.id, status: phase === "done" || phase === "interrupted" ? "complete" : "streaming",
      blocks: [{ type: "card", elements: [
        { type: "markdown", text: "运行状态" },
        { type: "markdown", id: "run_goal_banner", text: "🎯 **目标:** " + objective },
        ...(phase === "done" ? [{ type: "markdown" as const, id: "run_background_note", text: "还有一个后台任务。" }] : []),
        ...(answer ? [{ type: "markdown" as const, text: answer }] : [])
      ], extra: { nativeRun: { id: "g1", version: 1, revision: ++revision, phase, startedAt, updatedAt: Date.now(),
        ...(phase === "done" ? { endedAt: Date.now() } : {}), count: 2, completed: 0, failed: 0, truncated: false },
        nativeRunPlan: { version: 1, runId: "g1", revision, seq: 1, items: [
          { status: "completed", content: "核对桌面版" }, { status: "in_progress", content: "检查手机窄屏布局" },
          { status: "pending", content: "复核深色主题" },
        ] } } }]
    });
    await publish("thinking");
    await page.goto(hub.url); await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
    await page.getByLabel("配对码", { exact: true }).waitFor({state:"hidden"});
    await showDisconnectedBots(page); await waitForClientOnline(page); await selectConversation(page, chat.title);
    const card = page.locator('[data-message-id="goal-reply"] .native-run');
    const dock = page.locator(".goal-dock"), header = dock.locator(".run-plan-dock-header");
    const stop = dock.locator(".goal-dock-stop");
    await expect(header).toHaveAttribute("aria-expanded", "false");
    await expect(card).not.toContainText("🎯");
    await expect(card).not.toContainText(objective);
    await expect(card.locator(".goal-toggle,.run-stop")).toHaveCount(0);
    await expect(card.locator(".run-process-trigger")).toBeVisible();
    await expect(dock.locator(".goal-mark")).toHaveClass(/is-live/);
    expect(await dock.locator(".goal-mark").evaluate(el => el.getAnimations({subtree:true}).length)).toBeGreaterThan(0);
    await expect(stop).toBeVisible();
    await expect(page.locator(".run-plan-dock")).toHaveCount(1);
    await expect(card.locator(".run-plan-card")).toHaveCount(0);
    const manage = page.getByRole("button", { name: "管理待执行消息，共 2 条", exact: true });
    await expect(manage).toHaveCount(1);
    await expect(manage).toHaveText("待执行 2");
    await expect(header).toContainText("1/3");
    expect((await dock.boundingBox())!.height).toBeLessThan(50);
    expect(await dock.evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1);
    await page.screenshot({path: info.outputPath("goal-small.png")});
    await manage.click();
    await expect(page.getByRole("dialog", { name: "待执行消息", exact: true })).toBeVisible();
    await page.getByRole("button", { name: "关闭待执行消息", exact: true }).click();
    await header.focus(); await page.keyboard.press("Enter");
    await expect(header).toHaveAttribute("aria-expanded", "true");
    await expect(dock.locator(".goal-dock-objective")).toHaveText(objective);
    await expect(dock).toContainText("检查手机窄屏布局");
    await expect(dock.locator(".goal-dock-queue li")).toHaveText(["检查侧边栏的间距", "已暂停 · 整理验收记录"]);
    await expect(dock).not.toContainText("/goal resume");
    await header.blur();
    await expect.poll(() => header.locator(".run-plan-chevron").evaluate(el => getComputedStyle(el).transform)).toBe("none");
    await page.screenshot({path: info.outputPath("goal-open.png")});
    await publish("working"); await expect(card).toHaveAttribute("data-phase","working");
    await expect(header).toHaveAttribute("aria-expanded","true");
    await header.click();
    await publish("waiting_approval", "请确认下一步。");
    await expect(card).toHaveAttribute("data-phase","waiting_approval");
    await expect(card.getByText("请确认下一步。")).toBeVisible();
    await expect(dock.locator(".goal-mark")).toHaveClass(/is-waiting/);
    expect(await dock.locator(".goal-mark").evaluate(el => el.getAnimations({ subtree: true }).length)).toBe(0);
    await expect(stop).toBeVisible();
    await expect(header).toHaveAttribute("aria-expanded","false");
    await publish("done","保留这段回复和 🎯 正文。");
    await expect(page.locator(".run-plan-dock")).toHaveCount(0);
    const toggle = card.locator(".goal-toggle");
    await expect(card.getByText("保留这段回复和 🎯 正文。")).toBeVisible();
    await expect(toggle.locator(".goal-status")).toHaveText("本轮已回复");
    await expect(card.getByText("还有一个后台任务。", { exact: true })).toBeVisible();
    await expect(stop).toHaveCount(0);
    await expect(card.locator(".run-process-trigger")).toBeVisible();
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await toggle.click();
    await expect(card.locator(".goal-objective")).toHaveText(objective);
  } finally { await page.close(); await hub.close(); await rm(root, {recursive:true,force:true}); }
});

test("stopping the goal targets its current run only and keeps the ordinary reply and draft", async ({page}) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "goal-stop-"));
  const hub = await HubServer.start({ stateDir: root, clientDir: path.resolve("dist") });
  try {
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,engine,online) VALUES('alpha','目标助手','fixture','codex',1)");
    Object.assign(hub, { supportsGoalStop: () => true });
    const chat = await hub.store.createConversation("owner", ["alpha"], "定向停止", "goal_stop");
    const other = await hub.store.createConversation("owner", ["alpha"], "普通对话", "another");
    const prompt = (await hub.store.sendMessage("owner", { conversationId: chat.id, clientMsgId: "prompt", text: "/goal resume", attachments: [] })).message;
    const controls: unknown[] = [];
    const rpc = hub as unknown as { callBot: (bot: string, method: string, params: unknown) => Promise<unknown> };
    const call = rpc.callBot.bind(hub);
    let accept = false;
    rpc.callBot = async (bot, method, input) => {
      if (method !== "goal.stop" && method !== "stop") return call(bot, method, input);
      controls.push({bot, method, input});
      return { stopped: accept };
    };
    const startedAt = Date.now();
    let revision = 0;
    const publish = (id: string, phase: RunSummary["phase"], goal = true) => {
      const ended = phase === "done" || phase === "interrupted";
      return hub.store.publishBotMessage("alpha", {id, conversationId: chat.id, replyTo: prompt.id,
        status: ended ? "complete" : "streaming", blocks: [{type: "card", elements: [
          {type: "markdown", text: "运行状态"},
          {type: "markdown", ...(goal ? { id: "run_goal_banner" } : {}), text: "🎯 **目标:** 检查草稿"},
        ], extra: {nativeRun: {version: 1, id: "run_" + id, revision: ++revision, phase, startedAt,
          updatedAt: Date.now(), ...(ended ? { endedAt: Date.now() } : {}), count: 2, completed: 0, failed: 0, truncated: false}}}]});
    };
    await publish("ordinary", "working", false);
    await page.goto(hub.url); await preparePairing(page, hub); await page.getByRole("button", {name: "配对此设备", exact: true}).click();
    await hub.auth.approve(await page.getByLabel("配对码", {exact: true}).innerText(), "local-owner");
    await page.getByLabel("配对码", {exact: true}).waitFor({state: "hidden"});
    await showDisconnectedBots(page); await waitForClientOnline(page); await selectConversation(page, chat.title);
    const dock = page.locator(".goal-dock:visible"), stop = dock.locator(".goal-dock-stop");
    const draft = page.locator(".conversation-main:visible .composer textarea:visible").first();
    await expect(page.locator('[data-message-id="ordinary"]')).toBeVisible();
    await expect(dock).toHaveCount(0);
    await publish("one", "thinking");
    await dock.locator(".run-plan-dock-header").click();
    await selectConversation(page, other.title);
    await expect(dock).toHaveCount(0);
    await selectConversation(page, chat.title);
    await draft.fill("保留我的草稿");
    await stop.click();
    await expect(dock.getByRole("status")).toContainText("目标状态已变化");
    await expect(stop).toBeEnabled();
    await publish("one", "interrupted");
    await expect(dock).toHaveCount(0);
    accept = true;
    await publish("two", "working");
    await expect(dock.getByRole("status")).toHaveCount(0);
    await stop.click();
    await expect(stop).toBeDisabled();
    await expect.poll(() => controls).toEqual(["one","two"].map(id => ({bot: "alpha", method: "goal.stop", input: {conversationId: chat.id, runId: "run_" + id}})));
    await publish("two", "interrupted");
    await expect(dock).toHaveCount(0);
    await expect(page.locator('[data-message-id="ordinary"] .native-run')).toHaveAttribute("data-phase", "working");
    await expect(draft).toHaveValue("保留我的草稿");
    // A reconnect to a legacy worker must not take away the original stop.
    Object.assign(hub, { supportsGoalStop: () => false });
    await publish("ordinary", "done", false);
    await publish("legacy", "working");
    await page.reload();
    await waitForClientOnline(page);
    await selectConversation(page, chat.title);
    await expect(page.locator('[data-message-id="legacy"] .goal-toggle')).toBeVisible();
    await expect(page.getByRole("button", { name: "停止当前轮次", exact: true }).first()).toBeVisible();
    await expect(dock).toHaveCount(0);
  } finally { await page.close(); await hub.close(); await rm(root, {recursive: true, force: true}); }
});
