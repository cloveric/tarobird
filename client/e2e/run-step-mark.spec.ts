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
