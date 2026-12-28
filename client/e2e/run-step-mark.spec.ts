import { preparePairing } from "./fixtures/pairing-invite.js";
import { test, expect } from "@playwright/test";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import type { RunSummary } from "../../src/client-protocol/run.js";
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
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online) VALUES('alpha','目标助手','fixture',1)");
    const chat = await hub.store.createConversation("owner", ["alpha"], "目标样例", "goals");
    const prompt = (await hub.store.sendMessage("owner", { conversationId: chat.id, clientMsgId: "prompt", text: "/goal resume", attachments: [] })).message;
    const startedAt = Date.now() - 140000;
    const objective = "检查项目里的每一处排版和交互，在不同窗口、平台、语言和主题中逐项确认。".repeat(3);
    let revision = 0;
    const publish = (phase: RunSummary["phase"], answer = "") => hub.store.publishBotMessage("alpha", {
      id: "goal-reply", conversationId: chat.id, replyTo: prompt.id, status: phase === "done" ? "complete" : "streaming",
      blocks: [{ type: "card", elements: [
        { type: "markdown", text: "运行状态" },
        { type: "markdown", id: "run_goal_banner", text: "🎯 **目标:** " + objective },
        ...(phase === "done" ? [{ type: "markdown" as const, id: "run_background_note", text: "还有一个后台任务。" }] : []),
        ...(answer ? [{ type: "markdown" as const, text: answer }] : [])
      ], extra: { nativeRun: { id: "g1", version: 1, revision: ++revision, phase, startedAt, updatedAt: Date.now(),
        ...(phase === "done" ? { endedAt: Date.now() } : {}), count: 2, completed: 0, failed: 0, truncated: false } } }]
    });
    await publish("thinking");
    await page.goto(hub.url); await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
    await page.getByLabel("配对码", { exact: true }).waitFor({state:"hidden"});
    await showDisconnectedBots(page); await waitForClientOnline(page); await selectConversation(page, chat.title);
    const card = page.locator('[data-message-id="goal-reply"] .native-run');
    const toggle = card.locator(".goal-toggle"), stop = card.locator(".run-stop");
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await expect(card).not.toContainText("🎯");
    await expect(toggle.locator(".goal-mark")).toHaveClass(/is-live/);
    expect(await toggle.locator(".goal-mark").evaluate(el => el.getAnimations({subtree:true}).length)).toBeGreaterThan(0);
    expect(await toggle.locator(".goal-status").evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1);
    await expect(stop).toBeVisible();
    expect((await card.boundingBox())!.height).toBeLessThan(68);
    expect(await card.evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1);
    await card.screenshot({path: info.outputPath("goal-small.png")});
    await toggle.focus(); await page.keyboard.press("Enter");
    await expect(toggle).toHaveAttribute("aria-expanded", "true");
    await expect(card).toContainText(objective);
    await expect(card.locator(".run-process-trigger")).toBeVisible();
    await card.screenshot({path: info.outputPath("goal-open.png")});
    await publish("working"); await expect(card).toHaveAttribute("data-phase","working");
    await expect(toggle).toHaveAttribute("aria-expanded","true");
    await toggle.click();
    await publish("waiting_approval", "请确认下一步。");
    await expect(card).toHaveAttribute("data-phase","waiting_approval");
    await expect(card.getByText("请确认下一步。")).toBeVisible();
    await expect(toggle.locator(".goal-mark")).toHaveClass(/is-waiting/);
    expect(await toggle.locator(".goal-mark").evaluate(el => el.getAnimations({ subtree: true }).length)).toBe(0);
    await expect(stop).toBeVisible();
    await expect(toggle).toHaveAttribute("aria-expanded","false");
    await publish("done","保留这段回复和 🎯 正文。");
    await expect(card.getByText("保留这段回复和 🎯 正文。")).toBeVisible();
    await expect(toggle.locator(".goal-status")).toHaveText("本轮已回复");
    await expect(card.getByText("还有一个后台任务。", { exact: true })).toBeVisible();
    await expect(stop).toHaveCount(0);
    await expect(card.locator(".run-process-trigger")).toBeVisible();
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
  } finally { await page.close(); await hub.close(); await rm(root, {recursive:true,force:true}); }
});
