import { expect, test, type Page } from "@playwright/test";
import { createServer } from "./fixtures/vite.js";

test.use({ serviceWorkers: "block" });

interface CapturedSubmit {
  host: string;
  frame: {
    v: number;
    type: string;
    conversationId: string;
    messageId: string;
    actionId: string;
    values: Record<string, unknown>;
    clientActionId: string;
  };
}

async function captureSubmits(page: Page) {
  await page.addInitScript(() => {
    const list: unknown[] = [];
    Object.assign(window, { teamworkInlineSubmits: list });
    window.addEventListener("teamwork-inline-submit", event => {
      list.push((event as CustomEvent).detail);
    });
  });
  return () =>
    page.evaluate(
      () =>
        (window as unknown as { teamworkInlineSubmits: CapturedSubmit[] })
          .teamworkInlineSubmits,
    );
}

const LOCALE_LABELS = {
  zh: {
    oneWaiting: "1 个节点在等你",
    twoWaiting: "2 个节点在等你",
    drawerLabel: "待你处理的节点",
    next: "下一题",
    submit: "提交",
    openConversation: "打开对话",
    handled: "已处理",
    answerNow: "立即回答",
  },
  en: {
    oneWaiting: "1 node waiting for you",
    twoWaiting: "2 nodes waiting for you",
    drawerLabel: "Nodes waiting for your response",
    next: "Next",
    submit: "Submit",
    openConversation: "Open conversation",
    handled: "Handled",
    answerNow: "Answer",
  },
  ja: {
    oneWaiting: "1 件のノードが回答待ち",
    twoWaiting: "2 件のノードが回答待ち",
    drawerLabel: "対応待ちのノード",
    next: "次へ",
    submit: "送信",
    openConversation: "会話を開く",
    handled: "対応済み",
    answerNow: "回答する",
  },
} as const;

