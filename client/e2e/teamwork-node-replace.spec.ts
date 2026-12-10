import { expect, test } from "@playwright/test";
import path from "node:path";
import { createServer } from "./fixtures/vite.js";

test.use({ serviceWorkers: "block" });

test.describe("Team work in-place node Agent replacement (Scheme A)", () => {
  let server: Awaited<ReturnType<typeof createServer>>;
  let baseUrl = "";

  test.beforeAll(async () => {
    server = await createServer({
      optimizeDeps: { entries: ["e2e/fixtures/teamwork-canvas.tsx"] },
      server: { port: 0, host: "127.0.0.1", hmr: false },
    });
    await server.listen();
    baseUrl = `${server.resolvedUrls!.local[0]}e2e/fixtures/teamwork-canvas.html`;
  });

  test.afterAll(async () => {
    await server.close();
  });

  test("clicks node avatar/name to swap to cross-host Bot & existing conversation, keeps role and edges, and supports Undo", async ({ page }) => {
    const errors: string[] = [];
    page.on("pageerror", err => errors.push(err.message));

    await page.goto(`${baseUrl}?seeded=1&idle=1&srvOffline=1`);
    await expect(page.locator(".teamwork-node")).toHaveCount(4);
    await expect(page.locator(".teamwork-edge-pill")).toHaveCount(4);

    const saveBtn = page.getByRole("button", { name: "保存", exact: true });
    await expect(saveBtn).toBeDisabled();

    const node = page.locator('.teamwork-node[data-node-id="node_mac_arch"]');
    const identity = node.locator(".teamwork-node-identity");
    await expect(identity).toBeEnabled();
    await expect(identity.locator(".teamwork-node-copy strong")).toHaveText("架构方案评审");
    await expect(node.locator(".teamwork-node-role")).toHaveText("输出改动清单与验收标准");

    // Hovering reveals the subtle Replace cue.
    await identity.hover();
    await expect(identity.locator(".teamwork-node-replace-cue")).toBeVisible();

    // Clicking the identity area opens the node-anchored popover inside viewport bounds.
    await identity.click();
    const dialog = page.getByRole("dialog", { name: "替换节点 Agent" });
    await expect(dialog).toBeVisible();
    await expect(dialog).toBeInViewport({ ratio: 0.98 });
    const box = (await dialog.boundingBox())!;
    const vp = page.viewportSize()!;
    expect(box.x).toBeGreaterThanOrEqual(0);
    expect(box.y).toBeGreaterThanOrEqual(0);
    expect(box.x + box.width).toBeLessThanOrEqual(vp.width);
    expect(box.y + box.height).toBeLessThanOrEqual(vp.height);

    // Offline Host (Cloud Server) is excluded; current conversation is marked 当前.
    await expect(dialog.getByText("Cloud Server")).toHaveCount(0);
    const currentOpt = dialog.locator('[role="option"][data-current="true"]');
    await expect(currentOpt).toHaveCount(1);
    await expect(currentOpt).toContainText("架构方案评审");
    await expect(currentOpt).toContainText("当前");

    // Clicking the already-current agent is a no-op (closes cleanly, stays clean/saved).
    await currentOpt.click();
    await expect(dialog).toBeHidden();
    await expect(saveBtn).toBeDisabled();

    // Escape closes without changes.
    await identity.click();
    await expect(dialog).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(dialog).toBeHidden();
    await expect(identity).toBeFocused();
    await expect(saveBtn).toBeDisabled();

    // Outside click closes without changes.
    await identity.click();
    await expect(dialog).toBeVisible();
    await page.locator(".teamwork-topbar").click({ position: { x: 10, y: 10 } });
    await expect(dialog).toBeHidden();

    // Swap Conversation -> Cross-Host Bot (Build PC / Claude 构建审阅).
    await identity.click();
    await expect(dialog).toBeVisible();
    await dialog.getByRole("tab", { name: /新建 Bot 对话/ }).click();
    const search = dialog.getByRole("combobox", { name: "搜索全网 Bot、会话或主机…" });
    await search.fill("Build Claude");
    const botOption = dialog.getByRole("option").filter({ hasText: "Claude 构建审阅" });
    await expect(botOption).toHaveCount(1);
    await botOption.click();
    await expect(dialog).toBeHidden();

    // Verify card updated in place: new host, new bot, fresh Bot mode (conversationId cleared -> no 对话 button).
    await expect(node.locator(".teamwork-node-host")).toContainText("Build PC");
    await expect(identity.locator(".teamwork-node-copy strong")).toHaveText("Claude 构建审阅");
    await expect(identity.locator(".teamwork-node-copy small")).toContainText("新建对话");
    await expect(node.getByRole("button", { name: "对话", exact: true })).toHaveCount(0);

    // Role and all 4 edges with task prompts remain completely intact!
    await expect(node.locator(".teamwork-node-role")).toHaveText("输出改动清单与验收标准");
    await expect(page.locator(".teamwork-edge-pill")).toHaveCount(4);
    await expect(page.locator(".teamwork-edge-pill").filter({ hasText: "按架构清单跑完 Windows 构建和回归测试" })).toHaveCount(1);
    await expect(page.locator(".teamwork-edge-pill").filter({ hasText: "汇总构建测试结果" })).toHaveCount(1);
    // Even the edge to the offline Cloud Server node keeps its task prompt intact in the edge inspector.
    await page.locator(".teamwork-edge-pill").filter({ hasText: "连接已断开" }).first().click();
    await expect(page.getByRole("region", { name: "连线任务安排" }).locator("textarea")).toHaveValue("分析最新基准延迟与吞吐变化");
    await expect(saveBtn).toBeEnabled();

    // Swap Bot -> Existing conversation (Studio Mac / 发布说明汇总).
    await identity.click();
    await expect(dialog).toBeVisible();
    await dialog.getByRole("tab", { name: /已有会话/ }).click();
    await dialog.getByRole("combobox", { name: "搜索全网 Bot、会话或主机…" }).fill("发布说明");
    const chatOption = dialog.getByRole("option").filter({ hasText: "发布说明汇总" });
    await expect(chatOption).toHaveCount(1);
    await chatOption.click();
    await expect(dialog).toBeHidden();

    await expect(node.locator(".teamwork-node-host")).toContainText("Studio Mac");
    await expect(identity.locator(".teamwork-node-copy strong")).toHaveText("发布说明汇总");
    await expect(identity.locator(".teamwork-node-copy small")).toContainText("Kimi 总结员");
    await expect(identity.locator(".teamwork-node-copy small")).toContainText("已有会话");
    await expect(node.getByRole("button", { name: "对话", exact: true })).toHaveCount(1);
    await expect(node.locator(".teamwork-node-role")).toHaveText("输出改动清单与验收标准");
    await expect(page.locator(".teamwork-edge-pill")).toHaveCount(4);

    // Keyboard Undo immediately after swapping restores previous agent (Build PC / Claude 构建审阅).
    const undoShortcut = process.platform === "darwin" ? "Meta+z" : "Control+z";
    await page.keyboard.press(undoShortcut);
    await expect(identity.locator(".teamwork-node-copy strong")).toHaveText("Claude 构建审阅");
    await expect(node.locator(".teamwork-node-host")).toContainText("Build PC");

    // Second Undo restores original agent (Studio Mac / 架构方案评审).
    await page.keyboard.press(undoShortcut);
    await expect(identity.locator(".teamwork-node-copy strong")).toHaveText("架构方案评审");
    await expect(node.locator(".teamwork-node-host")).toContainText("Studio Mac");
    await expect(page.locator(".teamwork-edge-pill")).toHaveCount(4);

    expect(errors).toEqual([]);
  });

  test("dragging a node starting from its avatar/name moves the card without opening the replacement picker", async ({ page }) => {
    await page.goto(`${baseUrl}?seeded=1&idle=1&srvOffline=1`);
    const node = page.locator('.teamwork-node[data-node-id="node_mac_arch"]');
    const identity = node.locator(".teamwork-node-identity");
    const box = (await identity.boundingBox())!;
    const initialLeft = await node.evaluate(el => el.style.left);

    // Drag directly from the identity button well past the 4px threshold.
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    await page.mouse.down();
    await page.mouse.move(box.x + box.width / 2 + 80, box.y + box.height / 2 + 30, { steps: 8 });
    await page.mouse.up();

    await expect.poll(() => node.evaluate(el => el.style.left)).not.toBe(initialLeft);
    await expect(page.getByRole("dialog", { name: "替换节点 Agent" })).toHaveCount(0);

    // A subsequent intentional click opens the picker cleanly.
    await identity.click();
    await expect(page.getByRole("dialog", { name: "替换节点 Agent" })).toBeVisible();
  });

  test("disables replacement while a run is active and auto-closes when a run starts", async ({ page }) => {
    // Seeded fixture has an active running run.
    await page.goto(`${baseUrl}?seeded=1&srvOffline=1`);
    const runningIdentity = page.locator('.teamwork-node[data-node-id="node_mac_arch"] .teamwork-node-identity');
    await expect(runningIdentity).toBeDisabled();
    await expect(runningIdentity.locator(".teamwork-node-replace-cue")).toHaveCount(0);
    await page.locator('.teamwork-node[data-node-id="node_mac_arch"]').click({ force: true });
    await expect(page.getByRole("dialog", { name: "替换节点 Agent" })).toHaveCount(0);

    // Live fixture starts idle -> transitions to running -> transitions to stopped.
    await page.goto(`${baseUrl}?liveRun=1&stopReceipt=1`);
    const liveIdentity = page.locator('.teamwork-node[data-node-id="node_mac_arch"] .teamwork-node-identity');
    await expect(liveIdentity).toBeEnabled();
    await liveIdentity.click();
    await expect(page.getByRole("dialog", { name: "替换节点 Agent" })).toBeVisible();

    // Start run -> picker closes & identity becomes disabled.
    await page.getByLabel("Team work 总任务目标").fill("Verify running disables swap");
    await page.getByRole("button", { name: "开始执行" }).click();
    await expect(page.getByRole("button", { name: "停止", exact: true })).toBeVisible();
    await expect(page.getByRole("dialog", { name: "替换节点 Agent" })).toHaveCount(0);
    await expect(liveIdentity).toBeDisabled();

    // Stop run -> identity becomes enabled again.
    await page.getByRole("button", { name: "停止", exact: true }).click();
    await expect(page.getByRole("button", { name: "停止", exact: true })).toHaveCount(0);
    await expect(liveIdentity).toBeEnabled();
  });

  test("opens a clean bottom sheet on a 390px phone viewport and swaps in place", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto(`${baseUrl}?seeded=1&idle=1&srvOffline=1`);
    await page.getByRole("button", { name: "收起左侧会话栏" }).click();

    const node = page.locator('.teamwork-node[data-node-id="node_mac_arch"]');
    const identity = node.locator(".teamwork-node-identity");
    await identity.click();

    const dialog = page.getByRole("dialog", { name: "替换节点 Agent" });
    await expect(dialog).toBeVisible();
    await expect(dialog).toHaveClass(/is-sheet/);
    await expect(page.locator(".teamwork-replace-backdrop")).toBeVisible();

    await expect.poll(async () => {
      const box = await dialog.boundingBox();
      return box ? { x: box.x, right: box.x + box.width, bottom: box.y + box.height } : null;
    }).toMatchObject({ x: expect.any(Number), right: expect.any(Number), bottom: expect.any(Number) });
    await expect.poll(async () => (await dialog.boundingBox())!.y + (await dialog.boundingBox())!.height).toBeLessThanOrEqual(844);
    const box = (await dialog.boundingBox())!;
    expect(box.x).toBeGreaterThanOrEqual(0);
    expect(box.x + box.width).toBeLessThanOrEqual(390);
    expect(box.y + box.height).toBeLessThanOrEqual(844);

    await dialog.getByRole("tab", { name: /新建 Bot 对话/ }).click();
    await dialog.getByRole("option").filter({ hasText: "Kimi 总结员" }).click();
    await expect(dialog).toBeHidden();
    await expect(identity.locator(".teamwork-node-copy strong")).toHaveText("Kimi 总结员");
    await expect(page.locator(".teamwork-edge-pill")).toHaveCount(4);
  });

  for (const locale of [
    {
      lang: "en",
      dialogName: "Replace node Agent",
      cue: "Replace",
      botTab: /New Bot chat/,
      chatTab: /Existing session/,
      searchLabel: "Search Bots, conversations, or hosts…",
      currentBadge: "Active",
    },
    {
      lang: "ja",
      dialogName: "ノードの Agent を変更",
      cue: "変更",
      botTab: /新規 Bot 会話/,
      chatTab: /既存のセッション/,
      searchLabel: "Bot・会話・ホストを検索…",
      currentBadge: "アクティブ",
    },
  ] as const) {
    test(`renders complete localized UI and swaps cleanly in ${locale.lang}`, async ({ page }) => {
      await page.goto(`${baseUrl}?seeded=1&idle=1&srvOffline=1&lang=${locale.lang}`);
      const node = page.locator('.teamwork-node[data-node-id="node_mac_arch"]');
      const identity = node.locator(".teamwork-node-identity");
      await expect(identity.locator(".teamwork-node-replace-cue")).toHaveText(locale.cue);

      await identity.click();
      const dialog = page.getByRole("dialog", { name: locale.dialogName });
      await expect(dialog).toBeVisible();
      await expect(dialog.getByRole("tab", { name: locale.botTab })).toBeVisible();
      await expect(dialog.getByRole("tab", { name: locale.chatTab })).toBeVisible();
      await expect(dialog.getByRole("combobox", { name: locale.searchLabel })).toBeVisible();
      await expect(dialog.locator('[role="option"][data-current="true"]')).toContainText(locale.currentBadge);

      await dialog.getByRole("tab", { name: locale.botTab }).click();
      await dialog.getByRole("option").filter({ hasText: "Claude 构建审阅" }).click();
      await expect(dialog).toBeHidden();
      await expect(identity.locator(".teamwork-node-copy strong")).toHaveText("Claude 构建审阅");
      await expect(page.locator(".teamwork-edge-pill")).toHaveCount(4);
    });
  }

  test("captures zh, en, ja, dark and mobile screenshots for visual QA", async ({ page }) => {
    const outDir = process.env.TEAMWORK_QA_DIR;
    test.skip(!outDir, "Requires TEAMWORK_QA_DIR");

    for (const [name, query] of [
      ["replace-zh-light.png", "?seeded=1&idle=1&srvOffline=1&theme=light&lang=zh"],
      ["replace-zh-dark.png", "?seeded=1&idle=1&srvOffline=1&theme=dark&lang=zh"],
      ["replace-en-light.png", "?seeded=1&idle=1&srvOffline=1&theme=light&lang=en"],
      ["replace-ja-light.png", "?seeded=1&idle=1&srvOffline=1&theme=light&lang=ja"],
    ] as const) {
      await page.setViewportSize({ width: 1280, height: 800 });
      await page.goto(`${baseUrl}${query}`);
      const identity = page.locator('.teamwork-node[data-node-id="node_mac_arch"] .teamwork-node-identity');
      await identity.click();
      await page.waitForTimeout(200);
      await page.screenshot({ path: path.join(outDir!, name) });
    }

    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto(`${baseUrl}?seeded=1&idle=1&srvOffline=1&theme=light&lang=zh`);
    await page.getByRole("button", { name: "收起左侧会话栏" }).click();
    await page.locator('.teamwork-node[data-node-id="node_mac_arch"] .teamwork-node-identity').click();
    await page.waitForTimeout(200);
    await page.screenshot({ path: path.join(outDir!, "replace-mobile-390.png") });
  });
});