test.describe("Team work inline question & confirmation answering (Scheme C)", () => {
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

  for (const [lang, viewport] of [
    ["zh", { width: 1280, height: 820 }],
    ["en", { width: 1280, height: 820 }],
    ["ja", { width: 1280, height: 820 }],
    ["zh", { width: 390, height: 844 }],
    ["en", { width: 390, height: 844 }],
    ["ja", { width: 390, height: 844 }],
  ] as const) {
    const isPhone = viewport.width <= 400;
    const labels = LOCALE_LABELS[lang];

    test(`answers multi-question + free-text inline and keeps Open conversation (${lang}, ${isPhone ? "phone 390px" : "desktop"})`, async ({
      page,
    }) => {
      const errors: string[] = [];
      page.on("pageerror", err => errors.push(err.message));
      const readSubmits = await captureSubmits(page);

      await page.setViewportSize(viewport);
      const theme = lang === "en" ? "&theme=dark" : "";
      await page.goto(`${baseUrl}?inlineQuestions=1&lang=${lang}${theme}`);

      // Top waiting pill is visible right inside the viewport on both desktop and 390px phone.
      const waitingPill = page.getByRole("button", { name: labels.oneWaiting });
      await expect(waitingPill).toBeVisible();
      const pillBox = (await waitingPill.boundingBox())!;
      expect(pillBox.x).toBeGreaterThanOrEqual(0);
      expect(pillBox.x + pillBox.width).toBeLessThanOrEqual(viewport.width + 0.5);

      // Click the top pill to open the inline question drawer without leaving Team work.
      await waitingPill.click();
      await expect(page.getByTestId("opened-conv")).toHaveCount(0);

      const drawer = page.getByRole("complementary", { name: labels.drawerLabel });
      await expect(drawer).toBeVisible();
      await expect(drawer).toContainText("Studio Mac · Codex 架构师");

      // Active waiting pill keeps high-contrast solid amber background + white text even while hovered.
      await waitingPill.hover();
      await expect.poll(() =>
        waitingPill.evaluate(el => {
          const style = getComputedStyle(el);
          return { bg: style.backgroundColor, color: style.color };
        }),
      ).toEqual({ bg: "rgb(217, 119, 6)", color: "rgb(255, 255, 255)" });

      if (!isPhone) {
        // Focusing the waiting node waits for post-drawer layout so the node stays completely clear of the drawer.
        await expect.poll(async () => {
          const nodeBox = await page.locator('.teamwork-node[data-node-id="node_mac_arch"]').boundingBox();
          const drawerBox = await drawer.boundingBox();
          return !!nodeBox && !!drawerBox && nodeBox.x + nodeBox.width <= drawerBox.x + 1;
        }).toBe(true);
      }

      // Secondary "Open conversation" button stays visible and accessible beside the card.
      const openConvBtn = drawer.getByRole("button", { name: labels.openConversation });
      await expect(openConvBtn).toBeVisible();

      if (isPhone) {
        const drawerBox = (await drawer.boundingBox())!;
        expect(drawerBox.x).toBeGreaterThanOrEqual(0);
        expect(drawerBox.x + drawerBox.width).toBeLessThanOrEqual(viewport.width + 0.5);
      }

      // Question 1 (single-select): choose option 1 ("60 秒精剪版") and advance to Question 2.
      await expect(drawer.getByText("主视频希望多长？")).toBeVisible();
      await drawer.getByLabel("60 秒精剪版").check();
      await drawer.getByRole("button", { name: labels.next }).click();

      // Question 2 (multi-select + free-text): check two options AND enter custom free-text.
      await expect(drawer.getByText("需要包含哪些画面风格？")).toBeVisible();
      await drawer.getByLabel("信息图动画").check();
      await drawer.getByLabel("手绘分镜").check();
      const freeText = drawer.locator('textarea[name="q1_other"]');
      await freeText.fill("结尾加 3 秒定版字幕");

      // Verify Open conversation works as secondary escape hatch (before/after answering).
      await openConvBtn.click();
      await expect(page.getByTestId("opened-conv")).toHaveText("host_mac:conv_arch");

      // Submit answers via real owner interaction.submit directly inside Team work!
      const submitBtn = drawer.getByRole("button", { name: labels.submit });
      if (isPhone) {
        const btnBox = (await submitBtn.boundingBox())!;
        expect(btnBox.x + btnBox.width).toBeLessThanOrEqual(viewport.width + 0.5);
      }
      await submitBtn.click();

      await expect.poll(async () => (await readSubmits()).length).toBe(1);
      const sent = (await readSubmits())[0]!;
      expect(sent.host).toBe("mac");
      expect(sent.frame).toMatchObject({
        v: 1,
        type: "interaction.submit",
        conversationId: "conv_arch",
        messageId: "msg_inline_q1",
        actionId: "act_inline_submit_q1",
        values: {
          q0: "0",
          q0_other: "",
          q1: ["0", "2"],
          q1_other: "结尾加 3 秒定版字幕",
        },
      });

      // Waiting pill clears and drawer shows calm Handled state.
      await expect(page.getByRole("button", { name: labels.oneWaiting })).toHaveCount(0);
      await expect(drawer.getByText(labels.handled, { exact: true }).first()).toBeVisible();
      expect(errors).toEqual([]);
    });
  }

  test("handles a multi-node cross-Host queue (question + confirmation) and auto-advances smoothly", async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on("pageerror", err => errors.push(err.message));
    const readSubmits = await captureSubmits(page);

    await page.setViewportSize({ width: 1280, height: 820 });
    await page.goto(`${baseUrl}?inlineQuestions=1&multiWaiting=1`);

    // 2 waiting nodes across Studio Mac and Build PC.
    const twoPill = page.getByRole("button", { name: "2 个节点在等你" });
    await expect(twoPill).toBeVisible();

    // Node card cue opens the inline panel directly without leaving Team work.
    const firstNode = page.locator('.teamwork-node[data-node-id="node_mac_arch"]');
    await expect(firstNode).toContainText("等你回答");
    await firstNode.getByRole("button", { name: "立即回答" }).click();
    await expect(page.getByTestId("opened-conv")).toHaveCount(0);

    const drawer = page.getByRole("complementary", { name: "待你处理的节点" });
    await expect(drawer).toBeVisible();
    await expect(drawer.getByRole("tab")).toHaveCount(2);

    // Answer Node 1's multi-question form.
    await drawer.getByLabel("3 分钟深度版").check();
    await drawer.getByRole("button", { name: "下一题" }).click();
    await drawer.getByLabel("实拍穿插").check();
    await drawer.getByRole("button", { name: "提交" }).click();

    await expect.poll(async () => (await readSubmits()).length).toBe(1);
    expect((await readSubmits())[0]!.frame.messageId).toBe("msg_inline_q1");

    // Top badge decrements to "1 个节点在等你" and drawer auto-advances to Node 2's confirmation card!
    await expect(page.getByRole("button", { name: "1 个节点在等你" })).toBeVisible();
    await expect(drawer).toContainText("Build PC · Claude 构建审阅");
    await expect(drawer).toContainText("即将发布视频成片到公开频道");

    const allowBtn = drawer.getByRole("button", { name: "允许此次" });
    const denyBtn = drawer.getByRole("button", { name: "拒绝" });
    await expect(allowBtn).toBeVisible();
    await expect(denyBtn).toBeVisible();

    // Owner confirms Node 2 directly in Team work.
    await allowBtn.click();
    await expect.poll(async () => (await readSubmits()).length).toBe(2);
    expect((await readSubmits())[1]).toMatchObject({
      host: "win",
      frame: {
        type: "interaction.submit",
        conversationId: "conv_build",
        messageId: "msg_inline_appr2",
        actionId: "act_inline_allow_publish",
      },
    });

    // Both nodes resolved -> top badge disappears completely.
    await expect(page.getByRole("button", { name: /个节点在等你/ })).toHaveCount(0);
    await expect(drawer.getByText("已处理", { exact: true }).first()).toBeVisible();
    expect(errors).toEqual([]);
  });

  test("handles offline Host safely (disabled controls + note) and external resolution without double-submitting", async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on("pageerror", err => errors.push(err.message));
    const readSubmits = await captureSubmits(page);

    await page.setViewportSize({ width: 1280, height: 820 });
    await page.goto(`${baseUrl}?inlineQuestions=1&multiWaiting=1&offlineWin=1`);

    await page.getByRole("button", { name: "2 个节点在等你" }).click();
    const drawer = page.getByRole("complementary", { name: "待你处理的节点" });
    await expect(drawer).toBeVisible();

    // Switch to the offline Build PC node -> controls must be disabled with a clear offline notice.
    await drawer.getByRole("tab", { name: /Windows 编译测试/ }).click();
    await expect(drawer).toContainText("主机「Build PC」当前离线");
    await expect(drawer.getByRole("button", { name: "允许此次" })).toBeDisabled();
    await expect(drawer.getByRole("button", { name: "拒绝" })).toBeDisabled();
    expect(await readSubmits()).toHaveLength(0);

    // Switch back to Studio Mac node, then simulate answering it from another device!
    await drawer.getByRole("tab", { name: /架构方案评审/ }).click();
    await expect(drawer.getByText("主视频希望多长？")).toBeVisible();

    await page.evaluate(() => {
      window.dispatchEvent(
        new CustomEvent("teamwork-inline-external-resolve", {
          detail: { host: "mac", conversationId: "conv_arch", messageId: "msg_inline_q1" },
        }),
      );
    });

    // Waiting count drops immediately from 2 to 1 and auto-advances or marks handled cleanly, with zero submits sent!
    await expect(page.getByRole("button", { name: "1 个节点在等你" })).toBeVisible();
    await drawer.getByRole("tab", { name: /架构方案评审/ }).click();
    await expect(drawer.getByText("已处理", { exact: true }).first()).toBeVisible();
    await expect(drawer.getByRole("button", { name: "提交" })).toHaveCount(0);
    expect(await readSubmits()).toHaveLength(0);
    expect(errors).toEqual([]);
  });

  test("pauses a live pause_branch orchestrator run, answers inline via interaction.submit, and resumes downstream execution", async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on("pageerror", err => errors.push(err.message));
    const readSubmits = await captureSubmits(page);

    await page.setViewportSize({ width: 1280, height: 820 });
    await page.goto(`${baseUrl}?liveRun=1`);

    // Select pause_branch policy before starting the live cross-host run.
    await page.getByLabel("AskUserQuestion 策略").selectOption("pause_branch");
    await page.getByLabel("Team work 总任务目标").fill("验证暂停分支并在画布内直接回答后继续执行");
    await page.getByRole("button", { name: "开始执行" }).click();

    // Node 1 pauses on AskUserQuestion; downstream Node 2 does not complete yet.
    const pill = page.getByRole("button", { name: "1 个节点在等你" });
    await expect(pill).toBeVisible({ timeout: 10_000 });
    await expect(page.locator('.teamwork-node[data-node-id="node_win_build"]')).not.toHaveClass(/is-completed/);

    // Answer directly inside Team work without navigating to the conversation!
    await pill.click();
    const drawer = page.getByRole("complementary", { name: "待你处理的节点" });
    await expect(drawer).toBeVisible();
    await expect(drawer.getByText("默认采用哪种持久化方案？")).toBeVisible();
    await drawer.getByLabel("SQLite 持久化（推荐）").check();
    await drawer.getByRole("button", { name: "提交" }).click();

    await expect.poll(async () => (await readSubmits()).length).toBe(1);
    expect((await readSubmits())[0]).toMatchObject({
      host: "mac",
      frame: {
        v: 1,
        type: "interaction.submit",
        conversationId: "conv_arch",
        messageId: "msg_q_live_1",
        actionId: "act_live_submit_1",
        values: { q0: "1", q0_other: "" },
      },
    });

    // Waiting badge clears, Node 1 waits for the real resumed answer (never completing prematurely on "✅ 已提交"),
    // and the full cross-host workflow completes with the real Bot output!
    await expect(page.getByRole("button", { name: /个节点在等你/ })).toHaveCount(0);
    await expect(page.locator(".teamwork-node.is-completed")).toHaveCount(2, { timeout: 10_000 });
    await expect(page.locator('.teamwork-node[data-node-id="node_mac_arch"]')).toContainText("架构方案已定稿");
    await expect(page.locator('.teamwork-node[data-node-id="node_mac_arch"]')).not.toContainText("已提交");
    await expect(page.getByTestId("opened-conv")).toHaveCount(0);
    expect(errors).toEqual([]);
  });

  test("keeps uncached HTTP-loaded inline cards alive across conn.subscribe() streaming bursts and Submit", async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on("pageerror", err => errors.push(err.message));
    const readSubmits = await captureSubmits(page);

    await page.setViewportSize({ width: 1280, height: 820 });
    await page.goto(`${baseUrl}?inlineQuestions=1&uncached=1`);

    const pill = page.getByRole("button", { name: "1 个节点在等你" });
    await expect(pill).toBeVisible();
    await pill.click();

    const drawer = page.getByRole("complementary", { name: "待你处理的节点" });
    await expect(drawer.getByText("主视频希望多长？")).toBeVisible();

    // Emit bursts of conn.subscribe() notifications while cache.messages is empty -> card must stay mounted!
    for (let i = 0; i < 4; i++) {
      await page.evaluate(() => {
        window.dispatchEvent(new CustomEvent("teamwork-inline-stream-noise", { detail: { host: "mac" } }));
      });
      await page.waitForTimeout(80);
      await expect(drawer.getByText("主视频希望多长？")).toBeVisible();
      await expect(drawer.getByText("暂时无法在此加载完整提问卡片")).toHaveCount(0);
    }

    await drawer.getByLabel("60 秒精剪版").check();
    await drawer.getByRole("button", { name: "下一题" }).click();
    await drawer.getByLabel("信息图动画").check();
    await drawer.getByRole("button", { name: "提交" }).click();

    // Even immediately after Submit triggers conn.subscribe(), the card must not flash the unavailable fallback.
    await expect(drawer.getByText("暂时无法在此加载完整提问卡片")).toHaveCount(0);
    await expect.poll(async () => (await readSubmits()).length).toBe(1);
    await expect(drawer.getByText("已处理", { exact: true }).first()).toBeVisible({ timeout: 6_000 });
    await expect(page.getByRole("button", { name: /个节点在等你/ })).toHaveCount(0);
    expect(errors).toEqual([]);
  });

  test("merges Host-runner workflow bindings during remote polling so newly-bound bot nodes load inline cards and Open conversation", async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on("pageerror", err => errors.push(err.message));
    const readSubmits = await captureSubmits(page);

    await page.setViewportSize({ width: 1280, height: 820 });
    await page.goto(`${baseUrl}?inlineQuestions=1&unboundHostRunner=1`);

    // Initially no waiting nodes and node_mac_arch is unbound.
    await expect(page.getByRole("button", { name: /个节点在等你/ })).toHaveCount(0);

    // Simulate Host runner binding a fresh conversation to node_mac_arch and pausing on a question.
    await page.evaluate(() => {
      window.dispatchEvent(new Event("teamwork-host-runner-bind"));
    });

    // Remote 2.5s poll merges detail.workflow conversationId and detail.runs pendingApproval!
    const pill = page.getByRole("button", { name: "1 个节点在等你" });
    await expect(pill).toBeVisible({ timeout: 6_000 });
    await pill.click();

    const drawer = page.getByRole("complementary", { name: "待你处理的节点" });
    await expect(drawer.getByText("主机运行时新建的对话希望采用哪种发布节奏？")).toBeVisible({
      timeout: 5_000,
    });
    await expect(drawer.getByText("暂时无法在此加载完整提问卡片")).toHaveCount(0);

    // Open conversation uses the newly bound conversationId!
    await drawer.getByRole("button", { name: "打开对话" }).click();
    await expect(page.getByTestId("opened-conv")).toHaveText("host_mac:conv_host_bound_1");

    // Inline submission works directly on the newly bound conversation!
    await drawer.getByLabel("立即灰度发布").check();
    await drawer.getByRole("button", { name: "提交" }).click();
    await expect.poll(async () => (await readSubmits()).length).toBe(1);
    expect((await readSubmits())[0]!.frame.conversationId).toBe("conv_host_bound_1");
    expect(errors).toEqual([]);
  });

  test("renders System Dark Mode waiting surfaces with high-contrast dark colors and distinguishes online read-only Hosts from disconnected", async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on("pageerror", err => errors.push(err.message));

    await page.emulateMedia({ colorScheme: "dark" });
    await page.setViewportSize({ width: 1280, height: 820 });
    await page.goto(`${baseUrl}?inlineQuestions=1&multiWaiting=1&readOnlyWin=1&theme=system`);

    await expect.poll(() =>
      page.evaluate(() => ({
        theme: document.documentElement.dataset.theme,
        prefersDark: window.matchMedia("(prefers-color-scheme: dark)").matches,
      })),
    ).toEqual({ theme: "system", prefersDark: true });

    const pill = page.getByRole("button", { name: "2 个节点在等你" });
    await expect(pill).toBeVisible();

    // Waiting pill must use dark-mode light amber foreground (#fcd34d = rgb(252, 211, 77)) under theme=system + dark OS!
    const pillColor = await pill.evaluate(el => getComputedStyle(el).color);
    expect(pillColor).toBe("rgb(252, 211, 77)");

    await pill.click();
    const drawer = page.getByRole("complementary", { name: "待你处理的节点" });
    await expect(drawer).toBeVisible();

    // Waiting badge count inside drawer header must use light amber (#fbbf24 = rgb(251, 191, 36)).
    const badgeColor = await drawer
      .locator(".teamwork-badge-count.is-waiting")
      .evaluate(el => getComputedStyle(el).color);
    expect(badgeColor).toBe("rgb(251, 191, 36)");

    // Online read-only Build PC tab must say "只读模式", NEVER "已断开"!
    const roTab = drawer.getByRole("tab", { name: /Windows 编译测试/ });
    await expect(roTab).toContainText("只读模式");
    await expect(roTab).not.toContainText("已断开");

    await roTab.click();
    await expect(drawer.locator(".teamwork-node-status")).toContainText("只读模式");
    await expect(drawer.locator(".teamwork-node-status")).not.toContainText("已断开");

    const notice = drawer.locator(".teamwork-waiting-notice.is-offline");
    await expect(notice).toBeVisible();
    await expect(notice).toContainText("当前主机为只读模式，无法提交回答。");
    const offlineNoticeColor = await notice.evaluate(el => getComputedStyle(el).color);
    expect(offlineNoticeColor).toBe("rgb(252, 211, 77)");

    // Externally resolve node 1 to verify resolved notice dark color (#6ee7b7 = rgb(110, 231, 183)).
    await drawer.getByRole("tab", { name: /架构方案评审/ }).click();
    await page.evaluate(() => {
      window.dispatchEvent(
        new CustomEvent("teamwork-inline-external-resolve", {
          detail: { host: "mac", conversationId: "conv_arch", messageId: "msg_inline_q1" },
        }),
      );
    });
    await drawer.getByRole("tab", { name: /架构方案评审/ }).click();
    const resolvedNotice = drawer.locator(".teamwork-waiting-notice.is-resolved").first();
    await expect(resolvedNotice).toBeVisible();
    const resolvedColor = await resolvedNotice.evaluate(el => getComputedStyle(el).color);
    expect(resolvedColor).toBe("rgb(110, 231, 183)");

    expect(errors).toEqual([]);
  });
});
